//! Düzenleme modeli ve GPU üzerinde dışa aktarma.
use super::decode::VideoReader;
use super::mp4::{Info, Kind, Muxer, TrackDesc};
use super::image::{load_scaled, Image};
use super::sfx::{Mixer, Sound};
use super::text;
use super::voice::{Track, Voice};
use crate::config::Codec;
use crate::discord::Progress;
use crate::engine::aac::{Aac, FRAME, FRAME_100NS};
use crate::engine::encoder::{EncoderCfg, VideoEncoder};
use crate::engine::gpu::{Converter, Gpu};
use crate::engine::recorder::MIX;
use crate::util::{log, Ctx, Res};
use std::path::Path;
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Aspect {
    Original,
    Wide,
    Vertical,
    Portrait,
    Square,
}
impl Aspect {
    pub const ALL: [Aspect; 5] = [Aspect::Original, Aspect::Wide, Aspect::Vertical, Aspect::Portrait, Aspect::Square];
    pub fn label(self) -> &'static str {
        match self {
            Aspect::Original => tr!("Orijinal", "Original"),
            Aspect::Wide => "16:9",
            Aspect::Vertical => "9:16",
            Aspect::Portrait => "4:5",
            Aspect::Square => "1:1",
        }
    }
    fn ratio(self) -> Option<f64> {
        match self {
            Aspect::Original => None,
            Aspect::Wide => Some(16.0 / 9.0),
            Aspect::Vertical => Some(9.0 / 16.0),
            Aspect::Portrait => Some(0.8),
            Aspect::Square => Some(1.0),
        }
    }
}

#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct TextItem {
    pub text: String,
    pub font: usize,
    /// Merkez, kırpılmış karenin 0..1 koordinatında
    pub x: f32,
    pub y: f32,
    /// Harf yüksekliği / kare yüksekliği
    pub size: f32,
    pub color: [u8; 3],
    pub outline: bool,
    pub boxed: bool,
    /// Büyük harfle yazılır (meme yazısı)
    #[serde(default)]
    pub caps: bool,
    /// Kaynak zamanı (sn)
    pub start: f64,
    pub end: f64,
}

impl TextItem {
    pub fn shown(&self) -> std::borrow::Cow<'_, str> {
        if self.caps { text::upper(&self.text).into() } else { (&self.text).into() }
    }

    /// `w` x `h` karesine basılacak görüntüsü. Sığmayan yazı küçülür; meme yazısı karenin yarısını geçmez.
    pub fn image(&self, w: f32, h: f32) -> Res<Image> {
        let most = h * if self.caps { 0.5 } else { 0.98 };
        let mut px = (self.size * h).max(4.0);
        loop {
            let i = text::raster(&self.shown(), text::FONTS[self.font.min(text::FONTS.len() - 1)], px, self.color, self.outline, self.boxed, w * 0.94)?;
            if i.h as f32 <= most || px < 8.0 {
                return Ok(i);
            }
            px *= 0.88;
        }
    }

    /// `w` x `h` boyutundaki (kareye oranla) yazının merkezi; sığıyorsa kareden taşmaz
    pub fn center(&self, w: f32, h: f32) -> (f32, f32) {
        let fit = |v: f32, s: f32| if s <= 1.0 { v.clamp(s / 2.0, 1.0 - s / 2.0) } else { v };
        (fit(self.x, w), fit(self.y, h))
    }
}

/// Videonun bir yerini örten resim ya da düz renk kutu
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Cover {
    /// `None`: düz renk
    pub image: Option<String>,
    pub color: [u8; 3],
    /// Merkez ve boyut, kaynak karenin 0..1 koordinatında. Tuval boyutu değişse de aynı yeri örter.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Kaynak zamanı (sn)
    pub start: f64,
    pub end: f64,
}

impl Cover {
    const MIN: f32 = 0.015;

    /// Görünür aralık; klibin başına ya da sonuna dayanan örtü tek kare bile açık bırakmaz
    pub fn span(&self, dur: f64) -> (f64, f64) {
        (if self.start <= 0.05 { f64::NEG_INFINITY } else { self.start }, if self.end >= dur - 0.05 { f64::INFINITY } else { self.end })
    }

