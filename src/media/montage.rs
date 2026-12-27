//! Seçilen kliplerin iyi anlarından montaj; müzik varsa sahneler vuruşlarına oturur. Klipler hep kendi hızında ve kendi sesiyle akar. Canlı önizleme ile yazılan dosya
//! aynı plandan, aynı çizimden çıkar.
use super::best::{reactions, Learned};
use super::decode::{AudioReader, Frame, VideoReader};
use super::export::{Aspect, Edit, Overlay};
use super::image::Image;
use super::mp4::{video_load, Info, Kind, Muxer, TrackDesc};
use super::rhythm::{compose, listen, moments, Beats, RATE};
use super::sfx::Mixer;
use super::text;
use super::voice::{Track, Voice};
use crate::config::Codec;
use crate::discord::Progress;
use crate::engine::aac::{Aac, FRAME, FRAME_100NS};
use crate::engine::encoder::{EncoderCfg, VideoEncoder};
use crate::engine::gpu::{bytes, compile, srv, Converter, Gpu};
use crate::util::{log, Ctx, Res};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::s;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Style {
    /// Sinema bantları, yumuşak geçişler
    Cinema,
    /// Efektsiz, düz kesmeler
    Plain,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Music {
    None,
    Fast,
    Calm,
    File(PathBuf),
}

/// Bütün montaja uygulanan ayarlar
#[derive(Clone, PartialEq, Debug)]
pub struct Look {
    pub style: Style,
    pub music: Music,
    pub vertical: bool,
    /// Oyun sesinin düzeyi 0..1
    pub game: f32,
    /// Mikrofon ve sohbet de duyulsun
    pub voices: bool,
    pub title: String,
}

/// Montajın bir sahnesi; sırası listedeki yeridir
#[derive(Clone, PartialEq, Debug)]
pub struct Scene {
    pub clip: usize,
    /// Klibin vuruşa oturan anı
    pub at: f64,
    /// Uzunluk; bir birim yaklaşık iki saniyedir (bkz. `unit`). 0: kırpılmış parçanın tamamı
    pub size: u8,
}

/// Montaja giren klip ve içinde bulunan anlar
pub struct Part {
    pub path: PathBuf,
    /// Kırpma, ses ve örtü düzenlemeleri
    pub edit: Edit,
    pub info: Info,
    /// En iyiden başlayarak; `true`: gerçekten hareketli
    pub moments: Vec<(f64, bool)>,
    /// Sesini ötekilerle aynı düzeye getiren çarpan
    level: f32,
    /// Kliplerin karşılaştırılması için; yalnızca istenince dolar
    pub learned: Learned,
}

impl Part {
    fn open(path: PathBuf, edit: Edit, info: Info, compare: bool, pr: &Progress) -> Res<Self> {
        let segs: Vec<_> = edit.segments.iter().copied().filter(|s| s.1 - s.0 >= 0.4).collect();
        let segs = if segs.is_empty() { edit.segments.clone() } else { segs };
        let mut rd: Vec<_> = readers(&path, &edit, &info, false, true)?.into_iter().map(Track::reader).collect();
        let (mut moments, loud, punch) = moments(&mut rd, &segs, &video_load(&path), &|| pr.check())?;
        // Sessiz klip aşırı yükseltilmez
        let level = if loud > 0.004 { (0.17 / loud).clamp(0.25, 4.0) } else { 1.0 };
        let mut learned = Learned { punch, react: vec![] };
        if compare {
            learned.react = reactions(&path, &edit, &|| pr.check())?;
            // Güldüren an tepkiden hemen öncedir
            let best = learned.react.iter().filter(|r| r.laugh && r.power > 0.45).max_by(|a, b| a.power.total_cmp(&b.power));
            if let Some(at) = best.map(|r| (r.at - 1.5).max(segs[0].0)) {
                moments.retain(|m| (m.0 - at).abs() > 4.2);
                moments.insert(0, (at, true));
            }
        }
        Ok(Self { path, edit, info, moments, level, learned })
    }

    /// Kullanıcının kırptığı klip montaja olduğu gibi girer
    pub fn trimmed(&self) -> bool {
        self.edit.duration() < self.info.duration - 0.25
    }

    /// Kırpılmış klibin parçaları, her biri bir sahne
    fn whole(&self, clip: usize) -> impl Iterator<Item = Scene> + '_ {
        self.edit.segments.iter().filter(|s| s.1 - s.0 > 0.1).map(move |s| {
            let best = self.moments.iter().find(|m| m.0 > s.0 && m.0 < s.1).map_or((s.0 + s.1) / 2.0, |m| m.0);
            Scene { clip, at: best, size: 0 }
        })
    }

    /// Anın içinde kaldığı korunan parça
    fn seg(&self, at: f64) -> (f64, f64) {
        let far = |s: &(f64, f64)| (s.0 - at).max(at - s.1).max(0.0);
        self.edit.segments.iter().copied().min_by(|a, b| far(a).total_cmp(&far(b))).unwrap()
    }
}

/// Klipleri aynı anda birkaç koldan inceler.
pub fn analyse(list: Vec<(PathBuf, Edit, Info)>, pr: &Progress) -> Res<Vec<Part>> {
    if list.is_empty() {
        return Err(tr!("Montaj için klip seçilmedi", "No clips selected for the montage").into());
    }
    study(list, false, pr).into_iter().collect()
}

