//! Mikrofon işleme zinciri: kazanç → alçak kesim → YZ gürültü engelleme → kapı → EQ → akıllı ses → kompresör → sınırlayıcı.
use crate::config::MicConfig;
use nnnoiseless::DenoiseState;
use std::collections::VecDeque;
use std::f32::consts::PI;

pub const BLOCK: usize = 480;
pub const EQ_FREQS: [f32; 10] = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
const FS: f32 = 48000.0;

pub fn db(v: f32) -> f32 {
    10f32.powf(v / 20.0)
}
pub fn to_db(v: f32) -> f32 {
    20.0 * v.max(1e-6).log10()
}

#[derive(Clone, Copy, Default)]
pub struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn set(&mut self, b: [f32; 3], a: [f32; 3]) {
        self.b = b.map(|x| x / a[0]);
        self.a = [a[1] / a[0], a[2] / a[0]];
    }
    pub fn highpass(&mut self, f: f32, q: f32) {
        let w = 2.0 * PI * f / FS;
        let (s, c) = w.sin_cos();
        let al = s / (2.0 * q);
        self.set([(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0], [1.0 + al, -2.0 * c, 1.0 - al]);
    }
    fn peak(&mut self, f: f32, q: f32, gain: f32) {
        let a = 10f32.powf(gain / 40.0);
        let w = 2.0 * PI * f / FS;
        let (s, c) = w.sin_cos();
        let al = s / (2.0 * q);
        self.set([1.0 + al * a, -2.0 * c, 1.0 - al * a], [1.0 + al / a, -2.0 * c, 1.0 - al / a]);
    }
    #[inline]
    pub fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
    /// |H(f)| (dB) — arayüzdeki eğri çizimi için
    fn mag(&self, f: f32) -> f32 {
        let w = 2.0 * PI * f / FS;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let n = (self.b[0] + self.b[1] * c1 + self.b[2] * c2).hypot(self.b[1] * s1 + self.b[2] * s2);
        let d = (1.0 + self.a[0] * c1 + self.a[1] * c2).hypot(self.a[0] * s1 + self.a[1] * s2);
        to_db(n / d)
    }
}

pub fn eq_curve(bands: &[f32; 10], f: f32) -> f32 {
    EQ_FREQS
        .iter()
        .zip(bands)
        .map(|(&c, &g)| {
            let mut b = Biquad::default();
            b.peak(c, 1.41, g);
            b.mag(f)
        })
        .sum()
}

pub struct MicChain {
    cfg: MicConfig,
    hp: Biquad,
    eq: [Biquad; 10],
    nr: Option<Box<DenoiseState<'static>>>,
    dry: [f32; BLOCK],
    gate_gain: f32,
    gate_hold: u32,
    env: f32,
    agc: f32,
    lim: f32,
    input: VecDeque<f32>,
    pub level_in: f32,
    pub level_out: f32,
}

impl MicChain {
    pub fn new(cfg: &MicConfig) -> Self {
        let mut s = Self {
            cfg: cfg.clone(),
            hp: Biquad::default(),
            eq: Default::default(),
            nr: None,
            dry: [0.0; BLOCK],
            gate_gain: 0.0,
            gate_hold: 0,
            env: 0.0,
            agc: 1.0,
            lim: 1.0,
            input: VecDeque::new(),
            level_in: 0.0,
            level_out: 0.0,
        };
        s.configure(cfg);
        s
    }

    pub fn configure(&mut self, cfg: &MicConfig) {
        self.cfg = cfg.clone();
        self.hp.highpass(80.0, 0.707);
        for (i, b) in self.eq.iter_mut().enumerate() {
            b.peak(EQ_FREQS[i], 1.41, cfg.eq_db[i]);
        }
        if !cfg.ai_nr {
            self.nr = None;
        } else if self.nr.is_none() {
            self.nr = Some(DenoiseState::new());
            self.dry = [0.0; BLOCK];
        }
    }

    /// Mono örnekleri alır, işlenmiş 10 ms bloklar halinde `out`a ekler.
    pub fn push(&mut self, x: &[f32], out: &mut Vec<f32>) {
        self.input.extend(x);
        while self.input.len() >= BLOCK {
            let mut b = [0.0; BLOCK];
            for (d, s) in b.iter_mut().zip(self.input.drain(..BLOCK)) {
                *d = s;
            }
            self.block(&mut b);
            out.extend_from_slice(&b);
        }
    }