    pub fn moved(&mut self, dx: f32, dy: f32) {
        let fit = |v: f32, s: f32| if s <= 1.0 { v.clamp(s / 2.0, 1.0 - s / 2.0) } else { v.clamp(0.0, 1.0) };
        (self.x, self.y) = (fit(self.x + dx, self.w), fit(self.y + dy, self.h));
    }

    /// (sx, sy) tutamağını (mx, my) noktasına çeker; karşı kenar yerinde kalır.
    pub fn resize(&mut self, sx: i8, sy: i8, mx: f32, my: f32) {
        let side = |c: f32, len: f32, s: i8, m: f32| match s {
            0 => len,
            1 => (m.clamp(0.0, 1.0) - (c - len / 2.0)).max(Self::MIN),
            _ => (c + len / 2.0 - m.clamp(0.0, 1.0)).max(Self::MIN),
        };
        let (mut w, mut h) = (side(self.x, self.w, sx, mx), side(self.y, self.h, sy, my));
        // Resim köşesinden çekilince oranı korunur
        if self.image.is_some() && sx != 0 && sy != 0 {
            let k = (w / self.w).max(h / self.h);
            (w, h) = (self.w * k, self.h * k);
        }
        self.x += (w - self.w) / 2.0 * sx as f32;
        self.y += (h - self.h) / 2.0 * sy as f32;
        (self.w, self.h) = (w, h);
    }

    fn pixels(&self, size: Option<(u32, u32)>) -> Res<Image> {
        match &self.image {
            Some(p) => load_scaled(Path::new(p), size).map_err(|e| trf!("Klibe eklenen resim açılamadı, silip yeniden ekle ({e})", "Could not open a picture added to the clip; delete it and add it again ({e})")),
            None => {
                let (w, h) = size.unwrap_or((1, 1));
                Ok(Image { w, h, bgra: [self.color[2], self.color[1], self.color[0], 255].repeat(w as usize * h as usize) })
            }
        }
    }

    /// `size` boyutundaki kaynak karede kapladığı yer; kenarlar dışa yuvarlanır
    fn area(&self, size: (f32, f32)) -> [f32; 4] {
        [((self.x - self.w / 2.0) * size.0).floor(), ((self.y - self.h / 2.0) * size.1).floor(), ((self.x + self.w / 2.0) * size.0).ceil(), ((self.y + self.h / 2.0) * size.1).ceil()]
    }

    /// Tek bir kareye basar (kareyi resim olarak kaydetme)
    pub fn stamp(&self, f: &mut Image) -> Res<()> {
        let [l, t, r, b] = self.area((f.w as f32, f.h as f32)).map(|v| v as i64);
        let i = self.pixels(Some(((r - l).max(1) as u32, (b - t).max(1) as u32)))?;
        for y in t.max(0)..b.min(f.h as i64) {
            for x in l.max(0)..r.min(f.w as i64) {
                let s = ((y - t) as usize * i.w as usize + (x - l) as usize) * 4;
                let d = (y as usize * f.w as usize + x as usize) * 4;
                let a = 255 - i.bgra[s + 3] as u32;
                for k in 0..3 {
                    f.bgra[d + k] = (i.bgra[s + k] as u32 + f.bgra[d + k] as u32 * a / 255).min(255) as u8;
                }
            }
        }
        Ok(())
    }
}

/// Kaydedilen videoda ses efektlerinin kanalı
pub const EFFECTS: &str = "Efekt";

