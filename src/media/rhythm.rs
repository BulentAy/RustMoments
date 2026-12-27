//! Müziğin vuruşlarını bulma, kliplerin en hareketli anlarını seçme ve hazır müzik üretme.
use super::decode::AudioReader;
use crate::util::Res;
use std::f32::consts::TAU;

pub const RATE: f64 = 48000.0;
const HOP: usize = 512;

/// Parça parça gelen stereo sesin güç zarfı ve vuruş belirtisi
#[derive(Default)]
struct Envelope {
    low: f32,
    acc: (f32, f32, usize),
    last: (f32, f32),
    power: Vec<f32>,
    onset: Vec<f32>,
}

impl Envelope {
    fn push(&mut self, pcm: &[f32]) {
        for f in pcm.chunks_exact(2) {
            let x = (f[0] + f[1]) * 0.5;
            // ~150 Hz altı: davul ve bas
            self.low += (x - self.low) * 0.0195;
            self.acc.0 += self.low * self.low;
            self.acc.1 += x * x;
            self.acc.2 += 1;
            if self.acc.2 == HOP {
                let (l, a) = (self.acc.0 / HOP as f32, self.acc.1 / HOP as f32);
                let log = (((l + 1e-7) as f64).ln() as f32, ((a + 1e-7) as f64).ln() as f32);
                if self.power.is_empty() {
                    self.last = log;
                }
                self.onset.push((log.0 - self.last.0).max(0.0) + 0.6 * (log.1 - self.last.1).max(0.0));
                self.power.push(a);
                self.last = log;
                self.acc = (0.0, 0.0, 0);
            }
        }
    }
}

pub struct Beats {
    /// Vuruş anları (sn)
    pub times: Vec<f64>,
    /// Her vuruşun ardından gelen bölümün gücü (rms)
    pub power: Vec<f32>,
    /// Ölçü başlarının dörtlü içindeki sırası
    pub phase: usize,
    /// Yüksek bölümlerin rms değeri
    pub loud: f32,
}

impl Beats {
    pub fn period(&self) -> f64 {
        let mut d: Vec<f64> = self.times.windows(2).map(|w| w[1] - w[0]).collect();
        d.sort_by(f64::total_cmp);
        d.get(d.len() / 2).copied().unwrap_or(0.5)
    }

    /// Müziğin en çok yükseldiği ölçü başı; önünde `before`, ardında olabilirse `after` vuruş kalır
    pub fn drop(&self, before: usize, after: usize) -> usize {
        let n = self.times.len();
        let mean = |a: usize, b: usize| {
            let v = &self.power[a.min(n)..b.min(n)];
            v.iter().sum::<f32>() / v.len().max(1) as f32
        };
        let all = |last: usize| (before..last.max(before + 1).min(n)).filter(|i| i % 4 == self.phase).max_by(|&a, &b| {
            let s = |i: usize| 1.5 * mean(i, i + 16) - mean(i.saturating_sub(8), i);
            s(a).total_cmp(&s(b))
        });
        all(n.saturating_sub(after)).or_else(|| all(n)).unwrap_or(before.min(n.saturating_sub(1)))
    }
}

