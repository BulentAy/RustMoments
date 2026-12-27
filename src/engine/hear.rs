//! Sesin ne olduğunu tanır: gülme, bağırma, ıslık, konuşma… Google'ın YAMNet modeli
//! (Apache 2.0), sekiz bitlik hâliyle ve yalnızca gereken sınıflarla burada çalışır.
//! Ağırlıklar `araclar/yamnet.js` ile çevrilir. Hiçbir ses bilgisayardan çıkmaz.
use std::arch::x86_64::*;
use std::f32::consts::PI;

/// Bir bakışta dinlenen süre: 16 kHz'de 0,975 s
pub const LEN: usize = 15600;
const BINS: usize = 257;
const ROWS: usize = 96;
const MEL: usize = 64;
/// (derinlemesine mi, adım, çıkış kanalı)
const NET: [(bool, usize, usize); 27] = {
    let mut n = [(false, 2, 32); 27];
    let b = [(1, 64), (2, 128), (1, 128), (2, 256), (1, 256), (2, 512), (1, 512), (1, 512), (1, 512), (1, 512), (1, 512), (2, 1024), (1, 1024)];
    let mut i = 0;
    let mut c = 32;
    while i < 13 {
        n[1 + i * 2] = (true, b[i].0, c);
        c = b[i].1;
        n[2 + i * 2] = (false, 1, c);
        i += 1;
    }
    n
};

/// Bir dilimde duyulanlar (0..1)
#[derive(Clone, Copy, Default, Debug)]
pub struct Heard {
    pub laugh: f32,
    pub shout: f32,
    pub whistle: f32,
    pub talk: f32,
}

static MODEL: &[u8] = include_bytes!("../../assets/yamnet.bin");

struct Layer {
    mul: Vec<f32>,
    bias: Vec<i32>,
    w: &'static [i8],
}

pub struct Ear {
    pub classes: Vec<usize>,
    mel: Vec<(usize, f32)>,
    net: Vec<Layer>,
}

struct Rd(&'static [u8]);
impl Rd {
    fn take(&mut self, n: usize) -> &'static [u8] {
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        a
    }
    fn i(&mut self) -> i32 {
        i32::from_le_bytes(self.take(4).try_into().unwrap())
    }
    fn f(&mut self) -> f32 {
        f32::from_bits(self.i() as u32)
    }
    fn layer(&mut self, out: usize, len: usize) -> Layer {
        let mul = (0..out).map(|_| self.f()).collect();
        let bias = (0..out).map(|_| self.i()).collect();
        let w = self.take(len);
        // u8 ile i8 aynı boyda ve hizada
        Layer { mul, bias, w: unsafe { std::slice::from_raw_parts(w.as_ptr() as *const i8, w.len()) } }
    }
}

/// Ağırlıklarla girişin çarpımlarının toplamı; SSE2 her 64 bit Windows'ta vardır
#[inline(always)]
fn dot(w: &[i8], x: &[i16]) -> i32 {
    let n = w.len().min(x.len()) / 16 * 16;
    let mut r: i32 = w[n..].iter().zip(&x[n..]).map(|(a, b)| *a as i32 * *b as i32).sum();
    unsafe {
        let mut s = _mm_setzero_si128();
        for i in (0..n).step_by(16) {
            let v = _mm_loadu_si128(w.as_ptr().add(i) as _);
            let sign = _mm_cmpgt_epi8(_mm_setzero_si128(), v);
            let lo = _mm_madd_epi16(_mm_unpacklo_epi8(v, sign), _mm_loadu_si128(x.as_ptr().add(i) as _));
            let hi = _mm_madd_epi16(_mm_unpackhi_epi8(v, sign), _mm_loadu_si128(x.as_ptr().add(i + 8) as _));
            s = _mm_add_epi32(s, _mm_add_epi32(lo, hi));
        }
        let s = _mm_add_epi32(s, _mm_shuffle_epi32::<0b1110>(s));
        r += _mm_cvtsi128_si32(_mm_add_epi32(s, _mm_shuffle_epi32::<1>(s)));
    }
    r
}

#[inline]
#[target_feature(enable = "avx2")]
unsafe fn dot_wide(w: &[i8], x: &[i16]) -> i32 {
    let n = w.len().min(x.len()) / 16 * 16;
    let r: i32 = w[n..].iter().zip(&x[n..]).map(|(a, b)| *a as i32 * *b as i32).sum();
    let mut s = _mm256_setzero_si256();
    for i in (0..n).step_by(16) {
        let v = _mm256_cvtepi8_epi16(_mm_loadu_si128(w.as_ptr().add(i) as _));
        s = _mm256_add_epi32(s, _mm256_madd_epi16(v, _mm256_loadu_si256(x.as_ptr().add(i) as _)));
    }
    let s = _mm_add_epi32(_mm256_castsi256_si128(s), _mm256_extracti128_si256::<1>(s));
    let s = _mm_add_epi32(s, _mm_shuffle_epi32::<0b1110>(s));
    r + _mm_cvtsi128_si32(_mm_add_epi32(s, _mm_shuffle_epi32::<1>(s)))
}

