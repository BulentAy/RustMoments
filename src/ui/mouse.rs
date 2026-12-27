//! Fare sayfası: SteelSeries faresinin DPI, polling hızı ve ışığı. Fareye servis yazar, burası ayarı değiştirir.
use super::app::App;
use super::editor::swatches;
use super::pages::scroll;
use super::theme::*;
use crate::config::Light;
use crate::mouse::{self, Info, DPI_LEVELS};
use egui::*;

/// 3200'e kadar 100'er, sonra 400'er DPI
const DPI_STEPS: f32 = 68.0;
fn step_to_dpi(k: f32) -> u32 {
    match k.round().clamp(0.0, DPI_STEPS) as u32 {
        k @ 0..=31 => 100 + k * 100,
        k => 3200 + (k - 31) * 400,
    }
}
fn dpi_to_step(d: u32) -> f32 {
    let d = d.clamp(mouse::DPI_MIN, mouse::DPI_MAX) as f32;
    if d <= 3200.0 { (d - 100.0) / 100.0 } else { 31.0 + (d - 3200.0) / 400.0 }
}

fn link(i: &Info) -> String {
    let how = if i.wireless { tr!("Kablosuz", "Wireless") } else { tr!("Kablolu", "Wired") };
    match i.battery {
        _ if !i.found => tr!("Fare bulunamadı; 2.4 GHz alıcıyı ya da kabloyu tak. Bluetooth'ta ayar yapılamaz", "Mouse not found. Plug in the 2.4 GHz receiver or the cable; settings do not work over Bluetooth").into(),
        None => trf!("{how} · fare kapalı ya da uyuyor", "{how} · the mouse is off or asleep"),
        Some((p, charging)) => trf!("{how} · pil %{p}{}", "{how} · battery {p}%{}", if charging { tr!(" · şarj oluyor", " · charging") } else { "" }),
    }
}

