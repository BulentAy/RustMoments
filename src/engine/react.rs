//! Tepki algılama: kahkaha, bağırma. Her kanalın son bir saniyesi yarım saniyede bir dinlenir;
//! ne duyulduğunu `hear`, ne kadar yüksek olduğunu kişinin kendi konuşma düzeyi belirler.
//! Yüksek sesle konuşmak ya da ıslık tepki sayılmaz.
use super::hear::{Ear, Heard, LEN};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Bakışlar arası (16 kHz'de yarım saniye)
const HOP: usize = 8000;
/// Konuşma düzeyi bu kadar bakışta öğrenilir ve bu kadarda tazelenir (5 sn, 2 dk konuşma)
const LEARN: f32 = 10.0;
const MEMORY: f32 = 240.0;

/// Bir kanalın son saniyesi ve olağan konuşma düzeyi (dB)
struct Voice {
    acc: (f32, u32),
    buf: VecDeque<f32>,
    fresh: usize,
    floor: f32,
    usual: f32,
    heard: f32,
    /// Olağan ses tonu (Hz'in ikilik logaritması) ve kaç bakışta öğrenildiği
    tone: (f32, f32),
    last: Heard,
}

/// Bir bakışın sonucu: duyulan, önceki bakışta duyulan, olağandan fark (dB), ton farkı (oktav)
type Look = (Heard, Heard, f32, f32);

/// Son bir saniyedeki sesli bölümlerin ortanca tonu (80-600 Hz, ikilik logaritma)
fn tone(x: &[f32]) -> Option<f32> {
    let y: Vec<f32> = x.chunks_exact(2).map(|x| x[0] + x[1]).collect();
    let mut v = vec![];
    for f in y.windows(420).step_by(600) {
        let (a, e) = (&f[..320], |k: usize| f[k..k + 320].iter().map(|x| x * x).sum::<f32>());
        let own = e(0);
        if own < 1e-4 {
            continue;
        }
        let r: Vec<f32> = (13..100).map(|k| a.iter().zip(&f[k..]).map(|(a, b)| a * b).sum::<f32>() / (own * e(k)).sqrt().max(1e-9)).collect();
        let best = r.iter().fold(0f32, |a, b| a.max(*b));
        // En kısa güçlü yineleme asıl tondur; katları da benzer çıkar
        if let Some(k) = (1..r.len() - 1).find(|&k| r[k] >= best * 0.88 && r[k] >= r[k - 1] && r[k] >= r[k + 1]).filter(|_| best > 0.6) {
            v.push((8000.0 / (k + 13) as f32).log2());
        }
    }
    v.sort_by(f32::total_cmp);
    (v.len() >= 4).then(|| v[v.len() / 2])
}

impl Voice {
    fn new() -> Self {
        Self { acc: (0.0, 0), buf: VecDeque::with_capacity(LEN + 4096), fresh: 0, floor: -75.0, usual: -30.0, heard: 0.0, tone: (0.0, 0.0), last: Heard::default() }
    }

    fn push(&mut self, x: f32) {
        self.acc.0 += x;
        self.acc.1 += 1;
        if self.acc.1 == 3 {
            if self.buf.len() == LEN {
                self.buf.pop_front();
            }
            self.buf.push_back(self.acc.0 / 3.0);
            self.acc = (0.0, 0);
            self.fresh += 1;
        }
    }

    fn look(&mut self, ear: &Ear) -> Option<Look> {
        if self.fresh < HOP || self.buf.len() < LEN {
            return None;
        }
        self.fresh = 0;
        let was = std::mem::take(&mut self.last);
        let l = 10.0 * (self.buf.iter().map(|x| x * x).sum::<f32>() / LEN as f32).max(1e-12).log10();
        self.floor = if l < self.floor { self.floor + (l - self.floor) * 0.7 } else { (self.floor + 0.1).min(l) };
        if l < (self.floor + 10.0).max(-50.0) {
            return None;
        }
        let known = self.heard >= LEARN;
        let x = if known { l - self.usual } else { 0.0 };
        // Olağandan alçak sesler modele hiç sorulmaz
        if x > -3.0 {
            self.last = ear.hear(self.buf.make_contiguous());
        }
        let mut rise = 0.0;
        if self.last.whistle < 0.1 {
            if let Some(n) = tone(self.buf.make_contiguous()) {
                let k = &mut self.tone;
                rise = if k.1 >= LEARN { n - k.0 } else { 0.0 };
                k.1 += 1.0;
                k.0 += if k.1 == 1.0 { n } else { (n - k.0).clamp(-0.5, 0.5) / k.1.min(MEMORY) };
            }
            self.heard += 1.0;
            // İlk saniyelerdeki tek bir bağırış konuşma düzeyi sanılmasın
            self.usual += (l - self.usual).clamp(-12.0, 12.0) / (self.heard + 2.0).min(MEMORY);
        }
        Some((self.last, was, x, rise))
    }
}

/// Süren ya da biten son tepkinin ilk ve son anı (100 ns)
pub type Moment = (i64, i64);

pub struct React {
    ear: Ear,
    mic: Voice,
    chat: Voice,
    /// Her tepkiden sonra yükselir, zamanla iner: gürültülü akşamda klip yağmasın
    bar: f32,
    now: Option<Moment>,
    quiet_until: i64,
}

const SEC: i64 = 10_000_000;

/// Duyarlılık (0 az, 1 orta, 2 çok) ve `bar` (dB) ile bu bakış tepki mi
fn is_reaction((h, was, x, rise): Look, level: usize, bar: f32) -> bool {
    // (gülme için gereken yükseklik, üst üste iki bakışta gülme puanı, bağırma puanı ve yüksekliği)
    let (loud, sure, shout, high) = [(6.0, 0.4, 0.05, 8.0), (3.0, 0.3, 0.03, 6.0), (-3.0, 0.2, 0.02, 4.0)][level.min(2)];
    // Sözle bağırmayı model konuşma sayar; ses hem yükselir hem belirgin incelirse bağırmadır
    h.whistle < 0.1
        && (h.laugh > 0.2 && x > loud + bar || h.laugh.min(was.laugh) > sure + bar * 0.04 || h.shout > shout && x > high + bar || x > high + 2.0 + bar && rise > 0.8)
}

/// Kayıt yeniden başlayınca (pencere değişti, ayar değişti) öğrenilenler kaybolmasın
static KEPT: Mutex<Option<(React, Instant)>> = Mutex::new(None);

impl React {
    pub fn new() -> Self {
        Self { ear: Ear::built_in(), mic: Voice::new(), chat: Voice::new(), bar: 0.0, now: None, quiet_until: 0 }
    }

    pub fn resume() -> Self {
        let mut r = KEPT.lock().unwrap().take().filter(|k| k.1.elapsed() < Duration::from_secs(1800)).map_or_else(Self::new, |k| k.0);
        r.now = None;
        for v in [&mut r.mic, &mut r.chat] {
            v.buf.clear();
            v.last = Heard::default();
        }
        r
    }

    pub fn keep(self) {
        *KEPT.lock().unwrap() = Some((self, Instant::now()));
    }

    pub fn mic(&mut self, mono: &[f32]) {
        mono.iter().for_each(|&x| self.mic.push(x));
    }
    pub fn chat(&mut self, stereo: &[f32]) {
        stereo.chunks_exact(2).for_each(|x| self.chat.push((x[0] + x[1]) * 0.5));
    }

    /// `dt`: önceki çağrıdan beri geçen saniye. Tepki sürerken her çağrıda döner.
    pub fn step(&mut self, t: i64, dt: f32, level: usize) -> Option<Moment> {
        self.bar = (self.bar - dt / 60.0).max(0.0);
        // İki kanal aynı anda dinlenmesin; ses hattı bekletilmez
        let look = self.mic.look(&self.ear).or_else(|| self.chat.look(&self.ear));
        self.judge(look, t, level)
    }

    fn judge(&mut self, look: Option<Look>, t: i64, level: usize) -> Option<Moment> {
        match &mut self.now {
            None => {
                if t >= self.quiet_until && look.is_some_and(|l| is_reaction(l, level, self.bar)) {
                    // Duyulan şey son saniyede başladı
                    self.now = Some((t - SEC, t));
                    self.bar = (self.bar + 2.0).min(6.0);
                }
            }
            Some(w) => {
                if look.is_some_and(|(h, _, x, rise)| x > 6.0 && rise > 0.6 && h.whistle < 0.1 || h.laugh > 0.15 || h.shout > 0.03 && h.whistle < 0.1) {
                    w.1 = t;
                } else if t - w.1 > 2 * SEC {
                    self.now = None;
                    self.quiet_until = t + 15 * SEC;
                }
            }
        }
        self.now
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn h(laugh: f32, shout: f32, whistle: f32) -> Heard {
        Heard { laugh, shout, whistle, talk: 0.0 }
    }
    #[test]
    fn only_laughs_and_shouts_count() {
        let no = h(0.0, 0.0, 0.0);
        for level in 0..3 {
            // Yüksek sesli konuşma ve ıslık hiçbir duyarlılıkta sayılmaz
            assert!(!is_reaction((no, no, 25.0, 0.1), level, 0.0));
            assert!(!is_reaction((h(0.0, 0.0, 0.9), h(0.0, 0.0, 0.9), 25.0, 2.0), level, 0.0));
            assert!(is_reaction((h(0.5, 0.0, 0.0), no, 8.0, 0.0), level, 0.0));
            assert!(is_reaction((h(0.5, 0.0, 0.0), h(0.5, 0.0, 0.0), 0.0, 0.0), level, 0.0));
            assert!(is_reaction((h(0.0, 0.1, 0.0), no, 10.0, 0.0), level, 0.0));
            // Sözle bağırma: hem yüksek hem tiz
            assert!(is_reaction((no, no, 14.0, 1.2), level, 0.0));
            assert!(!is_reaction((no, no, 2.0, 1.2), level, 0.0));
        }
        // Hafif gülme yalnızca "çok" seçiliyken
        let soft = (h(0.25, 0.0, 0.0), no, 0.0, 0.0);
        assert!([0, 1, 2].map(|l| is_reaction(soft, l, 0.0)) == [false, false, true]);
    }
    #[test]
    fn noisy_evening_does_not_pile_up() {
        let mut r = React::new();
        let laugh = Some((h(0.35, 0.0, 0.0), h(0.0, 0.0, 0.0), 5.0, 0.0));
        let mut n = vec![];
        // On dakika boyunca yirmi saniyede bir gülme
        for i in 0..1200i64 {
            r.bar = (r.bar - 0.5 / 60.0).max(0.0);
            if let Some(m) = r.judge(laugh.filter(|_| i % 40 < 4), i * SEC / 2, 1) {
                if n.last() != Some(&m.0) {
                    n.push(m.0);
                }
            }
        }
        assert!((3..=12).contains(&n.len()), "{}", n.len());
    }
    #[test]
    fn loud_noise_and_whistle_through_the_ear() {
        let mut r = React::new();
        let (mut t, mut p, mut seed) = (0, 0f32, 1u32);
        let mut hits = 0;
        for f in 0..1400 {
            let s = f as f32 * 1024.0 / 48000.0;
            let mono: Vec<f32> = (0..1024).map(|i| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                p += 2.0 * std::f32::consts::PI * (1300.0 + 200.0 * (s * 5.0 + i as f32 / 9600.0).sin()) / 48000.0;
                if (20.0..24.0).contains(&s) { p.sin() * 0.4 } else { ((seed >> 8) as f32 / 8388608.0 - 1.0) * 0.02 * (s * 4.0).sin().max(0.0) }
            }).collect();
            r.mic(&mono);
            t += 213_333;
            hits += r.step(t, 1024.0 / 48000.0, 2).is_some() as u32;
        }
        assert_eq!(hits, 0);
    }
    #[test]
    fn tone_is_heard() {
        for hz in [110.0f32, 180.0, 420.0] {
            // Sesli harf gibi: temel ton ve katları
            let x: Vec<f32> = (0..LEN).map(|i| (1..6).map(|k| (2.0 * std::f32::consts::PI * hz * k as f32 * i as f32 / 16000.0).sin() / k as f32).sum::<f32>() * 0.1).collect();
            assert!((tone(&x).unwrap() - hz.log2()).abs() < 0.08, "{hz} {:?}", tone(&x).map(|x| x.exp2()));
        }
        assert!(tone(&[0.0; LEN]).is_none());
    }
    #[test]
    fn learned_voice_survives_a_restart() {
        let mut r = React::new();
        (r.mic.usual, r.mic.heard, r.bar) = (-41.0, 99.0, 4.0);
        r.keep();
        let r = React::resume();
        assert_eq!((r.mic.usual, r.mic.heard, r.bar), (-41.0, 99.0, 4.0));
        assert_eq!(React::resume().mic.heard, 0.0);
    }
}
