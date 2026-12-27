//! Oyun oturumu: açılıştan kapanışa alınan klipler. Servis yazar, arayüz bir kez okur.
use crate::util::{config_dir, log};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Session {
    pub game: String,
    /// Unix saniyesi
    pub start: u64,
    pub end: u64,
    pub clips: Vec<PathBuf>,
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn file() -> PathBuf {
    config_dir().join("oturum.json")
}

impl Session {
    pub fn new(game: &str) -> Self {
        Self { game: game.into(), start: unix_now(), end: 0, clips: vec![] }
    }

    pub fn store(&self) -> bool {
        let r = serde_json::to_vec(self).map_err(|e| e.to_string()).and_then(|b| std::fs::write(file(), b).map_err(|e| e.to_string()));
        if let Err(e) = &r {
            log(&format!("oturum özeti yazılamadı: {e}"));
        }
        r.is_ok()
    }

    pub fn waiting() -> bool {
        file().exists()
    }

    /// Bekleyen özeti alır; aynı özet ikinci kez gösterilmez. Eskimiş ya da klipsiz kalmış özet atılır.
    pub fn take() -> Option<Self> {
        let b = std::fs::read(file()).ok()?;
        let _ = std::fs::remove_file(file());
        let mut s: Self = serde_json::from_slice(&b).ok()?;
        s.clips.retain(|p| p.exists());
        (!s.clips.is_empty() && s.end + 3600 > unix_now()).then_some(s)
    }

    /// `1 sa 24 dk`
    pub fn length(&self) -> String {
        let m = Duration::from_secs(self.end.saturating_sub(self.start)).as_secs().div_ceil(60);
        if m >= 60 { trf!("{} sa {} dk", "{} h {} min", m / 60, m % 60) } else { trf!("{m} dk", "{m} min") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_length_reads_well() {
        let s = |n: u64| Session { game: String::new(), start: 100, end: 100 + n, clips: vec![] }.length();
        assert_eq!([s(20), s(3600), s(5040)], ["1 min", "1 h 0 min", "1 h 24 min"]);
    }
}
