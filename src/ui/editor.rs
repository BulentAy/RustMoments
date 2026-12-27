//! Klip editörü: önizleme, çok kanallı zaman çizelgesi, kesme/bölme, metin, kırpma, ses.
use super::app::{App, Pick};
use super::dialogs::{Dialog, Export};
use crate::config::Codec;
use crate::media::export::{export, Opts};
use super::library::{to_color, Clip};
use super::player::{Mix, Player};
use super::theme::*;
use crate::media::decode::waveform;
use crate::media::export::{Aspect, Cover, Edit, TextItem};
use crate::media::gaps::{hear, keep as kept, Keep};
use crate::media::image::{load_scaled, save_image, Grabber};
use crate::media::sfx::{Fx, Sound, What, LONGEST};
use crate::media::text;
use crate::media::voice::Voice;
use crate::util::{config_dir, fmt_date, fmt_size, fmt_time, reveal_in_explorer, unique_path, Ctx, Res};
use egui::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

const VIDEO_TEX: u64 = 1;
/// Sol sütun: kanal kartları + boşluk
const LABEL_W: f32 = 200.0;
const RULER: f32 = 24.0;
const CLIP_H: f32 = 34.0;
const LANE_H: f32 = 46.0;
const GAP: f32 = 6.0;
const TEXT_COL: Color32 = Color32::from_rgb(178, 150, 232);
const COVER_COL: Color32 = Color32::from_rgb(64, 190, 206);
const MAX_COVERS: usize = 8;
const MAX_SOUNDS: usize = 24;

/// Zaman çizelgesindeki parçalar (sn)
type Parts = Vec<(f64, f64)>;

enum Loaded {
    Wave(usize, Vec<f32>),
    /// Boşlukları atma: o anki parçalar, aranan parçalar ve kalanlar
    Gaps(Parts, Parts, Res<Parts>),
}

/// Editörden çıkış isteği
pub enum Exit {
    Close,
    Go(Box<Clip>),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Drag {
    Scrub,
    SegStart(usize),
    SegEnd(usize),
    /// Metin, resim, kutu ve efektler (`Edit::span` sırası)
    ItemStart(usize),
    ItemEnd(usize),
    ItemMove(usize, f64),
}

#[derive(Hash, PartialEq, Eq, Clone)]
struct TextKey(String, usize, u32, u32, [u8; 3], bool, bool);

pub struct Editor {
    pub path: PathBuf,
    clip: Clip,
    name: String,
    player: Player,
    edit: Edit,
    original: Edit,
    history: Vec<Edit>,
    at: usize,
    seg: usize,
    text: Option<usize>,
    /// Seçili resim ya da kutu
    cover: Option<usize>,
    /// Seçili ses efekti
    sound: Option<usize>,
    /// Dinlenen efekti durdurur
    trial: Arc<AtomicBool>,
    /// Yan panel ve açık bölümleri: seçili öğe, tuval, ayrıntılar, paylaşım
    panel: bool,
    open: [bool; 4],
    typing: bool,
    silent: bool,
    /// Görünen aralık (başlangıç, uzunluk) ve yumuşakça gidilen hedefi
    view: (f64, f64),
    goal: (f64, f64),
    born: Instant,
    /// Görüntünün ortasında beliren oynat/duraklat simgesi
    flash: Option<(Instant, bool)>,
    waves: HashMap<usize, Vec<f32>>,
    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
    /// Boşluklar aranıyor
    seeking: bool,
    /// Son boşluk atmanın öncesi ve sonrası; öteki seçenek denenirse öncekinden başlanır
    cut: Option<(Parts, Parts)>,
    stop: Arc<AtomicBool>,
    texts: HashMap<TextKey, (TextureHandle, Vec2)>,
    images: HashMap<String, Option<TextureHandle>>,
    drag: Option<Drag>,
    /// Çizgi oynatma sırasında sürüklendi; bırakınca devam et
    resume: bool,
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.trial.store(true, Ordering::Relaxed);
    }
}

pub(super) fn enter<R>(ui: &mut Ui, r: Rect, l: Layout, f: impl FnOnce(&mut Ui) -> R) -> R {
    let mut c = ui.new_child(UiBuilder::new().max_rect(r).layout(l));
    f(&mut c)
}

fn cover_name(c: &Cover) -> &'static str {
    if c.image.is_some() { tr!("Resim", "Picture") } else { tr!("Renk kutusu", "Color box") }
}

/// Hazır renkler ve renk seçici
pub fn swatches(ui: &mut Ui, v: &mut [u8; 3]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        for c in [[255, 255, 255], [255, 214, 10], [255, 140, 50], [240, 60, 60], [60, 220, 130], [88, 101, 242], [20, 20, 20]] {
            let (r, resp) = ui.allocate_exact_size(vec2(25.0, 26.0), Sense::click());
            ui.painter().circle(r.center(), 10.0, Color32::from_rgb(c[0], c[1], c[2]), Stroke::new(2.0_f32, if *v == c { ACCENT } else { LINE }));
            if resp.clicked() {
                *v = c;
            }
        }
        ui.color_edit_button_srgb(v);
    });
}

/// Dalganın çizildiği noktaların aralığı
const WAVE_STEP: f32 = 1.5;

/// Çan eğrisiyle yumuşatır: ani çubuklar yerine akan bir hat
fn soften(v: &[f32]) -> Vec<f32> {
    const K: [f32; 6] = [0.249, 0.205, 0.114, 0.043, 0.011, 0.0025];
    (0..v.len() as isize)
        .map(|i| {
            let at = |j: isize| v[j.clamp(0, v.len() as isize - 1) as usize];
            K[0] * at(i) + (1..6).map(|d| K[d as usize] * (at(i - d) + at(i + d))).sum::<f32>()
        })
        .collect()
}

impl Editor {
    pub fn length(&self) -> f64 {
        self.player.info.duration
    }

