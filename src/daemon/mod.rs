//! Arka plan süreci: görünmez pencere + tepsi. Oyun yokken yalnızca 2 saniyelik bir
//! zamanlayıcı ve ön pencere olayıyla uyanır; ekran kartı hiç açılmaz.
pub mod detect;
pub mod toast;

use crate::config::{CaptureMode, Config, Hotkey};
use crate::engine::recorder::{is_auto, is_long, Engine, Target};
use crate::monitors;
use crate::ipc::{Cmd, Shared, State, Status, CMD, daemon_class, summary_class, ui_class};
use crate::session::{unix_now, Session};
use crate::util::{log, now_100ns, spawn_self, wide, Res};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::Ordering::*;
use std::time::{Duration, Instant};
use toast::{chime, Toast};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_SAVED: u32 = WM_APP + 2;
const WM_FOREGROUND: u32 = WM_APP + 3;
const HK_CLIP: i32 = 1;
const HK_REC: i32 = 2;
const HK_MODE: i32 = 3;
const TICK: usize = 1;
const TICK_MS: u32 = 2000;

struct App {
    hwnd: HWND,
    cfg: Config,
    engine: Option<Engine>,
    /// Son kaydedilen oyun; motor o arkadayken yeniden başlayabilsin
    last: Option<Target>,
    shared: Option<Shared>,
    status: Status,
    toast: Toast,
    error: String,
    hotkey_error: String,
    /// Kısayollar Ctrl/Shift basılıyken de dinleniyor mu (yalnızca oyun öndeyken)
    wide_keys: bool,
    /// Oyun olduğu anlaşılan son ön pencere
    game_fg: isize,
    retry_at: Instant,
    /// Durdurma, kaydın ilk karesi gelince yapılacak
    stopping: Option<Instant>,
    paused: bool,
    /// Kullanıcı yeni sürüme geçmek istedi
    restart: bool,
    leaving: bool,
    /// Bu andan (100 ns) öncesinin tepkileri bir klibe girdi
    covered: i64,
    play: Option<Play>,
    mouse: crate::mouse::Worker,
    /// Bitmiş ama gösterilmeyi bekleyen oturum
    summary: Option<(Session, Instant)>,
}

/// Süren oyun oturumu
struct Play {
    target: Target,
    exe: Option<String>,
    info: Session,
    /// Oyun penceresinin kaybolduğu an
    gone: Option<Instant>,
}

/// Otomatik klip: tepkiden önceki süre ve sonrasında beklenen (sn)
const BEFORE: i64 = 22;
const AFTER: i64 = 4;
const SEC: i64 = 10_000_000;

/// Tepkinin klibi şimdi alınırsa kaç saniye olmalı; `None`: daha sürüyor, bekle
fn auto_len(first: i64, last: i64, now: i64) -> Option<u32> {
    // Uzayan kahkahanın sonu da girsin ama klip sonsuza dek beklemesin
    (now >= (last + AFTER * SEC).min(first + 14 * SEC)).then(|| ((now - first) / SEC + BEFORE) as u32)
}

thread_local!(static APP: RefCell<Option<App>> = const { RefCell::new(None) });

fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

fn rgn_text(e: &str) -> String {
    e.chars().take(250).collect()
}

impl App {
    fn register_hotkeys(&mut self) {
        self.hotkey_error.clear();
        self.widen(false);
        unsafe {
            for (id, k, what) in [(HK_CLIP, self.cfg.hotkey_clip, tr!("Klip", "Clip")), (HK_REC, self.cfg.hotkey_record, tr!("Kayıt", "Recording")), (HK_MODE, self.cfg.hotkey_mode, tr!("Ekran / oyun geçişi", "Screen / game switch"))] {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
                let Hotkey { mods, vk } = k;
                if vk != 0 && RegisterHotKey(Some(self.hwnd), id, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, vk).is_err() {
                    self.hotkey_error = trf!("{what} kısayolu ({}) başka bir uygulama tarafından kullanılıyor", "The {what} shortcut ({}) is used by another app", k.label());
                    log(&self.hotkey_error);
                }
            }
        }
    }

    /// Windows, fazladan bir tuş basılıyken kısayolu iletmez; oyunda koşarken ya da eğilirken de
    /// çalışsın. Oyun dışında açılmaz ki başka programların kısayollarına karışmasın.
    fn widen(&mut self, on: bool) {
        if on == self.wide_keys {
            return;
        }
        self.wide_keys = on;
        unsafe {
            for id in (HK_CLIP..=HK_MODE).flat_map(|k| (1..4).map(move |x| k | x << 4)) {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
            }
            if on {
                for (id, k) in with_held(&[self.cfg.hotkey_clip, self.cfg.hotkey_record, self.cfg.hotkey_mode]) {
                    let _ = RegisterHotKey(Some(self.hwnd), id, HOT_KEY_MODIFIERS(k.mods) | MOD_NOREPEAT, k.vk);
                }
            }
        }
    }