#[derive(Clone, PartialEq, Debug)]
pub struct AudioTrack {
    /// Dosyadaki ses kanalı sırası
    pub index: usize,
    pub name: String,
    pub volume: f32,
    pub muted: bool,
    pub voice: Voice,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Edit {
    /// Korunan kaynak aralıkları (sıralı, çakışmasız)
    pub segments: Vec<(f64, f64)>,
    pub audio: Vec<AudioTrack>,
    pub texts: Vec<TextItem>,
    pub covers: Vec<Cover>,
    pub sounds: Vec<Sound>,
    pub aspect: Aspect,
    /// Kırpma penceresinin yatay/dikey konumu 0..1
    pub crop_pos: f32,
    /// Kırpmadan 16:9'a uzat
    pub stretch: bool,
}

impl Edit {
    pub fn new(i: &Info) -> Self {
        // İlk kanal karışımsa düzenlemede tek tek kanalları kullan
        let mixed = i.audio.len() > 1 && i.audio[0] == MIX;
        let all = i.separate();
        let audio = i
            .audio
            .iter()
            .enumerate()
            .filter(|(n, _)| if mixed { *n > 0 } else { all || *n == 0 })
            .map(|(index, name)| AudioTrack { index, name: if name.is_empty() || name.contains("Handler") { "Ses".into() } else { name.clone() }, volume: 1.0, muted: false, voice: Voice::Normal })
            .collect();
        Self { segments: vec![(0.0, i.duration)], audio, texts: vec![], covers: vec![], sounds: vec![], aspect: Aspect::Original, crop_pos: 0.5, stretch: false }
    }

    /// Kareye basılacak resim, kutu ya da metin var
    pub(super) fn layered(&self) -> bool {
        !self.covers.is_empty() || self.texts.iter().any(|t| !t.text.trim().is_empty())
    }

    pub fn duration(&self) -> f64 {
        self.segments.iter().map(|s| s.1 - s.0).sum()
    }

    /// Zaman çizelgesindeki öğenin aralığı: önce metinler, ardından resim ve kutular, sonra ses efektleri
    pub fn span(&mut self, i: usize) -> (&mut f64, &mut f64) {
        let n = self.texts.len();
        if i < n {
            let t = &mut self.texts[i];
            (&mut t.start, &mut t.end)
        } else {
            let k = i - n;
            match k.checked_sub(self.covers.len()) {
                None => {
                    let c = &mut self.covers[k];
                    (&mut c.start, &mut c.end)
                }
                Some(s) => {
                    let s = &mut self.sounds[s];
                    (&mut s.start, &mut s.end)
                }
            }
        }
    }

    pub fn split(&mut self, t: f64) -> bool {
        match self.segments.iter().position(|s| t > s.0 + 0.1 && t < s.1 - 0.1) {
            Some(i) => {
                let e = self.segments[i].1;
                self.segments[i].1 = t;
                self.segments.insert(i + 1, (t, e));
                true
            }
            None => false,
        }
    }

