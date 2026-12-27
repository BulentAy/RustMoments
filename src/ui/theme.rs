//! Koyu tema, ortak bileşenler ve animasyon yardımcıları.
//! Animasyonlar yalnızca bir şey değişirken yeniden çizim ister; duran ekran kare üretmez.
use egui::collapsing_header::CollapsingState;
use egui::emath::{easing, TSTransform};
use egui::*;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

pub const BG: Color32 = Color32::from_rgb(49, 51, 56);
pub const SIDE: Color32 = Color32::from_rgb(35, 36, 40);
pub const PANEL: Color32 = Color32::from_rgb(43, 45, 49);
pub const LANE: Color32 = INPUT;
pub const CARD: Color32 = Color32::from_rgb(43, 45, 49);
pub const CARD_HI: Color32 = Color32::from_rgb(64, 66, 73);
pub const LINE: Color32 = Color32::from_rgb(63, 65, 72);
pub const INPUT: Color32 = Color32::from_rgb(30, 31, 34);
pub const RAIL: Color32 = Color32::from_rgb(88, 91, 100);
pub const TEXT: Color32 = Color32::from_rgb(242, 243, 245);
pub const DIM: Color32 = Color32::from_rgb(168, 173, 184);
pub const ACCENT: Color32 = Color32::from_rgb(88, 101, 242);
pub const GREEN: Color32 = Color32::from_rgb(62, 190, 134);
pub const ORANGE: Color32 = Color32::from_rgb(245, 176, 65);
pub const RED: Color32 = Color32::from_rgb(237, 66, 69);
/// Logonun kırmızısı
pub const BRAND: Color32 = Color32::from_rgb(225, 29, 55);
/// Favori yıldızı
pub const GOLD: Color32 = Color32::from_rgb(236, 196, 96);
/// Klip şeridinin çerçevesi ve tutamakları
pub const TRIM: Color32 = Color32::from_rgb(104, 117, 255);
pub const SES: Color32 = Color32::from_rgb(76, 141, 255);
pub const SOHBET: Color32 = Color32::from_rgb(62, 190, 134);
pub const MIK: Color32 = Color32::from_rgb(245, 160, 65);

/// Kanal rengi
/// Ses efektleri
pub const FX_COL: Color32 = Color32::from_rgb(236, 112, 150);
pub fn track_color(name: &str, i: usize) -> Color32 {
    match name {
        "Ses" => SES,
        "Sohbet" => SOHBET,
        "Mikrofon" => MIK,
        "Efekt" => FX_COL,
        _ => [SES, SOHBET, MIK, Color32::from_rgb(178, 150, 232)][i % 4],
    }
}

/// Zaman çizelgesindeki kutuların köşe yarıçapı
pub const LANE_R: u8 = 12;

/// Kanalın simgesi
pub fn track_icon(name: &str) -> &'static str {
    match name {
        "Ses" => ic::GAME,
        "Sohbet" => ic::CHAT,
        "Mikrofon" => ic::MIC,
        "Efekt" => ic::FX,
        _ => ic::VOLUME,
    }
}

/// Windows'ta "Animasyon efektleri" kapatılmışsa her şey anında değişir.
pub fn motion() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
        let mut v = windows::core::BOOL(1);
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut v as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        v.as_bool()
    })
}

/// `since` anından `delay` sn sonra başlayan 0→1 yavaşlayan geçiş
pub fn ease(ctx: &Context, since: Instant, delay: f32, secs: f32) -> f32 {
    if !motion() {
        return 1.0;
    }
    let t = ((since.elapsed().as_secs_f32() - delay) / secs).clamp(0.0, 1.0);
    if t < 1.0 {
        ctx.request_repaint();
    }
    easing::cubic_out(t)
}

/// Aç/kapa geçişi (üzerine gelme, seçim)
pub fn hot(ctx: &Context, id: Id, on: bool, secs: f32) -> f32 {
    ctx.animate_bool_with_time_and_easing(id, on, if motion() { secs } else { 0.0 }, easing::cubic_out)
}

