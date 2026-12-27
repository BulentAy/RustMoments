//! Ses değiştirme: ince, kalın, robot. Konuşmanın hızı ve görüntüyle eşliği değişmez.
use super::decode::AudioReader;
use crate::util::Res;
use serde::{Deserialize, Serialize};
use std::f32::consts::{PI, TAU};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Voice {
    #[default]
    Normal,
    Thin,
    Deep,
    Robot,
}

impl Voice {
    pub const ALL: [Voice; 4] = [Voice::Normal, Voice::Thin, Voice::Deep, Voice::Robot];
    pub fn label(self) -> &'static str {
        match self {
            Voice::Normal => tr!("Normal", "Normal"),
            Voice::Thin => tr!("İnce", "High"),
            Voice::Deep => tr!("Kalın", "Deep"),
            Voice::Robot => tr!("Robot", "Robot"),
        }
    }
}

/// Düzeyi ve ses değişikliğiyle birlikte okunan kanal
pub struct Track {
    r: AudioReader,
    gain: f32,
    fx: Option<Changer>,
}

impl Track {
    pub fn open(p: &Path, index: usize, gain: f32, voice: Voice) -> Res<Self> {
        Ok(Self { r: AudioReader::open(p, index)?, gain, fx: Changer::new(voice) })
    }

    pub fn reader(self) -> AudioReader {
        self.r
    }

    pub fn seek(&mut self, t: f64) -> Res<()> {
        match &mut self.fx {
            Some(c) => {
                c.reset((t * 48000.0).round() as i64);
                self.r.seek(c.at as f64 / 48000.0)
            }
            None => self.r.seek(t),
        }
    }

    /// `from` örneğinden başlayan parçayı `out`a ekler; aramadan sonra parçalar sırayla istenir
    pub fn mix(&mut self, from: i64, out: &mut [f32]) -> Res<()> {
        let Some(c) = &mut self.fx else { return self.r.mix(from, out, self.gain).map(|_| ()) };
        let r = &mut self.r;
        c.mix(from, out, self.gain, &mut |p, b| r.mix(p, b, 1.0).map(|_| ()))
    }
}

/// İnce ve kalın seste üst üste binen parçaların adımı (20 ms) ve en uygun yerin arandığı uzaklık
const HOP: usize = 960;
const REACH: i64 = 400;
/// Robotta adım sesin değişmeyen perdesini verir: 48000 / 480 = 100 Hz
const ROBOT_HOP: usize = 480;
const ROBOT_LEN: usize = 1024;

struct Changer {
    voice: Voice,
    rate: f32,
    hop: usize,
    window: Vec<f32>,
    /// Okunan ses (sol, sağ) ve başladığı örnek
    input: Vec<f32>,
    at: i64,
    /// Biriken çıkış, başladığı örnek ve sıradaki parçanın yeri; ondan öncesi tamamdır
    out: Vec<f32>,
    done: i64,
    next: i64,
    /// Önceki parçanın kaynaktaki ortası
    last: Option<i64>,
}

impl Changer {
    fn new(voice: Voice) -> Option<Self> {
        let (rate, hop, len) = match voice {
            Voice::Normal => return None,
            Voice::Thin => (1.5, HOP, HOP * 2),
            Voice::Deep => (0.72, HOP, HOP * 2),
            Voice::Robot => (1.0, ROBOT_HOP, ROBOT_LEN),
        };
        let window = (0..len).map(|i| 0.5 - 0.5 * (TAU * i as f32 / len as f32).cos()).collect();
        Some(Self { voice, rate, hop, window, input: vec![], at: 0, out: vec![], done: 0, next: 0, last: None })
    }

    /// Bir parçanın ortasından iki yana gereken kaynak uzunluğu
    fn span(&self) -> i64 {
        (self.window.len() as f32 / 2.0 * self.rate) as i64 + REACH * 2 + 4
    }

    fn reset(&mut self, from: i64) {
        self.input.clear();
        self.out.clear();
        self.last = None;
        // İlk örnekte bile üst üste binen parçalar eksiksiz olsun
        self.next = from - 2 * self.hop as i64;
        self.done = self.next;
        self.at = self.next - self.span();
    }

