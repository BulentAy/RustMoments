//! Klipler, Yakalama, Mikrofon ve Oyunlar sayfaları.
use super::app::{App, Pick};
use super::dialogs::Dialog;
use super::mic::MicTest;
use super::theme::*;
use crate::config::{CaptureMode, Codec, Hotkey, MicConfig};
use crate::daemon::detect;
use crate::engine::audio::{list_mics, list_speakers, Device, SpeakerMeter};
use crate::engine::dsp::{eq_curve, EQ_FREQS};
use crate::util::{fmt_size, fmt_time, reveal_in_explorer, shell_open};
use egui::*;
use std::path::Path;
use std::time::{Duration, SystemTime};

fn ago(t: SystemTime) -> String {
    let s = t.elapsed().unwrap_or_default().as_secs();
    match s {
        0..=59 => "az önce".into(),
        60..=3599 => format!("{} dk önce", s / 60),
        3600..=86399 => format!("{} saat önce", s / 3600),
        _ => format!("{} gün önce", s / 86400),
    }
}

/// Orta tuşla kaydırma: bir kez basınca fare ne kadar uzaklaşırsa o kadar hızlı kayar, yeniden basınca durur.
/// Basılı tutulup sürüklenirse bırakınca durur.
fn middle_scroll<R>(ui: &Ui, out: &mut scroll_area::ScrollAreaOutput<R>) {
    #[derive(Clone, Copy)]
    struct Auto {
        from: Pos2,
        at: f64,
        held: bool,
    }
    let ctx = ui.ctx().clone();
    let key = out.id.with("orta-tus");
    let max = (out.content_size.y - out.inner_rect.height()).max(0.0);
    let (pressed, released, now, dt, pos, stop) = ctx.input(|i| {
        let p = &i.pointer;
        (p.button_pressed(PointerButton::Middle), p.button_released(PointerButton::Middle), i.time, i.stable_dt.min(0.05), p.latest_pos(), i.key_pressed(Key::Escape) || i.raw_scroll_delta != Vec2::ZERO || i.events.iter().any(|e| matches!(e, Event::WindowFocused(false))))
    });
    let end = || ctx.data_mut(|d| d.remove::<Auto>(key));
    let Some(mut a) = ctx.data(|d| d.get_temp::<Auto>(key)) else {
        if let Some(m) = pos.filter(|m| pressed && max > 0.0 && out.inner_rect.contains(*m) && ctx.layer_id_at(*m).is_none_or(|l| l == ui.layer_id())) {
            ctx.data_mut(|d| d.insert_temp(key, Auto { from: m, at: now, held: true }));
            ctx.request_repaint();
        }
        return;
    };
    let dy = pos.map_or(0.0, |m| m.y - a.from.y);
    if released && a.held {
        a.held = false;
        if dy.abs() > 12.0 || now - a.at > 0.35 {
            return end();
        }
        ctx.data_mut(|d| d.insert_temp(key, a));
    }
    // Üstteki saydam katman, durduran tıklamanın alttaki klibi açmasını önler
    let clicked = Area::new(key).order(Order::Foreground).fixed_pos(Pos2::ZERO).show(&ctx, |ui| {
        let r = ui.allocate_rect(ctx.content_rect(), Sense::click()).on_hover_cursor(CursorIcon::AllScroll);
        let p = ui.painter();
        p.circle(a.from, 17.0, SIDE.gamma_multiply(0.92), Stroke::new(1.5_f32, DIM));
        p.circle_filled(a.from, 2.5, TEXT);
        for s in [-1.0, 1.0] {
            let on = dy * s > 10.0;
            p.add(Shape::convex_polygon([vec2(-4.5, 6.5), vec2(4.5, 6.5), vec2(0.0, 11.5)].map(|v| a.from + v * vec2(1.0, s)).to_vec(), if on { TEXT } else { DIM }, Stroke::NONE));
        }
        r.clicked()
    }).inner;
    if clicked || stop || (pressed && now > a.at) || max <= 0.0 {
        return end();
    }
    let far = (dy.abs() - 10.0).max(0.0);
    if far > 0.0 {
        out.state.offset.y = (out.state.offset.y + dy.signum() * far.powf(1.5) * 1.2 * dt).clamp(0.0, max);
        out.state.store(&ctx, out.id);
        ctx.request_repaint();
    }
}

pub fn scroll<R>(ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> R {
    let mut out = ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            Frame::NONE
                .inner_margin(Margin { right: 14, bottom: 28, ..Margin::ZERO })
                .show(ui, |ui| {
                    ui.set_max_width(980.0);
                    ui.spacing_mut().item_spacing.y = 14.0;
                    f(ui)
                })
                .inner
        });
    middle_scroll(ui, &mut out);
    out.inner
}

