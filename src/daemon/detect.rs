//! Oyun algılama. Oyun sürecine asla dokunmaz (bellek okuma / DLL yok), yalnızca
//! yol, pencere ve Windows'un kendi oyun listesine bakar: anti-cheat dostu.
use crate::config::Config;
use crate::engine::recorder::Target;
use crate::util::{from_wide, wide};
use std::path::Path;
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Oyun kütüphanesi klasörleri (küçük harf)
const LIBS: &[&str] = &[
    r"\steamapps\common\", r"\epic games\", r"\riot games\", r"\ubisoft game launcher\games\", r"\gog galaxy\games\", r"\gog games\",
    r"\ea games\", r"\origin games\", r"\xboxgames\", r"\rockstar games\", r"\roblox\versions\", r"\battlestate games\", r"\hoyoplay\games\", r"\amazon games\library\",
];

const KNOWN: &[(&str, &str)] = &[
    ("cs2.exe", "Counter-Strike 2"), ("csgo.exe", "CS:GO"), ("valorant-win64-shipping.exe", "VALORANT"), ("league of legends.exe", "League of Legends"),
    ("dota2.exe", "Dota 2"), ("fortniteclient-win64-shipping.exe", "Fortnite"), ("r5apex.exe", "Apex Legends"), ("r5apex_dx12.exe", "Apex Legends"),
    ("overwatch.exe", "Overwatch 2"), ("gta5.exe", "GTA V"), ("gta5_enhanced.exe", "GTA V"), ("fivem_gtaprocess.exe", "FiveM"), ("rdr2.exe", "Red Dead Redemption 2"),
    ("rocketleague.exe", "Rocket League"), ("robloxplayerbeta.exe", "Roblox"), ("minecraft.windows.exe", "Minecraft"), ("tslgame.exe", "PUBG"),
    ("cod.exe", "Call of Duty"), ("rainbowsix.exe", "Rainbow Six Siege"), ("rustclient.exe", "Rust"), ("escapefromtarkov.exe", "Escape from Tarkov"),
    ("genshinimpact.exe", "Genshin Impact"), ("starrail.exe", "Honkai: Star Rail"), ("zenlesszonezero.exe", "Zenless Zone Zero"), ("wow.exe", "World of Warcraft"),
    ("diablo iv.exe", "Diablo IV"), ("hearthstone.exe", "Hearthstone"), ("eldenring.exe", "Elden Ring"), ("witcher3.exe", "The Witcher 3"), ("cyberpunk2077.exe", "Cyberpunk 2077"),
    ("metin2client.exe", "Metin2"), ("knightonline.exe", "Knight Online"), ("wolfteam.bin", "Wolfteam"), ("osu!.exe", "osu!"), ("fc26.exe", "EA SPORTS FC 26"), ("fc25.exe", "EA SPORTS FC 25"),
    ("marvel-win64-shipping.exe", "Marvel Rivals"), ("bf6.exe", "Battlefield 6"),
];

/// Oyun kütüphanelerinde bulunsa ya da tam ekran olsa da oyun sayılmayanlar
const NOT_GAMES: &[&str] = &[
    "steam", "steamwebhelper", "epicgameslauncher", "epicwebhelper", "riotclientux", "riotclientuxrender", "riotclientservices", "riot client", "leagueclient", "leagueclientux", "leagueclientuxrender",
    "battle.net", "eadesktop", "ealauncher", "origin", "upc", "ubisoftconnect", "galaxyclient", "launcher", "rockstarservice", "socialclubhelper", "launcherpatcher", "easyanticheat", "easyanticheat_eos", "beservice", "crashreportclient",
    "unitycrashhandler64", "unrealcefsubprocess", "wallpaper32", "wallpaper64", "ui32", "blender", "obs64", "soundpad", "vrmonitor", "vrserver", "unrealeditor", "ue4editor",
    "chrome", "msedge", "firefox", "opera", "brave", "vivaldi", "discord", "discordptb", "discordcanary", "spotify", "vlc", "mpc-hc64", "mpv", "potplayermini64", "code", "devenv", "explorer", "rustmoment", "rustmoments", "claude", "whatsapp", "telegram", "photoshop", "powerpnt",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub hwnd: isize,
    pub pid: u32,
    pub exe: String,
    pub title: String,
}

pub fn exe_of(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut b = [0u16; 1024];
        let mut n = b.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n);
        let _ = CloseHandle(h);
        r.ok().map(|_| String::from_utf16_lossy(&b[..n as usize]))
    }
}

