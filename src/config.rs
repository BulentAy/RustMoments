use crate::lang::Lang;
use crate::util::{config_dir, default_clips_dir, Ctx, Res};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum CaptureMode {
    /// Yalnızca oyun algılanınca
    Game,
    /// Her zaman ana ekran
    Desktop,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum Codec {
    H264,
    Hevc,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct Hotkey {
    /// MOD_ALT=1, MOD_CONTROL=2, MOD_SHIFT=4, MOD_WIN=8
    pub mods: u32,
    pub vk: u32,
}

impl Hotkey {
    pub fn label(&self) -> String {
        if self.vk == 0 {
            return tr!("Atanmadı", "Not set").into();
        }
        let mut s = String::new();
        for (bit, n) in [(2, "Ctrl + "), (1, "Alt + "), (4, "Shift + "), (8, "Win + ")] {
            if self.mods & bit != 0 {
                s.push_str(n);
            }
        }
        s + &vk_name(self.vk)
    }
}

pub fn vk_name(vk: u32) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(vk).unwrap().to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x60..=0x69 => format!("Num {}", vk - 0x60),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "Page Up".into(),
        0x22 => "Page Down".into(),
        0x20 => "Space".into(),
        0x25 => tr!("Sol", "Left").into(),
        0x26 => tr!("Yukarı", "Up").into(),
        0x27 => tr!("Sağ", "Right").into(),
        0x28 => tr!("Aşağı", "Down").into(),
        _ => trf!("Tuş 0x{vk:02X}", "Key 0x{vk:02X}"),
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct MicConfig {
    pub enabled: bool,
    /// Boş = Windows varsayılanı
    pub device: String,
    pub gain_db: f32,
    pub highpass: bool,
    /// Yapay zekâ (RNNoise) gürültü engelleme
    pub ai_nr: bool,
    pub ai_strength: f32,
    pub gate: bool,
    pub gate_db: f32,
    pub comp: bool,
    /// 0..1
    pub comp_amount: f32,
    pub smart_volume: bool,
    pub eq: bool,
    pub eq_db: [f32; 10],
}

impl Default for MicConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            device: String::new(),
            gain_db: 0.0,
            highpass: true,
            ai_nr: true,
            ai_strength: 0.7,
            gate: false,
            gate_db: -45.0,
            comp: true,
            comp_amount: 0.35,
            smart_volume: false,
            eq: false,
            eq_db: [0.0; 10],
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum Light {
    Off,
    /// Üç bölgenin renkleri
    Fixed,
    Rainbow,
}

/// SteelSeries fare ayarları (mouse.rs)
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct MouseConfig {
    /// Kapalıyken fareye hiçbir şey yazılmaz
    pub on: bool,
    /// DPI düğmesinin gezdiği kademeler (1-5)
    pub dpi: Vec<u32>,
    pub polling: u32,
    pub light: Light,
    /// Üst, orta, alt
    pub colors: [[u8; 3]; 3],
    /// Tıklayınca parlama
    pub react: bool,
    pub react_color: [u8; 3],
}

impl Default for MouseConfig {
    fn default() -> Self {
        Self { on: false, dpi: vec![800], polling: 1000, light: Light::Rainbow, colors: [[225, 29, 55]; 3], react: false, react_color: [255; 3] }
    }
}

impl MouseConfig {
    fn clamp(&mut self) {
        use crate::mouse::*;
        self.dpi.truncate(DPI_LEVELS);
        for d in &mut self.dpi {
            *d = (*d).clamp(DPI_MIN, DPI_MAX) / 100 * 100;
        }
        if self.dpi.is_empty() {
            self.dpi = Self::default().dpi;
        }
        if !POLLING.contains(&self.polling) {
            self.polling = 1000;
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Webhook {
    pub name: String,
    /// DPAPI ile şifrelenmiş URL (hex)
    pub secret: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    /// İlk kurulumda İngilizce; dil seçeneği yokken yazılmış ayarlar Türkçe kalır
    #[serde(default = "before_lang")]
    pub lang: Lang,
    pub enabled: bool,
    pub mode: CaptureMode,
    /// Program her açıldığında masaüstü kaydı açık gelsin, duraklatılmışsa da sürsün
    pub desktop_auto: bool,
    /// Tüm ekran kaydında kullanılan monitör (`monitors::Monitor::id`); boşsa ana monitör
    pub monitor: String,
    pub clip_seconds: u32,
    pub fps: u32,
    /// 0 = kaynak çözünürlüğü
    pub height: u32,
    /// Dar çözünürlükte oynanan oyunu ekranda göründüğü gibi 16:9 kaydet
    pub stretch: bool,
    /// Klasördeki dar kliplerin 16:9 kopyası kendiliğinden çıkarılsın
    pub widen_old: bool,
    pub codec: Codec,
    pub bitrate_mbps: u32,
    pub ring_in_ram: bool,
    pub clips_dir: String,
    pub hotkey_clip: Hotkey,
    pub hotkey_record: Hotkey,
    /// Tüm ekran ile oyunlar arasında geçiş; başta atanmamıştır
    pub hotkey_mode: Hotkey,
    pub autostart: bool,
    pub sound: bool,
    pub overlay: bool,
    pub cursor: bool,
    pub game_audio: bool,
    pub game_volume: f32,
    /// Dinlenecek hoparlör; boş = otomatik (yalnızca oyunun sesi)
    pub game_device: String,
    /// Discord, TeamSpeak, Mumble
    pub chat_audio: bool,
    pub chat_volume: f32,
    /// Dinlenecek hoparlör; boş = otomatik (sohbet uygulamaları)
    pub chat_device: String,
    /// "Ses" kanalına müzik, tarayıcı vb. de girsin
    pub other_apps: bool,
    pub mic: MicConfig,
    pub mouse: MouseConfig,
    pub games_added: Vec<String>,
    pub games_blocked: Vec<String>,
    pub webhooks: Vec<Webhook>,
    /// 0 = orijinal, sıkıştırma yok
    pub discord_limit_mb: u32,
    /// Klip izlerken ses düzeyi; dosyayı etkilemez
    pub preview_volume: f32,
    /// Gülünce, bağırınca kendiliğinden klip al
    pub auto_clip: bool,
    /// 0 az, 1 orta, 2 çok
    pub auto_level: u8,
    /// Tepkisi sayılan: 0 ikisi, 1 yalnızca mikrofon, 2 yalnızca sohbet
    pub auto_from: u8,
    /// Oyun kapanınca o oturumun klipleri gösterilsin
    pub summary: bool,
    /// Yeni sürümleri GitHub'dan kendiliğinden al
    pub auto_update: bool,
}

fn before_lang() -> Lang {
    Lang::Tr
}

impl Default for Config {
    fn default() -> Self {
        Self {
            lang: Lang::En,
            enabled: true,
            mode: CaptureMode::Game,
            desktop_auto: false,
            monitor: String::new(),
            clip_seconds: 30,
            fps: 60,
            height: 0,
            stretch: true,
            widen_old: false,
            codec: Codec::H264,
            bitrate_mbps: 20,
            ring_in_ram: false,
            clips_dir: default_clips_dir().to_string_lossy().into_owned(),
            hotkey_clip: Hotkey { mods: 1, vk: 0x79 },
            hotkey_record: Hotkey { mods: 1, vk: 0x78 },
            hotkey_mode: Hotkey { mods: 0, vk: 0 },
            autostart: true,
            sound: true,
            overlay: true,
            cursor: false,
            game_audio: true,
            game_volume: 1.0,
            game_device: String::new(),
            chat_audio: true,
            chat_volume: 1.0,
            chat_device: String::new(),
            other_apps: false,
            mic: MicConfig::default(),
            mouse: MouseConfig::default(),
            games_added: vec![],
            games_blocked: vec![],
            webhooks: vec![],
            discord_limit_mb: 10,
            preview_volume: 1.0,
            auto_clip: false,
            auto_level: 1,
            auto_from: 0,
            summary: true,
            auto_update: true,
        }
    }
}

impl Config {
    fn path() -> PathBuf {
        config_dir().join("config.json")
    }

    /// Ayarları okur ve programın dilini ona göre seçer.
    pub fn load() -> Self {
        let c = Self::read();
        crate::lang::set(c.lang);
        c
    }

    fn read() -> Self {
        let path = Self::path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            // Eski sürümün henüz taşınmamış klasörü
            let old = path.parent().is_some_and(|d| d.ends_with(crate::util::OLD_NAME));
            return Self { lang: if old { Lang::Tr } else { Lang::En }, ..Self::default() };
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(mut c) => {
                c.clamp();
                c
            }
            Err(e) => {
                crate::util::log(&format!("config okunamadı, varsayılana dönülüyor: {e}"));
                let _ = std::fs::copy(&path, path.with_extension("bozuk.json"));
                Self::default()
            }
        }
    }

    fn clamp(&mut self) {
        self.clip_seconds = self.clip_seconds.clamp(10, 600);
        self.fps = self.fps.clamp(24, 240);
        self.bitrate_mbps = self.bitrate_mbps.clamp(2, 150);
        self.mouse.clamp();
        if self.clips_dir.trim().is_empty() {
            self.clips_dir = default_clips_dir().to_string_lossy().into_owned();
        }
    }

    pub fn save(&self) -> Res<()> {
        let path = Self::path();
        // Servis ve arayüz aynı anda kaydedebilir
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).ctx("config")?).ctx(tr!("config yazılamadı", "could not save the settings"))?;
        std::fs::rename(&tmp, &path).ctx(tr!("config yazılamadı", "could not save the settings"))
    }

    /// Program açılırken: masaüstü kaydı kendiliğinden açılacaksa açar. `true`: ayar değişti
    pub fn on_start(&mut self) -> bool {
        let open = self.desktop_auto && (self.mode != CaptureMode::Desktop || !self.enabled);
        if open {
            (self.mode, self.enabled) = (CaptureMode::Desktop, true);
        }
        open
    }

    /// Bu alanlar değişince kayıt motorunun yeniden başlaması gerekir.
    pub fn needs_restart(&self, o: &Self) -> bool {
        self.enabled != o.enabled
            || self.mode != o.mode
            || self.clip_seconds != o.clip_seconds
            || self.fps != o.fps
            || self.height != o.height
            || self.stretch != o.stretch
            || self.codec != o.codec
            || self.bitrate_mbps != o.bitrate_mbps
            || self.ring_in_ram != o.ring_in_ram
            || self.cursor != o.cursor
            || self.game_audio != o.game_audio
            || self.chat_audio != o.chat_audio
            || self.game_device != o.game_device
            || self.chat_device != o.chat_device
            || self.other_apps != o.other_apps
            || self.mic.enabled != o.mic.enabled
            || self.mic.device != o.mic.device
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_opens_only_when_asked() {
        // Bu ayarları bilmeyen eski config.json
        let mut c: Config = serde_json::from_str(r#"{"mode":"Game"}"#).unwrap();
        assert!(!c.on_start() && c.mode == CaptureMode::Game);
        c.desktop_auto = true;
        assert!(c.on_start() && c.mode == CaptureMode::Desktop);
        assert!(!c.on_start());
        // Duraklatılmış yakalama da açılır, ama yalnızca ayar açıksa
        c.enabled = false;
        assert!(c.on_start() && c.enabled);
        (c.enabled, c.desktop_auto) = (false, false);
        assert!(!c.on_start() && !c.enabled);
    }
}