/// Tempo öz ilintiden, vuruş yerleri dinamik programlamayla bulunur.
fn track(e: Envelope) -> Beats {
    let fps = RATE / HOP as f64;
    let n = e.onset.len();
    let mean = e.onset.iter().sum::<f32>() / n.max(1) as f32;
    let dev = (e.onset.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / n.max(1) as f32).sqrt();
    let on: Vec<f32> = e.onset.iter().map(|v| ((v - mean) / dev.max(1e-6)).clamp(-1.0, 6.0)).collect();
    let lag = |bpm: f64| fps * 60.0 / bpm;
    let part = &on[..n.min((90.0 * fps) as usize)];
    let ac = |l: f64| {
        let (i, f) = (l as usize, l.fract() as f32);
        if part.len() < i + 2 {
            return 0.0;
        }
        part.iter().zip(part[i..].iter().zip(&part[i + 1..])).map(|(a, (b, c))| a * (b * (1.0 - f) + c * f)).sum::<f32>() / part.len() as f32
    };
    let mut best = (lag(120.0), f32::MIN);
    let mut bpm = 70.0;
    while bpm <= 180.0 {
        let l = lag(bpm);
        let near = ((bpm / 122.0f64).log2() / 0.75) as f32;
        let s = (ac(l) + 0.6 * ac(l * 2.0) + 0.5 * ac(l * 4.0)) * (-0.5 * near * near).exp();
        if s > best.1 {
            best = (l, s);
        }
        bpm *= 1.003;
    }
    let p = best.0;
    let mut times = vec![];
    if n > (p * 4.0) as usize && dev > 1e-3 && best.1 > 0.02 {
        let mut score = on.clone();
        let mut from = vec![usize::MAX; n];
        for i in 0..n {
            let (a, b) = (i.saturating_sub((p * 1.6) as usize), i.saturating_sub((p * 0.6) as usize));
            let m = (a..b).map(|j| (j, score[j] - 90.0 * (((i - j) as f64 / p).ln().powi(2)) as f32)).max_by(|x, y| x.1.total_cmp(&y.1));
            if let Some((j, s)) = m.filter(|m| m.1 > 0.0) {
                score[i] += s;
                from[i] = j;
            }
        }
        let mut i = (n - p as usize..n).max_by(|&a, &b| score[a].total_cmp(&score[b])).unwrap_or(n - 1);
        while i != usize::MAX {
            times.push(i as f64 / fps);
            i = from[i];
        }
        times.reverse();
    }
    if times.len() < 8 {
        // Belirgin ritmi olmayan müzik: eşit aralık
        times = (0..(n as f64 / fps / 0.5) as usize).map(|i| i as f64 * 0.5).collect();
    }
    let at = |t: f64| ((t * fps) as usize).min(n);
    let power: Vec<f32> = times.iter().enumerate().map(|(i, &t)| {
        let v = &e.power[at(t)..at(times.get(i + 1).copied().unwrap_or(t + 0.5)).max(at(t))];
        (v.iter().sum::<f32>() / v.len().max(1) as f32).sqrt()
    }).collect();
    let phase = (0..4).max_by(|&a, &b| {
        let s = |k: usize| times.iter().skip(k).step_by(4).map(|&t| on.get(at(t)).copied().unwrap_or(0.0)).sum::<f32>();
        s(a).total_cmp(&s(b))
    }).unwrap_or(0);
    let mut sorted = power.clone();
    sorted.sort_by(f32::total_cmp);
    let loud = sorted.get(sorted.len() * 4 / 5).copied().unwrap_or(0.0);
    Beats { times, power, phase, loud }
}

/// Müzik dosyasını baştan sona dinler (en çok 12 dakika).
pub fn listen(r: &mut AudioReader, check: &dyn Fn() -> Res<()>) -> Res<Beats> {
    let mut e = Envelope::default();
    let mut buf = vec![0f32; 48000 * 2];
    let mut at = 0;
    loop {
        check()?;
        buf.fill(0.0);
        let more = r.mix(at, &mut buf, 1.0)?;
        e.push(&buf);
        at += 48000;
        if !more || at > 48000 * 720 {
            break;
        }
    }
    if at < 48000 * 5 {
        return Err(tr!("Müzik çok kısa; en az 5 saniye olmalı", "The music is too short; it must be at least 5 seconds").into());
    }
    Ok(track(e))
}

