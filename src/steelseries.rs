//! SteelSeries Moments kliplerini aktarır. SteelSeries'in dosyaları ve veritabanı yalnızca okunur.
//! Aynı diskteki klipler bağlantıyla (yer kaplamadan) gelir, başka disktekiler kopyalanır.
use crate::discord::Progress;
use crate::ui::meta::{key, Meta};
use crate::util::{cache_dir, config_dir, fmt_size, sanitize, unique_path, Ctx, Res};
use std::collections::{BTreeMap, HashSet};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows::core::HSTRING;
use windows::Win32::Foundation::{FILETIME, HANDLE, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};

// Windows 10 ve sonrasıyla gelen SQLite
#[link(name = "winsqlite3", kind = "raw-dylib")]
extern "system" {
    fn sqlite3_open_v2(file: *const c_char, db: *mut *mut c_void, flags: c_int, vfs: *const c_char) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
    fn sqlite3_prepare_v2(db: *mut c_void, sql: *const c_char, n: c_int, st: *mut *mut c_void, tail: *mut *const c_char) -> c_int;
    fn sqlite3_step(st: *mut c_void) -> c_int;
    fn sqlite3_finalize(st: *mut c_void) -> c_int;
    fn sqlite3_column_text(st: *mut c_void, i: c_int) -> *const c_char;
    fn sqlite3_column_double(st: *mut c_void, i: c_int) -> f64;
}

struct Item {
    src: PathBuf,
    game: String,
    stem: String,
    size: u64,
    meta: Meta,
}

/// Aktarılabilecek klipler
pub struct Found {
    items: Vec<Item>,
    /// Daha önce aktarılmış olanlar
    pub already: usize,
    pub bytes: u64,
    /// Klip klasörü başka diskte: kopyalamak gerekir
    pub copy: bool,
    pub free: u64,
}

impl Found {
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn fits(&self) -> bool {
        // Diskte biraz pay kalsın
        !self.copy || self.bytes + (1 << 30) < self.free
    }
}

fn places() -> (PathBuf, PathBuf) {
    // Denemeler başka klasör gösterebilir
    if let Some(d) = std::env::var_os("RUSTMOMENT_STEELSERIES").map(PathBuf::from).filter(|_| cfg!(feature = "uitest")) {
        return (d.join("database.db"), d);
    }
    let data = std::env::var_os("ProgramData").map_or_else(|| r"C:\ProgramData".into(), PathBuf::from);
    (data.join(r"SteelSeries\GG\apps\moments\db\database.db"), crate::util::videos_dir().join("SteelSeries Moments"))
}

/// Bilgisayarda SteelSeries Moments klibi olabilir mi
pub fn present() -> bool {
    let (db, dir) = places();
    db.is_file() || dir.is_dir()
}

/// Gün sayısı (1970'ten beri)
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let e = y.div_euclid(400);
    let yoe = y - e * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    e * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

/// `2026-12-26T03:48:41+03:00` → unix saniyesi
fn rfc3339(s: &str) -> Option<u64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let t = days(n(0, 4)?, n(5, 7)?, n(8, 10)?) * 86400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?;
    let z = s.get(19..)?.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let off = match z.as_bytes().first()? {
        b'Z' | b'z' => 0,
        c @ (b'+' | b'-') => (z.get(1..3)?.parse::<i64>().ok()? * 3600 + z.get(4..6)?.parse::<i64>().ok()? * 60) * if *c == b'-' { -1 } else { 1 },
        _ => return None,
    };
    u64::try_from(t - off).ok()
}

/// Dosya adındaki `Oyun__2026-12-26__03-48-39[_ek]` parçaları
fn split_name(stem: &str) -> Option<(&str, &str, &str, &str)> {
    let (game, rest) = stem.split_once("__")?;
    let (date, time) = (rest.get(..10)?, rest.get(12..20)?);
    let ok = |s: &str| s.bytes().enumerate().all(|(i, c)| if i == s.len() - 3 || i == s.len() - 6 { c == b'-' } else { c.is_ascii_digit() });
    (rest.get(10..12)? == "__" && ok(date) && ok(time)).then_some((game, date, time, rest.get(20..)?))
}

