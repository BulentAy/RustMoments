//! Oyun sonu özeti: oturumun klipleri tek ekranda; yıldızla, sil, paylaş ya da montaj yap.
//! Oyun kapanınca küçük bir pencerede, arayüz zaten açıksa Klipler sayfasında görünür.
use super::app::App;
use super::meta::key;
use super::theme::*;
use crate::session::Session;
use crate::util::{fmt_date, fmt_time};
use egui::*;
use std::collections::BTreeSet;
use std::path::PathBuf;

pub struct Recap {
    pub info: Session,
    /// Silinecekler; dosyalar özet kapanınca gider, o ana dek geri alınabilir
    pub drop: BTreeSet<PathBuf>,
}

impl Recap {
    pub fn new(info: Session) -> Self {
        Self { info, drop: BTreeSet::new() }
    }
    pub fn has(&self, k: &str) -> bool {
        self.info.clips.iter().any(|c| key(c) == k)
    }
}

/// Kısa düğme: küçük resmin altında
fn act(ui: &mut Ui, ico: &str, tip: &str, color: Color32) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
    let resp = sure(resp);
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, tip));
    let t = hot(ui.ctx(), resp.id, resp.hovered(), 0.14);
    ui.painter().rect_filled(r, 9, RAIL.gamma_multiply(0.8 * t));
    ui.painter().text(r.center(), Align2::CENTER_CENTER, ico, FontId::new(15.0, icons()), color);
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tip).clicked()
}

/// "Otomatik" etiketi; yerini döndürür
pub fn auto_tag(p: &Painter, at: Pos2) -> Rect {
    let g = p.layout_no_wrap(tr!("Otomatik", "Auto").into(), FontId::new(12.0, semi()), TEXT);
    let r = Rect::from_min_size(at, g.size() + vec2(14.0, 6.0));
    p.rect_filled(r, 7, BRAND.gamma_multiply(0.92));
    p.galley(at + vec2(7.0, 3.0), g, TEXT);
    r
}

impl App {
    /// Silinmek üzere işaretlenenleri Geri Dönüşüm Kutusu'na taşır.
    pub fn commit_drops(&mut self) {
        let Some(s) = &mut self.session else { return };
        let v = std::mem::take(&mut s.drop);
        if v.is_empty() {
            return;
        }
        self.remove_clips(&Vec::from_iter(v));
    }

    pub fn leave_session(&mut self) {
        self.commit_drops();
        self.session = None;
        self.lib.refresh(&self.ctx, &self.cfg.clips_dir);
        new_scene(&self.ctx);
    }

