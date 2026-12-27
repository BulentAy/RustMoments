//! Montaj ekranı: canlı önizleme, sahne şeridi ve ayarlar. Dosya ancak "Montajı oluştur" deyince yazılır.
use super::app::{App, Pick};
use super::dialogs::space_pressed;
use super::editor::{enter, round_button, Glyph};
use super::library::to_color;
use super::meta::Meta;
use super::player::pump;
use super::theme::*;
use crate::discord::Progress;
use crate::engine::gpu::{srv, Gpu};
use crate::media::best::{rank, Known, Why};
use crate::media::export::Edit;
use crate::media::image::Grabber;
use crate::media::montage::{analyse, study, canvas, hear, make, sound, suggest, Look, Music, Part, Plan, Scene, Show, Sounds, Style};
use crate::media::mp4::probe;
use crate::media::rhythm::Beats;
use crate::util::{fmt_time, log, sanitize, timestamp, unique_path, Ctx, Res};
use egui::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIResource;
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

const TEX: u64 = 2;
const FPS: f64 = 60.0;
const CARD_W: f32 = 142.0;
const CARD_H: f32 = 80.0;

/// Önizlenecek montajın tamamı
#[derive(Clone)]
struct Take {
    parts: Arc<Vec<Part>>,
    look: Look,
    heard: Option<Arc<Beats>>,
    plan: Arc<Plan>,
}

#[derive(Default)]
struct Cmd {
    take: Option<Take>,
    seek: Option<f64>,
    play: Option<bool>,
    quit: bool,
}

struct Shared {
    cmd: Mutex<Cmd>,
    cv: Condvar,
    pos: AtomicU64,
    playing: AtomicBool,
    /// Ses hazırlanıyor
    busy: AtomicBool,
    gain: AtomicU32,
    /// Görüntü ve en boy oranı
    view: Mutex<Option<(ID3D11ShaderResourceView, f32)>>,
    err: Mutex<Option<String>>,
    ctx: Context,
}

impl Shared {
    fn pending(&self) -> bool {
        let c = self.cmd.lock().unwrap();
        c.quit || c.take.is_some() || c.seek.is_some() || c.play.is_some()
    }
    fn set_pos(&self, t: f64) {
        self.pos.store(t.to_bits(), Release);
        self.ctx.request_repaint();
    }
}

/// Montajı dosyaya yazmadan oynatır.
struct Viewer {
    s: Arc<Shared>,
    th: Option<std::thread::JoinHandle<()>>,
}

impl Viewer {
    fn new(ctx: &Context, ui: &Gpu) -> Self {
        let s = Arc::new(Shared {
            cmd: Mutex::default(),
            cv: Condvar::new(),
            pos: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            gain: AtomicU32::new(0),
            view: Mutex::new(None),
            err: Mutex::new(None),
            ctx: ctx.clone(),
        });
        let (q, ui) = (s.clone(), ui.clone());
        let th = std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            // Arayüzün çizimiyle karışmasın diye kendi aygıtını kullanır
            let r = Gpu::new(None).and_then(|gpu| Worker { s: q.clone(), ui, gpu, take: None, show: None, pcm: None, sounds: Sounds::default() }.run());
            if let Err(e) = r {
                log(&format!("montaj önizlemesi: {e}"));
                *q.err.lock().unwrap() = Some(e);
                q.playing.store(false, Release);
                q.ctx.request_repaint();
            }
        });
        Self { s, th: Some(th) }
    }
    fn send(&self, f: impl FnOnce(&mut Cmd)) {
        f(&mut self.s.cmd.lock().unwrap());
        self.s.cv.notify_all();
    }
    fn pos(&self) -> f64 {
        f64::from_bits(self.s.pos.load(Acquire))
    }
    fn seek(&self, t: f64) {
        self.send(|c| {
            c.seek = Some(t);
            self.s.set_pos(t);
        });
    }
    fn play(&self, on: bool) {
        self.send(|c| c.play = Some(on));
    }
    fn wants_play(&self) -> bool {
        self.s.cmd.lock().unwrap().play.unwrap_or_else(|| self.s.playing.load(Acquire))
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.send(|c| c.quit = true);
        if let Some(t) = self.th.take() {
            let _ = t.join();
        }
    }
}

struct Worker {
    s: Arc<Shared>,
    ui: Gpu,
    gpu: Gpu,
    take: Option<Take>,
    /// Çizici, arayüzle paylaşılan doku ve yönü
    show: Option<(Show, ID3D11Texture2D, bool)>,
    pcm: Option<Arc<Vec<f32>>>,
    sounds: Sounds,
}

impl Worker {
    /// Arayüzün aygıtından da görünen doku
    fn screen(&self, size: (u32, u32)) -> Res<ID3D11Texture2D> {
        unsafe {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            self.gpu.texture(size.0, size.1, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE)?.GetDesc(&mut d);
            d.MiscFlags = D3D11_RESOURCE_MISC_SHARED.0 as u32;
            let mut t = None;
            self.gpu.dev.CreateTexture2D(&d, None, Some(&mut t)).ctx(tr!("önizleme", "preview"))?;
            let t = t.unwrap();
            let h = t.cast::<IDXGIResource>().and_then(|r| r.GetSharedHandle()).ctx(tr!("önizleme", "preview"))?;
            let mut o: Option<ID3D11Texture2D> = None;
            self.ui.dev.OpenSharedResource(h, &mut o).ctx(tr!("önizleme", "preview"))?;
            *self.s.view.lock().unwrap() = Some((srv(&self.ui, &o.unwrap())?, size.0 as f32 / size.1 as f32));
            Ok(t)
        }
    }

    fn draw(&mut self, t: f64, ahead: bool) -> Res<()> {
        let Some(k) = self.take.clone() else { return Ok(()) };
        if self.show.as_ref().is_none_or(|s| s.2 != k.look.vertical) {
            self.show = None;
            let size = canvas(720, k.look.vertical);
            self.show = Some((Show::new(&self.gpu, size, k.look.vertical)?, self.screen(size)?, k.look.vertical));
        }
        let (show, tex, _) = self.show.as_mut().unwrap();
        show.draw(&k.parts, &k.look, &k.plan, t, 0.5 / FPS, ahead)?;
        unsafe {
            self.gpu.ctx.CopyResource(&*tex, show.out());
            self.gpu.ctx.Flush();
        }
        self.s.ctx.request_repaint();
        Ok(())
    }