impl App {
    pub fn clips_page(&mut self, ui: &mut Ui) {
        appear(ui, 0.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(strong("Klipler", 26.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(8.0);
                    if icon_button(ui, ic::FOLDER, "Klasörü aç", true).clicked() {
                        let _ = std::fs::create_dir_all(&self.cfg.clips_dir);
                        shell_open(&self.cfg.clips_dir);
                    }
                    if icon_button(ui, ic::REFRESH, "Yenile", true).clicked() {
                        self.lib.refresh(&self.ctx, &self.cfg.clips_dir);
                        new_scene(ui.ctx());
                    }
                    ComboBox::from_id_salt("sira").width(120.0).selected_text(["En yeni", "En eski", "En uzun", "En büyük"][self.sort]).show_ui(ui, |ui| {
                        for (i, t) in ["En yeni", "En eski", "En uzun", "En büyük"].iter().enumerate() {
                            ui.selectable_value(&mut self.sort, i, *t);
                        }
                    });
                    let on = self.picked.is_some();
                    if button(ui, ic::FILM, "Montaj", on.then_some(ACCENT), !self.lib.clips.is_empty()).on_hover_text("Klipleri seç, tek bir videoda birleşsinler").clicked() {
                        self.picked = if on { None } else { Some(vec![]) };
                    }
                    let r = ui.add(TextEdit::singleline(&mut self.search).hint_text("Klip ara").desired_width(200.0).margin(Margin { left: 34, right: 10, top: 9, bottom: 9 }));
                    ui.painter().text(r.rect.left_center() + vec2(18.0, 0.0), Align2::CENTER_CENTER, ic::SEARCH, FontId::new(13.0, icons()), if r.has_focus() { TEXT } else { DIM });
                });
            });
        });
        ui.add_space(4.0);
        appear(ui, 0.03, |ui| self.status_bar(ui));
        ui.add_space(4.0);
        appear(ui, 0.05, |ui| self.filters(ui));
        ui.add_space(4.0);
        let list = self.visible();
        if list.is_empty() {
            self.empty(ui);
            return;
        }
        let gap = 18.0;
        let w = ui.available_width() - 20.0;
        // Ekrana iki sıra, altı büyük klip; çok geniş pencerede iki sıra sığana dek sütun eklenir
        let size = |cols: usize| {
            let cw = (w - gap * (cols - 1) as f32) / cols as f32;
            let th = (cw * 9.0 / 16.0).round();
            (cw, th, th + 66.0)
        };
        let room = ui.available_height();
        let cols = (3..8).find(|&n| size(n).2 * 2.0 + gap <= room * 1.12).unwrap_or(3);
        let (cw, th, ch) = size(cols);
        ui.spacing_mut().item_spacing = vec2(gap, gap);
        let mut out = ScrollArea::vertical().auto_shrink(false).show_rows(ui, ch, list.len().div_ceil(cols), |ui, rows| {
            let first = rows.start;
            for r in rows {
                ui.horizontal(|ui| {
                    for (col, &n) in list.iter().skip(r * cols).take(cols).enumerate() {
                        let c = &self.lib.clips[n].clone();
                        let (rect, resp) = ui.allocate_exact_size(vec2(cw, ch), Sense::click());
                        let resp = sure(resp);
                        resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &c.name));
                        let ctx = ui.ctx().clone();
                        let id = Id::new(("klip", &c.path));
                        let hover = resp.hovered() || resp.contains_pointer();
                        let h = hot(&ctx, id, hover, 0.18);
                        // Açılışta sırayla belirir; silme ve sıralamada yeni yerine kayar
                        let t = ease(&ctx, scene(&ctx), 0.08 + ((r - first) * cols + col).min(12) as f32 * 0.03, 0.34);
                        let home = vec2(col as f32 * (cw + gap), r as f32 * (ch + gap));
                        let slot = id.with(cw as i32);
                        let at = vec2(follow(&ctx, slot.with("x"), home.x, 16.0), follow(&ctx, slot.with("y"), home.y, 16.0));
                        faded(ui, t, at - home + vec2(0.0, 22.0 * (1.0 - t) - 4.0 * h), |ui| {
                            let p = ui.painter().clone();
                            let kept = self.meta.kept(&c.path).to_vec();
                            if self.meta.is_last(&c.path) {
                                // Son izlenen: galeriye dönünce bir kez parlar, sonra hafif ışıltı kalır
                                let g = 1.0 - ease(&ctx, scene(&ctx), 0.35, 1.1);
                                p.add(epaint::Shadow { offset: [0, 0], blur: 26, spread: 6, color: ACCENT.lerp_to_gamma(TEXT, 0.15).gamma_multiply(0.75 + 0.25 * g) }.as_shape(rect, 14));
                                p.rect_stroke(rect, 14, Stroke::new(2.0 + g, ACCENT.lerp_to_gamma(TEXT, 0.25 + 0.5 * g)), StrokeKind::Outside);
                            }
                            if h > 0.0 {
                                p.add(epaint::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha((90.0 * h) as u8) }.as_shape(rect, 14));
                            }
                            p.rect_filled(rect, 14, CARD.lerp_to_gamma(CARD_HI, h));
                            let img = Rect::from_min_size(rect.min, vec2(cw, th));
                            let cr = CornerRadius { nw: 14, ne: 14, sw: 0, se: 0 };
                            let thumb = self.lib.thumb(&ctx, c, &kept);
                            let k = hot(&ctx, id.with("resim"), thumb.is_some(), 0.3);
                            if k < 1.0 {
                                p.rect_filled(img, cr, INPUT);
                                p.text(img.center(), Align2::CENTER_CENTER, ic::CLIPS, FontId::new(26.0, icons()), LINE);
                            }
                            if let Some(tex) = thumb {
                                // Üzerine gelince resim hafifçe yaklaşır
                                let z = 0.03 * h;
                                p.add(epaint::RectShape::filled(img, cr, Color32::WHITE.gamma_multiply(k)).with_texture(tex, Rect::from_min_max(pos2(z, z), pos2(1.0 - z, 1.0 - z))));
                            }
                            // Süre etiketi; kesilen klipte makas, kalan süre ve altta hangi bölümün kaldığı
                            let secs = if kept.is_empty() { c.dur } else { kept.iter().map(|s| s.1 - s.0).sum() };
                            // Yalnızca bölünmüş klip kesilmiş sayılmaz
                            let cut = secs < c.dur - 0.1;
                            let g = p.layout_no_wrap(fmt_time(secs), FontId::new(12.0, semi()), TEXT);
                            let ico = if cut { 18.0 } else { 0.0 };
                            let size = g.size() + vec2(14.0 + ico, 6.0);
                            let tag = img.right_bottom() - size - vec2(10.0, if cut { 14.0 } else { 10.0 });
                            p.rect_filled(Rect::from_min_size(tag, size), 7, if cut { ACCENT } else { Color32::from_black_alpha(190) });
                            if cut {
                                p.text(tag + vec2(14.0, size.y / 2.0), Align2::CENTER_CENTER, ic::CUT, FontId::new(12.0, icons()), TEXT);
                                let bar = Rect::from_min_max(pos2(img.left(), img.bottom() - 5.0), img.right_bottom());
                                p.rect_filled(bar, 0, Color32::from_black_alpha(170));
                                for s in &kept {
                                    let x = |t: f64| bar.left() + bar.width() * (t / c.dur.max(0.1)).clamp(0.0, 1.0) as f32;
                                    p.rect_filled(Rect::from_x_y_ranges(x(s.0)..=x(s.1).max(x(s.0) + 3.0), bar.y_range()), 0, ACCENT.lerp_to_gamma(TEXT, 0.25));
                                }
                            }
                            p.galley(tag + vec2(7.0 + ico, 3.0), g, TEXT);
                            if c.auto {
                                super::recap::auto_tag(&p, img.left_bottom() + vec2(10.0, if cut { -36.0 } else { -32.0 }));
                            }
                            if let Some(v) = &self.picked {
                                // Seçim sırası; seçilmemiş kartta boş halka
                                let n = v.iter().position(|x| *x == c.path);
                                let k = hot(&ctx, id.with("secili"), n.is_some(), 0.16);
                                p.rect_filled(img, cr, ACCENT.gamma_multiply(0.22 * k));
                                p.rect_stroke(rect, 14, Stroke::new(3.0 * k, ACCENT), StrokeKind::Inside);
                                let at = img.right_top() + vec2(-24.0, 24.0);
                                p.circle(at, 14.0, Color32::from_black_alpha(150).lerp_to_gamma(ACCENT, k), Stroke::new(2.0_f32, Color32::WHITE));
                                if let Some(n) = n {
                                    p.text(at, Align2::CENTER_CENTER, n + 1, FontId::new(14.0, semi()), TEXT);
                                }
                            }
                            if self.meta.fav(&c.path) {
                                p.text(img.left_top() + vec2(20.0, 20.0), Align2::CENTER_CENTER, ic::STAR_ON, FontId::new(16.0, icons()), GOLD);
                            }
                            if h > 0.0 && self.picked.is_none() {
                                let m = img.center();
                                let q = 18.0 + 5.0 * h;
                                p.circle_filled(m, q, Color32::from_black_alpha((150.0 * h) as u8));
                                p.add(Shape::convex_polygon(vec![m + vec2(-5.0, -8.0), m + vec2(8.5, 0.0), m + vec2(-5.0, 8.0)], Color32::WHITE.gamma_multiply(h), Stroke::NONE));
                            }
                            let clip = p.with_clip_rect(rect.shrink2(vec2(14.0, 0.0)).intersect(p.clip_rect()));
                            clip.text(pos2(rect.left() + 14.0, img.bottom() + 22.0), Align2::LEFT_CENTER, &c.name, FontId::new(14.0, semi()), TEXT);
                            clip.text(pos2(rect.left() + 14.0, img.bottom() + 45.0), Align2::LEFT_CENTER, format!("{} · {} · {}", c.game, ago(c.time), fmt_size(c.size)), FontId::proportional(12.5), DIM);
                            if h > 0.0 && self.picked.is_none() {
                                let mut b = ui.new_child(UiBuilder::new().id_salt(&c.path).max_rect(Rect::from_min_size(img.min + vec2(10.0, 8.0), vec2(cw - 20.0, 38.0))).layout(Layout::right_to_left(Align::Center)));
                                b.multiply_opacity(h);
                                b.spacing_mut().item_spacing.x = 6.0;
                                if button(&mut b, ic::DELETE, "", None, true).on_hover_text("Sil").clicked() {
                                    self.dialog = Some(Dialog::Delete(c.path.clone()));
                                }
                                if button(&mut b, ic::SHARE, "", Some(ACCENT), true).on_hover_text("Discord'da paylaş").clicked() {
                                    self.share_clip(&c.path, c.dur);
                                }
                            }
                        });
                        menu(Popup::context_menu(&resp), 210.0, |ui| {
                            if menu_item(ui, ic::CUT, "Düzenle", None, true) {
                                new_scene(&ctx);
                                self.open_editor(c);
                            }
                            if menu_item(ui, ic::SHARE, "Discord'da paylaş", None, true) {
                                self.share_clip(&c.path, c.dur);
                            }
                            if menu_item(ui, ic::FILM, if self.picked.as_ref().is_some_and(|v| v.contains(&c.path)) { "Montajdan çıkar" } else { "Montaj için seç" }, None, true) {
                                self.toggle_pick(&c.path);
                            }
                            if c.narrow && menu_item(ui, ic::FULL, "16:9'a uzat (kopya)", None, self.job.is_none()) {
                                self.widen_clip(c);
                            }
                            if menu_item(ui, ic::EDIT, "Yeniden adlandır", None, true) {
                                self.dialog = Some(Dialog::Rename { path: c.path.clone(), name: c.name.clone() });
                            }
                            if menu_item(ui, ic::STAR, if self.meta.fav(&c.path) { "Favorilerden çıkar" } else { "Favorilere ekle" }, None, true) {
                                self.meta.edit(&c.path, |m| m.fav = !m.fav);
                            }
                            if menu_item(ui, ic::FOLDER, "Klasörde göster", None, true) {
                                reveal_in_explorer(&c.path);
                            }
                            menu_line(ui);
                            if menu_item(ui, ic::DELETE, "Sil", Some(RED), true) {
                                self.dialog = Some(Dialog::Delete(c.path.clone()));
                            }
                        });
                        if resp.clicked() && self.dialog.is_none() && (self.picked.is_some() || ctx.input(|i| i.modifiers.command)) {
                            self.toggle_pick(&c.path);
                        } else if resp.clicked() && self.dialog.is_none() {
                            new_scene(&ctx);
                            self.open_editor(c);
                        }
                    }
                });
            }
        });
        middle_scroll(ui, &mut out);
        self.pick_bar(ui.ctx(), ui.max_rect());
    }

    /// Montaj seçimi açıkken altta duran çubuk
    fn pick_bar(&mut self, ctx: &Context, page: Rect) {
        let Some(n) = self.picked.as_ref().map(Vec::len) else { return };
        let (mut go, mut stop) = (false, self.dialog.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)));
        Area::new(Id::new("montaj-cubugu")).order(Order::Middle).pivot(Align2::CENTER_BOTTOM).fixed_pos(page.center_bottom() - vec2(0.0, 18.0)).show(ctx, |ui| {
            Frame::NONE.fill(SIDE).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(14).inner_margin(Margin::symmetric(16, 10)).shadow(epaint::Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_black_alpha(120) }).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(strong(if n == 0 { "Montaja girecek klipleri tıkla".into() } else { format!("{n} klip seçildi") }, 14.5));
                    ui.add_space(10.0);
                    stop |= button(ui, "", "Vazgeç", None, true).clicked();
                    go = button(ui, ic::FILM, "Montaj yap", Some(ACCENT), n > 0).clicked();
                });
            });
        });
        if go {
            self.open_montage();
        } else if stop {
            self.picked = None;
        }
    }

    fn empty(&mut self, ui: &mut Ui) {
        appear(ui, 0.05, |ui| ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.28);
            if self.lib.loading {
                ui.label(dim("Klipler yükleniyor…"));
                return;
            }
            ui.label(icon(ic::CLIPS, 48.0).color(RAIL));
            if self.lib.clips.is_empty() {
                ui.label(strong("Henüz klip yok", 18.0));
                ui.label(dim(format!("Bir oyun aç; RustMoment onu kendiliğinden algılar.\nGüzel bir an yaşayınca {} tuşuna bas, son {} saniye buraya kaydedilir.", self.cfg.hotkey_clip.label(), self.cfg.clip_seconds)));
                if self.steelseries {
                    ui.add_space(14.0);
                    if button(ui, ic::FOLDER, "Başka programdan klipleri aktar", Some(ACCENT), self.finding.is_none() && self.job.is_none()).clicked() {
                        self.dialog = Some(Dialog::Sources);
                    }
                }
            } else {
                ui.label(strong("Eşleşen klip yok", 18.0));
            }
        }));
    }

    fn hotkey(&mut self, ui: &mut Ui, which: u8) {
        let all = [self.cfg.hotkey_clip, self.cfg.hotkey_record, self.cfg.hotkey_mode];
        let cur = all[which as usize];
        let on = self.binding == Some(which);
        let label = if on { if which == 2 && cur.vk != 0 { "Tuşa bas… (Esc: vazgeç, Backspace: kaldır)" } else { "Tuşa bas… (Esc: vazgeç)" }.into() } else { cur.label() };
        if button(ui, "", &label, on.then_some(ACCENT), true).clicked() {
            self.binding = Some(which);
        }
        if on {
            let hit = ui.input(|i| {
                i.events.iter().find_map(|e| match e {
                    Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                    _ => None,
                })
            });
            if let Some((k, m)) = hit {
                if k == Key::Escape {
                    self.binding = None;
                } else if k == Key::Backspace && which == 2 {
                    self.cfg.hotkey_mode = Hotkey { mods: 0, vk: 0 };
                    self.binding = None;
                } else if let Some(vk) = key_vk(k) {
                    let mods = m.alt as u32 | (m.ctrl as u32) << 1 | (m.shift as u32) << 2;
                    let f = (0x70..=0x87).contains(&vk) || matches!(vk, 0x2D | 0x2E | 0x21..=0x24);
                    if mods == 0 && !f {
                        self.note("Harf ve rakamlar için Ctrl, Alt veya Shift ekleyin; yoksa tuş oyunda çalışmaz", true);
                    } else {
                        let h = Hotkey { mods, vk };
                        if (0..3).any(|i| i != which as usize && all[i] == h) {
                            self.note(format!("{} başka bir kısayolda kullanılıyor", h.label()), true);
                        } else {
                            *[&mut self.cfg.hotkey_clip, &mut self.cfg.hotkey_record, &mut self.cfg.hotkey_mode][which as usize] = h;
                        }
                    }
                    self.binding = None;
                }
            }
        }
    }

    pub fn capture_page(&mut self, ui: &mut Ui) {
        page_title(ui, "Kayıt ayarları", "Oyun açılınca son anlar hazırda tutulur; kısayola basınca klip olur.");
        scroll(ui, |ui| {
            card(ui, |ui| {
                let mut desk = self.cfg.mode == CaptureMode::Desktop;
                row(ui, "Masaüstünü kayıt al", if desk { "Oyun olmasa da ekranda ne varsa son anları hazırda tutulur" } else { "Kapalıyken yalnızca oyunlar kaydedilir; oyun yokken ekran kartı hiç kullanılmaz" }, |ui| {
                    if toggle(ui, &mut desk).changed() {
                        self.cfg.mode = if desk { CaptureMode::Desktop } else { CaptureMode::Game };
                    }
                });
                row(ui, "Masaüstü kaydı otomatik açık gelsin", "Kapatmış ya da duraklatmış olsan bile program her açıldığında yeniden başlar", |ui| {
                    if toggle(ui, &mut self.cfg.desktop_auto).changed() {
                        super::app::open_desktop(&mut self.cfg);
                    }
                });
                ui.separator();
                row(ui, "Klip süresi", "Kısayola basınca geriye dönük kaydedilen süre", |ui| {
                    amount(ui, fmt_len(self.cfg.clip_seconds), 96.0);
                    let mut v = len_to_step(self.cfg.clip_seconds);
                    if slider(ui, &mut v, 0.0..=LEN_STEPS, len_to_step(30), 300.0, ACCENT).changed() {
                        self.cfg.clip_seconds = step_to_len(v);
                    }
                });
                ui.separator();
                row(ui, "Klip kaydet", "", |ui| self.hotkey(ui, 0));
                row(ui, "Kaydı başlat / durdur", "Uzun kayıtlar için", |ui| self.hotkey(ui, 1));
                row(ui, "Masaüstü / oyunlar geçişi", "“Masaüstünü kayıt al” ayarını açıp kapatır; tampondaki son saniyeler silinir", |ui| self.hotkey(ui, 2));
            });
            card(ui, |ui| {
                let c = &mut self.cfg;
                // (yükseklik, kare hızı, Mbps)
                const LEVELS: [(u32, u32, u32); 3] = [(720, 60, 10), (0, 60, 20), (0, 60, 40)];
                let was = LEVELS.iter().position(|l| *l == (c.height, c.fps, c.bitrate_mbps));
                let mut now = was;
                row(ui, "Görüntü kalitesi", match was {
                    Some(0) => "720p; küçük dosya, en hafif",
                    Some(1) => "Oyunla aynı çözünürlük; çoğu kişi için en uygunu",
                    Some(_) => "Oyunla aynı çözünürlük; en net görüntü, büyük dosya",
                    None => "Özel; aşağıdan kendin ayarladın",
                }, |ui| segmented(ui, &mut now, &[(Some(2), "Yüksek"), (Some(1), "Dengeli"), (Some(0), "Hafif")]));
                if let (true, Some(i)) = (now != was, now) {
                    (c.height, c.fps, c.bitrate_mbps) = LEVELS[i];
                }
                let mb = c.bitrate_mbps as u64 * 125_000 * c.clip_seconds as u64;
                ui.label(dim(format!("Bir klip yaklaşık {}", fmt_size(mb))));
                let key = Id::new("gelismis-goruntu");
                let mut adv = ui.data(|d| d.get_temp(key)).unwrap_or(false);
                fold(ui, "Gelişmiş görüntü ayarları", &mut adv, |ui| {
                row(ui, "Çözünürlük", "Oyundan büyük seçilirse oyunun çözünürlüğü kullanılır", |ui| segmented(ui, &mut self.cfg.height, &[(720, "720p"), (1080, "1080p"), (1440, "1440p"), (0, "Oyunla aynı")]));
                row(ui, "Kare hızı", "", |ui| segmented(ui, &mut self.cfg.fps, &[(120, "120"), (60, "60"), (30, "30")]));
                row(ui, "Biçim", "HEVC aynı kalitede daha az yer kaplar", |ui| segmented(ui, &mut self.cfg.codec, &[(Codec::Hevc, "HEVC"), (Codec::H264, "H.264")]));
                row(ui, "Bit hızı", "", |ui| {
                    amount(ui, format!("{} Mbps", self.cfg.bitrate_mbps), 72.0);
                    let mut v = self.cfg.bitrate_mbps as f32;
                    if slider(ui, &mut v, 5.0..=80.0, 20.0, 240.0, ACCENT).changed() {
                        self.cfg.bitrate_mbps = v.round() as u32;
                    }
                });
                row(ui, "Tamponu RAM'de tut", &format!("Kapalıyken disk kullanılır ve bellek tüketimi artmaz. Açıkken ≈ {} RAM", fmt_size(mb * 12 / 10)), |ui| toggle(ui, &mut self.cfg.ring_in_ram));
                row(ui, "Fare imlecini göster", "", |ui| toggle(ui, &mut self.cfg.cursor));
                });
                ui.data_mut(|d| d.insert_temp(key, adv));
            });
            card(ui, |ui| {
                let c = &mut self.cfg;
                ui.label(strong("Dar görüntü (4:3)", 16.0));
                row(ui, "Yeni klipleri otomatik 16:9 al", "Dar çözünürlükte oynarken klip ekranda gördüğün gibi çıkar. Siyah kenarla oynuyorsan kapat", |ui| toggle(ui, &mut c.stretch));
                row(ui, "Eski dar klipleri otomatik 16:9 yap", "Klipler sayfası açıkken sırayla kopyaları çıkarılır. Asılları silinmez, kopyalar ek yer kaplar", |ui| toggle(ui, &mut c.widen_old));
            });
            card(ui, |ui| {
                ui.label(strong("Klip alınca", 16.0));
                row(ui, "“Klip alındı” yazısı", "Ekranın sağ üstünde kısa süre görünür; videoya girmez", |ui| toggle(ui, &mut self.cfg.overlay));
                row(ui, "Ses çal", "Kapatırsan klip sessizce alınır", |ui| toggle(ui, &mut self.cfg.sound));
            });
            card(ui, |ui| {
                let c = &mut self.cfg;
                ui.label(strong("Otomatik klip", 16.0));
                let deaf = !c.mic.enabled && !c.chat_audio;
                row(ui, "Tepkiden klip al", if deaf { "Önce mikrofonu ya da sohbet kanalını aç; tepki oradan anlaşılır" } else { "Bağırınca, gülünce ya da sohbet coşunca o an kendiliğinden kaydedilir" }, |ui| toggle(ui, &mut c.auto_clip));
                if c.auto_clip {
                    row(ui, "Duyarlılık", ["Yalnızca büyük tepkiler", "Belirgin tepkiler", "Küçük tepkiler de; daha çok klip birikir"][c.auto_level.min(2) as usize], |ui| segmented(ui, &mut c.auto_level, &[(2, "Çok"), (1, "Orta"), (0, "Az")]));
                    ui.label(dim("Senin olağan konuşma sesin öğrenilir, ses hiçbir yere gönderilmez. Yaklaşık yarım dakikalık bu klipler “Otomatik” etiketiyle görünür."));
                }
                ui.separator();
                row(ui, "Oyun sonu özeti", "Oyun kapanınca o oturumda aldığın klipler küçük bir pencerede açılır", |ui| toggle(ui, &mut c.summary));
            });
            card(ui, |ui| self.channels(ui));
            card(ui, |ui| {
                ui.label(strong("Güncelleme", 16.0));
                row(ui, "Otomatik güncelle", "Kapatırsan yeni sürüm yalnızca sen denetleyince iner", |ui| toggle(ui, &mut self.cfg.auto_update));
                row(ui, "Güncelleme denetle", &format!("Şu anki sürüm {}", crate::update::VERSION), |ui| {
                    if button(ui, ic::REFRESH, "Şimdi denetle", None, self.job.is_none()).clicked() {
                        self.run_job("Güncelleme denetleniyor", |_| Ok(crate::update::check()?.map_or("Program güncel".into(), |v| format!("Sürüm {v} indi. Klipler sayfasından yeniden başlat"))));
                    }
                });
            });
            card(ui, |ui| {
                ui.label(strong("Genel", 16.0));
                let dir = self.cfg.clips_dir.clone();
                row(ui, "Klip klasörü", &dir, |ui| {
                    if button(ui, ic::FOLDER, "Değiştir", None, true).clicked() {
                        self.pick(Pick::ClipsDir);
                    }
                });
                row(ui, "Başka programdan klipleri aktar", "Kliplerin buraya gelir, asılları yerinde kalır", |ui| {
                    if button(ui, ic::FOLDER, if self.finding.is_some() { "Aranıyor…" } else { "Klipleri aktar" }, None, self.finding.is_none() && self.job.is_none()).clicked() {
                        self.dialog = Some(Dialog::Sources);
                    }
                });
                row(ui, "Bilgisayar açılınca başlat", "Pencere açılmaz, yalnızca hafif arka plan servisi çalışır", |ui| toggle(ui, &mut self.cfg.autostart));
            });
        });
    }

    pub fn mic_page(&mut self, ui: &mut Ui) {
        if self.mics.is_empty() {
            self.mics = list_mics();
        }
        if self.speakers.is_empty() {
            self.speakers = list_speakers();
        }
        let mut level = [None; 2];
        for (k, id) in [&self.cfg.game_device, &self.cfg.chat_device].into_iter().enumerate() {
            let m = &mut self.meters[k];
            if m.0 != *id {
                *m = (id.clone(), SpeakerMeter::open(id));
            }
            if !id.is_empty() {
                level[k] = Some(m.1.as_ref().map_or(0.0, |m| m.level()));
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
        }
        if self.cfg.mic.enabled {
            let ok = self.mic.as_mut().is_some_and(|m| m.update(&self.cfg.mic));
            if !ok {
                self.mic = Some(MicTest::start(&self.cfg.mic));
            }
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        } else {
            self.mic = None;
        }
        page_title(ui, "Ses ayarları", "Üç kaynak klipte ayrı kanallara kaydedilir: Ses, Sohbet ve Mikrofon.");
        scroll(ui, |ui| {
            let c = &mut self.cfg;
            card(ui, |ui| {
                speaker(ui, "Ses", "Oyunun sesi", "Otomatik (yalnızca oyunun sesi)", (&mut c.game_audio, &mut c.game_device, &mut c.game_volume), &self.speakers, SES, level[0]);
                if c.game_audio && c.game_device.is_empty() {
                    row(ui, "Müzik ve diğer uygulamalar", "Açıkken Spotify, tarayıcı gibi uygulamalar da Ses kanalına girer", |ui| toggle(ui, &mut c.other_apps));
                }
            });
            card(ui, |ui| speaker(ui, "Sohbet", "Arkadaşlarının sesi", "Otomatik (Discord, TeamSpeak, Mumble)", (&mut c.chat_audio, &mut c.chat_device, &mut c.chat_volume), &self.speakers, SOHBET, level[1]));
            if c.game_audio && c.chat_audio && !c.game_device.is_empty() {
                if c.game_device == c.chat_device {
                    ui.colored_label(ORANGE, "Ses ve Sohbet aynı hoparlöre ayarlı: ikisine de aynı ses kaydedilir. Birini değiştir ya da Otomatik yap.");
                } else if c.chat_device.is_empty() {
                    ui.label(dim("Discord da Ses için seçtiğin hoparlöre çalıyorsa sohbet iki kanala birden girer."));
                }
            }
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(icon(ic::MIC, 16.0).color(MIK));
                    ui.label(strong("Mikrofon", 16.0));
                    ui.label(dim("Senin sesin; aşağıdaki efektler yalnızca kliplere uygulanır, Discord'daki sesini değiştirmez"));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| toggle(ui, &mut self.cfg.mic.enabled));
                });
                reveal(ui, Id::new("mik-ayar"), self.cfg.mic.enabled, |ui| {
                row(ui, "Mikrofon aygıtı", "", |ui| {
                    let cur = self.mics.iter().find(|m| m.id == self.cfg.mic.device).map(|m| m.name.clone()).unwrap_or("Windows varsayılanı".into());
                    ComboBox::from_id_salt("mik").width(320.0).truncate().selected_text(cur).show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.cfg.mic.device, String::new(), "Windows varsayılanı");
                        for m in &self.mics {
                            ui.selectable_value(&mut self.cfg.mic.device, m.id.clone(), &m.name);
                        }
                    });
                });
                row(ui, "Ses düzeyi", "", |ui| {
                    amount(ui, format!("{:+.0} dB", self.cfg.mic.gain_db), 72.0);
                    slider(ui, &mut self.cfg.mic.gain_db, -20.0..=20.0, 0.0, 240.0, ACCENT);
                });
                let (a, b) = self.mic.as_ref().map(|m| m.levels()).unwrap_or_default();
                let gate = (self.cfg.mic.gate && !self.cfg.mic.ai_nr).then_some(self.cfg.mic.gate_db);
                for (t, l, g) in [("Giriş", a, gate), ("Kayda giden", b, None)] {
                    ui.horizontal(|ui| {
                        ui.add_sized([90.0, 14.0], Label::new(dim(t)));
                        let w = ui.available_width();
                        meter(ui, l, w, g);
                    });
                }
                if let Some(m) = &self.mic {
                    let e = m.error();
                    if !e.is_empty() {
                        ui.colored_label(RED, e);
                    }
                    let on = m.listening();
                    if button(ui, ic::HEADPHONE, if on { "Dinlemeyi durdur" } else { "Kendini dinle" }, on.then_some(ACCENT), true).on_hover_text("Kulaklıkla kullanın; hoparlör yankı yapar").clicked() {
                        m.listen(!on);
                    }
                }
                });
            });
            let id = Id::new("mik-efekt");
            reveal(ui, id, self.cfg.mic.enabled, |ui| {
            let m = &mut self.cfg.mic;
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(strong("Ekolayzer", 16.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        toggle(ui, &mut m.eq);
                        for (n, b) in EQ_PRESETS.iter().rev() {
                            if chip(ui, n, m.eq && m.eq_db == *b).clicked() {
                                m.eq_db = *b;
                                m.eq = true;
                            }
                        }
                    });
                });
                eq_graph(ui, m);
            });
            card(ui, |ui| {
                ui.label(strong("Gürültü engelleme", 16.0));
                row(ui, "Yapay zekâ ile gürültü engelleme", "Klavye, fan ve oda gürültüsünü konuşmadan ayırır", |ui| toggle(ui, &mut m.ai_nr));
                if m.ai_nr {
                    row(ui, "Güç", "", |ui| {
                        amount(ui, format!("%{:.0}", m.ai_strength * 100.0), 72.0);
                        slider(ui, &mut m.ai_strength, 0.0..=1.0, 0.7, 240.0, ACCENT);
                    });
                }
                ui.separator();
                ui.add_enabled_ui(!m.ai_nr, |ui| {
                    row(ui, "Gürültü kapısı", if m.ai_nr { "Yapay zekâ açıkken gerekmez" } else { "Eşiğin altındaki sesleri tamamen keser" }, |ui| {
                        toggle(ui, &mut m.gate);
                        if m.gate && !m.ai_nr {
                            amount(ui, format!("{:.0} dB", m.gate_db), 72.0);
                            slider(ui, &mut m.gate_db, -60.0..=-10.0, -45.0, 200.0, ACCENT);
                        }
                    });
                });
                row(ui, "Uğultu filtresi", "80 Hz altındaki masa titreşimi ve uğultuyu keser", |ui| toggle(ui, &mut m.highpass));
            });
            card(ui, |ui| {
                ui.label(strong("Ses dengesi", 16.0));
                row(ui, "Kompresör", "Bağırma ile fısıltı arasındaki farkı azaltır", |ui| {
                    toggle(ui, &mut m.comp);
                    if m.comp {
                        amount(ui, format!("%{:.0}", m.comp_amount * 100.0), 72.0);
                        slider(ui, &mut m.comp_amount, 0.0..=1.0, 0.35, 200.0, ACCENT);
                    }
                });
                row(ui, "Akıllı ses", "Mikrofona uzaklığın değişse de seviyeyi sabit tutar", |ui| toggle(ui, &mut m.smart_volume));
            });
            });
        });
    }

    pub fn games_page(&mut self, ui: &mut Ui) {
        if self.procs.is_empty() {
            self.procs = detect::running_windows();
        }
        page_title(ui, "Oyunlar", "Steam, Epic, Riot, EA, Ubisoft, GOG, Xbox ve Windows'un tanıdığı oyunlar kendiliğinden algılanır.");
        scroll(ui, |ui| {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(strong("Açık uygulamalar", 16.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, ic::REFRESH, "Yenile", true).clicked() {
                            self.procs = detect::running_windows();
                        }
                    });
                });
                let procs = self.procs.clone();
                for w in &procs {
                    let game = detect::looks_like_game(&self.cfg, &w.exe, &w.title);
                    let name = detect::game_name(&w.exe, &w.title);
                    self.icons.row(ui, &w.exe, &name, &file(&w.exe), |ui| {
                        if game {
                            if button(ui, "", "Oyun değil", None, true).clicked() {
                                self.cfg.games_added.retain(|x| !x.eq_ignore_ascii_case(&w.exe));
                                self.cfg.games_blocked.push(w.exe.clone());
                            }
                            ui.label(RichText::new("Oyun").color(GREEN));
                        } else if button(ui, ic::ADD, "Oyun olarak ekle", None, true).clicked() {
                            self.cfg.games_blocked.retain(|x| !x.eq_ignore_ascii_case(&w.exe));
                            self.cfg.games_added.push(w.exe.clone());
                        }
                    });
                }
            });
            for (t, d, added) in [("Eklediğin oyunlar", "Bunlar öne geldiğinde her zaman yakalanır", true), ("Yok sayılanlar", "Bunlar hiçbir zaman yakalanmaz", false)] {
                card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(strong(t, 16.0));
                        if added {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if button(ui, ic::ADD, "Dosyadan seç", None, true).clicked() {
                                    self.pick(Pick::GameExe);
                                }
                            });
                        }
                    });
                    ui.label(dim(d));
                    let l = if added { &mut self.cfg.games_added } else { &mut self.cfg.games_blocked };
                    if l.is_empty() {
                        ui.label(dim("Liste boş"));
                    }
                    let mut del = None;
                    for (i, e) in l.iter().enumerate() {
                        self.icons.row(ui, e, &file(e), e, |ui| {
                            if icon_button(ui, ic::CLOSE, "Kaldır", true).clicked() {
                                del = Some(i);
                            }
                        });
                    }
                    if let Some(i) = del {
                        l.remove(i);
                    }
                });
            }
        });
    }

    /// Tek tıkla paylaşılacak Discord kanalları
    fn channels(&mut self, ui: &mut Ui) {
        ui.label(strong("Paylaşım", 16.0));
        row(ui, "Discord kanalları", "Ekleyince klibi o kanala tek tıkla gönderirsin; sunucuda “Webhook'ları Yönet” iznin olmalı", |ui| {
            if button(ui, ic::ADD, "Kanal ekle", None, true).clicked() {
                self.dialog = Some(Dialog::Webhook { name: String::new(), url: String::new(), err: String::new() });
            }
        });
        let mut del = None;
        for (i, w) in self.cfg.webhooks.iter().enumerate() {
            row(ui, &w.name, "Adres bu bilgisayarda şifreli saklanır", |ui| {
                if icon_button(ui, ic::DELETE, "Kaldır", true).clicked() {
                    del = Some(i);
                }
            });
        }
        if let Some(i) = del {
            self.cfg.webhooks.remove(i);
        }
    }
}