    pub fn session_page(&mut self, ui: &mut Ui) {
        let Some(s) = &self.session else { return };
        let (drop, sub, game) = (s.drop.clone(), s.info.length(), s.info.game.clone());
        let list = self.visible();
        let clips: Vec<_> = list.iter().map(|&i| self.lib.clips[i].clone()).collect();
        let kept: Vec<_> = clips.iter().filter(|c| !drop.contains(&c.path)).collect();
        let auto: Vec<PathBuf> = kept.iter().filter(|c| c.auto && !self.meta.fav(&c.path)).map(|c| c.path.clone()).collect();
        let stars: Vec<PathBuf> = kept.iter().filter(|c| self.meta.fav(&c.path)).map(|c| c.path.clone()).collect();
        let (mut montage, mut sweep, mut leave) = (false, false, false);
        appear(ui, 0.0, |ui| {
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, 50.0), Sense::hover());
            let mut b = ui.new_child(UiBuilder::new().id_salt("ozet-ust").max_rect(r).layout(Layout::right_to_left(Align::Center)));
            if !self.small {
                leave = button(&mut b, ic::CLIPS, tr!("Tüm klipler", "All clips"), None, true).clicked();
            }
            let tip = if stars.is_empty() { tr!("Bu oturumun klipleri tek videoda birleşir; yalnızca bazıları girsin istersen onları yıldızla", "Combines this session's clips into one video. Star clips to use only those") } else { tr!("Yıldızladığın klipler tek videoda birleşir", "Combines your starred clips into one video") };
            let text = if stars.is_empty() { tr!("Montaj yap", "Make montage").into() } else { trf!("Montaj yap ({})", "Make montage ({})", stars.len()) };
            montage = button(&mut b, ic::FILM, &text, Some(ACCENT), !kept.is_empty()).on_hover_text(tip).clicked();
            if !auto.is_empty() {
                sweep = button(&mut b, ic::DELETE, &trf!("Otomatikleri sil ({})", "Delete auto clips ({})", auto.len()), None, true).on_hover_text(tr!("Yıldızladıkların kalır", "Starred clips are kept")).clicked();
            }
            let p = ui.painter().with_clip_rect(r.with_max_x(b.min_rect().left() - 10.0));
            let n = if self.lib.loading { self.session.as_ref().map_or(0, |s| s.info.clips.len()) } else { clips.len() };
            p.text(r.left_top() + vec2(0.0, 13.0), Align2::LEFT_CENTER, trf!("Bu oturumda {n} klip", "Clips from this session: {n}"), FontId::new(21.0, semi()), TEXT);
            p.text(r.left_top() + vec2(0.0, 38.0), Align2::LEFT_CENTER, format!("{game} · {sub}"), FontId::proportional(13.0), DIM);
        });
        ui.add_space(10.0);
        let foot = 46.0;
        let room = ui.available_height() - foot;
        if !clips.is_empty() {
            ui.allocate_ui(vec2(ui.available_width(), room), |ui| self.session_cards(ui, &clips, &drop));
        } else {
            ui.allocate_ui_with_layout(vec2(ui.available_width(), room), Layout::centered_and_justified(Direction::TopDown), |ui| {
                ui.label(dim(if self.lib.loading { tr!("Klipler yükleniyor…", "Loading clips…") } else { tr!("Bu oturumdan klip kalmadı", "No clips left from this session") }));
            });
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(8.0);
            toggle(ui, &mut self.cfg.summary);
            ui.label(dim(tr!("Oyun kapanınca göster", "Show when a game closes")));
            if !drop.is_empty() {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.label(RichText::new(trf!("Kapatınca {} klip silinecek", "To be deleted on close: {}", drop.len())).color(ORANGE)));
            }
        });
        if sweep {
            if let Some(s) = &mut self.session {
                s.drop.extend(auto);
            }
        }
        if montage {
            let mut v = if stars.is_empty() { kept.iter().map(|c| c.path.clone()).collect() } else { stars };
            v.truncate(40);
            self.picked = Some(v);
            self.open_montage();
            self.picked = None;
        }
        if leave {
            self.leave_session();
        }
    }

    fn session_cards(&mut self, ui: &mut Ui, clips: &[super::library::Clip], drop: &BTreeSet<PathBuf>) {
        let gap = 14.0;
        let w = ui.available_width() - 20.0;
        let cols = if self.small { clips.len().min(2) } else { ((w / 330.0) as usize).max(2) };
        let mut cw = (w - gap * (cols - 1) as f32) / cols as f32;
        // Tek klip pencereden taşmasın
        cw = cw.min((ui.available_height() - 48.0) * 16.0 / 9.0);
        let th = (cw * 9.0 / 16.0).round();
        let ch = th + 44.0;
        ui.spacing_mut().item_spacing = vec2(gap, gap);
        ScrollArea::vertical().auto_shrink(false).show_rows(ui, ch, clips.len().div_ceil(cols), |ui, rows| {
            for r in rows {
                ui.horizontal(|ui| {
                    for c in clips.iter().skip(r * cols).take(cols) {
                        let (rect, _) = ui.allocate_exact_size(vec2(cw, ch), Sense::hover());
                        let img = Rect::from_min_size(rect.min, vec2(cw, th));
                        let gone = drop.contains(&c.path);
                        let id = Id::new(("ozet", &c.path));
                        let resp = sure(ui.interact(img, id, Sense::click()));
                        resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, !gone, &c.name));
                        let ctx = ui.ctx().clone();
                        let h = hot(&ctx, id, resp.hovered() && !gone, 0.18);
                        let k = hot(&ctx, id.with("sil"), gone, 0.2);
                        let p = ui.painter().clone();
                        p.rect_filled(rect, 12, CARD.lerp_to_gamma(CARD_HI, h * 0.6));
                        let cr = CornerRadius { nw: 12, ne: 12, sw: 0, se: 0 };
                        p.rect_filled(img, cr, INPUT);
                        let kept = self.meta.kept(&c.path).to_vec();
                        if let Some(t) = self.lib.thumb(&ctx, c, &kept) {
                            let z = 0.03 * h;
                            p.add(epaint::RectShape::filled(img, cr, Color32::WHITE.gamma_multiply(1.0 - 0.8 * k)).with_texture(t, Rect::from_min_max(pos2(z, z), pos2(1.0 - z, 1.0 - z))));
                        } else {
                            p.text(img.center(), Align2::CENTER_CENTER, ic::CLIPS, FontId::new(26.0, icons()), LINE);
                        }
                        let secs = if kept.is_empty() { c.dur } else { kept.iter().map(|s| s.1 - s.0).sum() };
                        let g = p.layout_no_wrap(fmt_time(secs), FontId::new(12.0, semi()), TEXT);
                        let size = g.size() + vec2(14.0, 6.0);
                        let at = img.right_bottom() - size - vec2(8.0, 8.0);
                        p.rect_filled(Rect::from_min_size(at, size), 7, Color32::from_black_alpha(190));
                        p.galley(at + vec2(7.0, 3.0), g, TEXT);
                        if c.auto {
                            auto_tag(&p, img.left_top() + vec2(8.0, 8.0));
                        }
                        if h > 0.0 {
                            let (m, q) = (img.center(), 17.0 + 4.0 * h);
                            p.circle_filled(m, q, Color32::from_black_alpha((150.0 * h) as u8));
                            p.add(Shape::convex_polygon(vec![m + vec2(-5.0, -8.0), m + vec2(8.5, 0.0), m + vec2(-5.0, 8.0)], Color32::WHITE.gamma_multiply(h), Stroke::NONE));
                        }
                        let bar = Rect::from_min_max(pos2(img.left() + 12.0, img.bottom()), rect.right_bottom() - vec2(6.0, 0.0));
                        let when = fmt_date(c.time);
                        let hour = when.rsplit(' ').next().unwrap_or_default();
                        p.text(bar.left_center(), Align2::LEFT_CENTER, if gone { tr!("Silinecek", "Will be deleted") } else { hour }, FontId::new(13.5, semi()), if gone { ORANGE } else { TEXT });
                        let mut b = ui.new_child(UiBuilder::new().id_salt(("islem", &c.path)).max_rect(bar).layout(Layout::right_to_left(Align::Center)));
                        b.spacing_mut().item_spacing.x = 2.0;
                        if gone {
                            if act(&mut b, ic::UNDO, tr!("Silme, kalsın", "Keep it"), TEXT) {
                                self.session.as_mut().map(|s| s.drop.remove(&c.path));
                            }
                            continue;
                        }
                        if act(&mut b, ic::DELETE, tr!("Sil", "Delete"), DIM) {
                            self.session.as_mut().map(|s| s.drop.insert(c.path.clone()));
                        }
                        if act(&mut b, ic::SHARE, tr!("Discord'da paylaş", "Share on Discord"), DIM) {
                            self.share_clip(&c.path, c.dur);
                        }
                        let fav = self.meta.fav(&c.path);
                        if act(&mut b, if fav { ic::STAR_ON } else { ic::STAR }, if fav { tr!("Favorilerden çıkar", "Remove from favorites") } else { tr!("Favorilere ekle", "Add to favorites") }, if fav { GOLD } else { DIM }) {
                            self.meta.edit(&c.path, |m| m.fav = !m.fav);
                        }
                        if resp.clicked() && self.dialog.is_none() {
                            new_scene(&ctx);
                            self.open_editor(c);
                        }
                        resp.on_hover_cursor(CursorIcon::PointingHand);
                    }
                });
            }
        });
    }
}
