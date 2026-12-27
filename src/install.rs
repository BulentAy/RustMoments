//! Kullanıcı bazlı kurulum ve kaldırma; yönetici izni gerekmez.
use crate::ipc::{self, Cmd};
use crate::util::{cache_dir, wide, Ctx, Res, NAME, OLD_NAME};
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, IDCANCEL, WM_CLOSE};

const EXE: &str = "RustMoments.exe";
const OLD_EXE: &str = "RustMoment.exe";

/// Kurulumun dokunduğu yerler. `RUSTMOMENT_HOME` verilirse hepsi o klasörde kalır (denemeler).
struct Places {
    /// Eski adla kurulmuş kopya yerinde kalır: görev çubuğuna sabitlenen simge o dosyayı gösterir
    exe: PathBuf,
    dir: PathBuf,
    start_menu: PathBuf,
    desktop: PathBuf,
    /// Kayıt adları eski kalır; değişirse güncellenen kurulum listede iki kez görünür
    uninstall_key: HSTRING,
    run_key: HSTRING,
}

fn known(id: &windows::core::GUID) -> Res<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ctx(tr!("klasör bulunamadı", "folder not found"))?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        Ok(s.into())
    }
}

impl Places {
    fn get() -> Res<Self> {
        if let Some(h) = std::env::var_os("RUSTMOMENT_HOME").map(PathBuf::from) {
            let dir = h.join("program");
            let exe = dir.join(if dir.join(OLD_EXE).exists() { OLD_EXE } else { EXE });
            return Ok(Self {
                exe,
                dir,
                start_menu: h.join("baslat"),
                desktop: h.join("masaustu"),
                uninstall_key: r"Software\RustMomentDeneme\Uninstall".into(),
                run_key: r"Software\RustMomentDeneme\Run".into(),
            });
        }
        let programs = known(&FOLDERID_LocalAppData)?.join("Programs");
        let (old, new) = (programs.join(OLD_NAME), programs.join(NAME));
        let (dir, exe) = if old.join(OLD_EXE).exists() { (old, OLD_EXE) } else { (new, EXE) };
        Ok(Self {
            exe: dir.join(exe),
            dir,
            start_menu: known(&FOLDERID_Programs)?,
            desktop: known(&FOLDERID_Desktop)?,
            uninstall_key: r"Software\Microsoft\Windows\CurrentVersion\Uninstall\RustMoment".into(),
            run_key: r"Software\Microsoft\Windows\CurrentVersion\Run".into(),
        })
    }
    fn exe(&self) -> PathBuf {
        self.exe.clone()
    }
    fn links(&self, name: &str) -> [PathBuf; 2] {
        [&self.start_menu, &self.desktop].map(|d| d.join(format!("{name}.lnk")))
    }
    /// Eski adlı kısayolların adını düzeltir; kullanıcının sildiği kısayol geri gelmez.
    fn rename_links(&self) {
        for (old, new) in self.links(OLD_NAME).iter().zip(self.links(NAME)) {
            if old.exists() {
                let _ = if new.exists() { std::fs::remove_file(old) } else { std::fs::rename(old, new) };
            }
        }
    }
}

/// Windows iletişim kutusu; (onaylandı mı, onay kutusu)
fn ask(title: &str, text: &str, yes: &str, no: &str, check: Option<&str>) -> (bool, bool) {
    let (t, c, y, n, k) = (wide(title), wide(text), wide(yes), wide(no), check.map(wide));
    let mut buttons = vec![TASKDIALOG_BUTTON { nButtonID: 100, pszButtonText: PCWSTR(y.as_ptr()) }];
    if !no.is_empty() {
        buttons.push(TASKDIALOG_BUTTON { nButtonID: IDCANCEL.0, pszButtonText: PCWSTR(n.as_ptr()) });
    }
    let mut cfg = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_VERIFICATION_FLAG_CHECKED | TDF_SIZE_TO_CONTENT,
        pszWindowTitle: w!("RustMoments"),
        pszMainInstruction: PCWSTR(t.as_ptr()),
        pszContent: PCWSTR(c.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: 100,
        ..Default::default()
    };
    if let Some(k) = &k {
        cfg.pszVerificationText = PCWSTR(k.as_ptr());
    }
    unsafe {
        if let Ok(m) = windows::Win32::System::LibraryLoader::GetModuleHandleW(None) {
            cfg.hInstance = m.into();
            cfg.Anonymous1.pszMainIcon = PCWSTR(1 as _);
        }
        let (mut b, mut v) = (0, windows::core::BOOL(0));
        let r = TaskDialogIndirect(&cfg, Some(&mut b), None, Some(&mut v));
        (r.is_ok() && b == 100, v.as_bool())
    }
}

fn reg_text(root: HKEY, key: &HSTRING, name: PCWSTR) -> Option<String> {
    let mut b = [0u16; 1024];
    let mut n = std::mem::size_of_val(&b) as u32;
    unsafe { RegGetValueW(root, key, name, RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n)).ok().ok()? };
    Some(crate::util::from_wide(&b))
}

