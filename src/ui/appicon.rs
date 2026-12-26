//! Uygulamaların kendi simgeleri; .exe dosyasından arka planda okunur.
use super::theme::*;
use egui::*;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use windows::core::HSTRING;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{ExtractIconExW, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY};

const PX: i32 = 48;

#[derive(Default)]
pub struct AppIcons {
    /// `None`: okunuyor ya da simgesi yok
    map: HashMap<String, Option<TextureHandle>>,
    worker: Option<(Sender<String>, Receiver<(String, ColorImage)>)>,
}

fn load(exe: &str) -> Option<ColorImage> {
    unsafe {
        let path = HSTRING::from(exe);
        // Kendi simgesi olmayana Windows'un boş pencere simgesi gösterilmesin
        if ExtractIconExW(&path, -1, None, None, 0) == 0 {
            return None;
        }
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(&path, None).ok()?;
        let b = f.GetImage(SIZE { cx: PX, cy: PX }, SIIGBF_ICONONLY).ok()?;
        let mut i = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: PX, biHeight: -PX, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let mut px = vec![0u8; (PX * PX * 4) as usize];
        let dc = GetDC(None);
        let n = GetDIBits(dc, b, 0, PX as u32, Some(px.as_mut_ptr() as _), &mut i, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        let _ = DeleteObject(b.into());
        if n != PX {
            return None;
        }
        // Eski simgelerde saydamlık bilgisi bulunmaz
        let solid = px.chunks_exact(4).all(|p| p[3] == 0);
        let c = px.chunks_exact(4).map(|p| Color32::from_rgba_premultiplied(p[2], p[1], p[0], if solid { 255 } else { p[3] })).collect();
        Some(ColorImage::new([PX as usize; 2], c))
    }
}

impl AppIcons {
    fn get(&mut self, ctx: &Context, exe: &str) -> Option<&TextureHandle> {
        let (tx, rx) = self.worker.get_or_insert_with(|| {
            let (tx, jobs) = channel::<String>();
            let (out, rx) = channel();
            let c = ctx.clone();
            std::thread::spawn(move || {
                let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
                for e in jobs {
                    if let Some(i) = load(&e) {
                        if out.send((e, i)).is_err() {
                            break;
                        }
                        c.request_repaint();
                    }
                }
            });
            (tx, rx)
        });
        for (e, i) in rx.try_iter() {
            self.map.insert(e, Some(ctx.load_texture("simge", i, TextureOptions::LINEAR)));
        }
        if !self.map.contains_key(exe) {
            self.map.insert(exe.into(), None);
            let _ = tx.send(exe.into());
        }
        self.map.get(exe)?.as_ref()
    }

    /// Solunda uygulamanın simgesi olan ayar satırı
    pub fn row<R>(&mut self, ui: &mut Ui, exe: &str, title: &str, desc: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(36.0, 38.0), Sense::hover());
            let box_ = Rect::from_center_size(r.center(), vec2(32.0, 32.0));
            match self.get(ui.ctx(), exe) {
                Some(t) => {
                    ui.painter().image(t.id(), box_, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                }
                None => {
                    ui.painter().rect_filled(box_, 8, INPUT);
                    ui.painter().text(box_.center(), Align2::CENTER_CENTER, ic::GAME, FontId::new(16.0, icons()), DIM);
                }
            }
            row(ui, title, desc, add)
        })
        .inner
    }
}