/// Her klibin sonucu ayrı; `compare`: tepkileri de dinle
pub fn study(list: Vec<(PathBuf, Edit, Info)>, compare: bool, pr: &Progress) -> Vec<Res<Part>> {
    let n = list.len();
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let out: Mutex<Vec<Option<Res<Part>>>> = Mutex::new((0..n).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..n.min(4) {
            s.spawn(|| {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    let Some((p, e, i)) = list.get(k) else { break };
                    let r = Part::open(p.clone(), e.clone(), i.clone(), compare, pr).map_err(|e| format!("{}: {e}", p.file_stem().unwrap_or_default().to_string_lossy()));
                    out.lock().unwrap()[k] = Some(r);
                    pr.set((done.fetch_add(1, Ordering::Relaxed) + 1) as f64 / n as f64);
                }
            });
        }
    });
    out.into_inner().unwrap().into_iter().map(Option::unwrap).collect()
}

/// Müziğin vuruşları
pub fn hear(p: &Path, pr: &Progress) -> Res<Beats> {
    let mut r = AudioReader::open_any(p).map_err(|_| tr!("Bu müzik dosyası açılamadı; başka bir dosya dene", "Could not open this music file; try another one"))?;
    listen(&mut r, &|| pr.check())
}

fn smooth(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Sahnenin çıkıştaki ve klipteki yeri
#[derive(Clone, Debug)]
pub struct Shot {
    pub clip: usize,
    seg: (f64, f64),
    /// Klipte başladığı an
    pub from: f64,
    pub start: f64,
    pub len: f64,
    /// Vurucu anın sahnenin başına uzaklığı
    pub hit: f64,
    big: bool,
}

impl Shot {
    /// Sahnenin `t` anında görünen kaynak anı
    fn source(&self, t: f64) -> f64 {
        (self.from + t).min(self.seg.1)
    }
}

/// Bir sahne biriminin kaç vuruş olduğu (2, 4 ya da 8)
fn unit(style: Style, period: f64) -> usize {
    let want: f64 = match style {
        Style::Cinema => 2.4,
        Style::Plain => 2.2,
    };
    let far = |n: usize| (n as f64 * period / want).ln().abs();
    [2, 4, 8].into_iter().min_by(|&a, &b| far(a).total_cmp(&far(b))).unwrap()
}

fn period(music: &Music, heard: Option<&Beats>) -> f64 {
    match (music, heard) {
        (Music::File(_), Some(b)) => b.period(),
        (Music::Fast, _) => 60.0 / 140.0,
        (Music::Calm, _) => 60.0 / 90.0,
        _ => 0.5,
    }
}

/// Klip başına alınacak anlar; her klip en az bir kez görünür, kalan süre sıradaki en iyi anlara gider.
fn share_out(found: &[usize], budget: usize) -> Vec<(usize, bool)> {
    let n = found.len();
    let mut left = budget.saturating_sub(n);
    let big = left.min(n);
    left -= big;
    let mut extra = vec![0usize; n];
    let mut any = true;
    while any && left > 0 {
        any = false;
        for i in 0..n {
            if left > 0 && extra[i] + 1 < found[i] {
                extra[i] += 1;
                left -= 1;
                any = true;
            }
        }
    }
    (0..n).map(|i| (extra[i] + 1, i < big || i == 0)).collect()
}

/// Programın önerdiği sahneler: `pick` klipleri, verildiği sırayla. `length`: saniye, 0 = klip sayısına göre
pub fn suggest(parts: &[Part], pick: &[usize], look: &Look, heard: Option<&Beats>, length: u32) -> Vec<Scene> {
    let p = period(&look.music, heard);
    let want = if length > 0 { length as f64 } else { (pick.len() as f64 * 6.0).clamp(12.0, 90.0) };
    // Kırpılmış klipler tam uzunluğuyla girer; kalan süre ötekilerin iyi anlarına bölünür
    let whole: f64 = pick.iter().map(|&i| &parts[i]).filter(|c| c.trimmed()).map(|c| c.edit.duration()).sum();
    let budget = ((want - whole).max(0.0) / p / unit(look.style, p) as f64).round().max(2.0) as usize;
    let free: Vec<usize> = pick.iter().copied().filter(|&i| !parts[i].trimmed()).collect();
    // Süre belli değilse durgun anlarla uzatılmaz
    let found: Vec<_> = free.iter().map(|&i| parts[i].moments.iter().filter(|m| m.1 || length > 0).count().max(1)).collect();
    let mut share = share_out(&found, budget).into_iter();
    let mut out = vec![];
    for &clip in pick {
        let c = &parts[clip];
        if c.trimmed() {
            out.extend(c.whole(clip));
            continue;
        }
        let (count, big) = share.next().unwrap();
        let m = &c.moments;
        let mut at: Vec<f64> = m.iter().take(count).map(|m| m.0).collect();
        at.sort_by(f64::total_cmp);
        out.extend(at.into_iter().map(|at| Scene { clip, at, size: 1 + (big && at == m[0].0) as u8 }));
    }
    out
}

/// Çıkışın vuruşları ve müziğin hangi bölümünün nerede çaldığı: (kaynak, çıkış)
struct Score {
    beats: Vec<f64>,
    parts: Vec<(f64, f64)>,
}

fn score(b: &Beats, lead: usize, count: usize) -> Score {
    let first = b.drop(lead, count.saturating_sub(lead) + 2).saturating_sub(lead);
    let (mut i, mut out, mut base) = (first, vec![0.0], b.times[first]);
    let mut parts = vec![(base, 0.0)];
    let loop_at = b.phase.min(b.times.len() - 2);
    while out.len() <= count {
        let at = parts.last().unwrap().1;
        if i + 1 < b.times.len() {
            i += 1;
            out.push(at + b.times[i] - base);
        } else {
            // Müzik bitti: ilk ölçüden yeniden
            i = loop_at;
            base = b.times[i];
            parts.push((base, *out.last().unwrap()));
        }
    }
    Score { beats: out, parts }
}

fn readers(p: &Path, e: &Edit, info: &Info, voices: bool, detect: bool) -> Res<Vec<Track>> {
    let named = e.audio.iter().any(|a| a.name == "Ses");
    let mut v = vec![];
    for a in &e.audio {
        let voice = named && matches!(a.name.as_str(), "Sohbet" | "Mikrofon");
        if a.index >= info.audio.len() || voice && (detect || !voices) || !detect && (a.muted || a.volume < 0.001) {
            continue;
        }
        v.push(if detect { Track::open(p, a.index, 1.0, Voice::Normal) } else { Track::open(p, a.index, a.volume, a.voice) }?);
    }
    Ok(v)
}

fn limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.65 { x } else { x.signum() * (0.65 + 0.24 * ((a - 0.65) / 0.24).tanh()) }
}

