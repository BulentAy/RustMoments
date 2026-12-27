//! Metin katmanlarını bitmap'e çizer. Önizleme ve dışa aktarma aynı kodu kullanır,
//! bu yüzden ekranda görülen ile çıkan video birebir aynıdır.
use super::image::{wic, Image};
use crate::util::{wide, Ctx, Res};
use windows::core::{w, HSTRING};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;
use windows_numerics::Vector2;

pub const FONTS: &[&str] = &["Segoe UI", "Impact", "Bahnschrift", "Comic Sans MS", "Consolas"];

/// Türkçede i büyüyünce İ olur
pub fn upper(t: &str) -> String {
    if tr!(true, false) { t.replace('i', "İ").to_uppercase() } else { t.to_uppercase() }
}

/// `px`: harf yüksekliği (piksel), `wrap`: bundan geniş yazı alt satıra geçer. Sonuç ön çarpımlı BGRA'dır.
pub fn raster(text: &str, font: &str, px: f32, rgb: [u8; 3], outline: bool, boxed: bool, wrap: f32) -> Res<Image> {
    unsafe {
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ctx("DirectWrite")?;
        let weight = if font == "Impact" { DWRITE_FONT_WEIGHT_NORMAL } else { DWRITE_FONT_WEIGHT_BOLD };
        let tf = dw.CreateTextFormat(&HSTRING::from(font), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px.max(4.0), w!("tr-TR")).ctx(tr!("yazı tipi", "font"))?;
        let mut t = wide(text);
        t.pop();
        let l = dw.CreateTextLayout(&t, &tf, wrap.clamp(16.0, 8192.0), 8192.0).ctx(tr!("metin", "text"))?;
        let mut m = DWRITE_TEXT_METRICS::default();
        l.GetMetrics(&mut m).ctx(tr!("metin", "text"))?;
        l.SetMaxWidth(m.widthIncludingTrailingWhitespace.ceil() + 1.0).ctx(tr!("metin", "text"))?;
        l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER).ctx(tr!("metin", "text"))?;
        let o = if outline { (px / 16.0).max(1.0) } else { 0.0 };
        let pad = (if boxed { px * 0.28 } else { 0.0 } + o * 1.5 + 1.0).ceil();
        let w = ((m.widthIncludingTrailingWhitespace.ceil() + 1.0 + pad * 2.0) as u32).clamp(1, 8192);
        let h = ((m.height.ceil() + pad * 2.0) as u32).clamp(1, 8192);

        let bmp = wic()?.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnDemand).ctx(tr!("metin", "text"))?;
        let f: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ctx("Direct2D")?;
        let rt = f
            .CreateWicBitmapRenderTarget(
                &bmp,
                &D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                },
            )
            .ctx("Direct2D")?;
        let col = |c: [u8; 3], a: f32| D2D1_COLOR_F { r: c[0] as f32 / 255.0, g: c[1] as f32 / 255.0, b: c[2] as f32 / 255.0, a };
        let fg = rt.CreateSolidColorBrush(&col(rgb, 1.0), None).ctx("Direct2D")?;
        let dark = rt.CreateSolidColorBrush(&col([0, 0, 0], if boxed { 0.65 } else { 1.0 }), None).ctx("Direct2D")?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        rt.BeginDraw();
        rt.Clear(Some(&D2D1_COLOR_F::default()));
        if boxed {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 }, radiusX: px * 0.18, radiusY: px * 0.18 },
                &dark,
            );
        }
        if outline {
            let black = rt.CreateSolidColorBrush(&col([0, 0, 0], 1.0), None).ctx("Direct2D")?;
            for i in 0..16 {
                let a = i as f32 / 16.0 * std::f32::consts::TAU;
                rt.DrawTextLayout(Vector2 { X: pad + a.cos() * o, Y: pad + a.sin() * o }, &l, &black, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
        }
        rt.DrawTextLayout(Vector2 { X: pad, Y: pad }, &l, &fg, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        rt.EndDraw(None, None).ctx("Direct2D")?;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        bmp.CopyPixels(std::ptr::null(), w * 4, &mut bgra).ctx(tr!("metin", "text"))?;
        Ok(Image { w, h, bgra })
    }
}