/// Klibin öne çıkan anları, en iyiden başlayarak. Ses patlamaları (silah, vuruş) aranır, duran
/// ekranlar geriye düşer; klip an yaşandıktan sonra alındığı için sona yakın olanlar öne geçer.
/// `true`: en iyisinin en az yarısı kadar hareketli.
pub fn moments(rd: &mut [AudioReader], segs: &[(f64, f64)], load: &[(f64, u32)], check: &dyn Fn() -> Res<()>) -> Res<(Vec<(f64, bool)>, f32, f32)> {
    const STEP: usize = 2400;
    let total: f64 = segs.iter().map(|s| s.1 - s.0).sum();
    let mut v: Vec<(usize, f64, f32, f32)> = vec![];
    // Tiz patlamalar: adım ve konuşma değil, silah ve çarpma sesleri öne çıkar
    let mut crack: Vec<f32> = vec![];
    let mut base = 0.0;
    for (k, s) in segs.iter().enumerate() {
        for r in rd.iter_mut() {
            r.seek(s.0)?;
        }
        let from = (s.0 * RATE) as i64;
        let mut buf = vec![0f32; STEP * 2];
        for i in 0..((s.1 - s.0) * RATE / STEP as f64) as i64 {
            if i % 40 == 0 {
                check()?;
            }
            buf.fill(0.0);
            for r in rd.iter_mut() {
                r.mix(from + i * STEP as i64, &mut buf, 1.0)?;
            }
            let rms = (buf.iter().map(|x| x * x).sum::<f32>() / buf.len() as f32).sqrt();
            let (mut lo, mut hi) = (0f32, 0f32);
            for f in buf.chunks_exact(2) {
                let x = f[0] + f[1];
                lo += (x - lo) * 0.25;
                hi += (x - lo) * (x - lo);
            }
            crack.push((hi / STEP as f32).sqrt());
            let t = i as f64 * STEP as f64 / RATE;
            v.push((k, s.0 + t, rms, ((base + t) / total.max(0.1)) as f32));
        }
        base += s.1 - s.0;
    }
    // En sert sekiz saniye
    let punch = crack.windows(160.min(crack.len().max(1))).step_by(10).map(|w| w.iter().sum::<f32>() / w.len() as f32).fold(0.0, f32::max);
    let mut sorted: Vec<f32> = v.iter().map(|x| x.2).collect();
    sorted.sort_by(f32::total_cmp);
    let loud = sorted.get(sorted.len() * 19 / 20).copied().unwrap_or(0.0);
    let place = |f: f64| {
        let mut left = total * f;
        for (k, s) in segs.iter().enumerate() {
            if left <= s.1 - s.0 || k + 1 == segs.len() {
                return (s.0 + left).min(s.1);
            }
            left -= s.1 - s.0;
        }
        0.0
    };
    if loud < 1e-3 {
        return Ok(([0.72, 0.4, 0.88, 0.2, 0.55].iter().map(|&f| (place(f), true)).collect(), loud, punch));
    }
    let burst: Vec<f32> = (0..v.len()).map(|i| {
        let old = &crack[i.saturating_sub(4)..i];
        (crack[i] - old.iter().sum::<f32>() / old.len().max(1) as f32).max(0.0)
    }).collect();
    let mut sb = burst.clone();
    sb.sort_by(f32::total_cmp);
    let sharp = sb[sb.len() * 98 / 100].max(1e-5);
    let mut sizes: Vec<u32> = load.iter().map(|l| l.1).collect();
    sizes.sort_unstable();
    let usual = sizes.get(sizes.len() / 2).copied().unwrap_or(1).max(1) as f32;
    let motion = |t: f64| {
        let w = &load[load.partition_point(|l| l.0 < t - 0.8)..load.partition_point(|l| l.0 < t + 0.8)];
        if w.is_empty() {
            return 1.0;
        }
        let mut w: Vec<u32> = w.iter().map(|l| l.1).collect();
        w.sort_unstable();
        let k = (w[w.len() / 2] as f32 / usual).clamp(0.05, 1.5);
        if k < 1.0 { k } else { k.sqrt() }
    };
    let mut score: Vec<(f32, usize)> = (0..v.len()).map(|i| {
        let near = |a: usize, b: usize| {
            let w = &v[a.min(b)..b.min(v.len()).max(a.min(b))];
            w.iter().map(|x| x.2).sum::<f32>() / w.len().max(1) as f32
        };
        let (now, old) = (near(i, i + 4), near(i.saturating_sub(16), i));
        let late = v[i].3;
        // Klibin sonuna değil, sondan biraz öncesine ağırlık
        let w = 0.55 + 0.45 * ((late / 0.6).min(1.0)) * if late > 0.95 { 0.6 } else { 1.0 };
        // Anın kendisi ve ardından gelen çatışma
        let hit = (burst[i] / sharp).min(2.0);
        let fight = burst[i..(i + 24).min(v.len())].iter().map(|b| (b / sharp).min(1.5)).sum::<f32>() / 6.0;
        ((0.5 * now / loud + 0.6 * ((now - old) / loud).clamp(0.0, 1.5) + hit + 0.8 * fight.min(2.0)) * w * motion(v[i].1), i)
    }).collect();
    score.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out: Vec<(usize, f64, bool)> = vec![];
    let least = score.first().map_or(0.0, |s| s.0 * 0.5);
    for (g, i) in score {
        let (k, t, ..) = v[i];
        if out.iter().all(|o| o.0 != k || (o.1 - t).abs() > 4.2) {
            out.push((k, t, g >= least));
            if out.len() == 10 {
                break;
            }
        }
    }
    if out.is_empty() {
        return Ok((vec![(place(0.7), true)], loud, punch));
    }
    Ok((out.into_iter().map(|o| (o.1, o.2)).collect(), loud, punch))
}