/// Sahnelerin zaman çizelgesi
#[derive(Default)]
pub struct Plan {
    pub shots: Vec<Shot>,
    pub total: f64,
    parts: Vec<(f64, f64)>,
    period: f64,
    lead: usize,
}

impl Plan {
    pub fn new(parts: &[Part], look: &Look, heard: Option<&Beats>, scenes: &[Scene]) -> Self {
        let p = period(&look.music, heard);
        let u = unit(look.style, p);
        let segs: Vec<_> = scenes.iter().map(|s| parts[s.clip].seg(s.at)).collect();
        let whole = |s: &Scene, g: (f64, f64)| (s.at - g.0, g.1 - g.0);
        // Müziğin en yüksek yeri ilk sahnenin vurucu anına denk gelir
        let lead = scenes.first().map_or(0, |s| match s.size {
            0 => (whole(s, segs[0]).0 / p).round().min(32.0) as usize,
            1 => u / 2,
            _ => u,
        });
        let count: usize = scenes.iter().zip(&segs).map(|(s, g)| if s.size == 0 { ((g.1 - g.0) / p) as usize + 3 } else { s.size as usize * u + 2 }).sum();
        let sc = match heard.filter(|b| matches!(look.music, Music::File(_)) && b.times.len() > lead + 2) {
            Some(b) => score(b, lead, count),
            _ => Score { beats: (0..=count).map(|i| i as f64 * p).collect(), parts: vec![(0.0, 0.0)] },
        };
        let mut start = 0.0;
        let shots: Vec<_> = scenes.iter().zip(segs).enumerate().map(|(i, (s, seg))| {
            let (hit, len) = if s.size == 0 {
                whole(s, seg)
            } else {
                // Sahne bir vuruşta biter; öncesindeki kırpılmış klip vuruştan kaymış olabilir
                let at = |k: usize| sc.beats[k.min(count)];
                let mut k = sc.beats.partition_point(|b| *b < start - 1e-6);
                if at(k) - start > p * 0.5 {
                    k -= 1;
                }
                let n = s.size as usize * u;
                let room = seg.1 - seg.0 + 0.02 * p;
                // Klipte yeterli görüntü yoksa sahne kısalır; görüntü asla yavaşlatılmaz
                let end = (k + 1..=k + n).rev().map(at).find(|e| e - start <= room && *e > start + 0.2);
                let len = end.map_or(seg.1 - seg.0, |e| e - start);
                let hit = at(k + if s.size > 1 { u } else { u / 2 }) - start;
                (if hit < len { hit.max(0.0) } else { len / 2.0 }, len)
            };
            let from = (s.at - hit).min(seg.1 - len).max(seg.0);
            let q = Shot { clip: s.clip, seg, from, start, len, hit, big: s.size != 1 || i == 0 };
            start += len;
            q
        }).collect();
        let mut music = sc.parts;
        music.retain(|m| m.1 < start);
        Self { shots, total: start, parts: music, period: p, lead }
    }

    /// `t` anındaki sahne; `half`: yarım kare
    pub fn index(&self, t: f64, half: f64) -> usize {
        self.shots.partition_point(|s| s.start <= t + half).saturating_sub(1)
    }
}

/// Sahnelerin çözülmüş sesleri. Bir sahne değişince yalnızca onunki yeniden okunur.
#[derive(Default)]
pub struct Sounds(HashMap<(usize, i64, usize, bool), Vec<f32>>);

