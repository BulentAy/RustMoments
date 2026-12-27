//! Editör önizlemesi: GPU'da çözme, sesle eşzamanlı oynatma, kesilen bölümleri atlama.
use crate::engine::gpu::srv;
use crate::engine::gpu::{Converter, Gpu};
use crate::engine::render::Renderer;
use crate::media::decode::{Frame, VideoReader};
use crate::media::mp4::Info;
use crate::media::sfx::{Mixer, Sound, What};
use crate::media::voice::{Track, Voice};
use crate::util::{log, Res};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicBool, AtomicU64, Ordering::*};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

#[derive(Default)]
struct Cmd {
    seek: Option<f64>,
    play: Option<bool>,
    quit: bool,
}

#[derive(Clone, Default, PartialEq)]
pub struct Mix {
    pub segments: Vec<(f64, f64)>,
    /// (dosyadaki kanal, kazanç, ses değişikliği)
    pub tracks: Vec<(usize, f32, Voice)>,
    pub sounds: Vec<Sound>,
}

struct Shared {
    cmd: Mutex<Cmd>,
    cv: Condvar,
    pos: AtomicU64,
    playing: AtomicBool,
    mix: Mutex<Mix>,
    /// Önizleme ses düzeyi (f32 bitleri); oynatma kesilmeden değişir
    gain: AtomicU32,
    ctx: egui::Context,
}

impl Shared {
    fn set_pos(&self, t: f64) {
        self.pos.store(t.to_bits(), Release);
        self.ctx.request_repaint();
    }
    /// Oynatmanın ilerlettiği konum; bu sırada gelen aramanın üzerine yazmaz.
    fn advance(&self, t: f64) {
        let c = self.cmd.lock().unwrap();
        if c.seek.is_none() {
            self.set_pos(t);
        }
    }
    fn pending(&self) -> bool {
        let c = self.cmd.lock().unwrap();
        c.quit || c.seek.is_some() || c.play.is_some()
    }
}

pub struct Player {
    s: Arc<Shared>,
    pub info: Info,
    pub srv: ID3D11ShaderResourceView,
    th: Option<std::thread::JoinHandle<()>>,
}