/// Hedefini yumuşakça izleyen değer. Bir kare bile çizilmezse izlemeyi bırakır; yeniden görününce kaymaz.
pub fn follow(ctx: &Context, id: Id, to: f32, speed: f32) -> f32 {
    let (dt, n) = (ctx.input(|i| i.stable_dt).min(0.04), ctx.cumulative_pass_nr());
    let v = match ctx.data(|d| d.get_temp::<(f32, u64)>(id)) {
        Some((v, last)) if motion() && n <= last + 1 && (to - v).abs() > 0.05 => {
            ctx.request_repaint();
            v + (to - v) * (1.0 - (-dt * speed).exp())
        }
        _ => to,
    };
    ctx.data_mut(|d| d.insert_temp(id, (v, n)));
    v
}

fn scene_id() -> Id {
    Id::new("sahne")
}
/// Yeni bir sayfa açıldı: içindekiler sırayla belirir.
pub fn new_scene(ctx: &Context) {
    ctx.data_mut(|d| d.insert_temp(scene_id(), Instant::now()));
}
pub fn scene(ctx: &Context) -> Instant {
    ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(scene_id(), Instant::now))
}

/// İçeriği `t` oranında görünür ve `shift` kadar kaymış çizer; tıklama alanları yerinde kalır.
pub fn faded<R>(ui: &mut Ui, t: f32, shift: Vec2, f: impl FnOnce(&mut Ui) -> R) -> R {
    if t >= 1.0 && shift == Vec2::ZERO {
        return f(ui);
    }
    let o = ui.opacity();
    ui.multiply_opacity(t);
    // `Ui::with_visual_transform` araya bir kapsam koyup kimlikleri ve boşlukları değiştiriyor
    let end = |ui: &Ui| ui.ctx().graphics_mut(|g| g.entry(ui.layer_id()).next_idx());
    let from = end(ui);
    let r = f(ui);
    let to = end(ui);
    ui.ctx().graphics_mut(|g| g.entry(ui.layer_id()).transform_range(from, to, TSTransform::from_translation(shift)));
    ui.set_opacity(o);
    r
}

/// Sayfa açılışında aşağıdan kayarak belirir.
pub fn appear<R>(ui: &mut Ui, delay: f32, f: impl FnOnce(&mut Ui) -> R) -> R {
    let t = ease(ui.ctx(), scene(ui.ctx()), delay, 0.32);
    faded(ui, t, vec2(0.0, 18.0 * (1.0 - t)), f)
}

/// Açılıp kapanırken yüksekliği yumuşakça değişen bölüm
pub fn reveal(ui: &mut Ui, id: Id, open: bool, f: impl FnOnce(&mut Ui)) {
    let mut s = CollapsingState::load_with_default_open(ui.ctx(), id, open);
    s.set_open(open);
    let t = s.openness(ui.ctx());
    s.show_body_unindented(ui, |ui| {
        ui.multiply_opacity(t);
        f(ui)
    });
}

/// Başlığına basınca açılan bölüm
pub fn fold(ui: &mut Ui, title: &str, open: &mut bool, f: impl FnOnce(&mut Ui)) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(WidgetType::CollapsingHeader, true, *open, title));
    if resp.clicked() {
        *open = !*open;
    }
    // Kimlik başlıktan gelir; üstüne bölüm eklenince animasyonlar karışmaz
    let id = ui.id().with(title);
    let h = hot(ui.ctx(), id, resp.hovered(), 0.12);
    let t = hot(ui.ctx(), id.with("ok"), *open, 0.2);
    let p = ui.painter();
    p.rect_filled(r.expand2(vec2(8.0, 0.0)), 8, CARD_HI.gamma_multiply(0.7 * h));
    p.text(r.left_center(), Align2::LEFT_CENTER, title, FontId::new(14.0, semi()), DIM.lerp_to_gamma(TEXT, h.max(t)));
    chevron(p, r.right_center() - vec2(8.0, 0.0), t * std::f32::consts::PI, DIM.lerp_to_gamma(TEXT, h));
    resp.on_hover_cursor(CursorIcon::PointingHand);
    reveal(ui, id.with("govde"), *open, f);
}