    fn mix(&mut self, from: i64, out: &mut [f32], gain: f32, read: &mut dyn FnMut(i64, &mut [f32]) -> Res<()>) -> Res<()> {
        let to = from + out.len() as i64 / 2;
        while self.next < to {
            let mid = self.next + self.window.len() as i64 / 2;
            let (have, want) = (self.at + self.input.len() as i64 / 2, mid + self.span());
            if want > have {
                let k = self.input.len();
                self.input.resize(k + (want - have) as usize * 2, 0.0);
                read(have, &mut self.input[k..])?;
            }
            self.grain(mid);
            self.next += self.hop as i64;
            let old = (self.next + self.window.len() as i64 / 2 - self.span() - self.hop as i64 - self.at).max(0) as usize;
            self.input.drain(..old * 2);
            self.at += old as i64;
        }
        for (i, f) in out.chunks_exact_mut(2).enumerate() {
            let k = (from + i as i64 - self.done) as usize * 2;
            f[0] += self.out[k] * gain;
            f[1] += self.out[k + 1] * gain;
        }
        self.out.drain(..((to - self.done) as usize * 2));
        self.done = to;
        Ok(())
    }

    /// Ortası kaynağın `mid` örneğine denk gelen parçayı çıkışa ekler
    fn grain(&mut self, mid: i64) {
        let len = self.window.len();
        let at = (self.next - self.done) as usize * 2;
        self.out.resize(at + len * 2, 0.0);
        if self.voice == Voice::Robot {
            return self.robot(mid, at);
        }
        let c = self.last.map_or(mid, |l| self.fit(l, mid));
        for i in 0..len {
            let x = (c - self.at) as f32 + (i as f32 - len as f32 / 2.0) * self.rate;
            let (k, f) = (x.floor() as usize, x.fract());
            for ch in 0..2 {
                let s = |d: usize| self.input[(k + d - 1) * 2 + ch];
                let (a, b, c, d) = (s(0), s(1), s(2), s(3));
                // Kübik ara değer: doğrusal ara değer tizleri boğar
                let v = b + 0.5 * f * (c - a + f * (2.0 * a - 5.0 * b + 4.0 * c - d + f * (3.0 * (b - c) + d - a)));
                self.out[at + i * 2 + ch] += v * self.window[i];
            }
        }
        self.last = Some(c);
    }

    /// Önceki parçanın devamına en çok benzeyen yeri bulur; dalgalar üst üste oturmazsa ses titrer.
    fn fit(&self, last: i64, mid: i64) -> i64 {
        let mono = |p: f32| {
            let k = p as usize * 2;
            self.input[k] + self.input[k + 1]
        };
        let hop = self.hop as f32;
        let tail: Vec<f32> = (0..self.hop).step_by(3).map(|j| mono((last - self.at) as f32 + j as f32 * self.rate)).collect();
        let score = |d: i64| {
            let b = (mid + d - self.at) as f32 - hop * self.rate;
            let (mut xy, mut yy) = (0f32, 1e-9f32);
            for (j, t) in tail.iter().enumerate() {
                let v = mono(b + (j * 3) as f32 * self.rate);
                xy += t * v;
                yy += v * v;
            }
            xy / yy.sqrt()
        };
        let best = |it: &mut dyn Iterator<Item = i64>, from: (f32, i64)| it.map(|d| (score(d), d)).fold(from, |a, b| if b.0 > a.0 + 1e-6 { b } else { a });
        let c = best(&mut (-REACH..=REACH).step_by(4), (score(0), 0));
        mid + best(&mut (c.1 - 3..=c.1 + 3), c).1
    }

    /// Her parçanın evresi sıfırlanır: ses rengini korur, perdesi tek düze olur.
    fn robot(&mut self, mid: i64, at: usize) {
        let n = ROBOT_LEN;
        let from = (mid - n as i64 / 2 - self.at) as usize * 2;
        let mut re: Vec<f32> = (0..n).map(|i| (self.input[from + i * 2] + self.input[from + i * 2 + 1]) * 0.5 * self.window[i]).collect();
        let power: f32 = re.iter().map(|x| x * x).sum::<f32>() / (n as f32 * 0.375);
        if power < 1e-9 {
            return;
        }
        let mut im = vec![0f32; n];
        fft(&mut re, &mut im);
        for (r, i) in re.iter_mut().zip(&mut im) {
            (*r, *i) = (r.hypot(*i), 0.0);
        }
        fft(&mut re, &mut im);
        let y: Vec<f32> = (0..n).map(|i| re[(i + n / 2) % n] * self.window[i]).collect();
        let g = (power * self.hop as f32 / y.iter().map(|x| x * x).sum::<f32>().max(1e-12)).sqrt();
        for (i, v) in y.iter().enumerate() {
            // Enerji tek darbede toplanır; tepeler kırpılmadan yumuşar
            let v = v * g;
            let v = if v.abs() > 0.5 { v.signum() * (0.5 + 0.4 * ((v.abs() - 0.5) / 0.4).tanh()) } else { v };
            self.out[at + i * 2] += v;
            self.out[at + i * 2 + 1] += v;
        }
    }
}