    fn run(mut self) -> Res<()> {
        loop {
            let (take, seek, play) = {
                let mut c = self.s.cmd.lock().unwrap();
                while !(c.quit || c.take.is_some() || c.seek.is_some() || c.play.is_some()) {
                    c = self.s.cv.wait(c).unwrap();
                }
                if c.quit {
                    return Ok(());
                }
                (c.take.take(), c.seek.take(), c.play.take())
            };
            let was = self.s.playing.load(Acquire);
            if take.is_some() {
                self.take = take;
                self.pcm = None;
            }
            let Some(total) = self.take.as_ref().map(|t| t.plan.total) else { continue };
            let mut t = seek.unwrap_or_else(|| f64::from_bits(self.s.pos.load(Acquire))).clamp(0.0, total);
            let on = play.unwrap_or(was);
            if on && t >= total - 0.05 {
                t = 0.0;
            }
            if !self.s.pending() {
                self.s.set_pos(t);
            }
            self.s.playing.store(on, Release);
            // Bir klip okunamasa da ekran kapanmaz; o sahne çıkarılabilir
            let r = self.draw(t.min(total - 0.5 / FPS), on).and_then(|()| if on { self.play(t, total) } else { Ok(true) });
            *self.s.err.lock().unwrap() = r.as_ref().err().cloned();
            if !matches!(r, Ok(true)) {
                self.s.playing.store(false, Release);
            }
            if let Err(e) = r {
                log(&format!("montaj önizlemesi: {e}"));
                self.show = None;
            }
            self.s.ctx.request_repaint();
        }
    }

    /// `true`: komut geldiği için kesildi, `false`: sona ulaştı.
    fn play(&mut self, from: f64, total: f64) -> Res<bool> {
        let k = self.take.clone().unwrap();
        let pcm = match &self.pcm {
            Some(p) => p.clone(),
            None => {
                self.s.busy.store(true, Release);
                let s = self.s.clone();
                let r = sound(&k.parts, &k.look, k.heard.as_deref(), &k.plan, &mut self.sounds, &|| if s.pending() { Err(tr!("yarıda", "interrupted").into()) } else { Ok(()) });
                self.s.busy.store(false, Release);
                if self.s.pending() {
                    return Ok(true);
                }
                let p = Arc::new(r?);
                self.pcm = Some(p.clone());
                p
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let audio = {
            let (stop, s) = (stop.clone(), self.s.clone());
            std::thread::spawn(move || {
                let r = pump(&[(from, total)], &mut |_| Ok(()), &mut |p, b| {
                    let v = pcm.get(p as usize * 2..).unwrap_or_default();
                    let n = v.len().min(b.len());
                    b[..n].copy_from_slice(&v[..n]);
                    Ok(())
                }, &stop, &s.gain, &tx);
                if let Err(e) = r {
                    log(&format!("montaj sesi: {e}"));
                }
            })
        };
        let began = Instant::now();
        let start = loop {
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(t) => break t,
                Err(RecvTimeoutError::Timeout) if began.elapsed() < Duration::from_millis(800) && !self.s.pending() => {}
                Err(_) => break Instant::now(),
            }
        };
        // Windows varsayılanda 15 ms aralıkla uyandırır; kareler düzensiz akardı
        unsafe { timeBeginPeriod(1) };
        let r = self.frames(from, total, start);
        unsafe { timeEndPeriod(1) };
        stop.store(true, Release);
        let _ = audio.join();
        r
    }

    fn frames(&mut self, from: f64, total: f64, start: Instant) -> Res<bool> {
        let mut n = (from * FPS).ceil() as i64;
        loop {
            let t = n as f64 / FPS;
            let due = start + Duration::from_secs_f64((t.min(total) - from).max(0.0));
            let mut c = self.s.cmd.lock().unwrap();
            loop {
                if c.quit || c.take.is_some() || c.seek.is_some() || c.play.is_some() {
                    return Ok(true);
                }
                let now = Instant::now();
                if now >= due {
                    break;
                }
                c = self.s.cv.wait_timeout(c, due - now).unwrap().0;
            }
            self.s.set_pos(t.min(total));
            drop(c);
            if t >= total - 0.25 / FPS {
                return Ok(false);
            }
            #[cfg(feature = "uitest")]
            let t0 = Instant::now();
            self.draw(t, true)?;
            #[cfg(feature = "uitest")]
            println!("MONTAJ {t:.3} {:.1} {:.1}", t0.elapsed().as_secs_f64() * 1e3, due.elapsed().as_secs_f64() * 1e3);
            // Geç kalındıysa aradaki kareler atlanır, ses beklemez
            n = (n + 1).max(((from + start.elapsed().as_secs_f64()) * FPS) as i64);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Tune {
    Fast,
    Calm,
    None,
    File,
}

/// Seçilen klip: yolu, kaydedilmemiş düzenlemesi, kalıcı ayarları
type Picked = (PathBuf, Option<Edit>, Meta);
type Task<T> = Option<(Arc<Progress>, Receiver<Res<T>>)>;

/// En iyiden başlayarak klipler ve seçilme nedenleri
type Order = Vec<(usize, Vec<Why>)>;

/// Arka planda çalışan iş; bırakılınca iptal edilir
fn task<T: Send + 'static>(ctx: &Context, f: impl FnOnce(&Progress) -> Res<T> + Send + 'static) -> Task<T> {
    let pr = Arc::new(Progress::default());
    let (tx, rx) = channel();
    let (p, c) = (pr.clone(), ctx.clone());
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let _ = tx.send(f(&p));
        c.request_repaint();
    });
    Some((pr, rx))
}

pub struct Montage {
    clips: Vec<Picked>,
    /// Haftanın en iyileri: `clips` ile aynı sırada bilinenler; elle seçilen montajda boş
    known: Vec<Known>,
    order: Order,
    /// Sıralamanın başından kaç klip girsin
    count: usize,
    look: Look,
    tune: Tune,
    file: Option<PathBuf>,
    /// Saniye; 0 = klip sayısına göre
    length: u32,
    name: String,
    parts: Option<Arc<Vec<Part>>>,
    loading: Task<(Vec<Part>, Order)>,
    heard: Option<(PathBuf, Arc<Beats>)>,
    hearing: Task<Beats>,
    err: Option<String>,
    scenes: Vec<Scene>,
    history: Vec<Vec<Scene>>,
    at: usize,
    /// Kullanıcı sahnelere dokundu; ayar değişince baştan önerilmez
    touched: bool,
    sel: usize,
    plan: Arc<Plan>,
    sent: Option<(Look, Vec<Scene>, bool)>,
    view: Option<Viewer>,
    silent: bool,
    thumbs: HashMap<(usize, i64), Option<TextureHandle>>,
    want: Option<Sender<((usize, i64), PathBuf, f64)>>,
    got: Option<Receiver<((usize, i64), ColorImage)>>,
    /// Sürüklenen sahne kartı
    moving: Option<usize>,
    /// An çubuğu sürüklenirken oynatma durur, bırakınca sahne baştan oynar
    scrub: bool,
}

impl Drop for Montage {
    fn drop(&mut self) {
        self.stop_tasks();
    }
}

impl Montage {
    fn new(clips: Vec<Picked>, old: Option<&Montage>) -> Self {
        let look = Look { style: Style::Plain, music: Music::None, vertical: false, game: 1.0, voices: false, title: String::new() };
        Self {
            clips,
            known: vec![],
            order: vec![],
            count: 0,
            // Beğenilen ayarlar sonraki montajda da gelir
            look: old.map_or(look, |o| Look { title: String::new(), ..o.look.clone() }),
            tune: old.map_or(Tune::None, |o| o.tune),
            file: old.and_then(|o| o.file.clone()),
            length: old.map_or(0, |o| o.length),
            heard: old.and_then(|o| o.heard.clone()),
            name: tr!("Montaj", "Montage").into(),
            parts: None,
            loading: None,
            hearing: None,
            err: None,
            scenes: vec![],
            history: vec![],
            at: 0,
            touched: false,
            sel: 0,
            plan: Arc::default(),
            sent: None,
            view: None,
            silent: std::env::var_os("RUSTMOMENT_BACKGROUND").is_some() && std::env::var_os("RUSTMOMENT_OUT").is_none(),
            thumbs: HashMap::new(),
            want: None,
            got: None,
            moving: None,
            scrub: false,
        }
    }