/// Aşağı bakan ok, `a` radyan döndürülmüş
pub fn chevron(p: &Painter, c: Pos2, a: f32, col: Color32) {
    let r = emath::Rot2::from_angle(a);
    let q = |x: f32, y: f32| c + r * vec2(x, y);
    p.add(Shape::line(vec![q(-4.5, -2.0), q(0.0, 2.5), q(4.5, -2.0)], Stroke::new(1.8_f32, col)));
}

/// Ejder gözü logosu (assets/icon.svg ile aynı çizim); `turn` 0..1 gözü bir kez kırptırır
pub fn logo(p: &Painter, r: Rect, turn: f32) {
    let k = r.width() / 64.0;
    p.rect_filled(r, 15.0 * k, BRAND);
    eye(p, r.min, k, Color32::WHITE, BRAND, turn, Vec2::ZERO);
}

/// Logodaki göz: `o` 64'lük çizimin sol üstü, `k` ölçeği, `look` irisin kayması
pub fn eye(p: &Painter, o: Pos2, k: f32, white: Color32, iris: Color32, turn: f32, look: Vec2) {
    let open = (1.0 - (turn.clamp(0.0, 1.0) * std::f32::consts::PI).sin()).max(0.06);
    let at = |x: f32, y: f32| o + vec2(x, 32.0 + (y - 32.0) * open) * k;
    // Uç noktaları verilen iki eğriden kapalı bir şekil
    let blob = |c: [[f32; 2]; 6], d: Vec2| {
        let c = c.map(|[x, y]| [x + d.x, y + d.y]);
        let half = |a: [f32; 2], b: [f32; 2], c: [f32; 2], d: [f32; 2]| {
            (0..16).map(move |i| {
                let (t, u) = (i as f32 / 16.0, 1.0 - i as f32 / 16.0);
                let q = |n: usize| u * u * u * a[n] + 3.0 * u * u * t * b[n] + 3.0 * u * t * t * c[n] + t * t * t * d[n];
                at(q(0), q(1))
            })
        };
        let v = half(c[0], c[1], c[2], c[3]).chain(half(c[3], c[4], c[5], c[0])).collect();
        p.add(Shape::convex_polygon(v, white, Stroke::NONE));
    };
    blob([[4.0, 34.0], [14.0, 14.0], [46.0, 12.0], [60.0, 28.0], [52.0, 50.0], [20.0, 54.0]], Vec2::ZERO);
    let ring = (0..40).map(|i| (i as f32 / 40.0 * std::f32::consts::TAU).sin_cos()).map(|(y, x)| at(33.0 + look.x + 13.0 * x, 32.0 + look.y + 13.0 * y)).collect();
    p.add(Shape::convex_polygon(ring, iris, Stroke::NONE));
    blob([[33.0, 20.0], [37.5, 27.0], [37.5, 37.0], [33.0, 44.0], [28.5, 37.0], [28.5, 27.0]], look);
}

pub mod ic {
    pub const CLIPS: &str = "\u{E8B2}";
    pub const CAPTURE: &str = "\u{E714}";
    pub const MIC: &str = "\u{E720}";
    pub const GAME: &str = "\u{E7FC}";
    pub const MOUSE: &str = "\u{E962}";
    pub const CHAT: &str = "\u{E8BD}";
    pub const SHARE: &str = "\u{E72D}";
    pub const CUT: &str = "\u{E8C6}";
    pub const GAPS: &str = "\u{E73F}";
    pub const UNDO: &str = "\u{E7A7}";
    pub const REDO: &str = "\u{E7A6}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const DELETE: &str = "\u{E74D}";
    pub const VOLUME: &str = "\u{E767}";
    pub const MUTE: &str = "\u{E74F}";
    pub const ADD: &str = "\u{E710}";
    pub const SAVE: &str = "\u{E74E}";
    pub const CLOSE: &str = "\u{E711}";
    pub const REFRESH: &str = "\u{E72C}";
    pub const CHECK: &str = "\u{E73E}";
    pub const HEADPHONE: &str = "\u{E7F6}";
    pub const RECORD: &str = "\u{E7C8}";
    pub const LEFT: &str = "\u{E76B}";
    pub const RIGHT: &str = "\u{E76C}";
    pub const FULL: &str = "\u{E740}";
    pub const MORE: &str = "\u{E712}";
    pub const STAR: &str = "\u{E734}";
    pub const STAR_ON: &str = "\u{E735}";
    pub const VOLUME0: &str = "\u{E992}";
    pub const BACK: &str = "\u{E72B}";
    pub const SEARCH: &str = "\u{E721}";
    pub const TYPE: &str = "\u{E8D2}";
    pub const PICTURE: &str = "\u{E8B9}";
    pub const FILM: &str = "\u{E8A9}";
    pub const FX: &str = "\u{E789}";
    pub const MUSIC: &str = "\u{E8D6}";
    pub const COLOR: &str = "\u{E790}";
    pub const SMILE: &str = "\u{E76E}";
    pub const GEAR: &str = "\u{E713}";
    pub const EDIT: &str = "\u{E70F}";
    pub const EXPORT: &str = "\u{EDE1}";
    pub const WARN: &str = "\u{E7BA}";
}

