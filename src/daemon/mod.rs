//! Arka plan süreci: görünmez pencere + tepsi. Oyun yokken yalnızca 2 saniyelik bir
//! zamanlayıcı ve ön pencere olayıyla uyanır; ekran kartı hiç açılmaz.
pub mod detect;
pub mod toast;

use crate::config::{CaptureMode, Config, Hotkey};
use crate::engine::recorder::{Engine, Target};
use crate::ipc::{Cmd, Shared, State, Status, CMD, daemon_class, ui_class};
use crate::util::{log, spawn_self, wide, Res};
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
    paused: bool,
    /// Kullanıcı yeni sürüme geçmek istedi
    restart: bool,
    leaving: bool,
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
            for (id, k, what) in [(HK_CLIP, self.cfg.hotkey_clip, "Klip"), (HK_REC, self.cfg.hotkey_record, "Kayıt"), (HK_MODE, self.cfg.hotkey_mode, "Ekran / oyun geçişi")] {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
                let Hotkey { mods, vk } = k;
                if vk != 0 && RegisterHotKey(Some(self.hwnd), id, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, vk).is_err() {
                    self.hotkey_error = format!("{what} kısayolu ({}) başka bir uygulama tarafından kullanılıyor", k.label());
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

    fn desktop_target() -> Target {
        let m = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
        Target { hwnd: 0, monitor: m.0 as isize, pid: 0, name: "Masaüstü".into() }
    }

    fn start(&mut self, t: Target) {
        if Instant::now() < self.retry_at {
            return;
        }
        self.engine = None;
        self.last = (t.hwnd != 0).then(|| t.clone());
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

    /// Ön plandaki pencereye ve motorun durumuna göre kaydı başlatır / durdurur.
    fn tick(&mut self) {
        if let Some(e) = &self.engine {
            let gone = e.target.hwnd != 0 && !unsafe { IsWindow(Some(HWND(e.target.hwnd as _))) }.as_bool();
            let ended = e.stats.ended.load(Acquire);
            let err = e.stats.error.lock().unwrap().clone();
            let resize = e.stats.restart.load(Acquire) && e.recording_secs().is_none();
            if let Some(fe) = e.take_file_error() {
                self.toast_err("Kayıt hatası", &fe);
                self.stop_record();
            }
            if gone || ended || resize {
                if e_recording(&self.engine) {
                    self.stop_record();
                }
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
            self.engine = None;
        }
        let fg = unsafe { GetForegroundWindow() };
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
                self.start(Self::desktop_target());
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
        self.renew();
    }

    /// Yeni sürüm indiyse oyun yokken (ya da kullanıcı isteyince, kayıt sürmüyorken) onunla yeniden başlar.
    fn renew(&mut self) {
        if self.leaving || e_recording(&self.engine) || !(self.restart || self.engine.is_none()) || crate::update::ready().is_none() {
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
            self.toast.show("Kaydedilecek oyun yok", "Bir oyun açıldığında kayıt otomatik başlar", true);
            return;
        };
        if self.cfg.sound {
            chime();
        }
        let hwnd = self.hwnd.0 as isize;
        e.save_clip(self.cfg.clip_seconds, move |r| post_saved(hwnd, r));
    }

    fn stop_record(&mut self) {
        if let Some(r) = self.engine.as_mut().and_then(|e| e.stop_record()) {
            post_saved(self.hwnd.0 as isize, r);
        }
    }

    fn toggle_record(&mut self) {
        if e_recording(&self.engine) {
            self.stop_record();
        } else {
            if self.engine.is_none() && !self.paused && self.cfg.enabled {
                // Oyun algılanmasa da elle kayıt mümkün olsun
                self.start(Self::desktop_target());
            }
            let clip_key = self.cfg.hotkey_record.label();
            match self.engine.as_mut().map(|e| (e.start_record(), e.target.name.clone())) {
                Some((Ok(()), name)) => {
                    if self.cfg.overlay {
                        self.toast.show("Kayıt başladı", &format!("{name} · durdurmak için {clip_key}"), false);
                    }
                    if self.cfg.sound {
                        chime();
                    }
                }
                Some((Err(e), _)) => self.toast_err("Kayıt başlatılamadı", &e),
                None => self.toast_err("Kayıt başlatılamadı", "Yakalama kapalı"),
            }
        }
        self.publish();
    }

    /// "Ne yakalansın" ayarını kısayolla değiştirir.
    fn toggle_mode(&mut self) {
        let mut c = self.cfg.clone();
        let whole = c.mode == CaptureMode::Game;
        c.mode = if whole { CaptureMode::Desktop } else { CaptureMode::Game };
        if let Err(e) = c.save() {
            self.toast_err("Ayar değiştirilemedi", &e);
            return;
        }
        self.status.modes = (self.status.modes + 1) & 0xFF_FFFF;
        if let Some(sh) = &self.shared {
            sh.write(&self.status);
        }
        self.reload();
        if !self.error.is_empty() {
            let e = self.error.clone();
            self.toast_err("Kayıt başlatılamadı", &e);
            return;
        }
        let off = !self.cfg.enabled || self.paused;
        let later = if off { "Yakalama kapalı, açılınca geçerli olur" } else { "Süren kayıt bitince geçerli olur" };
        let (title, sub) = match (off || e_recording(&self.engine), whole) {
            (false, true) => ("Tüm ekran kaydediliyor", format!("Oyunlara dönmek için {}", self.cfg.hotkey_mode.label())),
            (false, false) => ("Yalnızca oyunlar kaydediliyor", format!("Tüm ekran için {}", self.cfg.hotkey_mode.label())),
            (true, true) => ("Tüm ekran seçildi", later.into()),
            (true, false) => ("Oyunlar seçildi", later.into()),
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
                if let Some(sh) = &self.shared {
                    sh.write(&self.status);
                }
                if self.cfg.overlay {
                    let rec = p.file_stem().is_some_and(|n| n.to_string_lossy().ends_with(" kayıt"));
                    let i = crate::media::mp4::probe(&p).unwrap_or_default();
                    let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    self.toast.show(if rec { "Kayıt tamamlandı" } else { "Klip alındı" }, &format!("{} · {} · {}", self.status.game, crate::util::fmt_time(i.duration), crate::util::fmt_size(size)), false);
                }
            }
            Err(e) => self.toast_err("Klip kaydedilemedi", &e),
        }
    }

    fn reload(&mut self) {
        let new = Config::load();
        let old = std::mem::replace(&mut self.cfg, new);
        if old.hotkey_clip != self.cfg.hotkey_clip || old.hotkey_record != self.cfg.hotkey_record || old.hotkey_mode != self.cfg.hotkey_mode {
            self.register_hotkeys();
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
            State::Idle => "RustMoment · oyun bekleniyor".to_string(),
            State::Buffering => format!("RustMoment · {} kaydediliyor", s.game),
            State::Recording => format!("RustMoment · KAYIT · {}", s.game),
            State::Disabled => "RustMoment · yakalama kapalı".into(),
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
    add(1, "RustMoment'i aç");
    add(0, "");
    add(2, &format!("Klip kaydet\t{clip_key}"));
    add(3, &format!("{}\t{rec_key}", if rec { "Kaydı durdur" } else { "Kaydı başlat" }));
    add(4, if paused { "Yakalamayı sürdür" } else { "Yakalamayı duraklat" });
    add(0, "");
    add(5, "Çıkış");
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
        if crate::ipc::daemon_window().is_some() {
            return Ok(());
        }
        crate::util::log_init("servis");
        crate::update::start();
        crate::install::note_version();
        let inst: HINSTANCE = GetModuleHandleW(None).map_err(|e| e.to_string())?.into();
        // Program klasörü taşındıysa başlangıç kaydı yeni yere güncellensin
        if std::env::var_os("RUSTMOMENT_HOME").is_none() && crate::config::Config::load().autostart {
            set_autostart(true);
        }
        let class = daemon_class();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst, lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() });
        // Mesaj penceresi değil: TaskbarCreated / ENDSESSION yayınlarını almalı
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, &class, w!("RustMoment"), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None).map_err(|e| e.to_string())?;
        let mut app = App {
            hwnd,
            cfg: Config::load(),
            engine: None, last: None,
            shared: Shared::open(),
            status: Status::default(),
            toast: Toast::new(inst),
            error: String::new(),
            hotkey_error: String::new(),
            wide_keys: false,
            game_fg: 0,
            retry_at: Instant::now(),
            paused: false,
            restart: false,
            leaving: false,
        };
        if let Some(sh) = &app.shared {
            sh.write(&app.status);
        }
        app.register_hotkeys();
        tray(hwnd, NIM_ADD, &app.status);
        app.tick();
        APP.with(|a| *a.borrow_mut() = Some(app));
        SetTimer(Some(hwnd), TICK, 2000, None);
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
    fn engine_follows_the_chosen_mode() {
        use CaptureMode::*;
        assert!(misplaced(Desktop, 7, false) && misplaced(Game, 0, false));
        assert!(!misplaced(Desktop, 0, false) && !misplaced(Game, 7, false));
        // Oyun yokken başlatılan elle kayıt da sürer
        assert!(!misplaced(Desktop, 7, true) && !misplaced(Game, 0, true));
    }
}