    fn stop_tasks(&mut self) {
        for p in [self.loading.take().map(|t| t.0), self.hearing.take().map(|t| t.0)].into_iter().flatten() {
            p.cancel.store(true, Relaxed);
        }
    }

    /// Ekran kapanınca oynatıcı ve resimler bırakılır; sahneler ve ayarlar kalır.
    fn rest(&mut self) {
        self.stop_tasks();
        self.view = None;
        self.sent = None;
        self.thumbs.clear();
        (self.want, self.got) = (None, None);
    }

    pub fn set_music(&mut self, p: PathBuf) {
        self.file = Some(p);
        self.tune = Tune::File;
    }

    /// Montaja giren klipler, çekiliş sırasıyla
    fn chosen(&self) -> Vec<usize> {
        let mut v: Vec<usize> = match &self.parts {
            Some(p) if self.known.is_empty() => (0..p.len()).collect(),
            _ => self.order.iter().take(self.count).map(|o| o.0).collect(),
        };
        v.sort_unstable();
        v
    }

    fn why(&self, clip: usize) -> String {
        let v = self.order.iter().find(|o| o.0 == clip).map(|o| o.1.iter().take(3).map(|w| w.label()).collect::<Vec<_>>()).unwrap_or_default();
        v.join(" · ")
    }

    fn beats(&self) -> Option<Arc<Beats>> {
        match (&self.look.music, &self.heard) {
            (Music::File(p), Some((q, b))) if p == q => Some(b.clone()),
            _ => None,
        }
    }

    fn ready(&self) -> bool {
        !self.scenes.is_empty() && self.hearing.is_none() && (self.tune != Tune::File || self.file.is_some())
    }

    fn poll(&mut self, app: &App) {
        let ctx = &app.ctx;
        if self.parts.is_none() && self.loading.is_none() && self.err.is_none() {
            let (clips, known) = (self.clips.clone(), self.known.clone());
            self.loading = task(ctx, move |pr| {
                let mut list = clips.into_iter().map(|(p, draft, meta)| {
                    let i = probe(&p).map_err(|e| format!("{}: {e}", p.file_stem().unwrap_or_default().to_string_lossy()))?;
                    let e = draft.unwrap_or_else(|| {
                        let mut e = Edit::new(&i);
                        meta.apply(&mut e, i.duration);
                        e
                    });
                    Ok((p, e, i))
                });
                if known.is_empty() {
                    return Ok((analyse(list.collect::<Res<Vec<_>>>()?, pr)?, vec![]));
                }
                // Açılamayan bir klip bütün haftayı durdurmasın
                let (list, known): (Vec<_>, Vec<_>) = list.by_ref().zip(known).filter_map(|(l, k)| l.map_err(|e| log(&format!("haftanın en iyileri: {e}"))).ok().map(|l| (l, k))).unzip();
                let all = study(list, true, pr);
                pr.check()?;
                let (parts, known): (Vec<_>, Vec<_>) = all.into_iter().zip(known).filter_map(|(p, k)| p.map_err(|e| log(&format!("haftanın en iyileri: {e}"))).ok().map(|p| (p, k))).unzip();
                if parts.is_empty() {
                    return Err(tr!("Kliplerin hiçbiri açılamadı", "None of the clips could be opened").into());
                }
                let look: Vec<_> = known.into_iter().zip(parts.iter().map(|p: &Part| p.learned.clone())).collect();
                let order = rank(&look);
                Ok((parts, order))
            });
        }
        if let Some(r) = self.loading.as_ref().and_then(|t| t.1.try_recv().ok()) {
            self.loading = None;
            match r {
                Ok((p, order)) => {
                    if self.count == 0 && !order.is_empty() {
                        // Kırpılmış klipler tam uzunluğuyla girer; uzunlarsa az kliple başlanır
                        let secs: f64 = order.iter().take(10).map(|o| &p[o.0]).map(|p| if p.trimmed() { p.edit.duration() } else { 6.0 }).sum();
                        self.count = if secs > 180.0 { 5 } else { 10 };
                    }
                    self.order = order;
                    self.parts = Some(Arc::new(p));
                }
                Err(e) => self.err = Some(e),
            }
        }
        self.look.music = match (self.tune, &self.file) {
            (Tune::Fast, _) => Music::Fast,
            (Tune::Calm, _) => Music::Calm,
            (Tune::File, Some(p)) => Music::File(p.clone()),
            _ => Music::None,
        };
        if let Music::File(p) = self.look.music.clone() {
            if self.heard.as_ref().is_none_or(|h| h.0 != p) && self.hearing.is_none() {
                self.hearing = task(ctx, move |pr| hear(&p, pr));
            }
        }
    }

    /// Dinlenen müzik bittiyse yerine koyar; açılamadıysa nedenini verir.
    fn heard(&mut self) -> Option<String> {
        let r = self.hearing.as_ref()?.1.try_recv().ok()?;
        self.hearing = None;
        match r {
            Ok(b) => self.heard = self.file.clone().map(|f| (f, Arc::new(b))),
            Err(e) => {
                (self.file, self.tune) = (None, Tune::None);
                return Some(e);
            }
        }
        None
    }