/// Hoparlör kaynağı: aç/kapat, aygıt, düzey ve seçili aygıtın canlı göstergesi
#[allow(clippy::too_many_arguments)]
fn speaker(ui: &mut Ui, title: &str, desc: &str, auto: &str, (on, device, volume): (&mut bool, &mut String, &mut f32), list: &[Device], color: Color32, level: Option<f32>) {
    ui.horizontal(|ui| {
        ui.label(icon(ic::VOLUME, 16.0).color(color));
        ui.label(strong(title, 16.0));
        ui.label(dim(desc));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| toggle(ui, on));
    });
    reveal(ui, Id::new(("hoparlor", title)), *on, |ui| {
    row(ui, "Hoparlör aygıtı", if device.is_empty() { "" } else { "Bu hoparlörden çıkan her şey kaydedilir" }, |ui| {
        let cur = if device.is_empty() { auto } else { list.iter().find(|d| d.id == *device).map_or("Seçili hoparlör bağlı değil", |d| &d.name) };
        ComboBox::from_id_salt(title).width(320.0).truncate().selected_text(cur).show_ui(ui, |ui| {
            ui.selectable_value(device, String::new(), auto);
            for d in list {
                ui.selectable_value(device, d.id.clone(), &d.name);
            }
        });
    });
    row(ui, "Ses düzeyi", "", |ui| {
        amount(ui, format!("%{:.0}", *volume * 100.0), 72.0);
        slider(ui, volume, 0.0..=1.5, 1.0, 240.0, color);
    });
    if let Some(l) = level {
        ui.horizontal(|ui| {
            ui.add_sized([90.0, 14.0], Label::new(dim("Şu an çalan")));
            let w = ui.available_width();
            meter(ui, l, w, None);
        });
    }
    });
}

