//! Kendini güncelleme: GitHub'daki son sürüme bakar, yenisi varsa indirip doğrular ve program dosyasının yerine koyar.
//! Çalışan süreç eski sürümle sürer; servis boşta kalınca, arayüz kullanıcı isteyince yeniden başlar.
use crate::discord::handle;
use crate::install::retry;
use crate::util::{cache_dir, log, Ctx, Res};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Deponun yeni ve eski adı; biri bulunamazsa öteki denenir
const URLS: [&str; 2] = ["https://github.com/LeBlach/RustMoments/releases/latest/download/", "https://github.com/LeBlach/RustMoment/releases/latest/download/"];
const EVERY: Duration = Duration::from_secs(6 * 3600);

/// Sürümle birlikte yayımlanan `surum.json`
#[derive(Deserialize)]
struct Latest {
    version: String,
    sha256: String,
    size: usize,
}

fn bases() -> Vec<String> {
    // Denemeler yerel sunucu kullanır; geliştirme derlemesi kendini güncellemez
    if cfg!(feature = "uitest") { std::env::var("RUSTMOMENT_UPDATE").map(|u| u.split(' ').map(String::from).collect()).unwrap_or_default() } else { URLS.map(String::from).to_vec() }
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
        _ => return Err(tr!("güvensiz adres", "unsafe address").into()),
    };
    let (host, path) = rest.split_once('/').ok_or(tr!("adres", "address"))?;
    let (host, port) = host.split_once(':').map_or((host, 443), |(h, p)| (h, p.parse().unwrap_or(0)));
    unsafe {
        let ses = handle(WinHttpOpen(&HSTRING::from(format!("RustMoments/{VERSION}")), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0), tr!("ağ", "network"))?;
        let _ = WinHttpSetTimeouts(ses.0, 10_000, 10_000, 30_000, 30_000);
        let con = handle(WinHttpConnect(ses.0, &HSTRING::from(host), port, 0), tr!("bağlantı", "connection"))?;
        // Yönlendirmeler izlenir; WinHTTP https'ten http'ye geçmez
        let req = handle(WinHttpOpenRequest(con.0, w!("GET"), &HSTRING::from(format!("/{path}")), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), if tls { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) }), tr!("istek", "request"))?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).ctx(tr!("sunucuya bağlanılamadı", "could not connect to the server"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).ctx(tr!("yanıt gelmedi", "no response"))?;
        let (mut code, mut sz) = (0u32, 4u32);
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut code as *mut _ as _), &mut sz, std::ptr::null_mut()).ctx(tr!("yanıt", "response"))?;
        if code == 404 {
            return Err(tr!("dosya sunucuda bulunamadı", "the file was not found on the server").into());
        }
        if code != 200 {
            return Err(trf!("sunucu yanıtı {code}", "server response {code}"));
        }
        let mut out = vec![];
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut n = 0;
            WinHttpReadData(req.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n).ctx(tr!("indirme kesildi", "the download was interrupted"))?;
            if n == 0 {
                return Ok(out);
            }
            out.extend_from_slice(&buf[..n as usize]);
            if out.len() > max {
                return Err(tr!("dosya beklenenden büyük", "the file is larger than expected").into());
            }
        }
    }
}

/// Yerinden alınan eski sürümlerin adları. Servis oyun sürerken eski dosyayla çalışmaya devam eder;
/// o sırada bir sürüm daha gelirse ilk ad hâlâ kilitlidir ve sıradaki kullanılır.
fn leftovers(exe: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    (0..20).map(|i| exe.with_extension(if i == 0 { "eski".to_string() } else { format!("eski{i}") }))
}

/// Önceki güncellemelerin artık çalışmayan dosyalarını siler.
pub fn clean(exe: &Path) {
    for f in leftovers(exe) {
        let _ = std::fs::remove_file(f);
    }
}

/// Yeni dosyayı yerine koyar. Çalışan dosya silinemez ama taşınabilir; olmazsa eskisi geri gelir.
fn swap(exe: &Path, data: &[u8]) -> Res<()> {
    let new = exe.with_extension("yeni");
    clean(exe);
    let old = leftovers(exe).find(|f| !f.exists()).ok_or(tr!("eski sürümler silinemedi; bilgisayarı yeniden başlat", "could not remove the old versions; restart your PC"))?;
    std::fs::write(&new, data).ctx(tr!("yeni sürüm yazılamadı", "could not write the new version"))?;
    // Virüs tarayıcısı yeni yazılan dosyayı kısa süre tutabilir
    let r = retry(|| std::fs::rename(exe, &old)).and_then(|_| {
        retry(|| std::fs::rename(&new, exe)).inspect_err(|_| {
            let _ = std::fs::rename(&old, exe);
        })
    });
    if r.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    r.ctx(tr!("yeni sürüm yerine konamadı", "could not install the new version"))?;
    // Çalışan dosya gizlenir; sonraki açılışta silinir
    unsafe {
        let _ = SetFileAttributesW(&HSTRING::from(old.as_path()), FILE_ATTRIBUTE_HIDDEN);
    }
    Ok(())
}