    fn desktop_target(&self) -> Target {
        Target { hwnd: 0, monitor: monitors::chosen(&self.cfg.monitor), pid: 0, name: tr!("Masaüstü", "Desktop").into() }
    }

    fn start(&mut self, t: Target) {
        if Instant::now() < self.retry_at {
            return;
        }
        self.engine = None;
        self.last = (t.hwnd != 0).then(|| t.clone());
        self.begin_play(&t);
        match Engine::start(t, &self.cfg) {
            Ok(e) => {
                self.error.clear();
                self.engine = Some(e);
            }
            Err(e) => {
                log(&format!("motor başlatılamadı: {e}"));
                self.error = e;
                self.retry_at = Instant::now() + Duration::from_secs(10);
            }
        }
    }

    fn begin_play(&mut self, t: &Target) {
        if t.pid == 0 {
            return;
        }
        match &mut self.play {
            Some(p) if p.target.pid == t.pid => {
                p.target = t.clone();
                p.gone = None;
            }
            // Yeniden açılan aynı oyun aynı oturumdur
            Some(p) if p.info.game == t.name => {
                p.target = t.clone();
                p.exe = detect::exe_of(t.pid);
                p.gone = None;
            }
            _ => {
                self.play = Some(Play { target: t.clone(), exe: detect::exe_of(t.pid), info: Session::new(&t.name), gone: None });
                self.summary = None;
            }
        }
    }

    /// Oyun kapandıysa oturumu bitirir, uygun olunca özetini gösterir.
    fn watch_play(&mut self) {
        if let Some(p) = &mut self.play {
            if detect::alive(&p.target) {
                p.gone = None;
            } else {
                let at = *p.gone.get_or_insert_with(Instant::now);
                // Bazı oyunlar penceresini değiştirir, bazılarının süreci arkada kalır
                let closed = p.exe.is_some() && detect::exe_of(p.target.pid) != p.exe;
                if at.elapsed() > Duration::from_secs(if closed { 4 } else { 20 }) {
                    let mut s = self.play.take().unwrap().info;
                    s.end = unix_now() - at.elapsed().as_secs();
                    if self.cfg.summary && !s.clips.is_empty() {
                        self.summary = Some((s, Instant::now()));
                    }
                }
            }
        }
        let Some((s, at)) = &self.summary else { return };
        if !self.cfg.summary || at.elapsed() > Duration::from_secs(600) {
            self.summary = None;
        } else if !busy() {
            log(&format!("oturum özeti: {} klip", s.clips.len()));
            if s.store() {
                match unsafe { FindWindowW(&ui_class(), PCWSTR::null()) } {
                    // Açık arayüz özeti kendisi gösterir; simge durumundaysa odağı almadan geri gelsin
                    Ok(h) => unsafe {
                        if IsIconic(h).as_bool() {
                            let _ = ShowWindowAsync(h, SW_SHOWNOACTIVATE);
                        }
                    },
                    Err(_) => {
                        close_summary();
                        if let Err(e) = spawn_self(&["--ozet"]) {
                            log(&format!("özet açılamadı: {e}"));
                        }
                    }
                }
            }
            self.summary = None;
        }
    }

    /// Algılanan tepkinin klibini, sonrası da girsin diye birkaç saniye sonra alır.
    fn auto_clip(&mut self, now_or_never: bool) {
        let Some(e) = self.engine.as_ref().filter(|_| self.cfg.auto_clip) else { return };
        let (first, last) = (e.stats.react.0.load(Acquire), e.stats.react.1.load(Relaxed));
        let now = now_100ns();
        if first <= self.covered {
            return;
        }
        let Some(secs) = auto_len(first, if now_or_never { 0 } else { last }, now) else { return };
        // Az önce elle alınan klibin hemen ardı yeni bir an sayılmaz
        let again = first < self.covered + 10 * SEC;
        self.covered = first;
        // Tüm ekran seçiliyken yalnızca oyun oynanırken; film ya da görüşme klip olmasın
        if again || e.target.pid == 0 && detect::detect(&self.cfg, front()).is_none() {
            return;
        }
        let hwnd = self.hwnd.0 as isize;
        e.save_clip(secs, true, move |r| post_saved(hwnd, r));
    }

