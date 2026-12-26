//! Tepki algılama: bağırma, kahkaha, sohbetin birden coşması. Ses yalnızca düzey olarak
//! ölçülür ve herkes kendi konuşma düzeyiyle karşılaştırılır; mutlak bir eşik yoktur.
use super::dsp::Biquad;

/// 20 ms
const BLOCK: usize = 960;
/// Anlık düzeyin yumuşatıldığı parça sayısı (300 ms)
const SMOOTH: usize = 15;
/// Yüksekliğin sürmesi gereken süre: son 1 saniyenin 0,5 saniyesi
const WINDOW: usize = 50;
const HOLD: usize = 25;
/// Konuşma düzeyi bu kadar ses duyulmadan öğrenilmiş sayılmaz (6 s)
const LEARN: f32 = 300.0;
/// Öğrenilen düzeyin tazelenme süresi (90 s konuşma)
const MEMORY: f32 = 4500.0;

/// Bir kanalın düzeyi ve olağan konuşma düzeyi (dB)
struct Voice {
    hp: Biquad,
    sum: f32,
    n: usize,
    pow: [f32; SMOOTH],
    at: usize,
    lev: [f32; WINDOW],
    lat: usize,
    floor: f32,
    usual: f32,
    heard: f32,
}

impl Voice {
    fn new() -> Self {
        let mut hp = Biquad::default();
        // Masa darbesi, nefes ve uğultu konuşmadan sayılmasın
        hp.highpass(300.0, 0.707);
        Self { hp, sum: 0.0, n: 0, pow: [0.0; SMOOTH], at: 0, lev: [-120.0; WINDOW], lat: 0, floor: -75.0, usual: -30.0, heard: 0.0 }
    }

    fn push(&mut self, x: f32) {
        let y = self.hp.run(x);
        self.sum += y * y;
        self.n += 1;
        if self.n == BLOCK {
            let p = std::mem::take(&mut self.sum) / BLOCK as f32;
            self.n = 0;
            self.block(p);
        }
    }

    fn block(&mut self, p: f32) {
        self.pow[self.at] = p;
        self.at = (self.at + 1) % SMOOTH;
        let l = 10.0 * (self.pow.iter().sum::<f32>() / SMOOTH as f32).max(1e-12).log10();
        self.lev[self.lat] = l;
        self.lat = (self.lat + 1) % WINDOW;
        // Ortam gürültüsü: hızla iner, çok yavaş çıkar (saniyede 0,2 dB); durmadan konuşan gürültü sayılmasın
        self.floor = if l < self.floor { self.floor + (l - self.floor) * 0.2 } else { (self.floor + 0.004).min(l) };
        if l > (self.floor + 10.0).max(-65.0) {
            self.heard += 1.0;
            // İlk saniyelerdeki tek bir bağırış konuşma düzeyi sanılmasın
            let k = 1.0 / (self.heard + LEARN / 4.0).min(MEMORY);
            self.usual += (l - self.usual).clamp(-15.0, 15.0) * k;
        }
    }

    /// Son bir saniyede en az `HOLD` parça boyunca aşılan düzeyin olağandan farkı (dB)
    fn excess(&self) -> f32 {
        if self.heard < LEARN {
            return 0.0;
        }
        let mut v = self.lev;
        let (_, x, _) = v.select_nth_unstable_by(HOLD - 1, |a, b| b.total_cmp(a));
        *x - self.usual
    }
}

/// Süren ya da biten son tepkinin ilk ve son anı (100 ns)
pub type Moment = (i64, i64);

pub struct React {
    mic: Voice,
    chat: Voice,
    /// Her tepkiden sonra yükselir, zamanla iner: gürültülü akşamda klip yağmasın
    bar: f32,
    now: Option<(Moment, f32)>,
    quiet_until: i64,
}

const SEC: i64 = 10_000_000;
/// Duyarlılığa göre olağan düzeyin kaç dB üstü tepki sayılır: az, orta, çok
pub const NEED: [f32; 3] = [15.0, 12.0, 9.0];

impl React {
    pub fn new() -> Self {
        Self { mic: Voice::new(), chat: Voice::new(), bar: 0.0, now: None, quiet_until: 0 }
    }
    pub fn mic(&mut self, mono: &[f32]) {
        mono.iter().for_each(|&x| self.mic.push(x));
    }
    pub fn chat(&mut self, stereo: &[f32]) {
        stereo.chunks_exact(2).for_each(|x| self.chat.push((x[0] + x[1]) * 0.5));
    }