/// Adresleri sırayla dener; ilk yanıt veren geçerlidir.
fn first(bases: &[String], exe: &Path, current: &str) -> Res<Option<String>> {
    let mut r = Ok(None);
    for b in bases {
        r = run(b, exe, current);
        if r.is_ok() {
            break;
        }
    }
    r
}

fn run(base: &str, exe: &Path, current: &str) -> Res<Option<String>> {
    let l: Latest = serde_json::from_slice(&get(&format!("{base}surum.json"), 4096)?).ctx(tr!("sürüm bilgisi okunamadı", "could not read the version information"))?;
    if !newer(&l.version, current) {
        return Ok(None);
    }
    let d = get(&format!("{base}RustMoments.exe"), l.size.min(100 << 20))?;
    if d.len() != l.size || !d.starts_with(b"MZ") || !sha256(&d).eq_ignore_ascii_case(&l.sha256) {
        return Err(tr!("indirilen dosya doğrulanamadı", "the downloaded file could not be verified").into());
    }
    swap(exe, &d)?;
    std::fs::write(note(exe), &l.version).ctx(tr!("sürüm notu", "version note"))?;
    log(&format!("{} indirildi; yeniden başlayınca geçerli olur", l.version));
    Ok(Some(l.version))
}

/// Şimdi denetler. `Some`: yeni sürüm yerine kondu ya da zaten bekliyor.
pub fn check() -> Res<Option<String>> {
    let bases = bases();
    let exe = std::env::current_exe().ctx(tr!("konum", "location"))?;
    unsafe {
        // Servis ve arayüz aynı anda aynı dosyayı değiştirmesin
        let m = CreateMutexW(None, false, w!("Local\\RustMomentGuncelleme")).ctx(tr!("kilit", "lock"))?;
        let got = matches!(WaitForSingleObject(m, 120_000), WAIT_OBJECT_0 | WAIT_ABANDONED);
        let r = if !got { Err(tr!("güncelleme zaten sürüyor", "an update is already in progress").into()) } else { first(&bases, &exe, ready().as_deref().unwrap_or(VERSION)).map(|v| v.or_else(ready)) };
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
        clean(&exe);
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
        // Depo adı değişmemişse eski adres kullanılır
        let gone = "http://127.0.0.1:1/".to_string();
        assert_eq!(first(&[gone.clone(), serve(json("9.0.0", &sha256(&new)), new.clone())], &exe, "9.0.0"), Ok(None));
        assert!(first(&[gone], &exe, "9.0.0").is_err());
        assert_eq!(std::fs::read(exe.with_extension("eski")).unwrap(), b"MZ eski");
        let _ = std::fs::remove_file(note(&exe));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Arka plandaki servis eski sürümle çalışırken üst üste iki güncelleme
    #[test]
    fn updates_while_older_copies_run() {
        use std::os::windows::process::CommandExt;
        let dir = std::env::temp_dir().join(format!("rustmoment-ustuste-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("RustMoment.exe");
        let real = std::fs::read(PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\PING.EXE")).unwrap();
        let start = || std::process::Command::new(&exe).args(["-n", "60", "127.0.0.1"]).stdout(std::process::Stdio::null()).creation_flags(0x0800_0000).spawn().unwrap();
        std::fs::write(&exe, &real).unwrap();
        let mut running = vec![];
        let mut results = vec![];
        for _ in 0..3 {
            running.push(start());
            results.push(swap(&exe, &real));
        }
        let kept = leftovers(&exe).filter(|f| f.exists()).count();
        for c in &mut running {
            let _ = c.kill();
            let _ = c.wait();
        }
        let gone = retry(|| {
            clean(&exe);
            if leftovers(&exe).any(|f| f.exists()) { Err(std::io::ErrorKind::PermissionDenied.into()) } else { Ok(()) }
        });
        let left = std::fs::read(&exe).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(results, vec![Ok(()); 3]);
        assert_eq!(kept, 3);
        assert!(gone.is_ok() && left == real);
    }

    #[test]
    fn refuses_plain_http() {
        assert!(get("http://example.com/a", 10).is_err());
    }
}