pub fn inspect(h: HWND) -> Option<Window> {
    unsafe {
        if h.is_invalid() || !IsWindowVisible(h).as_bool() {
            return None;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        if cloaked != 0 || GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return None;
        }
        let mut t = [0u16; 256];
        GetWindowTextW(h, &mut t);
        Some(Window { hwnd: h.0 as isize, pid, exe: exe_of(pid)?, title: from_wide(&t) })
    }
}

fn big_enough(h: HWND) -> bool {
    let mut r = RECT::default();
    unsafe { !IsIconic(h).as_bool() && GetClientRect(h, &mut r).is_ok() && r.right >= 640 && r.bottom >= 360 }
}

/// Windows'un "tam ekran oyun" bilgisi hangi pencere olduğunu söylemez; oyundan çıkarken öne gelen
/// program oyun sanılmasın.
fn covers_screen(h: HWND) -> bool {
    let (mut r, mut m) = (RECT::default(), MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() });
    let ok = unsafe { GetWindowRect(h, &mut r).is_ok() && GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTOPRIMARY), &mut m).as_bool() };
    let m = m.rcMonitor;
    ok && r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
}

fn file_name(exe: &str) -> String {
    Path::new(exe).file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
}

pub fn listed(list: &[String], exe: &str) -> bool {
    list.iter().any(|x| x.eq_ignore_ascii_case(exe))
}

/// Yalnızca yola bakan, yan etkisiz karar.
pub fn looks_like_game(cfg: &Config, exe: &str, title: &str) -> bool {
    if listed(&cfg.games_blocked, exe) {
        return false;
    }
    if listed(&cfg.games_added, exe) {
        return true;
    }
    let low = exe.to_lowercase();
    let f = file_name(exe);
    let stem = f.trim_end_matches(".exe");
    if low.contains(r":\windows\") || NOT_GAMES.contains(&stem) {
        return false;
    }
    KNOWN.iter().any(|k| k.0 == f)
        || f.ends_with("-win64-shipping.exe")
        || f.ends_with("-wingdk-shipping.exe")
        || (matches!(f.as_str(), "javaw.exe" | "java.exe") && title.starts_with("Minecraft"))
        || LIBS.iter().any(|l| low.contains(l))
}

/// Windows Oyun Çubuğu'nun oyun olarak kaydettiği exe'ler.
fn windows_knows(exe: &str) -> bool {
    unsafe {
        let mut root = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!(r"System\GameConfigStore\Children"), None, KEY_READ, &mut root).is_err() {
            return false;
        }
        let mut found = false;
        let mut i = 0;
        loop {
            let mut name = [0u16; 128];
            let mut n = name.len() as u32;
            if RegEnumKeyExW(root, i, Some(PWSTR(name.as_mut_ptr())), &mut n, None, None, None, None).is_err() {
                break;
            }
            i += 1;
            let mut b = [0u16; 1024];
            let mut sz = std::mem::size_of_val(&b) as u32;
            if RegGetValueW(root, PCWSTR(name.as_ptr()), w!("MatchedExeFullPath"), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut sz)).is_ok()
                && from_wide(&b).eq_ignore_ascii_case(exe)
            {
                found = true;
                break;
            }
        }
        let _ = RegCloseKey(root);
        found
    }
}

/// Pencere hâlâ aynı programın mı
pub fn alive(t: &Target) -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(HWND(t.hwnd as _), Some(&mut pid)) != 0 && pid == t.pid }
}

pub fn detect(cfg: &Config, h: HWND) -> Option<Target> {
    let win = inspect(h)?;
    if !big_enough(h) {
        return None;
    }
    let f = file_name(&win.exe);
    let stem = f.trim_end_matches(".exe");
    let mut yes = looks_like_game(cfg, &win.exe, &win.title);
    if !yes && !listed(&cfg.games_blocked, &win.exe) && !NOT_GAMES.contains(&stem) && !win.exe.to_lowercase().contains(r":\windows\") {
        yes = windows_knows(&win.exe) || covers_screen(h) && unsafe { SHQueryUserNotificationState() }.map(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN).unwrap_or(false);
    }
    yes.then(|| Target { hwnd: win.hwnd, monitor: unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTOPRIMARY) }.0 as isize, pid: win.pid, name: game_name(&win.exe, &win.title) })
}

