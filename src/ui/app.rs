//! Uygulama durumu, gezinme çubuğu, arka plan işleri.
use super::dialogs::Dialog;
use super::editor::{Editor, Exit};
use super::library::{Clip, Library};
use super::meta::MetaStore;
use super::mic::MicTest;
use super::theme::*;
use crate::config::Config;
use crate::daemon::detect::Window as Proc;
use crate::discord::Progress;
use crate::engine::audio::{Device, SpeakerMeter};
use crate::engine::gpu::Gpu;
use crate::media::export::Edit;
use crate::ipc::{self, Cmd, Shared, State, Status};
use crate::util::{fmt_size, log, spawn_self, Res};
use egui::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Page {
    Clips,
    Capture,
    Mic,
    Games,
}

pub struct Job {
    pub label: String,
    pub pr: Arc<Progress>,
    pub rx: Receiver<Res<String>>,
    /// Başarılı olunca paylaşım geçmişine yazılır
    pub share: Option<(PathBuf, String)>,
}

pub struct Note {
    pub text: String,
    pub err: bool,
    pub born: Instant,
    pub until: Instant,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Pick {
    ClipsDir,
    GameExe,
    /// Klibe eklenecek resim
    Image,
}

pub struct App {
    pub ctx: Context,
    pub gpu: Gpu,
    pub hwnd: isize,
    pub cfg: Config,
    saved: Config,
    shared: Option<Shared>,
    pub status: Status,
    pub alive: bool,
    alive_at: Instant,
    pub finding: Option<Receiver<Res<crate::steelseries::Found>>>,
    /// Bu bilgisayarda SteelSeries Moments var
    pub steelseries: bool,
    /// İndirilmiş, yeniden başlatmayı bekleyen sürüm
    fresh: Option<String>,
    /// Yeni sürümle yeniden başlatılsın
    pub renew: bool,
    pub page: Page,
    pub lib: Library,
    pub filter: String,
    pub search: String,
    pub sort: usize,
    pub fav_only: bool,
    pub meta: MetaStore,
    pub editor: Option<Editor>,
    /// Kaydedilmeden kapatılan düzenlemeler
    pub drafts: HashMap<PathBuf, Edit>,
    pub fullscreen: bool,
    pub natives: HashMap<u64, ID3D11ShaderResourceView>,
    pub dialog: Option<Dialog>,
    pub job: Option<Job>,
    pub notes: Vec<Note>,
    pub mics: Vec<Device>,
    pub speakers: Vec<Device>,
    /// Seçili hoparlörlerin seviye göstergeleri (Ses, Sohbet)
    pub meters: [(String, Option<SpeakerMeter>); 2],
    pub mic: Option<MicTest>,
    pub procs: Vec<Proc>,
    pub icons: super::appicon::AppIcons,
    pub binding: Option<u8>,
    picker: Option<(Pick, Receiver<Option<PathBuf>>)>,
    close_warned: Option<Instant>,
    /// Açık pencerenin türü ve açılış anı; kapanınca kaybolurken çizilen yeri
    pub dialog_at: Option<(std::mem::Discriminant<Dialog>, Instant)>,
    pub ghost: Option<(Rect, Instant)>,
    /// Logo dönüşünün başlangıcı
    spin: Instant,
}

impl App {
    pub fn new(ctx: Context, gpu: Gpu, hwnd: HWND) -> Self {
        let cfg = Config::load();
        let mut lib = Library::new(&ctx, &gpu);
        lib.refresh(&ctx, &cfg.clips_dir);
        // Paylaşım için üretilen geçici dosyaları temizle
        std::thread::spawn(|| {
            for e in std::fs::read_dir(share_dir()).into_iter().flatten().flatten() {
                let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d > Duration::from_secs(24 * 3600));
                if old {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        });
        let page = match std::env::var("RUSTMOMENT_PAGE").as_deref() {
            Ok("capture") => Page::Capture,
            Ok("mic") => Page::Mic,
            Ok("games") => Page::Games,
            _ => Page::Clips,
        };
        Self {
            ctx,
            gpu,
            hwnd: hwnd.0 as isize,
            saved: cfg.clone(),
            cfg,
            shared: Shared::open(),
            status: Status::default(),
            alive: true,
            alive_at: Instant::now(),
            finding: None,
            steelseries: crate::steelseries::present(),
            fresh: None,
            renew: false,
            page,
            lib,
            filter: String::new(),
            search: String::new(),
            sort: 0,
            fav_only: false,
            meta: MetaStore::load(),
            editor: None,
            drafts: HashMap::new(),
            fullscreen: false,
            natives: HashMap::new(),
            dialog: None,
            job: None,
            notes: vec![],
            mics: vec![],
            speakers: vec![],
            meters: Default::default(),
            mic: None,
            procs: vec![],
            icons: Default::default(),
            binding: None,
            picker: None,
            close_warned: None,
            dialog_at: None,
            ghost: None,
            spin: Instant::now(),
        }
    }

    pub fn note(&mut self, t: impl Into<String>, err: bool) {
        let text = t.into();
        log(&text);
        self.notes.push(Note { text, err, born: Instant::now(), until: Instant::now() + Duration::from_secs(if err { 8 } else { 4 }) });
    }

    pub fn can_close(&mut self) -> bool {
        if self.job.is_some() && self.close_warned.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            self.close_warned = Some(Instant::now());
            self.note("Aktarma sürüyor. İptal edip çıkmak için yeniden kapatın.", true);
            return false;
        }
        if let Some(j) = self.job.take() {
            j.pr.cancel.store(true, Ordering::Relaxed);
            let _ = j.rx.recv_timeout(Duration::from_secs(5));
            self.meta.import();
        }
        if let Some(e) = self.editor.take() {
            self.keep_edit(&e);
        }
        self.store();
        self.meta.save();
        true
    }