fn file(p: &str) -> String {
    Path::new(p).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| p.into())
}

/// Klip süresi kaydırıcısının durakları eşit aralıklıdır: 1 dk'ya kadar 5'er, 3 dk'ya kadar 15'er, 10 dk'ya kadar 30'ar saniye
const LEN_STEPS: f32 = 32.0;
fn step_to_len(k: f32) -> u32 {
    match k.round().clamp(0.0, LEN_STEPS) as u32 {
        k @ 0..=10 => 10 + k * 5,
        k @ 11..=18 => 60 + (k - 10) * 15,
        k => 180 + (k - 18) * 30,
    }
}
fn len_to_step(s: u32) -> f32 {
    let s = s.clamp(10, 600) as f32;
    if s <= 60.0 { (s - 10.0) / 5.0 } else if s <= 180.0 { 10.0 + (s - 60.0) / 15.0 } else { 18.0 + (s - 180.0) / 30.0 }
}

fn fmt_len(s: u32) -> String {
    match (s / 60, s % 60) {
        (0, s) => format!("{s} sn"),
        (m, 0) => format!("{m} dk"),
        (m, s) => format!("{m} dk {s} sn"),
    }
}

const EQ_PRESETS: [(&str, [f32; 10]); 4] = [
    ("Düz", [0.0; 10]),
    ("Net ses", [-6.0, -4.0, -2.0, -1.5, 0.0, 1.0, 3.0, 4.0, 2.0, 0.0]),
    ("Yayıncı", [0.0, 2.0, 4.0, 1.0, -2.0, 0.0, 2.0, 3.0, 2.0, 1.0]),
    ("Kalın", [2.0, 4.0, 5.0, 3.0, 0.0, -1.0, 0.0, 1.0, 0.0, 0.0]),
];