    /// Ön plandaki pencereye ve motorun durumuna göre kaydı başlatır / durdurur.
    fn tick(&mut self) {
        self.auto_clip(false);
        if let Some(e) = &self.engine {
            let gone = e.target.hwnd != 0 && !unsafe { IsWindow(Some(HWND(e.target.hwnd as _))) }.as_bool();
            let ended = e.stats.ended.load(Acquire);
            let err = e.stats.error.lock().unwrap().clone();
            let resize = e.stats.restart.load(Acquire) && e.recording_secs().is_none();
            if let Some(fe) = e.take_file_error() {
                self.toast_err(tr!("Kayıt hatası", "Recording error"), &fe);
                self.stop_record();
            }
            // Görüntü gelmeden durdurulan kayıt ilk kareyi bekliyordu
            if self.stopping.is_some_and(|t| t.elapsed() > Duration::from_secs(5)) || self.stopping.is_some() && !self.engine.as_ref().is_some_and(|e| e.waiting()) {
                self.stop_record();
            }
            if gone || ended || resize {
                if e_recording(&self.engine) {
                    self.stop_record();
                }
                self.auto_clip(true);
                if !gone && !err.is_empty() {
                    self.error = err;
                    self.retry_at = Instant::now() + Duration::from_secs(5);
                }
                self.engine = None;
            } else if !err.is_empty() {
                self.error = err;
            }
        }
        if !self.cfg.enabled || self.paused || self.engine.as_ref().is_some_and(|e| misplaced(self.cfg.mode, e.target.hwnd, e.recording_secs().is_some())) {
            // Süren kayıt kapanmadan önce bitirilip bildirilsin
            self.stop_record();
            self.engine = None;
        }
        // Başka monitör seçildi ya da seçili olan yeniden takıldı; süren elle kayıt bölünmez
        if self.engine.as_ref().is_some_and(|e| e.target.hwnd == 0 && e.recording_secs().is_none() && !monitors::same(e.target.monitor, monitors::chosen(&self.cfg.monitor))) {
            self.engine = None;
            self.retry_at = Instant::now();
        }
        let fg = front();
        let here = fg.0 as isize;
        let on = self.cfg.enabled && !self.paused;
        let same = here != 0 && self.engine.as_ref().is_some_and(|e| e.target.hwnd == here);
        let seek = self.cfg.mode == CaptureMode::Game && !e_recording(&self.engine);
        let seen = if on && !same && (seek || self.game_fg != here) { detect::detect(&self.cfg, fg) } else { None };
        if same || seen.is_some() {
            self.game_fg = here;
        }
        self.widen(on && here != 0 && self.game_fg == here);
        if !on {
        } else if self.cfg.mode == CaptureMode::Desktop {
            if self.engine.is_none() {
                self.start(self.desktop_target());
            }
        } else {
            if !same && seek {
                if let Some(t) = seen {
                    if self.engine.as_ref().is_none_or(|e| e.target.hwnd != t.hwnd) {
                        self.start(t);
                    }
                } else if self.engine.is_none() {
                    // Alt tab sırasında duran motor, oyunun öne gelmesini beklemeden sürer
                    self.last = self.last.take().filter(detect::alive);
                    if let Some(t) = self.last.clone().filter(|t| !unsafe { IsIconic(HWND(t.hwnd as _)) }.as_bool()) {
                        self.start(t);
                    }
                }
            }
        }
        self.publish();
        self.watch_play();
        self.renew();
    }

    /// Yeni sürüm indiyse oyun yokken (ya da kullanıcı isteyince, kayıt sürmüyorken) onunla yeniden başlar.
    fn renew(&mut self) {
        if self.leaving || self.summary.is_some() || self.play.as_ref().is_some_and(|p| !p.info.clips.is_empty()) && !self.restart || e_recording(&self.engine) || !(self.restart || self.engine.is_none()) || crate::update::ready().is_none() {
            return;
        }
        match crate::util::spawn_self(&["--daemon", "--yeni"]) {
            Ok(()) => {
                self.leaving = true;
                crate::ipc::send(Cmd::Quit);
            }
            Err(e) => log(&format!("yeni sürüm başlatılamadı: {e}")),
        }
    }

    fn publish(&mut self) {
        let mut s = Status { clips: self.status.clips, modes: self.status.modes, ..Default::default() };
        s.state = if !self.cfg.enabled || self.paused { State::Disabled } else { State::Idle };
        if let Some(e) = &self.engine {
            s.state = if e.recording_secs().is_some() { State::Recording } else { State::Buffering };
            s.record_secs = e.recording_secs().unwrap_or(0);
            s.buffer_secs = (e.buffered() as u32).min(self.cfg.clip_seconds);
            s.fps = e.stats.fps_x10.load(Relaxed) as f32 / 10.0;
            s.dropped = e.stats.dropped.load(Relaxed);
            s.width = e.stats.width.load(Relaxed);
            s.height = e.stats.height.load(Relaxed);
            s.game = e.target.name.clone();
            s.encoder = e.stats.encoder.lock().unwrap().clone();
        }
        s.error = rgn_text(if self.error.is_empty() { &self.hotkey_error } else { &self.error });
        if s != self.status {
            if s.state != self.status.state || s.game != self.status.game {
                tray(self.hwnd, NIM_MODIFY, &s);
            }
            if let Some(sh) = &self.shared {
                sh.write(&s);
            }
            self.status = s;
        }
    }