    /// Ayar ya da sahne değiştiyse planı yeniler ve oynatıcıya verir.
    fn sync(&mut self, app: &App, down: bool) {
        let Some(parts) = self.parts.clone() else { return };
        if self.hearing.is_some() {
            return;
        }
        let heard = self.beats();
        let new = self.sent.as_ref().is_none_or(|s| s.0 != self.look || s.1 != self.scenes || s.2 != self.touched);
        if new {
            if self.scenes.is_empty() || !self.touched && self.sent.as_ref().is_some_and(|s| s.0.style != self.look.style || s.0.music != self.look.music || s.2) {
                self.scenes = suggest(&parts, &self.chosen(), &self.look, heard.as_deref(), self.length);
            }
            self.plan = Arc::new(Plan::new(&parts, &self.look, heard.as_deref(), &self.scenes));
            self.sel = self.sel.min(self.scenes.len() - 1);
            let first = self.view.is_none();
            let v = self.view.get_or_insert_with(|| Viewer::new(&app.ctx, &app.gpu));
            let t = Take { parts, look: self.look.clone(), heard, plan: self.plan.clone() };
            v.send(|c| {
                c.take = Some(t);
                if first {
                    c.play = Some(true);
                }
            });
            self.sent = Some((self.look.clone(), self.scenes.clone(), self.touched));
        }
        if !down && self.history.get(self.at) != Some(&self.scenes) {
            self.history.truncate(self.at + 1);
            self.history.push(self.scenes.clone());
            self.at = self.history.len() - 1;
        }
    }

    fn restore(&mut self, i: usize) {
        if let Some(s) = self.history.get(i) {
            self.scenes = s.clone();
            self.at = i;
            self.touched = true;
            self.sel = self.sel.min(self.scenes.len() - 1);
        }
    }

    /// Sahneyi seçer ve başından oynatır.
    fn select(&mut self, i: usize) {
        self.sel = i;
        if let (Some(v), Some(s)) = (&self.view, self.plan.shots.get(i)) {
            v.seek(s.start);
            v.play(true);
        }
    }

    /// Sahne listesini değiştirir, planı hemen yeniler ve `sel` sahnesini oynatır.
    fn change(&mut self, app: &App, sel: usize, f: impl FnOnce(&mut Vec<Scene>)) {
        f(&mut self.scenes);
        self.touched = true;
        self.sel = sel;
        self.sync(app, false);
        self.select(self.sel);
    }

    /// Klibin montajda olmayan sıradaki en iyi anı
    fn unused(&self, i: usize) -> Option<f64> {
        let s = self.scenes.get(i)?;
        let m = &self.parts.as_ref()?[s.clip].moments;
        let free = |t: f64| self.scenes.iter().all(|o| o.clip != s.clip || (o.at - t).abs() > 1.0);
        let k = m.iter().position(|x| (x.0 - s.at).abs() <= 1.0).map_or(0, |k| k + 1);
        (0..m.len()).map(|n| m[(k + n) % m.len()].0).find(|&t| free(t))
    }

    fn toggle_play(&self) {
        if let Some(v) = &self.view {
            v.play(!v.wants_play());
        }
    }

