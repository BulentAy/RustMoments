//! Seçilen kliplerden müziğe uyan, efektli montaj: her klibin öne çıkan anı bir vuruşa oturur,
//! o ana kadar görüntü hızlanır, anın kendisinde yavaşlar; kliplerin arasında hareketli geçişler olur.
use super::decode::{AudioReader, Frame, VideoReader};
use super::export::{Aspect, Edit, Overlay};
use super::image::Image;
use super::mp4::{probe, video_load, Info, Kind, Muxer, TrackDesc};
use super::rhythm::{add, compose, listen, moments, Beats, Noise, RATE};
use super::text;
use crate::config::Codec;
use crate::discord::Progress;
use crate::engine::aac::{Aac, FRAME, FRAME_100NS};
use crate::engine::encoder::{EncoderCfg, VideoEncoder};
use crate::engine::gpu::{bytes, compile, srv, Converter, Gpu};
use crate::util::{log, Ctx, Res};
use std::f32::consts::TAU;
use std::path::{Path, PathBuf};
use windows::core::s;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Style {
    /// Hız oyunları, sarsıntı, hareketli geçişler
    Lively,
    /// Ağır çekim, sinema bantları, yumuşak geçişler
    Cinema,
    /// Yalnızca vuruşlarda kesme
    Plain,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Music {
    None,
    Fast,
    Calm,
    File(PathBuf),
}

pub struct Montage {
    /// Klipler ve varsa kırpma, ses, örtü düzenlemeleri
    pub clips: Vec<(PathBuf, Edit)>,
    pub style: Style,
    pub music: Music,
    pub vertical: bool,
    /// Saniye; 0 = klip sayısına göre
    pub length: u32,
    /// Oyun sesinin düzeyi 0..1
    pub game: f32,
    /// Mikrofon ve sohbet de duyulsun
    pub voices: bool,
    /// Geçiş ve vuruş sesleri
    pub sfx: bool,
    pub title: String,
}

/// Bir klibin montajda ne kadar ve nasıl göründüğü
struct Shot {
    clip: usize,
    /// Kaynakta kullanılabilecek aralık
    seg: (f64, f64),
    /// Vuruşa oturan an (kaynak)
    at: f64,
    /// Çıkıştaki başlangıç ve süre
    start: f64,
    len: f64,
    /// Vurucu anın bu parçanın başına uzaklığı
    hit: f64,
    big: bool,
    /// Önceki parçayla aynı klipten
    same: bool,
    /// Vurucu ana göre kaynak ilerlemesi, saniyede `STEPS` nokta
    warp: Vec<f64>,
    /// Kaynak yetmediğinde öncesinin ve sonrasının yavaşlatılması
    fit: (f64, f64),
}

const STEPS: f64 = 480.0;

fn smooth(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Çıkıştaki `t` anında oynatma hızı
fn speed(style: Style, t: f64, hit: f64, len: f64, first: bool) -> f64 {
    let mix = |a: f64, b: f64, k: f64| a + (b - a) * smooth(k);
    let after = len - hit;
    match style {
        Style::Plain => 1.0,
        Style::Lively if t < hit => mix(if first { 1.15 } else { 2.1 }, 1.0, t / (hit - 0.1).max(0.05)),
        Style::Lively => {
            let hold = (after * 0.5).min(0.95);
            let x = t - hit;
            if x < hold { mix(1.0, 0.38, x / 0.07) } else { mix(0.38, 1.9, (x - hold) / (after - hold).max(0.05)) }
        }
        Style::Cinema if t < hit => mix(1.1, 0.75, t / hit.max(0.05)),
        Style::Cinema => {
            let x = t - hit;
            if x < after * 0.6 { mix(0.75, 0.45, x / 0.25) } else { mix(0.45, 1.0, (x - after * 0.6) / (after * 0.4).max(0.05)) }
        }
    }
}

impl Shot {
    /// Çıkıştaki `t` (parçanın başından) anında görünen kaynak anı
    fn source(&self, t: f64) -> f64 {
        let x = (t * STEPS).clamp(0.0, (self.warp.len() - 1) as f64);
        let i = (x as usize).min(self.warp.len() - 2);
        let w = self.warp[i] + (self.warp[i + 1] - self.warp[i]) * (x - i as f64);
        (self.at + w * if w < 0.0 { self.fit.0 } else { self.fit.1 }).clamp(self.seg.0, self.seg.1)
    }

    fn shape(&mut self, style: Style, first: bool) {
        let n = (self.len * STEPS).ceil() as usize + 1;
        let mut s = 0.0;
        self.warp = (0..=n).map(|i| {
            let w = s;
            s += speed(style, i as f64 / STEPS, self.hit, self.len, first) / STEPS;
            w
        }).collect();
        let zero = self.warp[((self.hit * STEPS) as usize).min(n)];
        self.warp.iter_mut().for_each(|w| *w -= zero);
        let (before, after) = (-self.warp[0], self.warp[n]);
        let room = self.seg.1 - self.seg.0;
        // Kısa parçada an, öncesine ve sonrasına orantılı yer kalacak biçimde kayar
        let k = (room / (before + after)).min(1.0);
        self.at = self.at.clamp(self.seg.0 + before * k * 0.999, (self.seg.1 - after * k * 0.999).max(self.seg.0 + before * k * 0.999));
        self.fit = (k, k);
    }
}

/// Bir parçanın yaklaşık kaç vuruş süreceği (2, 4 ya da 8)
fn unit(style: Style, period: f64) -> usize {
    let want: f64 = match style {
        Style::Lively => 1.75,
        Style::Cinema => 2.4,
        Style::Plain => 2.2,
    };
    let far = |n: usize| (n as f64 * period / want).ln().abs();
    [2, 4, 8].into_iter().min_by(|&a, &b| far(a).total_cmp(&far(b))).unwrap()
}

/// Klip başına alınacak anlar; her klip en az bir kez görünür, kalan süre sıradaki en iyi anlara gider.
fn share_out(found: &[usize], u: usize, budget: usize) -> Vec<(usize, bool)> {
    let n = found.len();
    // İlk parça girişle birlikte 3 birim
    let mut left = budget as i64 - u as i64;
    let mut big = 0;
    for _ in 0..n {
        left -= u as i64;
    }
    while big < n && left >= u as i64 {
        big += 1;
        left -= u as i64;
    }
    let mut extra = vec![0usize; n];
    let mut any = true;
    while any && left >= u as i64 {
        any = false;
        for i in 0..n {
            if left >= u as i64 && extra[i] + 1 < found[i] {
                extra[i] += 1;
                left -= u as i64;
                any = true;
            }
        }
    }
    (0..n).map(|i| (extra[i] + 1, i < big || i == 0)).collect()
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

fn readers(p: &Path, e: &Edit, info: &Info, voices: bool, detect: bool) -> Res<Vec<(AudioReader, f32)>> {
    let named = e.audio.iter().any(|a| a.name == "Ses");
    let mut v = vec![];
    for a in &e.audio {
        let voice = named && a.name != "Ses";
        if a.index >= info.audio.len() || voice && (detect || !voices) || !detect && (a.muted || a.volume < 0.001) {
            continue;
        }
        v.push((AudioReader::open(p, a.index)?, if detect { 1.0 } else { a.volume }));
    }
    Ok(v)
}

fn limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.65 { x } else { x.signum() * (0.65 + 0.24 * ((a - 0.65) / 0.24).tanh()) }
}

fn whoosh(out: &mut [f32], cut: f64, g: f32, n: &mut Noise) {
    let (mut a, mut b) = (0f32, 0f32);
    add(out, cut - 0.22, 0.5, 0.0, |x| {
        let k = x - 0.22;
        // Kesmeye doğru yükselip hızla sönen, tizleşen hışırtı
        let e = if k < 0.0 { ((k + 0.22) / 0.22).powi(3) } else { (-k / 0.07).exp() };
        let f = 0.05 + 0.30 * e;
        a += (n.next() - a) * f;
        b += (a - b) * f * 0.35;
        (a - b) * e * g
    });
}
fn boom(out: &mut [f32], t: f64, g: f32, n: &mut Noise) {
    let (mut ph, mut lo) = (0f32, 0f32);
    add(out, t, 0.9, 0.0, |x| {
        ph += (34.0 + 95.0 * (-x / 0.05).exp()) / RATE as f32;
        lo += (n.next() - lo) * 0.12;
        ((ph * TAU).sin() * (-x / 0.22).exp() + lo * (-x / 0.05).exp() * 0.9) * g
    });
}

struct Plan {
    shots: Vec<Shot>,
    /// Her klibin sesini aynı düzeye getiren çarpan
    level: Vec<f32>,
    beats: Vec<f64>,
    total: f64,
    pcm: Vec<f32>,
}

fn arrange(m: &Montage, edits: &[(PathBuf, Edit, Info)], pr: &Progress) -> Res<Plan> {
    let check = || pr.check();
    let heard = match &m.music {
        Music::File(p) => {
            let mut r = AudioReader::open_any(p).map_err(|_| "Bu müzik dosyası açılamadı; başka bir dosya dene")?;
            Some(listen(&mut r, &check)?)
        }
        _ => None,
    };
    let period = match (&heard, &m.music) {
        (Some(b), _) => b.period(),
        (_, Music::Fast) => 60.0 / 140.0,
        (_, Music::Calm) => 60.0 / 90.0,
        _ => 0.5,
    };
    let u = unit(m.style, period);
    let want = if m.length > 0 { m.length as f64 } else { (edits.len() as f64 * 6.0).clamp(15.0, 90.0) };
    let budget = ((want / period / u as f64).round() as usize * u).max(u * 3);
    pr.set(0.05);

    let mut found = vec![];
    let mut level = vec![];
    for (i, (p, e, info)) in edits.iter().enumerate() {
        let segs: Vec<_> = e.segments.iter().copied().filter(|s| s.1 - s.0 >= 0.4).collect();
        let segs = if segs.is_empty() { e.segments.clone() } else { segs };
        let mut rd: Vec<_> = readers(p, e, info, false, true)?.into_iter().map(|r| r.0).collect();
        let (list, loud) = moments(&mut rd, &segs, &video_load(p), m.length == 0, &check)?;
        // Sessiz klip aşırı yükseltilmez
        level.push(if loud > 0.004 { (0.17 / loud).clamp(0.25, 4.0) } else { 1.0 });
        found.push(list.into_iter().map(|(k, t)| (segs[k], t)).collect::<Vec<_>>());
        pr.set(0.05 + 0.13 * (i + 1) as f64 / edits.len() as f64);
    }

    let plan = share_out(&found.iter().map(Vec::len).collect::<Vec<_>>(), u, budget);
    let mut shots: Vec<(Shot, usize, usize)> = vec![];
    for (clip, (count, big)) in plan.into_iter().enumerate() {
        let best = found[clip][0].1;
        let mut pick = found[clip][..count].to_vec();
        pick.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (k, (seg, at)) in pick.into_iter().enumerate() {
            let first = shots.is_empty();
            let big = big && at == best;
            let (hit, len) = if first { (u * 2, u * 3) } else if big { (u, u * 2) } else { (u / 2, u) };
            shots.push((Shot { clip, seg, at, start: 0.0, len: 0.0, hit: 0.0, big: big || first, same: k > 0, warp: vec![], fit: (1.0, 1.0) }, hit, len));
        }
    }
    let count: usize = shots.iter().map(|s| s.2).sum();
    let lead = u * 2;
    let sc = match &heard {
        Some(b) if b.times.len() > lead + 2 => score(b, lead, count),
        _ => Score { beats: (0..=count).map(|i| i as f64 * period).collect(), parts: vec![(0.0, 0.0)] },
    };
    let mut at = 0;
    for (s, hit, len) in &mut shots {
        s.start = sc.beats[at];
        s.hit = sc.beats[at + *hit] - s.start;
        s.len = sc.beats[at + *len] - s.start;
        at += *len;
    }
    let mut shots: Vec<Shot> = shots.into_iter().map(|s| s.0).collect();
    for (i, s) in shots.iter_mut().enumerate() {
        s.shape(m.style, i == 0);
    }
    let total = sc.beats[count];

    // Müzik
    let size = (total * RATE).ceil() as usize * 2;
    let mut pcm = match (&m.music, &heard) {
        (Music::File(p), Some(b)) => {
            let mut out = vec![0f32; size];
            let gain = (0.17 / b.loud.max(0.01)).clamp(0.2, 4.0);
            let mut r = AudioReader::open_any(p)?;
            for (k, &(src, from)) in sc.parts.iter().enumerate() {
                let to = sc.parts.get(k + 1).map_or(total, |n| n.1);
                let (a, z) = ((from * RATE) as usize * 2, ((to * RATE) as usize * 2).min(size));
                r.seek(src)?;
                for (j, c) in out[a..z].chunks_mut(96000).enumerate() {
                    pr.check()?;
                    r.mix((src * RATE) as i64 + j as i64 * 48000, c, gain)?;
                }
                let n = (z - a) / 2;
                for i in 0..n.min(480) {
                    let g = i as f32 / 480.0;
                    for q in [a + i * 2, z - 2 - i * 2] {
                        out[q] *= g;
                        out[q + 1] *= g;
                    }
                }
            }
            out
        }
        (Music::Fast, _) => compose(true, total + 0.001, period, lead),
        (Music::Calm, _) => compose(false, total + 0.001, period, lead),
        _ => vec![0f32; size],
    };
    pcm.resize(size, 0.0);
    let music = m.music != Music::None;
    // Vurucu anda müzik kısa süre geri çekilir, oyun sesi öne çıkar
    if music && m.game > 0.0 {
        for s in &shots {
            let from = ((s.start + s.hit) * RATE) as usize;
            for i in 0..(0.9 * RATE) as usize {
                let Some(f) = pcm.get_mut((from + i) * 2..(from + i) * 2 + 2) else { break };
                let x = i as f32 / RATE as f32;
                let g = 1.0 - 0.45 * m.game * (x / 0.01).min(1.0) * (-x / 0.2).exp();
                f[0] *= g;
                f[1] *= g;
            }
        }
    }
    for (i, s) in shots.iter().enumerate() {
        pr.check()?;
        let (p, e, info) = &edits[s.clip];
        let mut rd = readers(p, e, info, m.voices, false)?;
        if m.game > 0.0 && !rd.is_empty() {
            let (a, z) = (s.source(0.0), s.source(s.len));
            let first = (a * RATE) as i64;
            let mut src = vec![0f32; ((z - a) * RATE) as usize * 2 + 8];
            for (r, g) in &mut rd {
                r.seek(a)?;
                for (j, c) in src.chunks_mut(96000).enumerate() {
                    r.mix(first + j as i64 * 48000, c, *g)?;
                }
            }
            let gain = level[s.clip] * m.game * if music { 1.15 } else { 1.0 };
            add_warped(&mut pcm, &src, s, first, gain);
        }
        if m.sfx && m.style != Style::Plain {
            let mut n = Noise(0x9E37_79B9 ^ (i as u32 + 1) * 7919);
            let k = if m.style == Style::Lively { 1.0 } else { 0.5 };
            if i > 0 {
                whoosh(&mut pcm, s.start, k * if s.same { 0.35 } else { 0.75 }, &mut n);
            }
            if s.big {
                boom(&mut pcm, s.start + s.hit, 0.42 * k, &mut n);
            }
        }
    }
    let end = pcm.len() / 2;
    for (i, f) in pcm.chunks_exact_mut(2).enumerate() {
        let g = ((end - i) as f32 / (RATE as f32 * 0.9)).min(1.0);
        f[0] = limit(f[0]) * g;
        f[1] = limit(f[1]) * g;
    }
    Ok(Plan { shots, level, beats: sc.beats, total, pcm })
}

/// Oyun sesini görüntüyle aynı hız eğrisinden geçirip ekler; ağır çekimde ses de kalınlaşır.
fn add_warped(out: &mut [f32], src: &[f32], s: &Shot, first: i64, gain: f32) {
    let from = (s.start * RATE).round() as usize;
    let n = (s.len * RATE) as usize;
    for i in 0..n {
        let x = s.source(i as f64 / RATE) * RATE - first as f64;
        let k = x.max(0.0) as usize;
        let f = (x - k as f64) as f32;
        let (Some(a), Some(o)) = (src.get(k * 2..k * 2 + 4), out.get_mut((from + i) * 2..(from + i) * 2 + 2)) else { continue };
        let g = gain * (i.min(n - i) as f32 / 480.0).min(1.0);
        o[0] += (a[0] + (a[2] - a[0]) * f) * g;
        o[1] += (a[1] + (a[3] - a[1]) * f) * g;
    }
}

/// Bir karenin efekt değerleri; gölgelendiricideki sabitlerle aynı sırada
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Fx {
    off: [f32; 2],
    /// Yöne bağlı bulanıklık
    dir: [f32; 2],
    zoom: f32,
    rot: f32,
    radial: f32,
    split: f32,
    /// İki kaynak karenin karışımı
    mix: f32,
    flash: f32,
    fade: f32,
    contrast: f32,
    sat: f32,
    vignette: f32,
    bars: f32,
    aspect: f32,
    title: [f32; 4],
    title_a: f32,
    pad: [f32; 3],
}

const HLSL: &str = r#"
cbuffer C : register(b0) {
  float2 off; float2 dir; float zoom, rot, radial, split; float mixk, flash, fade, contrast; float sat, vignette, bars, aspect; float4 title; float title_a; float3 pad;
};
Texture2D a : register(t0); Texture2D b : register(t1); Texture2D c : register(t2); SamplerState s : register(s0);
struct V { float4 pos : SV_POSITION; float2 uv : TEXCOORD0; };
V vs(uint i : SV_VertexID) { V o; o.uv = float2((i << 1) & 2, i & 2); o.pos = float4(o.uv * float2(2, -2) + float2(-1, 1), 0, 1); return o; }
float2 mirror(float2 u) { return 1 - abs(frac(u * 0.5) * 2 - 1); }
float3 pick(float2 u) {
  u = mirror(u);
  float3 x = a.SampleLevel(s, u, 0).rgb;
  [branch] if (mixk > 0) x = lerp(x, b.SampleLevel(s, u, 0).rgb, mixk);
  return x;
}
float3 view(float2 u) {
  [branch] if (radial > 0.001 || dot(dir, dir) > 1e-7) {
    float3 t = 0;
    float j = frac(sin(dot(u, float2(12.9898, 78.233))) * 43758.5453) - 0.5;
    for (int i = 0; i < 20; i++) { float k = (i + 0.5 + j) / 20 - 0.5; t += pick(u + dir * k + (u - 0.5) * radial * k); }
    return t / 20;
  }
  return pick(u);
}
float4 ps(V i) : SV_TARGET {
  float2 p = i.uv - 0.5;
  p.x *= aspect;
  float sn, cs; sincos(rot, sn, cs);
  p = float2(p.x * cs - p.y * sn, p.x * sn + p.y * cs) / zoom;
  p.x /= aspect;
  float2 u = p + 0.5 + off;
  float3 x = view(u);
  [branch] if (split > 0.0002) { x.r = view(u + float2(split, 0) + p * split).r; x.b = view(u - float2(split, 0) - p * split).b; }
  x = lerp(dot(x, float3(0.2126, 0.7152, 0.0722)).xxx, x, sat);
  x = (x - 0.5) * contrast + 0.5;
  float2 q = i.uv - 0.5;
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

/// `i`. parçanın başından `t` saniye sonraki görünüm
fn look(m: Style, shots: &[Shot], beats: &[f64], i: usize, t: f64, aspect: f32) -> Fx {
    let s = &shots[i];
    let (first, last) = (i == 0, i + 1 == shots.len());
    let mut f = Fx { off: [0.0; 2], dir: [0.0; 2], zoom: 1.0, rot: 0.0, radial: 0.0, split: 0.0, mix: 0.0, flash: 0.0, fade: 1.0, contrast: 1.0, sat: 1.0, vignette: 0.0, bars: 0.0, aspect, title: [0.0; 4], title_a: 0.0, pad: [0.0; 3] };
    let x = (t - s.hit) as f32;
    let ex = |tau: f32| if x >= 0.0 { (-x / tau).exp() } else { 0.0 };
    let force = if s.big { 1.0 } else { 0.6 };
    match m {
        Style::Lively => {
            (f.contrast, f.sat, f.vignette) = (1.07, 1.16, 0.35);
            // Vurucu ana yaklaşırken içeri süzülür, anda sıçrar
            f.zoom += 0.05 * smooth(t / s.hit) as f32 * force + (0.17 * ex(0.22) + if x > 0.0 { 0.05 } else { 0.0 }) * force;
            f.split = 0.011 * ex(0.13) * force;
            f.flash = 0.34 * ex(0.07) * force;
            f.radial = 0.16 * ex(0.09) * force;
            let k = 0.016 * ex(0.17) * force;
            f.off = [k * (x * 83.0).sin(), k * (x * 97.0 + 1.3).cos()];
            f.rot = 0.018 * ex(0.2) * (x * 61.0).sin() * force;
            let now = s.start + t;
            let b = beats.partition_point(|b| *b <= now + 1e-6);
            if b > 0 && x < 0.0 && !first {
                f.zoom += 0.022 * (-(now - beats[b - 1]) as f32 / 0.09).exp();
            }
        }
        Style::Cinema => {
            (f.contrast, f.sat, f.vignette) = (1.1, 0.92, 0.5);
            f.bars = if aspect > 1.0 { ((1.0 - aspect / 2.39) / 2.0).max(0.0) } else { 0.0 };
            f.zoom += 0.10 * (t / s.len) as f32;
            f.flash = 0.10 * ex(0.18) * force;
        }
        Style::Plain => {}
    }
    // Geçişler: çıkan parça hızlanarak gider, gelen parça yavaşlayarak oturur
    let kind = |k: usize, same: bool| if same { 1 } else { [0, 1, 2, 3, 4, 5][k * 5 % 6] };
    let out = if last { 0.0 } else { (1.0 - (s.len - t) / 0.15).clamp(0.0, 1.0) as f32 };
    let inn = if first { 0.0 } else { (1.0 - t / 0.24).clamp(0.0, 1.0) as f32 };
    match m {
        Style::Lively => {
            for (q, k, way) in [(out * out, kind(i + 1, shots.get(i + 1).is_some_and(|n| n.same)), 1.0f32), (inn * inn, kind(i, s.same), -1.0)] {
                if q <= 0.0 {
                    continue;
                }
                match k {
                    0 | 2 => {
                        let d = if k == 0 { 1.0 } else { -1.0 };
                        f.off[0] += way * d * 0.55 * q;
                        f.dir[0] += 0.34 * q;
                    }
                    4 => {
                        f.off[1] += way * 0.55 * q;
                        f.dir[1] += 0.34 * q;
                    }
                    3 => {
                        f.rot += way * 0.75 * q;
                        f.zoom *= 1.0 + 0.45 * q;
                        f.radial += 0.35 * q;
                    }
                    5 => {
                        f.split += 0.05 * q;
                        f.off[0] += 0.05 * q * ((t * 47.0).floor() as f32 * 2.4).sin();
                        f.flash += 0.30 * q;
                    }
                    _ => {
                        f.zoom *= if way > 0.0 { 1.0 + 0.9 * q } else { 1.0 / (1.0 + 0.55 * q) };
                        f.radial += 0.55 * q;
                    }
                }
            }
        }
        Style::Cinema => f.fade *= 1.0 - smooth(((1.0 - (s.len - t) / 0.2).clamp(0.0, 1.0) * if last { 0.0 } else { 1.0 }).max((1.0 - t / 0.2).clamp(0.0, 1.0) * if first { 0.0 } else { 1.0 })) as f32,
        Style::Plain => {}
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
    /// Kaynağın art arda iki karesi
    tex: [(ID3D11Texture2D, ID3D11ShaderResourceView, f64); 2],
    title: Option<(ID3D11ShaderResourceView, f32, f32)>,
    out: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    size: (u32, u32),
}

impl Stage {
    fn new(gpu: &Gpu, size: (u32, u32), title: &str) -> Res<Self> {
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
            let slot = || -> Res<_> {
                let t = make()?;
                let v = srv(gpu, &t)?;
                Ok((t, v, f64::NAN))
            };
            let tex = [slot()?, slot()?];
            let out = make()?;
            d.CreateRenderTargetView(&out, None, Some(&mut rtv)).ctx("yüzey")?;
            let title = if title.trim().is_empty() { None } else { Some(Self::title(gpu, size, title.trim())?) };
            Ok(Self { gpu: gpu.clone(), vs: vs.unwrap(), ps: ps.unwrap(), cb: cb.unwrap(), sampler: sampler.unwrap(), raster: raster.unwrap(), tex, title, out, rtv: rtv.unwrap(), size })
        }
    }

    fn title(gpu: &Gpu, size: (u32, u32), t: &str) -> Res<(ID3D11ShaderResourceView, f32, f32)> {
        let short = size.0.min(size.1) as f32;
        let make = |px: f32| -> Res<Image> { text::raster(t, "Impact", px, [255, 255, 255], true, false) };
        let mut i = make(short * 0.17)?;
        let room = size.0 as f32 * 0.84;
        if i.w as f32 > room {
            i = make(short * 0.17 * room / i.w as f32)?;
        }
        let desc = D3D11_TEXTURE2D_DESC { Width: i.w, Height: i.h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default() };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: i.bgra.as_ptr() as _, SysMemPitch: i.w * 4, SysMemSlicePitch: 0 };
        let mut x = None;
        unsafe { gpu.dev.CreateTexture2D(&desc, Some(&init), Some(&mut x)).ctx("başlık")? };
        Ok((srv(gpu, &x.unwrap())?, i.w as f32 / size.0 as f32, i.h as f32 / size.1 as f32))
    }

    fn draw(&self, (a, b): (usize, usize), f: &Fx) {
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
            c.PSSetShaderResources(0, Some(&[Some(self.tex[a].1.clone()), Some(self.tex[b].1.clone()), self.title.as_ref().map(|t| t.0.clone())]));
            c.Draw(3, 0);
            c.PSSetShaderResources(0, Some(&[None, None, None]));
            c.OMSetRenderTargets(None, None);
        }
    }
}

/// Açık klip: kareleri sırayla okur ve tuval boyutuna getirir
struct Source {
    clip: usize,
    rd: VideoReader,
    conv: Option<Converter>,
    ov: Option<Overlay>,
    crop: RECT,
}

impl Source {
    fn open(gpu: &Gpu, clip: usize, (p, e, info): &(PathBuf, Edit, Info), out: (u32, u32)) -> Res<Self> {
        let ov = if e.layered() { Some(Overlay::new(gpu, e, info, out)?) } else { None };
        let rd = VideoReader::open(gpu, p)?;
        let crop = rd.area(e.crop(info.width, info.height));
        Ok(Self { clip, rd, conv: None, ov, crop })
    }

    /// Kare için dolu dokunun sırası; gerekirse `keep` dışındakine çevirir.
    fn load(&mut self, st: &mut Stage, f: &Frame, keep: Option<usize>) -> Res<usize> {
        if let Some(i) = st.tex.iter().position(|t| t.2 == f.pts) {
            return Ok(i);
        }
        let i = keep.map_or(0, |k| 1 - k);
        let ins = f.tex_size();
        if self.conv.as_ref().is_none_or(|c| c.in_size != ins) {
            self.conv = Some(Converter::new(&st.gpu, ins, DXGI_FORMAT_NV12, st.size, DXGI_FORMAT_B8G8R8A8_UNORM)?);
        }
        let whole = RECT { left: 0, top: 0, right: st.size.0 as i32, bottom: st.size.1 as i32 };
        let to = self.ov.as_ref().map_or(&st.tex[i].0, |o| &o.target);
        self.conv.as_mut().unwrap().blt(&f.tex, f.sub, to, 0, self.crop, whole)?;
        if let Some(o) = &self.ov {
            o.draw(f.pts)?;
            unsafe { st.gpu.ctx.CopyResource(&st.tex[i].0, &o.target) };
        }
        st.tex[i].2 = f.pts;
        Ok(i)
    }
}

fn canvas(m: &Montage, edits: &[(PathBuf, Edit, Info)]) -> ((u32, u32), u32) {
    let short = edits.iter().map(|e| e.2.width.min(e.2.height)).max().unwrap_or(1080).clamp(720, 1440) & !1;
    let long = (short as f64 * 16.0 / 9.0 / 2.0).round() as u32 * 2;
    let fps = if edits.iter().any(|e| e.2.fps > 45.0) { 60 } else { 30 };
    (if m.vertical { (short, long) } else { (long, short) }, fps)
}

pub fn make(m: &Montage, dst: &Path, pr: &Progress) -> Res<()> {
    let r = run(m, dst, pr);
    if r.is_err() {
        let _ = std::fs::remove_file(dst);
    }
    r
}

fn run(m: &Montage, dst: &Path, pr: &Progress) -> Res<()> {
    let aspect = if m.vertical { Aspect::Vertical } else { Aspect::Wide };
    let mut edits = vec![];
    for (p, e) in &m.clips {
        let info = probe(p)?;
        let mut e = e.clone();
        if e.duration() < 0.05 || info.width == 0 {
            continue;
        }
        if e.aspect != aspect {
            (e.aspect, e.crop_pos) = (aspect, 0.5);
        }
        edits.push((p.clone(), e, info));
    }
    if edits.is_empty() {
        return Err("Montaj için klip seçilmedi".into());
    }
    let mut p = arrange(m, &edits, pr)?;
    let (out, fps) = canvas(m, &edits);
    log(&format!("montaj: {} klip, {} parça, {:.1} sn, {:?} @{fps}, ses {:?}", edits.len(), p.shots.len(), p.total, out, p.level));

    // Ses önce bütünüyle sıkıştırılır; ham hâli görüntü işlenirken yer tutmaz
    let mut sound: Vec<(Vec<u8>, i64)> = vec![];
    let mut aac = Aac::new(192_000)?;
    let whole = p.pcm.len().div_ceil(FRAME * 2) * FRAME * 2;
    p.pcm.resize(whole, 0.0);
    for (k, c) in p.pcm.chunks_exact(FRAME * 2).enumerate() {
        aac.encode(c, (k * FRAME) as i64 * 10_000_000 / 48000, &mut |d, t| {
            sound.push((d.to_vec(), t));
            Ok(())
        })?;
    }
    p.pcm = vec![];
    pr.set(0.22);

    let gpu = Gpu::new(None)?;
    let bitrate = (out.0 as f64 * out.1 as f64 * fps as f64 * 0.16) as u32;
    let mut enc = VideoEncoder::new(&gpu, &EncoderCfg { codec: Codec::H264, width: out.0, height: out.1, fps, bitrate, offline: true })?;
    let tracks = vec![
        TrackDesc { name: "Video".into(), kind: Kind::Video { codec: Codec::H264, w: out.0, h: out.1, params: vec![] } },
        TrackDesc { name: "Ses".into(), kind: Kind::Audio { bitrate: 192_000 } },
    ];
    let mut mux = Muxer::create(dst, tracks, (p.total * (fps as f64 + 48.0)) as usize + 64)?;
    let mut st = Stage::new(&gpu, out, &m.title)?;
    let full = RECT { left: 0, top: 0, right: out.0 as i32, bottom: out.1 as i32 };
    let mut nv = Converter::new(&gpu, out, DXGI_FORMAT_B8G8R8A8_UNORM, out, DXGI_FORMAT_NV12)?;
    let (step, dur) = (1.0 / fps as f64, 10_000_000 / fps as i64);
    let mut started = false;
    let mut sent = 0;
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
    let mut src: Option<Source> = None;
    for i in 0..p.shots.len() {
        let s = &p.shots[i];
        if src.as_ref().is_none_or(|x| x.clip != s.clip) {
            drop(src.take());
            src = Some(Source::open(&gpu, s.clip, &edits[s.clip], out)?);
        }
        let so = src.as_mut().unwrap();
        st.tex[0].2 = f64::NAN;
        st.tex[1].2 = f64::NAN;
        so.rd.seek(s.source(0.0))?;
        let half = 0.5 / edits[s.clip].2.fps.max(1.0) as f64;
        let mut now: Option<Frame> = None;
        let mut next: Option<Frame> = None;
        let mut ended = false;
        let end = ((s.start + s.len) * fps as f64).round() as i64;
        for n in (s.start * fps as f64).round() as i64..end {
            pr.check()?;
            let t = (n as f64 * step - s.start).clamp(0.0, s.len);
            let want = s.source(t);
            loop {
                while next.is_none() && !ended {
                    match so.rd.next()? {
                        // Kesilip atılan bölümden tek kare bile görünmez
                        Some(f) if f.pts < s.seg.0 - half * 0.5 => {}
                        Some(f) if f.pts < s.seg.1 - half * 0.5 => next = Some(f),
                        _ => ended = true,
                    }
                }
                if next.as_ref().is_some_and(|f| now.is_none() || f.pts <= want + 1e-4) {
                    now = next.take();
                } else {
                    break;
                }
            }
            let Some(a) = &now else { return Err("klip okunamadı".into()) };
            let ai = so.load(&mut st, a, None)?;
            let mut fx = look(m.style, &p.shots, &p.beats, i, t, out.0 as f32 / out.1 as f32);
            let mut bi = ai;
            // Ağır çekimde ara kareler karıştırılır; hızlı bölümde gerek yok
            let slow = (s.source(t + step) - want) < step * 0.93;
            if let Some(b) = next.as_ref().filter(|b| slow && b.pts - a.pts < 0.1) {
                let k = ((want - a.pts) / (b.pts - a.pts).max(1e-4)).clamp(0.0, 1.0);
                if k > 0.03 {
                    bi = so.load(&mut st, b, Some(ai))?;
                    fx.mix = k as f32;
                }
            }
            if let Some((_, w, h)) = st.title.as_ref().filter(|_| i == 0) {
                let x = ((t - 0.25) / 0.3) as f32;
                let gone = ((s.hit - t) / 0.12) as f32;
                let k = 1.0 + 0.5 * (1.0 - x.clamp(0.0, 1.0)).powi(3) + 0.06 * (t / s.hit) as f32 + 0.5 * (1.0 - gone.clamp(0.0, 1.0));
                fx.title = [0.5 - w * k / 2.0, 0.5 - h * k / 2.0, 0.5 + w * k / 2.0, 0.5 + h * k / 2.0];
                fx.title_a = x.clamp(0.0, 1.0) * gone.clamp(0.0, 1.0);
            }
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
            st.draw((ai, bi), &fx);
            nv.blt(&st.out, 0, &nv12, sub, full, full)?;
            enc.submit(&smp, (n as f64 * step * 1e7).round() as i64, dur)?;
            while started && sent < sound.len() && sound[sent].1 as f64 <= n as f64 * step * 1e7 {
                mux.sample(1, &sound[sent].0, sound[sent].1, FRAME_100NS, true)?;
                sent += 1;
            }
            pr.set(0.22 + 0.77 * n as f64 * step / p.total);
        }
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

    fn shot(seg: (f64, f64), at: f64, hit: f64, len: f64) -> Shot {
        Shot { clip: 0, seg, at, start: 0.0, len, hit, big: true, same: false, warp: vec![], fit: (1.0, 1.0) }
    }

    #[test]
    fn moment_lands_on_the_beat_and_stays_inside_the_cut() {
        for style in [Style::Lively, Style::Cinema, Style::Plain] {
            for (seg, at) in [((0.0, 60.0), 30.0), ((10.0, 11.0), 10.9), ((5.0, 40.0), 39.9), ((5.0, 40.0), 5.0)] {
                let mut s = shot(seg, at, 1.7, 3.4);
                s.shape(style, false);
                assert!((s.source(1.7) - s.at).abs() < 0.01, "{style:?} an kaymış");
                let mut old = f64::MIN;
                for i in 0..=340 {
                    let x = s.source(i as f64 / 100.0);
                    assert!(x >= seg.0 && x <= seg.1 && x >= old, "{style:?} {x}");
                    old = x;
                }
            }
            let mut s = shot((0.0, 60.0), 30.0, 1.7, 3.4);
            s.shape(style, false);
            assert_eq!(s.at, 30.0);
        }
    }

    #[test]
    fn every_clip_appears_and_length_is_kept() {
        for (n, budget) in [(1, 36), (3, 48), (10, 140), (40, 64)] {
            let v = share_out(&vec![6; n], 4, budget);
            assert!(v.len() == n && v.iter().all(|x| x.0 >= 1 && x.0 <= 6));
            let used: usize = 4 + v.iter().map(|x| x.0 * 4 + if x.1 { 4 } else { 0 }).sum::<usize>();
            assert!(used <= budget.max(n * 4 + 8), "{n} klip {used}/{budget}");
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