    fn toast_err(&self, t: &str, e: &str) {
        log(&format!("{t}: {e}"));
        self.toast.show(t, e, true);
    }

    fn save_clip(&mut self) {
        let Some(e) = &self.engine else {
            self.toast.show(tr!("Kaydedilecek oyun yok", "No game to record"), tr!("Bir oyun açıldığında kayıt otomatik başlar", "Recording starts when you open a game"), true);
            return;
        };
        if self.cfg.sound {
            chime();
        }
        let hwnd = self.hwnd.0 as isize;
        e.save_clip(self.cfg.clip_seconds, false, move |r| post_saved(hwnd, r));
        self.covered = now_100ns();
    }

    fn stop_record(&mut self) {
        if self.stopping.take().is_some() {
            unsafe { SetTimer(Some(self.hwnd), TICK, TICK_MS, None) };
        }
        if let Some(r) = self.engine.as_mut().and_then(|e| e.stop_record()) {
            post_saved(self.hwnd.0 as isize, r);
        }
    }

    fn toggle_record(&mut self) {
        if self.stopping.is_some() {
            return;
        }
        if let Some(e) = self.engine.as_ref().filter(|e| e.recording_secs().is_some()) {
            if e.waiting() {
                // İlk kare birazdan gelir; durum o ana dek sık yoklanır
                self.stopping = Some(Instant::now());
                unsafe { SetTimer(Some(self.hwnd), TICK, 100, None) };
            } else {
                self.stop_record();
            }
        } else {
            if self.engine.is_none() && !self.paused && self.cfg.enabled {
                // Oyun algılanmasa da elle kayıt mümkün olsun
                self.retry_at = Instant::now();
                self.start(self.desktop_target());
            }
            let clip_key = self.cfg.hotkey_record.label();
            match self.engine.as_mut().map(|e| (e.start_record(), e.target.name.clone())) {
                Some((Ok(()), name)) => {
                    if self.cfg.overlay {
                        self.toast.show(tr!("Kayıt başladı", "Recording started"), &trf!("{name} · durdurmak için {clip_key}", "{name} · {clip_key} to stop"), false);
                    }
                    if self.cfg.sound {
                        chime();
                    }
                }
                Some((Err(e), _)) => self.toast_err(tr!("Kayıt başlatılamadı", "Could not start recording"), &e),
                None => self.toast_err(tr!("Kayıt başlatılamadı", "Could not start recording"), if self.error.is_empty() { tr!("Yakalama kapalı", "Capture is off") } else { &self.error }),
            }
        }
        self.publish();
    }

    /// "Masaüstünü kayıt al" ayarını kısayolla değiştirir.
    fn toggle_mode(&mut self) {
        let mut c = self.cfg.clone();
        let whole = c.mode == CaptureMode::Game;
        c.mode = if whole { CaptureMode::Desktop } else { CaptureMode::Game };
        if let Err(e) = c.save() {
            self.toast_err(tr!("Ayar değiştirilemedi", "Could not change the setting"), &e);
            return;
        }
        self.status.modes = (self.status.modes + 1) & 0xFF_FFFF;
        if let Some(sh) = &self.shared {
            sh.write(&self.status);
        }
        self.reload();
        if !self.error.is_empty() {
            let e = self.error.clone();
            self.toast_err(tr!("Kayıt başlatılamadı", "Could not start recording"), &e);
            return;
        }
        let off = !self.cfg.enabled || self.paused;
        let later = if off { tr!("Yakalama kapalı, açılınca geçerli olur", "Capture is off; applies when it is turned on") } else { tr!("Süren kayıt bitince geçerli olur", "Applies after the current recording ends") };
        let (title, sub) = match (off || e_recording(&self.engine), whole) {
            (false, true) => (tr!("Tüm ekran kaydediliyor", "Capturing the full screen"), trf!("Oyunlara dönmek için {}", "{} to go back to games", self.cfg.hotkey_mode.label())),
            (false, false) => (tr!("Yalnızca oyunlar kaydediliyor", "Capturing games only"), trf!("Tüm ekran için {}", "{} for full screen", self.cfg.hotkey_mode.label())),
            (true, true) => (tr!("Tüm ekran seçildi", "Full screen selected"), later.into()),
            (true, false) => (tr!("Oyunlar seçildi", "Games selected"), later.into()),
        };
        log(title);
        if self.cfg.overlay {
            self.toast.show(title, &sub, false);
        }
        if self.cfg.sound {
            chime();
        }
    }