    fn keys(&mut self, ctx: &Context, app: &mut App) -> bool {
        if ctx.wants_keyboard_input() || Popup::is_any_open(ctx) {
            return false;
        }
        let k = |k| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        if k(Key::Escape) {
            return true;
        }
        if space_pressed(ctx) {
            self.toggle_play();
        }
        if k(Key::M) {
            self.silent = !self.silent;
        }
        if k(Key::Delete) {
            self.remove(app);
        }
        if k(Key::ArrowLeft) && self.sel > 0 {
            self.select(self.sel - 1);
        }
        if k(Key::ArrowRight) && self.sel + 1 < self.scenes.len() {
            self.select(self.sel + 1);
        }
        let c = |k| ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, k));
        if c(Key::Z) && self.at > 0 {
            self.restore(self.at - 1);
        }
        if c(Key::Y) {
            self.restore(self.at + 1);
        }
        false
    }

    fn remove(&mut self, app: &App) {
        if self.scenes.len() > 1 {
            let i = self.sel;
            self.change(app, i.min(self.scenes.len() - 2), |v| {
                v.remove(i);
            });
        }
    }

    /// `true`: ekran kapansın
    pub fn ui(&mut self, ctx: &Context, app: &mut App) -> bool {
        if let Some(e) = self.heard() {
            app.note(e, true);
        }
        self.poll(app);
        let mut close = false;
        if app.dialog.is_none() {
            close = self.keys(ctx, app);
        }
        if let Some(v) = &self.view {
            let g = if self.silent { 0.0 } else { app.cfg.preview_volume * app.cfg.preview_volume };
            v.s.gain.store(g.to_bits(), Release);
            if let Some((s, _)) = &*v.s.view.lock().unwrap() {
                app.natives.insert(TEX, s.clone());
            }
            // Oynarken seçim çizgiyi izler
            if v.s.playing.load(Acquire) && !v.s.pending() && !self.scrub && self.moving.is_none() {
                self.sel = self.plan.index(v.pos(), 0.5 / FPS);
            }
        }
        TopBottomPanel::top("ust").exact_height(56.0).show_separator_line(false).frame(Frame::NONE.fill(BG).inner_margin(Margin { left: 12, right: 18, top: 0, bottom: 0 })).show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                close |= button(ui, ic::BACK, tr!("Klipler", "Clips"), None, true).on_hover_text(tr!("Kliplere dön (Esc); sahneler kaybolmaz", "Back to clips (Esc); your scenes are kept")).clicked();
                ui.add_space(6.0);
                ui.label(strong(if self.known.is_empty() { tr!("Montaj", "Montage") } else { tr!("Haftanın en iyileri", "Best of the week") }, 16.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let ok = self.ready() && app.job.is_none() && !self.name.trim().is_empty();
                    if button(ui, ic::SAVE, tr!("Montajı oluştur", "Create montage"), Some(ACCENT), ok).on_hover_text(tr!("Önizlemede gördüğünü video dosyası yapar", "Turns what you see in the preview into a video file")).clicked() {
                        self.save(app);
                        close = true;
                    }
                });
            });
        });
        TopBottomPanel::bottom("sahneler")
            .exact_height(276.0)
            .show_separator_line(false)
            .frame(Frame::NONE.fill(PANEL).corner_radius(CornerRadius { nw: 16, ne: 16, sw: 0, se: 0 }).inner_margin(Margin { left: 14, right: 16, top: 6, bottom: 8 }))
            .show(ctx, |ui| {
                self.transport(ui, app);
                if self.parts.is_some() && !self.plan.shots.is_empty() {
                    self.strip(ui, app);
                    self.tools(ui, app);
                }
            });
        SidePanel::right("ozellik").exact_width(330.0).resizable(false).show_separator_line(false).frame(Frame::NONE.fill(BG).inner_margin(Margin { left: 6, right: 14, top: 0, bottom: 10 })).show(ctx, |ui| self.settings(ui, app));
        CentralPanel::default().frame(Frame::NONE.fill(BG).inner_margin(Margin { left: 14, right: 6, top: 0, bottom: 12 })).show(ctx, |ui| self.preview(ui));
        self.sync(app, ctx.input(|i| i.pointer.any_down()));
        close
    }

    fn save(&mut self, app: &mut App) {
        let Some(parts) = self.parts.clone() else { return };
        self.view = None;
        let dir = Path::new(&app.cfg.clips_dir).join(tr!("Montaj", "Montage"));
        let (look, heard, scenes, name) = (self.look.clone(), self.beats(), self.scenes.clone(), self.name.clone());
        app.picked = None;
        app.run_job(tr!("Montaj hazırlanıyor", "Creating montage"), move |pr| {
            std::fs::create_dir_all(&dir).map_err(|e| trf!("Klasör açılamadı: {e}", "Could not open the folder: {e}"))?;
            let out = unique_path(&dir, &sanitize(&name), "mp4");
            make(&parts, &look, heard.as_deref(), &scenes, &out, pr)?;
            Ok(trf!("Montaj hazır: {}", "Montage ready: {}", out.file_stem().unwrap_or_default().to_string_lossy()))
        });
    }

    fn preview(&mut self, ui: &mut Ui) {
        let area = ui.available_rect_before_wrap();
        let aspect = self.view.as_ref().and_then(|v| v.s.view.lock().unwrap().as_ref().map(|x| x.1));
        let k = aspect.unwrap_or(if self.look.vertical { 9.0 / 16.0 } else { 16.0 / 9.0 });
        let w = area.width().min(area.height() * k);
        let r = Rect::from_center_size(area.center(), vec2(w, w / k));
        let p = ui.painter();
        p.rect_filled(r, 12, INPUT);
        if aspect.is_some() {
            p.add(epaint::RectShape::filled(r, 12, Color32::WHITE).with_texture(TextureId::User(TEX), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))));
        }
        let wait = |t: &str, f: Option<f32>| {
            let c = r.center();
            p.rect_filled(Rect::from_center_size(c, vec2(250.0, 64.0)), 12, Color32::from_black_alpha(190));
            p.text(c - vec2(0.0, 9.0), Align2::CENTER_CENTER, t, FontId::new(14.0, semi()), TEXT);
            let bar = Rect::from_center_size(c + vec2(0.0, 15.0), vec2(210.0, 6.0));
            p.rect_filled(bar, 3, CARD_HI);
            let k = match f {
                Some(f) => bar.with_max_x(bar.left() + bar.width() * f),
                None => {
                    let x = ((ui.input(|i| i.time) / 1.1).fract() * 1.4 - 0.4) as f32;
                    Rect::from_min_size(bar.min + vec2(bar.width() * x, 0.0), vec2(bar.width() * 0.4, 6.0)).intersect(bar)
                }
            };
            p.rect_filled(k, 3, ACCENT);
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        };
        let err = self.err.clone().or_else(|| self.view.as_ref().and_then(|v| v.s.err.lock().unwrap().clone()));
        if let Some(e) = err {
            let g = p.layout(e, FontId::new(14.0, semi()), TEXT, r.width() - 60.0);
            let b = Rect::from_center_size(r.center(), g.size());
            p.rect_filled(b.expand(16.0), 12, Color32::from_black_alpha(200));
            p.galley(b.min, g, TEXT);
        } else if let Some((pr, _)) = &self.loading {
            wait(if self.known.is_empty() { tr!("Kliplerin iyi anları aranıyor", "Looking for the best moments") } else { tr!("Haftanın klipleri inceleniyor", "Going through this week's clips") }, Some(pr.permille.load(Relaxed) as f32 / 1000.0));
        } else if self.hearing.is_some() {
            wait(tr!("Müziğin ritmi bulunuyor", "Finding the beat of the music"), None);
        } else if self.view.as_ref().is_some_and(|v| v.s.busy.load(Acquire)) {
            wait(tr!("Ses hazırlanıyor", "Preparing audio"), None);
        }
        let b = ui.interact(r, ui.id().with("onizleme"), Sense::click());
        if b.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) && !Popup::is_any_open(ui.ctx()) {
            self.toggle_play();
        }
    }

    fn transport(&mut self, ui: &mut Ui, app: &mut App) {
        let (all, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
        let on = self.view.as_ref().is_some_and(Viewer::wants_play);
        let mut b = |n: f32, g: Glyph, tip: &str| round_button(ui, pos2(all.center().x + n * 44.0, all.center().y), if n == 0.0 { 20.0 } else { 16.0 }, g, tip).clicked();
        if b(-1.0, Glyph::Skip(false, true), tr!("Önceki sahne (←)", "Previous scene (←)")) {
            self.select(self.sel.saturating_sub(1));
        }
        if b(0.0, Glyph::Play(on), tr!("Oynat / duraklat (Boşluk)", "Play / pause (Space)")) {
            self.toggle_play();
        }
        if b(1.0, Glyph::Skip(true, true), tr!("Sonraki sahne (→)", "Next scene (→)")) && self.sel + 1 < self.scenes.len() {
            self.select(self.sel + 1);
        }
        enter(ui, all, Layout::left_to_right(Align::Center), |ui| {
            let pos = self.view.as_ref().map_or(0.0, Viewer::pos);
            ui.label(strong(format!("{} / {}", fmt_time(pos), fmt_time(self.plan.total)), 14.0));
            ui.add_space(4.0);
            ui.label(dim(trf!("{} sahne", "Scenes: {}", self.scenes.len())));
            ui.add_space(6.0);
            if icon_button(ui, ic::UNDO, tr!("Geri al (Ctrl+Z)", "Undo (Ctrl+Z)"), self.at > 0).clicked() {
                self.restore(self.at - 1);
            }
            if icon_button(ui, ic::REDO, tr!("Yinele (Ctrl+Y)", "Redo (Ctrl+Y)"), self.at + 1 < self.history.len()).clicked() {
                self.restore(self.at + 1);
            }
        });
        enter(ui, all, Layout::right_to_left(Align::Center), |ui| {
            let v = &mut app.cfg.preview_volume;
            if slider(ui, v, 0.0..=1.0, 1.0, 110.0, Color32::WHITE).changed() {
                self.silent = false;
            }
            let quiet = self.silent || *v <= 0.0;
            if icon_button(ui, if quiet { ic::MUTE } else { ic::VOLUME }, tr!("Önizlemenin sesi (M)", "Preview volume (M)"), true).clicked() {
                self.silent = !self.silent;
            }
            if self.touched && button(ui, ic::REFRESH, tr!("Baştan seç", "Pick again"), None, true).on_hover_text(tr!("Sahneleri program yeniden seçsin", "Let the app choose the scenes again")).clicked() {
                self.touched = false;
            }
        });
    }

    /// Sahnenin vurucu anından küçük resim; hazır değilse arka planda alınır
    fn thumb(&mut self, app: &App, s: &Scene) -> Option<TextureId> {
        let parts = self.parts.as_ref()?;
        if self.want.is_none() {
            let (want, jobs) = channel::<((usize, i64), PathBuf, f64)>();
            let (tx, got) = channel();
            let (g, c) = (app.gpu.clone(), app.ctx.clone());
            std::thread::spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                for (k, p, t) in jobs {
                    if let Ok(i) = Grabber::new(&g, &p, (320, 180)).and_then(|mut g| g.grab_exact(t, 0.02)) {
                        if tx.send((k, to_color(&i))).is_err() {
                            return;
                        }
                        c.request_repaint();
                    }
                }
            });
            (self.want, self.got) = (Some(want), Some(got));
        }
        while let Some((k, i)) = self.got.as_ref().and_then(|g| g.try_recv().ok()) {
            self.thumbs.insert(k, Some(app.ctx.load_texture("sahne", i, TextureOptions::LINEAR)));
        }
        let k = (s.clip, (s.at * 10.0) as i64);
        if let Some(t) = self.thumbs.get(&k) {
            return t.as_ref().map(TextureHandle::id);
        }
        if !self.scrub {
            self.thumbs.insert(k, None);
            let p = &parts[s.clip];
            // Klibin tam sonunda kare yoktur
            let _ = self.want.as_ref()?.send((k, p.path.clone(), s.at.min(p.info.duration - 0.15).max(0.0)));
        }
        None
    }

    /// Sahne kartları: tıkla izle, sürükle yer değiştir
    fn strip(&mut self, ui: &mut Ui, app: &App) {
        let on = self.view.as_ref().is_some_and(|v| v.s.playing.load(Acquire));
        let pos = self.view.as_ref().map_or(0.0, Viewer::pos);
        let (mut go, mut drop) = (None, None);
        ui.style_mut().always_scroll_the_only_direction = true;
        ScrollArea::horizontal().id_salt("serit").auto_shrink([false, true]).scroll_source(scroll_area::ScrollSource { drag: false, ..Default::default() }).show(ui, |ui| {
            let step = CARD_W + 8.0;
            let n = self.scenes.len();
            let (all, _) = ui.allocate_exact_size(vec2(n as f32 * step, CARD_H + 12.0), Sense::hover());
            let mouse = ui.input(|i| i.pointer.latest_pos());
            for i in 0..n {
                let r = Rect::from_min_size(all.min + vec2(i as f32 * step + 2.0, 4.0), vec2(CARD_W, CARD_H));
                if !ui.is_rect_visible(r) {
                    continue;
                }
                let resp = sure(ui.interact(r, ui.id().with(("sahne", i)), Sense::click_and_drag()));
                resp.widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, i == self.sel, trf!("Sahne {}", "Scene {}", i + 1)));
                if resp.drag_started() {
                    self.moving = Some(i);
                }
                if resp.drag_stopped() {
                    if let (Some(m), Some(_)) = (mouse, self.moving.take()) {
                        let to = (((m.x - all.left()) / step + 0.5).floor().max(0.0) as usize).min(n);
                        if to != i && to != i + 1 {
                            drop = Some((i, to));
                        }
                    }
                }
                if resp.clicked() && drop.is_none() {
                    go = Some(i);
                }
                let s = self.scenes[i].clone();
                let tex = self.thumb(app, &s);
                let p = ui.painter().with_clip_rect(ui.clip_rect());
                let fade = if self.moving == Some(i) { 0.45 } else { 1.0 };
                p.rect_filled(r, 9, INPUT);
                if let Some(t) = tex {
                    p.add(epaint::RectShape::filled(r, 9, Color32::WHITE.gamma_multiply(fade)).with_texture(t, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))));
                }
                let tag = |at: Pos2, a: Align2, t: String| {
                    let g = p.layout_no_wrap(t, FontId::new(12.0, semi()), TEXT);
                    let b = a.anchor_size(at, g.size() + vec2(10.0, 4.0));
                    p.rect_filled(b, 6, Color32::from_black_alpha(170));
                    p.galley(b.min + vec2(5.0, 2.0), g, TEXT);
                };
                tag(r.left_top() + vec2(5.0, 5.0), Align2::LEFT_TOP, (i + 1).to_string());
                let q = &self.plan.shots.get(i);
                if let Some(q) = q {
                    tag(r.right_bottom() - vec2(5.0, 5.0), Align2::RIGHT_BOTTOM, trf!("{:.1} sn", "{:.1} s", q.len));
                    if i == self.sel {
                        let k = ((pos - q.start) / q.len).clamp(0.0, 1.0) as f32;
                        p.rect_filled(Rect::from_min_max(pos2(r.left() + 4.0, r.bottom() + 3.0), pos2(r.left() + 4.0 + (r.width() - 8.0) * k, r.bottom() + 6.0)), 2, Color32::WHITE);
                    }
                }
                let sel = hot(ui.ctx(), resp.id, i == self.sel, 0.14);
                let over = hot(ui.ctx(), resp.id.with("ust"), resp.hovered(), 0.14);
                p.rect_stroke(r, 9, Stroke::new(1.0 + 1.5 * sel, LINE.lerp_to_gamma(TEXT, 0.4 * over).lerp_to_gamma(ACCENT, sel)), StrokeKind::Outside);
                if i == self.sel && on && !r.is_negative() {
                    let c = ui.clip_rect();
                    if r.left() < c.left() || r.right() > c.right() {
                        ui.scroll_to_rect(r.expand(step), None);
                    }
                }
                if self.moving.is_none() {
                    let name = self.parts.as_ref().map(|c| c[s.clip].path.file_stem().unwrap_or_default().to_string_lossy().into_owned()).unwrap_or_default();
                    let why = self.why(s.clip);
                    let name = if why.is_empty() { name } else { format!("{name}\n{why}") };
                    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(trf!("{name}\nTıkla: izle · Sürükle: yerini değiştir", "{name}\nClick: watch · Drag: move"));
                }
            }
            if let (Some(_), Some(m)) = (self.moving, mouse) {
                let to = ((m.x - all.left()) / step + 0.5).floor().clamp(0.0, n as f32);
                let x = all.left() + to * step - 2.0;
                ui.painter().rect_filled(Rect::from_min_max(pos2(x - 1.5, all.top()), pos2(x + 1.5, all.top() + CARD_H + 8.0)), 2, Color32::WHITE);
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            }
        });
        if let Some((i, to)) = drop {
            let to = if to > i { to - 1 } else { to };
            self.change(app, to, |v| {
                let s = v.remove(i);
                v.insert(to, s);
            });
        } else if let Some(i) = go {
            self.select(i);
        }
    }

    /// Seçili sahnenin araçları ve klipteki yeri
    fn tools(&mut self, ui: &mut Ui, app: &App) {
        let Some(parts) = self.parts.clone() else { return };
        let i = self.sel;
        let (Some(s), Some(q)) = (self.scenes.get(i).cloned(), self.plan.shots.get(i).cloned()) else { return };
        let c = &parts[s.clip];
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(strong(trf!("Sahne {}", "Scene {}", i + 1), 14.0));
            ui.add_space(4.0);
            let other = self.unused(i);
            if s.size == 0 {
                ui.label(dim(tr!("Kırptığın hâliyle giriyor", "Used the way you trimmed it")));
                ui.add_space(4.0);
            } else {
                if button(ui, ic::REFRESH, tr!("Başka an", "Another moment"), None, other.is_some()).on_hover_text(tr!("Aynı klipten başka bir an koy", "Use another moment from the same clip")).clicked() {
                    self.change(app, i, |v| v[i].at = other.unwrap_or(s.at));
                }
                if button(ui, ic::ADD, tr!("Bu klipten sahne ekle", "Add scene from this clip"), None, other.is_some() && self.scenes.len() < 80).clicked() {
                    self.change(app, i + 1, |v| v.insert(i + 1, Scene { clip: s.clip, at: other.unwrap_or(s.at), size: 1 }));
                }
            }
            if button(ui, ic::DELETE, tr!("Çıkar", "Remove"), None, self.scenes.len() > 1).on_hover_text(tr!("Sahneyi montajdan çıkar (Delete); klip silinmez", "Remove the scene from the montage (Delete); the clip is not deleted")).clicked() {
                self.remove(app);
            }
            let why = self.why(s.clip);
            if !why.is_empty() {
                ui.add_space(6.0);
                ui.label(icon(ic::STAR_ON, 13.0).color(GOLD));
                ui.label(dim(why)).on_hover_text(tr!("Bu klip neden seçildi", "Why this clip was picked"));
            }
        });
        ui.add_space(2.0);
        // Klibin tamamı; parlak pencere montajda görünen bölümdür
        let (all, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), if s.size == 0 { Sense::hover() } else { Sense::click_and_drag() });
        let bar = all.shrink2(vec2(2.0, 5.0));
        let dur = c.info.duration.max(0.1);
        let x = |t: f64| bar.left() + (t / dur) as f32 * bar.width();
        let p = ui.painter();
        p.rect_filled(bar, 7, INPUT);
        for g in &c.edit.segments {
            p.rect_filled(Rect::from_x_y_ranges(x(g.0)..=x(g.1), bar.y_range()), 7, CARD_HI);
        }
        for m in &c.moments {
            p.circle_filled(pos2(x(m.0), bar.center().y), if m.1 { 3.5 } else { 2.5 }, if m.1 { ORANGE } else { DIM });
        }
        let w = Rect::from_x_y_ranges(x(q.from)..=x(q.from + q.len), bar.y_range()).expand2(vec2(0.0, 2.0));
        p.rect(w, 6, TRIM.gamma_multiply(0.45), Stroke::new(2.0_f32, TEXT), StrokeKind::Inside);
        if let Some(v) = &self.view {
            let t = v.pos() - q.start;
            if t >= 0.0 && t <= q.len {
                p.rect_filled(Rect::from_center_size(pos2(x(q.from + t), w.center().y), vec2(2.0, w.height())), 1, Color32::WHITE);
            }
        }
        if s.size == 0 {
            self.scrub = false;
            resp.on_hover_text(tr!("Bu klibi kırpmışsın; montajda tamamı görünür.\nDeğiştirmek için klibi açıp yeniden kırp", "You trimmed this clip, so all of it is shown in the montage.\nTo change it, open the clip and trim it again"));
            return;
        }
        if resp.dragged() || resp.is_pointer_button_down_on() {
            if let Some(m) = resp.interact_pointer_pos() {
                let t = ((m.x - bar.left()) / bar.width()).clamp(0.0, 1.0) as f64 * dur;
                // Kesilip atılan bölüme düşerse en yakın kalan yere
                let t = c.edit.segments.iter().map(|g| t.clamp(g.0, g.1)).min_by(|a, b| (a - t).abs().total_cmp(&(b - t).abs())).unwrap_or(t);
                self.scrub = true;
                self.touched = true;
                if let Some(v) = &self.view {
                    if v.wants_play() {
                        v.play(false);
                    }
                }
                if (self.scenes[i].at - t).abs() > 1e-3 {
                    self.scenes[i].at = t;
                    self.sync(app, true);
                    if let (Some(v), Some(q)) = (&self.view, self.plan.shots.get(i)) {
                        v.seek(q.start + q.hit);
                    }
                }
            }
        } else if std::mem::take(&mut self.scrub) {
            self.select(i);
        }
        resp.on_hover_cursor(CursorIcon::ResizeHorizontal).on_hover_text(tr!("Sürükle: klibin hangi anı görünsün?\nTuruncu noktalar hareketli anlar", "Drag to choose which part of the clip is shown.\nOrange dots mark active moments"));
    }

    fn settings(&mut self, ui: &mut Ui, app: &mut App) {
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            let head = |ui: &mut Ui, t: &str| {
                ui.add_space(6.0);
                ui.label(strong(t, 13.5));
            };
            ui.label(strong(tr!("Tarz", "Style"), 13.5));
            segmented(ui, &mut self.look.style, &[(Style::Plain, tr!("Sade", "Simple")), (Style::Cinema, tr!("Sinematik", "Cinematic"))]);
            ui.label(dim(match self.look.style {
                Style::Cinema => tr!("Sinema bantları ve yumuşak geçişler", "Cinema bars and soft transitions"),
                Style::Plain => tr!("Efektsiz; sahneler düz geçişle art arda gelir", "No effects; scenes follow each other with plain cuts"),
            }));
            head(ui, tr!("Müzik", "Music"));
            let mut pick = segmented(ui, &mut self.tune, &[(Tune::None, tr!("Yok", "None")), (Tune::File, tr!("Kendi müziğim", "My music")), (Tune::Fast, tr!("Hızlı", "Fast")), (Tune::Calm, tr!("Sakin", "Calm"))]) && self.tune == Tune::File && self.file.is_none();
            if self.tune == Tune::File {
                ui.horizontal(|ui| {
                    pick |= button(ui, ic::MUSIC, if self.file.is_some() { tr!("Değiştir", "Change") } else { tr!("Müzik seç…", "Choose music…") }, None, self.hearing.is_none()).clicked();
                    let name = self.file.as_ref().and_then(|f| f.file_name()).unwrap_or_default().to_string_lossy();
                    ui.add(Label::new(dim(name)).truncate());
                });
            }
            if pick {
                app.pick(Pick::Music);
            }
            let mut again = false;
            if self.order.len() > 5 {
                head(ui, tr!("Kaç klip girsin", "How many clips"));
                let all = self.order.len();
                let text: Vec<(usize, String)> = [5, 10, 20].into_iter().filter(|n| *n == 5 || all > *n / 2).map(|n| (n, n.min(all).to_string())).collect();
                let v: Vec<(usize, &str)> = text.iter().map(|t| (t.0, t.1.as_str())).collect();
                again = segmented(ui, &mut self.count, &v);
                ui.label(dim(trf!("Son 7 günün {} klibi arasından", "Out of {} clips from the last 7 days", self.known.len())));
            }
            // Kırpılmış klipler hep tam uzunluğuyla girer
            if self.parts.as_ref().is_some_and(|p| self.chosen().iter().all(|&i| p[i].trimmed())) {
                self.length = 0;
            } else if {
                head(ui, tr!("Uzunluk", "Length"));
                segmented(ui, &mut self.length, &[(0, tr!("Otomatik", "Auto")), (15, tr!("15 sn", "15 sec")), (30, tr!("30 sn", "30 sec")), (60, tr!("1 dk", "1 min"))])
            } {
                again = true;
            }
            if again {
                // Yeni uzunluk sahneleri baştan seçtirir; geri alınabilir
                self.touched = false;
                if let Some(s) = &mut self.sent {
                    s.2 = true;
                }
            }
            head(ui, tr!("Görüntü", "Orientation"));
            segmented(ui, &mut self.look.vertical, &[(false, tr!("Yatay 16:9", "Landscape 16:9")), (true, tr!("Dikey 9:16", "Portrait 9:16"))]);
            head(ui, tr!("Oyun sesi", "Game volume"));
            ui.horizontal(|ui| {
                let mut v = self.look.game * 100.0;
                slider(ui, &mut v, 0.0..=100.0, 100.0, 230.0, SES);
                self.look.game = v.round() / 100.0;
                amount(ui, trf!("%{v:.0}", "{v:.0}%"), 46.0);
            });
            ui.horizontal(|ui| {
                toggle(ui, &mut self.look.voices);
                ui.label(tr!("Mikrofon ve sohbet de duyulsun", "Include microphone and chat"));
            });
            head(ui, tr!("Açılış yazısı", "Opening title"));
            ui.add(TextEdit::singleline(&mut self.look.title).hint_text(tr!("Boş kalabilir", "Can be left empty")).char_limit(40).desired_width(280.0).margin(vec2(10.0, 8.0)));
            head(ui, tr!("Dosya adı", "File name"));
            ui.add(TextEdit::singleline(&mut self.name).desired_width(280.0).margin(vec2(10.0, 8.0)));
        });
    }
}