pub struct Noise(pub u32);
impl Noise {
    pub fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32 * 2.0 - 1.0
    }
}

/// `t` saniyesinden başlayarak `f(geçen süre)` örneklerini ekler.
pub fn add(out: &mut [f32], t: f64, len: f32, pan: f32, mut f: impl FnMut(f32) -> f32) {
    let from = (t * RATE).round() as i64;
    for i in 0..(len as f64 * RATE) as i64 {
        let Some(k) = usize::try_from(from + i).ok().filter(|k| k * 2 + 1 < out.len()) else { continue };
        let x = f(i as f32 / RATE as f32);
        out[k * 2] += x * (1.0 - pan.max(0.0));
        out[k * 2 + 1] += x * (1.0 + pan.min(0.0));
    }
}

fn note(n: i32) -> f32 {
    440.0 * 2f32.powf((n - 69) as f32 / 12.0)
}

fn kick(out: &mut [f32], t: f64, g: f32) {
    let mut ph = 0.0;
    add(out, t, 0.32, 0.0, |x| {
        ph += (46.0 + 130.0 * (-x / 0.028).exp()) / RATE as f32;
        (ph * TAU).sin() * (-x / 0.13).exp() * g + (-x / 0.002).exp() * 0.25 * g
    });
}
fn hat(out: &mut [f32], t: f64, g: f32, len: f32, pan: f32, n: &mut Noise) {
    let (mut a, mut b) = (0.0, 0.0);
    add(out, t, len * 5.0, pan, |x| {
        let w = n.next();
        // İki kez yüksek geçiren
        a += (w - a) * 0.6;
        let h = w - a;
        b += (h - b) * 0.6;
        (h - b) * (-x / len).exp() * g
    });
}
fn clap(out: &mut [f32], t: f64, g: f32, n: &mut Noise) {
    let (mut lo, mut hi) = (0.0, 0.0);
    add(out, t, 0.3, 0.0, |x| {
        let w = n.next();
        lo += (w - lo) * 0.3;
        hi += (lo - hi) * 0.08;
        let e = if x < 0.024 { 1.0 - (x % 0.008) / 0.010 } else { (-(x - 0.024) / 0.075).exp() };
        (lo - hi) * e * g
    });
}

