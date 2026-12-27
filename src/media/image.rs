//! WIC ile JPEG okuma/yazma ve klip küçük resimleri.
use super::decode::VideoReader;
use crate::engine::gpu::{fit, Converter, Gpu};
use crate::util::{cache_dir, Ctx, Res};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use windows::core::HSTRING;
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, RECT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

#[derive(Clone, Default)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
}

pub fn wic() -> Res<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ctx("WIC") }
}

/// Uzantıya göre PNG ya da JPEG yazar.
pub fn save_image(p: &Path, i: &Image) -> Res<()> {
    unsafe {
        let f = wic()?;
        let s = f.CreateStream().ctx("WIC")?;
        s.InitializeFromFilename(&HSTRING::from(p), GENERIC_WRITE.0).ctx("WIC")?;
        let e = f.CreateEncoder(if p.extension().is_some_and(|e| e == "png") { &GUID_ContainerFormatPng } else { &GUID_ContainerFormatJpeg }, std::ptr::null()).ctx("WIC")?;
        e.Initialize(&s, WICBitmapEncoderNoCache).ctx("WIC")?;
        let mut fr = None;
        e.CreateNewFrame(&mut fr, std::ptr::null_mut()).ctx("WIC")?;
        let fr = fr.unwrap();
        fr.Initialize(None).ctx("WIC")?;
        fr.SetSize(i.w, i.h).ctx("WIC")?;
        let mut pf = GUID_WICPixelFormat24bppBGR;
        fr.SetPixelFormat(&mut pf).ctx("WIC")?;
        let rgb: Vec<u8> = i.bgra.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        fr.WritePixels(i.h, i.w * 3, &rgb).ctx("WIC")?;
        fr.Commit().ctx("WIC")?;
        e.Commit().ctx("WIC")
    }
}

pub fn load(p: &Path) -> Res<Image> {
    unsafe {
        let f = wic()?;
        let d = f.CreateDecoderFromFilename(&HSTRING::from(p), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ctx(tr!("resim", "picture"))?;
        let fr = d.GetFrame(0).ctx(tr!("resim", "picture"))?;
        let c = f.CreateFormatConverter().ctx(tr!("resim", "picture"))?;
        c.Initialize(&fr, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ctx(tr!("resim", "picture"))?;
        let (mut w, mut h) = (0, 0);
        c.GetSize(&mut w, &mut h).ctx(tr!("resim", "picture"))?;
        let mut bgra = vec![0; (w * h * 4) as usize];
        c.CopyPixels(std::ptr::null(), w * 4, &mut bgra).ctx(tr!("resim", "picture"))?;
        Ok(Image { w, h, bgra })
    }
}

/// Resmi ön çarpımlı BGRA olarak okur. `size` yoksa uzun kenar 2048 pikseli geçmez.
pub fn load_scaled(p: &Path, size: Option<(u32, u32)>) -> Res<Image> {
    unsafe {
        let f = wic()?;
        let d = f.CreateDecoderFromFilename(&HSTRING::from(p), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ctx(tr!("resim açılamadı", "could not open the picture"))?;
        let c = f.CreateFormatConverter().ctx(tr!("resim", "picture"))?;
        c.Initialize(&d.GetFrame(0).ctx(tr!("resim", "picture"))?, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ctx(tr!("resim", "picture"))?;
        let (mut w, mut h) = (0, 0);
        c.GetSize(&mut w, &mut h).ctx(tr!("resim", "picture"))?;
        let k = (2048.0 / w.max(h).max(1) as f64).min(1.0);
        let (w, h) = size.unwrap_or((((w as f64 * k) as u32).max(1), ((h as f64 * k) as u32).max(1)));
        let s = f.CreateBitmapScaler().ctx(tr!("resim", "picture"))?;
        s.Initialize(&c, w, h, WICBitmapInterpolationModeFant).ctx(tr!("resim", "picture"))?;
        let mut bgra = vec![0; w as usize * h as usize * 4];
        s.CopyPixels(std::ptr::null(), w * 4, &mut bgra).ctx(tr!("resim", "picture"))?;
        Ok(Image { w, h, bgra })
    }
}

/// Videodan `at` saniyesindeki (en yakın anahtar) kareyi verilen boyutta alır.
pub struct Grabber {
    gpu: Gpu,
    rd: VideoReader,
    conv: Option<Converter>,
    rt: ID3D11Texture2D,
    size: (u32, u32),
}

impl Grabber {
    pub fn new(gpu: &Gpu, p: &Path, size: (u32, u32)) -> Res<Self> {
        let rt = gpu.texture(size.0, size.1, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET)?;
        Ok(Self { gpu: gpu.clone(), rd: VideoReader::open(gpu, p)?, conv: None, rt, size })
    }
    pub fn grab(&mut self, at: f64) -> Res<Image> {
        self.rd.seek(at)?;
        let f = self.rd.next()?.ok_or(tr!("kare okunamadı", "could not read the frame"))?;
        self.convert(f)
    }
    /// Tam olarak `t` anında görünen kare
    pub fn grab_exact(&mut self, t: f64, half: f64) -> Res<Image> {
        self.rd.seek(t)?;
        let mut f = self.rd.next()?.ok_or(tr!("kare okunamadı", "could not read the frame"))?;
        while f.pts < t - half {
            match self.rd.next()? {
                Some(n) => f = n,
                None => break,
            }
        }
        self.convert(f)
    }
    fn convert(&mut self, f: super::decode::Frame) -> Res<Image> {
        let ins = f.tex_size();
        if self.conv.as_ref().is_none_or(|c| c.in_size != ins) {
            self.conv = Some(Converter::new(&self.gpu, ins, DXGI_FORMAT_NV12, self.size, DXGI_FORMAT_B8G8R8A8_UNORM)?);
        }
        let (w, h) = (self.rd.info.width, self.rd.info.height);
        self.conv.as_mut().unwrap().blt(&f.tex, f.sub, &self.rt, 0, self.rd.area(RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }), fit((w, h), self.size))?;
        let (w, h, bgra) = self.gpu.read_bgra(&self.rt)?;
        Ok(Image { w, h, bgra })
    }
}

/// `at`: kesilen klipte resmin alındığı an
pub fn thumb_path(p: &Path, at: Option<f64>) -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    p.to_string_lossy().to_lowercase().hash(&mut h);
    if let Ok(m) = std::fs::metadata(p) {
        m.len().hash(&mut h);
    }
    if let Some(t) = at {
        ((t * 10.0) as u64).hash(&mut h);
    }
    let d = cache_dir().join("thumbs");
    let _ = std::fs::create_dir_all(&d);
    d.join(format!("{:016x}.jpg", h.finish()))
}

const THUMB: (u32, u32) = (640, 360);

/// Önbellekten ya da videodan küçük resim.
pub fn thumbnail(gpu: &Gpu, p: &Path, dur: f64, at: Option<f64>) -> Res<Image> {
    let t = thumb_path(p, at);
    // Önceki sürümlerin daha küçük resimleri yenilenir
    if let Some(i) = load(&t).ok().filter(|i| i.w >= THUMB.0) {
        return Ok(i);
    }
    let i = Grabber::new(gpu, p, THUMB)?.grab(at.unwrap_or(dur * 0.5))?;
    let _ = save_image(&t, &i);
    Ok(i)
}
