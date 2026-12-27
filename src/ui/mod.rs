//! Arayüz süreci. Yalnızca açıkken vardır; kapatınca tüm belleği geri verilir.
mod app;
mod appicon;
mod dialogs;
mod editor;
pub mod library;
pub mod meta;
pub mod montage;
mod mouse;
mod mic;
mod painter;
mod pages;
mod player;
mod recap;
mod theme;
#[cfg(feature = "uitest")]
mod uitest;

use crate::engine::gpu::Gpu;
use crate::session::Session;
use crate::util::{log, Ctx, Res};
use app::App;
use painter::Painter;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::platform::windows::WindowAttributesExtWindows;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

struct Repaint(Instant);

const FRAME: Duration = Duration::from_micros(8300);

struct Win {
    window: Arc<Window>,
    egui: egui_winit::State,
    painter: Painter,
    app: App,
    shown: bool,
    full: bool,
    /// Pencere şu an düzenleyici boyunda
    big: bool,
    drawn: Instant,
    #[cfg(feature = "uitest")]
    script: std::sync::mpsc::Receiver<uitest::Step>,
}

struct Main {
    proxy: EventLoopProxy<Repaint>,
    w: Option<Win>,
    next: Option<Instant>,
    err: Option<String>,
    /// Küçük pencerede gösterilecek oyun sonu özeti
    session: Option<Session>,
}

pub fn hwnd_of(w: &Window) -> HWND {
    match w.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => HWND(h.hwnd.get() as _),
        _ => HWND::default(),
    }
}

impl Main {
    fn create(&mut self, el: &ActiveEventLoop) -> Res<Win> {
        let icon = winit::window::Icon::from_resource_name_ordinal().ok();
        // Otomatik denemeler kullanıcıyı bölmesin
        let hidden = std::env::var_os("RUSTMOMENT_BACKGROUND").is_some();
        let small = self.session.is_some();
        let mut at = Window::default_attributes()
            .with_title("RustMoments")
            .with_class_name(if small { crate::ipc::summary_class() } else { crate::ipc::ui_class() }.to_string())
            .with_inner_size(if small { SMALL } else { first_size() })
            .with_min_inner_size(if small { SMALL } else { LEAST })
            .with_window_icon(icon)
            .with_active(!hidden && !small)
            .with_visible(false);
        if hidden {
            at = at.with_position(winit::dpi::PhysicalPosition::new(-8000, -8000)).with_skip_taskbar(true);
        }
        let window = Arc::new(el.create_window(at).ctx(tr!("pencere açılamadı", "could not open the window"))?);
        let hwnd = hwnd_of(&window);
        if small {
            place(&window, false);
        }
        unsafe {
            // Başlık çubuğu uygulamayla aynı renkte
            let dark = 1i32;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
            let c = theme::SIDE;
            let col = c.r() as u32 | (c.g() as u32) << 8 | (c.b() as u32) << 16;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &col as *const _ as _, 4);
        }
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let p = self.proxy.clone();
        ctx.set_request_repaint_callback(move |i| {
            let _ = p.send_event(Repaint(Instant::now() + i.delay.min(Duration::from_secs(3600))));
        });
        let egui = egui_winit::State::new(ctx.clone(), egui::ViewportId::ROOT, &window, Some(window.scale_factor() as f32), Some(winit::window::Theme::Dark), Some(8192));
        let gpu = Gpu::new(None)?;
        let s = window.inner_size();
        let painter = Painter::new(&gpu, hwnd, s.width, s.height)?;
        let app = App::new(ctx, gpu, hwnd, self.session.take());
        Ok(Win { window, egui, painter, app, shown: false, full: false, big: !small, drawn: Instant::now(), #[cfg(feature = "uitest")] script: uitest::listen(self.proxy.clone()) })
    }
}

const SMALL: LogicalSize<f64> = LogicalSize::new(660.0, 600.0);
const LEAST: LogicalSize<f64> = LogicalSize::new(980.0, 640.0);

/// Özet penceresi sağ altta durur; klip açılınca büyüyüp ortalanır, kapanınca küçülür.
fn place(w: &Window, big: bool) {
    let mut a = RECT::default();
    if unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut a as *mut _ as _), Default::default()) }.is_err() {
        return;
    }
    let want = if big { first_size() } else { SMALL }.to_physical::<i32>(w.scale_factor());
    // Önce alt sınır: küçülürken eski sınır, büyürken yeni boyut engel olmasın
    w.set_min_inner_size(Some(if big { LEAST } else { SMALL }));
    let (o, i) = (w.outer_size(), w.inner_size());
    let (fw, fh) = ((o.width - i.width) as i32, (o.height - i.height) as i32);
    let (cw, ch) = (want.width.min(a.right - a.left - fw), want.height.min(a.bottom - a.top - fh));
    let _ = w.request_inner_size(PhysicalSize::new(cw, ch));
    if std::env::var_os("RUSTMOMENT_BACKGROUND").is_some() {
        return;
    }
    let (x, y) = (a.right - cw - fw, a.bottom - ch - fh);
    let at = if big { PhysicalPosition::new((a.left + x) / 2, (a.top + y) / 2) } else { PhysicalPosition::new(x - 12, y - 12) };
    w.set_outer_position(at);
}

