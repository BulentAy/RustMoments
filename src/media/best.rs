//! Bir dönemin en iyi kliplerini seçer: kullanıcının beğendikleri, gülüp bağırdıkları ve aynı
//! oyunun öteki kliplerine göre hareketli olanlar öne çıkar. Aynı an iki kez girmez.
use super::export::Edit;
use super::decode::AudioReader;
use crate::engine::hear::{Ear, LEN};
use crate::util::Res;
use std::path::Path;

/// Klip hakkında dosyası açılmadan bilinenler
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Known {
    pub stem: String,
    pub game: String,
    /// Kaydın bittiği an (unix saniyesi) ve uzunluğu
    pub end: f64,
    pub dur: f64,
    pub fav: bool,
    pub shared: bool,
    pub edited: bool,
    pub auto: bool,
}

/// Klipte duyulan tepki: an, gülme mi, gücü (0..1)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reaction {
    pub at: f64,
    pub laugh: bool,
    pub power: f32,
}

/// Dinlenince öğrenilenler
#[derive(Clone, Default, Debug)]
pub struct Learned {
    /// En hareketli sekiz saniyenin gücü; yalnızca aynı oyunun klipleri arasında anlamlıdır
    pub punch: f32,
    pub react: Vec<Reaction>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Why {
    Fav,
    Shared,
    Laugh,
    Shout,
    Action,
    Edited,
}

impl Why {
    pub fn label(self) -> &'static str {
        match self {
            Why::Fav => tr!("favorin", "favorite"),
            Why::Shared => tr!("paylaştın", "shared"),
            Why::Laugh => tr!("gülme var", "laughter"),
            Why::Shout => tr!("bağırma var", "shouting"),
            Why::Action => tr!("çok hareketli", "lots of action"),
            Why::Edited => tr!("düzenledin", "edited"),
        }
    }
}

/// Mikrofon ve sohbette gülünen, bağırılan anlar. Ses yarım saniyede bir dinlenir;
/// konuşulmayan yerler modele hiç sorulmaz.
pub fn reactions(path: &Path, e: &Edit, check: &dyn Fn() -> Res<()>) -> Res<Vec<Reaction>> {
    const HOP: usize = LEN / 2;
    let mut out: Vec<Reaction> = vec![];
    let mut ear = None;
    for a in e.audio.iter().filter(|a| !a.muted && a.volume > 0.001 && matches!(a.name.as_str(), "Mikrofon" | "Sohbet")) {
        let mut r = AudioReader::open(path, a.index)?;
        let mut looks = vec![];
        for s in &e.segments {
            r.seek(s.0)?;
            let from = (s.0 * 48000.0) as i64;
            let mut low: Vec<f32> = vec![];
            let mut buf = vec![0f32; HOP * 6];
            for i in 0..((s.1 - s.0) * 48000.0 / (HOP * 3) as f64) as i64 {
                if i % 20 == 0 {
                    check()?;
                }
                buf.fill(0.0);
                r.mix(from + i * (HOP * 3) as i64, &mut buf, 1.0)?;
                low.extend(buf.chunks_exact(6).map(|x| x.iter().sum::<f32>() / 6.0));
                if low.len() < LEN {
                    continue;
                }
                low.drain(..low.len() - LEN);
                let l = 10.0 * (low.iter().map(|x| x * x).sum::<f32>() / LEN as f32).max(1e-12).log10();
                if l > -45.0 {
                    looks.push((s.0 + i as f64 * HOP as f64 / 16000.0, l, ear.get_or_insert_with(Ear::built_in).hear(&low)));
                }
            }
        }
        let mut l: Vec<f32> = looks.iter().map(|x| x.1).collect();
        l.sort_by(f32::total_cmp);
        let usual = l.get(l.len() / 2).copied().unwrap_or(0.0);
        for (at, l, h) in looks.into_iter().filter(|x| x.2.whistle < 0.1) {
            if h.laugh > 0.25 {
                out.push(Reaction { at, laugh: true, power: h.laugh });
            } else if h.shout > 0.05 && l > usual + 5.0 {
                out.push(Reaction { at, laugh: false, power: (h.shout * 3.0).clamp(0.35, 1.0) });
            }
        }
    }
    out.sort_by(|a, b| a.at.total_cmp(&b.at));
    Ok(out)
}

/// Dosya adındaki kayıt zamanı aynıysa biri ötekinin kırpılmış ya da dışa aktarılmış kopyasıdır
fn copy_of(a: &str, b: &str) -> bool {
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    short.chars().filter(char::is_ascii_digit).count() >= 12 && long.starts_with(short)
}

/// İki klip büyük ölçüde aynı anı mı gösteriyor
fn same(a: &Known, b: &Known) -> bool {
    let both = a.end.min(b.end) - (a.end - a.dur).max(b.end - b.dur);
    a.game == b.game && (both > a.dur.min(b.dur) * 0.5 || copy_of(&a.stem, &b.stem))
}