fn eq_graph(ui: &mut Ui, m: &mut MicConfig) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 210.0), Sense::click_and_drag());
    let g = Rect::from_min_max(r.min + vec2(34.0, 8.0), r.max - vec2(10.0, 24.0));
    let (lo, hi) = (22f32.ln(), 22000f32.ln());
    let fx = |f: f32| g.left() + (f.ln() - lo) / (hi - lo) * g.width();
    let gy = |d: f32| g.center().y - d / 15.0 * g.height() / 2.0;
    let near = |p: Pos2| (0..10).min_by(|&a, &b| (fx(EQ_FREQS[a]) - p.x).abs().total_cmp(&(fx(EQ_FREQS[b]) - p.x).abs())).unwrap();
    // Sürüklenen bant, işaretçi yana kaysa da değişmez
    let key = resp.id.with("bant");
    if resp.drag_started() || resp.clicked() {
        if let Some(p) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()) {
            ui.data_mut(|d| d.insert_temp(key, near(p)));
        }
    }
    let held: Option<usize> = ui.data(|d| d.get_temp(key));
    if resp.double_clicked() {
        if let Some(b) = held {
            m.eq_db[b] = 0.0;
        }
    } else if resp.dragged() {
        if let (Some(b), Some(p)) = (held, resp.interact_pointer_pos()) {
            m.eq_db[b] = ((g.center().y - p.y) / (g.height() / 2.0) * 15.0).clamp(-12.0, 12.0);
            m.eq = true;
        }
    }
    // Hazır ayar seçilince eğri yeni biçimine akar
    let db: [f32; 10] = std::array::from_fn(|i| follow(ui.ctx(), resp.id.with(i), m.eq_db[i], if resp.dragged() { 90.0 } else { 16.0 }));
    let p = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
    p.rect_filled(g, 10, INPUT);
    for d in [-12.0, -6.0, 0.0, 6.0, 12.0] {
        p.hline(g.x_range(), gy(d), Stroke::new(1.0_f32, if d == 0.0 { LINE } else { LINE.gamma_multiply(0.45) }));
        p.text(pos2(g.left() - 6.0, gy(d)), Align2::RIGHT_CENTER, format!("{d:+.0}"), FontId::proportional(11.0), DIM);
    }
    let col = if m.eq { ACCENT } else { DIM.gamma_multiply(0.6) };
    let pts: Vec<Pos2> = (0..=120)
        .map(|i| {
            let f = (lo + (hi - lo) * i as f32 / 120.0).exp();
            pos2(fx(f), gy(eq_curve(&db, f)).clamp(g.top(), g.bottom()))
        })
        .collect();
    let mut mesh = Mesh::default();
    for q in &pts {
        mesh.colored_vertex(*q, col.gamma_multiply(0.22));
        mesh.colored_vertex(pos2(q.x, gy(0.0)), col.gamma_multiply(0.03));
    }
    for i in 0..pts.len() as u32 - 1 {
        mesh.add_triangle(i * 2, i * 2 + 1, i * 2 + 2);
        mesh.add_triangle(i * 2 + 1, i * 2 + 2, i * 2 + 3);
    }
    p.add(mesh);
    p.add(Shape::line(pts, Stroke::new(2.0_f32, col)));
    let hov = resp.hover_pos().map(near);
    for (i, f) in EQ_FREQS.iter().enumerate() {
        let c = pos2(fx(*f), gy(db[i]));
        let hot = hov == Some(i) || resp.dragged() && held == Some(i);
        p.circle(c, if hot { 7.0 } else { 5.0 }, if hot { Color32::WHITE } else { col }, Stroke::new(2.0_f32, BG));
        if hot {
            p.text(c - vec2(0.0, 12.0), Align2::CENTER_BOTTOM, format!("{:+.1} dB", m.eq_db[i]), FontId::new(12.0, semi()), TEXT);
        }
        let t = if *f >= 1000.0 { format!("{}k", f / 1000.0) } else { format!("{f}") };
        p.text(pos2(c.x, r.bottom() - 8.0), Align2::CENTER_CENTER, t, FontId::proportional(11.0), DIM);
    }
}