trait IconRes: Sized {
    fn from_resource_name_ordinal() -> Result<Self, winit::window::BadIcon>;
}
impl IconRes for winit::window::Icon {
    fn from_resource_name_ordinal() -> Result<Self, winit::window::BadIcon> {
        use winit::platform::windows::IconExtWindows;
        Self::from_resource(1, None)
    }
}

impl Win {
    fn draw(&mut self) -> Res<()> {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        #[cfg(feature = "uitest")]
        println!("KARE {:.1}", self.drawn.elapsed().as_secs_f64() * 1e3);
        self.drawn = Instant::now();
        #[allow(unused_mut)]
        let mut raw = self.egui.take_egui_input(&self.window);
        #[cfg(feature = "uitest")]
        {
            raw.modifiers.shift |= uitest::SHIFT.load(std::sync::atomic::Ordering::Relaxed);
        }
        #[cfg(feature = "uitest")]
        if let Ok(step) = self.script.try_recv() {
            match step {
                uitest::Step::Events(e) => raw.events.extend(e),
                uitest::Step::Shot(p) => self.painter.shot = Some(p),
            }
        }
        let ctx = self.egui.egui_ctx().clone();
        let out = ctx.run(raw, |c| self.app.ui(c));
        self.egui.handle_platform_output(&self.window, out.platform_output);
        let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
        self.painter.resize(size.width, size.height);
        let c = theme::BG;
        let clear = [c.r() as f32 / 255.0, c.g() as f32 / 255.0, c.b() as f32 / 255.0, 1.0];
        self.painter.paint(&prims, &out.textures_delta, out.pixels_per_point, &self.app.natives, clear)?;
        if self.app.fullscreen != self.full {
            self.full = self.app.fullscreen;
            self.window.set_fullscreen(self.full.then_some(winit::window::Fullscreen::Borderless(None)));
        }
        if self.app.wants_big() != self.big {
            self.big = !self.big;
            place(&self.window, self.big);
        }
        if !self.shown {
            self.shown = true;
            self.window.set_visible(true);
            if !self.big && std::env::var_os("RUSTMOMENT_BACKGROUND").is_none() {
                // Odağı almadan öne gel; sonra diğer pencereler üstüne çıkabilsin
                for z in [HWND_TOPMOST, HWND_NOTOPMOST] {
                    let _ = unsafe { SetWindowPos(hwnd_of(&self.window), Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
                }
            }
        }
        Ok(())
    }
}

impl ApplicationHandler<Repaint> for Main {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.w.is_none() {
            match self.create(el) {
                // Gizli pencereye WM_PAINT gelmez; ilk kareyi elle çiz
                Ok(mut w) => match w.draw() {
                    Ok(()) => self.w = Some(w),
                    Err(e) => self.err = Some(e),
                },
                Err(e) => self.err = Some(e),
            }
            if self.err.is_some() {
                el.exit();
            }
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, e: Repaint) {
        let t = self.w.as_ref().map_or(e.0, |w| e.0.max(w.drawn + FRAME));
        self.next = Some(self.next.map_or(t, |n| n.min(t)));
    }

    fn new_events(&mut self, _: &ActiveEventLoop, _: StartCause) {}

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if let (Some(t), Some(w)) = (self.next, &self.w) {
            if Instant::now() >= t {
                self.next = None;
                if !unsafe { IsIconic(hwnd_of(&w.window)) }.as_bool() {
                    w.window.request_redraw();
                }
            }
        }
        el.set_control_flow(self.next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, ev: WindowEvent) {
        let Some(w) = &mut self.w else { return };
        match &ev {
            WindowEvent::CloseRequested => {
                if w.app.can_close() {
                    self.w = None;
                    el.exit();
                    return;
                }
                w.window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = w.draw() {
                    self.err = Some(e);
                    el.exit();
                } else if std::mem::take(&mut w.app.renew) && w.app.can_close() {
                    match crate::util::spawn_self(&["--ui", "--yeni"]) {
                        Ok(()) => {
                            crate::ipc::send(crate::ipc::Cmd::Restart);
                            self.w = None;
                            el.exit();
                        }
                        Err(e) => w.app.note(trf!("Yeniden başlatılamadı: {e}", "Could not restart: {e}"), true),
                    }
                }
                return;
            }
            WindowEvent::Resized(_) | WindowEvent::Focused(_) => w.window.request_redraw(),
            _ => {}
        }
        if w.egui.on_window_event(&w.window, &ev).repaint {
            // 1000 Hz fare ve 360 Hz ekranda boşa kare çizmemek için ~120 fps ile sınırla
            let t = w.drawn + FRAME;
            self.next = Some(self.next.map_or(t, |n| n.min(t)));
        }
    }
}

/// Oyun kapanınca servisin açtığı özet penceresi
pub fn run_summary() -> Res<()> {
    crate::util::log_init("arayuz");
    match Session::take() {
        Some(s) => start(Some(s)),
        None => Ok(()),
    }
}

/// Açık özet penceresini kapatır; ikisi birden klip bilgilerini yazmasın.
fn close_summary() {
    let find = || unsafe { FindWindowW(&crate::ipc::summary_class(), None).ok().filter(|h| !h.is_invalid()) };
    if let Some(h) = find() {
        let _ = unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        for _ in 0..100 {
            if find().is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

pub fn run() -> Res<()> {
    crate::update::wait_for(|| unsafe { FindWindowW(&crate::ipc::ui_class(), None).map_or(true, |h| h.is_invalid()) });
    // Hazırlanan pencere gizlidir; boş görünmesin diye açılması beklenir
    let open = || unsafe { FindWindowW(&crate::ipc::ui_class(), None).ok().filter(|&h| !h.is_invalid() && IsWindowVisible(h).as_bool()) };
    if !crate::ipc::alone("PencereKilidi", || open().is_some()) {
        // Otomatik denemeler kullanıcının odağını almasın
        if let Some(h) = open().filter(|_| std::env::var_os("RUSTMOMENT_BACKGROUND").is_none()) {
            unsafe {
                let _ = ShowWindow(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
                let _ = SetForegroundWindow(h);
            }
        }
        return Ok(());
    }
    let trouble = crate::renamed::run();
    crate::util::log_init("arayuz");
    if let Some(e) = trouble {
        crate::util::log(&format!("yeni ada geçiş: {e}"));
    }
    close_summary();
    crate::update::start();
    start(None)
}

fn start(session: Option<Session>) -> Res<()> {
    crate::config::Config::load();
    let el = EventLoop::<Repaint>::with_user_event().build().ctx(tr!("pencere sistemi", "window system"))?;
    let mut m = Main { proxy: el.create_proxy(), w: None, next: None, err: None, session };
    el.run_app(&mut m).ctx(tr!("pencere sistemi", "window system"))?;
    if let Some(e) = m.err {
        log(&e);
        return Err(e);
    }
    Ok(())
}

fn first_size() -> winit::dpi::LogicalSize<f64> {
    // Denemelerde başka pencere boyutları: RUSTMOMENT_SIZE=1834x957
    let asked = std::env::var("RUSTMOMENT_SIZE").ok().filter(|_| cfg!(feature = "uitest"));
    let (w, h) = asked.as_deref().and_then(|s| s.split_once('x')).and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or((1280.0, 800.0));
    winit::dpi::LogicalSize::new(w, h)
}
