//! Küçük Win32 yardımcıları: yollar, log, saat, metin dönüşümleri.
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use windows::core::{GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_RoamingAppData, FOLDERID_Videos, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
};

pub type Res<T> = Result<T, String>;

pub trait Ctx<T> {
    fn ctx(self, what: &str) -> Res<T>;
}
impl<T, E: std::fmt::Display> Ctx<T> for Result<T, E> {
    fn ctx(self, what: &str) -> Res<T> {
        self.map_err(|e| format!("{what}: {e}"))
    }
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(w: &[u16]) -> String {
    let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..n])
}

fn known(id: &GUID) -> PathBuf {
    unsafe {
        match SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None::<HANDLE>) {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as _));
                PathBuf::from(s)
            }
            Err(_) => std::env::temp_dir(),
        }
    }
}

/// Test/taşınabilir kullanım için `RUSTMOMENT_HOME` tüm veri klasörlerini tek yere toplar.
fn home() -> Option<PathBuf> {
    std::env::var_os("RUSTMOMENT_HOME").map(PathBuf::from)
}

/// Denemede çalışan kopya: kurulu programın klasörlerine, pencerelerine ve başlangıç kaydına karışmaz.
pub fn isolated() -> bool {
    home().is_some() || base_dir().is_some()
}

/// Yalnızca denemeler: AppData ve Videolar'ın yerine geçen klasör; adlandırma gerçek kurulumdaki gibidir
fn base_dir() -> Option<PathBuf> {
    if cfg!(feature = "uitest") { std::env::var_os("RUSTMOMENT_BASE").map(PathBuf::from) } else { None }
}

pub const NAME: &str = "RustMoments";
/// 0.7.0 ve öncesinin adı
pub const OLD_NAME: &str = "RustMoment";

/// Programın klasörlerinin durduğu yerler: ayarlar, önbellek, klipler
pub fn roots() -> [PathBuf; 3] {
    match base_dir() {
        Some(b) => ["Roaming", "Local", "Videos"].map(|n| b.join(n)),
        None => [&FOLDERID_RoamingAppData, &FOLDERID_LocalAppData, &FOLDERID_Videos].map(known),
    }
}

/// Eski adlı klasör henüz taşınamadıysa (`renamed`) o kullanılır.
fn named(root: &Path) -> PathBuf {
    let (new, old) = (root.join(NAME), root.join(OLD_NAME));
    if !new.exists() && old.exists() { old } else { new }
}

fn ensured(p: PathBuf) -> PathBuf {
    let _ = std::fs::create_dir_all(&p);
    p
}

pub fn config_dir() -> PathBuf {
    ensured(home().unwrap_or_else(|| named(&roots()[0])))
}
pub fn cache_dir() -> PathBuf {
    ensured(home().map(|h| h.join("cache")).unwrap_or_else(|| named(&roots()[1])))
}
pub fn videos_dir() -> PathBuf {
    known(&FOLDERID_Videos)
}
pub fn default_clips_dir() -> PathBuf {
    home().map(|h| h.join("clips")).unwrap_or_else(|| named(&roots()[2]))
}

static LOG: OnceLock<Mutex<std::fs::File>> = OnceLock::new();

pub fn log_init(name: &str) {
    let path = config_dir().join(format!("{name}.log"));
    if std::fs::metadata(&path).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = LOG.set(Mutex::new(f));
    }
    crash_log_init();
    std::panic::set_hook(Box::new(|i| log(&format!("PANIC {i}"))));
}

pub fn log(msg: &str) {
    let line = format!("{} {}\n", timestamp(), msg);
    match LOG.get() {
        Some(f) => {
            if let Ok(mut f) = f.lock() {
                let _ = f.write_all(line.as_bytes());
            }
        }
        None => eprint!("{line}"),
    }
}

/// `2026-12-26 14-03-22` (dosya adına uygun)
pub fn timestamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// QPC saati, 100 ns birimiyle (WASAPI ve WGC ile aynı zaman tabanı).
pub fn now_100ns() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    let f = *FREQ.get_or_init(|| {
        let mut f = 0;
        unsafe { let _ = QueryPerformanceFrequency(&mut f); }
        f.max(1)
    });
    let mut c = 0;
    unsafe { let _ = QueryPerformanceCounter(&mut c); }
    (c as i128 * 10_000_000 / f as i128) as i64
}

pub fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { ' ' } else { c })
        .filter(|c| !matches!(c, '™' | '®' | '©'))
        .collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s.trim_matches(['.', ' ']).to_string();
    if s.is_empty() { tr!("Bilinmeyen", "Unknown").into() } else { s.chars().take(80).collect() }
}

/// Var olan dosyayı ezmemek için gerekirse ` (2)` ekler.
pub fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut p = dir.join(format!("{stem}.{ext}"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem} ({n}).{ext}"));
        n += 1;
    }
    p
}

pub fn spawn_self(args: &[&str]) -> std::io::Result<()> {
    std::process::Command::new(std::env::current_exe()?).args(args).creation_flags(0x0800_0000).spawn().map(|_| ())
}

pub fn shell_open(target: &str) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    unsafe {
        ShellExecuteW(None, windows::core::w!("open"), &HSTRING::from(target), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

pub fn reveal_in_explorer(p: &Path) {
    let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", p.display())).spawn();
}

pub fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.0);
    let t = s as u64;
    if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) } else { format!("{:02}:{:02}", t / 60, t % 60) }
}

pub fn fmt_size(b: u64) -> String {
    let mb = b as f64 / 1048576.0;
    if mb >= 1024.0 { format!("{:.2} GB", mb / 1024.0) } else { format!("{mb:.1} MB") }
}

/// Sürücü/sistem kaynaklı çökmelerin yerini log dosyasına yazar.
pub fn crash_log_init() {
    use windows::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};
    unsafe extern "system" fn on_crash(p: *mut EXCEPTION_POINTERS) -> i32 {
        static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let r = &*(*p).ExceptionRecord;
        let code = r.ExceptionCode.0 as u32;
        // Yalnızca bellek ihlali ve yığın/heap bozulması; C++ istisnaları normaldir
        if matches!(code, 0xC000_0005 | 0xC000_0374 | 0xC000_0409) && !ONCE.swap(true, std::sync::atomic::Ordering::SeqCst) {
            log(&format!("ÇÖKME 0x{code:08X} @ {:?}\n{}", r.ExceptionAddress, std::backtrace::Backtrace::force_capture()));
        }
        0
    }
    unsafe {
        AddVectoredExceptionHandler(0, Some(on_crash));
    }
}

/// `26 Ara 2026, 03:48` (yerel saat)
pub fn fmt_date(t: std::time::SystemTime) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let d = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let n = d.as_nanos() as u64 / 100 + 116_444_736_000_000_000;
    let f = FILETIME { dwLowDateTime: n as u32, dwHighDateTime: (n >> 32) as u32 };
    let (mut u, mut l) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        if FileTimeToSystemTime(&f, &mut u).is_err() || SystemTimeToTzSpecificLocalTime(None, &u, &mut l).is_err() {
            return String::new();
        }
    }
    let m = tr!(["Oca", "Şub", "Mar", "Nis", "May", "Haz", "Tem", "Ağu", "Eyl", "Eki", "Kas", "Ara"], ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"])[(l.wMonth.max(1) as usize - 1).min(11)];
    format!("{} {m} {}, {:02}:{:02}", l.wDay, l.wYear, l.wHour, l.wMinute)
}