/// Montajın bütün sesi
pub fn sound(parts: &[Part], look: &Look, heard: Option<&Beats>, plan: &Plan, keep: &mut Sounds, check: &dyn Fn() -> Res<()>) -> Res<Vec<f32>> {
    let total = plan.total;
    let size = (total * RATE).ceil() as usize * 2;
    let mut pcm = match (&look.music, heard) {
        (Music::File(p), Some(b)) => {
            let mut out = vec![0f32; size];
            let gain = (0.17 / b.loud.max(0.01)).clamp(0.2, 4.0);
            let mut r = AudioReader::open_any(p)?;
            for (k, &(src, from)) in plan.parts.iter().enumerate() {
                let to = plan.parts.get(k + 1).map_or(total, |n| n.1);
                let (a, z) = ((from * RATE) as usize * 2, ((to * RATE) as usize * 2).min(size));
                r.seek(src)?;
                for (j, c) in out[a..z].chunks_mut(96000).enumerate() {
                    check()?;
                    r.mix((src * RATE) as i64 + j as i64 * 48000, c, gain)?;
                }
                soften(&mut out[a..z], 480);
            }
            out
        }
        (Music::Fast, _) => compose(true, total + 0.001, plan.period, plan.lead),
        (Music::Calm, _) => compose(false, total + 0.001, plan.period, plan.lead),
        _ => vec![],
    };
    pcm.resize(size, 0.0);
    let music = look.music != Music::None;
    // Vurucu anda müzik biraz geri çekilir, oyun sesi öne çıkar
    if music && look.game > 0.0 {
        for s in &plan.shots {
            let from = ((s.start + s.hit) * RATE) as usize;
            for i in 0..(0.9 * RATE) as usize {
                let Some(f) = pcm.get_mut((from + i) * 2..(from + i) * 2 + 2) else { break };
                let x = i as f32 / RATE as f32;
                let g = 1.0 - 0.3 * look.game * (x / 0.02).min(1.0) * (-x / 0.25).exp();
                f[0] *= g;
                f[1] *= g;
            }
        }
    }
    let mut used = HashMap::new();
    for s in &plan.shots {
        check()?;
        let c = &parts[s.clip];
        let (first, n) = ((s.from * RATE).round() as i64, (s.len * RATE) as usize);
        if look.game > 0.0 {
            let key = (s.clip, first, n, look.voices);
            let src = match keep.0.remove(&key).or_else(|| used.remove(&key)) {
                Some(v) => v,
                None => {
                    let mut v = vec![0f32; n * 2];
                    for mut r in readers(&c.path, &c.edit, &c.info, look.voices, false)? {
                        r.seek(s.from)?;
                        for (j, x) in v.chunks_mut(96000).enumerate() {
                            r.mix(first + j as i64 * 48000, x)?;
                        }
                    }
                    // Kesip atılan bölümün sesi duyulmaz
                    let end = ((s.seg.1 - s.from) * RATE).max(0.0) as usize * 2;
                    v.truncate(end);
                    soften(&mut v, 720);
                    v
                }
            };
            // Müzik varken oyun onun altında kalır
            let gain = c.level * look.game * if music { 0.7 } else { 1.0 };
            let at = (s.start * RATE).round() as usize * 2;
            for (o, x) in pcm.iter_mut().skip(at).zip(&src) {
                *o += x * gain;
            }
            // Efektin düzeyi zaten ayarlıdır; klibin sessizliği için yükseltilmez
            let here = [(s.from, s.from + s.len)];
            let mut fx = Mixer::new(&c.edit.sounds, &here, &here)?;
            if !fx.is_empty() {
                let mut v = vec![0f32; src.len()];
                fx.mix(&mut v);
                soften(&mut v, 720);
                for (o, x) in pcm.iter_mut().skip(at).zip(&v) {
                    *o += x * look.game;
                }
            }
            used.insert(key, src);
        }
    }
    keep.0 = used;
    let end = pcm.len() / 2;
    for (i, f) in pcm.chunks_exact_mut(2).enumerate() {
        let g = ((end - i) as f32 / (RATE as f32 * 0.9)).min(1.0);
        f[0] = limit(f[0]) * g;
        f[1] = limit(f[1]) * g;
    }
    Ok(pcm)
}

/// Kesilen yerde çıtırtı olmasın: baştan ve sondan `n` kare açılıp kapanır
fn soften(v: &mut [f32], n: usize) {
    let all = v.len() / 2;
    for i in 0..n.min(all / 2) {
        let g = i as f32 / n as f32;
        for q in [i * 2, (all - 1 - i) * 2] {
            v[q] *= g;
            v[q + 1] *= g;
        }
    }
}

/// Bir karenin efekt değerleri; gölgelendiricideki sabitlerle aynı sırada
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Fx {
    zoom: f32,
    flash: f32,
    fade: f32,
    contrast: f32,
    sat: f32,
    vignette: f32,
    bars: f32,
    title_a: f32,
    title: [f32; 4],
}

const HLSL: &str = r#"
cbuffer C : register(b0) { float zoom, flash, fade, contrast; float sat, vignette, bars, title_a; float4 title; };
Texture2D a : register(t0); Texture2D c : register(t1); SamplerState s : register(s0);
struct V { float4 pos : SV_POSITION; float2 uv : TEXCOORD0; };
V vs(uint i : SV_VertexID) { V o; o.uv = float2((i << 1) & 2, i & 2); o.pos = float4(o.uv * float2(2, -2) + float2(-1, 1), 0, 1); return o; }
float4 ps(V i) : SV_TARGET {
  float2 q = i.uv - 0.5;
  float3 x = a.SampleLevel(s, q / zoom + 0.5, 0).rgb;
  x = lerp(dot(x, float3(0.2126, 0.7152, 0.0722)).xxx, x, sat);
  x = (x - 0.5) * contrast + 0.5;
  x *= 1 - vignette * smoothstep(0.15, 0.62, dot(q, q));
  x = saturate(x); x += (1 - x) * flash;
  if (abs(q.y) > 0.5 - bars) x = 0;
  x *= fade;
  [branch] if (title_a > 0) {
    float2 t = (i.uv - title.xy) / (title.zw - title.xy);
    if (all(t > 0) && all(t < 1)) { float4 w = c.SampleLevel(s, t, 0) * title_a; x = w.rgb + x * (1 - w.a); }
  }
  return float4(x, 1);
}
"#;