/// Programın kendi ürettiği telifsiz müzik. Vuruşlar `p` aralığıyla gelir, davullar `drop` vuruşunda girer.
pub fn compose(fast: bool, secs: f64, p: f64, drop: usize) -> Vec<f32> {
    let mut out = vec![0f32; (secs * RATE) as usize * 2];
    let mut n = Noise(0x2545_F491);
    let s16 = p / 4.0;
    let bars = (secs / (p * 4.0)).ceil() as i64 + 1;
    // Ölçüler vurucu ana göre hizalanır
    let lead = drop as f64 * p;
    let first = -((drop as f64 / 4.0).ceil() as i64);
    for bar in first..bars {
        let at = |step: usize| lead + bar as f64 * p * 4.0 + step as f64 * s16;
        let on = bar >= 0;
        if fast {
            let root = [29, 29, 32, 27][bar.rem_euclid(4) as usize];
            let mel: [(usize, i32); 7] = [(0, 65), (3, 68), (6, 65), (8, 72), (10, 70), (12, 68), (14, 63)];
            for (i, (s, m)) in mel.iter().enumerate() {
                if bar % 4 == 3 && i == 6 {
                    continue;
                }
                let f = note(m + if bar.rem_euclid(8) > 3 && i % 3 == 1 { 12 } else { 0 });
                let (mut a, mut b, mut lp) = (0f32, 0f32, 0f32);
                let k = if on { 0.55 } else { 0.10 };
                add(&mut out, at(*s), 0.34, if i % 2 == 0 { 0.18 } else { -0.18 }, |x| {
                    a = (a + f / RATE as f32).fract();
                    b = (b + f * 1.4826 / RATE as f32).fract();
                    let sq = (a * TAU).sin().clamp(-0.45, 0.45) + (b * TAU).sin().clamp(-0.45, 0.45);
                    lp += (sq - lp) * k;
                    lp * (0.55 * (-x / 0.05).exp() + 0.45 * (-x / 0.16).exp()) * 0.24
                });
            }
            if on {
                for s in [0, 6, 8, 11] {
                    kick(&mut out, at(s), 0.62);
                    let f = note(root) * if s == 11 { 1.1892 } else { 1.0 };
                    let mut ph = 0f32;
                    add(&mut out, at(s) + 0.012, (s16 * 3.2) as f32, 0.0, |x| {
                        ph += f * (1.0 + 0.5 * (-x / 0.03).exp()) / RATE as f32;
                        ((ph * TAU).sin() * 2.6).tanh() * 0.30 * (x / 0.006).min(1.0) * (1.0 - (x / (s16 * 3.2) as f32).powi(4))
                    });
                }
                clap(&mut out, at(4), 0.85, &mut n);
                clap(&mut out, at(12), 0.85, &mut n);
                for s in (0..16).step_by(2) {
                    hat(&mut out, at(s), if s % 4 == 2 { 0.26 } else { 0.16 }, 0.022, 0.25, &mut n);
                }
                if bar % 2 == 1 {
                    for i in 0..6 {
                        hat(&mut out, at(14) + i as f64 * s16 / 3.0, 0.08 + 0.022 * i as f32, 0.014, -0.3, &mut n);
                    }
                }
            } else {
                hat(&mut out, at(4), 0.12, 0.03, 0.2, &mut n);
                hat(&mut out, at(12), 0.12, 0.03, -0.2, &mut n);
            }
        } else {
            let chord = [[57, 60, 64, 67], [53, 57, 60, 64], [48, 55, 60, 64], [55, 59, 62, 69]][bar.rem_euclid(4) as usize];
            let len = (p * 4.0) as f32 * 1.12;
            for (i, m) in chord.iter().enumerate() {
                let f = note(*m);
                for (det, pan) in [(0.997, -0.5), (1.003, 0.5)] {
                    let mut ph = i as f32 * 0.21;
                    let mut lp = 0f32;
                    add(&mut out, at(0), len, pan, |x| {
                        ph = (ph + f * det / RATE as f32).fract();
                        lp += ((ph * 4.0 - 2.0).abs() - 1.0 + 0.25 * (ph * 2.0 - 1.0) - lp) * 0.09;
                        lp * (x / 0.35).min(1.0) * ((len - x) / 0.35).clamp(0.0, 1.0) * 0.060
                    });
                }
            }
            let pluck = [0usize, 3, 6, 8, 11, 14];
            for (i, s) in pluck.iter().enumerate() {
                let f = note(chord[(i * 2 + bar.rem_euclid(3) as usize) % 4] + 12);
                add(&mut out, at(*s), 1.1, if i % 2 == 0 { -0.35 } else { 0.35 }, |x| ((x * f * TAU).sin() + 0.35 * (x * f * 2.0 * TAU).sin() * (-x / 0.12).exp()) * (x / 0.004).min(1.0) * (-x / 0.3).exp() * 0.085);
            }
            if on {
                for s in [0, 7, 10] {
                    kick(&mut out, at(s), if s == 0 { 0.6 } else { 0.42 });
                }
                let f = note(chord[0] - 24);
                add(&mut out, at(0), len * 0.85, 0.0, |x| (x * f * TAU).sin() * 0.2 * (x / 0.02).min(1.0) * ((len * 0.85 - x) / 0.1).clamp(0.0, 1.0));
                clap(&mut out, at(4), 0.5, &mut n);
                clap(&mut out, at(12), 0.5, &mut n);
                for s in (0..16).step_by(2) {
                    hat(&mut out, at(s) + if s % 4 == 2 { s16 * 0.25 } else { 0.0 }, 0.12, 0.018, 0.2, &mut n);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_tempo_and_drop() {
        for (fast, p, drop) in [(true, 60.0 / 140.0, 16), (false, 60.0 / 90.0, 8), (true, 60.0 / 118.0, 32)] {
            let mut e = Envelope::default();
            e.push(&compose(fast, 60.0, p, drop));
            let b = track(e);
            assert!((b.period() / p - 1.0).abs() < 0.03, "tempo {} beklenen {p}", b.period());
            let off = b.times.iter().filter(|t| **t > drop as f64 * p + 1.0).map(|t| ((t / p).fract() - 0.5).abs()).fold((0, 0), |a, d| (a.0 + (d > 0.38) as i32, a.1 + 1));
            assert!(off.0 as f64 / off.1 as f64 > 0.9, "vuruşlar kaymış: {off:?}");
            let d = b.times[b.drop(4, 16)];
            assert!((d - drop as f64 * p).abs() < p * 4.5, "yükseliş {d} beklenen {}", drop as f64 * p);
        }
    }
}