fn windows_build() -> u32 {
    reg_text(HKEY_LOCAL_MACHINE, &r"SOFTWARE\Microsoft\Windows NT\CurrentVersion".into(), w!("CurrentBuildNumber")).and_then(|s| s.parse().ok()).unwrap_or(u32::MAX)
}

/// Açık arayüzü ve kayıt servisini düzgünce kapatır.
fn close_running() {
    let ui = || [ipc::ui_class(), ipc::summary_class()].into_iter().filter_map(|c| unsafe { FindWindowW(&c, None).ok().filter(|h| !h.is_invalid()) }).collect::<Vec<_>>();
    ipc::send(Cmd::Quit);
    // Bir kez: ikinci istek süren dışa aktarmayı iptal ederdi
    for h in ui() {
        let _ = unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
    for _ in 0..60 {
        if ui().is_empty() && ipc::daemon_window().is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Süreç kapanır kapanmaz dosya kilidi kalkmayabilir.
pub(crate) fn retry(mut f: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    for _ in 0..30 {
        if f().is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    f()
}

fn shortcut(link: &Path, exe: &Path) -> Res<()> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ctx(tr!("kısayol", "shortcut"))?;
        l.SetPath(&HSTRING::from(exe)).ctx(tr!("kısayol", "shortcut"))?;
        l.SetWorkingDirectory(&HSTRING::from(exe.parent().unwrap_or(exe))).ctx(tr!("kısayol", "shortcut"))?;
        l.SetDescription(tr!(w!("Oyun klibi kaydet, düzenle, paylaş"), w!("Record, edit and share game clips"))).ctx(tr!("kısayol", "shortcut"))?;
        l.cast::<IPersistFile>().ctx(tr!("kısayol", "shortcut"))?.Save(&HSTRING::from(link), true).ctx(tr!("kısayol", "shortcut"))
    }
}

/// Windows masaüstü ve menü simgelerini hafızasından gösterir; logo değiştiyse yeniden okusun.
/// Yalnız dosyayı bildirmek (SHCNE_UPDATEITEM) yetmiyor.
fn refresh_icons() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

fn install(p: &Places, payload: &[u8], desktop: bool) -> Res<()> {
    close_running();
    std::fs::create_dir_all(&p.dir).ctx(tr!("klasör oluşturulamadı", "could not create the folder"))?;
    // Yarım kalan yazma eski sürümü bozmasın
    let tmp = p.dir.join("RustMoments.yeni");
    std::fs::write(&tmp, payload).ctx(tr!("dosya yazılamadı", "could not write the file"))?;
    if let Err(e) = retry(|| std::fs::rename(&tmp, p.exe())) {
        let _ = std::fs::remove_file(&tmp);
        return Err(trf!("RustMoments hâlâ açık görünüyor; kapatıp yeniden dene ({e})", "RustMoments still seems to be open; close it and try again ({e})"));
    }
    p.rename_links();
    let [start, desk] = p.links(NAME);
    shortcut(&start, &p.exe())?;
    if desktop {
        shortcut(&desk, &p.exe())?;
    }
    refresh_icons();
    let exe = p.exe().display().to_string();
    let text = |n: PCWSTR, v: &str| {
        let v = wide(v);
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &p.uninstall_key, n, REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2).ok().ctx(tr!("kayıt defteri", "registry")) }
    };
    let num = |n: PCWSTR, v: u32| unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &p.uninstall_key, n, REG_DWORD.0, Some(&v as *const _ as _), 4).ok().ctx(tr!("kayıt defteri", "registry")) };
    text(w!("DisplayName"), NAME)?;
    text(w!("DisplayIcon"), &exe)?;
    text(w!("DisplayVersion"), env!("CARGO_PKG_VERSION"))?;
    text(w!("Publisher"), NAME)?;
    text(w!("InstallLocation"), &p.dir.display().to_string())?;
    text(w!("UninstallString"), &format!("\"{exe}\" --uninstall"))?;
    num(w!("EstimatedSize"), (payload.len() / 1024) as u32)?;
    num(w!("NoModify"), 1)?;
    num(w!("NoRepair"), 1)?;
    // Ayardan kapatılmadıysa bilgisayar açılınca başlar; program hiç açılmadan da geçerli olsun
    if crate::config::Config::load().autostart {
        let v = wide(&format!("\"{exe}\" --daemon"));
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &p.run_key, w!("RustMoment"), REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2).ok().ctx(tr!("başlangıç kaydı", "startup entry"))? };
    }
    Ok(())
}

/// Kendini güncelleyen kurulu kopyanın sürümü "Yüklü uygulamalar" listesinde de doğru görünsün, simgeleri yenilensin.
pub fn note_version() {
    let Ok(p) = Places::get() else { return };
    let me = std::env::current_exe().and_then(|m| m.canonicalize()).ok();
    if me.is_none() || me != p.exe().canonicalize().ok() || reg_text(HKEY_CURRENT_USER, &p.uninstall_key, w!("DisplayVersion")).is_none_or(|v| v == crate::update::VERSION) {
        return;
    }
    for (n, v) in [(w!("DisplayVersion"), crate::update::VERSION), (w!("DisplayName"), NAME), (w!("Publisher"), NAME)] {
        let v = wide(v);
        unsafe {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &p.uninstall_key, n, REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2);
        }
    }
    p.rename_links();
    refresh_icons();
}