/// `i`. sahnenin başından `t` saniye sonraki görünüm
fn fx(m: Style, shots: &[Shot], i: usize, t: f64, aspect: f32) -> Fx {
    let s = &shots[i];
    let (first, last) = (i == 0, i + 1 == shots.len());
    let mut f = Fx { zoom: 1.0, flash: 0.0, fade: 1.0, contrast: 1.0, sat: 1.0, vignette: 0.0, bars: 0.0, title_a: 0.0, title: [0.0; 4] };
    if m == Style::Cinema {
        (f.contrast, f.sat, f.vignette) = (1.1, 0.92, 0.5);
        f.bars = if aspect > 1.0 { ((1.0 - aspect / 2.39) / 2.0).max(0.0) } else { 0.0 };
        f.zoom += 0.10 * (t / s.len) as f32;
        let x = (t - s.hit) as f32;
        if x >= 0.0 {
            f.flash = if s.big { 0.10 } else { 0.06 } * (-x / 0.18).exp();
        }
        // Sahneler arasında kısa bir kararma
        let edge = |left: f64, on: bool| if on { smooth(left / 0.2) as f32 } else { 1.0 };
        f.fade = edge(t, !first).min(edge(s.len - t, !last));
    }
    if first {
        f.fade *= smooth(t / 0.45) as f32;
    }
    if last {
        f.fade *= smooth((s.len - t) / 0.8) as f32;
    }
    f
}

struct Stage {
    gpu: Gpu,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    raster: ID3D11RasterizerState,
    /// Kaynağın gösterilen karesi
    tex: (ID3D11Texture2D, ID3D11ShaderResourceView),
    title: Option<(ID3D11ShaderResourceView, f32, f32)>,
    out: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    size: (u32, u32),
}

impl Stage {
    fn new(gpu: &Gpu, size: (u32, u32)) -> Res<Self> {
        unsafe {
            let d = &gpu.dev;
            let (vb, pb) = (compile(HLSL, s!("vs"), s!("vs_4_0"))?, compile(HLSL, s!("ps"), s!("ps_4_0"))?);
            let (mut vs, mut ps, mut cb, mut sampler, mut raster, mut rtv) = (None, None, None, None, None, None);
            d.CreateVertexShader(bytes(&vb), None, Some(&mut vs)).ctx("vs")?;
            d.CreatePixelShader(bytes(&pb), None, Some(&mut ps)).ctx("ps")?;
            d.CreateBuffer(&D3D11_BUFFER_DESC { ByteWidth: std::mem::size_of::<Fx>() as u32, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() }, None, Some(&mut cb)).ctx("cb")?;
            d.CreateSamplerState(
                &D3D11_SAMPLER_DESC { Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR, AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP, AddressW: D3D11_TEXTURE_ADDRESS_CLAMP, MaxLOD: f32::MAX, ..Default::default() },
                Some(&mut sampler),
            )
            .ctx("sampler")?;
            d.CreateRasterizerState(&D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ..Default::default() }, Some(&mut raster)).ctx("raster")?;
            let make = || gpu.texture(size.0, size.1, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE);
            let tex = make()?;
            let tex = (tex.clone(), srv(gpu, &tex)?);
            let out = make()?;
            d.CreateRenderTargetView(&out, None, Some(&mut rtv)).ctx(tr!("yüzey", "surface"))?;
            Ok(Self { gpu: gpu.clone(), vs: vs.unwrap(), ps: ps.unwrap(), cb: cb.unwrap(), sampler: sampler.unwrap(), raster: raster.unwrap(), tex, title: None, out, rtv: rtv.unwrap(), size })
        }
    }

    fn title(gpu: &Gpu, size: (u32, u32), t: &str) -> Res<(ID3D11ShaderResourceView, f32, f32)> {
        let short = size.0.min(size.1) as f32;
        let make = |px: f32| -> Res<Image> { text::raster(t, "Segoe UI Semibold", px, [255, 255, 255], true, false, 8192.0) };
        let mut i = make(short * 0.12)?;
        let room = size.0 as f32 * 0.84;
        if i.w as f32 > room {
            i = make(short * 0.12 * room / i.w as f32)?;
        }
        let desc = D3D11_TEXTURE2D_DESC { Width: i.w, Height: i.h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default() };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: i.bgra.as_ptr() as _, SysMemPitch: i.w * 4, SysMemSlicePitch: 0 };
        let mut x = None;
        unsafe { gpu.dev.CreateTexture2D(&desc, Some(&init), Some(&mut x)).ctx(tr!("başlık", "title"))? };
        Ok((srv(gpu, &x.unwrap())?, i.w as f32 / size.0 as f32, i.h as f32 / size.1 as f32))
    }

    fn draw(&self, f: &Fx) {
        unsafe {
            let c = &self.gpu.ctx;
            c.UpdateSubresource(&self.cb, 0, None, f as *const _ as _, 0, 0);
            c.OMSetRenderTargets(Some(&[Some(self.rtv.clone())]), None);
            c.OMSetBlendState(None, None, u32::MAX);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: self.size.0 as f32, Height: self.size.1 as f32, MinDepth: 0.0, MaxDepth: 1.0 }]));
            c.RSSetState(&self.raster);
            c.IASetInputLayout(None);
            c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.vs, None);
            c.GSSetShader(None, None);
            c.PSSetShader(&self.ps, None);
            c.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            c.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            c.PSSetShaderResources(0, Some(&[Some(self.tex.1.clone()), self.title.as_ref().map(|t| t.0.clone())]));
            c.Draw(3, 0);
            c.PSSetShaderResources(0, Some(&[None, None]));
            c.OMSetRenderTargets(None, None);
        }
    }
}