pub fn semi() -> FontFamily {
    FontFamily::Name("semi".into())
}
pub fn icons() -> FontFamily {
    FontFamily::Name("ic".into())
}
pub fn icon(s: &str, size: f32) -> RichText {
    RichText::new(s).font(FontId::new(size, icons()))
}
pub fn strong(s: impl Into<String>, size: f32) -> RichText {
    RichText::new(s).font(FontId::new(size, semi())).color(TEXT)
}
pub fn dim(s: impl Into<String>) -> RichText {
    RichText::new(s).size(12.5).color(DIM)
}

pub fn install(ctx: &Context) {
    let mut f = FontDefinitions::empty();
    let dir = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    let mut add = |k: &str, files: &[&str]| {
        for n in files {
            if let Ok(d) = std::fs::read(dir.join(n)) {
                f.font_data.insert(k.into(), Arc::new(FontData::from_owned(d)));
                return;
            }
        }
    };
    add("ui", &["segoeui.ttf", "tahoma.ttf", "arial.ttf"]);
    add("semi", &["seguisb.ttf", "segoeuib.ttf", "arialbd.ttf"]);
    add("ic", &["SegoeIcons.ttf", "segmdl2.ttf"]);
    let have = |k: &str| f.font_data.contains_key(k);
    let list = |v: &[&str]| v.iter().filter(|k| have(k)).map(|k| k.to_string()).collect::<Vec<_>>();
    let (ui, se, ic) = (list(&["ui", "ic"]), list(&["semi", "ui", "ic"]), list(&["ic", "ui"]));
    f.families.insert(FontFamily::Proportional, ui.clone());
    f.families.insert(FontFamily::Monospace, ui);
    f.families.insert(semi(), se);
    f.families.insert(icons(), ic);
    ctx.set_fonts(f);

    ctx.set_theme(Theme::Dark);
    // Tekerleğin bir tıkı; egui varsayılanı (40) uzun listede çok yavaş
    ctx.options_mut(|o| o.input_options.line_scroll_speed = 130.0);
    ctx.style_mut_of(Theme::Dark, |s| {
        s.interaction.selectable_labels = false;
        s.animation_time = if motion() { 0.18 } else { 0.0 };
        s.spacing.item_spacing = vec2(10.0, 8.0);
        s.spacing.button_padding = vec2(14.0, 8.0);
        s.spacing.interact_size.y = 36.0;
        s.spacing.combo_width = 180.0;
        s.spacing.scroll = style::ScrollStyle { bar_width: 14.0, floating_width: 12.0, floating_allocated_width: 18.0, handle_min_length: 64.0, foreground_color: true, dormant_handle_opacity: 0.75, active_handle_opacity: 0.85, interact_handle_opacity: 1.0, interact_background_opacity: 1.0, ..style::ScrollStyle::thin() };
        for (t, z) in [(TextStyle::Body, 14.0), (TextStyle::Button, 14.0), (TextStyle::Small, 12.0), (TextStyle::Heading, 22.0)] {
            s.text_styles.insert(t, FontId::proportional(z));
        }
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = SIDE;
        v.window_stroke = Stroke::new(1.0_f32, LINE);
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(10);
        v.extreme_bg_color = INPUT;
        v.selection.bg_fill = ACCENT.gamma_multiply(0.55);
        v.selection.stroke = Stroke::new(1.0_f32, TEXT);
        for (w, bg, st) in [
            (&mut v.widgets.inactive, INPUT, INPUT),
            (&mut v.widgets.hovered, CARD_HI, CARD_HI),
            (&mut v.widgets.active, CARD_HI, ACCENT),
            (&mut v.widgets.open, INPUT, ACCENT),
        ] {
            w.bg_fill = bg;
            w.weak_bg_fill = bg;
            w.bg_stroke = Stroke::new(1.0_f32, st);
            w.corner_radius = CornerRadius::same(8);
            w.expansion = 0.0;
            w.fg_stroke = Stroke::new(1.0_f32, TEXT);
        }
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
        v.weak_text_color = Some(DIM.gamma_multiply(0.75));
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    });
}