pub fn game_name(exe: &str, title: &str) -> String {
    let f = file_name(exe);
    if let Some(k) = KNOWN.iter().find(|k| k.0 == f) {
        return k.1.into();
    }
    if title.starts_with("Minecraft") {
        return "Minecraft".into();
    }
    if let Some(n) = steam_name(exe) {
        return n;
    }
    let generic = |s: &String| !s.trim().is_empty() && !["BootstrapPackagedGame", "UnrealGame", "UE4Game", "Unity Player", "Game"].contains(&s.trim());
    version_string(exe, "ProductName")
        .filter(generic)
        .or_else(|| version_string(exe, "FileDescription").filter(generic))
        .or_else(|| Some(title.to_string()).filter(generic))
        .unwrap_or_else(|| Path::new(exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default())
}

fn steam_name(exe: &str) -> Option<String> {
    let at = exe.to_lowercase().find(r"\steamapps\common\")?;
    let apps = exe.get(..at + r"\steamapps".len())?;
    let dir = exe.get(at + r"\steamapps\common\".len()..)?.split('\\').next()?;
    for e in std::fs::read_dir(apps).ok()?.flatten() {
        if e.path().extension().is_some_and(|x| x == "acf") {
            let t = std::fs::read_to_string(e.path()).unwrap_or_default();
            if acf(&t, "installdir").is_some_and(|d| d.eq_ignore_ascii_case(dir)) {
                return acf(&t, "name");
            }
        }
    }
    Some(dir.to_string())
}

fn acf(t: &str, key: &str) -> Option<String> {
    let l = t.lines().map(str::trim).find(|l| l.starts_with(&format!("\"{key}\"")))?;
    l.split('"').nth(3).map(str::to_string)
}

fn version_string(exe: &str, key: &str) -> Option<String> {
    unsafe {
        let p = HSTRING::from(exe);
        let n = GetFileVersionInfoSizeW(&p, None);
        if n == 0 {
            return None;
        }
        let mut b = vec![0u8; n as usize];
        GetFileVersionInfoW(&p, None, n, b.as_mut_ptr() as _).ok()?;
        let (mut v, mut len) = (std::ptr::null_mut(), 0u32);
        if !VerQueryValueW(b.as_ptr() as _, w!(r"\VarFileInfo\Translation"), &mut v, &mut len).as_bool() || len < 4 {
            return None;
        }
        let (lang, cp) = (*(v as *const u16), *(v as *const u16).add(1));
        let q = wide(&format!(r"\StringFileInfo\{lang:04x}{cp:04x}\{key}"));
        if !VerQueryValueW(b.as_ptr() as _, PCWSTR(q.as_ptr()), &mut v, &mut len).as_bool() || len == 0 {
            return None;
        }
        Some(from_wide(std::slice::from_raw_parts(v as *const u16, len as usize)))
    }
}

/// Ayarlardaki "çalışan uygulamalardan ekle" listesi.
pub fn running_windows() -> Vec<Window> {
    unsafe extern "system" fn cb(h: HWND, l: windows::Win32::Foundation::LPARAM) -> windows::core::BOOL {
        let v = &mut *(l.0 as *mut Vec<Window>);
        if let Some(w) = inspect(h).filter(|w| !w.title.is_empty() && !w.exe.to_lowercase().contains(r":\windows\")) {
            if !v.iter().any(|x| x.exe == w.exe) {
                v.push(w);
            }
        }
        true.into()
    }
    let mut v: Vec<Window> = vec![];
    unsafe {
        let _ = EnumWindows(Some(cb), windows::Win32::Foundation::LPARAM(&mut v as *mut _ as isize));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classification() {
        let mut c = Config::default();
        let g = |c: &Config, e: &str| looks_like_game(c, e, "");
        assert!(g(&c, r"D:\SteamLibrary\steamapps\common\Hades\x64\Hades.exe"));
        assert!(g(&c, r"C:\Riot Games\VALORANT\live\ShooterGame\Binaries\Win64\VALORANT-Win64-Shipping.exe"));
        assert!(g(&c, r"E:\baska\MyGame-Win64-Shipping.exe"));
        assert!(!g(&c, r"C:\Riot Games\Riot Client\RiotClientUx.exe"));
        assert!(!g(&c, r"C:\Program Files (x86)\Steam\steamapps\common\wallpaper_engine\wallpaper64.exe"));
        assert!(!g(&c, r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
        assert!(!g(&c, r"C:\Windows\System32\notepad.exe"));
        assert!(looks_like_game(&c, r"C:\jdk\bin\javaw.exe", "Minecraft 1.21.4"));
        assert!(!looks_like_game(&c, r"C:\jdk\bin\javaw.exe", "IntelliJ"));
        c.games_added.push(r"D:\x\ozel.exe".into());
        assert!(g(&c, r"d:\X\OZEL.exe"));
        c.games_blocked.push(r"D:\SteamLibrary\steamapps\common\Hades\x64\Hades.exe".into());
        assert!(!g(&c, r"D:\SteamLibrary\steamapps\common\Hades\x64\Hades.exe"));
    }
    #[test]
    fn acf_parse() {
        assert_eq!(acf("\"AppState\"\n{\n\t\"name\"\t\t\"Hades II\"\n\t\"installdir\"\t\t\"Hades2\"\n}", "name").unwrap(), "Hades II");
    }
}