impl Player {
    pub fn open(ctx: &egui::Context, gpu: &Gpu, path: &Path) -> Res<Self> {
        let rd = VideoReader::open(gpu, path)?;
        let info = rd.info.clone();
        let k = (1280.0 / info.width as f64).min(1280.0 / info.height as f64).min(1.0);
        let size = ((info.width as f64 * k) as u32 & !1, (info.height as f64 * k) as u32 & !1);
        let tex = gpu.texture(size.0, size.1, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE)?;
        let srv = srv(gpu, &tex)?;
        let s = Arc::new(Shared {
            cmd: Mutex::new(Cmd { seek: Some(0.0), ..Default::default() }),
            cv: Condvar::new(),
            pos: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            mix: Mutex::default(),
            gain: AtomicU32::new(1f32.to_bits()),
            ctx: ctx.clone(),
        });
        let w = Worker { s: s.clone(), gpu: gpu.clone(), rd, cur: None, conv: None, tex, size, path: path.into(), half: 0.5 / info.fps.max(1.0) as f64 };
        let th = std::thread::Builder::new().name(tr!("oynatıcı", "player").into()).spawn(move || w.run()).map_err(|e| e.to_string())?;
        Ok(Self { s, info, srv, th: Some(th) })
    }
    pub fn pos(&self) -> f64 {
        f64::from_bits(self.s.pos.load(Acquire))
    }
    pub fn playing(&self) -> bool {
        self.s.playing.load(Acquire)
    }
    /// Bekleyen komutla birlikte istenen durum; arka arkaya hızlı basmalar kaybolmaz
    pub fn wants_play(&self) -> bool {
        self.s.cmd.lock().unwrap().play.unwrap_or_else(|| self.playing())
    }
    pub fn set_volume(&self, v: f32) {
        self.s.gain.store(v.to_bits(), Release);
    }
    pub fn seek(&self, t: f64) {
        let t = t.clamp(0.0, self.info.duration);
        let mut c = self.s.cmd.lock().unwrap();
        c.seek = Some(t);
        // Çizgi görüntünün çözülmesini beklemeden fareyi izlesin
        self.s.set_pos(t);
        drop(c);
        self.s.cv.notify_all();
    }
    pub fn play(&self, on: bool) {
        self.s.cmd.lock().unwrap().play = Some(on);
        self.s.cv.notify_all();
    }
    /// Kesim/ses değişikliği; oynatma sürüyorsa kaldığı yerden yeni ayarla devam eder.
    pub fn set_mix(&self, m: Mix) {
        let mut g = self.s.mix.lock().unwrap();
        if *g != m {
            *g = m;
            drop(g);
            if self.playing() && self.wants_play() {
                self.play(true);
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.s.cmd.lock().unwrap().quit = true;
        self.s.cv.notify_all();
        if let Some(t) = self.th.take() {
            let _ = t.join();
        }
    }
}

/// Sürüklerken bir karenin çözülmesine ayrılan en uzun süre
const SCRUB: Duration = Duration::from_millis(12);

struct Worker {
    s: Arc<Shared>,
    gpu: Gpu,
    rd: VideoReader,
    /// Son çözülen kare; ileri aramalar anahtar kareye dönmeden buradan sürer
    cur: Option<Frame>,
    conv: Option<Converter>,
    tex: ID3D11Texture2D,
    size: (u32, u32),
    path: PathBuf,
    half: f64,
}

/// `t`den itibaren oynatılacak kaynak aralıkları. Kırpılan kısmın dışına tıklandıysa oradan başlar,
/// sıradaki korunan parçaya (yoksa klibin sonuna) kadar sürer. Her şey bittiyse baştan alır.
fn ranges(segs: &[(f64, f64)], t: f64, dur: f64) -> Vec<(f64, f64)> {
    // Oynatma parça sonunda durduğunda konum tam sınırdadır; orası dışarısı sayılmaz
    const EDGE: f64 = 0.05;
    let mut v: Vec<_> = segs.iter().filter(|s| s.1 > t + 0.02).map(|s| (s.0.max(t), s.1)).collect();
    if !segs.iter().any(|s| t >= s.0 - EDGE && t <= s.1 + EDGE) {
        let end = v.first().map_or(dur, |s| s.0);
        if end > t + EDGE {
            v.insert(0, (t, end));
        }
    }
    if v.is_empty() { segs.to_vec() } else { v }
}

impl Worker {
    fn show(&mut self, f: &Frame) -> Res<()> {
        let ins = f.tex_size();
        if self.conv.as_ref().is_none_or(|c| c.in_size != ins) {
            self.conv = Some(Converter::new(&self.gpu, ins, DXGI_FORMAT_NV12, self.size, DXGI_FORMAT_B8G8R8A8_UNORM)?);
        }
        let (w, h) = (self.rd.info.width as i32, self.rd.info.height as i32);
        let dst = RECT { left: 0, top: 0, right: self.size.0 as i32, bottom: self.size.1 as i32 };
        self.conv.as_mut().unwrap().blt(&f.tex, f.sub, &self.tex, 0, self.rd.area(RECT { left: 0, top: 0, right: w, bottom: h }), dst)
    }

    fn next(&mut self) -> Res<Option<Frame>> {
        self.cur = self.rd.next()?;
        Ok(self.cur.clone())
    }

    /// `t` anındaki kare. Çizgi sürüklenirken yeni konum beklemedeyse kısa bir sürenin sonunda
    /// en yakın önceki kareyle yetinir; böylece görüntü her zaman akar, fare durunca tam kare gelir.
    fn frame_at(&mut self, t: f64) -> Res<Option<Frame>> {
        let began = Instant::now();
        let mut last = self.cur.take().filter(|f| f.pts <= t + self.half && t - f.pts < 0.5);
        match &last {
            Some(f) if f.pts >= t - self.half => {
                self.cur = last.clone();
                return Ok(last);
            }
            Some(_) => {}
            None => self.rd.seek(t)?,
        }
        while let Some(f) = self.next()? {
            if f.pts >= t - self.half || (began.elapsed() > SCRUB && self.s.pending()) {
                return Ok(Some(f));
            }
            last = Some(f);
        }
        Ok(last)
    }

    fn run(mut self) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        loop {
            let (seek, play) = {
                let mut c = self.s.cmd.lock().unwrap();
                while !(c.quit || c.seek.is_some() || c.play.is_some()) {
                    c = self.s.cv.wait(c).unwrap();
                }
                if c.quit {
                    return;
                }
                (c.seek.take(), c.play.take())
            };
            let was = self.s.playing.load(Acquire);
            if let Some(t) = seek {
                #[cfg(feature = "uitest")]
                let t0 = Instant::now();
                match self.frame_at(t) {
                    Ok(Some(f)) => {
                        let _ = self.show(&f);
                        #[cfg(feature = "uitest")]
                        println!("ARA {t:.2} {:.1}", t0.elapsed().as_secs_f64() * 1e3);
                    }
                    Ok(None) => {}
                    Err(e) => log(&format!("önizleme: {e}")),
                }
                self.s.ctx.request_repaint();
            }
            if play.unwrap_or(was) {
                self.s.playing.store(true, Release);
                let r = self.play();
                // Araya giren arama/ayar değişikliği oynatma durumunu korur
                match r {
                    Ok(true) => {}
                    Ok(false) => self.s.playing.store(false, Release),
                    Err(e) => {
                        log(&format!("oynatma: {e}"));
                        self.s.playing.store(false, Release);
                    }
                }
            } else {
                self.s.playing.store(false, Release);
            }
            self.s.ctx.request_repaint();
        }
    }

    /// `true`: komut geldiği için kesildi, `false`: sona ulaştı.
    fn play(&mut self) -> Res<bool> {
        let mix = self.s.mix.lock().unwrap().clone();
        let segs = ranges(&mix.segments, f64::from_bits(self.s.pos.load(Acquire)), self.rd.info.duration);
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let audio = {
            let (p, m, sg, st, sh) = (self.path.clone(), mix, segs.clone(), stop.clone(), self.s.clone());
            std::thread::spawn(move || {
                if let Err(e) = audio(&p, &m, &sg, &st, &sh.gain, &tx) {
                    log(&format!("önizleme sesi: {e}"));
                }
            })
        };
        // Ses aygıtı açılırken gelen durdurma bekletilmez
        let began = Instant::now();
        let start = loop {
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(t) => break t,
                Err(mpsc::RecvTimeoutError::Timeout) if began.elapsed() < Duration::from_millis(800) && !self.s.pending() => {}
                Err(_) => break Instant::now(),
            }
        };
        let r = self.play_video(&segs, start);
        stop.store(true, Release);
        let _ = audio.join();
        r
    }