/// Yerel saat → unix saniyesi
fn local_time(date: &str, time: &str) -> Option<u64> {
    let n = |s: &str, a: usize, b: usize| s.get(a..b)?.parse::<u16>().ok();
    let l = SYSTEMTIME { wYear: n(date, 0, 4)?, wMonth: n(date, 5, 7)?, wDay: n(date, 8, 10)?, wHour: n(time, 0, 2)?, wMinute: n(time, 3, 5)?, wSecond: n(time, 6, 8)?, ..Default::default() };
    let (mut u, mut f) = (SYSTEMTIME::default(), FILETIME::default());
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, &l, &mut u).ok()?;
        SystemTimeToFileTime(&u, &mut f).ok()?;
    }
    ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64).checked_sub(116_444_736_000_000_000).map(|t| t / 10_000_000)
}

struct Row {
    text: [String; 7],
    num: [f64; 3],
}

fn rows(db: &Path) -> Res<Vec<Row>> {
    // Açık olabilecek veritabanına dokunmamak için kopyası okunur
    let tmp = cache_dir().join(format!("moments-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).ctx(tr!("geçici klasör", "temporary folder"))?;
    let copy = tmp.join("database.db");
    let r = (|| {
        std::fs::copy(db, &copy).ctx(tr!("SteelSeries veritabanı okunamadı", "could not read the SteelSeries database"))?;
        let wal = |p: &Path| PathBuf::from(format!("{}-wal", p.display()));
        if wal(db).is_file() {
            std::fs::copy(wal(db), wal(&copy)).ctx(tr!("SteelSeries veritabanı okunamadı", "could not read the SteelSeries database"))?;
        }
        query(&copy)
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    r
}

fn query(db: &Path) -> Res<Vec<Row>> {
    let file = CString::new(db.to_string_lossy().as_bytes()).ctx(tr!("yol", "path"))?;
    let sql = c"select path, name, description, recording_timestamp, last_game_name, audio_tracks_props, tags, clip_start_point, clip_end_point, full_length from moments_clips where is_deleted = 0";
    let mut out = vec![];
    unsafe {
        let (mut h, mut st) = (std::ptr::null_mut(), std::ptr::null_mut());
        // 2: okuma yazma (yalnızca kopyaya)
        let mut ok = sqlite3_open_v2(file.as_ptr(), &mut h, 2, std::ptr::null()) == 0 && sqlite3_prepare_v2(h, sql.as_ptr(), -1, &mut st, std::ptr::null_mut()) == 0;
        while ok {
            match sqlite3_step(st) {
                100 => {
                    let text = std::array::from_fn(|i| {
                        let p = sqlite3_column_text(st, i as c_int);
                        if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
                    });
                    out.push(Row { text, num: std::array::from_fn(|i| sqlite3_column_double(st, 7 + i as c_int)) });
                }
                101 => break,
                _ => ok = false,
            }
        }
        sqlite3_finalize(st);
        sqlite3_close(h);
        if ok { Ok(out) } else { Err(tr!("SteelSeries veritabanı tanınmadı", "the SteelSeries database was not recognized").into()) }
    }
}

fn item(r: &Row) -> Option<Item> {
    let [path, name, desc, at, game, audio, tags] = &r.text;
    let src = PathBuf::from(path);
    let size = std::fs::metadata(&src).ok().filter(|m| m.is_file())?.len();
    let file = src.file_stem()?.to_string_lossy().into_owned();
    let parts = split_name(&file);
    let game = match game.as_str() {
        "moments.desktopModeGameName" => tr!("Masaüstü", "Desktop").into(),
        "" => parts.map_or(tr!("Diğer", "Other").into(), |p| sanitize(&p.0.replace('-', " "))),
        g => sanitize(g),
    };
    let auto = name.strip_prefix("Auto-clip: ");
    // Kullanıcının kendi verdiği ad korunur; hazır adların yerine oyun ve tarih yazılır
    let own = !name.trim().is_empty() && auto.is_none() && !name.contains("Moments");
    let stem = match parts {
        _ if own => sanitize(name),
        Some((_, d, t, more)) => sanitize(&format!("{game} {d} {t}{}", more.replace('_', " "))),
        None => sanitize(&file),
    };
    let [a, b, full] = r.num;
    let gain = serde_json::from_str::<Vec<serde_json::Value>>(audio).unwrap_or_default().iter().filter_map(|t| {
        let n = match t["name"].as_str()? {
            "Game" => "Ses",
            "Chat" => "Sohbet",
            "Mic" => "Mikrofon",
            _ => return None,
        };
        let v = if t["muted"].as_bool() == Some(true) { 0.0 } else { t["volume"].as_f64()? as f32 };
        (v != 1.0).then(|| (n.to_string(), v))
    }).collect();
    let meta = Meta {
        fav: serde_json::from_str::<Vec<serde_json::Value>>(tags).is_ok_and(|v| !v.is_empty()),
        desc: match auto {
            _ if !desc.trim().is_empty() => desc.clone(),
            Some("Multi-kill") => tr!("Çoklu leş", "Multi-kill").into(),
            Some("Kill with low health") => tr!("Az canla leş", "Low health kill").into(),
            Some("Reaction clipping") => tr!("Tepki", "Reaction").into(),
            Some(x) => x.into(),
            None => String::new(),
        },
        time: rfc3339(at).or_else(|| parts.and_then(|p| local_time(p.1, p.2))),
        trim: (b > a && (a > 0.05 || b < full - 0.1)).then_some((a, b)),
        gain,
        ..Default::default()
    };
    Some(Item { src, game, stem, size, meta })
}

/// Veritabanında kaydı olmayan (ör. program yeniden kurulmuş) dosyalar
fn loose(src: PathBuf) -> Option<Item> {
    let file = src.file_stem()?.to_string_lossy().into_owned();
    let row = Row { text: [src.to_string_lossy().into_owned(), String::new(), String::new(), String::new(), if file.starts_with("DESKTOPCAPTURE__") { "moments.desktopModeGameName".into() } else { String::new() }, String::new(), String::new()], num: [0.0; 3] };
    item(&row)
}

fn videos(dir: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")))
}

/// Diskteki dosyanın kimliği; bağlantılarda aynıdır
fn file_id(p: &Path) -> Option<(u32, u64)> {
    let f = std::fs::File::open(p).ok()?;
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut i).ok()? };
    Some((i.dwVolumeSerialNumber, (i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64))
}

fn volume(p: &Path) -> Option<String> {
    let mut b = [0u16; 512];
    unsafe { GetVolumePathNameW(&HSTRING::from(p), &mut b).ok()? };
    Some(crate::util::from_wide(&b).to_lowercase())
}

fn links_work(volume: &str) -> bool {
    let mut flags = 0;
    unsafe { GetVolumeInformationW(&HSTRING::from(volume), None, None, None, Some(&mut flags), None) }.is_ok() && flags & 0x0040_0000 != 0
}

/// Klipleri bulur; hiçbir şeyi değiştirmez.
pub fn find(clips: &Path) -> Res<Found> {
    let (db, dir) = places();
    find_in(&db, &dir, clips)
}

fn find_in(db: &Path, dir: &Path, clips: &Path) -> Res<Found> {
    let rows = if db.is_file() { rows(db) } else { Ok(vec![]) };
    let err = rows.as_ref().err().cloned();
    let rows = rows.unwrap_or_default();
    let mut items: Vec<Item> = rows.iter().filter_map(item).collect();
    let mut seen: HashSet<String> = items.iter().map(|i| key(&i.src)).collect();
    let mut dirs: Vec<PathBuf> = items.iter().filter_map(|i| i.src.parent().map(Path::to_path_buf)).collect();
    dirs.push(dir.into());
    dirs.sort();
    dirs.dedup();
    for f in dirs.iter().flat_map(|d| videos(d)) {
        if seen.insert(key(&f)) {
            items.extend(loose(f));
        }
    }
    if items.is_empty() {
        return Err(err.unwrap_or_else(|| tr!("SteelSeries Moments klibi bulunamadı", "No SteelSeries Moments clips found").into()));
    }
    std::fs::create_dir_all(clips).ctx(tr!("klip klasörü", "clip folder"))?;
    let have: HashSet<_> = videos(clips).chain(std::fs::read_dir(clips).into_iter().flatten().flatten().filter(|e| e.path().is_dir()).flat_map(|e| videos(&e.path()))).filter_map(|p| file_id(&p)).collect();
    let all = items.len();
    items.retain(|i| {
        let copied = std::fs::metadata(clips.join(&i.game).join(format!("{}.mp4", i.stem))).is_ok_and(|m| m.len() == i.size);
        !copied && !file_id(&i.src).is_some_and(|f| have.contains(&f))
    });
    let home = volume(clips);
    let copy = !home.as_deref().is_some_and(links_work) || items.iter().any(|i| volume(&i.src) != home);
    let mut free = 0;
    let _ = unsafe { GetDiskFreeSpaceExW(&HSTRING::from(clips), Some(&mut free), None, None) };
    Ok(Found { already: all - items.len(), bytes: items.iter().map(|i| i.size).sum(), items, copy, free })
}

fn copy_file(src: &Path, dst: &Path, pr: &Progress, done: u64, total: u64) -> Res<()> {
    // Yarım kalan kopya klip gibi görünmesin
    let tmp = dst.with_extension("aktariliyor");
    let r = (|| {
        let (mut a, mut b) = (std::fs::File::open(src).ctx(tr!("klip açılamadı", "could not open the clip"))?, std::fs::File::create(&tmp).ctx(tr!("klip yazılamadı", "could not write the clip"))?);
        let (mut buf, mut n) = (vec![0u8; 1 << 20], 0);
        loop {
            pr.check()?;
            let k = a.read(&mut buf).ctx(tr!("klip okunamadı", "could not read the clip"))?;
            if k == 0 {
                break;
            }
            b.write_all(&buf[..k]).ctx(tr!("klip yazılamadı", "could not write the clip"))?;
            n += k as u64;
            pr.set((done + n) as f64 / total.max(1) as f64);
        }
        drop(b);
        std::fs::rename(&tmp, dst).ctx(tr!("klip yazılamadı", "could not write the clip"))
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Klipleri klasöre getirir. Bilgileri `aktar.json`a yazar; arayüz iş bitince (iptalde de) onu alır.
pub fn import(f: Found, clips: &Path, pr: &Progress) -> Res<String> {
    let (mut meta, mut failed, mut done) = (BTreeMap::new(), 0, 0u64);
    let mut stop = Ok(());
    for i in &f.items {
        stop = pr.check();
        if stop.is_err() {
            break;
        }
        let dir = clips.join(&i.game);
        let r = std::fs::create_dir_all(&dir).ctx(tr!("klasör", "folder")).and_then(|_| {
            let dst = unique_path(&dir, &i.stem, "mp4");
            let r = if f.copy { copy_file(&i.src, &dst, pr, done, f.bytes) } else { std::fs::hard_link(&i.src, &dst).ctx(tr!("bağlantı", "connection")) };
            r.map(|_| dst)
        });
        done += i.size;
        pr.set(done as f64 / f.bytes.max(1) as f64);
        match r {
            Ok(p) => {
                meta.insert(key(&p), i.meta.clone());
            }
            Err(e) => {
                failed += 1;
                crate::util::log(&format!("aktarılamadı: {}: {e}", i.src.display()));
            }
        }
    }
    let n = meta.len();
    std::fs::write(config_dir().join("aktar.json"), serde_json::to_vec(&meta).ctx(tr!("bilgiler", "clip information"))?).ctx(tr!("bilgiler yazılamadı", "could not write the clip information"))?;
    match (stop, failed) {
        (Err(_), _) => Err(trf!("Aktarma durduruldu; {n} klip geldi", "Import stopped; clips imported: {n}")),
        (_, 0) => Ok(trf!("{n} klip aktarıldı ({})", "Clips imported: {n} ({})", fmt_size(done))),
        _ => Err(trf!("{n} klip aktarıldı, {failed} klip aktarılamadı", "Clips imported: {n}, failed: {failed}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_names() {
        assert_eq!(rfc3339("1970-01-02T00:00:00Z"), Some(86400));
        assert_eq!(rfc3339("2025-07-20T00:56:15+03:00"), Some(1752962175));
        assert_eq!(rfc3339("2025-07-19T21:56:15.123Z"), Some(1752962175));
        assert_eq!(rfc3339("2025-07-19T16:26:15-05:30"), Some(1752962175));
        assert_eq!(rfc3339("bozuk"), None);
        assert_eq!(split_name("Hollow-Knight__2026-12-15__18-35-32_montage"), Some(("Hollow-Knight", "2026-12-15", "18-35-32", "_montage")));
        assert_eq!(split_name("2025-07-06 01-13-02"), None);
        assert_eq!(split_name("çğ__ş"), None);
        assert!(local_time("2026-12-26", "03-48-39").is_some());
    }

    fn exec(db: &Path, sql: &str) {
        let (f, mut h) = (CString::new(db.to_string_lossy().as_bytes()).unwrap(), std::ptr::null_mut());
        unsafe {
            assert_eq!(sqlite3_open_v2(f.as_ptr(), &mut h, 6, std::ptr::null()), 0);
            for s in sql.split(';').filter(|s| !s.trim().is_empty()) {
                let (s, mut st) = (CString::new(s).unwrap(), std::ptr::null_mut());
                assert_eq!(sqlite3_prepare_v2(h, s.as_ptr(), -1, &mut st, std::ptr::null_mut()), 0, "{s:?}");
                assert_eq!(sqlite3_step(st), 101);
                sqlite3_finalize(st);
            }
            sqlite3_close(h);
        }
    }

    #[test]
    fn finds_and_links_clips_once() {
        let root = std::env::temp_dir().join(format!("rustmoment-ss-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (src, clips) = (root.join("Moments"), root.join("clips"));
        std::fs::create_dir_all(&src).unwrap();
        for (n, d) in [("VALORANT__2026-12-26__03-48-39.mp4", "bir"), ("DESKTOPCAPTURE__2026-01-02__03-04-05.mp4", "ikiii"), ("PEAK__2026-02-02__03-04-05.mp4", "kayitsiz")] {
            std::fs::write(src.join(n), d).unwrap();
        }
        let db = root.join("database.db");
        let s = src.display();
        exec(&db, &format!("create table moments_clips(path,name,description,recording_timestamp,last_game_name,audio_tracks_props,tags,clip_start_point,clip_end_point,full_length,is_deleted);
            insert into moments_clips values('{s}\\VALORANT__2026-12-26__03-48-39.mp4','Dec 26, 2026 tarihli Moments klibi','','2025-07-20T00:56:15+03:00','VALORANT','[{{\"name\":\"Game\",\"volume\":1.5,\"muted\":false}},{{\"name\":\"Mic\",\"volume\":1,\"muted\":true}}]','[]',10,20,60,0);
            insert into moments_clips values('{s}\\DESKTOPCAPTURE__2026-01-02__03-04-05.mp4','Efsane: an','not','','moments.desktopModeGameName','','[\"yildiz\"]',0,30,30,0);
            insert into moments_clips values('{s}\\yok.mp4','x','','','X','','[]',0,1,1,0)"));
        let f = find_in(&db, &src, &clips).unwrap();
        assert_eq!((f.len(), f.already, f.copy, f.bytes), (3, 0, false, 16));
        let get = |g: &str| f.items.iter().find(|i| i.game == g).unwrap();
        let v = get("VALORANT");
        assert_eq!((v.stem.as_str(), v.meta.trim, v.meta.time), ("VALORANT 2026-12-26 03-48-39", Some((10.0, 20.0)), Some(1752962175)));
        assert_eq!(v.meta.gain, BTreeMap::from([("Ses".to_string(), 1.5), ("Mikrofon".to_string(), 0.0)]));
        let d = get("Desktop");
        assert_eq!((d.stem.as_str(), d.meta.fav, d.meta.desc.as_str(), d.meta.trim), ("Efsane an", true, "not", None));
        assert!(get("PEAK").meta.time.is_some());
        for i in &f.items {
            std::fs::create_dir_all(clips.join(&i.game)).unwrap();
            std::fs::hard_link(&i.src, clips.join(&i.game).join(format!("{}.mp4", i.stem))).unwrap();
        }
        // İçeride adı değişen klip de yeniden gelmez
        std::fs::rename(clips.join(r"PEAK\PEAK 2026-02-02 03-04-05.mp4"), clips.join(r"PEAK\baska.mp4")).unwrap();
        let again = find_in(&db, &src, &clips).unwrap();
        assert_eq!((again.len(), again.already), (0, 3));
        let (to, pr) = (root.join("kopya.mp4"), Progress::default());
        copy_file(&src.join("PEAK__2026-02-02__03-04-05.mp4"), &to, &pr, 0, 8).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"kayitsiz");
        let _ = std::fs::remove_dir_all(&root);
    }
}
