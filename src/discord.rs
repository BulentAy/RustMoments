//! Discord paylaşımı: kanal webhook'una yükleme (WinHTTP, akış halinde) ve panoya dosya kopyalama.
use crate::util::{Ctx, Res};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::UI::Shell::DROPFILES;

/// Webhook adresi kanala yazma yetkisi verdiği için yalnızca şifreli saklanır (DPAPI, bu Windows kullanıcısı).
pub fn protect(s: &str) -> Res<String> {
    Ok(crypt(s.as_bytes(), true)?.iter().map(|b| format!("{b:02x}")).collect())
}

pub fn unprotect(hex: &str) -> Res<String> {
    let b: Option<Vec<u8>> = (0..hex.len() / 2).map(|i| hex.get(i * 2..i * 2 + 2).and_then(|h| u8::from_str_radix(h, 16).ok())).collect();
    String::from_utf8(crypt(&b.ok_or(tr!("bozuk webhook kaydı", "damaged webhook entry"))?, false)?).ctx("webhook")
}

fn crypt(d: &[u8], enc: bool) -> Res<Vec<u8>> {
    unsafe {
        let i = CRYPT_INTEGER_BLOB { cbData: d.len() as u32, pbData: d.as_ptr() as *mut u8 };
        let mut o = CRYPT_INTEGER_BLOB::default();
        if enc { CryptProtectData(&i, None, None, None, None, 1, &mut o) } else { CryptUnprotectData(&i, None, None, None, None, 1, &mut o) }.ctx(tr!("şifreleme", "encryption"))?;
        let v = std::slice::from_raw_parts(o.pbData, o.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(o.pbData as _)));
        Ok(v)
    }
}