    fn saved(&mut self, r: Res<PathBuf>) {
        match r {
            Ok(p) => {
                log(&format!("kaydedildi: {}", p.display()));
                self.status.clips += 1;
                let game = p.parent().and_then(|d| d.file_name()).unwrap_or_default().to_string_lossy().into_owned();
                if let Some(s) = self.play.as_mut().map(|x| &mut x.info).or(self.summary.as_mut().map(|x| &mut x.0)).filter(|s| crate::util::sanitize(&s.game) == game) {
                    s.clips.push(p.clone());
                }
                if let Some(sh) = &self.shared {
                    sh.write(&self.status);
                }
                if self.cfg.overlay {
                    let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    let title = if is_long(&name) { tr!("Kayıt tamamlandı", "Recording saved") } else if is_auto(&name) { tr!("Tepkinden klip alındı", "Clip saved from your reaction") } else { tr!("Klip alındı", "Clip saved") };
                    let i = crate::media::mp4::probe(&p).unwrap_or_default();
                    let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    self.toast.show(title, &format!("{game} · {} · {}", crate::util::fmt_time(i.duration), crate::util::fmt_size(size)), false);
                }
            }
            Err(e) => self.toast_err(tr!("Klip kaydedilemedi", "Could not save clip"), &e),
        }
    }

    fn reload(&mut self) {
        let new = Config::load();
        let old = std::mem::replace(&mut self.cfg, new);
        if old.lang != self.cfg.lang {
            // Süren kayda dokunmadan yazılar yenilensin
            let name = self.desktop_target().name;
            if let Some(e) = self.engine.as_mut().filter(|e| e.target.hwnd == 0) {
                e.target.name = name;
            }
            self.register_hotkeys();
            tray(self.hwnd, NIM_MODIFY, &self.status);
        }
        if old.hotkey_clip != self.cfg.hotkey_clip || old.hotkey_record != self.cfg.hotkey_record || old.hotkey_mode != self.cfg.hotkey_mode {
            self.register_hotkeys();
        }
        if old.mouse != self.cfg.mouse {
            self.mouse.set(&self.cfg.mouse);
        }
        if old.autostart != self.cfg.autostart {
            set_autostart(self.cfg.autostart);
        }
        let blocked = self.engine.as_ref().is_some_and(|e| e.target.pid != 0 && detect::exe_of(e.target.pid).is_some_and(|x| detect::listed(&self.cfg.games_blocked, &x)));
        if (old.needs_restart(&self.cfg) || old.clips_dir != self.cfg.clips_dir || blocked) && !e_recording(&self.engine) {
            self.engine = None;
            self.retry_at = Instant::now();
            if blocked {
                self.last = None;
            }
        } else if let Some(e) = &self.engine {
            e.live.set(&self.cfg);
        }
        self.error.clear();
        self.game_fg = 0;
        self.tick();
    }
}

/// Kısayolların Ctrl ve Shift basılıyken gelecek hâlleri: (kimlik, tuş)
fn with_held(keys: &[Hotkey; 3]) -> Vec<(i32, Hotkey)> {
    let mut v: Vec<(i32, Hotkey)> = vec![];
    for (i, k) in keys.iter().enumerate().filter(|(_, k)| k.vk != 0) {
        for extra in [2, 4, 6] {
            let h = Hotkey { mods: k.mods | extra, ..*k };
            // Ctrl + Alt + harf, AltGr ile yazılan @ € gibi karakterlerdir
            let altgr = h.mods & 3 == 3 && matches!(h.vk, 0x20 | 0x30..=0x5A | 0xBA..);
            if k.mods & extra == 0 && !altgr && !keys.contains(&h) && !v.iter().any(|x| x.1 == h) {
                v.push((HK_CLIP + i as i32 | (extra as i32 / 2) << 4, h));
            }
        }
    }
    v
}

/// Motor seçili ayarın dışında bir şeyi mi kaydediyor; süren elle kayıt bölünmez
fn misplaced(mode: CaptureMode, hwnd: isize, recording: bool) -> bool {
    !recording && (mode == CaptureMode::Desktop) != (hwnd == 0)
}

fn e_recording(e: &Option<Engine>) -> bool {
    e.as_ref().is_some_and(|e| e.recording_secs().is_some())
}

fn post_saved(hwnd: isize, r: Res<PathBuf>) {
    let p = Box::into_raw(Box::new(r));
    unsafe {
        if PostMessageW(Some(HWND(hwnd as _)), WM_SAVED, WPARAM(0), LPARAM(p as isize)).is_err() {
            drop(Box::from_raw(p));
        }
    }
}

/// Kayıt adı eski kalır: Görev Yöneticisi'nden kapatılmış başlangıç, ad değişince geri açılmasın.
fn set_autostart(on: bool) {
    unsafe {
        let run = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let v = wide(&format!("\"{}\" --daemon", exe.display()));
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, run, w!("RustMoment"), REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, run, w!("RustMoment"));
        }
    }
}

