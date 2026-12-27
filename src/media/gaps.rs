//! Klipteki boş yerleri bulur: kimsenin konuşmadığı, oyunda da bir şeyin duyulmadığı aralar.
use super::decode::AudioReader;
use super::export::Edit;
use crate::engine::hear::{Ear, LEN};
use crate::util::Res;
use nnnoiseless::DenoiseState;
use std::path::Path;

/// 10 ms'lik dilim (48 kHz)
const HOP: usize = 480;
const RATE: f64 = 48000.0;
/// Bundan kısa ara atılmaz (paylar düşüldükten sonra)
const LEAST: f64 = 0.8;
/// Konuşmanın ve oyun sesinin önünde ve ardında bırakılan pay
const VOICE: (f64, f64) = (0.35, 0.5);
const SOUND: (f64, f64) = (0.8, 1.0);

/// Konuşma sayılan olasılık ve bundan kısığı duyulmayan düzey (dB)
const SURE: f32 = 0.7;
const FAINT: f32 = -55.0;

/// Neler kalsın
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Keep {
    /// Konuşma ve oyundaki belirgin sesler
    Sound,
    /// Yalnızca konuşma
    Talk,
}

/// Bir ses kanalının dilim dilim ölçüsü
pub struct Track {
    pub start: f64,
    /// Mikrofon ya da sohbet
    pub talk: bool,
    /// Ses düzeyi (dB)
    pub level: Vec<f32>,
    /// Konuşma olasılığı; yalnızca oyun sesiyse boş
    pub voice: Vec<f32>,
}

fn listen(ear: &Ear, r: &mut AudioReader, seg: (f64, f64), (voice, talk): (bool, bool), check: &dyn Fn() -> Res<()>) -> Res<Track> {
    r.seek(seg.0)?;
    let from = (seg.0 * RATE) as i64;
    let n = ((seg.1 - seg.0) * RATE / HOP as f64).ceil() as usize;
    let mut nr = voice.then(DenoiseState::new);
    let mut t = Track { start: seg.0, talk, level: Vec::with_capacity(n), voice: vec![] };
    let mut buf = [0f32; HOP * 2];
    let mut x = [0f32; HOP];
    // Kulağın dinlediği 16 kHz ses
    let mut low = vec![];
    for i in 0..n {
        if i % 500 == 0 {
            check()?;
        }
        buf.fill(0.0);
        r.mix(from + (i * HOP) as i64, &mut buf, 1.0)?;
        for (x, f) in x.iter_mut().zip(buf.chunks_exact(2)) {
            *x = (f[0] + f[1]) * 16384.0;
        }
        let e = x.iter().map(|s| (s / 32768.0) * (s / 32768.0)).sum::<f32>() / HOP as f32;
        t.level.push(10.0 * (e + 1e-10).log10());
        if let Some(nr) = &mut nr {
            t.voice.push(nr.process_frame(&mut [0.0; HOP], &x));
            low.extend(x.chunks_exact(3).map(|s| (s[0] + s[1] + s[2]) / 98304.0));
        }
    }
    // İlk ölçü kısık konuşmayı ve kahkahayı kaçırabiliyor: ses olup da konuşma sayılmamış yerlere bir de kulak verilir
    for from in (0..low.len()).step_by(LEN / 2) {
        let (a, b) = (from / 160, ((from + LEN / 2) / 160).min(n));
        if t.level[a..b].iter().filter(|l| **l > FAINT).count() < 12 || t.voice[a..b].iter().filter(|v| **v > SURE).count() >= 12 {
            continue;
        }
        check()?;
        // Bakılan yarım saniye pencerenin ortasına gelsin
        let to = (from + LEN * 3 / 4).min(low.len());
        let mut w = low[to.saturating_sub(LEN)..to].to_vec();
        w.resize(LEN, 0.0);
        let h = ear.hear(&w);
        if h.talk > 0.3 || h.laugh > 0.15 || h.shout > 0.2 {
            for i in a..b {
                if t.level[i] > FAINT {
                    t.voice[i] = 1.0;
                }
            }
        }
    }
    Ok(t)
}

/// Klibin her korunan bölümü için kanalların ölçüsü
pub fn hear(path: &Path, e: &Edit, check: &dyn Fn() -> Res<()>) -> Res<Vec<Vec<Track>>> {
    let on: Vec<_> = e.audio.iter().filter(|a| !a.muted && a.volume > 0.001).collect();
    let talk = |n: &str| matches!(n, "Mikrofon" | "Sohbet");
    // Kanalları ayrılmamış klipte konuşma, karışımın içinde aranır
    let split = e.audio.iter().any(|a| talk(&a.name));
    let mut rd = on.iter().map(|a| Ok((AudioReader::open(path, a.index)?, (!split || talk(&a.name), talk(&a.name))))).collect::<Res<Vec<_>>>()?;
    let ear = Ear::built_in();
    e.segments.iter().map(|&s| rd.iter_mut().map(|(r, v)| listen(&ear, r, s, *v, check)).collect()).collect()
}