    pub fn open(app: &mut App, c: &Clip) -> Res<Self> {
        let player = Player::open(&app.ctx, &app.gpu, &c.path)?;
        app.natives.insert(VIDEO_TEX, player.srv.clone());
        let original = Edit::new(&player.info);
        // Kaydedilmeden kapatılan düzenleme, klip yeniden açılınca geri gelir
        let edit = app.drafts.remove(&c.path).unwrap_or_else(|| {
            let mut e = original.clone();
            app.meta.get(&c.path).apply(&mut e, player.info.duration);
            e
        });
        let (tx, rx) = channel();
        let (keep, stop) = (tx.clone(), Arc::new(AtomicBool::new(false)));
        let (ctx, path, dur, st) = (app.ctx.clone(), c.path.clone(), player.info.duration, stop.clone());
        let tracks: Vec<usize> = edit.audio.iter().map(|a| a.index).collect();
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            for i in tracks {
                if st.load(Ordering::Relaxed) {
                    return;
                }
                if let Ok(w) = waveform(&path, i, dur, 2000) {
                    let _ = tx.send(Loaded::Wave(i, w));
                    ctx.request_repaint();
                }
            }
        });
        let s = Self {
            path: c.path.clone(),
            clip: c.clone(),
            name: c.name.clone(),
            view: (0.0, player.info.duration),
            goal: (0.0, player.info.duration),
            born: Instant::now(),
            flash: None,
            history: if edit == original { vec![edit.clone()] } else { vec![original.clone(), edit.clone()] },
            at: (edit != original) as usize,
            original,
            edit,
            player,
            seg: 0,
            text: None,
            cover: None,
            sound: None,
            trial: Arc::default(),
            panel: true,
            open: [true, false, true, false],
            typing: false,
            // Otomatik denemeler hoparlörden ses çıkarmasın
            silent: std::env::var_os("RUSTMOMENT_BACKGROUND").is_some() && std::env::var_os("RUSTMOMENT_OUT").is_none(),
            waves: HashMap::new(),
            tx: keep,
            rx,
            seeking: false,
            cut: None,
            stop,
            texts: HashMap::new(),
            images: HashMap::new(),
            drag: None,
            resume: false,
        };
        s.sync();
        s.player.seek(s.edit.segments[0].0);
        s.player.play(true);
        Ok(s)
    }

    pub fn renamed(&mut self, from: &Path, to: &Path) {
        if self.path == from {
            self.path = to.into();
            self.name = to.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        }
    }

    fn sync(&self) {
        self.player.set_mix(Mix { segments: self.edit.segments.clone(), tracks: self.edit.audio.iter().map(|a| (a.index, if a.muted { 0.0 } else { a.volume }, a.voice)).collect(), sounds: self.edit.sounds.clone() });
    }

    pub fn edited(&self) -> Option<Edit> {
        (self.edit != self.original).then(|| self.edit.clone())
    }

    fn mute(&mut self, v: &mut f32) {
        // Sıfıra kısılmışsa simge sesi yeniden açar
        if *v <= 0.0 {
            *v = 1.0;
            self.silent = false;
        } else {
            self.silent = !self.silent;
        }
    }

    fn toggle_play(&mut self) {
        let on = !self.player.wants_play();
        self.player.play(on);
        self.flash = Some((Instant::now(), on));
    }

    fn restore(&mut self, i: usize) {
        self.at = i;
        self.edit = self.history[i].clone();
        self.seg = self.seg.min(self.edit.segments.len() - 1);
        self.text = self.text.filter(|&t| t < self.edit.texts.len());
        self.cover = self.cover.filter(|&c| c < self.edit.covers.len());
        self.sound = self.sound.filter(|&s| s < self.edit.sounds.len());
        self.sync();
    }

    fn split(&mut self) {
        let t = self.player.pos();
        if self.edit.split(t) {
            self.seg = self.edit.segments.iter().position(|s| s.0 == t).unwrap_or(0);
        }
    }

    /// Boş yerleri arka planda arar; sonuç `gaps_found` ile gelir.
    fn find_gaps(&mut self, ctx: &Context, what: Keep) {
        let mut e = self.edit.clone();
        if let Some((before, _)) = self.cut.as_ref().filter(|c| c.1 == e.segments) {
            e.segments = before.clone();
        }
        self.seeking = true;
        let (tx, ctx, path, stop, now) = (self.tx.clone(), ctx.clone(), self.path.clone(), self.stop.clone(), self.edit.segments.clone());
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            let check = || if stop.load(Ordering::Relaxed) { Err(String::new()) } else { Ok(()) };
            let r = hear(&path, &e, &check).map(|h| kept(&e.segments, &h, what));
            let _ = tx.send(Loaded::Gaps(now, e.segments, r));
            ctx.request_repaint();
        });
    }

    fn gaps_found(&mut self, now: Parts, before: Parts, r: Res<Parts>, app: &mut App) {
        self.seeking = false;
        let sum = |v: &Parts| v.iter().map(|s| s.1 - s.0).sum::<f64>();
        let v = match r {
            Ok(v) => v,
            Err(e) => return app.note(trf!("Klibin sesi okunamadı: {e}", "Could not read the clip's audio: {e}"), true),
        };
        // Aranırken klip kırpılmış ya da geri alınmışsa eski sonuç uygulanmaz
        if self.edit.segments != now {
            return app.note(tr!("Boşluklar aranırken klip değişti; yeniden dene", "The clip changed while looking for gaps; try again"), true);
        }
        if v.is_empty() {
            return app.note(tr!("Klipte konuşma ya da belirgin bir ses bulunamadı", "No speech or distinct sound found in the clip"), true);
        }
        let gone = sum(&before) - sum(&v);
        if gone < 0.5 {
            return app.note(tr!("Atılacak boşluk yok", "There are no gaps to cut"), false);
        }
        app.note(trf!("{:.0} saniyelik boşluk atıldı (geri almak için Ctrl+Z)", "Cut {:.0} seconds of gaps (Ctrl+Z to undo)", gone), false);
        self.cut = Some((before, v.clone()));
        self.edit.segments = v;
        self.seg = 0;
        self.sync();
        self.player.seek(self.edit.segments[0].0);
    }

    fn remove_selected(&mut self) {
        if let Some(t) = self.text.take() {
            self.edit.texts.remove(t);
        } else if let Some(c) = self.cover.take() {
            self.edit.covers.remove(c);
        } else if let Some(s) = self.sound.take() {
            self.edit.sounds.remove(s);
        } else if self.edit.segments.len() > 1 {
            self.edit.segments.remove(self.seg);
            self.seg = self.seg.min(self.edit.segments.len() - 1);
        }
    }

    /// Zaman çizelgesindeki öğeyi seçer
    fn select_item(&mut self, i: usize) {
        match i.checked_sub(self.edit.texts.len()) {
            None => self.select_text(i),
            Some(c) => match c.checked_sub(self.edit.covers.len()) {
                None => self.select_cover(c),
                Some(s) => self.select_sound(s),
            },
        }
    }

    fn deselect(&mut self) {
        (self.text, self.cover, self.sound) = (None, None, None);
    }

    fn select_sound(&mut self, i: usize) {
        self.deselect();
        self.sound = Some(i);
        self.panel = true;
        self.open[0] = true;
    }

    fn select_cover(&mut self, i: usize) {
        self.deselect();
        self.cover = Some(i);
        self.panel = true;
        self.open[0] = true;
    }

    fn select_text(&mut self, i: usize) {
        self.deselect();
        self.text = Some(i);
        self.panel = true;
        self.open[0] = true;
    }

    fn step(&self, frames: f64) {
        self.player.seek(self.player.pos() + frames / self.player.info.fps.max(1.0) as f64);
    }

    fn keys(&mut self, ctx: &Context, app: &mut App) -> Option<Exit> {
        if ctx.wants_keyboard_input() {
            self.typing = true;
            return None;
        }
        // egui, Esc'te yazı alanının odağını kare başında kaldırır; o basış editörü kapatmasın
        let typing = std::mem::take(&mut self.typing);
        if typing || Popup::is_any_open(ctx) {
            return None;
        }
        let k = |k| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        if k(Key::Escape) {
            if app.fullscreen {
                app.fullscreen = false;
            } else {
                return Some(Exit::Close);
            }
        }
        if k(Key::PageUp) {
            return app.neighbour(&self.path, -1).map(|c| Exit::Go(Box::new(c)));
        }
        if k(Key::PageDown) {
            return app.neighbour(&self.path, 1).map(|c| Exit::Go(Box::new(c)));
        }
        if k(Key::F) {
            app.fullscreen = !app.fullscreen;
        }
        if super::dialogs::space_pressed(ctx) {
            self.toggle_play();
        }
        for (key, d) in [(Key::ArrowUp, 0.05), (Key::ArrowDown, -0.05)] {
            if k(key) {
                let v = &mut app.cfg.preview_volume;
                *v = ((*v + d) * 20.0).round().clamp(0.0, 20.0) / 20.0;
                self.silent = false;
            }
        }
        if k(Key::M) {
            self.mute(&mut app.cfg.preview_volume);
        }
        if k(Key::S) {
            self.split();
        }
        if k(Key::Delete) {
            self.remove_selected();
        }
        if k(Key::ArrowLeft) {
            self.step(-1.0);
        }
        if k(Key::ArrowRight) {
            self.step(1.0);
        }
        if k(Key::Home) {
            self.player.seek(self.edit.segments[0].0);
        }
        if k(Key::End) {
            self.to_end();
        }
        let c = |k| ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, k));
        if c(Key::Z) && self.at > 0 {
            self.restore(self.at - 1);
        }
        if c(Key::Y) && self.at + 1 < self.history.len() {
            self.restore(self.at + 1);
        }
        None
    }

    fn to_end(&self) {
        self.player.seek(self.edit.segments.last().unwrap().1 - 0.05);
    }

    pub fn ui(&mut self, ctx: &Context, app: &mut App) -> Option<Exit> {
        while let Ok(l) = self.rx.try_recv() {
            match l {
                Loaded::Wave(i, w) => {
                    self.waves.insert(i, w);
                }
                Loaded::Gaps(now, before, r) => self.gaps_found(now, before, r, app),
            }
        }
        self.player.set_volume(if self.silent { 0.0 } else { app.cfg.preview_volume * app.cfg.preview_volume });
        let mut exit = None;
        if app.dialog.is_none() {
            exit = self.keys(ctx, app);
        } else if self.player.playing() {
            self.player.play(false);
        }
        if app.fullscreen {
            CentralPanel::default().frame(Frame::NONE.fill(Color32::BLACK)).show(ctx, |ui| self.preview(ui));
            return exit;
        }
        TopBottomPanel::top("ust").exact_height(56.0).show_separator_line(false).frame(Frame::NONE.fill(BG).inner_margin(Margin { left: 12, right: 14, top: 0, bottom: 0 })).show(ctx, |ui| {
            if let Some(e) = appear(ui, 0.0, |ui| self.info_bar(ui, app)) {
                exit = Some(e);
            }
        });
        let n = (self.edit.audio.len() + self.rows().1) as f32;
        // Metin eklenip silinince şerit alanı yumuşakça büyür
        let h = 66.0 + RULER + CLIP_H + GAP + follow(ctx, Id::new("serit-boyu"), n * (LANE_H + GAP), 18.0) + 10.0;
        TopBottomPanel::bottom("zaman")
            .exact_height(h.min(ctx.content_rect().height() * 0.55))
            .show_separator_line(false)
            .frame(Frame::NONE.fill(PANEL).corner_radius(CornerRadius { nw: 16, ne: 16, sw: 0, se: 0 }).inner_margin(Margin { left: 14, right: 16, top: 8, bottom: 6 }))
            .show(ctx, |ui| {
                appear(ui, 0.1, |ui| {
                    self.transport(ui, app);
                    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.lanes(ui));
                })
            });
        let t = hot(ctx, Id::new("yan-panel"), self.panel, 0.24);
        SidePanel::right("ozellik").exact_width(lerp(36.0..=344.0, t)).resizable(false).show_separator_line(false).frame(Frame::NONE.fill(BG).inner_margin(Margin { left: 4, right: 10, top: 0, bottom: 12 })).show(ctx, |ui| appear(ui, 0.12, |ui| self.side(ui, app, t)));
        CentralPanel::default().frame(Frame::NONE.fill(BG).inner_margin(Margin { left: 14, right: 4, top: 0, bottom: 12 })).show(ctx, |ui| {
            let t = ease(ctx, self.born, 0.0, 0.3);
            faded(ui, t, Vec2::ZERO, |ui| self.preview(ui));
        });

        if !ctx.input(|i| i.pointer.any_down()) && !ctx.wants_keyboard_input() && self.history[self.at] != self.edit {
            self.history.truncate(self.at + 1);
            self.history.push(self.edit.clone());
            if self.history.len() > 100 {
                self.history.remove(0);
            }
            self.at = self.history.len() - 1;
            self.sync();
        }
        if self.texts.len() > 24 {
            self.texts.clear();
        }
        exit
    }

    fn info_bar(&mut self, ui: &mut Ui, app: &mut App) -> Option<Exit> {
        let mut exit = None;
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if button(ui, ic::BACK, tr!("Klipler", "Clips"), None, true).on_hover_text(tr!("Kliplere dön (Esc)", "Back to clips (Esc)")).clicked() {
                exit = Some(Exit::Close);
            }
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if button(ui, ic::CLOSE, "", None, true).on_hover_text(tr!("Klibi kapat (Esc)", "Close clip (Esc)")).clicked() {
                    exit = Some(Exit::Close);
                }
                ui.add_space(6.0);
                for (d, i, t) in [(1, ic::RIGHT, tr!("Sonraki klip (Page Down)", "Next clip (Page Down)")), (-1, ic::LEFT, tr!("Önceki klip (Page Up)", "Previous clip (Page Up)"))] {
                    let c = app.neighbour(&self.path, d);
                    if icon_button(ui, i, t, c.is_some()).clicked() {
                        exit = c.map(|c| Exit::Go(Box::new(c)));
                    }
                }
                ui.add_space(8.0);
                let i = &self.player.info;
                ui.label(dim(format!("{}p · {:.0} FPS · {}", i.width.min(i.height), i.fps, fmt_size(self.clip.size))).size(13.0)).on_hover_text(fmt_date(self.clip.time));
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let fav = app.meta.get(&self.path).fav;
                    let r = icon_button(ui, if fav { ic::STAR_ON } else { ic::STAR }, tr!("Favori", "Favorite"), true);
                    let on = hot(ui.ctx(), r.id.with("sari"), fav, 0.25);
                    ui.painter().text(r.rect.center(), Align2::CENTER_CENTER, ic::STAR_ON, FontId::new(16.0, icons()), GOLD.gamma_multiply(on));
                    if r.clicked() {
                        app.meta.edit(&self.path, |m| m.fav = !m.fav);
                    }
                    let r = ui.add(Label::new(strong(&self.name, 16.0)).truncate().sense(Sense::click()));
                    if r.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tr!("Yeniden adlandır", "Rename")).clicked() {
                        app.dialog = Some(Dialog::Rename { path: self.path.clone(), name: self.name.clone() });
                    }
                });
            });
        });
        exit
    }

    fn text_tex(&mut self, ctx: &Context, t: &TextItem, size: Vec2) -> Option<(TextureId, Vec2)> {
        let (w, h) = (size.x.round() as u32, size.y.round() as u32);
        let k = TextKey(t.shown().into(), t.font, (t.size * 1e4) as u32, w << 16 | h, t.color, t.outline, t.boxed);
        if !self.texts.contains_key(&k) {
            let i = t.image(w as f32, h as f32).ok()?;
            let s = vec2(i.w as f32, i.h as f32);
            self.texts.insert(k.clone(), (ctx.load_texture("metin", to_color(&i), TextureOptions::LINEAR), s));
        }
        self.texts.get(&k).map(|(t, s)| (t.id(), *s))
    }

    fn preview(&mut self, ui: &mut Ui) {
        let area = ui.available_rect_before_wrap();
        let (w, h) = (self.player.info.width, self.player.info.height);
        let c = self.edit.crop(w, h);
        let (cw, ch) = ((c.right - c.left) as f32, (c.bottom - c.top) as f32);
        let k = (area.width() / cw).min(area.height() / ch);
        let r = Rect::from_center_size(area.center(), vec2(cw * k, ch * k));
        let uv = Rect::from_min_max(pos2(c.left as f32 / w as f32, c.top as f32 / h as f32), pos2(c.right as f32 / w as f32, c.bottom as f32 / h as f32));
        ui.painter().add(epaint::RectShape::filled(r, 12, Color32::WHITE).with_texture(TextureId::User(VIDEO_TEX), uv));
        let bg = ui.interact(area, ui.id().with("onizleme"), Sense::click());
        // Basar basmaz: bırakmayı beklemek, eli hafif kayan tıklamaları kaçırıyordu
        if bg.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) && !Popup::is_any_open(ui.ctx()) {
            self.deselect();
            self.toggle_play();
        }
        let ppp = ui.ctx().pixels_per_point();
        self.covers(ui, r, c, k);
        let pos = self.player.pos();
        for i in 0..self.edit.texts.len() {
            let t = self.edit.texts[i].clone();
            if t.text.trim().is_empty() || pos < t.start || pos >= t.end && self.text != Some(i) {
                continue;
            }
            let Some((id, s)) = self.text_tex(ui.ctx(), &t, r.size() * ppp) else { continue };
            let (cx, cy) = t.center(s.x / ppp / r.width(), s.y / ppp / r.height());
            let tr = Rect::from_center_size(r.min + vec2(cx, cy) * r.size(), s / ppp);
            ui.painter().with_clip_rect(r).image(id, tr, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            let resp = ui.interact(tr, ui.id().with(("metin", i)), Sense::click_and_drag());
            if resp.clicked() || resp.drag_started() {
                self.select_text(i);
            }
            if resp.dragged() {
                let d = resp.drag_delta() / r.size();
                let e = &mut self.edit.texts[i];
                e.x = (cx + d.x).clamp(0.0, 1.0);
                e.y = (cy + d.y).clamp(0.0, 1.0);
            }
            if self.text == Some(i) || resp.hovered() {
                ui.painter().rect_stroke(tr, 3, Stroke::new(1.5_f32, ACCENT), StrokeKind::Outside);
            }
            resp.on_hover_cursor(CursorIcon::Grab);
        }
        // Oynat / duraklat: büyüyüp kaybolan simge
        if let Some((at, on)) = self.flash {
            let t = ease(ui.ctx(), at, 0.0, 0.5);
            if t < 1.0 {
                let (c, k) = (r.center(), 1.0 - t);
                ui.painter().circle_filled(c, 30.0 + 24.0 * t, Color32::from_black_alpha((150.0 * k) as u8));
                play_shape(ui.painter(), c, 1.7 + 0.8 * t, on as u8 as f32, Color32::WHITE.gamma_multiply(k));
            } else {
                self.flash = None;
            }
        }
    }

    fn cover_tex(&mut self, ctx: &Context, p: &str) -> Option<TextureId> {
        if !self.images.contains_key(p) {
            let t = load_scaled(Path::new(p), None).ok().map(|i| ctx.load_texture("resim", to_color(&i), TextureOptions::LINEAR));
            self.images.insert(p.into(), t);
        }
        self.images[p].as_ref().map(|t| t.id())
    }

    /// Resim ve kutuları çizer; seçili olan taşınır, tutamaklarından boyutlanır.
    /// `r`: görüntünün ekrandaki yeri, `crop`: kaynaktaki alanı, `k`: ekran / kaynak ölçeği
    fn covers(&mut self, ui: &mut Ui, r: Rect, crop: windows::Win32::Foundation::RECT, k: f32) {
        let (w, h) = (self.player.info.width as f32 * k, self.player.info.height as f32 * k);
        let full = Rect::from_min_size(r.min - vec2(crop.left as f32, crop.top as f32) * k, vec2(w, h));
        let (pos, dur) = (self.player.pos(), self.player.info.duration);
        for i in 0..self.edit.covers.len() {
            let c = self.edit.covers[i].clone();
            let (a, b) = c.span(dur);
            let on = self.cover == Some(i);
            if !on && !(a..b).contains(&pos) {
                continue;
            }
            let cr = Rect::from_center_size(full.min + vec2(c.x * w, c.y * h), vec2(c.w * w, c.h * h));
            let p = ui.painter().with_clip_rect(r);
            match c.image.as_deref().and_then(|p| self.cover_tex(ui.ctx(), p)) {
                Some(t) => {
                    p.image(t, cr, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                }
                None => {
                    p.rect_filled(cr, 0, Color32::from_rgb(c.color[0], c.color[1], c.color[2]));
                }
            }
            let resp = ui.interact(cr.intersect(r), ui.id().with(("ortu", i)), Sense::click_and_drag());
            if resp.clicked() || resp.drag_started() {
                self.select_cover(i);
            }
            if resp.dragged() {
                let d = resp.drag_delta();
                self.edit.covers[i].moved(d.x / w, d.y / h);
            }
            if on || resp.hovered() {
                ui.painter().rect_stroke(cr.intersect(r), 0, Stroke::new(1.5_f32, ACCENT), StrokeKind::Outside);
            }
            resp.on_hover_cursor(CursorIcon::Grab);
            if !on {
                continue;
            }
            for (sx, sy) in [(-1i8, 0i8), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)] {
                let at = r.clamp(cr.center() + vec2(sx as f32 * cr.width(), sy as f32 * cr.height()) / 2.0);
                let g = ui.interact(Rect::from_center_size(at, Vec2::splat(18.0)), ui.id().with(("ortu-tut", i, sx, sy)), Sense::drag());
                let t = hot(ui.ctx(), g.id, g.hovered() || g.dragged(), 0.14);
                ui.painter().circle(at, 5.0 + 1.5 * t, Color32::WHITE, Stroke::new(2.0_f32, ACCENT));
                if let Some(m) = g.interact_pointer_pos().filter(|_| g.dragged()) {
                    let m = (m - full.min) / vec2(w, h);
                    self.edit.covers[i].resize(sx, sy, m.x, m.y);
                }
                g.on_hover_cursor(match (sx, sy) {
                    (_, 0) => CursorIcon::ResizeHorizontal,
                    (0, _) => CursorIcon::ResizeVertical,
                    _ if sx == sy => CursorIcon::ResizeNwSe,
                    _ => CursorIcon::ResizeNeSw,
                });
            }
        }
    }

    /// Video boyunca görünen yeni resim ya da kutu; görünen alanın ortasına konur.
    fn add_cover(&mut self, image: Option<String>, w: f32, h: f32) {
        let i = &self.player.info;
        let c = self.edit.crop(i.width, i.height);
        let (x, y) = ((c.left + c.right) as f32 / 2.0 / i.width as f32, (c.top + c.bottom) as f32 / 2.0 / i.height as f32);
        self.edit.covers.push(Cover { image, color: [20; 3], x, y, w, h, start: 0.0, end: i.duration });
        self.select_cover(self.edit.covers.len() - 1);
    }

    pub fn add_image(&mut self, p: &Path) -> Res<()> {
        if self.edit.covers.len() >= MAX_COVERS {
            return Err(trf!("bir klibe en çok {MAX_COVERS} tane eklenir", "a clip can have up to {MAX_COVERS}"));
        }
        let i = load_scaled(p, None)?;
        // Asıl resim taşınsa ya da silinse de klipteki kalır
        let b = std::fs::read(p).ctx(tr!("okunamadı", "could not read"))?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&b, &mut h);
        let dir = config_dir().join("resimler");
        std::fs::create_dir_all(&dir).ctx(tr!("klasör", "folder"))?;
        let to = dir.join(format!("{:016x}.{}", std::hash::Hasher::finish(&h), p.extension().unwrap_or_default().to_string_lossy().to_lowercase()));
        if !to.exists() {
            std::fs::write(&to, b).ctx(tr!("kopyalanamadı", "could not copy"))?;
        }
        // Görüntünün üçte birine sığar, oranı bozulmaz
        let v = &self.player.info;
        let (rw, rh) = (i.w as f32 / v.width as f32, i.h as f32 / v.height as f32);
        let k = 0.35 / rw.max(rh);
        self.add_cover(Some(to.to_string_lossy().into_owned()), rw * k, rh * k);
        Ok(())
    }

    fn cover_panel(&mut self, ui: &mut Ui) {
        let Some(i) = self.cover else { return };
        let (dur, pos) = (self.player.info.duration, self.player.pos());
        let c = &mut self.edit.covers[i];
        ui.label(dim(tr!("Görüntünün üstünde sürükle, kenarlarından boyutlandır.", "Drag it on the video and resize it from the edges.")));
        if c.image.is_none() {
            ui.label(dim(tr!("Renk", "Color")));
            swatches(ui, &mut c.color);
        }
        let (a, b) = c.span(dur);
        let mut all = a.is_infinite() && b.is_infinite();
        ui.horizontal(|ui| {
            ui.label(tr!("Video boyunca göster", "Show for the whole video"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if toggle(ui, &mut all).changed() {
                    let start = pos.min((dur - 1.0).max(0.0));
                    (c.start, c.end) = if all { (0.0, dur) } else { (start, (start + 4.0).min(dur)) };
                }
            });
        });
        if !all {
            ui.label(dim(tr!("Süresini aşağıdaki şeridin uçlarından ayarla.", "Set its timing with the ends of the bar below.")));
        }
        if button(ui, ic::DELETE, tr!("Sil", "Delete"), None, true).clicked() {
            self.edit.covers.remove(i);
            self.cover = None;
        }
    }

    fn side(&mut self, ui: &mut Ui, app: &mut App, t: f32) {
        let area = ui.max_rect();
        // Panelin gövdesi: arka plandan koyu, ince çerçeveli kutu
        let body = area.with_min_x(area.left() + 16.0);
        if t > 0.0 {
            let p = ui.painter().with_clip_rect(area.expand(1.0));
            p.rect(body, 14, SIDE.gamma_multiply(t), Stroke::new(1.0_f32, CARD_HI.gamma_multiply(t)), StrokeKind::Inside);
        }
        let b = Rect::from_center_size(pos2(area.left() + 13.0, area.center().y), vec2(26.0, 44.0));
        let r = ui.interact(b, ui.id().with("daralt"), Sense::click());
        let h = hot(ui.ctx(), r.id, r.hovered(), 0.14);
        ui.painter().rect_filled(b.shrink2(vec2(3.0, 0.0)), 8, CARD_HI.lerp_to_gamma(RAIL, 0.7 * h));
        chevron(ui.painter(), b.center(), std::f32::consts::FRAC_PI_2 * (1.0 - 2.0 * t), DIM.lerp_to_gamma(TEXT, h));
        if r.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(if self.panel { tr!("Paneli gizle", "Hide panel") } else { tr!("Paneli göster", "Show panel") }).clicked() {
            self.panel = !self.panel;
        }
        if t <= 0.0 {
            return;
        }
        // Panel daralırken içerik yeniden dizilmez, yalnızca kırpılır
        let inner = Rect::from_min_size(pos2(area.left() + 40.0, area.top() + 14.0), vec2(280.0, area.height() - 24.0));
        let mut ui = ui.new_child(UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Min)));
        ui.set_clip_rect(ui.clip_rect().intersect(area));
        ui.multiply_opacity(t);
        ScrollArea::vertical().auto_shrink(false).show(&mut ui, |ui| {
            ui.set_width(ui.available_width() - 4.0);
            ui.label(strong(tr!("Klip ayrıntıları", "Clip details"), 16.0));
            ui.add_space(4.0);
            ui.separator();
            let mut open = self.open;
            if self.text.is_some() {
                fold(ui, tr!("Metin", "Text"), &mut open[0], |ui| {
                    self.text_panel(ui);
                    ui.add_space(10.0);
                });
                ui.separator();
            }
            if let Some(c) = self.cover {
                fold(ui, cover_name(&self.edit.covers[c]), &mut open[0], |ui| {
                    self.cover_panel(ui);
                    ui.add_space(10.0);
                });
                ui.separator();
            }
            if let Some(s) = self.sound {
                let name = self.edit.sounds[s].what.label().to_string();
                fold(ui, &name, &mut open[0], |ui| {
                    self.sound_panel(ui, app);
                    ui.add_space(10.0);
                });
                ui.separator();
            }
            fold(ui, tr!("Tuval boyutu", "Canvas size"), &mut open[1], |ui| {
                segmented(ui, &mut self.edit.aspect, &Aspect::ALL.map(|a| (a, a.label())));
                ui.label(dim(tr!("9:16; TikTok, Shorts ve Reels için.", "9:16; for TikTok, Shorts and Reels.")));
                reveal(ui, ui.id().with("konum"), self.edit.aspect != Aspect::Original, |ui| {
                    ui.label(tr!("Kırpma konumu", "Crop position"));
                    slider(ui, &mut self.edit.crop_pos, 0.0..=1.0, 0.5, 240.0, ACCENT);
                });
                ui.add_space(10.0);
            });
            ui.separator();
            fold(ui, tr!("Açıklama", "Description"), &mut open[2], |ui| {
                let mut d = app.meta.get(&self.path).desc.clone();
                if ui.add(TextEdit::multiline(&mut d).desired_rows(3).desired_width(f32::INFINITY).margin(vec2(12.0, 10.0)).background_color(CARD).hint_text(tr!("Bu klip hakkında bir not yaz", "Write a note about this clip"))).changed() {
                    app.meta.edit(&self.path, |m| m.desc = d);
                }
                ui.add_space(10.0);
            });
            ui.separator();
            fold(ui, tr!("Paylaşım geçmişi", "Share history"), &mut open[3], |ui| {
                let m = app.meta.get(&self.path);
                if m.shares.is_empty() {
                    ui.label(dim(tr!("Bu klip henüz paylaşılmadı.", "This clip has not been shared yet.")));
                }
                for (t, to) in m.shares.iter().rev() {
                    ui.label(to);
                    ui.label(dim(fmt_date(std::time::UNIX_EPOCH + std::time::Duration::from_secs(*t))));
                }
                ui.add_space(10.0);
            });
            // Metin seçilince bölümü select_text de açabilir
            let text = self.open[0];
            self.open = open;
            self.open[0] |= text && open[0];
        });
    }

    fn add_text(&mut self) {
        // Oynatma çizgisi kesilen yerdeyse ya da bölümün sonundaysa metin görünür kısma alınır
        let (a, d) = self.edit.segments[self.seg];
        let start = self.player.pos().clamp(a, (d - 1.0).max(a));
        self.edit.texts.push(TextItem { text: tr!("Metin", "Text").into(), font: 0, x: 0.5, y: 0.2, size: 0.09, color: [255; 3], outline: true, boxed: false, caps: false, start, end: (start + 4.0).min(d) });
        self.select_text(self.edit.texts.len() - 1);
    }

    /// Üstte ve altta kalın beyaz yazı; video boyunca durur
    fn add_meme(&mut self) {
        let end = self.player.info.duration;
        for (t, y) in [(tr!("Alt yazı", "Bottom text"), 1.0), (tr!("Üst yazı", "Top text"), 0.0)] {
            self.edit.texts.push(TextItem { text: t.into(), font: 1, x: 0.5, y, size: 0.13, color: [255; 3], outline: true, boxed: false, caps: true, start: 0.0, end });
        }
        self.select_text(self.edit.texts.len() - 1);
    }

    /// Efekti beyaz çizginin olduğu yere koyar
    fn add_sound(&mut self, what: What, cfg: &crate::config::Config) -> Res<()> {
        if self.edit.sounds.len() >= MAX_SOUNDS {
            return Err(trf!("bir klibe en çok {MAX_SOUNDS} tane eklenir", "a clip can have up to {MAX_SOUNDS}"));
        }
        let len = what.pcm()?.len() as f64 / 96000.0;
        let segs = &self.edit.segments;
        // Çizgi kesilen yerdeyse efekt sıradaki korunan parçanın başına gelir
        let pos = self.player.pos();
        let start = segs.iter().find(|s| pos < s.1 - 0.05).map_or(segs[0].0, |s| pos.max(s.0));
        self.edit.sounds.push(Sound { what, volume: 1.0, start, end: start + len });
        self.select_sound(self.edit.sounds.len() - 1);
        // Oynarken efekt zaten videoyla birlikte duyulur
        if !self.player.playing() {
            self.listen(self.edit.sounds.len() - 1, cfg);
        }
        Ok(())
    }

    pub fn add_sound_file(&mut self, p: &Path, cfg: &crate::config::Config) -> Res<()> {
        // Asıl dosya taşınsa ya da silinse de klipteki kalır
        let b = std::fs::read(p).ctx(tr!("okunamadı", "could not read"))?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&b, &mut h);
        let dir = config_dir().join("sesler");
        std::fs::create_dir_all(&dir).ctx(tr!("klasör", "folder"))?;
        let to = dir.join(format!("{:016x}.{}", std::hash::Hasher::finish(&h), p.extension().unwrap_or_default().to_string_lossy().to_lowercase()));
        let fresh = !to.exists();
        if fresh {
            std::fs::write(&to, b).ctx(tr!("kopyalanamadı", "could not copy"))?;
        }
        let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let what = What::File(to.to_string_lossy().into_owned(), name);
        // Açılamayan dosyanın kopyası kalmasın
        if let Err(e) = what.pcm() {
            if fresh {
                let _ = std::fs::remove_file(&to);
            }
            return Err(e);
        }
        self.add_sound(what, cfg)
    }

    /// Efekti tek başına çalar
    fn listen(&mut self, i: usize, cfg: &crate::config::Config) {
        self.trial.store(true, Ordering::Relaxed);
        if self.silent {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.trial = stop.clone();
        let s = &self.edit.sounds[i];
        let (what, vol) = (s.what.clone(), s.volume * cfg.preview_volume * cfg.preview_volume);
        std::thread::spawn(move || {
            if let Err(e) = super::player::once(&what, vol, stop) {
                crate::util::log(&format!("efekt çalınamadı: {e}"));
            }
        });
    }

    fn sound_panel(&mut self, ui: &mut Ui, app: &App) {
        let Some(i) = self.sound else { return };
        let s = &mut self.edit.sounds[i];
        ui.label(dim(tr!("Aşağıdaki şeridi sürükleyerek yerini, sağ ucundan süresini ayarla.", "Drag the bar below to move it; drag its right end to shorten it.")));
        ui.label(dim(tr!("Ses düzeyi", "Volume")));
        let r = slider(ui, &mut s.volume, 0.0..=2.0, 1.0, 236.0, FX_COL);
        r.on_hover_text(trf!("%{:.0} (çift tık: %100)", "{:.0}% (double-click: 100%)", s.volume * 100.0));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if button(ui, ic::VOLUME, tr!("Dinle", "Listen"), None, true).clicked() {
                self.listen(i, &app.cfg);
            }
            if button(ui, ic::DELETE, tr!("Sil", "Delete"), None, true).clicked() {
                self.edit.sounds.remove(i);
                self.sound = None;
            }
        });
    }

    /// Metin, resim ve efektlerin şerit sıraları ve toplam sıra sayısı. Çakışmayan efektler aynı sırayı paylaşır.
    fn rows(&self) -> (Vec<usize>, usize) {
        let own = self.edit.texts.len() + self.edit.covers.len();
        let mut v: Vec<usize> = (0..own).collect();
        let mut taken: Vec<Vec<(f64, f64)>> = vec![];
        // Kısa efektin adı da sığsın diye şeritte en az bu kadar yer tutar
        let least = self.view.1 * 0.09;
        for s in &self.edit.sounds {
            let (a, b) = (s.start, s.end.max(s.start + least));
            let k = taken.iter().position(|r| r.iter().all(|o| b <= o.0 || a >= o.1)).unwrap_or(taken.len());
            if k == taken.len() {
                taken.push(vec![]);
            }
            taken[k].push((a, b));
            v.push(own + k);
        }
        (v, own + taken.len())
    }

    fn text_panel(&mut self, ui: &mut Ui) {
        let Some(i) = self.text else { return };
        let t = &mut self.edit.texts[i];
        ui.add(TextEdit::multiline(&mut t.text).desired_rows(2).desired_width(f32::INFINITY).margin(vec2(10.0, 8.0)));
        ComboBox::from_id_salt("yazi").width(236.0).selected_text(text::FONTS[t.font]).show_ui(ui, |ui| {
            for (n, f) in text::FONTS.iter().enumerate() {
                ui.selectable_value(&mut t.font, n, *f);
            }
        });
        ui.label(dim(tr!("Boyut", "Size")));
        slider(ui, &mut t.size, 0.03..=0.3, 0.09, 236.0, ACCENT);
        ui.label(dim(tr!("Renk", "Color")));
        swatches(ui, &mut t.color);
        for (n, v) in [(tr!("Kenarlık", "Outline"), &mut t.outline), (tr!("Arka plan", "Background"), &mut t.boxed), (tr!("Büyük harf", "All caps"), &mut t.caps)] {
            ui.horizontal(|ui| {
                ui.label(n);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| toggle(ui, v));
            });
        }
        if button(ui, ic::DELETE, tr!("Metni sil", "Delete text"), None, true).clicked() {
            self.edit.texts.remove(i);
            self.text = None;
        }
    }

    /// Kaynak kalitesinde, tek tıkla yeni dosya
    fn save_trim(&self, app: &mut App) {
        let i = &self.player.info;
        let mbit = (self.clip.size as f64 * 8.0 / i.duration.max(0.1) * 1.1).clamp(6e6, 100e6);
        let out = unique_path(self.path.parent().unwrap_or(Path::new(".")), &trf!("{} (kırpılmış)", "{} (trimmed)", self.name), "mp4");
        let (src, e) = (self.path.clone(), self.edit.clone());
        let o = Opts { height: 0, fps: 0, bitrate: mbit as u32, codec: Codec::H264, limit: None, stems: true };
        app.run_job(tr!("Kırpma kaydediliyor", "Saving trim"), move |pr| export(&src, &out, &e, &o, pr).map(|_| trf!("Kaydedildi: {}", "Saved: {}", out.file_name().unwrap_or_default().to_string_lossy())));
    }

    fn snapshot(&self, app: &mut App) {
        let (gpu, src, t, half) = (app.gpu.clone(), self.path.clone(), self.player.pos(), 0.5 / self.player.info.fps.max(1.0) as f64);
        let size = (self.player.info.width, self.player.info.height);
        let dur = self.player.info.duration;
        let covers: Vec<_> = self.edit.covers.iter().filter(|c| (c.span(dur).0..c.span(dur).1).contains(&t)).cloned().collect();
        let out = unique_path(self.path.parent().unwrap_or(Path::new(".")), &trf!("{} kare", "{} frame", self.name), "png");
        app.run_job(tr!("Kare kaydediliyor", "Saving frame"), move |_| {
            let mut i = Grabber::new(&gpu, &src, size)?.grab_exact(t, half)?;
            // Gizlenen yer resimde de gizli kalır
            for c in &covers {
                c.stamp(&mut i)?;
            }
            save_image(&out, &i)?;
            Ok(trf!("Kare kaydedildi: {}", "Frame saved: {}", out.file_name().unwrap_or_default().to_string_lossy()))
        });
    }

    fn transport(&mut self, ui: &mut Ui, app: &mut App) {
        let (all, _) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::hover());
        let vol = if all.width() > 1240.0 { 100.0 } else { 56.0 };
        // Ortadaki düğmelere yer kalacak kadar aracın adı yazılır; önce anlaşılması zor olanlar
        let gaps = if self.seeking { tr!("Aranıyor…", "Looking…") } else { tr!("Boşlukları at", "Cut gaps") };
        let mut names = [gaps, tr!("Efekt", "Effect"), tr!("Metin", "Text"), tr!("Resim", "Picture"), tr!("Böl", "Split")];
        let mut room = all.width() / 2.0 - vol - 142.0 - 312.0;
        for n in &mut names {
            room -= ui.painter().layout_no_wrap((*n).into(), FontId::new(14.0, semi()), TEXT).size().x + 18.0;
            if room < 0.0 {
                *n = "";
            }
        }
        // Sol: düzenleme araçları
        enter(ui, all, Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if button(ui, ic::CUT, names[4], None, true).on_hover_text(tr!("Beyaz çizginin olduğu yerden böl (S)", "Split at the white line (S)")).clicked() {
                self.split();
            }
            let room = self.edit.texts.len() < 6;
            let b = button(ui, ic::TYPE, names[2], None, room).on_hover_text(tr!("Klibe yazı ekle", "Add text to the clip"));
            if room {
                menu(Popup::menu(&b), 230.0, |ui| {
                    if menu_item(ui, ic::TYPE, tr!("Düz metin", "Plain text"), None, true) {
                        self.add_text();
                    }
                    if menu_item(ui, ic::SMILE, tr!("Meme yazısı (üstte ve altta)", "Meme text (top and bottom)"), None, self.edit.texts.len() < 5) {
                        self.add_meme();
                    }
                });
            }
            let room = self.edit.sounds.len() < MAX_SOUNDS;
            let b = button(ui, ic::FX, names[1], None, room).on_hover_text(tr!("Beyaz çizginin olduğu yere ses efekti ekle", "Add a sound effect at the white line"));
            if room {
                menu(Popup::menu(&b), 486.0, |ui| {
                    let mut put = None;
                    Grid::new("efektler").num_columns(3).spacing(vec2(4.0, 0.0)).show(ui, |ui| {
                        for (i, &f) in Fx::ALL.iter().enumerate() {
                            ui.allocate_ui(vec2(158.0, 34.0), |ui| {
                                ui.set_width(158.0);
                                if menu_item(ui, ic::FX, f.label(), None, true) {
                                    put = Some(f);
                                }
                            });
                            if i % 3 == 2 {
                                ui.end_row();
                            }
                        }
                    });
                    menu_line(ui);
                    if menu_item(ui, ic::FOLDER, &trf!("Kendi sesini ekle… (en çok {:.0} sn)", "Add your own sound… (up to {:.0} sec)", LONGEST), None, true) {
                        app.pick(Pick::Sound);
                    }
                    if let Some(f) = put {
                        if let Err(e) = self.add_sound(What::Built(f), &app.cfg) {
                            app.note(trf!("Ses eklenemedi: {e}", "Could not add sound: {e}"), true);
                        }
                    }
                });
            }
            let b = button(ui, ic::PICTURE, names[3], None, self.edit.covers.len() < MAX_COVERS).on_hover_text(tr!("Videonun bir yerini resimle ya da düz renkle kapat", "Cover part of the video with a picture or a solid color"));
            if self.edit.covers.len() < MAX_COVERS {
                menu(Popup::menu(&b), 190.0, |ui| {
                    if menu_item(ui, ic::PICTURE, tr!("Resim seç…", "Choose picture…"), None, true) {
                        app.pick(Pick::Image);
                    }
                    if menu_item(ui, ic::COLOR, tr!("Düz renk kutu", "Solid color box"), None, true) {
                        self.add_cover(None, 0.25, 0.2);
                    }
                });
            }
            let why = |ui: &mut Ui, t: &str| {
                ui.spacing_mut().interact_size.y = 0.0;
                ui.horizontal(|ui| {
                    ui.add_space(40.0);
                    ui.label(dim(t));
                });
            };
            let on = !self.seeking && !self.edit.audio.is_empty();
            let b = button(ui, ic::GAPS, names[0], None, on).on_hover_text(tr!("Klibin boş geçen yerlerini keser", "Cuts the parts where nothing happens"));
            if on {
                menu(Popup::menu(&b), 300.0, |ui| {
                    if menu_item(ui, ic::VOLUME, tr!("Olaysız yerleri at", "Cut uneventful parts"), None, true) {
                        self.find_gaps(ui.ctx(), Keep::Sound);
                    }
                    why(ui, tr!("Konuşmalar ve oyundaki belirgin sesler kalır.", "Talking and distinct game sounds stay."));
                    menu_line(ui);
                    if menu_item(ui, ic::MIC, tr!("Yalnızca konuşmaları bırak", "Keep only the talking"), None, true) {
                        self.find_gaps(ui.ctx(), Keep::Talk);
                    }
                    why(ui, tr!("Kimsenin konuşmadığı her yer kesilir.", "Every part where no one talks is cut."));
                });
            }
            if icon_button(ui, ic::DELETE, tr!("Seçileni sil (Delete)", "Delete selected (Delete)"), self.edit.segments.len() > 1 || self.text.is_some() || self.cover.is_some() || self.sound.is_some()).clicked() {
                self.remove_selected();
            }
            if icon_button(ui, ic::UNDO, tr!("Geri al (Ctrl+Z)", "Undo (Ctrl+Z)"), self.at > 0).clicked() {
                self.restore(self.at - 1);
            }
            if icon_button(ui, ic::REDO, tr!("Yinele (Ctrl+Y)", "Redo (Ctrl+Y)"), self.at + 1 < self.history.len()).clicked() {
                self.restore(self.at + 1);
            }
        });
        // Orta: oynatma
        let step = 42.0;
        let mut b = |n: f32, g: Glyph, tip: &str| round_button(ui, pos2(all.center().x + n * step, all.center().y), if n == 0.0 { 22.0 } else { 17.0 }, g, tip).clicked();
        if b(-2.0, Glyph::Skip(false, true), tr!("Başa git (Home)", "Go to start (Home)")) {
            self.player.seek(self.edit.segments[0].0);
        }
        if b(-1.0, Glyph::Skip(false, false), tr!("Önceki kare (←)", "Previous frame (←)")) {
            self.step(-1.0);
        }
        if b(0.0, Glyph::Play(self.player.playing()), tr!("Oynat / duraklat (Boşluk)", "Play / pause (Space)")) {
            self.toggle_play();
        }
        if b(1.0, Glyph::Skip(true, false), tr!("Sonraki kare (→)", "Next frame (→)")) {
            self.step(1.0);
        }
        if b(2.0, Glyph::Skip(true, true), tr!("Sona git (End)", "Go to end (End)")) {
            self.to_end();
        }
        if b(3.0, Glyph::Icon(ic::FULL), tr!("Tam ekran (F)", "Full screen (F)")) {
            app.fullscreen = true;
        }
        // İzleme sesi: simge kapatır, kaydırıcı kısar. Klibin dosyasını değiştirmez.
        let w = vol;
        let right = all.center().x - 2.0 * step - 22.0;
        let v = &mut app.cfg.preview_volume;
        let quiet = self.silent || *v <= 0.0;
        if round_button(ui, pos2(right - w - 16.0, all.center().y), 17.0, Glyph::Icon(if quiet { ic::MUTE } else { ic::VOLUME }), tr!("Sesi kapat / aç (M)", "Mute / unmute (M)")).clicked() {
            self.mute(v);
        }
        enter(ui, Rect::from_center_size(pos2(right - w / 2.0, all.center().y), vec2(w, 24.0)), Layout::left_to_right(Align::Center), |ui| {
            let mut x = if self.silent { 0.0 } else { *v };
            let r = slider(ui, &mut x, 0.0..=1.0, 1.0, w, Color32::WHITE);
            if r.changed() {
                *v = x;
                self.silent = false;
            }
            r.on_hover_text(trf!("İzleme sesi %{:.0} (↑ ↓)", "Playback volume {:.0}% (↑ ↓)", x * 100.0));
        });
        // Sağ: kaydet ve paylaş
        enter(ui, all, Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let more = icon_button(ui, ic::MORE, tr!("Diğer", "More"), true);
            menu(Popup::menu(&more), 256.0, |ui| {
                if menu_item(ui, ic::PICTURE, tr!("Bu kareyi resim olarak kaydet", "Save this frame as a picture"), None, app.job.is_none()) {
                    self.snapshot(app);
                }
                if menu_item(ui, ic::EXPORT, tr!("Dışa aktar…", "Export…"), None, true) {
                    self.export_dialog(app);
                }
                if menu_item(ui, ic::EDIT, tr!("Yeniden adlandır", "Rename"), None, true) {
                    app.dialog = Some(Dialog::Rename { path: self.path.clone(), name: self.name.clone() });
                }
                if menu_item(ui, ic::FOLDER, tr!("Klasörde göster", "Show in folder"), None, true) {
                    reveal_in_explorer(&self.path);
                }
                if menu_item(ui, ic::UNDO, tr!("Düzenlemeleri sıfırla", "Reset edits"), None, self.edit != self.original) {
                    self.edit = self.original.clone();
                    self.seg = 0;
                    self.deselect();
                }
                menu_line(ui);
                if menu_item(ui, ic::DELETE, tr!("Klibi sil", "Delete clip"), Some(RED), true) {
                    app.dialog = Some(Dialog::Delete(vec![self.path.clone()]));
                }
            });
            let free = app.job.is_none();
            if button(ui, ic::SHARE, tr!("Klibi paylaş", "Share clip"), Some(ACCENT), free).clicked() {
                app.open_share(&self.path, self.edited(), self.edit.duration());
            }
            if button(ui, ic::SAVE, if all.width() > 1080.0 { tr!("Kırpmayı kaydet", "Save trim") } else { tr!("Kaydet", "Save") }, None, free && self.edit != self.original).on_hover_text(tr!("Düzenlenmiş hâlini yeni bir klip olarak kaydeder", "Saves the edited version as a new clip")).clicked() {
                self.save_trim(app);
            }
        });
    }

    fn export_dialog(&self, app: &mut App) {
        app.dialog = Some(Dialog::Export(Export { path: self.path.clone(), edit: self.edit.clone(), name: trf!("{} (düzenleme)", "{} (edit)", self.name), height: 0, fps: 0, mbps: 20.0, hevc: false, stems: true }));
    }

    fn lanes(&mut self, ui: &mut Ui) {
        let dur = self.player.info.duration.max(0.01);
        let (tracks, texts) = (self.edit.audio.len(), self.edit.texts.len());
        let own = texts + self.edit.covers.len();
        let (rows, items) = self.rows();
        let full = ui.available_width() - 6.0;
        let (all, _) = ui.allocate_exact_size(vec2(full, RULER + CLIP_H + GAP + (tracks + items) as f32 * (LANE_H + GAP)), Sense::hover());
        let tl = Rect::from_min_max(pos2(all.left() + LABEL_W, all.top()), all.max);
        // Yakınlaştırma hedefine kayarak varır
        let (g, v) = (self.goal, self.view);
        let k = if motion() { 1.0 - (-ui.input(|i| i.stable_dt).min(0.04) as f64 * 20.0).exp() } else { 1.0 };
        self.view = if (g.0 - v.0).abs() + (g.1 - v.1).abs() > g.1 * 0.001 {
            ui.ctx().request_repaint();
            (v.0 + (g.0 - v.0) * k, v.1 + (g.1 - v.1) * k)
        } else {
            g
        };
        let (v0, vl) = self.view;
        let x = |t: f64| tl.left() + ((t - v0) / vl) as f32 * tl.width();
        let time = |px: f32| (v0 + ((px - tl.left()) / tl.width()) as f64 * vl).clamp(0.0, dur);
        let pt = ui.painter().clone();
        let p = ui.painter().with_clip_rect(tl.expand2(vec2(6.0, 0.0)).intersect(ui.clip_rect()));

        // Yakınlaştır (Ctrl+tekerlek) / kaydır (tekerlek)
        if let Some(m) = ui.ctx().pointer_hover_pos().filter(|m| tl.contains(*m)) {
            let (zoom, sc) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta));
            if zoom != 1.0 {
                let l = (self.goal.1 / zoom as f64).clamp(1f64.min(dur), dur);
                let s = time(m.x) - ((m.x - tl.left()) / tl.width()) as f64 * l;
                self.goal = (s.clamp(0.0, dur - l), l);
                ui.ctx().request_repaint();
            } else if self.goal.1 < dur && (sc.x + sc.y) != 0.0 {
                self.goal.0 = (self.goal.0 - (sc.x + sc.y) as f64 / tl.width() as f64 * vl).clamp(0.0, dur - self.goal.1);
                ui.ctx().request_repaint();
                ui.input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
            }
        }

        let resp = ui.interact(tl, ui.id().with("cizelge"), Sense::click_and_drag());
        let video = Rect::from_min_size(pos2(tl.left(), tl.top() + RULER), vec2(tl.width(), CLIP_H));
        let lane = |i: usize| Rect::from_min_size(pos2(tl.left(), video.bottom() + GAP + i as f32 * (LANE_H + GAP)), vec2(tl.width(), LANE_H));
        let bottom = lane(tracks + items).top() - GAP;

        // Cetvel
        let step = [0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0].into_iter().find(|s| s / vl * tl.width() as f64 >= 90.0).unwrap_or(1200.0);
        let mut t = (v0 / step).ceil() * step;
        while t <= v0 + vl {
            for k in 0..5 {
                p.vline(x(t + step * k as f64 / 5.0), Rangef::new(video.top() - if k == 0 { 6.0 } else { 3.0 }, video.top()), Stroke::new(1.0_f32, LINE));
            }
            let l = if step < 1.0 { format!("{t:05.2}") } else { format!("{:02}:{:02}", t as u32 / 60, t as u32 % 60) };
            let g = p.layout_no_wrap(l, FontId::proportional(11.5), DIM);
            let gx = (x(t) - if t == 0.0 { 0.0 } else { g.size().x / 2.0 }).clamp(tl.left(), tl.right() - g.size().x);
            p.galley(pos2(gx, tl.top() + 1.0), g, DIM);
            t += step;
        }

        // Klip şeridi: korunmayan kısım taranır
        p.rect_filled(video, 6, LANE);
        let q = p.with_clip_rect(video.intersect(p.clip_rect()));
        let mut d = video.left() - video.height();
        while d < video.right() {
            q.line_segment([pos2(d, video.bottom()), pos2(d + video.height(), video.top())], Stroke::new(3.0_f32, Color32::from_rgb(46, 48, 53)));
            d += 11.0;
        }
        for (i, s) in self.edit.segments.iter().enumerate() {
            let r = Rect::from_x_y_ranges(x(s.0)..=x(s.1), video.y_range());
            let on = hot(ui.ctx(), ui.id().with(("bolum", i)), i == self.seg && self.text.is_none() && self.cover.is_none() && self.sound.is_none(), 0.18);
            let c = LANE.lerp_to_gamma(TRIM, 0.65 + 0.35 * on);
            // Birden çok bölüm varken seçili olan parlak durur
            p.rect_filled(r, 6, CARD_HI.lerp_to_gamma(TRIM, 0.05 + 0.1 * on));
            p.rect_stroke(r, 6, Stroke::new(1.5_f32, c), StrokeKind::Inside);
            let m = resp.hover_pos().filter(|m| video.expand2(vec2(4.0, 0.0)).contains(*m));
            for (left, hx) in [(true, r.left()), (false, r.right())] {
                let held = self.drag == Some(if left { Drag::SegStart(i) } else { Drag::SegEnd(i) });
                let near = held || self.drag.is_none() && m.is_some_and(|m| (m.x - hx).abs() < 13.0);
                let g = hot(ui.ctx(), ui.id().with(("tutamak", i, left)), near, 0.14);
                let w = 9.0 + 3.0 * g;
                let x0 = if left { hx } else { hx - w };
                p.rect_filled(Rect::from_min_size(pos2(x0, r.top()), vec2(w, r.height())), if left { CornerRadius { nw: 6, sw: 6, ne: 2, se: 2 } } else { CornerRadius { ne: 6, se: 6, nw: 2, sw: 2 } }, c.lerp_to_gamma(Color32::WHITE, 0.3 * g));
                p.vline(x0 + w / 2.0, Rangef::new(r.center().y - 6.0, r.center().y + 6.0), Stroke::new(1.6_f32, SIDE));
            }
        }

        // Ses kanalları: dalga her yerde, seçili aralık dolu
        for (i, a) in self.edit.audio.iter().enumerate() {
            let l = lane(i);
            // Dalga hazır olunca ortadan açılır; susturunca solar
            let (grow, quiet) = (hot(ui.ctx(), ui.id().with(("dalga", &self.path, i)), self.waves.contains_key(&a.index), 0.5), hot(ui.ctx(), ui.id().with(("sus", i)), a.muted, 0.2));
            let c = track_color(&a.name, i).gamma_multiply(1.0 - 0.65 * quiet);
            p.rect_filled(l, LANE_R, LANE);
            let hs: Vec<f32> = self.waves.get(&a.index).filter(|w| !w.is_empty()).map_or(vec![], |w| {
                let at = |k: f32| (time(l.left() + k * WAVE_STEP) / dur * w.len() as f64).clamp(0.0, (w.len() - 1) as f64);
                let g = lerp(a.volume..=0.15, quiet);
                soften(&(0..(l.width() / WAVE_STEP) as usize + 2).map(|k| {
                    let (f, t) = (at(k as f32 - 0.5), at(k as f32 + 0.5));
                    let v = if t - f < 1.0 {
                        // Çok yakınken iki örneğin arası doldurulur
                        let i = f as usize;
                        lerp(w[i]..=w[(i + 1).min(w.len() - 1)], f.fract() as f32)
                    } else {
                        w[f as usize..=t as usize].iter().fold(0f32, |m, x| m.max(*x))
                    };
                    // Kısık sesler de görülsün
                    (v * g).powf(0.6).min(1.0) * (LANE_H / 2.0 - 5.0) * grow
                }).collect::<Vec<_>>())
            });
            let wave = |p: &Painter, from: f32, to: f32, col: Color32| {
                let mut m = Mesh::default();
                let k0 = ((from - l.left()) / WAVE_STEP).floor().max(0.0) as usize;
                let k1 = (((to - l.left()) / WAVE_STEP).ceil().max(0.0) as usize + 1).min(hs.len());
                for k in k0..k1 {
                    let (px, y, h) = (l.left() + k as f32 * WAVE_STEP, l.center().y, hs[k]);
                    // Sessizlikte incelip kaybolur; dış kenar yumuşak biter
                    let c = col.gamma_multiply((h / 0.6).min(1.0));
                    let h = h.max(0.4);
                    for (dy, c) in [(-h - 1.0, Color32::TRANSPARENT), (-h, c), (h, c), (h + 1.0, Color32::TRANSPARENT)] {
                        m.colored_vertex(pos2(px, y + dy), c);
                    }
                    if k > k0 {
                        let n = m.vertices.len() as u32;
                        for j in 0..3 {
                            m.add_triangle(n - 8 + j, n - 7 + j, n - 4 + j);
                            m.add_triangle(n - 7 + j, n - 4 + j, n - 3 + j);
                        }
                    }
                }
                p.add(m);
            };
            wave(&p, l.left(), l.right(), c.gamma_multiply(0.28));
            for s in &self.edit.segments {
                let r = Rect::from_x_y_ranges(x(s.0)..=x(s.1), l.y_range());
                p.rect_filled(r, LANE_R, LANE.lerp_to_gamma(track_color(&a.name, i), 0.13 * (1.0 - 0.7 * quiet)));
                wave(&p.with_clip_rect(r.intersect(p.clip_rect())), r.left(), r.right(), c);
            }
        }

        // Metin, resim, kutu ve efekt kanalları
        let spans: Vec<(f64, f64)> = self.edit.texts.iter().map(|t| (t.start, t.end)).chain(self.edit.covers.iter().map(|c| (c.start, c.end))).chain(self.edit.sounds.iter().map(|s| (s.start, s.end))).collect();
        for k in 0..items {
            p.rect_filled(lane(tracks + k), LANE_R, LANE);
        }
        for (i, &(a, b)) in spans.iter().enumerate() {
            let l = lane(tracks + rows[i]);
            let r = Rect::from_x_y_ranges(x(a)..=x(b), l.y_range());
            let (name, col, sel) = match i.checked_sub(texts) {
                None => (self.edit.texts[i].text.replace('\n', " "), TEXT_COL, self.text == Some(i)),
                Some(_) if i >= own => {
                    let s = &self.edit.sounds[i - own];
                    // Kesilen yerde kalan efekt duyulmaz; soluk durur
                    let heard = s.volume > 0.0 && self.edit.segments.iter().any(|g| a >= g.0 && a <= g.1);
                    (s.what.label().to_string(), FX_COL.gamma_multiply(if heard { 1.0 } else { 0.35 }), self.sound == Some(i - own))
                }
                Some(c) => (cover_name(&self.edit.covers[c]).into(), COVER_COL, self.cover == Some(c)),
            };
            let on = hot(ui.ctx(), ui.id().with(("yazi-sec", i)), sel, 0.18);
            p.rect_filled(r, LANE_R, LANE.lerp_to_gamma(col, 0.35 + 0.2 * on));
            // Kısa efektin adı şeridinden sağa taşar
            let q = if i < own { p.with_clip_rect(r.intersect(p.clip_rect())) } else { p.clone() };
            let mut at = r.left_center() + vec2(14.0, 0.0);
            if let Some(c) = i.checked_sub(texts).and_then(|c| self.edit.covers.get(c)).filter(|c| c.image.is_none()) {
                q.rect(Rect::from_center_size(at + vec2(7.0, 0.0), Vec2::splat(14.0)), 4, Color32::from_rgb(c.color[0], c.color[1], c.color[2]), Stroke::new(1.0_f32, TEXT.gamma_multiply(0.5)), StrokeKind::Outside);
                at.x += 22.0;
            }
            q.text(at, Align2::LEFT_CENTER, name, FontId::new(12.5, semi()), TEXT);
            for e in [r.left() + 5.0, r.right() - 5.0] {
                p.vline(e, Rangef::new(r.top() + 12.0, r.bottom() - 12.0), Stroke::new(2.0_f32, TEXT.gamma_multiply(0.7)));
            }
        }

        // Etkileşim
        let hit = |m: Pos2| -> Drag {
            if video.expand2(vec2(4.0, 0.0)).contains(m) {
                let mut best = (9.0f32, Drag::Scrub);
                for (i, s) in self.edit.segments.iter().enumerate() {
                    for (e, d) in [(x(s.0) + 4.5, Drag::SegStart(i)), (x(s.1) - 4.5, Drag::SegEnd(i))] {
                        if (m.x - e).abs() < best.0 {
                            best = ((m.x - e).abs(), d);
                        }
                    }
                }
                return best.1;
            }
            for (i, &(a, b)) in spans.iter().enumerate() {
                // Efektin başı kısaltılmaz; kısa olanın tamamı tutulabilir
                let fx = i >= own;
                let right = if fx { x(b).max(x(a) + 24.0) } else { x(b) };
                if lane(tracks + rows[i]).contains(m) && m.x >= x(a) - 4.0 && m.x <= right + 4.0 {
                    return if fx && (x(b) - x(a) < 30.0 || m.x < x(a) + 9.0) {
                        Drag::ItemMove(i, time(m.x) - a)
                    } else if m.x < x(a) + 9.0 {
                        Drag::ItemStart(i)
                    } else if m.x > x(b) - 9.0 {
                        Drag::ItemEnd(i)
                    } else {
                        Drag::ItemMove(i, time(m.x) - a)
                    };
                }
            }
            Drag::Scrub
        };
        if let Some(m) = resp.hover_pos() {
            match self.drag.unwrap_or_else(|| hit(m)) {
                Drag::Scrub => {}
                Drag::ItemMove(..) => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                _ => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
            }
        }
        if resp.is_pointer_button_down_on() && self.drag.is_none() {
            if let Some(m) = ui.input(|i| i.pointer.press_origin()) {
                let d = hit(m);
                self.drag = Some(d);
                match d {
                    Drag::SegStart(i) | Drag::SegEnd(i) => {
                        self.deselect();
                        self.seg = i;
                    }
                    Drag::ItemStart(i) | Drag::ItemEnd(i) | Drag::ItemMove(i, _) => self.select_item(i),
                    Drag::Scrub => {
                        self.deselect();
                        let t = time(m.x);
                        if let Some(i) = self.edit.segments.iter().position(|s| t >= s.0 && t <= s.1) {
                            self.seg = i;
                        }
                    }
                }
            }
        }
        if let (Some(d), Some(m)) = (self.drag, resp.interact_pointer_pos()) {
            let t = time(m.x);
            let moved = ui.input(|i| i.pointer.delta() != Vec2::ZERO || i.pointer.any_pressed());
            let segs = &mut self.edit.segments;
            let show = match d {
                Drag::Scrub => t,
                Drag::SegStart(i) => {
                    let lo = if i > 0 { segs[i - 1].1 } else { 0.0 };
                    segs[i].0 = t.clamp(lo, (segs[i].1 - 0.1).max(lo));
                    segs[i].0
                }
                Drag::SegEnd(i) => {
                    let hi = segs.get(i + 1).map_or(dur, |s| s.0);
                    segs[i].1 = t.clamp((segs[i].0 + 0.1).min(hi), hi);
                    segs[i].1 - 0.02
                }
                Drag::ItemStart(i) => {
                    let (a, b) = self.edit.span(i);
                    *a = t.min(*b - 0.1).max(0.0);
                    *a
                }
                Drag::ItemEnd(i) => {
                    // Efekt kendi uzunluğunu aşamaz; klibin sonundan taşabilir
                    let most = i.checked_sub(own).and_then(|k| self.edit.sounds.get(k)).map(|s| s.start + s.what.pcm().map_or(0.1, |v| v.len() as f64 / 96000.0));
                    let (a, b) = self.edit.span(i);
                    *b = t.max(*a + 0.1).min(most.unwrap_or(dur));
                    (*b - 0.02).min(dur)
                }
                Drag::ItemMove(i, off) => {
                    let (a, b) = self.edit.span(i);
                    let l = *b - *a;
                    *a = (t - off).clamp(0.0, if i >= own { dur - 0.05 } else { (dur - l).max(0.0) });
                    *b = *a + l;
                    self.player.pos()
                }
            };
            if moved && !matches!(d, Drag::ItemMove(..)) {
                if self.player.playing() {
                    self.player.play(false);
                    self.resume = d == Drag::Scrub;
                }
                self.player.seek(show);
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.drag = None;
            if std::mem::take(&mut self.resume) {
                self.player.play(true);
            }
        }

        // Oynatma çizgisi
        let px = x(self.player.pos());
        let g = hot(ui.ctx(), ui.id().with("cizgi"), self.drag == Some(Drag::Scrub), 0.14);
        p.vline(px, Rangef::new(video.top() - 4.0, bottom + 2.0), Stroke::new(2.0_f32, Color32::WHITE));
        p.circle_filled(pos2(px, video.top() - 5.0), 5.0 + 6.0 * g, Color32::from_white_alpha((60.0 * g) as u8));
        p.circle_filled(pos2(px, video.top() - 5.0), 5.0 + 1.5 * g, Color32::WHITE);

        // Sol sütun: süre ve kanal kartları
        let pos = self.player.pos();
        pt.text(all.min + vec2(2.0, 1.0), Align2::LEFT_TOP, format!("{}.{:02} / {}", fmt_time(pos), (pos.fract() * 100.0) as u32, fmt_time(dur)), FontId::proportional(13.0), TEXT);
        let side = |r: Rect| Rect::from_x_y_ranges(all.left()..=tl.left() - 14.0, r.y_range());
        let title = |r: Rect, i: &str, t: &str, c: Color32| {
            pt.rect_filled(r, LANE_R.min((r.height() / 3.0) as u8), BG);
            let y = if r.height() > CLIP_H { 13.0 } else { r.height() / 2.0 };
            pt.text(r.min + vec2(16.0, y), Align2::CENTER_CENTER, i, FontId::new(13.5, icons()), c);
            pt.with_clip_rect(r.shrink(4.0)).text(r.min + vec2(29.0, y), Align2::LEFT_CENTER, t, FontId::new(13.0, semi()), TEXT);
        };
        title(side(video), ic::CLIPS, tr!("Klip", "Clip"), TRIM);
        for (i, a) in self.edit.audio.iter_mut().enumerate() {
            let (r, c) = (side(lane(i)), track_color(&a.name, i));
            title(r, track_icon(&a.name), crate::lang::track(&a.name), c);
            // Sesi değiştir: ince, kalın, robot
            ui.push_id(("degistir", i), |ui| {
                let on = a.voice != Voice::Normal;
                let chip = Rect::from_min_max(pos2(r.right() - 76.0, r.top() + 4.0), pos2(r.right() - 6.0, r.top() + 23.0));
                let resp = ui.interact(chip, ui.id().with("ses"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, a.voice.label()));
                let (h, t) = (hot(ui.ctx(), resp.id, resp.hovered(), 0.14), hot(ui.ctx(), resp.id.with("on"), on, 0.18));
                ui.painter().rect_filled(chip, 7, CARD_HI.gamma_multiply(0.55 + 0.45 * h).lerp_to_gamma(c, 0.35 * t));
                ui.painter().text(chip.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, a.voice.label(), FontId::new(11.5, semi()), DIM.lerp_to_gamma(TEXT, h.max(t)));
                chevron(ui.painter(), chip.right_center() - vec2(10.0, 0.0), 0.0, DIM.lerp_to_gamma(TEXT, h));
                let resp = resp.on_hover_text(tr!("Bu sesi değiştir: ince, kalın ya da robot", "Change this voice: high, deep or robot"));
                menu(Popup::menu(&resp), 150.0, |ui| {
                    for v in Voice::ALL {
                        if menu_item(ui, if v == a.voice { ic::CHECK } else { "" }, v.label(), None, true) {
                            a.voice = v;
                        }
                    }
                });
            });
            let row = Rect::from_min_max(pos2(r.left() + 5.0, r.top() + 22.0), r.max - vec2(4.0, 2.0));
            enter(ui, row, Layout::left_to_right(Align::Center), |ui| {
                ui.push_id(("ses", i), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let (b, m) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                    ui.painter().text(b.center(), Align2::CENTER_CENTER, if a.muted { ic::MUTE } else { ic::VOLUME0 }, FontId::new(12.0, icons()), if a.muted { RED } else { TEXT });
                    if m.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tr!("Sesi kapat / aç", "Mute / unmute")).clicked() {
                        a.muted = !a.muted;
                    }
                    let w = ui.available_width() - 22.0;
                    slider(ui, &mut a.volume, 0.0..=2.0, 1.0, w, if a.muted { DIM } else { c }).on_hover_text(trf!("%{:.0} (çift tık: %100)", "{:.0}% (double-click: 100%)", a.volume * 100.0));
                    let (b, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    ui.painter().text(b.center(), Align2::CENTER_CENTER, ic::VOLUME, FontId::new(12.0, icons()), TEXT);
                });
            });
        }
        for i in 0..items {
            let (g, n, c) = match i.checked_sub(texts) {
                None => (ic::TYPE, tr!("Metin", "Text"), TEXT_COL),
                Some(_) if i >= own => (ic::FX, tr!("Efekt", "Effect"), FX_COL),
                Some(c) => (ic::PICTURE, cover_name(&self.edit.covers[c]), COVER_COL),
            };
            title(side(lane(tracks + i)), g, n, c);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Glyph {
    Icon(&'static str),
    /// Oynuyor mu
    Play(bool),
    /// (ileri, uçta çubuk)
    Skip(bool, bool),
}

pub(super) fn round_button(ui: &mut Ui, c: Pos2, r: f32, g: Glyph, tip: &str) -> Response {
    let resp = ui.interact(Rect::from_center_size(c, Vec2::splat(r * 2.0)), ui.id().with(("yuvarlak", tip)), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, tip));
    let h = hot(ui.ctx(), resp.id, resp.hovered(), 0.14);
    let press = hot(ui.ctx(), resp.id.with("bas"), resp.is_pointer_button_down_on(), 0.08);
    let main = matches!(g, Glyph::Play(_));
    let p = ui.painter();
    p.circle_filled(c, if main { r + 1.5 * h } else { r * (0.8 + 0.2 * h) } - 2.0 * press, if main { Color32::WHITE } else { CARD_HI.gamma_multiply(h) });
    let col = DIM.lerp_to_gamma(TEXT, h);
    match g {
        Glyph::Icon(i) => {
            p.text(c, Align2::CENTER_CENTER, i, FontId::new(15.0, icons()), col);
        }
        Glyph::Play(on) => play_shape(p, c, 1.0, hot(ui.ctx(), resp.id.with("oynat"), on, 0.2), SIDE),
        Glyph::Skip(fwd, end) => {
            let s = if fwd { 1.0 } else { -1.0 };
            let q = |x: f32, y: f32| c + vec2(x * s, y);
            p.add(Shape::convex_polygon(vec![q(-2.5, -4.5), q(3.5, 0.0), q(-2.5, 4.5)], col, Stroke::NONE));
            let b = if end { 5.0 } else { -5.0 };
            p.line_segment([q(b, -4.5), q(b, 4.5)], Stroke::new(1.8_f32, col));
        }
    }
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tip)
}

