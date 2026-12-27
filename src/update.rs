//! Kendini güncelleme: GitHub'daki son sürüme bakar, yenisi varsa indirip doğrular ve program dosyasının yerine koyar.
//! Çalışan süreç eski sürümle sürer; servis boşta kalınca, arayüz kullanıcı isteyince yeniden başlar.
use crate::discord::handle;
use crate::util::{cache_dir, log, Ctx, Res};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const URL: &str = "https://github.com/BulentAy/RustMoments/releases/latest/download/";
const EVERY: Duration = Duration::from_secs(6 * 3600);

/// Sürümle birlikte yayımlanan `surum.json`
#[derive(Deserialize)]
struct Latest {
    version: String,
    sha256: String,
    size: usize,
}

fn base() -> Option<String> {
    // Denemeler yerel sunucu kullanır; geliştirme derlemesi kendini güncellemez
    if cfg!(feature = "uitest") { std::env::var("RUSTMOMENT_UPDATE").ok() } else { Some(URL.into()) }
}

fn parts(v: &str) -> Option<[u32; 3]> {
    let mut p = v.trim().split('.').map(|x| x.parse().ok());
    let r = [p.next()??, p.next()??, p.next()??];
    p.next().is_none().then_some(r)
}
fn newer(a: &str, than: &str) -> bool {
    parts(a).zip(parts(than)).is_some_and(|(a, b)| a > b)
}

/// Bu program dosyasının diskteki sürümünü tutan not; aynı bilgisayardaki başka kopyalarla karışmaz.
fn note(exe: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    exe.to_string_lossy().to_lowercase().hash(&mut h);
    cache_dir().join(format!("surum-{:016x}.txt", h.finish()))
}

/// Diske konmuş ama henüz çalışmayan yeni sürüm
pub fn ready() -> Option<String> {
    let v = std::fs::read_to_string(note(&std::env::current_exe().ok()?)).ok()?;
    newer(&v, VERSION).then(|| v.trim().to_string())
}

fn sha256(d: &[u8]) -> String {
    let mut h = [0u8; 32];
    let ok = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, d, &mut h) }.is_ok();
    if ok { h.iter().map(|b| format!("{b:02x}")).collect() } else { String::new() }
}

/// Dosyayı belleğe indirir; `max` baytı aşan yanıt reddedilir.
fn get(url: &str, max: usize) -> Res<Vec<u8>> {
    let (tls, rest) = match (url.strip_prefix("https://"), url.strip_prefix("http://127.0.0.1:")) {
        (Some(r), _) => (true, r.to_string()),
        (_, Some(r)) if cfg!(any(test, feature = "uitest")) => (false, format!("127.0.0.1:{r}")),
        _ => return Err("güvensiz adres".into()),
    };
    let (host, path) = rest.split_once('/').ok_or("adres")?;
    let (host, port) = host.split_once(':').map_or((host, 443), |(h, p)| (h, p.parse().unwrap_or(0)));
    unsafe {
        let ses = handle(WinHttpOpen(&HSTRING::from(format!("RustMoment/{VERSION}")), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0), "ağ")?;
        let _ = WinHttpSetTimeouts(ses.0, 10_000, 10_000, 30_000, 30_000);
        let con = handle(WinHttpConnect(ses.0, &HSTRING::from(host), port, 0), "bağlantı")?;
        // Yönlendirmeler izlenir; WinHTTP https'ten http'ye geçmez
        let req = handle(WinHttpOpenRequest(con.0, w!("GET"), &HSTRING::from(format!("/{path}")), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), if tls { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) }), "istek")?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).ctx("GitHub'a bağlanılamadı")?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).ctx("yanıt gelmedi")?;
        let (mut code, mut sz) = (0u32, 4u32);
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut code as *mut _ as _), &mut sz, std::ptr::null_mut()).ctx("yanıt")?;
        if code == 404 {
            return Err("GitHub'da yayımlanmış sürüm bulunamadı".into());
        }
        if code != 200 {
            return Err(format!("sunucu yanıtı {code}"));
        }
        let mut out = vec![];
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut n = 0;
            WinHttpReadData(req.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n).ctx("indirme kesildi")?;
            if n == 0 {
                return Ok(out);
            }
            out.extend_from_slice(&buf[..n as usize]);
            if out.len() > max {
                return Err("dosya beklenenden büyük".into());
            }
        }
    }
}

/// Yeni dosyayı yerine koyar. Çalışan dosya silinemez ama taşınabilir; olmazsa eskisi geri gelir.
fn swap(exe: &Path, data: &[u8]) -> Res<()> {
    let new = exe.with_extension("yeni");
    let old = exe.with_extension("eski");
    let _ = std::fs::remove_file(&old);
    std::fs::write(&new, data).ctx("yeni sürüm yazılamadı")?;
    let r = std::fs::rename(exe, &old).and_then(|_| {
        std::fs::rename(&new, exe).inspect_err(|_| {
            let _ = std::fs::rename(&old, exe);
        })
    });
    if r.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    r.ctx("yeni sürüm yerine konamadı")?;
    // Çalışan dosya gizlenir; sonraki açılışta silinir
    unsafe {
        let _ = SetFileAttributesW(&HSTRING::from(old.as_path()), FILE_ATTRIBUTE_HIDDEN);
    }
    Ok(())
}