/// egui, basılıyken fare 6 noktadan çok oynarsa ya da tuş 0,8 saniyeden uzun basılı kalırsa tıklamayı saymaz.
/// Aynı öğenin üstünde basılıp bırakılan her basış burada tıklama sayılır.
pub fn sure(mut resp: Response) -> Response {
    let key = Id::new("basilan-oge");
    let (down, up, pos) = resp.ctx.input(|i| (i.pointer.primary_down(), i.pointer.primary_released(), i.pointer.latest_pos()));
    if down && resp.is_pointer_button_down_on() {
        resp.ctx.data_mut(|d| d.insert_temp(key, resp.id));
    } else if up && resp.ctx.data(|d| d.get_temp::<Id>(key)) == Some(resp.id) {
        resp.ctx.data_mut(|d| d.remove::<Id>(key));
        if pos.is_some_and(|p| resp.interact_rect.contains(p)) {
            resp.flags.insert(response::Flags::FAKE_PRIMARY_CLICKED);
        }
    }
    resp
}

pub fn button(ui: &mut Ui, ico: &str, text: &str, fill: Option<Color32>, enabled: bool) -> Response {
    wide_button(ui, ico, text, fill, enabled, 0.0)
}

/// En az `min_w` genişliğinde düğme
pub fn wide_button(ui: &mut Ui, ico: &str, text: &str, fill: Option<Color32>, enabled: bool, min_w: f32) -> Response {
    let ig = (!ico.is_empty()).then(|| ui.painter().layout_no_wrap(ico.into(), FontId::new(15.0, icons()), TEXT));
    let tg = (!text.is_empty()).then(|| ui.painter().layout_no_wrap(text.into(), FontId::new(14.0, semi()), TEXT));
    let gap = if ig.is_some() && tg.is_some() { 8.0 } else { 0.0 };
    let inner = ig.as_ref().map_or(0.0, |g| g.size().x) + tg.as_ref().map_or(0.0, |g| g.size().x) + gap;
    let size = vec2((inner + if tg.is_some() { 32.0 } else { 22.0 }).max(min_w), 38.0);
    let (r, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, if text.is_empty() { ico } else { text }));
    let t = hot(ui.ctx(), resp.id, resp.hovered() && enabled, 0.14);
    let press = hot(ui.ctx(), resp.id.with("bas"), resp.is_pointer_button_down_on() && enabled, 0.08);
    let on = hot(ui.ctx(), resp.id.with("etkin"), enabled, 0.2);
    let base = fill.unwrap_or(CARD_HI);
    let c = base.lerp_to_gamma(if fill.is_some() { Color32::WHITE } else { RAIL }, if fill.is_some() { 0.14 } else { 0.7 } * t).gamma_multiply(0.35 + 0.65 * on);
    let tc = DIM.gamma_multiply(0.6).lerp_to_gamma(TEXT, on);
    let b = r.shrink2(vec2(2.5, 1.5) * press);
    if fill.is_some() && t > 0.0 {
        ui.painter().add(epaint::Shadow { offset: [0, 3], blur: 14, spread: 0, color: base.gamma_multiply(0.35 * t) }.as_shape(b, 9));
    }
    ui.painter().rect_filled(b, 9, c);
    let mut x = r.center().x - inner / 2.0;
    for g in [ig, tg].into_iter().flatten() {
        let s = g.size();
        ui.painter().galley_with_override_text_color(pos2(x, r.center().y - s.y / 2.0 + press), g, tc);
        x += s.x + gap;
    }
    if enabled { sure(resp).on_hover_cursor(CursorIcon::PointingHand) } else { resp }
}