    fn store(&mut self) {
        if self.cfg != self.saved {
            match self.cfg.save() {
                Ok(()) => {
                    self.saved = self.cfg.clone();
                    ipc::send(Cmd::ReloadConfig);
                }
                Err(e) => {
                    self.saved = self.cfg.clone();
                    self.note(format!("Ayarlar kaydedilemedi: {e}"), true);
                }
            }
        }
    }

    pub fn run_job(&mut self, label: &str, f: impl FnOnce(&Progress) -> Res<String> + Send + 'static) {
        if self.job.is_some() {
            self.note("Önce süren aktarmanın bitmesini bekleyin", true);
            return;
        }
        let pr = Arc::new(Progress::default());
        let (tx, rx) = channel();
        let (p, c) = (pr.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            let _ = tx.send(f(&p));
            c.request_repaint();
        });
        self.job = Some(Job { label: label.into(), pr, rx, share: None });
    }

    /// SteelSeries kliplerini arka planda arar; bulununca onay penceresi açılır.
    pub fn find_steelseries(&mut self) {
        if self.finding.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let (d, c) = (PathBuf::from(&self.cfg.clips_dir), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(crate::steelseries::find(&d));
            c.request_repaint();
        });
        self.finding = Some(rx);
    }

    pub fn pick(&mut self, what: Pick) {
        let (tx, rx) = channel();
        let (h, c) = (self.hwnd, self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(super::dialogs::file_dialog(h, what));
            c.request_repaint();
        });
        self.picker = Some((what, rx));
    }

    /// Kesim ve ses düzeyleri program kapansa da kalır, galeride de görünür.
    pub fn keep_edit(&mut self, e: &Editor) {
        let old = self.meta.get(&e.path);
        let mut m = old.clone();
        m.keep(e.edited().as_ref(), e.length());
        if m.kept() != old.kept() {
            self.lib.forget(&e.path);
        }
        if m != old {
            self.meta.edit(&e.path, |x| *x = m);
        }
    }

    pub fn open_editor(&mut self, c: &Clip) {
        match Editor::open(self, c) {
            Ok(e) => {
                self.meta.watched(&c.path);
                self.editor = Some(e);
            }
            Err(e) => self.note(format!("Klip açılamadı: {e}"), true),
        }
    }

    /// Galeride görünen kliplerin sırası
    pub fn visible(&self) -> Vec<usize> {
        let c = &self.lib.clips;
        let q = self.search.to_lowercase();
        let mut v: Vec<usize> = (0..c.len())
            .filter(|&i| (self.filter.is_empty() || c[i].game == self.filter) && (!self.fav_only || self.meta.fav(&c[i].path)) && (q.is_empty() || c[i].name.to_lowercase().contains(&q)))
            .collect();
        match self.sort {
            1 => v.reverse(),
            2 => v.sort_by(|&a, &b| c[b].dur.total_cmp(&c[a].dur)),
            3 => v.sort_by(|&a, &b| c[b].size.cmp(&c[a].size)),
            _ => {}
        }
        v
    }

    pub fn neighbour(&self, p: &Path, d: isize) -> Option<Clip> {
        let v = self.visible();
        let i = v.iter().position(|&i| self.lib.clips[i].path == p)?.checked_add_signed(d)?;
        v.get(i).map(|&i| self.lib.clips[i].clone())
    }

    fn poll(&mut self) {
        if let Some(s) = self.shared.as_ref().map(|s| s.read()) {
            if s.clips != self.status.clips {
                self.lib.refresh(&self.ctx, &self.cfg.clips_dir);
            }
            self.status = s;
        }
        if self.alive_at.elapsed() > Duration::from_secs(2) {
            self.alive = ipc::daemon_window().is_some();
            self.fresh = crate::update::ready();
            self.alive_at = Instant::now();
        }
        if self.lib.poll(&self.ctx) {
            for c in &mut self.lib.clips {
                c.time = self.meta.time(&c.path).unwrap_or(c.time);
            }
            self.lib.clips.sort_by(|a, b| b.time.cmp(&a.time));
        }
        if let Some(r) = self.job.as_ref().and_then(|j| j.rx.try_recv().ok()) {
            let share = self.job.take().and_then(|j| j.share);
            match r {
                Ok(m) => {
                    if let Some((p, to)) = share {
                        self.meta.shared(&p, to);
                    }
                    self.note(m, false);
                }
                Err(e) => self.note(e, true),
            }
            self.meta.import();
            self.lib.refresh(&self.ctx, &self.cfg.clips_dir);
        }
        if let Some(r) = self.finding.as_ref().and_then(|r| r.try_recv().ok()) {
            self.finding = None;
            match r {
                Ok(f) if f.is_empty() => self.note(format!("{} SteelSeries klibinin hepsi zaten burada", f.already), false),
                Ok(f) => self.dialog = Some(super::dialogs::Dialog::Import(Some(f))),
                Err(e) => self.note(e, true),
            }
        }
        if let Some((w, p)) = self.picker.as_ref().and_then(|(w, r)| r.try_recv().ok().map(|p| (*w, p))) {
            self.picker = None;
            if w == Pick::Image {
                if let (Some(e), Some(p)) = (&mut self.editor, p) {
                    if let Err(e) = e.add_image(&p) {
                        self.note(format!("Resim eklenemedi: {e}"), true);
                    }
                }
            } else if let Some(p) = p.map(|p| p.to_string_lossy().into_owned()) {
                match w {
                    Pick::ClipsDir => {
                        self.cfg.clips_dir = p;
                        self.lib.refresh(&self.ctx, &self.cfg.clips_dir);
                    }
                    Pick::Image => {}
                    Pick::GameExe => {
                        self.cfg.games_blocked.retain(|x| !x.eq_ignore_ascii_case(&p));
                        if !self.cfg.games_added.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
                            self.cfg.games_added.push(p);
                        }
                    }
                }
            }
        }
        self.notes.retain(|n| n.until > Instant::now());
    }

    pub fn ui(&mut self, ctx: &Context) {
        self.poll();
        if self.page != Page::Mic || self.editor.is_some() {
            self.mic = None;
        }
        if let Some(mut e) = self.editor.take() {
            let exit = e.ui(ctx, self);
            if exit.is_some() {
                self.keep_edit(&e);
                if let Some(d) = e.edited() {
                    self.drafts.insert(e.path.clone(), d);
                }
                drop(e);
                self.natives.clear();
                if let Some(Exit::Go(c)) = exit {
                    self.open_editor(&c);
                } else {
                    new_scene(ctx);
                }
                ctx.request_repaint();
            } else {
                self.editor = Some(e);
            }
        } else {
            SidePanel::left("nav").exact_width(224.0).resizable(false).show_separator_line(false).frame(Frame::NONE.fill(SIDE).inner_margin(Margin::symmetric(12, 14))).show(ctx, |ui| self.nav(ui));
            CentralPanel::default().frame(Frame::NONE.fill(BG).inner_margin(Margin { left: 28, right: 16, top: 22, bottom: 0 })).show(ctx, |ui| {
                // Her sayfanın kaydırma konumu kendine ait
                ui.push_id(self.page as usize, |ui| match self.page {
                Page::Clips => self.clips_page(ui),
                Page::Capture => self.capture_page(ui),
                Page::Mic => self.mic_page(ui),
                Page::Games => self.games_page(ui),
                });
            });
        }
        self.dialogs(ctx);
        self.overlays(ctx);
        // Sürüklerken her pikselde diske yazma
        if !ctx.input(|i| i.pointer.any_down()) {
            self.store();
            if !ctx.wants_keyboard_input() {
                self.meta.save();
            }
        }
        let fast = self.job.is_some();
        ctx.request_repaint_after(Duration::from_millis(if fast { 100 } else { 1000 }));
    }

    fn nav(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let (r, resp) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
            if resp.clicked() || resp.hovered() && self.spin.elapsed() > Duration::from_secs(2) {
                self.spin = Instant::now();
            }
            logo(ui.painter(), r, ease(ui.ctx(), self.spin, 0.1, 0.9));
            ui.label(strong("RustMoment", 17.0));
        });
        ui.add_space(14.0);
        ui.spacing_mut().item_spacing.y = 4.0;
        let pages = [
            (Page::Clips, ic::CLIPS, "Klipler", Color32::from_rgb(134, 146, 255)),
            (Page::Capture, ic::CAPTURE, "Kayıt ayarları", Color32::from_rgb(244, 104, 104)),
            (Page::Mic, ic::VOLUME, "Ses ayarları", Color32::from_rgb(66, 200, 142)),
            (Page::Games, ic::GAME, "Oyunlar", ORANGE),
        ];
        // Seçim zemini sayfadan sayfaya kayar
        let top = ui.cursor().min;
        let (w, h) = (ui.available_width(), 44.0);
        let now = pages.iter().position(|p| p.0 == self.page).unwrap_or(0) as f32;
        let y = follow(ui.ctx(), Id::new("nav-secim"), now * (h + 4.0), 20.0);
        let sel = Rect::from_min_size(top + vec2(0.0, y), vec2(w, h));
        ui.painter().rect_filled(sel, 10, CARD_HI);
        ui.painter().rect_filled(Rect::from_center_size(sel.left_center() + vec2(1.0, 0.0), vec2(4.0, 22.0)), 2, Color32::WHITE);
        for (p, i, t, tint) in pages {
            let on = self.page == p;
            let (r, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
            resp.widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, on, t));
            let (s, v) = (hot(ui.ctx(), resp.id, on, 0.2), hot(ui.ctx(), resp.id.with("ust"), resp.hovered(), 0.14));
            ui.painter().rect_filled(r, 10, CARD.gamma_multiply(v * (1.0 - s)));
            let c = DIM.lerp_to_gamma(TEXT, s.max(v));
            let dx = 3.0 * v.max(s);
            let at = r.left_center() + vec2(26.0 + dx, 0.0);
            ui.painter().rect_filled(Rect::from_center_size(at, vec2(30.0, 30.0)), 8, tint.gamma_multiply(0.16 + 0.08 * s.max(v)));
            ui.painter().text(at, Align2::CENTER_CENTER, i, FontId::new(16.0, icons()), tint);
            ui.painter().text(r.left_center() + vec2(52.0 + dx, 0.0), Align2::LEFT_CENTER, t, FontId::new(14.5, semi()), c);
            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() && !on {
                self.go(p);
            }
        }
        self.game_list(ui);
    }

    /// Sol menünün altı: klipleri oyuna göre süzen liste ve disk bilgisi
    fn game_list(&mut self, ui: &mut Ui) {
        if !self.lib.games.iter().any(|g| g.0 == self.filter) {
            self.filter.clear();
        }
        ui.add_space(14.0);
        ui.separator();
        ui.add_space(6.0);
        const FOOT: f32 = 84.0;
        let h = (ui.available_height() - FOOT).max(60.0);
        let mut pick = None;
        // İnce çubuk: oyun adlarına yer kalsın
        let bar = &mut ui.spacing_mut().scroll;
        (bar.bar_width, bar.floating_width, bar.floating_allocated_width) = (6.0, 5.0, 9.0);
        ScrollArea::vertical().id_salt("oyun-listesi").max_height(h).auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let here = self.page == Page::Clips;
            let all = (String::new(), self.lib.clips.len());
            let fixed = [(&all, false, ic::CLIPS), (&all, true, ic::STAR_ON)];
            for (g, fav, ico) in fixed.into_iter().chain(self.lib.games.iter().map(|g| (g, false, ""))) {
                let on = here && self.filter == g.0 && self.fav_only == fav;
                let name = if fav { "Favoriler" } else if g.0.is_empty() { "Tüm klipler" } else { &g.0 };
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                resp.widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, on, name));
                let id = Id::new(("oyun-satiri", name, fav));
                let (s, v) = (hot(ui.ctx(), id, on, 0.2), hot(ui.ctx(), id.with("ust"), resp.hovered(), 0.14));
                let p = ui.painter();
                p.rect_filled(r, 9, CARD_HI.gamma_multiply((s * 0.9).max(v * 0.5)));
                let tile = Rect::from_center_size(r.left_center() + vec2(21.0, 0.0), vec2(22.0, 22.0));
                if ico.is_empty() {
                    let c = game_color(name);
                    p.rect_filled(tile, 7, c.gamma_multiply(0.22 + 0.1 * s.max(v)));
                    p.text(tile.center(), Align2::CENTER_CENTER, name.chars().next().unwrap_or('?').to_uppercase(), FontId::new(12.5, semi()), c);
                } else {
                    p.text(tile.center(), Align2::CENTER_CENTER, ico, FontId::new(14.0, icons()), if fav { GOLD } else { DIM });
                }
                let col = DIM.lerp_to_gamma(TEXT, s.max(v));
                let n = p.layout_no_wrap(if fav { String::new() } else { g.1.to_string() }, FontId::proportional(12.0), DIM);
                let right = r.right() - 10.0 - n.size().x;
                p.galley(pos2(right, r.center().y - n.size().y / 2.0), n, DIM);
                let mut job = text::LayoutJob::simple_singleline(name.into(), FontId::new(13.0, semi()), col);
                job.wrap = text::TextWrapping::truncate_at_width(right - r.left() - 48.0);
                let t = p.layout_job(job);
                p.galley(pos2(r.left() + 40.0, r.center().y - t.size().y / 2.0), t, col);
                if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() && !on {
                    pick = Some((g.0.clone(), fav));
                }
            }
        });
        if let Some((g, fav)) = pick {
            (self.filter, self.fav_only) = (g, fav);
            if self.page != Page::Clips {
                self.go(Page::Clips);
            }
            new_scene(ui.ctx());
        }
        // Bilgi kutusu tıklanmaz
        let r = Rect::from_min_max(pos2(ui.max_rect().left(), ui.max_rect().bottom() - FOOT + 12.0), ui.max_rect().max);
        let p = ui.painter();
        p.rect_filled(r, 12, CARD);
        let (free, total) = self.lib.disk;
        p.text(r.min + vec2(12.0, 17.0), Align2::LEFT_CENTER, format!("{} klip · {}", self.lib.clips.len(), fmt_size(self.lib.bytes)), FontId::new(12.5, semi()), TEXT);
        if total > 0 {
            p.text(r.min + vec2(12.0, 36.0), Align2::LEFT_CENTER, format!("Diskte {} boş", fmt_size(free)), FontId::proportional(12.0), DIM);
            let bar = Rect::from_min_max(pos2(r.left() + 12.0, r.bottom() - 17.0), pos2(r.right() - 12.0, r.bottom() - 11.0));
            let used = 1.0 - free as f32 / total as f32;
            p.rect_filled(bar, 3, RAIL.gamma_multiply(0.75));
            p.rect_filled(bar.with_max_x(bar.left() + bar.width() * used), 3, if used > 0.93 { RED } else { ACCENT });
        }
    }

    pub fn go(&mut self, p: Page) {
        self.page = p;
        new_scene(&self.ctx);
        self.procs.clear();
        self.mics.clear();
        self.speakers.clear();
        self.meters = Default::default();
        self.binding = None;
    }

    /// Yeni sürüm indiyse görünen şerit
    fn update_bar(&mut self, ui: &mut Ui) {
        let Some(v) = self.fresh.clone() else { return };
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, 52.0), Sense::hover());
        ui.painter().rect(r, 14, CARD.lerp_to_gamma(ACCENT, 0.18), Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.6)), StrokeKind::Inside);
        ui.painter().text(r.left_center() + vec2(18.0, 0.0), Align2::LEFT_CENTER, format!("Yeni sürüm hazır: {v}"), FontId::new(14.0, semi()), TEXT);
        let mut b = ui.new_child(UiBuilder::new().id_salt("yeni-surum").max_rect(r.shrink2(vec2(14.0, 0.0))).layout(Layout::right_to_left(Align::Center)));
        if button(&mut b, ic::REFRESH, "Yeniden başlat", Some(ACCENT), true).on_hover_text("Klipler ve ayarlar yerinde kalır; süren kayıt kesilmez").clicked() {
            self.renew = true;
            ui.ctx().request_repaint();
        }
    }

    /// Klipler'in üstündeki şerit: kayıt durumu, klip ve kayıt düğmeleri
    pub fn status_bar(&mut self, ui: &mut Ui) {
        self.update_bar(ui);
        let s = self.status.clone();
        let on = matches!(s.state, State::Buffering | State::Recording);
        let rec = s.state == State::Recording;
        let (c, t) = if !self.alive {
            (RED, "Kayıt kapalı")
        } else {
            match s.state {
                State::Idle => (DIM, "Oyun bekleniyor"),
                State::Buffering => (GREEN, "Hazır"),
                State::Recording => (RED, "Kaydediliyor"),
                State::Disabled => (DIM, "Duraklatıldı"),
            }
        };
        let sub = if !self.alive {
            "Arka plan servisi çalışmıyor".into()
        } else if !s.error.is_empty() {
            s.error.clone()
        } else if on {
            if rec { format!("{} · {}", crate::util::fmt_time(s.record_secs as f64), s.game) } else { s.game.clone() }
        } else if s.state == State::Disabled {
            "Yakalama kapalı".into()
        } else {
            "Otomatik başlar".to_string()
        };
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(vec2(w - 8.0, 58.0), Sense::hover());
        ui.painter().rect_filled(r, 14, CARD);
        let mut b = ui.new_child(UiBuilder::new().id_salt("durum-sag").max_rect(r.shrink2(vec2(14.0, 0.0))).layout(Layout::right_to_left(Align::Center)));
        if self.alive {
            toggle(&mut b, &mut self.cfg.enabled).on_hover_text("Oyunları yakala");
            b.add_space(4.0);
            let rt = if rec { format!("Kaydı durdur · {}", crate::util::fmt_time(s.record_secs as f64)) } else { "Kaydı başlat".into() };
            if button(&mut b, ic::RECORD, &rt, rec.then_some(RED), s.state != State::Disabled).on_hover_text(format!("Uzun kayıt ({})", self.cfg.hotkey_record.label())).clicked() {
                ipc::send(Cmd::ToggleRecord);
            }
            let tip = if on { format!("Son {} saniyeyi kaydeder", self.cfg.clip_seconds) } else { "Bir oyun açılınca kullanılabilir".into() };
            if button(&mut b, ic::SAVE, &format!("Klip al · {}", self.cfg.hotkey_clip.label()), Some(ACCENT), on).on_hover_text(tip).clicked() {
                ipc::send(Cmd::SaveClip);
            }
        } else if button(&mut b, "", "Kaydı aç", Some(ACCENT), true).clicked() {
            if let Err(e) = spawn_self(&["--daemon"]) {
                self.note(e.to_string(), true);
            }
            self.alive_at = Instant::now() - Duration::from_secs(1);
        }
        let r = r.with_max_x(b.min_rect().left() - 10.0);
        let dot = r.left_center() + vec2(20.0, 0.0);
        // Yakalarken nokta yavaşça nabız atar; pencere arkadayken durur
        if on && motion() && ui.input(|i| i.focused) {
            let k = (ui.input(|i| i.time) / 1.6).fract() as f32;
            ui.painter().circle_filled(dot, 5.0 + 8.0 * k, c.gamma_multiply(0.35 * (1.0 - k)));
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        ui.painter().circle_filled(dot, 5.0, c);
        let p = ui.painter().with_clip_rect(Rect::from_min_max(r.min, r.max - vec2(6.0, 0.0)));
        p.text(r.left_top() + vec2(36.0, 20.0), Align2::LEFT_CENTER, t, FontId::new(13.5, semi()), TEXT);
        p.text(r.left_top() + vec2(36.0, 39.0), Align2::LEFT_CENTER, &sub, FontId::proportional(12.0), if s.error.is_empty() { DIM } else { ORANGE });
        let info = if on { format!("{sub}\n{}x{} · {:.0} fps · son {} sn hazır\n{} · atlanan kare: {}", s.width, s.height, s.fps, s.buffer_secs, s.encoder, s.dropped) } else { sub };
        ui.interact(r, ui.id().with("durum"), Sense::hover()).on_hover_text(info);
    }

    fn overlays(&mut self, ctx: &Context) {
        // Kapanan pencerenin izi küçülerek kaybolur
        if let Some((r, at)) = self.ghost {
            let t = ease(ctx, at, 0.0, 0.16);
            if t < 1.0 {
                let p = ctx.layer_painter(LayerId::new(Order::Foreground, Id::new("kapanan")));
                p.rect_filled(ctx.content_rect(), 0, Color32::from_black_alpha((100.0 * (1.0 - t)) as u8));
                p.rect_filled(r.shrink(14.0 * t).translate(vec2(0.0, 12.0 * t)), 16, SIDE.gamma_multiply(1.0 - t));
            } else {
                self.ghost = None;
            }
        }
        if self.notes.is_empty() && self.job.is_none() {
            return;
        }
        const OUT: Duration = Duration::from_millis(220);
        Area::new(Id::new("bildirim")).order(Order::Foreground).anchor(Align2::RIGHT_BOTTOM, vec2(-20.0, -20.0)).show(ctx, |ui| {
            ui.set_width(340.0);
            for n in &self.notes {
                let gone = n.until - OUT;
                let out = if Instant::now() < gone {
                    ctx.request_repaint_after(gone - Instant::now());
                    0.0
                } else {
                    ease(ctx, gone, 0.0, OUT.as_secs_f32())
                };
                let t = ease(ctx, n.born, 0.0, 0.32) * (1.0 - out);
                let c = if n.err { RED } else { GREEN };
                faded(ui, t, vec2(60.0 * (1.0 - t), 0.0), |ui| {
                    float(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                            // Simge yaylanarak büyür
                            let k = ease(ui.ctx(), n.born, 0.12, 0.35);
                            ui.painter().circle_filled(r.center(), 13.0 * (k + 0.35 * (k * std::f32::consts::PI).sin()), c.gamma_multiply(0.22));
                            ui.painter().text(r.center(), Align2::CENTER_CENTER, if n.err { ic::WARN } else { ic::CHECK }, FontId::new(13.0, icons()), c);
                            ui.add(Label::new(&n.text).wrap());
                        });
                    });
                });
            }
            if let Some(j) = &self.job {
                float(ui, |ui| {
                    let f = j.pr.permille.load(Ordering::Relaxed) as f32 / 1000.0;
                    ui.horizontal(|ui| {
                        ui.label(strong(&j.label, 13.5));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icon_button(ui, ic::CLOSE, "İptal", true).clicked() {
                                j.pr.cancel.store(true, Ordering::Relaxed);
                            }
                            ui.label(dim(format!("%{:.0}", f * 100.0)));
                        });
                    });
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
                    ui.painter().rect_filled(r, 3, INPUT);
                    let w = follow(ui.ctx(), Id::new("ilerleme"), r.width() * f, 10.0);
                    let bar = Rect::from_min_size(r.min, vec2(w, 6.0));
                    ui.painter().rect_filled(bar, 3, ACCENT);
                    if motion() {
                        // Dolan kısımda gezinen parlaklık
                        let k = (ui.input(|i| i.time) / 1.3).fract() as f32;
                        let x = bar.left() + (bar.width() + 60.0) * k - 60.0;
                        ui.painter().with_clip_rect(bar).rect_filled(Rect::from_min_size(pos2(x, bar.top()), vec2(60.0, 6.0)), 3, Color32::from_white_alpha(60));
                        ui.ctx().request_repaint_after(Duration::from_millis(33));
                    }
                });
            }
        });
    }
}

/// Köşede yüzen kutu
fn float(ui: &mut Ui, f: impl FnOnce(&mut Ui)) {
    Frame::NONE
        .fill(SIDE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .shadow(epaint::Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(90) })
        .corner_radius(12)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(312.0);
            f(ui)
        });
}

pub fn share_dir() -> PathBuf {
    let d = crate::util::cache_dir().join("paylas");
    let _ = std::fs::create_dir_all(&d);
    d
}