fn tray(hwnd: HWND, op: NOTIFY_ICON_MESSAGE, s: &Status) {
    unsafe {
        let mut d = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP, uCallbackMessage: WM_TRAY, ..Default::default() };
        let inst = GetModuleHandleW(None).unwrap_or_default();
        d.hIcon = LoadImageW(Some(inst.into()), PCWSTR(1 as _), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_SHARED).map(|h| HICON(h.0)).unwrap_or_default();
        let live = matches!(s.state, State::Buffering | State::Recording).then(|| live_icon(d.hIcon)).flatten();
        d.hIcon = live.unwrap_or(d.hIcon);
        let t = match s.state {
            State::Idle => tr!("RustMoments · oyun bekleniyor", "RustMoments · waiting for a game").to_string(),
            State::Buffering => trf!("RustMoments · {} kaydediliyor", "RustMoments · capturing {}", s.game),
            State::Recording => trf!("RustMoments · KAYIT · {}", "RustMoments · REC · {}", s.game),
            State::Disabled => tr!("RustMoments · yakalama kapalı", "RustMoments · capture is off").into(),
        };
        for (a, b) in d.szTip.iter_mut().take(127).zip(t.encode_utf16()) {
            *a = b;
        }
        let _ = Shell_NotifyIconW(op, &d);
        if let Some(h) = live {
            let _ = DestroyIcon(h);
        }
    }
}

/// Kayıt alınırken gösterilen simge: köşesinde beyaz nokta
unsafe fn live_icon(base: HICON) -> Option<HICON> {
    let mut i = ICONINFO::default();
    GetIconInfo(base, &mut i).ok()?;
    let mut b = BITMAP::default();
    GetObjectW(i.hbmColor.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut b as *mut _ as _));
    let (w, h) = (b.bmWidth, b.bmHeight);
    let mut bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
    let mut px = vec![[0u8; 4]; (w * h) as usize];
    let dc = GetDC(None);
    let mut r = None;
    if w > 0 && GetDIBits(dc, i.hbmColor, 0, h as u32, Some(px.as_mut_ptr() as _), &mut bi, DIB_RGB_COLORS) == h {
        live_dot(&mut px, w as usize);
        if SetDIBits(Some(dc), i.hbmColor, 0, h as u32, px.as_ptr() as _, &bi, DIB_RGB_COLORS) == h {
            r = CreateIconIndirect(&i).ok();
        }
    }
    ReleaseDC(None, dc);
    let _ = DeleteObject(i.hbmColor.into());
    let _ = DeleteObject(i.hbmMask.into());
    r
}

/// Sağ alt köşeye küçük beyaz bir nokta koyar (BGRA); kırmızı zeminde kalır, göze değmez.
fn live_dot(px: &mut [[u8; 4]], w: usize) {
    let r = w as f32 * 0.13;
    let c = w as f32 - r * 1.15;
    for (i, p) in px.iter_mut().enumerate() {
        let d = ((i % w) as f32 + 0.5 - c).hypot((i / w) as f32 + 0.5 - c);
        let dot = (r - d + 0.5).clamp(0.0, 1.0);
        if dot > 0.0 {
            // Kenarı alttaki renkle karışır; simgenin dışında kalan yarı saydam olur
            let a = p[3] as f32 / 255.0 * (1.0 - dot);
            for v in &mut p[..3] {
                *v = ((*v as f32 * a + 255.0 * dot) / (a + dot)) as u8;
            }
            p[3] = ((a + dot) * 255.0) as u8;
        }
    }
}

/// Ön plandaki pencere; denemelerde odağı almadan duran örnek oyun
fn front() -> HWND {
    #[cfg(feature = "uitest")]
    if let Ok(t) = std::env::var("RUSTMOMENT_OYUN") {
        return unsafe { FindWindowW(None, &HSTRING::from(t)) }.unwrap_or_default();
    }
    unsafe { GetForegroundWindow() }
}

/// Tam ekran bir oyun, film ya da sunum açık: pencere araya girmesin
fn busy() -> bool {
    unsafe { SHQueryUserNotificationState() }.is_ok_and(|s| matches!(s, QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE))
}