/// Yalnızca gerçek Discord webhook adreslerini kabul eder; (sunucu, yol) döner.
pub fn parse_webhook(url: &str) -> Res<(String, String)> {
    let bad = || tr!("Geçersiz webhook adresi. https://discord.com/api/webhooks/… biçiminde olmalı", "Invalid webhook address. It should look like https://discord.com/api/webhooks/…").to_string();
    let rest = url.trim().strip_prefix("https://").ok_or_else(bad)?;
    let (host, path) = rest.split_once('/').ok_or_else(bad)?;
    let path = path.split(['?', '#']).next().unwrap_or("");
    let ok_host = ["discord.com", "ptb.discord.com", "canary.discord.com", "discordapp.com"].contains(&host);
    let mut p = path.trim_end_matches('/').split('/');
    let ok = p.next() == Some("api")
        && p.next() == Some("webhooks")
        && p.next().is_some_and(|i| i.len() > 10 && i.bytes().all(|c| c.is_ascii_digit()))
        && p.next().is_some_and(|t| t.len() > 20 && t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'))
        && p.next().is_none();
    if ok_host && ok { Ok((host.into(), format!("/{}", path.trim_end_matches('/')))) } else { Err(bad()) }
}

pub(crate) struct H(pub *mut core::ffi::c_void);
impl Drop for H {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}
pub(crate) fn handle(p: *mut core::ffi::c_void, what: &str) -> Res<H> {
    if p.is_null() { Err(format!("{what}: {}", windows::core::Error::from_thread())) } else { Ok(H(p)) }
}

pub struct Progress {
    /// 0..1000
    pub permille: AtomicU32,
    pub cancel: AtomicBool,
}
impl Default for Progress {
    fn default() -> Self {
        Self { permille: AtomicU32::new(0), cancel: AtomicBool::new(false) }
    }
}
impl Progress {
    pub fn check(&self) -> Res<()> {
        if self.cancel.load(Ordering::Relaxed) { Err(tr!("iptal edildi", "cancelled").into()) } else { Ok(()) }
    }
    pub fn set(&self, f: f64) {
        self.permille.store((f.clamp(0.0, 1.0) * 1000.0) as u32, Ordering::Relaxed);
    }
}

pub fn upload(url: &str, file: &Path, message: &str, pr: &Progress) -> Res<()> {
    let (host, path) = parse_webhook(url)?;
    post(&host, INTERNET_DEFAULT_HTTPS_PORT, true, &format!("{path}?wait=true"), file, message, pr)
}

fn post(host: &str, port: u16, tls: bool, path: &str, file: &Path, message: &str, pr: &Progress) -> Res<()> {
    unsafe {
        let mut f = File::open(file).ctx(tr!("dosya açılamadı", "could not open the file"))?;
        let len = f.metadata().ctx(tr!("dosya", "file"))?.len();
        let name: String = file.file_name().unwrap_or_default().to_string_lossy().chars().filter(|c| !matches!(c, '"' | '\r' | '\n')).collect();
        let bd = format!("----RustMoments{:016x}", crate::util::now_100ns());
        // allowed_mentions boş: mesajdaki @everyone vb. kimseyi etiketlemez
        let json = serde_json::json!({ "content": message.chars().take(2000).collect::<String>(), "allowed_mentions": { "parse": [] } });
        let head = format!(
            "--{bd}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n{json}\r\n--{bd}\r\nContent-Disposition: form-data; name=\"files[0]\"; filename=\"{name}\"\r\nContent-Type: video/mp4\r\n\r\n"
        );
        let tail = format!("\r\n--{bd}--\r\n");
        let total = head.len() as u64 + len + tail.len() as u64;

        let ses = handle(WinHttpOpen(w!("RustMoments/0.1"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0), tr!("ağ", "network"))?;
        let _ = WinHttpSetTimeouts(ses.0, 10_000, 10_000, 60_000, 120_000);
        let con = handle(WinHttpConnect(ses.0, &HSTRING::from(host), port, 0), tr!("bağlantı", "connection"))?;
        let req = handle(
            WinHttpOpenRequest(con.0, w!("POST"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), if tls { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) }),
            tr!("istek", "request"),
        )?;
        let h: Vec<u16> = format!("Content-Type: multipart/form-data; boundary={bd}\r\n").encode_utf16().collect();
        WinHttpSendRequest(req.0, Some(&h), None, 0, total as u32, 0).ctx(tr!("Discord'a bağlanılamadı", "could not connect to Discord"))?;
        let write = |d: &[u8]| -> Res<()> {
            let mut off = 0;
            while off < d.len() {
                let mut n = 0;
                WinHttpWriteData(req.0, Some(d[off..].as_ptr() as _), (d.len() - off) as u32, &mut n).ctx(tr!("yükleme kesildi", "the upload was interrupted"))?;
                off += n as usize;
            }
            Ok(())
        };
        write(head.as_bytes())?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut sent = 0u64;
        loop {
            pr.check()?;
            let n = f.read(&mut buf).ctx(tr!("dosya okunamadı", "could not read the file"))?;
            if n == 0 {
                break;
            }
            write(&buf[..n])?;
            sent += n as u64;
            pr.set(sent as f64 / len.max(1) as f64);
        }
        write(tail.as_bytes())?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).ctx(tr!("Discord yanıt vermedi", "Discord did not respond"))?;
        let (mut code, mut sz) = (0u32, 4u32);
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut code as *mut _ as _), &mut sz, std::ptr::null_mut()).ctx(tr!("yanıt", "response"))?;
        match code {
            200..=299 => Ok(()),
            413 => Err(tr!("Dosya bu sunucunun yükleme sınırını aşıyor. Paylaşırken bir boyut sınırı seçin", "The file is over this server's upload limit. Choose a size limit when sharing").into()),
            401 | 404 => Err(tr!("Webhook bulunamadı; Discord'da silinmiş olabilir", "Webhook not found; it may have been deleted on Discord").into()),
            429 => Err(tr!("Discord hız sınırı: biraz sonra yeniden deneyin", "Discord rate limit: try again in a moment").into()),
            c => Err(trf!("Discord hatası (HTTP {c})", "Discord error (HTTP {c})")),
        }
    }
}

