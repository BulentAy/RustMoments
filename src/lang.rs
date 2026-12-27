//! Arayüz dili. Her yazı kodda iki diliyle yan yana durur: `tr!("Türkçe", "English")`.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static EN: AtomicBool = AtomicBool::new(true);

pub fn en() -> bool {
    EN.load(Relaxed)
}

pub fn set(l: Lang) {
    EN.store(l == Lang::En, Relaxed);
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    En,
    Tr,
}

/// Sabit yazı
#[macro_export]
macro_rules! tr {
    ($tr:expr, $en:expr) => {
        if $crate::lang::en() { $en } else { $tr }
    };
}

/// `format!` ile kurulan yazı; değerler iki dilde de aynı sırayla kullanılır
#[macro_export]
macro_rules! trf {
    ($tr:literal, $en:literal $($a:tt)*) => {
        if $crate::lang::en() { format!($en $($a)*) } else { format!($tr $($a)*) }
    };
}

/// Programın kendi açtığı klip klasörleri; dil sonradan değişse de aynı grupta görünürler
pub fn folder(name: &str) -> &str {
    match name {
        "Masaüstü" | "Desktop" => tr!("Masaüstü", "Desktop"),
        "Montaj" | "Montage" => tr!("Montaj", "Montage"),
        _ => name,
    }
}

/// Dosyalarda hep Türkçe duran ses kanalı adının ekrandaki karşılığı
pub fn track(name: &str) -> &str {
    match name {
        "Ses" => tr!("Ses", "Game"),
        "Sohbet" => tr!("Sohbet", "Chat"),
        "Mikrofon" => tr!("Mikrofon", "Microphone"),
        "Efekt" => tr!("Efekt", "Effects"),
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn new_users_get_english_old_ones_keep_turkish() {
        assert_eq!(Config::default().lang, Lang::En);
        let read = |s: &str| serde_json::from_str::<Config>(s).unwrap().lang;
        assert_eq!(read(r#"{"clip_seconds":45}"#), Lang::Tr);
        assert_eq!(read(&serde_json::to_string(&Config::default()).unwrap()), Lang::En);
        assert_eq!(read(r#"{"lang":"en"}"#), Lang::En);
    }

    #[test]
    fn known_folders_group_together() {
        assert_eq!(folder("Masaüstü"), folder("Desktop"));
        assert_eq!(folder("Montaj"), folder("Montage"));
        assert_eq!(folder("VALORANT"), "VALORANT");
    }
}