fn close_summary() {
    unsafe {
        if let Ok(h) = FindWindowW(&summary_class(), PCWSTR::null()) {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

fn open_ui() {
    unsafe {
        if let Ok(h) = FindWindowW(&ui_class(), PCWSTR::null()) {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = SetForegroundWindow(h);
            return;
        }
    }
    if let Err(e) = spawn_self(&["--ui"]) {
        log(&format!("arayüz açılamadı: {e}"));
    }
}

unsafe fn menu(hwnd: HWND) {
    let Some((paused, rec, clip_key, rec_key)) = with(|a| (a.paused, e_recording(&a.engine), a.cfg.hotkey_clip.label(), a.cfg.hotkey_record.label())) else { return };
    let Ok(m) = CreatePopupMenu() else { return };
    let add = |id: usize, t: &str| {
        let _ = AppendMenuW(m, if t.is_empty() { MF_SEPARATOR } else { MF_STRING }, id, &HSTRING::from(t));
    };
    add(1, tr!("RustMoments'ı aç", "Open RustMoments"));
    add(0, "");
    add(2, &trf!("Klip kaydet\t{clip_key}", "Save clip\t{clip_key}"));
    add(3, &format!("{}\t{rec_key}", if rec { tr!("Kaydı durdur", "Stop recording") } else { tr!("Kaydı başlat", "Start recording") }));
    add(4, if paused { tr!("Yakalamayı sürdür", "Resume capture") } else { tr!("Yakalamayı duraklat", "Pause capture") });
    add(0, "");
    add(5, tr!("Çıkış", "Quit"));
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let _ = SetForegroundWindow(hwnd);
    let c = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, p.x, p.y, None, hwnd, None);
    let _ = DestroyMenu(m);
    match c.0 {
        1 => open_ui(),
        2 => {
            with(|a| a.save_clip());
        }
        3 => {
            with(|a| a.toggle_record());
        }
        4 => {
            with(|a| {
                a.paused = !a.paused;
                a.tick()
            });
        }
        5 => {
            crate::ipc::send(Cmd::Exit);
        }
        _ => {}
    }
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    if let Some(h) = crate::ipc::daemon_window() {
        let _ = PostMessageW(Some(h), WM_FOREGROUND, WPARAM(0), LPARAM(0));
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    thread_local!(static TASKBAR: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    match m {
        WM_HOTKEY => {
            with(|a| match wp.0 as i32 & 0xF {
                HK_CLIP => a.save_clip(),
                HK_REC => a.toggle_record(),
                HK_MODE => a.toggle_mode(),
                _ => {}
            });
        }
        WM_TIMER | WM_FOREGROUND => {
            with(|a| a.tick());
        }
        WM_SAVED => {
            let r = *Box::from_raw(lp.0 as *mut Res<PathBuf>);
            with(|a| a.saved(r));
        }
        WM_TRAY => match lp.0 as u32 {
            WM_LBUTTONUP => open_ui(),
            WM_RBUTTONUP => menu(h),
            _ => {}
        },
        CMD => {
            if wp.0 == Cmd::Exit as usize {
                close_summary();
                // Süren bir dışa aktarma varsa pencere önce sorar
                if let Ok(ui) = FindWindowW(&ui_class(), PCWSTR::null()) {
                    let _ = PostMessageW(Some(ui), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                let _ = DestroyWindow(h);
            } else if wp.0 == Cmd::Quit as usize {
                let _ = DestroyWindow(h);
            } else {
                with(|a| match wp.0 {
                    x if x == Cmd::SaveClip as usize => a.save_clip(),
                    x if x == Cmd::ToggleRecord as usize => a.toggle_record(),
                    x if x == Cmd::ReloadConfig as usize => a.reload(),
                    x if x == Cmd::Resume as usize => {
                        a.paused = false;
                        a.tick();
                    }
                    x if x == Cmd::Restart as usize => {
                        a.restart = true;
                        a.tick();
                    }
                    _ => {}
                });
            }
        }
        // Oturum kapanırken süren kaydı düzgün bitir
        WM_ENDSESSION if wp.0 != 0 => {
            APP.with(|a| a.borrow_mut().take());
        }
        WM_DESTROY => {
            tray(h, NIM_DELETE, &Status::default());
            PostQuitMessage(0);
        }
        _ if m == TASKBAR.with(|t| *t) => {
            with(|a| tray(h, NIM_ADD, &a.status));
        }
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    LRESULT(0)
}

pub fn run() -> Res<()> {
    crate::update::wait_for(|| crate::ipc::daemon_window().is_none());
    unsafe {
        if !crate::ipc::alone("ServisKilidi", || crate::ipc::daemon_window().is_some()) {
            return Ok(());
        }
        let trouble = crate::renamed::run();
        crate::util::log_init("servis");
        if let Some(e) = trouble {
            crate::util::log(&format!("yeni ada geçiş: {e}"));
        }
        crate::update::start();
        crate::install::note_version();
        let inst: HINSTANCE = GetModuleHandleW(None).map_err(|e| e.to_string())?.into();
        // Program klasörü taşındıysa başlangıç kaydı yeni yere güncellensin
        if !crate::util::isolated() && crate::config::Config::load().autostart {
            set_autostart(true);
        }
        let class = daemon_class();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst, lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() });
        // Mesaj penceresi değil: TaskbarCreated / ENDSESSION yayınlarını almalı
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, &class, w!("RustMoments"), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None).map_err(|e| e.to_string())?;
        let mut cfg = Config::load();
        // Güncelleme sonrası yeniden başlama açılış sayılmaz; kullanıcının seçimi sürer
        let opened = !std::env::args().any(|a| a == "--yeni") && cfg.on_start();
        if opened {
            if let Err(e) = cfg.save() {
                log(&e);
            }
        }
        let mouse = crate::mouse::Worker::start(cfg.mouse.clone());
        let mut app = App {
            hwnd,
            cfg,
            engine: None, last: None,
            shared: Shared::open(),
            // Açık arayüz değişen modu yeniden okusun
            status: Status { modes: opened as u32, ..Default::default() },
            toast: Toast::new(inst),
            error: String::new(),
            hotkey_error: String::new(),
            wide_keys: false,
            game_fg: 0,
            retry_at: Instant::now(),
            stopping: None,
            paused: false,
            restart: false,
            leaving: false,
            covered: 0,
            play: None,
            mouse,
            summary: None,
        };
        if let Some(sh) = &app.shared {
            sh.write(&app.status);
        }
        app.register_hotkeys();
        tray(hwnd, NIM_ADD, &app.status);
        app.tick();
        APP.with(|a| *a.borrow_mut() = Some(app));
        SetTimer(Some(hwnd), TICK, TICK_MS, None);
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        log("servis hazır");
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        let app = APP.with(|a| a.borrow_mut().take());
        if let Some(a) = &app {
            if let Some(s) = &a.shared {
                s.write(&Status::default());
            }
        }
        drop(app);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys_work_while_running_and_crouching() {
        let k = |mods, vk| Hotkey { mods, vk };
        let v = with_held(&[k(1, 0x79), k(0, 0x78), k(0, 0)]);
        for (id, h) in [(HK_CLIP, k(3, 0x79)), (HK_CLIP, k(5, 0x79)), (HK_CLIP, k(7, 0x79)), (HK_REC, k(2, 0x78)), (HK_REC, k(4, 0x78))] {
            assert!(v.iter().any(|x| x.0 & 0xF == id && x.1 == h));
        }
        assert_eq!(v.len(), 6);
        // AltGr ile yazılan karakterler oyunda da yazılabilsin
        assert_eq!(with_held(&[k(1, 0x51), k(0, 0), k(0, 0)]), [(HK_CLIP | 2 << 4, k(5, 0x51))]);
        // Başka işe atanmış tuş ezilmez, aynı tuş iki kez istenmez
        let v = with_held(&[k(0, 0x79), k(2, 0x79), k(4, 0x79)]);
        assert_eq!(v, [(HK_CLIP | 3 << 4, k(6, 0x79))]);
    }
    #[test]
    fn recording_dot_sits_in_the_corner() {
        let mut p = vec![[55u8, 29, 225, 255]; 256];
        live_dot(&mut p, 16);
        assert_eq!((p[0], p[13 * 16 + 13]), ([55, 29, 225, 255], [255; 4]));
        // Göz açıkta kalır
        assert!((0..256).filter(|i| i % 16 < 11 || i / 16 < 11).all(|i| p[i] == [55, 29, 225, 255]));
    }
    #[test]
    fn automatic_clip_waits_for_the_laugh_to_end() {
        let s = |x: i64| x * SEC;
        assert_eq!(auto_len(s(100), s(101), s(104)), None);
        assert_eq!(auto_len(s(100), s(101), s(105)), Some(27));
        // Dinmeyen gürültüde en çok 14 saniye beklenir
        assert_eq!((auto_len(s(100), s(112), s(113)), auto_len(s(100), s(114), s(114))), (None, Some(36)));
        // Oyun kapanıyorsa beklenmez
        assert_eq!(auto_len(s(100), 0, s(101)), Some(23));
    }
    #[test]
    fn automatic_clips_are_known_by_name() {
        assert!(is_auto("VALORANT 2026-12-26 21-03-22 tepki") && is_auto("osu! 2026-12-26 21-03-22 tepki (2)"));
        assert!(!is_auto("VALORANT 2026-12-26 21-03-22") && !is_auto("tepki verdim (2)") && !is_auto("Oyun kayıt"));
    }
    #[test]
    fn engine_follows_the_chosen_mode() {
        use CaptureMode::*;
        assert!(misplaced(Desktop, 7, false) && misplaced(Game, 0, false));
        assert!(!misplaced(Desktop, 0, false) && !misplaced(Game, 7, false));
        // Oyun yokken başlatılan elle kayıt da sürer
        assert!(!misplaced(Desktop, 7, true) && !misplaced(Game, 0, true));
    }
}