fn key_vk(k: Key) -> Option<u32> {
    let n = k.name();
    let b = n.as_bytes();
    if b.len() == 1 && b[0].is_ascii_alphanumeric() {
        return Some(b[0].to_ascii_uppercase() as u32);
    }
    if let Some(f) = n.strip_prefix('F').and_then(|f| f.parse::<u32>().ok()).filter(|f| (1..=24).contains(f)) {
        return Some(0x6F + f);
    }
    Some(match k {
        Key::Insert => 0x2D,
        Key::Delete => 0x2E,
        Key::Home => 0x24,
        Key::End => 0x23,
        Key::PageUp => 0x21,
        Key::PageDown => 0x22,
        Key::Space => 0x20,
        Key::ArrowLeft => 0x25,
        Key::ArrowUp => 0x26,
        Key::ArrowRight => 0x27,
        Key::ArrowDown => 0x28,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clip_length_steps() {
        let v: Vec<u32> = (0..=LEN_STEPS as u32).map(|k| step_to_len(k as f32)).collect();
        assert_eq!((v[0], v[10], v[18], v[32]), (10, 60, 180, 600));
        assert!(v.windows(2).all(|w| (5..=30).contains(&(w[1] - w[0]))));
        assert!(v.iter().enumerate().all(|(k, &s)| len_to_step(s) == k as f32));
    }
}