fn run(base: &str, exe: &Path, current: &str) -> Res<Option<String>> {
    let l: Latest = serde_json::from_slice(&get(&format!("{base}surum.json"), 4096)?).ctx("sürüm bilgisi okunamadı")?;
    if !newer(&l.version, current) {
        return Ok(None);
    }
    let d = get(&format!("{base}RustMoment.exe"), l.size.min(100 << 20))?;
    if d.len() != l.size || !d.starts_with(b"MZ") || !sha256(&d).eq_ignore_ascii_case(&l.sha256) {
        return Err("indirilen dosya doğrulanamadı".into());
    }
    swap(exe, &d)?;
    std::fs::write(note(exe), &l.version).ctx("sürüm notu")?;
    log(&format!("{} indirildi; yeniden başlayınca geçerli olur", l.version));
    Ok(Some(l.version))
}

/// Şimdi denetler. `Some`: yeni sürüm yerine kondu ya da zaten bekliyor.
pub fn check() -> Res<Option<String>> {
    let Some(base) = base() else { return Ok(None) };
    let exe = std::env::current_exe().ctx("konum")?;
    unsafe {
        // Servis ve arayüz aynı anda aynı dosyayı değiştirmesin
        let m = CreateMutexW(None, false, w!("Local\\RustMomentGuncelleme")).ctx("kilit")?;
        let got = matches!(WaitForSingleObject(m, 120_000), WAIT_OBJECT_0 | WAIT_ABANDONED);
        let r = if !got { Err("güncelleme zaten sürüyor".into()) } else { run(&base, &exe, ready().as_deref().unwrap_or(VERSION)).map(|v| v.or_else(ready)) };
        if got {
            let _ = ReleaseMutex(m);
        }
        let _ = CloseHandle(m);
        r
    }
}

/// Süreç açılırken: önceki güncellemenin artığını siler ve ara sıra denetlemeye başlar.
pub fn start() {
    let Ok(exe) = std::env::current_exe() else { return };
    // Elle eski bir sürüm konduysa not artık geçersizdir
    if ready().is_some() {
        let _ = std::fs::remove_file(note(&exe));
    }
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(if cfg!(feature = "uitest") { 1 } else { 15 }));
        let _ = std::fs::remove_file(exe.with_extension("eski"));
        loop {
            if crate::config::Config::load().auto_update {
                if let Err(e) = check() {
                    log(&format!("güncelleme denetimi: {e}"));
                }
            }
            std::thread::sleep(EVERY);
        }
    });
}

/// `--yeni` ile açılan süreç, yerini aldığı eskisinin kapanmasını bekler.
pub fn wait_for(gone: impl Fn() -> bool) {
    if std::env::args().any(|a| a == "--yeni") {
        for _ in 0..150 {
            if gone() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn compares_versions() {
        assert!(newer("0.2.0", "0.1.9") && newer("1.0.0", "0.99.99") && newer("0.10.0", "0.9.0"));
        assert!(!newer("0.2.0", "0.2.0") && !newer("0.1.0", "0.2.0") && !newer("bozuk", "0.1.0") && !newer("1.0", "0.1.0"));
    }

    #[test]
    fn hashes() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    fn serve(json: String, exe: Vec<u8>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let u = format!("http://127.0.0.1:{}/", l.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let mut b = [0u8; 2048];
                let n = s.read(&mut b).unwrap_or(0);
                let d = if b[..n].starts_with(b"GET /surum.json") { json.as_bytes() } else { &exe };
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", d.len()).as_bytes());
                let _ = s.write_all(d);
            }
        });
        u
    }

    #[test]
    fn replaces_only_verified_files() {
        let dir = std::env::temp_dir().join(format!("rustmoment-guncelle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("RustMoment.exe");
        std::fs::write(&exe, b"MZ eski").unwrap();
        let new = b"MZ yeni surum".to_vec();
        let json = |v: &str, h: &str| format!(r#"{{"version":"{v}","sha256":"{h}","size":{}}}"#, new.len());
        // Bozuk içerik ve eski sürüm dosyaya dokunmaz
        assert!(run(&serve(json("9.0.0", &sha256(b"baska")), new.clone()), &exe, "1.0.0").is_err());
        assert_eq!(run(&serve(json("1.0.0", &sha256(&new)), new.clone()), &exe, "1.0.0"), Ok(None));
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ eski");
        assert_eq!(run(&serve(json("9.0.0", &sha256(&new)), new.clone()), &exe, "1.0.0"), Ok(Some("9.0.0".into())));
        assert_eq!(std::fs::read(&exe).unwrap(), new);
        assert_eq!(std::fs::read(exe.with_extension("eski")).unwrap(), b"MZ eski");
        let _ = std::fs::remove_file(note(&exe));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn refuses_plain_http() {
        assert!(get("http://example.com/a", 10).is_err());
    }
}