/// Açık klip: istenen ana ilerler, karesini tuval boyutuna getirir
struct Source {
    clip: usize,
    rd: VideoReader,
    conv: Option<Converter>,
    ov: Option<Overlay>,
    crop: RECT,
    half: f64,
    now: Option<Frame>,
    next: Option<Frame>,
    ended: bool,
    /// Son istenen an ve parçası
    last: Option<(f64, (f64, f64))>,
    /// Tuvaldeki kare
    shown: f64,
}
// Yalnızca bir iş parçacığı kullanır; önden açan iş parçacığı bittikten sonra devredilir
unsafe impl Send for Source {}

impl Source {
    fn open(gpu: &Gpu, clip: usize, c: &Part, vertical: bool, out: (u32, u32)) -> Res<Self> {
        let aspect = if vertical { Aspect::Vertical } else { Aspect::Wide };
        let mut e = c.edit.clone();
        if e.aspect != aspect {
            (e.aspect, e.crop_pos) = (aspect, 0.5);
        }
        let ov = if e.layered() { Some(Overlay::new(gpu, &e, &c.info, out)?) } else { None };
        let rd = VideoReader::open(gpu, &c.path)?;
        let crop = rd.area(e.crop(c.info.width, c.info.height));
        Ok(Self { clip, rd, conv: None, ov, crop, half: 0.5 / c.info.fps.max(1.0) as f64, now: None, next: None, ended: false, last: None, shown: f64::NAN })
    }

    /// `want` anında görünen kareye gelir.
    fn go(&mut self, want: f64, seg: (f64, f64)) -> Res<()> {
        if self.last.is_none_or(|(t, s)| s != seg || want < t - 1e-6 || want > t + 1.0) {
            self.rd.seek(want)?;
            (self.now, self.next, self.ended) = (None, None, false);
        }
        self.last = Some((want, seg));
        loop {
            while self.next.is_none() && !self.ended {
                match self.rd.next()? {
                    // Kesilip atılan bölümden tek kare bile görünmez
                    Some(f) if f.pts < seg.0 - self.half * 0.5 => {}
                    Some(f) if f.pts < seg.1 - self.half * 0.5 => self.next = Some(f),
                    _ => self.ended = true,
                }
            }
            if self.next.as_ref().is_some_and(|f| self.now.is_none() || f.pts <= want + 1e-4) {
                self.now = self.next.take();
            } else {
                return Ok(());
            }
        }
    }

    fn load(&mut self, st: &Stage) -> Res<()> {
        let f = self.now.as_ref().ok_or(tr!("klip okunamadı", "could not read the clip"))?;
        if f.pts == self.shown {
            return Ok(());
        }
        let ins = f.tex_size();
        if self.conv.as_ref().is_none_or(|c| c.in_size != ins) {
            self.conv = Some(Converter::new(&st.gpu, ins, DXGI_FORMAT_NV12, st.size, DXGI_FORMAT_B8G8R8A8_UNORM)?);
        }
        let whole = RECT { left: 0, top: 0, right: st.size.0 as i32, bottom: st.size.1 as i32 };
        let to = self.ov.as_ref().map_or(&st.tex.0, |o| &o.target);
        self.conv.as_mut().unwrap().blt(&f.tex, f.sub, to, 0, self.crop, whole)?;
        if let Some(o) = &self.ov {
            o.draw(f.pts)?;
            unsafe { st.gpu.ctx.CopyResource(&st.tex.0, &o.target) };
        }
        self.shown = f.pts;
        Ok(())
    }
}

type Soon = (usize, f64, std::thread::JoinHandle<Res<Source>>);

/// Montajın istenen anını çizer; önizleme ve dosyaya yazma bunu kullanır.
pub struct Show {
    st: Stage,
    title: String,
    vertical: bool,
    src: Option<Source>,
    /// Sıradaki sahne önden açılır, kesmelerde takılma olmaz
    soon: Option<Soon>,
}

impl Show {
    pub fn new(gpu: &Gpu, size: (u32, u32), vertical: bool) -> Res<Self> {
        Ok(Self { st: Stage::new(gpu, size)?, title: String::new(), vertical, src: None, soon: None })
    }

    pub fn out(&self) -> &ID3D11Texture2D {
        &self.st.out
    }