    fn play_video(&mut self, segs: &[(f64, f64)], start: Instant) -> Res<bool> {
        let mut base = 0.0;
        for &(a, b) in segs {
            let mut next = self.frame_at(a)?;
            while let Some(f) = next {
                if f.pts >= b {
                    break;
                }
                let due = start + Duration::from_secs_f64((base + f.pts - a).max(0.0));
                let mut c = self.s.cmd.lock().unwrap();
                loop {
                    if c.quit || c.seek.is_some() || c.play.is_some() {
                        return Ok(true);
                    }
                    let now = Instant::now();
                    if now >= due {
                        break;
                    }
                    c = self.s.cv.wait_timeout(c, due - now).unwrap().0;
                }
                drop(c);
                if Instant::now() < due + Duration::from_millis(50) {
                    self.show(&f)?;
                    self.s.advance(f.pts);
                }
                next = self.next()?;
            }
            base += b - a;
        }
        if let Some(l) = segs.last() {
            self.s.advance(l.1);
        }
        Ok(self.s.pending())
    }
}

fn audio(path: &Path, mix: &Mix, segs: &[(f64, f64)], stop: &AtomicBool, gain: &AtomicU32, ready: &mpsc::Sender<Instant>) -> Res<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut rs = vec![];
    for (i, g, v) in mix.tracks.iter().filter(|t| t.1 > 0.0) {
        rs.push(Track::open(path, *i, *g, *v)?);
    }
    // Açılamayan bir efekt klibin kendi sesini susturmasın
    let sounds: Vec<_> = mix.sounds.iter().filter(|s| s.what.pcm().map_err(|e| log(&e)).is_ok()).cloned().collect();
    let mut fx = Mixer::new(&sounds, segs, &mix.segments)?;
    if rs.is_empty() && fx.is_empty() {
        let _ = ready.send(Instant::now());
        return Ok(());
    }
    let rs = std::cell::RefCell::new(rs);
    let seek = &mut |t: f64| rs.borrow_mut().iter_mut().try_for_each(|r| r.seek(t));
    let fill = &mut |p: i64, buf: &mut [f32]| {
        rs.borrow_mut().iter_mut().try_for_each(|r| r.mix(p, buf))?;
        fx.mix(buf);
        Ok(())
    };
    pump(segs, seek, fill, stop, gain, ready)
}