    /// `dt`: önceki çağrıdan beri geçen saniye. Tepki sürerken her çağrıda döner.
    pub fn step(&mut self, t: i64, dt: f32, level: usize) -> Option<Moment> {
        self.bar = (self.bar - dt * 4.0 / 180.0).max(0.0);
        let (m, c) = (self.mic.excess(), self.chat.excess());
        // İkisi birden yükseldiyse daha azı yeter
        let x = m.max(c).max(m.min(c) + 4.0);
        let need = NEED[level.min(2)];
        match &mut self.now {
            None if t >= self.quiet_until && x > need + self.bar => {
                self.now = Some(((t, t), need + self.bar));
                self.bar = (self.bar + 4.0).min(12.0);
            }
            None => return None,
            Some((w, over)) => {
                if x > *over - 3.0 {
                    w.1 = t;
                } else if t - w.1 > 2 * SEC {
                    self.now = None;
                    self.quiet_until = t + 15 * SEC;
                    return None;
                }
            }
        }
        self.now.map(|n| n.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Konuşmaya benzer ses: hece hece açılıp kapanan gürültü
    struct Sim {
        r: React,
        t: i64,
        seed: u32,
        hits: Vec<Moment>,
    }
    impl Sim {
        fn new() -> Self {
            Self { r: React::new(), t: 0, seed: 1, hits: vec![] }
        }
        /// (mikrofon, sohbet) düzeyi dB; 0 = sessiz
        fn talk(&mut self, secs: f32, mic: f32, chat: f32) {
            let amp = |d: f32| if d == 0.0 { 1e-5 } else { 10f32.powf(d / 20.0) };
            for _ in 0..(secs * 48000.0 / 1024.0) as usize {
                let (mut m, mut c) = (vec![], vec![]);
                for i in 0..1024 {
                    self.seed = self.seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let n = (self.seed >> 8) as f32 / 8388608.0 - 1.0;
                    let e = 0.55 + 0.45 * ((self.t as f32 / 1e7 + i as f32 / 48000.0) * 25.0).sin();
                    m.push(n * e * amp(mic));
                    c.extend([n * e * amp(chat); 2]);
                }
                self.r.mic(&m);
                self.r.chat(&c);
                self.t += 213_333;
                if let Some(w) = self.r.step(self.t, 1024.0 / 48000.0, 1) {
                    match self.hits.last_mut().filter(|h| h.0 == w.0) {
                        Some(h) => *h = w,
                        None => self.hits.push(w),
                    }
                }
            }
        }
        fn secs(&self, i: usize) -> (f32, f32) {
            (self.hits[i].0 as f32 / 1e7, self.hits[i].1 as f32 / 1e7)
        }
    }
    #[test]
    fn shout_is_noticed_and_talk_is_not() {
        let mut s = Sim::new();
        for _ in 0..20 {
            s.talk(3.0, -30.0, 0.0);
            s.talk(2.0, 0.0, -34.0);
            s.talk(1.0, -25.0, -30.0);
        }
        assert!(s.hits.is_empty(), "olağan konuşma tepki sayıldı");
        s.talk(3.0, -12.0, 0.0);
        s.talk(5.0, -30.0, 0.0);
        assert_eq!(s.hits.len(), 1);
        let (a, b) = s.secs(0);
        assert!((119.0..121.0).contains(&a) && (122.0..124.0).contains(&b), "{a} {b}");
    }
    #[test]
    fn quiet_friend_counts_too() {
        let mut s = Sim::new();
        s.talk(30.0, 0.0, -48.0);
        s.talk(2.0, 0.0, -28.0);
        assert_eq!(s.hits.len(), 1);
    }
    #[test]
    fn clicks_and_first_words_do_not_count() {
        let mut s = Sim::new();
        // Konuşma düzeyi daha bilinmiyor
        s.talk(2.0, -10.0, 0.0);
        s.talk(30.0, -35.0, 0.0);
        for _ in 0..10 {
            s.talk(0.06, -5.0, 0.0);
            s.talk(3.0, -35.0, 0.0);
        }
        assert!(s.hits.is_empty());
    }
    #[test]
    fn noisy_evening_does_not_pile_up() {
        let mut s = Sim::new();
        s.talk(60.0, -32.0, 0.0);
        // On dakika boyunca yirmi saniyede bir bağırış
        for _ in 0..30 {
            s.talk(2.0, -16.0, 0.0);
            s.talk(18.0, -32.0, 0.0);
        }
        assert!((2..=6).contains(&s.hits.len()), "{}", s.hits.len());
    }
}