    /// `ahead`: kareler sırayla isteniyor
    pub fn draw(&mut self, parts: &Arc<Vec<Part>>, look: &Look, plan: &Plan, t: f64, half: f64, ahead: bool) -> Res<()> {
        let i = plan.index(t, half);
        let s = plan.shots.get(i).ok_or(tr!("Montajda sahne kalmadı", "The montage has no scenes left"))?;
        let t = (t - s.start).clamp(0.0, s.len);
        if self.soon.as_ref().is_some_and(|n| n.0 == s.clip && n.1 == s.from) {
            let (.., th) = self.soon.take().unwrap();
            self.src = None;
            self.src = Some(th.join().map_err(|_| tr!("klip açılamadı", "could not open the clip"))??);
        }
        if self.src.as_ref().is_none_or(|x| x.clip != s.clip) {
            self.src = None;
            self.src = Some(Source::open(&self.st.gpu, s.clip, &parts[s.clip], self.vertical, self.st.size)?);
        }
        let src = self.src.as_mut().unwrap();
        src.go(s.source(t), s.seg)?;
        src.load(&self.st)?;
        if let Some(n) = plan.shots.get(i + 1).filter(|n| ahead && self.soon.as_ref().is_none_or(|q| q.0 != n.clip || q.1 != n.from)) {
            let (gpu, parts, n, vertical, size) = (self.st.gpu.clone(), parts.clone(), n.clone(), self.vertical, self.st.size);
            self.soon = Some((n.clip, n.from, std::thread::spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                let mut s = Source::open(&gpu, n.clip, &parts[n.clip], vertical, size)?;
                s.go(n.from, n.seg)?;
                Ok(s)
            })));
        }
        if look.title.trim() != self.title {
            self.title = look.title.trim().into();
            self.st.title = if self.title.is_empty() { None } else { Some(Stage::title(&self.st.gpu, self.st.size, &self.title)?) };
        }
        let mut f = fx(look.style, &plan.shots, i, t, self.st.size.0 as f32 / self.st.size.1 as f32);
        if let Some((_, w, h)) = self.st.title.as_ref().filter(|_| i == 0) {
            let end = (s.len - 0.1).min(2.6);
            let x = ((t - 0.25) / 0.3).clamp(0.0, 1.0) as f32;
            let gone = ((end - t) / 0.3).clamp(0.0, 1.0) as f32;
            let k = 1.0 + 0.04 * (t / end) as f32;
            f.title = [0.5 - w * k / 2.0, 0.5 - h * k / 2.0, 0.5 + w * k / 2.0, 0.5 + h * k / 2.0];
            f.title_a = x * gone;
        }
        self.st.draw(&f);
        Ok(())
    }
}

/// Kısa kenarı `short` olan tuval
pub fn canvas(short: u32, vertical: bool) -> (u32, u32) {
    let long = (short as f64 * 16.0 / 9.0 / 2.0).round() as u32 * 2;
    if vertical { (short, long) } else { (long, short) }
}

pub fn make(parts: &Arc<Vec<Part>>, look: &Look, heard: Option<&Beats>, scenes: &[Scene], dst: &Path, pr: &Progress) -> Res<()> {
    let r = run(parts, look, heard, scenes, dst, pr);
    if r.is_err() {
        let _ = std::fs::remove_file(dst);
    }
    r
}