/// En iyiden başlayarak sıralar; aynı anın ikinci klibi listeye girmez. Nedenler önem sırasıyladır.
pub fn rank(clips: &[(Known, Learned)]) -> Vec<(usize, Vec<Why>)> {
    let scored: Vec<(f32, Vec<Why>)> = clips.iter().map(|(k, l)| {
        let (mut s, mut why) = (0.0, vec![]);
        let mut add = |on: bool, points: f32, w: Why| {
            if on {
                s += points;
                why.push(w);
            }
        };
        add(k.fav, 4.0, Why::Fav);
        add(k.shared, 2.5, Why::Shared);
        for laugh in [true, false] {
            // Yaklaşık iki saniyelik güçlü tepki tam puandır
            let sum: f32 = l.react.iter().filter(|r| r.laugh == laugh).map(|r| r.power).sum();
            let points = (sum / 2.5).min(1.0) * 2.0;
            add(points > 0.5, points, if laugh { Why::Laugh } else { Why::Shout });
        }
        let game: Vec<f32> = clips.iter().filter(|c| c.0.game == k.game).map(|c| c.1.punch).collect();
        // Tek klipli oyunda karşılaştıracak bir şey yok: ortada sayılır
        let place = if game.len() < 3 { 0.5 } else { game.iter().filter(|p| **p < l.punch).count() as f32 / (game.len() - 1) as f32 };
        // Hepsi sessizse en gürültülüsü de hareketli sayılmaz
        let busy = place >= 0.7 && l.punch > 0.003;
        add(busy, place * 2.0, Why::Action);
        add(k.edited, 1.0, Why::Edited);
        if !busy {
            s += place * 2.0;
        }
        (s + k.auto as u8 as f32 * 0.3, why)
    }).collect();
    let mut left: Vec<usize> = (0..clips.len()).collect();
    let mut out: Vec<usize> = vec![];
    while !left.is_empty() {
        // Aynı on dakikadan gelenler biraz geriye düşer; hafta tek bir maçtan ibaret kalmasın
        let now = |i: usize| scored[i].0 - 0.5 * out.iter().filter(|&&o| (clips[o].0.end - clips[i].0.end).abs() < 600.0).count() as f32;
        let k = (0..left.len()).max_by(|&a, &b| now(left[a]).total_cmp(&now(left[b])).then(clips[left[a]].0.end.total_cmp(&clips[left[b]].0.end))).unwrap();
        let i = left.swap_remove(k);
        left.retain(|&j| !same(&clips[i].0, &clips[j].0));
        out.push(i);
    }
    out.into_iter().map(|i| (i, scored[i].1.clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(n: u32, f: impl FnOnce(&mut Known, &mut Learned)) -> (Known, Learned) {
        let mut k = Known { stem: format!("Oyun 2026-12-2{n} 21-10-04"), game: "Oyun".into(), end: n as f64 * 86400.0, dur: 30.0, ..Default::default() };
        let mut l = Learned { punch: 0.1, react: vec![] };
        f(&mut k, &mut l);
        (k, l)
    }
    fn order(v: &[(Known, Learned)]) -> Vec<usize> {
        rank(v).into_iter().map(|x| x.0).collect()
    }
    fn laugh(n: usize) -> Vec<Reaction> {
        (0..n).map(|i| Reaction { at: i as f64 / 2.0, laugh: true, power: 0.8 }).collect()
    }

    #[test]
    fn liked_then_laughed_then_busy_clips_come_first() {
        let v = [clip(0, |_, _| {}), clip(1, |_, l| l.punch = 0.9), clip(2, |k, _| k.fav = true), clip(3, |_, l| { l.react = laugh(5); l.punch = 0.2 })];
        let r = rank(&v);
        assert_eq!(r.iter().map(|x| x.0).collect::<Vec<_>>(), [2, 3, 1, 0]);
        assert_eq!((r[0].1[0], r[1].1[0], r[2].1[0]), (Why::Fav, Why::Laugh, Why::Action));
        assert!(r[3].1.is_empty());
    }

    #[test]
    fn the_same_moment_enters_once() {
        let v = [
            clip(1, |_, _| {}),
            // Beş saniye sonra yeniden basılmış
            clip(1, |k, l| { k.end += 5.0; k.stem = "Oyun 2026-12-21 21-10-09".into(); l.react = laugh(4) }),
            // Günler sonra dışa aktarılmış kopya
            clip(1, |k, _| { k.end += 2e5; k.stem += " (trimmed)" }),
            clip(4, |_, _| {}),
        ];
        let r = order(&v);
        assert!(r.len() == 3 && r.contains(&1) && r.contains(&3) && !r.contains(&0), "{r:?}");
        let v = [clip(1, |k, _| k.fav = true), clip(1, |k, _| { k.end += 2e5; k.stem += " (trimmed)" })];
        assert_eq!(order(&v), [0]);
        assert!(!copy_of("Ace", "Ace 2"));
    }

    #[test]
    fn one_match_does_not_fill_the_week() {
        // Aynı maçtan üç hareketli klip, başka günden biraz daha durgun bir klip
        let mut v: Vec<_> = (0..3).map(|i| clip(1, |k, l| { k.end += i as f64 * 100.0; k.stem = format!("a{i}"); l.punch = 0.9 - i as f32 * 0.1 })).collect();
        v.push(clip(4, |_, l| l.punch = 0.65));
        v.extend([clip(5, |_, _| {}), clip(6, |_, l| l.punch = 0.05)]);
        assert!(order(&v)[..3].contains(&3), "{:?}", order(&v));
    }

    #[test]
    fn nothing_known_still_gives_an_order() {
        assert!(rank(&[]).is_empty());
        assert_eq!(order(&[clip(1, |_, _| {})]), [0]);
        // Bozuk ölçü sıralamayı çökertmez
        assert_eq!(order(&[clip(1, |_, l| l.punch = f32::NAN), clip(2, |_, _| {})]).len(), 2);
    }
}
