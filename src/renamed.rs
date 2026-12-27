//! RustMoment → RustMoments: eski adlı ayar, önbellek ve klip klasörlerini yeni ada geçirir.
//! Klasörler kopyalanmaz, adı değişir; bir adım yapılamazsa her şey eski yerinde çalışmayı sürdürür.
use crate::ipc;
use crate::util::{roots, Ctx, Res, NAME, OLD_NAME};
use serde_json::Value;
use std::path::{Path, PathBuf};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;

/// Program açılırken, günlük açılmadan önce çağrılır; sorun varsa döner.
pub fn run() -> Option<String> {
    let roots = roots();
    if std::env::var_os("RUSTMOMENT_HOME").is_some() || !roots.iter().any(|r| r.join(OLD_NAME).exists()) {
        return None;
    }
    let mut trouble = None;
    unsafe {
        // Servis ile arayüz aynı anda açılır; taşımayı biri yapar
        let Ok(m) = CreateMutexW(None, false, w!("Local\\RustMomentTasima")) else { return None };
        if matches!(WaitForSingleObject(m, 30_000), WAIT_OBJECT_0 | WAIT_ABANDONED) {
            // Açık duran eski sürüm eski klasörlere yazmayı sürdürür; o zaman sonraki açılışa kalır
            let open = |c| FindWindowW(&c, None).is_ok_and(|h| !h.is_invalid());
            if !open(ipc::daemon_class()) && !open(ipc::ui_class()) && !open(ipc::summary_class()) {
                trouble = move_all(&roots).err();
            }
            let _ = ReleaseMutex(m);
        }
        let _ = CloseHandle(m);
    }
    trouble
}

fn flat(p: &str) -> String {
    p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// `from` klasörünün içindeki bir yolu `to` içine çevirir. Klip kayıtlarının anahtarları küçük harflidir.
fn moved(s: &str, from: &str, to: &str, key: bool) -> Option<String> {
    let (from, to) = if key { (from.to_lowercase(), to.to_lowercase()) } else { (from.to_string(), to.to_string()) };
    let (s, to) = (s.replace('/', "\\"), to.replace('/', "\\"));
    let at = s.char_indices().nth(from.chars().count()).map_or(s.len(), |x| x.0);
    let (head, tail) = s.split_at(at);
    (flat(head) == flat(&from) && (tail.is_empty() || tail.starts_with('\\'))).then(|| to + tail)
}

fn retarget(v: &mut Value, pairs: &[(String, String)]) -> bool {
    let find = |s: &str, key| pairs.iter().find_map(|(a, b)| moved(s, a, b, key));
    match v {
        Value::String(s) => find(s, false).map(|n| *s = n).is_some(),
        Value::Array(a) => a.iter_mut().fold(false, |c, x| retarget(x, pairs) | c),
        Value::Object(o) => {
            let mut change = o.values_mut().fold(false, |c, x| retarget(x, pairs) | c);
            for (old, new) in o.keys().filter_map(|k| Some((k.clone(), find(k, true)?))).collect::<Vec<_>>() {
                if let Some(x) = o.remove(&old) {
                    o.entry(new).or_insert(x);
                    change = true;
                }
            }
            change
        }
        _ => false,
    }
}

fn rewrite(f: &Path, pairs: &[(String, String)]) -> Res<()> {
    let Ok(b) = std::fs::read(f) else { return Ok(()) };
    // Bozuk dosyayı asıl okuyan bildirir
    let Ok(mut v) = serde_json::from_slice::<Value>(&b) else { return Ok(()) };
    if retarget(&mut v, pairs) {
        let tmp = f.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&v).ctx(tr!("ayar", "settings"))?).ctx(tr!("ayar yazılamadı", "could not write the settings"))?;
        std::fs::rename(&tmp, f).ctx(tr!("ayar yazılamadı", "could not write the settings"))?;
    }
    Ok(())
}