fn run(parts: &Arc<Vec<Part>>, look: &Look, heard: Option<&Beats>, scenes: &[Scene], dst: &Path, pr: &Progress) -> Res<()> {
    let p = Plan::new(parts, look, heard, scenes);
    let used = || p.shots.iter().map(|s| &parts[s.clip]);
    let short = used().map(|e| e.info.width.min(e.info.height)).max().unwrap_or(1080).clamp(720, 1440) & !1;
    let out = canvas(short, look.vertical);
    let fps = if used().any(|e| e.info.fps > 45.0) { 60 } else { 30 };
    log(&format!("montaj: {} klip, {} sahne, {:.1} sn, {out:?} @{fps}", p.shots.iter().map(|s| s.clip).collect::<std::collections::BTreeSet<_>>().len(), p.shots.len(), p.total));

    // Ses önce bütünüyle sıkıştırılır; ham hâli görüntü işlenirken yer tutmaz
    let mut sent = 0;
    let sound = {
        let mut pcm = sound(parts, look, heard, &p, &mut Sounds::default(), &|| pr.check())?;
        let mut out: Vec<(Vec<u8>, i64)> = vec![];
        let mut aac = Aac::new(192_000)?;
        pcm.resize(pcm.len().div_ceil(FRAME * 2) * FRAME * 2, 0.0);
        for (k, c) in pcm.chunks_exact(FRAME * 2).enumerate() {
            aac.encode(c, (k * FRAME) as i64 * 10_000_000 / 48000, &mut |d, t| {
                out.push((d.to_vec(), t));
                Ok(())
            })?;
        }
        out
    };
    pr.set(0.05);

    let gpu = Gpu::new(None)?;
    let bitrate = (out.0 as f64 * out.1 as f64 * fps as f64 * 0.16) as u32;
    let mut enc = VideoEncoder::new(&gpu, &EncoderCfg { codec: Codec::H264, width: out.0, height: out.1, fps, bitrate, offline: true })?;
    let tracks = vec![
        TrackDesc { name: "Video".into(), kind: Kind::Video { codec: Codec::H264, w: out.0, h: out.1, params: vec![] } },
        TrackDesc { name: "Ses".into(), kind: Kind::Audio { bitrate: 192_000 } },
    ];
    let mut mux = Muxer::create(dst, tracks, (p.total * (fps as f64 + 48.0)) as usize + 64)?;
    let mut show = Show::new(&gpu, out, look.vertical)?;
    let full = RECT { left: 0, top: 0, right: out.0 as i32, bottom: out.1 as i32 };
    let mut nv = Converter::new(&gpu, out, DXGI_FORMAT_B8G8R8A8_UNORM, out, DXGI_FORMAT_NV12)?;
    let (step, dur) = (1.0 / fps as f64, 10_000_000 / fps as i64);
    let mut started = false;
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
    for n in 0..(p.total * fps as f64).round() as i64 {
        pr.check()?;
        let t = n as f64 * step;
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
        show.draw(parts, look, &p, t, step / 2.0, true)?;
        nv.blt(show.out(), 0, &nv12, sub, full, full)?;
        enc.submit(&smp, (t * 1e7).round() as i64, dur)?;
        while started && sent < sound.len() && sound[sent].1 as f64 <= t * 1e7 {
            mux.sample(1, &sound[sent].0, sound[sent].1, FRAME_100NS, true)?;
            sent += 1;
        }
        pr.set(0.05 + 0.94 * t / p.total);
    }
    let mut err = Ok(());
    enc.finish(sink!(err))?;
    err?;
    for (d, t) in &sound[sent..] {
        mux.sample(1, d, *t, FRAME_100NS, true)?;
    }
    mux.finish()?;
    pr.set(1.0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(segments: Vec<(f64, f64)>) -> Part {
        let info = Info { duration: 60.0, width: 1920, height: 1080, fps: 60.0, ..Default::default() };
        let mut edit = Edit::new(&info);
        edit.segments = segments;
        Part { path: "a.mp4".into(), edit, info, moments: vec![(30.0, true), (10.0, true), (50.0, false)], level: 1.0, learned: Learned::default() }
    }

    fn look(style: Style) -> Look {
        Look { style, music: Music::Fast, vertical: false, game: 1.0, voices: false, title: String::new() }
    }

    #[test]
    fn moment_lands_on_the_beat_at_normal_speed_inside_the_cut() {
        for style in [Style::Cinema, Style::Plain] {
            for (seg, at) in [((0.0, 60.0), 30.0), ((10.0, 11.0), 10.9), ((5.0, 40.0), 39.9), ((5.0, 40.0), 5.0), ((3.0, 3.2), 3.1)] {
                for size in 0..=2 {
                    let p = Plan::new(&[part(vec![seg])], &look(style), None, &[Scene { clip: 0, at, size }]);
                    let s = &p.shots[0];
                    assert!(s.from >= seg.0 && s.source(s.len) <= seg.1, "{style:?} {s:?}");
                    // Kaynakta yer varsa görüntü bire bir hızda akar
                    if seg.1 - seg.0 > 0.5 {
                        assert!((s.source(s.len) - s.source(0.0) - s.len).abs() < 1e-6, "{style:?} {s:?}");
                    }
                    if size == 0 {
                        assert!((s.from - seg.0).abs() < 1e-9 && (s.len - (seg.1 - seg.0)).abs() < 1e-9);
                    }
                    if at == 30.0 {
                        assert!((s.source(s.hit) - at).abs() < 1e-6);
                    }
                }
            }
        }
    }

    #[test]
    fn scenes_follow_each_other_without_gaps() {
        let parts = [part(vec![(0.0, 60.0)]), part(vec![(0.0, 60.0)])];
        let l = look(Style::Plain);
        let v = suggest(&parts, &[0, 1], &l, None, 30);
        let p = Plan::new(&parts, &l, None, &v);
        assert!(v.iter().any(|s| s.clip == 1) && (p.total - 30.0).abs() < 18.0);
        for (i, w) in p.shots.windows(2).enumerate() {
            assert!((w[0].start + w[0].len - w[1].start).abs() < 1e-9);
            assert_eq!(p.index(w[1].start, 0.0), i + 1);
        }
        // Süre verilmediyse durgun an alınmaz
        assert!(suggest(&parts, &[0, 1], &l, None, 0).iter().all(|s| s.at != 50.0));
        // Yalnızca istenen klipler girer
        assert!(suggest(&parts, &[1], &l, None, 0).iter().all(|s| s.clip == 1));
    }

    #[test]
    fn trimmed_clips_enter_as_they_are() {
        let parts = [part(vec![(12.3, 20.0), (25.0, 26.1)]), part(vec![(0.0, 60.0)]), part(vec![(40.0, 47.77)])];
        let b = Beats { times: (0..40).map(|i| i as f64 * 0.47).collect(), power: vec![0.1; 40], phase: 0, loud: 0.1 };
        for (music, heard) in [(Music::None, None), (Music::Fast, None), (Music::File("m.mp3".into()), Some(&b))] {
            for length in [0, 15, 60] {
                let l = Look { music: music.clone(), ..look(Style::Plain) };
                let v = suggest(&parts, &[0, 1, 2], &l, heard, length);
                let p = Plan::new(&parts, &l, heard, &v);
                let cut: Vec<_> = p.shots.iter().filter(|s| s.clip != 1).map(|s| (s.from, s.from + s.len)).collect();
                assert_eq!(cut.len(), 3);
                for (a, b) in cut.iter().zip([(12.3, 20.0), (25.0, 26.1), (40.0, 47.77)]) {
                    assert!((a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9, "{a:?} {b:?}");
                }
                assert!(p.shots.iter().any(|s| s.clip == 1));
                for w in p.shots.windows(2) {
                    assert!((w[0].start + w[0].len - w[1].start).abs() < 1e-9);
                }
                let end = p.shots.last().unwrap();
                assert!((end.start + end.len - p.total).abs() < 1e-9 && p.parts.iter().all(|m| m.1 < p.total));
            }
        }
    }

    #[test]
    fn every_clip_appears_and_length_is_kept() {
        for (n, budget) in [(1, 9), (3, 12), (10, 35), (40, 16)] {
            let v = share_out(&vec![6; n], budget);
            assert!(v.len() == n && v.iter().all(|x| x.0 >= 1 && x.0 <= 6));
            let used: usize = v.iter().map(|x| x.0 + x.1 as usize).sum();
            assert!(used <= budget.max(n + 1), "{n} klip {used}/{budget}");
        }
    }

    #[test]
    fn music_restarts_when_it_is_short() {
        let b = Beats { times: (0..20).map(|i| i as f64 * 0.5).collect(), power: vec![0.1; 20], phase: 0, loud: 0.1 };
        let s = score(&b, 4, 60);
        assert_eq!(s.beats.len(), 61);
        assert!(s.beats.windows(2).all(|w| (w[1] - w[0] - 0.5).abs() < 1e-9) && s.parts.len() > 1);
    }
}