    fn block(&mut self, b: &mut [f32; BLOCK]) {
        let c = &self.cfg;
        let g = db(c.gain_db);
        for x in b.iter_mut() {
            *x *= g;
            if c.highpass {
                *x = self.hp.run(*x);
            }
        }
        self.level_in = b.iter().fold(0.0, |m, x| m.max(x.abs()));

        if let Some(nr) = &mut self.nr {
            let mut i = [0.0; BLOCK];
            let mut o = [0.0; BLOCK];
            for (d, s) in i.iter_mut().zip(b.iter()) {
                *d = s * 32768.0;
            }
            nr.process_frame(&mut o, &i);
            // RNNoise çıkışı bir blok geridir; kuru sinyal de aynı kadar geciktirilir.
            let k = c.ai_strength.clamp(0.0, 1.0);
            for n in 0..BLOCK {
                let d = std::mem::replace(&mut self.dry[n], b[n]);
                b[n] = o[n] / 32768.0 * k + d * (1.0 - k);
            }
        } else if c.gate {
            let open = to_db(b.iter().fold(0.0, |m, x| m.max(x.abs()))) > c.gate_db;
            self.gate_hold = if open { 15 } else { self.gate_hold.saturating_sub(1) };
            let target = if self.gate_hold > 0 { 1.0 } else { 0.0 };
            let step = if target > self.gate_gain { 1.0 / 240.0 } else { 1.0 / 4800.0 };
            for x in b.iter_mut() {
                self.gate_gain += (target - self.gate_gain).clamp(-step, step);
                *x *= self.gate_gain;
            }
        }

        if c.eq {
            for (f, _) in self.eq.iter_mut().zip(&c.eq_db).filter(|(_, g)| g.abs() > 0.05) {
                for x in b.iter_mut() {
                    *x = f.run(*x);
                }
            }
        }

        if c.smart_volume {
            let rms = (b.iter().map(|x| x * x).sum::<f32>() / BLOCK as f32).sqrt();
            let from = self.agc;
            // Sessizlikte kazancı yükseltme (arka plan gürültüsü pompalanmasın)
            if to_db(rms) > -50.0 {
                let want = (db(-20.0) / rms).clamp(db(-12.0), db(18.0));
                self.agc += (want - self.agc) * if want < self.agc { 0.10 } else { 0.02 };
            }
            for (n, x) in b.iter_mut().enumerate() {
                *x *= from + (self.agc - from) * n as f32 / BLOCK as f32;
            }
        }

        if c.comp {
            let (th, ratio) = (-12.0 - 18.0 * c.comp_amount, 1.5 + 4.5 * c.comp_amount);
            let slope = 1.0 - 1.0 / ratio;
            let makeup = db(-th * slope * 0.45);
            let (att, rel) = (1.0 - (-1.0 / (0.004 * FS)).exp(), 1.0 - (-1.0 / (0.12 * FS)).exp());
            for x in b.iter_mut() {
                let a = x.abs();
                self.env += (a - self.env) * if a > self.env { att } else { rel };
                let over = (to_db(self.env) - th).max(0.0);
                *x *= db(-over * slope) * makeup;
            }
        }

        for x in b.iter_mut() {
            let need = 0.95 / x.abs().max(0.95);
            self.lim = need.min(self.lim + (1.0 - self.lim) * 0.0005);
            *x *= self.lim;
        }
        self.level_out = b.iter().fold(0.0, |m, x| m.max(x.abs()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(f: f32, amp: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| (2.0 * PI * f * i as f32 / FS).sin() * amp).collect()
    }
    fn rms(x: &[f32]) -> f32 {
        to_db((x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt())
    }
    fn off() -> MicConfig {
        MicConfig { highpass: false, ai_nr: false, gate: false, comp: false, eq: false, ..Default::default() }
    }
    fn run(c: &MicConfig, x: &[f32]) -> Vec<f32> {
        let mut o = vec![];
        MicChain::new(c).push(x, &mut o);
        o
    }

    #[test]
    fn bypass_is_transparent() {
        let x = tone(440.0, 0.3, 4800);
        assert_eq!(run(&off(), &x), x);
    }
    #[test]
    fn gate_silences_quiet_input() {
        let c = MicConfig { gate: true, gate_db: -40.0, ..off() };
        assert!(rms(&run(&c, &tone(300.0, db(-55.0), 48000))[24000..]) < -100.0);
        let loud = tone(300.0, db(-20.0), 48000);
        assert!((rms(&run(&c, &loud)[24000..]) - rms(&loud)).abs() < 0.2);
    }
    #[test]
    fn eq_hits_requested_gain_and_curve_matches() {
        let mut c = MicConfig { eq: true, ..off() };
        c.eq_db[5] = 6.0;
        let x = tone(1000.0, 0.1, 48000);
        let gain = rms(&run(&c, &x)[9600..]) - rms(&x[9600..]);
        assert!((gain - 6.0).abs() < 0.2, "{gain}");
        assert!((eq_curve(&c.eq_db, 1000.0) - 6.0).abs() < 0.1);
    }
    #[test]
    fn limiter_prevents_clipping() {
        let c = MicConfig { gain_db: 20.0, ..off() };
        assert!(run(&c, &tone(200.0, 0.8, 9600)).iter().all(|x| x.abs() <= 0.951));
    }
    #[test]
    fn compressor_reduces_dynamic_range() {
        let c = MicConfig { comp: true, comp_amount: 0.6, ..off() };
        let l = rms(&run(&c, &tone(300.0, 0.8, 48000))[24000..]);
        let q = rms(&run(&c, &tone(300.0, 0.02, 48000))[24000..]);
        assert!(l - q < 32.0 - 6.0, "aralık {}", l - q);
    }
    #[test]
    fn ai_removes_noise() {
        let mut s = 1u32;
        let noise: Vec<f32> = (0..96000)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s as f32 / u32::MAX as f32 - 0.5) * 0.05
            })
            .collect();
        let c = MicConfig { ai_nr: true, ai_strength: 1.0, ..off() };
        let red = rms(&noise[48000..]) - rms(&run(&c, &noise)[48000..]);
        assert!(red > 10.0, "azalma {red} dB");
    }
}