/// Dosyayı panoya koyar: Discord'da Ctrl+V ile doğrudan eklenir.
pub fn copy_file(path: &Path) -> Res<()> {
    // Arayüz denemeleri kullanıcının panosunu değiştirmesin
    #[cfg(feature = "uitest")]
    if std::env::var_os("RUSTMOMENT_BACKGROUND").is_some() {
        crate::util::log(&format!("PANO {}", path.display()));
        return Ok(());
    }
    unsafe {
        let p: Vec<u16> = path.to_string_lossy().replace('/', "\\").encode_utf16().chain([0, 0]).collect();
        let hs = std::mem::size_of::<DROPFILES>();
        let g = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, hs + p.len() * 2).ctx(tr!("pano", "clipboard"))?;
        let m = GlobalLock(g) as *mut u8;
        (m as *mut DROPFILES).write_unaligned(DROPFILES { pFiles: hs as u32, fWide: true.into(), ..Default::default() });
        std::ptr::copy_nonoverlapping(p.as_ptr() as *const u8, m.add(hs), p.len() * 2);
        let _ = GlobalUnlock(g);
        // Başka bir uygulama panoyu anlık tutuyor olabilir
        let mut open = false;
        for _ in 0..10 {
            if OpenClipboard(None).is_ok() {
                open = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !open {
            let _ = GlobalFree(Some(g));
            return Err(tr!("pano başka bir uygulama tarafından kullanılıyor", "the clipboard is in use by another app").into());
        }
        let r = EmptyClipboard().and_then(|_| SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(g.0))));
        let _ = CloseClipboard();
        if r.is_err() {
            let _ = GlobalFree(Some(g));
        }
        r.map(|_| ()).ctx(tr!("pano", "clipboard"))
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    const T: &str = "abcDEF123_-abcDEF123_-abcDEF";

    #[test]
    fn webhook_validation() {
        let u = format!("https://discord.com/api/webhooks/123456789012345678/{T}");
        assert_eq!(parse_webhook(&u).unwrap().0, "discord.com");
        for bad in [
            format!("http://discord.com/api/webhooks/123456789012345678/{T}"),
            format!("https://discord.com.evil.io/api/webhooks/123456789012345678/{T}"),
            format!("https://evil@discord.com/api/webhooks/123456789012345678/{T}"),
            format!("https://discord.com/api/webhooks/abc/{T}"),
            "https://discord.com/channels/1/2".into(),
        ] {
            assert!(parse_webhook(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn secret_roundtrip() {
        let c = protect("gizli çğı").unwrap();
        assert!(!c.contains("gizli"));
        assert_eq!(unprotect(&c).unwrap(), "gizli çğı");
        assert!(unprotect("zz").is_err());
    }

    fn serve(code: &'static str) -> (u16, std::thread::JoinHandle<Vec<u8>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let j = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut d = vec![];
            let mut b = [0u8; 65536];
            loop {
                let n = s.read(&mut b).unwrap();
                d.extend_from_slice(&b[..n]);
                let t = String::from_utf8_lossy(&d[..d.len().min(2000)]).into_owned();
                if let Some(h) = t.find("\r\n\r\n") {
                    let cl: usize = t.lines().find_map(|l| l.strip_prefix("Content-Length: ")).unwrap().trim().parse().unwrap();
                    if d.len() >= h + 4 + cl || n == 0 {
                        break;
                    }
                }
            }
            write!(s, "HTTP/1.1 {code}\r\nContent-Length: 2\r\n\r\n{{}}").unwrap();
            d
        });
        (port, j)
    }

    #[test]
    fn multipart_upload_reaches_server_intact() {
        let p = std::env::temp_dir().join(format!("rm-test-{}.mp4", std::process::id()));
        let body: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(&p, &body).unwrap();
        let (port, j) = serve("200 OK");
        let pr = Progress::default();
        post("127.0.0.1", port, false, "/x?wait=true", &p, "selam @everyone \"ç\"", &pr).unwrap();
        let d = j.join().unwrap();
        assert!(d.windows(body.len()).any(|w| w == body), "dosya bozuldu");
        let t = String::from_utf8_lossy(&d);
        assert!(t.contains("\"parse\":[]") && t.contains("selam @everyone \\\"ç\\\""));
        assert_eq!(pr.permille.load(Ordering::Relaxed), 1000);
        let (port, j) = serve("413 Too Large");
        assert!(post("127.0.0.1", port, false, "/x", &p, "", &pr).unwrap_err().contains("upload limit"));
        j.join().unwrap();
        let _ = std::fs::remove_file(p);
    }
}