/// Koşula uyan dilimlerin aralıkları; `rest` dilimden kısa sönmeler aralığı bölmez, `least`ten az uyan sayılmaz.
fn runs(n: usize, rest: usize, least: usize, on: impl Fn(usize) -> bool) -> Vec<(usize, usize)> {
    let mut v: Vec<(usize, usize, usize)> = vec![];
    for i in (0..n).filter(|&i| on(i)) {
        match v.last_mut() {
            Some(l) if i - l.1 <= rest => (l.1, l.2) = (i + 1, l.2 + 1),
            _ => v.push((i, i + 1, 1)),
        }
    }
    v.into_iter().filter(|r| r.2 >= least).map(|r| (r.0, r.1)).collect()
}

/// Bölümlerin elde kalan parçaları; boş dönerse klipte aranan hiçbir şey yok.
pub fn keep(segs: &[(f64, f64)], heard: &[Vec<Track>], what: Keep) -> Vec<(f64, f64)> {
    // Oyunun kendi gürültüsüne göre: hep süren uğultu ve adım sesi olay sayılmaz, silah ve patlama sayılır
    let bars: Vec<f32> = (0..heard.first().map_or(0, |h| h.len())).map(|t| {
        let mut l: Vec<f32> = heard.iter().flat_map(|h| h[t].level.iter().copied()).collect();
        l.sort_by(f32::total_cmp);
        let at = |k: usize| l.get(l.len() * k / 20).copied().unwrap_or(0.0);
        (at(19) - 8.0).max(at(10) + 10.0).max(-60.0)
    }).collect();
    let mut out = vec![];
    for (s, tracks) in segs.iter().zip(heard) {
        let mut v: Vec<(f64, f64)> = vec![];
        for (t, bar) in tracks.iter().zip(&bars) {
            let mut add = |r: Vec<(usize, usize)>, pad: (f64, f64)| v.extend(r.iter().map(|r| (t.start + r.0 as f64 / 100.0 - pad.0, t.start + r.1 as f64 / 100.0 + pad.1)));
            let n = t.level.len();
            if !t.voice.is_empty() {
                add(runs(n, 50, 12, |i| t.voice[i] > SURE && t.level[i] > -60.0), VOICE);
            }
            if t.talk {
                // Kahkaha konuşma gibi görünmeyebilir; uzun ve yüksek sesse o da kalır. Tuş sesi kısadır, sayılmaz.
                add(runs(n, 15, 25, |i| t.level[i] > -35.0), VOICE);
            } else if what == Keep::Sound {
                add(runs(n, 30, 3, |i| t.level[i] > *bar), SOUND);
            }
        }
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut kept: Vec<(f64, f64)> = vec![];
        for (a, b) in v {
            // Uçlarda kalan kırıntı da atılmaz
            let a = if a - s.0 < LEAST { s.0 } else { a };
            let b = if s.1 - b < LEAST { s.1 } else { b };
            match kept.last_mut() {
                Some(l) if a - l.1 < LEAST => l.1 = l.1.max(b),
                _ => kept.push((a, b)),
            }
        }
        out.append(&mut kept);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `on`: ses duyulan aralıklar (sn)
    fn track(talk: bool, secs: usize, quiet: f32, on: &[(f64, f64)], loud: f32) -> Track {
        let hot = |i: usize| on.iter().any(|o| (o.0..o.1).contains(&(i as f64 / 100.0)));
        let level = (0..secs * 100).map(|i| if hot(i) { loud } else { quiet }).collect();
        let voice = if talk { (0..secs * 100).map(|i| hot(i) as u8 as f32).collect() } else { vec![] };
        Track { start: 0.0, talk, level, voice }
    }
    fn near(a: &[(f64, f64)], b: &[(f64, f64)]) {
        assert!(a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x.0 - y.0).abs() < 0.03 && (x.1 - y.1).abs() < 0.03), "{a:?} beklenen {b:?}");
    }

    #[test]
    fn drops_only_real_gaps() {
        let segs = [(0.0, 30.0)];
        let game = || track(false, 30, -65.0, &[(20.0, 23.0)], -20.0);
        // Aradaki kısa duraklama ve klibin başındaki kırıntı kalır
        let mic = || track(true, 30, -100.0, &[(1.0, 3.0), (4.5, 6.0)], -25.0);
        near(&keep(&segs, &[vec![game(), mic()]], Keep::Sound), &[(0.0, 6.5), (19.2, 24.0)]);
        near(&keep(&segs, &[vec![game(), mic()]], Keep::Talk), &[(0.0, 6.5)]);
    }

    #[test]
    fn steady_noise_is_not_an_event() {
        let segs = [(0.0, 20.0)];
        let hum = Track { start: 0.0, talk: false, level: (0..2000).map(|i| -40.0 + (i % 50) as f32 / 10.0).collect(), voice: vec![] };
        assert!(keep(&segs, &[vec![hum]], Keep::Sound).is_empty());
        assert!(keep(&segs, &[vec![track(false, 20, -100.0, &[], 0.0)]], Keep::Sound).is_empty());
    }

    #[test]
    fn clicks_are_not_speech() {
        let mut mic = track(true, 20, -100.0, &[(10.0, 10.8)], -20.0);
        mic.voice.fill(0.0);
        mic.level[300..306].fill(-15.0);
        near(&keep(&[(0.0, 20.0)], &[vec![mic]], Keep::Talk), &[(9.65, 11.3)]);
    }
}