/// Açılan menü: düğmesinden hafifçe kayarak belirir, dışına ya da bir satıra basınca kapanır.
pub fn menu(p: Popup, width: f32, f: impl FnOnce(&mut Ui)) {
    p.gap(8.0).frame(Frame::NONE).show(|ui| {
        // Her açılışta baştan belirsin: arada çizilmeyen kare olduysa yeni açılmıştır
        let (id, n) = (ui.id().with("acilis"), ui.ctx().cumulative_pass_nr());
        let at = ui.ctx().data(|d| d.get_temp::<(Instant, u64)>(id)).filter(|o| n <= o.1 + 1).map_or_else(Instant::now, |o| o.0);
        ui.ctx().data_mut(|d| d.insert_temp(id, (at, n)));
        let t = ease(ui.ctx(), at, 0.0, 0.18);
        faded(ui, t, vec2(0.0, 10.0 * (1.0 - t)), |ui| {
            let shadow = epaint::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(110) };
            Frame::NONE.fill(SIDE).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(12).shadow(shadow).inner_margin(Margin::same(6)).show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 2.0;
                f(ui);
            });
        });
    });
}

/// Menü satırı: solda simgesi, üstüne gelince dolan zemini
pub fn menu_item(ui: &mut Ui, ico: &str, text: &str, color: Option<Color32>, enabled: bool) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), if enabled { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, text));
    let t = hot(ui.ctx(), resp.id, resp.hovered() && enabled, 0.12);
    let k = if enabled { 1.0 } else { 0.4 };
    let p = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
    p.rect_filled(r, 8, color.map_or(CARD_HI, |c| c.gamma_multiply(0.22)).gamma_multiply(t));
    p.text(r.left_center() + vec2(20.0, 0.0), Align2::CENTER_CENTER, ico, FontId::new(15.0, icons()), color.unwrap_or(DIM.lerp_to_gamma(TEXT, t)).gamma_multiply(k));
    p.text(r.left_center() + vec2(40.0, 0.0), Align2::LEFT_CENTER, text, FontId::proportional(14.0), color.unwrap_or(TEXT).gamma_multiply(k));
    enabled && sure(resp).on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// Menüde grupları ayıran ince çizgi
pub fn menu_line(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
    ui.painter().hline(r.x_range().shrink(8.0), r.center().y, Stroke::new(1.0_f32, LINE));
}

pub fn icon_button(ui: &mut Ui, ico: &str, tip: &str, enabled: bool) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(36.0, 36.0), if enabled { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, tip));
    let t = hot(ui.ctx(), resp.id, resp.hovered() && enabled, 0.14);
    let press = hot(ui.ctx(), resp.id.with("bas"), resp.is_pointer_button_down_on() && enabled, 0.08);
    let on = hot(ui.ctx(), resp.id.with("etkin"), enabled, 0.2);
    ui.painter().rect_filled(r.shrink(3.0 * (1.0 - t) + 2.0 * press), 9, CARD_HI.gamma_multiply(t));
    // Yazı boyutu yerine renk değişir; her ara boyut yeni bir harf dokusu üretirdi
    ui.painter().text(r.center() + vec2(0.0, press), Align2::CENTER_CENTER, ico, FontId::new(16.0, icons()), RAIL.gamma_multiply(0.7).lerp_to_gamma(DIM.lerp_to_gamma(TEXT, t), on));
    let resp = if enabled { sure(resp).on_hover_cursor(CursorIcon::PointingHand) } else { resp };
    resp.on_hover_text(tip)
}

pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(46.0, 26.0), Sense::click());
    let mut resp = sure(resp);
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    resp.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, true, *on, ""));
    let t = hot(ui.ctx(), resp.id, *on, 0.2);
    let press = hot(ui.ctx(), resp.id.with("bas"), resp.is_pointer_button_down_on(), 0.1);
    let h = hot(ui.ctx(), resp.id.with("ust"), resp.hovered(), 0.14);
    ui.painter().rect_filled(r, 13, RAIL.lerp_to_gamma(GREEN, t).lerp_to_gamma(Color32::WHITE, 0.08 * h));
    // Basılıyken ve yolun ortasında topuz esner
    let w = 20.0 + 5.0 * press + 6.0 * (t * (1.0 - t) * 4.0);
    let x = lerp(r.left() + 3.0..=r.right() - 3.0 - w, t);
    ui.painter().rect_filled(Rect::from_min_size(pos2(x, r.top() + 3.0), vec2(w, 20.0)), 10, Color32::WHITE);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// Kaydırıcının yanındaki değer. Yeri sabittir: yazı uzayıp kısalınca kaydırıcı farenin altından kaymasın.
pub fn amount(ui: &mut Ui, text: String, width: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(width, 24.0), Sense::hover());
    ui.painter().text(r.right_center(), Align2::RIGHT_CENTER, text, FontId::new(14.0, semi()), TEXT);
}

/// Kaydırıcı. Çift tık `reset` değerine döner.
pub fn slider(ui: &mut Ui, v: &mut f32, range: std::ops::RangeInclusive<f32>, reset: f32, width: f32, color: Color32) -> Response {
    let (r, mut resp) = ui.allocate_exact_size(vec2(width, 24.0), Sense::click_and_drag());
    let (a, b) = (*range.start(), *range.end());
    let track = Rect::from_center_size(r.center(), vec2(r.width() - 18.0, 6.0));
    if resp.double_clicked() {
        *v = reset;
        resp.mark_changed();
    } else if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.clicked()) {
        *v = a + ((p.x - track.left()) / track.width()).clamp(0.0, 1.0) * (b - a);
        resp.mark_changed();
    }
    resp.widget_info(|| WidgetInfo::slider(true, *v as f64, ""));
    // Sürüklerken işaretçiye yapışık, tıklayınca kayarak
    let to = ((*v - a) / (b - a)).clamp(0.0, 1.0) * track.width();
    let x = track.left() + follow(ui.ctx(), resp.id, to, if resp.dragged() { 90.0 } else { 22.0 });
    let p = ui.painter();
    p.rect_filled(track, 3, RAIL.gamma_multiply(0.75));
    let zero = if a < 0.0 && b > 0.0 { track.left() + (-a / (b - a)) * track.width() } else { track.left() };
    p.rect_filled(Rect::from_x_y_ranges(zero.min(x)..=zero.max(x), track.y_range()), 3, color);
    let h = hot(ui.ctx(), resp.id.with("ust"), resp.hovered() || resp.dragged(), 0.14);
    let c = pos2(x, r.center().y);
    p.circle_filled(c, 7.0 + 5.0 * h, color.gamma_multiply(0.3 * h));
    p.circle_filled(c, 7.0 + h, Color32::WHITE);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// Yuvarlak süzgeç düğmesi