fn move_all(roots: &[PathBuf; 3]) -> Res<()> {
    let [cfg, cache, clips] = roots.each_ref().map(|r| (r.join(OLD_NAME), r.join(NAME)));
    // Az önce kapanan eski süreç dosyasını kısa süre daha tutabilir
    let go = |(old, new): &(PathBuf, PathBuf)| {
        let mut r = Ok(());
        for _ in 0..8 {
            if !old.is_dir() || new.exists() {
                return Ok(());
            }
            r = std::fs::rename(old, new);
            if r.is_err() {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        r
    };
    let before = cfg.0.is_dir() && !cfg.1.exists();
    go(&cfg).ctx(tr!("ayar klasörü", "settings folder"))?;
    // Hiç ayar değiştirmemiş eski kullanıcının programı da güncellemeyle dil değiştirmesin
    if before && !cfg.1.join("config.json").exists() {
        let _ = std::fs::write(cfg.1.join("config.json"), r#"{"lang":"tr"}"#);
    }
    // Önbellek yeniden üretilebilir
    let _ = go(&cache);
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let mut pairs = vec![];
    if !cfg.0.exists() {
        pairs.push((text(&cfg.0), text(&cfg.1)));
    }
    // Yalnızca klipler hâlâ varsayılan klasördeyse; kullanıcının seçtiği yere dokunulmaz
    let set = match std::fs::read(cfg.1.join("config.json")) {
        Ok(b) => serde_json::from_slice::<Value>(&b).ctx("config.json")?.get("clips_dir").and_then(|v| v.as_str().map(String::from)),
        Err(_) => None,
    };
    let mut r = Ok(());
    if set.is_none_or(|s| flat(&s) == flat(&text(&clips.0))) {
        r = go(&clips).ctx(tr!("klip klasörü", "clip folder"));
        if !clips.0.exists() && clips.1.is_dir() {
            pairs.push((text(&clips.0), text(&clips.1)));
        }
    }
    // config.json en son: yarıda kalırsa sonraki açılışta kaldığı yerden sürer
    for f in ["clips.json", "aktar.json", "oturum.json", "config.json"] {
        rewrite(&cfg.1.join(f), &pairs)?;
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str, clips_dir: Option<&str>) -> (PathBuf, [PathBuf; 3]) {
        let b = std::env::temp_dir().join(format!("rm-ad-{name}-İ-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&b);
        let r = ["Roaming", "Local", "Videos"].map(|n| b.join(n));
        for x in &r {
            std::fs::create_dir_all(x.join("RustMoment")).unwrap();
        }
        let old = r[2].join("RustMoment");
        std::fs::create_dir_all(old.join("Oyun")).unwrap();
        std::fs::write(old.join("Oyun/a.mp4"), "klip").unwrap();
        let clip = old.join("Oyun\\a.mp4").to_string_lossy().into_owned();
        let pic = r[0].join("RustMoment\\resimler\\x.png").to_string_lossy().into_owned();
        let meta = serde_json::json!({ clip.to_lowercase(): { "fav": true, "covers": [{ "image": pic }] }, "d:\\baska\\rustmomentx\\b.mp4": { "fav": true } });
        std::fs::write(r[0].join("RustMoment/clips.json"), meta.to_string()).unwrap();
        std::fs::write(r[0].join("RustMoment/oturum.json"), serde_json::json!({ "clips": [clip] }).to_string()).unwrap();
        let dir = clips_dir.map_or(old.to_string_lossy().replace('\\', "/"), String::from);
        std::fs::write(r[0].join("RustMoment/config.json"), serde_json::json!({ "clips_dir": dir, "clip_seconds": 45 }).to_string()).unwrap();
        (b, r)
    }
    fn read(f: PathBuf) -> Value {
        serde_json::from_slice(&std::fs::read(f).unwrap()).unwrap()
    }

    #[test]
    fn everything_moves_to_the_new_name() {
        let (b, r) = setup("tam", None);
        move_all(&r).unwrap();
        move_all(&r).unwrap();
        let [cfg, _, clips] = r.each_ref().map(|x| x.join("RustMoments"));
        assert!(r.iter().all(|x| !x.join("RustMoment").exists()));
        let c = read(cfg.join("config.json"));
        assert_eq!((c["clips_dir"].as_str().unwrap(), &c["clip_seconds"]), (&*clips.to_string_lossy(), &Value::from(45)));
        let clip = clips.join("Oyun\\a.mp4");
        assert_eq!(std::fs::read(&clip).unwrap(), b"klip");
        let m = read(cfg.join("clips.json"));
        let e = &m[crate::ui::meta::key(&clip)];
        assert_eq!((&e["fav"], e["covers"][0]["image"].as_str().unwrap()), (&Value::Bool(true), &*cfg.join("resimler\\x.png").to_string_lossy()));
        assert!(m.get("d:\\baska\\rustmomentx\\b.mp4").is_some() && m.as_object().unwrap().len() == 2);
        assert_eq!(read(cfg.join("oturum.json"))["clips"][0].as_str().unwrap(), clip.to_string_lossy());
        std::fs::remove_dir_all(b).unwrap();
    }

    #[test]
    fn old_users_keep_turkish() {
        let (b, r) = setup("dil", None);
        std::fs::remove_file(r[0].join("RustMoment/config.json")).unwrap();
        move_all(&r).unwrap();
        let c: crate::config::Config = serde_json::from_value(read(r[0].join("RustMoments/config.json"))).unwrap();
        assert_eq!((c.lang, c.clip_seconds), (crate::lang::Lang::Tr, 30));
        std::fs::remove_dir_all(b).unwrap();
    }

    #[test]
    fn chosen_folder_stays() {
        let (b, r) = setup("secili", Some("D:\\Kliplerim"));
        move_all(&r).unwrap();
        assert!(r[2].join("RustMoment/Oyun/a.mp4").exists() && !r[2].join("RustMoments").exists());
        assert_eq!(read(r[0].join("RustMoments/config.json"))["clips_dir"], "D:\\Kliplerim");
        std::fs::remove_dir_all(b).unwrap();
    }

    #[test]
    fn busy_clip_folder_keeps_working() {
        let (b, r) = setup("acik", None);
        // İçinde açık dosya olan klasörün adı değişmez
        let f = std::fs::File::open(r[2].join("RustMoment/Oyun/a.mp4")).unwrap();
        assert!(move_all(&r).is_err());
        let old = r[2].join("RustMoment");
        assert_eq!(flat(read(r[0].join("RustMoments/config.json"))["clips_dir"].as_str().unwrap()), flat(&old.to_string_lossy()));
        assert!(read(r[0].join("RustMoments/clips.json")).get(crate::ui::meta::key(&old.join("Oyun\\a.mp4"))).is_some());
        drop(f);
        // Sonraki açılışta tamamlanır
        move_all(&r).unwrap();
        assert!(r[2].join("RustMoments/Oyun/a.mp4").exists());
        std::fs::remove_dir_all(b).unwrap();
    }
}