/// Bir noktadaki bütün çıkış kanalları
#[inline(always)]
fn point(px: &[i16], l: &Layer, o: &mut [i16]) {
    for (k, (o, w)) in o.iter_mut().zip(l.w.chunks_exact(px.len())).enumerate() {
        *o = l.put(dot(w, px), k);
    }
}
#[target_feature(enable = "avx2")]
unsafe fn point_wide(px: &[i16], l: &Layer, o: &mut [i16]) {
    for (k, (o, w)) in o.iter_mut().zip(l.w.chunks_exact(px.len())).enumerate() {
        *o = l.put(dot_wide(w, px), k);
    }
}

impl Layer {
    /// Toplamı sıradaki katmanın 0..255 aralığına getirir
    #[inline(always)]
    fn put(&self, s: i32, k: usize) -> i16 {
        // Alt sınır sıfır olduğu için + 0,5 yuvarlama demektir
        ((s + self.bias[k]) as f32 * self.mul[k] + 0.5).clamp(0.0, 255.0) as i16
    }
}

fn fft(re: &mut [f32; 512], im: &mut [f32; 512]) {
    let mut j = 0;
    for i in 1..512 {
        let mut b = 256;
        while j & b != 0 {
            j ^= b;
            b >>= 1;
        }
        j ^= b;
        if i < j {
            re.swap(i, j);
        }
    }
    let mut l = 2;
    while l <= 512 {
        for k in 0..l / 2 {
            let (s, c) = (-2.0 * PI * k as f32 / l as f32).sin_cos();
            for i in (0..512).step_by(l) {
                let (a, b) = (i + k, i + k + l / 2);
                let (x, y) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                (re[b], im[b]) = (re[a] - x, im[a] - y);
                re[a] += x;
                im[a] += y;
            }
        }
        l *= 2;
    }
}

impl Ear {
    pub fn new(data: &'static [u8]) -> Self {
        let mut r = Rd(data);
        let n = r.i();
        let classes: Vec<_> = (0..n).map(|_| r.i() as usize).collect();
        let n = r.i();
        let mel = (0..n).map(|_| (r.i() as usize, r.f())).collect();
        let mut from = 1;
        let mut net: Vec<_> = NET.iter().enumerate().map(|(i, &(deep, _, out))| {
            let len = if deep { 9 * out } else if i == 0 { 9 * out } else { from * out };
            from = out;
            r.layer(out, len)
        }).collect();
        net.push(r.layer(classes.len(), classes.len() * 1024));
        Self { classes, mel, net }
    }

    pub fn built_in() -> Self {
        Self::new(MODEL)
    }

    pub fn hear(&self, x: &[f32]) -> Heard {
        let mut h = Heard::default();
        for (p, c) in self.listen(x).into_iter().zip(&self.classes) {
            match c {
                0 => h.talk = p,
                13 | 15..=18 => h.laugh = h.laugh.max(p),
                // Bağırış, haykırış, çığlık: tek tek hep düşük çıkar, birlikte anlamlıdır
                6..=9 | 11 => h.shout += p,
                35 | 396 => h.whistle = h.whistle.max(p),
                _ => {}
            }
        }
        h
    }

    /// Ses dilimindeki sınıfların olasılıkları (0..1), `classes` sırasıyla
    pub fn listen(&self, x: &[f32]) -> Vec<f32> {
        // Yeni işlemcilerde geniş komutlarla; sonuç aynı, iş daha kısa
        self.run(x, is_x86_feature_detected!("avx2"))
    }