pub fn chip(ui: &mut Ui, text: &str, on: bool) -> Response {
    let g = ui.painter().layout_no_wrap(text.into(), FontId::new(13.0, semi()), TEXT);
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 28.0, 32.0), Sense::click());
    let resp = sure(resp);
    resp.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, on, text));
    let (s, h) = (hot(ui.ctx(), resp.id, on, 0.18), hot(ui.ctx(), resp.id.with("ust"), resp.hovered(), 0.14));
    let press = hot(ui.ctx(), resp.id.with("bas"), resp.is_pointer_button_down_on(), 0.08);
    let c = CARD.lerp_to_gamma(CARD_HI, h).lerp_to_gamma(ACCENT, s);
    ui.painter().rect_filled(r.shrink2(vec2(2.0, 1.5) * press), 16, c);
    ui.painter().galley_with_override_text_color(r.center() - g.size() / 2.0, g, DIM.lerp_to_gamma(TEXT, s.max(h)));
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// Yan yana seçenekler; seçim işareti yeni seçeneğe kayar.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, v: &mut T, opts: &[(T, &str)]) -> bool {
    let id = ui.next_auto_id().with("secenek");
    let mut ch = false;
    let mut mark = None;
    let out = Frame::NONE.fill(INPUT).corner_radius(10).inner_margin(Margin::same(3)).show(ui, |ui| {
        let bg = ui.painter().add(Shape::Noop);
        ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
        ui.horizontal_wrapped(|ui| {
            for (o, l) in opts {
                let g = ui.painter().layout_no_wrap((*l).into(), FontId::new(13.0, semi()), TEXT);
                let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 24.0, 30.0), Sense::click());
                let resp = sure(resp);
                resp.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, *v == *o, *l));
                if resp.clicked() && *v != *o {
                    *v = *o;
                    ch = true;
                }
                if *v == *o {
                    mark = Some((bg, r));
                }
                let (s, h) = (hot(ui.ctx(), resp.id, *v == *o, 0.18), hot(ui.ctx(), resp.id.with("ust"), resp.hovered(), 0.14));
                ui.painter().rect_filled(r, 7, CARD_HI.gamma_multiply(0.6 * h * (1.0 - s)));
                ui.painter().galley_with_override_text_color(r.center() - g.size() / 2.0, g, DIM.lerp_to_gamma(TEXT, s.max(h)));
                resp.on_hover_cursor(CursorIcon::PointingHand);
            }
        });
    });
    if let Some((bg, r)) = mark {
        // Konum çerçeveye göre izlenir; sayfa kayınca işaret geride kalmaz
        let o = out.response.rect.min;
        let f = |k: &str, to: f32| follow(ui.ctx(), id.with(k), to, 24.0);
        let m = Rect::from_min_size(o + vec2(f("x", r.left() - o.x), f("y", r.top() - o.y)), vec2(f("w", r.width()), r.height()));
        ui.painter().set(bg, epaint::RectShape::filled(m, 7, ACCENT));
    }
    ch
}

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    // Üstteki kart önce belirir
    let y = (ui.cursor().top() - ui.clip_rect().top()).clamp(0.0, 900.0);
    appear(ui, 0.03 + y / 900.0 * 0.22, |ui| {
        Frame::NONE
            .fill(CARD)
            .corner_radius(14)
            .inner_margin(Margin::same(20))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                add(ui)
            })
            .inner
    })
}

/// Solda başlık + açıklama, sağda kontrol
pub fn row<R>(ui: &mut Ui, title: &str, desc: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.horizontal(|ui| {
        let w = (ui.available_width() * 0.48).max(200.0);
        ui.allocate_ui_with_layout(vec2(w, 38.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(w);
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(strong(title, 14.0));
            if !desc.is_empty() {
                ui.label(dim(desc));
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), add).inner
    })
    .inner
}

pub fn page_title(ui: &mut Ui, t: &str, sub: &str) {
    appear(ui, 0.0, |ui| {
        ui.label(strong(t, 26.0));
        if !sub.is_empty() {
            ui.label(dim(sub).size(13.5));
        }
    });
    ui.add_space(10.0);
}

/// Yatay seviye göstergesi (dB)
pub fn meter(ui: &mut Ui, level: f32, width: f32, mark_db: Option<f32>) {
    let (r, resp) = ui.allocate_exact_size(vec2(width, 10.0), Sense::hover());
    let pos = |db: f32| ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let k = pos(crate::engine::dsp::to_db(level));
    let w = follow(ui.ctx(), resp.id, k * width, 30.0);
    let p = ui.painter();
    p.rect_filled(r, 5, INPUT);
    let f = w / width;
    let c = if f > 0.92 { RED } else { GREEN.lerp_to_gamma(GOLD, ((f - 0.62) / 0.2).clamp(0.0, 1.0)) };
    if w > 1.0 {
        p.rect_filled(Rect::from_min_size(r.min, vec2(w.max(10.0), 10.0)), 5, c);
    }
    if let Some(m) = mark_db {
        let x = r.left() + pos(m) * width;
        p.line_segment([pos2(x, r.top() - 3.0), pos2(x, r.bottom() + 3.0)], Stroke::new(2.0_f32, TEXT));
    }
}