/// Uzunluğu ikinin kuvveti olan karmaşık Fourier dönüşümü
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut b = n >> 1;
        while j & b != 0 {
            j ^= b;
            b >>= 1;
        }
        j |= b;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let (h, step) = (len / 2, -PI / (len / 2) as f32);
        for k in 0..h {
            let (s, c) = (step * k as f32).sin_cos();
            for a in (k..n).step_by(len) {
                let b = a + h;
                let (r, i) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                (re[b], im[b]) = (re[a] - r, im[a] - i);
                re[a] += r;
                im[a] += i;
            }
        }
        len *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `from`dan başlayarak düzensiz parçalarla okur
    fn run(v: Voice, from: i64, n: usize, src: &dyn Fn(i64) -> f32) -> Vec<f32> {
        let mut c = Changer::new(v).unwrap();
        c.reset(from);
        let mut out = vec![0f32; n * 2];
        let mut p = 0;
        for size in [1usize, 700, 2048, 37, 1024].into_iter().cycle() {
            let k = size.min(n - p);
            c.mix(from + p as i64, &mut out[p * 2..(p + k) * 2], 1.0, &mut |at, b| {
                for (i, f) in b.chunks_exact_mut(2).enumerate() {
                    f.fill(src(at + i as i64));
                }
                Ok(())
            })
            .unwrap();
            p += k;
            if p == n {
                break;
            }
        }
        out.chunks_exact(2).map(|f| f[0]).collect()
    }
    fn level(x: &[f32], f: f32) -> f32 {
        let (mut a, mut b) = (0f32, 0f32);
        for (i, v) in x.iter().enumerate() {
            let (s, c) = (TAU * f * i as f32 / 48000.0).sin_cos();
            a += v * s;
            b += v * c;
        }
        a.hypot(b) * 2.0 / x.len() as f32
    }

    #[test]
    fn pitch_moves_and_stays_clean() {
        for f in [90.0f32, 140.0, 230.0] {
            let src = move |i: i64| (TAU * (f as f64 * i as f64 / 48000.0).fract() as f32).sin() * 0.4;
            for (v, r) in [(Voice::Thin, 1.5), (Voice::Deep, 0.72)] {
                let o = run(v, 5000, 48000, &src);
                let main = level(&o, f * r);
                let all = (o.iter().map(|x| x * x).sum::<f32>() / o.len() as f32).sqrt() * 2f32.sqrt();
                assert!((0.36..0.42).contains(&main), "{f} {v:?}: {main}");
                // Geriye kalan: titreme ve çatlama
                assert!((all * all - main * main).max(0.0).sqrt() < 0.05, "{f} {v:?}: {all} {main}");
            }
        }
    }

    #[test]
    fn timing_is_kept() {
        // 0,5. saniyede başlayan ses değişince de orada başlar
        let src = |i: i64| if (24000..36000).contains(&i) { (i as f32 * 0.02).sin() * 0.5 } else { 0.0 };
        for v in [Voice::Thin, Voice::Deep, Voice::Robot] {
            let o = run(v, 0, 60000, &src);
            let loud: Vec<usize> = (0..o.len()).filter(|&i| o[i].abs() > 0.1).collect();
            let (a, b) = (loud[0] as i64 - 24000, *loud.last().unwrap() as i64 - 36000);
            assert!(a.abs() < 1500 && b.abs() < 1500, "{v:?}: {a} {b}");
            assert!(o.iter().all(|x| x.abs() < 1.0));
        }
    }

    #[test]
    fn robot_speaks_in_one_pitch() {
        let src = |i: i64| (i as f32 * 0.0301).sin() * 0.2 + (i as f32 * 0.0617).sin() * 0.2;
        let o = run(Voice::Robot, 0, 48000, &src);
        // Her 10 ms'de aynı dalga
        let (mut same, mut all) = (0f32, 0f32);
        for i in 5000..40000 {
            same += o[i] * o[i + ROBOT_HOP];
            all += o[i] * o[i];
        }
        assert!(same / all > 0.9, "{}", same / all);
        let rms = (all / 35000.0).sqrt();
        assert!((0.12..0.25).contains(&rms), "{rms}");
    }
}