/// Oynat üçgeni (t=0) ile duraklat çubukları (t=1) arasında biçim değiştirir.
fn play_shape(p: &Painter, c: Pos2, k: f32, t: f32, col: Color32) {
    let q = |a: (f32, f32), b: (f32, f32)| c + vec2(lerp(a.0..=b.0, t), lerp(a.1..=b.1, t)) * k;
    if t <= 0.0 {
        p.add(Shape::convex_polygon(vec![c + vec2(-4.5, -8.0) * k, c + vec2(7.5, 0.0) * k, c + vec2(-4.5, 8.0) * k], col, Stroke::NONE));
        return;
    }
    // Üçgen ortadan ikiye bölünür, her yarı bir çubuğa dönüşür
    p.add(Shape::convex_polygon(vec![q((-4.5, -8.0), (-6.0, -7.5)), q((1.6, -4.0), (-1.8, -7.5)), q((1.6, 4.0), (-1.8, 7.5)), q((-4.5, 8.0), (-6.0, 7.5))], col, Stroke::NONE));
    p.add(Shape::convex_polygon(vec![q((1.4, -4.15), (1.8, -7.5)), q((7.5, -0.1), (6.0, -7.5)), q((7.5, 0.1), (6.0, 7.5)), q((1.4, 4.15), (1.8, 7.5))], col, Stroke::NONE));
}