    /// Kaynak piksellerinde kırpma alanı
    pub fn crop(&self, w: u32, h: u32) -> RECT {
        let full = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        let Some(r) = self.aspect.ratio() else { return full };
        let (fw, fh) = (w as f64, h as f64);
        let p = self.crop_pos.clamp(0.0, 1.0) as f64;
        if fw / fh > r {
            let cw = (fh * r / 2.0).round() * 2.0;
            let x = ((fw - cw) * p / 2.0).round() * 2.0;
            RECT { left: x as i32, right: (x + cw) as i32, ..full }
        } else {
            let ch = (fw / r / 2.0).round() * 2.0;
            let y = ((fh - ch) * p / 2.0).round() * 2.0;
            RECT { top: y as i32, bottom: (y + ch) as i32, ..full }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Opts {
    /// 0 = kaynak
    pub height: u32,
    /// Kare hızı üst sınırı (0 = kaynak)
    pub fps: u32,
    pub bitrate: u32,
    pub codec: Codec,
    /// Bayt cinsinden kesin üst sınır (Discord)
    pub limit: Option<u64>,
    /// Karışımın yanında Ses, Sohbet, Mikrofon ayrı kanallar olarak da yazılsın
    pub stems: bool,
}

struct Plan {
    out: (u32, u32),
    fps: u32,
    bitrate: u32,
    audio_bitrate: u32,
}

fn plan(e: &Edit, i: &Info, o: &Opts) -> Plan {
    let c = e.crop(i.width, i.height);
    let (cw, ch) = ((c.right - c.left) as f64, (c.bottom - c.top) as f64);
    let cw = if e.stretch { crate::engine::screen::wide_width(ch) } else { cw };
    let src_fps = (i.fps.round() as u32).clamp(1, 240);
    let mut fps = if o.fps > 0 { src_fps.min(o.fps) } else { src_fps };
    let size = |h: f64| {
        // Dikey videoda "1080p" kısa kenarı ifade eder
        let s = (h / ch.min(cw)).min(1.0).min(4096.0 / cw).min(2304.0 / ch.min(cw));
        let even = |v: f64| ((v * s / 2.0).round() as u32 * 2).max(128);
        (even(cw), even(ch))
    };
    let mut h = if o.height > 0 { o.height as f64 } else { ch.min(cw) };
    let mut bitrate = o.bitrate;
    let mut audio_bitrate = 160_000;
    if let Some(l) = o.limit {
        let bps = l as f64 * 8.0 * 0.94 / e.duration().max(0.5);
        audio_bitrate = if bps < 1_500_000.0 { 96_000 } else { 128_000 };
        let v = (bps - audio_bitrate as f64 - 12_000.0).max(120_000.0);
        bitrate = (v.min(20_000_000.0)) as u32;
        // Piksel başına yeterli bit kalmıyorsa çözünürlüğü, sonra kare hızını düşür
        let bpp = |h: f64, f: u32| {
            let s = size(h);
            bitrate as f64 / (s.0 as f64 * s.1 as f64 * f as f64)
        };
        for lower in [1440.0, 1080.0, 720.0, 540.0, 480.0, 360.0] {
            if bpp(h, fps) >= 0.045 {
                break;
            }
            if h > lower {
                h = lower;
            }
            if lower <= 720.0 && fps > 30 && bpp(h, fps) < 0.045 {
                fps = 30;
            }
        }
    }
    Plan { out: size(h), fps, bitrate, audio_bitrate }
}

/// Resim, kutu ve metin katmanlarını D2D ile kareye basar.
pub(super) struct Overlay {
    dc: ID2D1DeviceContext,
    items: Vec<(ID2D1Bitmap, D2D_RECT_F, f64, f64)>,
    pub(super) target: ID3D11Texture2D,
}

impl Overlay {
    pub(super) fn new(gpu: &Gpu, e: &Edit, info: &Info, out: (u32, u32)) -> Res<Self> {
        unsafe {
            let f: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None).ctx("Direct2D")?;
            let d: IDXGIDevice = gpu.dev.cast().ctx("Direct2D")?;
            let dc = f.CreateDevice(&d).and_then(|d| d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)).ctx("Direct2D")?;
            let target = gpu.texture(out.0, out.1, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE)?;
            let s: IDXGISurface = target.cast().ctx("Direct2D")?;
            let bp = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let tb = dc.CreateBitmapFromDxgiSurface(&s, Some(&bp)).ctx("Direct2D")?;
            dc.SetTarget(&tb);
            let mut items = vec![];
            let bitmap = |i: &Image| {
                let p = D2D1_BITMAP_PROPERTIES { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0 };
                let rt: ID2D1RenderTarget = dc.cast().ctx("Direct2D")?;
                rt.CreateBitmap(D2D_SIZE_U { width: i.w, height: i.h }, Some(i.bgra.as_ptr() as _), i.w * 4, &p).ctx("Direct2D")
            };
            // Yazılar örtülerin üstünde kalır
            let c = e.crop(info.width, info.height);
            let (kx, ky) = (out.0 as f32 / (c.right - c.left) as f32, out.1 as f32 / (c.bottom - c.top) as f32);
            for v in &e.covers {
                let [l, t, r, b] = v.area((info.width as f32, info.height as f32));
                let r = D2D_RECT_F { left: ((l - c.left as f32) * kx).floor(), top: ((t - c.top as f32) * ky).floor(), right: ((r - c.left as f32) * kx).ceil(), bottom: ((b - c.top as f32) * ky).ceil() };
                let s = v.span(info.duration);
                items.push((bitmap(&v.pixels(None)?)?, r, s.0, s.1));
            }
            for t in e.texts.iter().filter(|t| !t.text.trim().is_empty()) {
                let i = t.image(out.0 as f32, out.1 as f32)?;
                let b = bitmap(&i)?;
                let c = t.center(i.w as f32 / out.0 as f32, i.h as f32 / out.1 as f32);
                let (x, y) = ((c.0 * out.0 as f32 - i.w as f32 / 2.0).round(), (c.1 * out.1 as f32 - i.h as f32 / 2.0).round());
                items.push((b, D2D_RECT_F { left: x, top: y, right: x + i.w as f32, bottom: y + i.h as f32 }, t.start, t.end));
            }
            Ok(Self { dc, items, target })
        }
    }

    pub(super) fn draw(&self, src_t: f64) -> Res<()> {
        unsafe {
            let rt: ID2D1RenderTarget = self.dc.cast().ctx("Direct2D")?;
            rt.BeginDraw();
            for (b, r, _, _) in self.items.iter().filter(|i| src_t >= i.2 && src_t < i.3) {
                rt.DrawBitmap(b, Some(r), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            }
            rt.EndDraw(None, None).ctx("Direct2D")
        }
    }
}

struct AudioOut<'a> {
    readers: Vec<Track>,
    sounds: Option<Mixer>,
    enc: Aac,
    acc: Vec<f32>,
    /// Çıkıştaki toplam örnek
    n: i64,
    pos: i64,
    segs: &'a [(f64, f64)],
    seg: usize,
}

impl AudioOut<'_> {
    /// Çıkış zaman çizelgesini `until` saniyeye dek üretir.
    fn pump(&mut self, until: f64, out: &mut dyn FnMut(&mut [u8], i64) -> Res<()>) -> Res<()> {
        let target = (until * 48000.0) as i64;
        while self.n < target && self.seg < self.segs.len() {
            let (s, e) = self.segs[self.seg];
            let (s, e) = ((s * 48000.0).round() as i64, (e * 48000.0).round() as i64);
            if self.pos == 0 {
                for r in &mut self.readers {
                    r.seek(s as f64 / 48000.0)?;
                }
            }
            let k = (e - s - self.pos).min(1024).max(0) as usize;
            if k > 0 {
                let at = self.acc.len();
                self.acc.resize(at + k * 2, 0.0);
                for r in &mut self.readers {
                    r.mix(s + self.pos, &mut self.acc[at..])?;
                }
                // Kesme noktalarında tıkırtı olmasın: 3 ms geçiş
                for i in 0..k {
                    let p = self.pos + i as i64;
                    let g = ((p.min(e - s - 1 - p)) as f32 / 144.0).min(1.0);
                    if g < 1.0 {
                        self.acc[at + i * 2] *= g;
                        self.acc[at + i * 2 + 1] *= g;
                    }
                }
                // Efektler kesimlerin üstünden kesintisiz sürer
                if let Some(m) = &mut self.sounds {
                    m.mix(&mut self.acc[at..]);
                }
                self.pos += k as i64;
                self.n += k as i64;
            }
            if self.pos >= e - s {
                self.seg += 1;
                self.pos = 0;
            }
            while self.acc.len() >= FRAME * 2 {
                let t = (self.n - self.acc.len() as i64 / 2) * 10_000_000 / 48000;
                self.enc.encode(&self.acc[..FRAME * 2], t, out)?;
                self.acc.drain(..FRAME * 2);
            }
        }
        Ok(())
    }
}

/// `src` dosyasını düzenlemelerle birlikte `dst`ye yazar. Sınır verilmişse dosya boyutu garanti edilir.
pub fn export(src: &Path, dst: &Path, e: &Edit, o: &Opts, pr: &Progress) -> Res<()> {
    let mut o = *o;
    let info = super::mp4::probe(src)?;
    if e.duration() < 0.05 {
        return Err(tr!("Zaman çizelgesi boş", "The timeline is empty").into());
    }
    let limit = o.limit;
    for _ in 0..4 {
        let p = plan(e, &info, &o);
        log(&format!("dışa aktarma {:?} @{} {} kbps", p.out, p.fps, p.bitrate / 1000));
        run(src, dst, e, &info, &p, &o, pr)?;
        let size = std::fs::metadata(dst).ctx(tr!("çıktı", "output"))?.len();
        match limit {
            Some(l) if size > l => {
                log(&format!("{size} > {l}, daha düşük bitrate ile yeniden"));
                o.limit = Some((o.limit.unwrap() as f64 * (l as f64 / size as f64) * 0.95) as u64);
            }
            _ => return Ok(()),
        }
    }
    let _ = std::fs::remove_file(dst);
    Err(tr!("Klip seçilen boyut sınırına sığmıyor; kısaltmayı deneyin", "The clip does not fit in the chosen size limit; try making it shorter").into())
}

fn run(src: &Path, dst: &Path, e: &Edit, info: &Info, p: &Plan, o: &Opts, pr: &Progress) -> Res<()> {
    let codec = o.codec;
    let gpu = Gpu::new(None)?;
    let mut rd = VideoReader::open(&gpu, src)?;
    let mut enc = VideoEncoder::new(&gpu, &EncoderCfg { codec, width: p.out.0, height: p.out.1, fps: p.fps, bitrate: p.bitrate, offline: true })?;
    let ov = if e.layered() { Some(Overlay::new(&gpu, e, info, p.out)?) } else { None };

    let on: Vec<_> = e.audio.iter().filter(|a| !a.muted && a.volume > 0.001).collect();
    // Oynatıcıların çaldığı ilk kanal karışım; istenirse ardından tek tek kanallar
    let mut groups: Vec<(&str, Vec<_>, bool)> = vec![];
    let sounds = !Mixer::new(&e.sounds, &e.segments, &e.segments)?.is_empty();
    if on.len() > 1 && o.stems {
        groups.push((MIX, on.clone(), sounds));
        groups.extend(on.iter().map(|a| (a.name.as_str(), vec![*a], false)));
        if sounds {
            groups.push((EFFECTS, vec![], true));
        }
    } else if sounds || !on.is_empty() {
        // Adı korunur: kopyanın ses ayarı kanalı adıyla bulur
        let name = on.first().filter(|_| o.stems).map_or("Ses", |a| a.name.as_str());
        groups.push((name, on, sounds));
    }
    let mut audio = vec![];
    for (_, g, fx) in &groups {
        let readers = g.iter().map(|a| Track::open(src, a.index, a.volume, a.voice)).collect::<Res<Vec<_>>>()?;
        let sounds = if *fx { Some(Mixer::new(&e.sounds, &e.segments, &e.segments)?) } else { None };
        audio.push(AudioOut { readers, sounds, enc: Aac::new(p.audio_bitrate)?, acc: vec![], n: 0, pos: 0, segs: &e.segments, seg: 0 });
    }

    let total = e.duration();
    let mut tracks = vec![TrackDesc { name: "Video".into(), kind: Kind::Video { codec, w: p.out.0, h: p.out.1, params: vec![] } }];
    tracks.extend(groups.iter().map(|g| TrackDesc { name: g.0.into(), kind: Kind::Audio { bitrate: p.audio_bitrate } }));
    let expected = (total * (p.fps as f64 + 48.0 * audio.len() as f64)) as usize + 64;
    let mut mux = Muxer::create(dst, tracks, expected)?;

    let crop = rd.area(e.crop(info.width, info.height));
    let whole = RECT { left: 0, top: 0, right: p.out.0 as i32, bottom: p.out.1 as i32 };
    let step = 1.0 / p.fps as f64;
    let dur = (step * 1e7) as i64;
    let mut to_rgb: Option<Converter> = None;
    let mut to_nv: Option<Converter> = None;
    // Encoder geriden gelir; ses, ilk video paketi yazılana dek bekletilir.
    let mut held: Vec<(usize, Vec<u8>, i64)> = vec![];
    let mut started = false;
    let mut base = 0.0;
    let mut idx = 0i64;

    macro_rules! sink {
        ($err:ident) => {
            &mut |pk: crate::engine::encoder::Packet, params: &[Vec<u8>]| {
                if $err.is_ok() {
                    mux.set_params(0, params);
                    $err = mux.sample(0, pk.data, pk.pts, dur, pk.key);
                    started = true;
                }
            }
        };
    }

    for &(s, end) in &e.segments {
        rd.seek(s)?;
        let len = end - s;
        let (mut before, mut later) = (None, None);
        while let Some(mut f) = if later.is_some() { later.take() } else { rd.next()? } {
            pr.check()?;
            if f.pts < s - step * 0.5 {
                before = Some(f);
                continue;
            }
            // Duran görüntüde kareler seyrek: kesim araya denk geldiyse o an ekranda olan kareyle başla
            if let Some(mut b) = before.take().filter(|_| f.pts > s + step * 1.5) {
                b.pts = s;
                later = Some(std::mem::replace(&mut f, b));
            }
            if f.pts >= end - step * 0.25 {
                break;
            }
            let out_t = base + (f.pts - s).max(0.0);
            // Hedef kare hızının ızgarasına oturt; fazlalık kareleri atla
            let slot = (out_t * p.fps as f64).round() as i64;
            if slot < idx {
                continue;
            }
            idx = slot + 1;
            let mut err = Ok(());
            enc.wait_ready(sink!(err))?;
            err?;
            let (smp, nv12, sub) = loop {
                if let Some(x) = enc.frame() {
                    break x;
                }
                let mut err = Ok(());
                enc.wait_event(sink!(err))?;
                err?;
            };
            let ins = f.tex_size();
            if let Some(ov) = &ov {
                if to_rgb.as_ref().is_none_or(|c| c.in_size != ins) {
                    to_rgb = Some(Converter::new(&gpu, ins, DXGI_FORMAT_NV12, p.out, DXGI_FORMAT_B8G8R8A8_UNORM)?);
                }
                to_rgb.as_mut().unwrap().blt(&f.tex, f.sub, &ov.target, 0, crop, whole)?;
                ov.draw(f.pts)?;
                if to_nv.is_none() {
                    to_nv = Some(Converter::new(&gpu, p.out, DXGI_FORMAT_B8G8R8A8_UNORM, p.out, DXGI_FORMAT_NV12)?);
                }
                to_nv.as_mut().unwrap().blt(&ov.target, 0, &nv12, sub, whole, whole)?;
            } else {
                if to_nv.as_ref().is_none_or(|c| c.in_size != ins) {
                    to_nv = Some(Converter::new(&gpu, ins, DXGI_FORMAT_NV12, p.out, DXGI_FORMAT_NV12)?);
                }
                to_nv.as_mut().unwrap().blt(&f.tex, f.sub, &nv12, sub, crop, whole)?;
            }
            enc.submit(&smp, (slot as f64 * step * 1e7).round() as i64, dur)?;
            for (k, a) in audio.iter_mut().enumerate() {
                a.pump(out_t, &mut |d, t| {
                    held.push((k + 1, d.to_vec(), t));
                    Ok(())
                })?;
            }
            if started {
                for (k, d, t) in held.drain(..) {
                    mux.sample(k, &d, t, FRAME_100NS, true)?;
                }
            }
            pr.set(out_t / total * 0.99);
        }
        base += len;
    }
    let mut err = Ok(());
    enc.finish(sink!(err))?;
    err?;
    for (k, a) in audio.iter_mut().enumerate() {
        a.pump(total, &mut |d, t| {
            held.push((k + 1, d.to_vec(), t));
            Ok(())
        })?;
    }
    for (k, d, t) in held.drain(..) {
        mux.sample(k, &d, t, FRAME_100NS, true)?;
    }
    let n: Vec<_> = (0..=audio.len()).map(|k| mux.count(k)).collect();
    log(&format!("dışa aktarıldı: kare ve ses paketleri {n:?} | {}", enc.name));
    // Sessiz bir dosya bırakmaktansa haber ver
    if total > 0.5 && n.contains(&0) {
        return Err(tr!("Klibin sesi yazılamadı", "Could not write the clip's audio").into());
    }
    mux.finish()?;
    pr.set(1.0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn info(d: f64) -> Info {
        Info { duration: d, width: 1920, height: 1080, fps: 60.0, audio: vec![MIX.into(), "Ses".into(), "Mikrofon".into()] }
    }
    fn opts(mb: u64) -> Opts {
        Opts { height: 0, fps: 0, bitrate: 20_000_000, codec: Codec::H264, limit: Some(mb << 20), stems: false }
    }
    #[test]
    fn stems_replace_mix() {
        let e = Edit::new(&info(10.0));
        assert_eq!(e.audio.iter().map(|a| a.index).collect::<Vec<_>>(), [1, 2]);
    }
    #[test]
    fn discord_plan_scales_down() {
        let i = info(30.0);
        let p = plan(&Edit::new(&i), &i, &opts(10));
        assert!(p.out.1 < 1080 && p.bitrate as f64 * 30.0 / 8.0 < 10.0 * 1048576.0, "{:?}", p.out);
        let i = info(8.0);
        assert_eq!(plan(&Edit::new(&i), &i, &opts(10)).out, (1920, 1080));
        let i = info(300.0);
        let p = plan(&Edit::new(&i), &i, &opts(10));
        assert!(p.out.1 <= 480 && p.fps == 30);
    }
    #[test]
    fn stretch_keeps_whole_frame() {
        let i = Info { width: 1568, ..info(10.0) };
        let mut e = Edit::new(&i);
        let o = Opts { limit: None, ..opts(10) };
        assert_eq!(plan(&e, &i, &o).out, (1568, 1080));
        e.stretch = true;
        assert_eq!(plan(&e, &i, &o).out, (1920, 1080));
        let c = e.crop(1568, 1080);
        assert_eq!((c.right, c.bottom), (1568, 1080));
        let i = Info { width: 1280, height: 960, ..i };
        assert_eq!(plan(&e, &i, &o).out, (1706, 960));
    }
    #[test]
    fn split_and_crop() {
        let mut e = Edit::new(&info(10.0));
        assert!(e.split(4.0) && !e.split(4.05));
        e.segments.remove(0);
        assert_eq!(e.duration(), 6.0);
        e.aspect = Aspect::Vertical;
        let c = e.crop(1920, 1080);
        assert_eq!((c.right - c.left, c.bottom - c.top), (608, 1080));
        assert_eq!(c.left, 656);
    }
}

#[cfg(test)]
mod kanal_testleri {
    use super::*;
    #[test]
    fn covers_hide_what_they_should() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        let mut c = Cover { image: None, color: [10, 20, 30], x: 0.5, y: 0.5, w: 0.2, h: 0.2, start: 0.0, end: 60.0 };
        // Uçtaki kare de örtülü
        assert_eq!(c.span(60.0), (f64::NEG_INFINITY, f64::INFINITY));
        c.moved(-9.0, 9.0);
        assert!(near(c.x, 0.1) && near(c.y, 0.9));
        c.resize(1, 0, 0.5, 0.0);
        assert!(near(c.x - c.w / 2.0, 0.0) && near(c.x + c.w / 2.0, 0.5) && near(c.h, 0.2));
        c.resize(-1, 0, 0.9, 0.0);
        assert!(near(c.w, Cover::MIN) && near(c.x + c.w / 2.0, 0.5));
        let mut p = Cover { image: Some("x".into()), x: 0.5, y: 0.5, w: 0.4, h: 0.2, ..c.clone() };
        p.resize(1, 1, 0.9, 0.6);
        assert!(near(p.w / p.h, 2.0) && near(p.x - p.w / 2.0, 0.3) && near(p.w, 0.6));
        let mut f = Image { w: 10, h: 10, bgra: vec![200; 400] };
        Cover { x: 0.25, y: 0.25, w: 0.31, h: 0.3, ..c }.stamp(&mut f).unwrap();
        let px = |x: usize, y: usize| f.bgra[(y * 10 + x) * 4..][..3].to_vec();
        assert_eq!((px(0, 1), px(4, 3), px(5, 3), px(4, 4)), (vec![30, 20, 10], vec![30, 20, 10], vec![200; 3], vec![200; 3]));
        assert!(p.stamp(&mut f).is_err());
    }
    #[test]
    fn uses_right_tracks() {
        let of = |v: &[&str]| {
            let i = Info { audio: v.iter().map(|s| s.to_string()).collect(), duration: 5.0, ..Default::default() };
            Edit::new(&i).audio.iter().map(|a| a.index).collect::<Vec<_>>()
        };
        assert_eq!(of(&["Karışım", "Ses", "Sohbet", "Mikrofon"]), [1, 2, 3]);
        assert_eq!(of(&["Ses", "Sohbet", "Mikrofon"]), [0, 1, 2]);
        assert_eq!(of(&["Ses", "Mikrofon"]), [0, 1]);
        assert_eq!(of(&["SoundHandler", "SoundHandler"]), [0]);
    }
}