/// Kurulum programının tamamı. `--sessiz`: soru sormadan kurar.
pub fn setup(payload: &[u8]) -> Res<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    if windows_build() < 19041 {
        return Err(tr!("RustMoments için Windows 10 sürüm 2004 ya da daha yenisi gerekiyor.", "RustMoments needs Windows 10 version 2004 or newer.").into());
    }
    let p = Places::get()?;
    if p.exe().exists() {
        crate::config::Config::load();
    }
    let silent = std::env::args().any(|a| a == "--sessiz");
    let mut desktop = true;
    if !silent {
        let update = p.exe().exists();
        let (ok, d) = ask(
            if update { tr!("RustMoments güncellensin mi?", "Update RustMoments?") } else { tr!("RustMoments kurulsun mu?", "Install RustMoments?") },
            tr!("Oyun kliplerini kaydeder, düzenler ve Discord'da paylaşır.\nYönetici izni gerekmez; ayarların ve kliplerin korunur.", "Records, edits and shares your game clips.\nNo administrator rights needed; your settings and clips are kept."),
            if update { tr!("Güncelle", "Update") } else { tr!("Kur", "Install") },
            tr!("Vazgeç", "Cancel"),
            Some(tr!("Masaüstüne kısayol koy", "Add a desktop shortcut")),
        );
        if !ok {
            return Ok(());
        }
        desktop = d;
    }
    install(&p, payload, desktop)?;
    if !silent && ask(tr!("RustMoments kuruldu", "RustMoments is installed"), tr!("Bilgisayar açılınca arka planda başlar, oyunu kendisi algılar.\nİstemezsen Genel ayarlarından kapatabilirsin.\nKlip kaydetme tuşu: Alt + F10 (Kayıt ayarlarından değiştirebilirsin).", "It starts in the background with Windows and detects games on its own.\nYou can turn this off in the General settings.\nKey to save a clip: Alt + F10 (you can change it in the Recording settings)."), tr!("Şimdi aç", "Open now"), tr!("Kapat", "Close"), None).0 {
        std::process::Command::new(p.exe()).current_dir(&p.dir).spawn().ctx(tr!("açılamadı", "could not open"))?;
    }
    Ok(())
}

/// Windows'un "Yüklü uygulamalar" listesinden çağrılır. Klipler ve ayarlar kalır.
pub fn uninstall() -> Res<()> {
    crate::config::Config::load();
    let p = Places::get()?;
    let me = std::env::current_exe().ctx(tr!("konum", "location"))?;
    // Elle kopyalanmış bir kopya kurulu olanı silmesin
    if !me.canonicalize().ok().zip(p.exe().canonicalize().ok()).is_some_and(|(a, b)| a == b) {
        return Err(tr!("Bu kopya kurulum programıyla kurulmamış; dosyayı silmen yeterli.", "This copy was not installed with the installer; you can simply delete the file.").into());
    }
    let silent = std::env::args().any(|a| a == "--sessiz");
    if !silent && !ask(tr!("RustMoments kaldırılsın mı?", "Uninstall RustMoments?"), tr!("Program ve kısayolları silinir. Kliplerin ve ayarların bilgisayarında kalır.", "The app and its shortcuts are removed. Your clips and settings stay on your PC."), tr!("Kaldır", "Remove"), tr!("Vazgeç", "Cancel"), None).0 {
        return Ok(());
    }
    close_running();
    for l in p.links(NAME).into_iter().chain(p.links(OLD_NAME)) {
        let _ = std::fs::remove_file(l);
    }
    unsafe {
        if reg_text(HKEY_CURRENT_USER, &p.run_key, w!("RustMoment")).is_some_and(|v| v.contains(&*me.to_string_lossy())) {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &p.run_key, w!("RustMoment"));
        }
        let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &p.uninstall_key);
    }
    // Küçük resimler ve tampon; yeniden üretilebilir
    let _ = std::fs::remove_dir_all(cache_dir());
    crate::update::clean(&me);
    // Çalışan dosya silinemez ama taşınabilir
    let _ = std::fs::rename(&me, std::env::temp_dir().join(format!("RustMoments-kaldirildi-{}.exe", std::process::id())));
    let _ = std::env::set_current_dir(std::env::temp_dir());
    // Yalnızca boşsa silinir; kullanıcının koyduğu dosyalara dokunulmaz
    let _ = std::fs::remove_dir(&p.dir);
    if !silent {
        ask(tr!("RustMoments kaldırıldı", "RustMoments was uninstalled"), "", tr!("Tamam", "OK"), "", None);
    }
    Ok(())
}