/// Aralıkları sırayla hoparlöre akıtır. `fill` verilen örnekten başlayan boş tamponu doldurur,
/// `ready` ilk sesin duyulacağı anı bildirir.
pub(super) fn pump(segs: &[(f64, f64)], seek: &mut dyn FnMut(f64) -> Res<()>, fill: &mut dyn FnMut(i64, &mut [f32]) -> Res<()>, stop: &AtomicBool, gain: &AtomicU32, ready: &mpsc::Sender<Instant>) -> Res<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let out = Renderer::open(120)?;
    let mut buf = vec![];
    let mut started = false;
    let mut vol = f32::from_bits(gain.load(Acquire));
    for &(a, b) in segs {
        let (mut p, end) = ((a * 48000.0).round() as i64, (b * 48000.0).round() as i64);
        seek(a)?;
        while p < end {
            if stop.load(Acquire) {
                return Ok(());
            }
            let n = (out.space()? as i64).min(end - p).min(2048) as usize;
            if n > 0 {
                buf.clear();
                buf.resize(n * 2, 0.0);
                fill(p, &mut buf)?;
                // Düzey parça içinde yavaşça değişir; basamak çıtırtı yapar
                let to = f32::from_bits(gain.load(Acquire));
                let step = (to - vol) / n as f32;
                for x in buf.chunks_exact_mut(2) {
                    vol += step;
                    x[0] = (x[0].clamp(-1.0, 1.0)) * vol;
                    x[1] = (x[1].clamp(-1.0, 1.0)) * vol;
                }
                vol = to;
                out.write(&buf)?;
                p += n as i64;
            }
            let full = out.space()? < 256;
            if !started && (full || p >= end) {
                out.start()?;
                // Aygıt hattının tipik gecikmesi
                let _ = ready.send(Instant::now() + Duration::from_millis(15));
                started = true;
            }
            if full {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
    while !stop.load(Acquire) {
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}

/// Tek bir efekti çalar; `stop` ile yarıda kesilir
pub(super) fn once(what: &What, volume: f32, stop: Arc<AtomicBool>) -> Res<()> {
    let pcm = what.pcm()?;
    let secs = pcm.len() as f64 / 96000.0;
    let (tx, _rx) = mpsc::channel();
    let end = stop.clone();
    std::thread::spawn(move || {
        let from = Instant::now();
        while from.elapsed().as_secs_f64() < secs + 0.4 && !end.load(Acquire) {
            std::thread::sleep(Duration::from_millis(20));
        }
        end.store(true, Release);
    });
    let fill = &mut |p: i64, buf: &mut [f32]| {
        let k = p as usize * 2;
        buf.iter_mut().zip(pcm.get(k..).unwrap_or(&[])).for_each(|(o, x)| *o = *x);
        Ok(())
    };
    pump(&[(0.0, secs)], &mut |_| Ok(()), fill, &stop, &AtomicU32::new(volume.to_bits()), &tx)
}

#[cfg(test)]
mod tests {
    use super::ranges;
    #[test]
    fn plays_from_clicked_position() {
        let s = [(3.0, 5.0), (7.0, 8.0)];
        assert_eq!(ranges(&s, 4.0, 10.0), [(4.0, 5.0), (7.0, 8.0)]);
        // Dışarısı: önce, arada, sonra
        assert_eq!(ranges(&s, 1.0, 10.0), [(1.0, 3.0), (3.0, 5.0), (7.0, 8.0)]);
        assert_eq!(ranges(&s, 6.0, 10.0), [(6.0, 7.0), (7.0, 8.0)]);
        assert_eq!(ranges(&s, 9.0, 10.0), [(9.0, 10.0)]);
        // Sona gelince baştan
        assert_eq!(ranges(&s, 8.0, 10.0), s);
        assert_eq!(ranges(&s, 10.0, 10.0), s);
    }
}