    pub fn run(&self, x: &[f32], wide: bool) -> Vec<f32> {
        assert_eq!(x.len(), LEN);
        // Logaritmik mel tayfı; modelin girişi sıfır noktası çıkarılmış i16
        let mut a = vec![0i16; ROWS * MEL];
        for (f, row) in a.chunks_exact_mut(MEL).enumerate() {
            let (mut re, mut im) = ([0f32; 512], [0f32; 512]);
            for i in 0..400 {
                re[i] = x[f * 160 + i] * (0.5 - 0.5 * (2.0 * PI * i as f32 / 400.0).cos());
            }
            fft(&mut re, &mut im);
            let mut m = [0.001f32; MEL];
            for &(k, w) in &self.mel {
                m[k / BINS] += re[k % BINS].hypot(im[k % BINS]) * w;
            }
            for (o, v) in row.iter_mut().zip(m) {
                *o = (v.ln() / 0.048_020_61).round().clamp(-144.0, 111.0) as i16;
            }
        }
        let (mut h, mut w, mut c) = (ROWS, MEL, 1);
        for (&(deep, step, out), l) in NET.iter().zip(&self.net) {
            let (nh, nw) = (h.div_ceil(step), w.div_ceil(step));
            let mut b = vec![0i16; nh * nw * out];
            if !deep && c > 1 {
                for (px, o) in a.chunks_exact(c).zip(b.chunks_exact_mut(out)) {
                    if wide { unsafe { point_wide(px, l, o) } } else { point(px, l, o) }
                }
            } else {
                // 3x3; ilk katman tek girişli, diğerleri kanal kanal
                let pad = if step == 1 { 1 } else { 0 };
                let mut acc = vec![0i32; out];
                for y in 0..nh {
                    for x in 0..nw {
                        acc.fill(0);
                        for ky in 0..3 {
                            for kx in 0..3 {
                                let (sy, sx) = ((y * step + ky).wrapping_sub(pad), (x * step + kx).wrapping_sub(pad));
                                if sy >= h || sx >= w {
                                    continue;
                                }
                                let i = (sy * w + sx) * c;
                                let k = ky * 3 + kx;
                                if c == 1 {
                                    let v = a[i] as i32;
                                    acc.iter_mut().enumerate().for_each(|(o, s)| *s += v * l.w[o * 9 + k] as i32);
                                } else {
                                    acc.iter_mut().zip(&a[i..i + c]).zip(&l.w[k * c..]).for_each(|((s, v), w)| *s += *v as i32 * *w as i32);
                                }
                            }
                        }
                        for (k, s) in acc.iter().enumerate() {
                            b[(y * nw + x) * out + k] = l.put(*s, k);
                        }
                    }
                }
            }
            (a, h, w, c) = (b, nh, nw, out);
        }
        // Ortalama; iki ölçek arasındaki oran modelden
        let n = (h * w) as f32;
        let avg: Vec<i16> = (0..c).map(|k| (a[k..].iter().step_by(c).map(|v| *v as i32).sum::<i32>() as f32 / n * (0.023_529_412 / 0.022_328_35)).round().clamp(0.0, 255.0) as i16).collect();
        let l = self.net.last().unwrap();
        l.w.chunks_exact(c).enumerate().map(|(k, w)| {
            let v = (dot(w, &avg) + l.bias[k]) as f32 * l.mul[k];
            1.0 / (1.0 + (-v).exp())
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn whistle_is_not_laughter() {
        let ear = Ear::built_in();
        // Hafifçe kayan tek nota, ıslık gibi
        let mut p = 0f32;
        let x: Vec<f32> = (0..LEN).map(|i| {
            p += 2.0 * PI * (1500.0 + 250.0 * (i as f32 / 2500.0).sin()) / 16000.0;
            p.sin() * 0.1
        }).collect();
        let h = ear.hear(&x);
        assert!(h.whistle > 0.3 && h.laugh < 0.05 && h.shout < 0.02, "{h:?}");
        let h = ear.hear(&[0.0; LEN]);
        assert!(h.whistle < 0.05 && h.laugh < 0.05 && h.shout < 0.05, "{h:?}");
    }
    #[test]
    fn same_answer_on_older_processors() {
        let ear = Ear::built_in();
        let mut n = 1u32;
        let x: Vec<f32> = (0..LEN).map(|i| {
            n = n.wrapping_mul(1664525).wrapping_add(1013904223);
            ((n >> 8) as f32 / 8388608.0 - 1.0) * 0.1 * (i as f32 / 900.0).sin()
        }).collect();
        for (a, b) in ear.listen(&x).iter().zip(ear.run(&x, false)) {
            assert_eq!(*a, b);
        }
    }
    #[test]
    fn spectrum_is_right() {
        let (mut re, mut im) = ([0f32; 512], [0f32; 512]);
        for i in 0..512 {
            re[i] = (2.0 * PI * 20.0 * i as f32 / 512.0).cos();
        }
        fft(&mut re, &mut im);
        for k in 0..257 {
            let m = re[k].hypot(im[k]);
            assert!((m - if k == 20 { 256.0 } else { 0.0 }).abs() < 0.1, "{k}: {m}");
        }
    }
}
