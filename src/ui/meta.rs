//! Klip başına favori, açıklama ve paylaşım geçmişi (clips.json).
use crate::media::export::{Cover, Edit, TextItem};
use crate::media::sfx::Sound;
use crate::media::voice::Voice;
use crate::util::{config_dir, log, Ctx, Res};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize, Deserialize, Clone, Default, PartialEq)]
#[serde(default)]
pub struct Meta {
    pub fav: bool,
    pub desc: String,
    /// (unix saniyesi, nereye)
    pub shares: Vec<(u64, String)>,
    /// Aktarılan klibin asıl kayıt anı (unix saniyesi)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<u64>,
    /// Kesilen klibin kalan parçaları; dosyanın kendisi kısalmaz
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cut: Vec<(f64, f64)>,
    /// Son izlenme anı (unix saniyesi)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen: Option<u64>,
    /// Aktarılan klibin kırpması; klip düzenlenince yerini `cut` alır
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trim: Option<(f64, f64)>,
    /// Kanal düzeyleri (0 = kapalı)
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub gain: BTreeMap<String, f32>,
    /// Gizlenen yerler; program kapansa da klip açık hâliyle paylaşılmasın
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub covers: Vec<Cover>,
    /// 16:9 kopyası çıkarıldı; kopya silinse de kendiliğinden yeniden çıkarılmaz
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub widened: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub texts: Vec<TextItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sounds: Vec<Sound>,
    /// Sesi değiştirilen kanallar
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub voice: BTreeMap<String, Voice>,
}

impl Meta {
    /// Kalan parçalar; klip kesilmemişse boş
    pub fn kept(&self) -> &[(f64, f64)] {
        if self.cut.is_empty() { self.trim.as_slice() } else { &self.cut }
    }

    /// Kayıtlı kesim ve ses düzeylerini uygular; bir şey değiştiyse `true`
    pub fn apply(&self, e: &mut Edit, dur: f64) -> bool {
        let old = e.clone();
        let v: Vec<_> = self.kept().iter().map(|t| (t.0.max(0.0), t.1.min(dur))).filter(|t| t.1 - t.0 > 0.1).collect();
        if !v.is_empty() {
            e.segments = v;
        }
        for a in &mut e.audio {
            a.voice = self.voice.get(&a.name).copied().unwrap_or_default();
            if let Some(&g) = self.gain.get(&a.name) {
                a.muted = g <= 0.0;
                a.volume = if a.muted { 1.0 } else { g };
            }
        }
        (e.covers, e.texts, e.sounds) = (self.covers.clone(), self.texts.clone(), self.sounds.clone());
        *e != old
    }

    /// Düzenlemeyi saklar; `None` ya da klibin tamamı kesimi siler
    pub fn keep(&mut self, d: Option<&Edit>, dur: f64) {
        self.trim = None;
        (self.covers, self.texts, self.sounds) = d.map(|d| (d.covers.clone(), d.texts.clone(), d.sounds.clone())).unwrap_or_default();
        self.voice = d.into_iter().flat_map(|d| &d.audio).filter(|a| a.voice != Voice::Normal).map(|a| (a.name.clone(), a.voice)).collect();
        self.cut = d.map(|d| d.segments.clone()).filter(|v| *v != [(0.0, dur)]).unwrap_or_default();
        self.gain = d.into_iter().flat_map(|d| &d.audio).filter(|a| a.muted || a.volume != 1.0).map(|a| (a.name.clone(), if a.muted { 0.0 } else { a.volume })).collect();
    }
}

pub struct MetaStore {
    map: BTreeMap<String, Meta>,
    dirty: bool,
    /// Son izlenen klip
    last: String,
}

fn file() -> PathBuf {
    config_dir().join("clips.json")
}
pub fn key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase()
}

