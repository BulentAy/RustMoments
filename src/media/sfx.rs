//! Klibe eklenen ses efektleri. Hazır sesler CC0 kayıtlardır; kaynakları `assets/sesler/SOURCES.md` içindedir.
use super::decode::AudioReader;
use crate::util::Res;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

const RATE: f32 = 48000.0;
/// Eklenen ses dosyasının alınan en uzun kısmı (sn)
pub const LONGEST: f64 = 60.0;

/// Hazır sesler: ad, dosya, Türkçe ve İngilizce etiket
macro_rules! sounds {
    ($($id:ident $file:literal $tr:literal $en:literal,)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
        pub enum Fx {
            $($id,)*
        }
        impl Fx {
            pub const ALL: &[Fx] = &[$(Fx::$id,)*];
            pub fn label(self) -> &'static str {
                match self {
                    $(Fx::$id => tr!($tr, $en),)*
                }
            }
            fn data(self) -> &'static [u8] {
                match self {
                    $(Fx::$id => include_bytes!(concat!("../../assets/sesler/", $file, ".mp3")),)*
                }
            }
        }
    };
}
sounds! {
    Boom "boom" "Bum" "Boom",
    Horn "horn" "Havalı korna" "Air horn",
    Trombone "trombone" "Üzgün trombon" "Sad trombone",
    Bruh "bruh" "Bruh" "Bruh",
    Scream "scream" "Wilhelm çığlığı" "Wilhelm scream",
    Scratch "scratch" "Plak çizilmesi" "Record scratch",
    Drama "drama" "Dun dun duuun" "Dun dun duuun",
    Wow "wow" "Anime wow" "Anime wow",
    Cash "cash" "Para sesi" "Cha-ching",
    Rimshot "rimshot" "Ba dum tss" "Ba dum tss",
    Wrong "wrong" "Yanlış cevap" "Wrong answer",
    Right "right" "Doğru cevap" "Right answer",
    Punch "punch" "Yumruk" "Punch",
    Boing "boing" "Boing" "Boing",
    Whoosh "whoosh" "Vınlama" "Whoosh",
    DrumRoll "drumroll" "Davul gerilimi" "Drum roll",
    Applause "applause" "Alkış" "Applause",
    Yay "yay" "Yaay!" "Yaay!",
    Laugh "laugh" "Kahkaha" "Laughter",
    Crickets "crickets" "Cırcır böceği" "Crickets",
    Heart "heart" "Kalp atışı" "Heartbeat",
    Bleep "bleep" "Sansür bibi" "Censor beep",
    Fart "fart" "Osuruk" "Fart",
}

#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum What {
    Built(Fx),
    /// Kullanıcının eklediği dosya: programdaki kopyası ve adı
    File(String, String),
}

impl What {
    pub fn label(&self) -> &str {
        match self {
            What::Built(f) => f.label(),
            What::File(_, n) => n,
        }
    }

    /// 48 kHz, sol ve sağ
    pub fn pcm(&self) -> Res<Arc<Vec<f32>>> {
        static KEPT: Mutex<Option<HashMap<What, Arc<Vec<f32>>>>> = Mutex::new(None);
        if let Some(v) = KEPT.lock().unwrap().get_or_insert_default().get(self) {
            return Ok(v.clone());
        }
        let v = Arc::new(match self {
            What::Built(f) => collect(AudioReader::open_mem(f.data())?)?,
            What::File(p, n) => AudioReader::open_any(Path::new(p)).and_then(collect).map_err(|e| trf!("Klibe eklenen “{n}” sesi açılamadı, silip yeniden ekle ({e})", "Could not open the sound “{n}” added to the clip; delete it and add it again ({e})"))?,
        });
        let mut g = KEPT.lock().unwrap();
        let m = g.get_or_insert_default();
        if m.len() >= 32 {
            m.clear();
        }
        m.insert(self.clone(), v.clone());
        Ok(v)
    }
}

/// Bütün sesi okur; baştaki ve sondaki sessizliği atar
fn collect(mut r: AudioReader) -> Res<Vec<f32>> {
    r.seek(0.0)?;
    let mut out = vec![];
    while out.len() < (LONGEST * 96000.0) as usize {
        let k = out.len();
        out.resize(k + 96000, 0.0);
        if !r.mix(k as i64 / 2, &mut out[k..], 1.0)? {
            break;
        }
    }
    let heard = |f: &[f32]| f[0].abs().max(f[1].abs()) > 0.001;
    let end = out.chunks_exact(2).rposition(heard).map_or(0, |i| i + 1);
    out.truncate(end * 2);
    // Efekt konduğu anda duyulsun: MP3'ün başındaki doldurma da gider
    let start = out.chunks_exact(2).position(heard).unwrap_or(0);
    out.drain(..start * 2);
    if out.is_empty() { Err(tr!("dosyada ses yok", "the file has no sound").into()) } else { Ok(out) }
}

/// Zaman çizelgesine konan efekt
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Sound {
    pub what: What,
    pub volume: f32,
    /// Kaynak zamanı (sn). Başladıktan sonra aradaki kesimlerden etkilenmeden sürer.
    pub start: f64,
    pub end: f64,
}