impl App {
    /// Son yedi günün klipleri, eskiden yeniye; bir oyun süzülmüşse yalnızca onunkiler
    pub fn week(&self) -> Vec<usize> {
        let since = SystemTime::now() - Duration::from_secs(7 * 86400);
        let c = &self.lib.clips;
        let made = tr!("Montaj", "Montage");
        let mut v: Vec<usize> = (0..c.len()).filter(|&i| {
            if c[i].time < since || c[i].game == made || !(self.filter.is_empty() || self.filter == made || c[i].game == self.filter) {
                return false;
            }
            let secs: f64 = match self.meta.kept(&c[i].path) {
                [] => c[i].dur,
                k => k.iter().map(|s| s.1 - s.0).sum(),
            };
            (2.0..=600.0).contains(&secs)
        }).collect();
        v.sort_by_key(|&i| c[i].time);
        v
    }

    /// Haftanın kliplerini inceletip en iyilerinden bir montaj önerir.
    pub fn open_week(&mut self) {
        const MOST: usize = 80;
        let mut v = self.week();
        // Çok klip varsa önce beğenilenler, sonra en yeniler incelenir
        if v.len() > MOST {
            let liked = |i: usize| { let m = self.meta.get(&self.lib.clips[i].path); m.fav || !m.shares.is_empty() || !m.kept().is_empty() };
            v.sort_by_key(|&i| std::cmp::Reverse((liked(i), self.lib.clips[i].time)));
            v.truncate(MOST);
            v.sort_by_key(|&i| self.lib.clips[i].time);
        }
        if v.is_empty() {
            return;
        }
        let clips: Vec<Picked> = v.iter().map(|&i| self.picked_clip(&self.lib.clips[i].path)).collect();
        if self.montage.as_ref().is_none_or(|m| m.clips != clips || m.known.is_empty()) {
            let known = v.iter().zip(&clips).map(|(&i, (_, draft, m))| {
                let c = &self.lib.clips[i];
                Known {
                    stem: c.name.clone(),
                    game: c.game.clone(),
                    end: c.time.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f64(),
                    dur: c.dur,
                    fav: m.fav,
                    shared: !m.shares.is_empty(),
                    edited: draft.is_some() || !m.kept().is_empty() || !m.texts.is_empty() || !m.sounds.is_empty(),
                    auto: c.auto,
                }
            }).collect();
            let mut m = Montage::new(clips, self.montage.as_ref());
            m.known = known;
            m.look.title = tr!("Haftanın en iyileri", "Best of the week").into();
            // Gülmeler duyulsun
            m.look.voices = true;
            m.length = 0;
            m.name = format!("{} {}", m.look.title, &timestamp()[..10]);
            self.montage = Some(m);
        }
        self.montage_open = true;
    }

    /// İzlenme ve açıklama montajı değiştirmez; onlar yüzünden baştan incelenmez
    fn picked_clip(&self, p: &Path) -> Picked {
        (p.into(), self.drafts.get(p).cloned(), Meta { seen: None, desc: String::new(), ..self.meta.get(p) })
    }

    /// Seçilen kliplerle montaj ekranını açar; aynı klipler seçildiyse kaldığı yerden sürer.
    pub fn open_montage(&mut self) {
        let clips: Vec<Picked> = self.picked.iter().flatten().map(|p| self.picked_clip(p)).collect();
        if clips.is_empty() {
            return;
        }
        if self.montage.as_ref().is_none_or(|m| m.clips != clips || !m.known.is_empty()) {
            self.montage = Some(Montage::new(clips, self.montage.as_ref()));
        }
        self.montage_open = true;
    }

    pub fn montage_ui(&mut self, ctx: &Context) {
        let Some(mut m) = self.montage.take() else {
            self.montage_open = false;
            return;
        };
        if m.ui(ctx, self) {
            m.rest();
            self.natives.clear();
            self.montage_open = false;
            new_scene(ctx);
            ctx.request_repaint();
        }
        self.montage = Some(m);
    }
}