impl MetaStore {
    pub fn load() -> Self {
        let map = match std::fs::read(file()) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                log(&format!("clips.json okunamadı: {e}"));
                let _ = std::fs::copy(file(), file().with_extension("bozuk.json"));
                BTreeMap::new()
            }),
            Err(_) => BTreeMap::new(),
        };
        let mut s = Self { map, dirty: false, last: String::new() };
        s.import();
        s.last = s.map.iter().filter(|m| m.1.seen.is_some()).max_by_key(|m| m.1.seen).map(|m| m.0.clone()).unwrap_or_default();
        s
    }

    /// Arka plan işinin ürettiği klibin bilgilerini `import` alsın diye bırakır.
    pub fn leave(p: &Path, m: Meta) -> Res<()> {
        std::fs::write(config_dir().join("aktar.json"), serde_json::to_vec(&BTreeMap::from([(key(p), m)])).ctx(tr!("bilgiler", "clip details"))?).ctx(tr!("bilgiler yazılamadı", "could not save the clip details"))
    }

    /// Başka programdan aktarılan bilgiler bir kez alınır; var olan kayıtlar değişmez.
    pub fn import(&mut self) {
        let f = config_dir().join("aktar.json");
        let Ok(b) = std::fs::read(&f) else { return };
        match serde_json::from_slice::<BTreeMap<String, Meta>>(&b) {
            Ok(m) => {
                for (k, v) in m {
                    self.map.entry(k).or_insert(v);
                }
                self.dirty = true;
                self.save();
                if !self.dirty {
                    let _ = std::fs::remove_file(f);
                }
            }
            Err(e) => log(&format!("aktar.json okunamadı: {e}")),
        }
    }

    pub fn time(&self, p: &Path) -> Option<SystemTime> {
        self.map.get(&key(p))?.time.map(|t| UNIX_EPOCH + std::time::Duration::from_secs(t))
    }
    pub fn kept(&self, p: &Path) -> &[(f64, f64)] {
        self.map.get(&key(p)).map_or(&[], |m| m.kept())
    }
    pub fn watched(&mut self, p: &Path) {
        let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        self.edit(p, |m| m.seen = Some(t));
        self.last = key(p);
    }
    pub fn is_last(&self, p: &Path) -> bool {
        !self.last.is_empty() && self.last == key(p)
    }
    pub fn get(&self, p: &Path) -> Meta {
        self.map.get(&key(p)).cloned().unwrap_or_default()
    }
    pub fn fav(&self, p: &Path) -> bool {
        self.map.get(&key(p)).is_some_and(|m| m.fav)
    }
    pub fn edit(&mut self, p: &Path, f: impl FnOnce(&mut Meta)) {
        let k = key(p);
        f(self.map.entry(k.clone()).or_default());
        if self.map[&k] == Meta::default() {
            self.map.remove(&k);
        }
        self.dirty = true;
    }
    pub fn shared(&mut self, p: &Path, to: String) {
        let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        self.edit(p, |m| m.shares.push((t, to)));
    }
    pub fn renamed(&mut self, from: &Path, to: &Path) {
        if let Some(m) = self.map.remove(&key(from)) {
            self.map.insert(key(to), m);
            self.dirty = true;
        }
        if self.last == key(from) {
            self.last = key(to);
        }
    }
    pub fn removed(&mut self, p: &Path) {
        self.dirty |= self.map.remove(&key(p)).is_some();
    }
    pub fn save(&mut self) {
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        let tmp = file().with_extension("tmp");
        let r = serde_json::to_vec_pretty(&self.map).map_err(|e| e.to_string()).and_then(|b| std::fs::write(&tmp, b).and_then(|_| std::fs::rename(&tmp, file())).map_err(|e| e.to_string()));
        if let Err(e) = r {
            self.dirty = true;
            log(&format!("clips.json yazılamadı: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::mp4::Info;
    #[test]
    fn imported_settings() {
        let i = Info { audio: ["Ses", "Sohbet", "Mikrofon"].map(String::from).to_vec(), duration: 60.0, ..Default::default() };
        let m: Meta = serde_json::from_str(r#"{"trim":[50.0,70.0],"gain":{"Mikrofon":0,"Ses":1.5}}"#).unwrap();
        let mut e = Edit::new(&i);
        assert!(m.apply(&mut e, 60.0));
        assert_eq!(e.segments, [(50.0, 60.0)]);
        assert_eq!(e.audio.iter().map(|a| (a.volume, a.muted)).collect::<Vec<_>>(), [(1.5, false), (1.0, false), (1.0, true)]);
        let mut k = m.clone();
        k.keep(Some(&e), 60.0);
        assert_eq!((k.trim, k.kept(), &k.gain), (None, &[(50.0, 60.0)][..], &m.gain));
        // Ortası silinen klip de saklanır
        e.segments = vec![(0.0, 20.0), (40.0, 60.0)];
        k.keep(Some(&e), 60.0);
        let mut e2 = Edit::new(&i);
        assert!(k.apply(&mut e2, 60.0));
        assert!(e2 == e);
        // Gizlenen yer program yeniden açılınca da durur
        e.covers.push(Cover { image: None, color: [0; 3], x: 0.5, y: 0.5, w: 0.2, h: 0.2, start: 0.0, end: 60.0 });
        e.texts.push(TextItem { text: "a".into(), font: 1, x: 0.5, y: 0.1, size: 0.1, color: [255; 3], outline: true, boxed: false, caps: true, start: 0.0, end: 9.0 });
        e.sounds.push(Sound { what: crate::media::sfx::What::Built(crate::media::sfx::Fx::Boom), volume: 0.5, start: 1.0, end: 2.0 });
        e.audio[2].voice = Voice::Robot;
        k.keep(Some(&e), 60.0);
        let r: Meta = serde_json::from_slice(&serde_json::to_vec(&k).unwrap()).unwrap();
        let mut e3 = Edit::new(&i);
        assert!(r.apply(&mut e3, 60.0) && e3 == e);
        k.keep(None, 60.0);
        assert!(k == Meta::default());
        assert!(!Meta { trim: Some((9.0, 9.05)), ..Default::default() }.apply(&mut Edit::new(&i), 60.0));
    }
}