/// Oynatılan aralıklara göre yerleştirilmiş efektler
pub struct Mixer {
    /// (ses, çıkıştaki yeri, uzunluğu, düzeyi)
    items: Vec<(Arc<Vec<f32>>, i64, i64, f32)>,
    pos: i64,
}

impl Mixer {
    /// `played`: sırayla oynatılacak kaynak aralıkları, `all`: klibin korunan bütün parçaları.
    /// Oynatma ortadan başlıyorsa daha önce başlamış efekt kaldığı yerden sürer.
    pub fn new(sounds: &[Sound], played: &[(f64, f64)], all: &[(f64, f64)]) -> Res<Self> {
        let mut items = vec![];
        for s in sounds.iter().filter(|s| s.volume > 0.001) {
            let mut base = 0.0;
            let mut at = None;
            for (i, g) in played.iter().enumerate() {
                // Klibin en sonuna konan efekt sınırda kalır
                if s.start >= g.0 && (s.start < g.1 || i + 1 == played.len() && s.start <= g.1) {
                    at = Some(base + s.start - g.0);
                    break;
                }
                base += g.1 - g.0;
            }
            let from = played.first().map_or(0.0, |g| g.0);
            if at.is_none() && s.start < from && all.iter().any(|g| s.start >= g.0 && s.start < g.1) {
                at = Some(-all.iter().map(|g| (g.1.min(from) - g.0.max(s.start)).max(0.0)).sum::<f64>());
            }
            let Some(at) = at.filter(|a| a + s.end - s.start > 0.0) else { continue };
            let pcm = s.what.pcm()?;
            let n = (((s.end - s.start) * RATE as f64).round() as i64).min(pcm.len() as i64 / 2);
            items.push((pcm, (at * RATE as f64).round() as i64, n, s.volume));
        }
        Ok(Self { items, pos: 0 })
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Sıradaki parçaya efektleri ekler
    pub fn mix(&mut self, out: &mut [f32]) {
        let n = out.len() as i64 / 2;
        for (pcm, at, len, gain) in &self.items {
            let full = pcm.len() as i64 / 2;
            for i in (at - self.pos).max(0)..(at + len - self.pos).min(n) {
                let k = self.pos + i - at;
                // Kısaltılan efekt çıt diye kesilmez
                let g = if *len < full { ((len - k) as f32 / 960.0).min(1.0) } else { 1.0 } * gain;
                out[i as usize * 2] += pcm[k as usize * 2] * g;
                out[i as usize * 2 + 1] += pcm[k as usize * 2 + 1] * g;
            }
        }
        self.pos += n;
        if !self.items.is_empty() {
            out.iter_mut().for_each(|x| *x = tame(*x));
        }
    }
}

/// Efekt yüksek sesli oyunun üstüne binince çatlamasın
fn tame(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.8 { x } else { x.signum() * (0.8 + 0.19 * ((a - 0.8) / 0.19).tanh()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_sounds_are_audible_and_clean() {
        for &fx in Fx::ALL {
            let v = What::Built(fx).pcm().unwrap();
            let secs = v.len() as f32 / 96000.0;
            let peak = v.iter().fold(0f32, |m, x| m.max(x.abs()));
            let mean = v.iter().sum::<f32>() / v.len() as f32;
            assert!((0.2..8.5).contains(&secs), "{fx:?} {secs}");
            assert!((0.15..=0.95).contains(&peak) && v.iter().all(|x| x.is_finite()), "{fx:?} {peak}");
            assert!(mean.abs() < 0.01, "{fx:?} {mean}");
            // Başta ve sonda çıt yok
            assert!(v[0].abs() < 0.02 && v[v.len() - 1].abs() < 0.02, "{fx:?}");
        }
    }

    #[test]
    fn sounds_land_where_they_were_put() {
        let s = |start: f64, len: f64| Sound { what: What::Built(Fx::Wrong), volume: 1.0, start, end: start + len };
        let all = [(1.0, 3.0), (6.0, 9.0)];
        let at = |v: Sound, played: &[(f64, f64)]| Mixer::new(&[v], played, &all).unwrap().items.first().map(|i| i.1);
        assert_eq!(at(s(1.5, 0.5), &all), Some(24000));
        // İkinci parça, kesilen yer kadar öne gelir
        assert_eq!(at(s(7.0, 0.5), &all), Some(3 * 48000));
        // Kesilen yerdeki efekt duyulmaz
        assert_eq!(at(s(4.0, 0.5), &all), None);
        // Oynatma ortadan başlarsa süren efekt kaldığı yerden gelir; biten gelmez
        assert_eq!(at(s(2.8, 0.6), &[(6.1, 9.0)]), Some(-14400));
        assert_eq!(at(s(1.0, 0.5), &[(6.1, 9.0)]), None);
        assert_eq!(at(s(9.0, 0.5), &all), Some(5 * 48000));
        // Parça parça karıştırmak tek seferdekiyle aynıdır
        let (mut a, mut b) = (vec![0f32; 96000], vec![0f32; 96000]);
        let new = || Mixer::new(&[s(1.2, 0.3)], &all, &all).unwrap();
        new().mix(&mut a);
        let mut m = new();
        b.chunks_mut(1234).for_each(|c| m.mix(c));
        assert!(a == b && a[..19000].iter().all(|x| *x == 0.0) && a.iter().any(|x| x.abs() > 0.1) && a[48200..].iter().all(|x| *x == 0.0));
    }
}