impl App {
    pub fn mouse_page(&mut self, ui: &mut Ui) {
        if self.mouse.is_none() {
            let c = self.ctx.clone();
            self.mouse = Some(mouse::watch(move || c.request_repaint()));
        }
        if let Some(i) = self.mouse.as_ref().and_then(|r| r.try_iter().last()) {
            self.mouse_info = Some(i);
        }
        let info = self.mouse_info.clone();
        page_title(ui, tr!("Fare", "Mouse"), tr!("SteelSeries Aerox 3 Wireless; SteelSeries GG açık olmadan da çalışır.", "SteelSeries Aerox 3 Wireless, without SteelSeries GG."));
        scroll(ui, |ui| {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    let on = info.as_ref().is_some_and(|i| i.battery.is_some());
                    ui.label(icon(ic::MOUSE, 18.0).color(if on { GREEN } else { DIM }));
                    ui.label(strong("Aerox 3 Wireless", 16.0));
                    ui.label(dim(info.as_ref().map_or(tr!("Aranıyor…", "Searching…").into(), link)));
                });
                let m = &self.cfg.mouse;
                let state = match &info {
                    _ if !m.on => tr!("Kapalıyken fareye hiçbir şey yazılmaz; önce aşağıdan ayarlayıp sonra açabilirsin", "Nothing is sent to the mouse while this is off; you can set things up below first").into(),
                    _ if !self.alive => tr!("Kayıt servisi kapalı; ayarlar servis açılınca gönderilir", "The recording service is off; settings are sent when it starts").into(),
                    Some(i) if i.gg => tr!("SteelSeries GG kapanınca gönderilecek", "Will be sent when SteelSeries GG closes").into(),
                    Some(i) if !i.done.error.is_empty() => trf!("Gönderilemedi, yeniden denenecek: {}", "Could not send, will try again: {}", i.done.error),
                    Some(i) if i.done.applied.as_ref() == Some(m) => tr!("Ayarlar farede", "The mouse has these settings").to_string(),
                    Some(i) if i.battery.is_none() => tr!("Fare açılınca gönderilecek", "Will be sent when the mouse turns on").into(),
                    _ => tr!("Gönderiliyor…", "Sending…").into(),
                };
                row(ui, tr!("Fareyi RustMoments ayarlasın", "Let RustMoments set up the mouse"), &state, |ui| toggle(ui, &mut self.cfg.mouse.on));
                if self.cfg.mouse.on && info.as_ref().is_some_and(|i| i.gg) {
                    ui.colored_label(ORANGE, tr!("SteelSeries GG açık ve fareye kendi ayarlarını yazıyor. Buradan yönetmek için saatin yanındaki simgesinden GG'yi kapat.", "SteelSeries GG is running and writes its own settings. To manage the mouse here, quit GG from its icon next to the clock."));
                }
            });
            let m = &mut self.cfg.mouse;
            card(ui, |ui| {
                ui.label(strong("DPI", 16.0));
                ui.label(dim(tr!("Tekerleğin arkasındaki DPI düğmesi bu kademeler arasında geçer. Farenin hafızasında kalır.", "The DPI button behind the wheel switches between these levels. They stay in the mouse's memory.")));
                let n = m.dpi.len();
                let mut del = None;
                for (i, d) in m.dpi.iter_mut().enumerate() {
                    row(ui, &trf!("{}. kademe", "Level {}", i + 1), "", |ui| {
                        if n > 1 && icon_button(ui, ic::CLOSE, tr!("Kaldır", "Remove"), true).clicked() {
                            del = Some(i);
                        }
                        amount(ui, d.to_string(), 60.0);
                        let mut v = dpi_to_step(*d);
                        if slider(ui, &mut v, 0.0..=DPI_STEPS, dpi_to_step(800), 300.0, ACCENT).changed() {
                            *d = step_to_dpi(v);
                        }
                    });
                }
                if let Some(i) = del {
                    m.dpi.remove(i);
                }
                if n < DPI_LEVELS && button(ui, ic::ADD, tr!("Kademe ekle", "Add level"), None, true).clicked() {
                    let last = m.dpi.last().copied().unwrap_or(400);
                    m.dpi.push((last * 2).min(mouse::DPI_MAX));
                }
            });
            card(ui, |ui| {
                row(ui, tr!("Polling hızı", "Polling rate"), tr!("Farenin saniyede kaç kez konum bildirdiği; yüksek olan pili daha çabuk bitirir. Değişince fare bir iki saniye durur", "How often the mouse reports its position; higher uses more battery. The mouse pauses for a second or two when this changes"), |ui| segmented(ui, &mut m.polling, &[(1000, "1000 Hz"), (500, "500 Hz"), (250, "250 Hz"), (125, "125 Hz")]));
            });
            card(ui, |ui| {
                ui.label(strong(tr!("Işık", "Lighting"), 16.0));
                row(ui, tr!("Görünüm", "Style"), if m.light == Light::Fixed { tr!("Bu renkleri fare hatırlamaz; açılınca en geç yarım dakikada yeniden gönderilir", "The mouse does not remember these colors; they are sent again within half a minute of turning it on") } else { "" }, |ui| segmented(ui, &mut m.light, &[(Light::Off, tr!("Kapalı", "Off")), (Light::Fixed, tr!("Sabit renk", "Solid color")), (Light::Rainbow, tr!("Gökkuşağı", "Rainbow"))]));
                reveal(ui, Id::new("fare-renk"), m.light == Light::Fixed, |ui| {
                    for (t, c) in tr!(["Üst", "Orta", "Alt"], ["Top", "Middle", "Bottom"]).iter().zip(&mut m.colors) {
                        ui.push_id(t, |ui| row(ui, t, "", |ui| swatches(ui, c)));
                    }
                    let first = m.colors[0];
                    if m.colors.iter().any(|c| *c != first) && button(ui, ic::COLOR, tr!("Hepsini üstteki renk yap", "Use the top color for all"), None, true).clicked() {
                        m.colors = [first; 3];
                    }
                });
                ui.separator();
                row(ui, tr!("Tıklayınca parla", "Flash on click"), tr!("Her tıklamada ışık kısa süre bu renge döner", "The light briefly turns this color on every click"), |ui| toggle(ui, &mut m.react));
                reveal(ui, Id::new("fare-tepki"), m.react, |ui| {
                    row(ui, tr!("Parlama rengi", "Flash color"), "", |ui| swatches(ui, &mut m.react_color));
                });
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpi_steps() {
        let v: Vec<u32> = (0..=DPI_STEPS as u32).map(|k| step_to_dpi(k as f32)).collect();
        assert_eq!((v[0], v[7], v[31], v[32], v[68]), (100, 800, 3200, 3600, 18000));
        assert!(v.iter().enumerate().all(|(k, &d)| dpi_to_step(d) == k as f32 && d % 100 == 0));
    }
}
