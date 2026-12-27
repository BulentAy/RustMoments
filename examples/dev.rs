//! Geliştirici aracı: motoru arayüzsüz çalıştırır.
//!   dev capture <saniye> [pencere başlığı]   → klip kaydeder, CPU/RAM ölçer
//!   dev fare                                 → SteelSeries faresinin durumunu okur, bir şey yazmaz
use rustmoments::config::{CaptureMode, Codec, Config};
use rustmoments::engine::recorder::{Engine, Target};
use rustmoments::util::*;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

fn cpu() -> i64 {
    unsafe {
        let mut t = [FILETIME::default(); 4];
        let [a, b, c, d] = &mut t;
        GetProcessTimes(GetCurrentProcess(), a, b, c, d).unwrap();
        [c, d].iter().map(|f| (f.dwHighDateTime as i64) << 32 | f.dwLowDateTime as i64).sum()
    }
}

fn mem() -> (usize, usize) {
    unsafe {
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        GetProcessMemoryInfo(GetCurrentProcess(), &mut m as *mut _ as _, std::mem::size_of_val(&m) as u32).unwrap();
        (m.WorkingSetSize >> 20, m.PrivateUsage >> 20)
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(|s| s.as_str()) {
        Some("fare") => {
            for _ in 0..3 {
                let t = std::time::Instant::now();
                println!("{:?} ({} ms)", rustmoments::mouse::info(), t.elapsed().as_millis());
            }
        }
        // 16 kHz tek kanal ham f32 dosyasında duyulanlar: dev duy <dosya>...
        Some("duy") => {
            let ear = rustmoments::engine::hear::Ear::built_in();
            for f in &a[2..] {
                let x: Vec<f32> = std::fs::read(f).unwrap().chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
                let mut x = x;
                x.resize(x.len().max(rustmoments::engine::hear::LEN), 0.0);
                for c in x.windows(rustmoments::engine::hear::LEN).step_by(8000) {
                    let mut v: Vec<(usize, f32)> = ear.classes.iter().copied().zip(ear.listen(c)).collect();
                    v.sort_by(|a, b| b.1.total_cmp(&a.1));
                    println!("{f} {:?}", v.iter().take(5).map(|v| format!("{}:{:.2}", v.0, v.1)).collect::<Vec<_>>());
                }
            }
        }
        // Kliplerin sıralaması (dosyalar yalnızca okunur): dev hafta <gün> <klasör>
        Some("hafta") => {
            use rustmoments::media::{best::*, export::Edit, montage::study, mp4::probe};
            let meta = std::env::var("CLIPS").ok().map(|p| serde_json::from_slice::<std::collections::BTreeMap<String, rustmoments::ui::meta::Meta>>(&std::fs::read(p).unwrap()).unwrap()).unwrap_or_default();
            let since = std::time::SystemTime::now() - Duration::from_secs_f64(a[2].parse::<f64>().unwrap() * 86400.0);
            let v: Vec<_> = rustmoments::ui::library::scan(std::path::Path::new(&a[3])).into_iter().map(|mut c| {
                if let Some(t) = meta.get(&rustmoments::ui::meta::key(&c.path)).and_then(|m| m.time) {
                    c.time = std::time::UNIX_EPOCH + Duration::from_secs(t);
                }
                c
            }).filter(|c| c.time > since && c.dur < 600.0).collect();
            let (mut list, mut known) = (vec![], vec![]);
            for c in &v {
                let i = probe(&c.path).unwrap();
                let mut e = Edit::new(&i);
                let m = meta.get(&rustmoments::ui::meta::key(&c.path)).cloned().unwrap_or_default();
                m.apply(&mut e, i.duration);
                list.push((c.path.clone(), e, i));
                known.push(Known { stem: c.name.clone(), game: c.game.clone(), end: c.time.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64(), dur: c.dur, fav: m.fav, shared: !m.shares.is_empty(), edited: !m.kept().is_empty(), auto: c.auto });
            }
            let (s, c0) = (std::time::Instant::now(), cpu());
            let p = study(list, true, &Default::default());
            println!("{} klip, {:.0} sn görüntü: {:.1} sn sürdü, işlemci {:.1} sn", v.len(), v.iter().map(|c| c.dur).sum::<f64>(), s.elapsed().as_secs_f32(), (cpu() - c0) as f64 / 1e7);
            let l: Vec<_> = known.into_iter().zip(p.iter().map(|p| p.as_ref().map(|p| p.learned.clone()).unwrap_or_default())).collect();
            let r = rank(&l);
            for (i, (k, _)) in l.iter().enumerate().filter(|(i, _)| !r.iter().any(|x| x.0 == *i)) {
                println!("  girmeyen {i}: {} (bitiş {:.0}, {:.0} sn)", k.stem, k.end, k.dur);
            }
            for (i, why) in r {
                let (k, x) = &l[i];
                println!("{:<48} {:.0} {:>4.0} sn güç {:.4} gülme {:.1} bağırma {:.1} {:?} anlar {:?}", k.stem.chars().take(48).collect::<String>(), k.end, k.dur, x.punch, x.react.iter().filter(|r| r.laugh).map(|r| r.power).sum::<f32>(), x.react.iter().filter(|r| !r.laugh).map(|r| r.power).sum::<f32>(), why, p[i].as_ref().map(|p| p.moments.iter().take(3).map(|m| m.0.round()).collect::<Vec<_>>()));
            }
        }
        // Klipteki boş yerler, yarım saniyelik şeritlerle: dev bosluk <klip>...
        Some("bosluk") => {
            for f in &a[2..] {
                let p = std::path::Path::new(f);
                let i = rustmoments::media::mp4::probe(p).unwrap();
                let e = rustmoments::media::export::Edit::new(&i);
                let s = std::time::Instant::now();
                let h = rustmoments::media::gaps::hear(p, &e, &|| Ok(())).unwrap();
                println!("== {} | {:.0} sn, {} ms", p.file_stem().unwrap().to_string_lossy(), i.duration, s.elapsed().as_millis());
                let max = |x: &[f32]| x.iter().fold(-100f32, |a, &b| a.max(b));
                for (t, a) in h[0].iter().zip(&e.audio) {
                    println!("{:>9} {}", a.name, t.level.chunks(50).map(|c| char::from_digit(((max(c) + 65.0) / 6.0).clamp(0.0, 9.0) as u32, 10).unwrap()).collect::<String>());
                    if !t.voice.is_empty() {
                        println!("          {}", t.voice.chunks(50).map(|c| if c.iter().filter(|x| **x > 0.7).count() > 8 { '#' } else { '.' }).collect::<String>());
                    }
                }
                // Hangi sohbet ve mikrofon sesleri atılıyor: en az 0,15 sn süren, -45 dB üstü
                let k = rustmoments::media::gaps::keep(&e.segments, &h, rustmoments::media::gaps::Keep::Talk);
                for (t, a) in h[0].iter().zip(&e.audio).filter(|t| t.0.talk) {
                    let mut i = 0;
                    while i < t.level.len() {
                        let n = t.level[i..].iter().take_while(|l| **l > std::env::var("ESIK").map_or(-45.0, |e| e.parse().unwrap())).count();
                        let mid = (i as f64 + n as f64 / 2.0) / 100.0;
                        if n >= 15 && !k.iter().any(|s| s.0 <= mid && mid <= s.1) {
                            println!("  atılan {} {:.2}-{:.2} en yüksek {:.0} dB, ses {:.2}", a.name, i as f64 / 100.0, (i + n) as f64 / 100.0, max(&t.level[i..i + n]), t.voice[i..i + n].iter().sum::<f32>() / n as f32);
                        }
                        i += n + 1;
                    }
                }
                for (n, w) in [("sessiz", rustmoments::media::gaps::Keep::Sound), ("konuşma", rustmoments::media::gaps::Keep::Talk)] {
                    let k = rustmoments::media::gaps::keep(&e.segments, &h, w);
                    println!("{n:>9} {} {:.0} sn, {} parça", (0..(i.duration * 2.0) as usize).map(|x| if k.iter().any(|s| (s.0..s.1).contains(&(x as f64 / 2.0 + 0.25))) { '=' } else { ' ' }).collect::<String>(), k.iter().map(|s| s.1 - s.0).sum::<f64>(), k.len());
                }
            }
        }
        // Oyun içi bildirimin kayma ve solma eğrisi (RUSTMOMENT_BACKGROUND=1 ile ekran dışında)
        Some("bildirim") => unsafe {
            let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap();
            let t = rustmoments::daemon::toast::Toast::new(inst.into());
            t.show("Klip alındı", "deneme", false);
            let h = FindWindowW(windows::core::w!("RustMomentToast"), PCWSTR::null()).unwrap();
            let mut aff = 0;
            let _ = GetWindowDisplayAffinity(h, &mut aff);
            println!("yakalamadan hariç: {}", aff == WDA_EXCLUDEFROMCAPTURE.0);
            let (t0, mut last, mut frames) = (std::time::Instant::now(), 0, 0);
            while t0.elapsed().as_millis() < 3300 {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    frames += (m.message == WM_TIMER) as u32;
                    DispatchMessageW(&m);
                }
                let ms = t0.elapsed().as_millis();
                if ms / 50 != last && !(300..2550).contains(&ms) {
                    last = ms / 50;
                    let (mut r, mut al) = (RECT::default(), 0);
                    let _ = GetWindowRect(h, &mut r);
                    let _ = GetLayeredWindowAttributes(h, None, Some(&mut al), None);
                    println!("{ms} ms: x {} saydamlık {al} görünür {}", r.left, IsWindowVisible(h).as_bool());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            println!("zamanlayıcı {frames} kez çalıştı");
        },
        // Deneme klasöründeki arayüze örnek durum gönderir: durum <kayit|hazir>
        Some("durum") => {
            use rustmoments::ipc::{Shared, State, Status};
            assert!(std::env::var_os("RUSTMOMENT_HOME").is_some(), "yalnızca deneme klasöründe");
            let rec = a[2] == "kayit";
            let s = Shared::open().unwrap();
            s.write(&Status { state: if rec { State::Recording } else { State::Buffering }, game: "Minecraft".into(), width: 1920, height: 1080, fps: 60.0, buffer_secs: 30, record_secs: 75, ..Default::default() });
            std::thread::sleep(Duration::from_secs(12));
        }
        Some("capture") => {
            let secs: u64 = a[2].parse().unwrap();
            let opt = |k: &str| a.iter().position(|x| x == k).and_then(|i| a.get(i + 1)).cloned();
            let mut cfg = Config { clip_seconds: 10, ..Default::default() };
            if a.iter().any(|x| x == "hevc") {
                cfg.codec = Codec::Hevc;
            }
            cfg.mic.enabled = !a.iter().any(|x| x == "nomic");
            cfg.game_device = opt("ses").unwrap_or_default();
            cfg.chat_device = opt("sohbet").unwrap_or_default();
            cfg.ring_in_ram = a.iter().any(|x| x == "ram");
            cfg.chat_audio = !a.iter().any(|x| x == "nochat");
            let t = unsafe {
                match opt("win") {
                    // Ekran + yalnızca bu sürecin sesi
                    None if opt("pid").is_some() => Target { hwnd: 0, monitor: MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY).0 as isize, pid: opt("pid").unwrap().parse().unwrap(), name: "Deneme".into() },
                    Some(w) => {
                        let h = FindWindowW(PCWSTR::null(), &HSTRING::from(w.as_str())).expect("pencere yok");
                        let mut pid = 0;
                        GetWindowThreadProcessId(h, Some(&mut pid));
                        Target { hwnd: h.0 as isize, monitor: MonitorFromWindow(h, MONITOR_DEFAULTTOPRIMARY).0 as isize, pid, name: w }
                    }
                    None => {
                        cfg.mode = CaptureMode::Desktop;
                        Target { hwnd: 0, monitor: MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY).0 as isize, pid: 0, name: "Masaüstü".into() }
                    }
                }
            };
            println!("başlangıç RAM {:?} MB (çalışma kümesi, özel)", mem());
            let mut e = Engine::start(t, &cfg).unwrap();
            std::thread::sleep(Duration::from_secs(2));
            if a.iter().any(|x| x == "rec") {
                e.start_record().unwrap();
            }
            let (c0, t0) = (cpu(), now_100ns());
            std::thread::sleep(Duration::from_secs(secs));
            let pct = (cpu() - c0) as f64 / (now_100ns() - t0) as f64 * 100.0;
            println!("CPU tek çekirdek %{pct:.2}, toplam %{:.3} | RAM {:?} MB", pct / std::thread::available_parallelism().unwrap().get() as f64, mem());
            println!("fps {} atlanan {} tampon {:.1}s | {} | hata: {:?}", e.stats.fps_x10.load(Relaxed) as f32 / 10.0, e.stats.dropped.load(Relaxed), e.buffered(), e.stats.encoder.lock().unwrap(), e.stats.error.lock().unwrap());
            if let Some(r) = e.stop_record() {
                println!("KAYIT {r:?}");
            }
            let (tx, rx) = std::sync::mpsc::channel();
            e.save_clip(cfg.clip_seconds, false, move |r| tx.send(r).unwrap());
            println!("KLIP {:?}", rx.recv().unwrap());
        }
        Some("hoparlorler") => {
            unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
            rustmoments::engine::audio::list_speakers().iter().for_each(|d| println!("{}|{}", d.id, d.name));
        }
        // Duyulmayacak kadar kısık bir tonu seçilen hoparlöre çalar: ton <aygıt> <Hz> <saniye>
        Some("ton") => {
            unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
            let (hz, secs): (f32, f32) = (a[3].parse().unwrap(), a[4].parse().unwrap());
            let r = rustmoments::engine::render::Renderer::open_on(Some(&a[2]), 200).unwrap();
            r.start().unwrap();
            let amp: f32 = a.get(5).map_or(0.0008, |x| x.parse().unwrap());
            let (mut n, total) = (0usize, (secs * 48000.0) as usize);
            while n < total {
                let k = r.space().unwrap();
                let d: Vec<f32> = (n..n + k).flat_map(|i| [amp * (i as f32 % 48000.0 * hz / 48000.0 * std::f32::consts::TAU).sin(); 2]).collect();
                r.write(&d).unwrap();
                n += k;
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        // Süreç sesinin paket zamanlaması: akis <pid> <saniye>
        Some("akis") => {
            use rustmoments::engine::audio::{Src, Stream};
            unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
            let mut st = Stream::open(&Src::Include(a[2].parse().unwrap())).unwrap();
            let t0 = now_100ns();
            let (mut end, mut max_late, mut max_gap, mut min_gap, mut line) = (0i64, i64::MIN, i64::MIN, i64::MAX, 0);
            let mut late = vec![];
            while now_100ns() - t0 < a[3].parse::<i64>().unwrap() * 10_000_000 {
                std::thread::sleep(Duration::from_millis(a.get(4).map_or(10, |x| x.parse().unwrap())));
                st.read(&mut |d, ch, t| {
                    let (now, n) = (now_100ns(), (d.len() / ch) as i64);
                    let e = t + n * 10_000_000 / 48000;
                    let l = (now - t) / 10_000;
                    late.push(l);
                    let gap = if end == 0 { 0 } else { (t - end) / 1000 };
                    max_late = max_late.max(l);
                    max_gap = max_gap.max(gap);
                    min_gap = min_gap.min(gap);
                    if line < 40 {
                        println!("varış {:>6.1} ms | başlangıç {:>6.1} | {n} örnek | gecikme {l} ms | boşluk {:.1} ms | dolu {}", (now - t0) as f64 / 1e4, (t - t0) as f64 / 1e4, gap as f64 / 10.0, d.iter().any(|x| *x != 0.0));
                        line += 1;
                    }
                    end = e;
                }).unwrap();
            }
            late.sort();
            println!("paket {} | gecikme ortanca {} ms, en çok {max_late} ms | boşluk {:.1}..{:.1} ms", late.len(), late[late.len() / 2], min_gap as f64 / 10.0, max_gap as f64 / 10.0);
        }
        // Kodlayıcı kalitesi karşılaştırması: kodla <girdi> <çıktı> <Mbps> [hevc]
        Some("kodla") => {
            use rustmoments::media::{export::*, mp4::probe};
            unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
            let src = std::path::Path::new(&a[2]);
            let o = Opts { height: 0, fps: 0, bitrate: a[4].parse::<u32>().unwrap() * 1_000_000, codec: if a.len() > 5 { Codec::Hevc } else { Codec::H264 }, limit: None, stems: false };
            println!("{:?}", export(src, std::path::Path::new(&a[3]), &Edit::new(&probe(src).unwrap()), &o, &Default::default()));
        }
        Some("export") => {
            use rustmoments::media::{export::*, mp4::probe};
            unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
            let (src, dir) = (std::path::Path::new(&a[2]), std::path::Path::new(&a[3]));
            let i = probe(src).unwrap();
            println!("{i:?}");
            let base = Opts { height: 0, fps: 0, bitrate: 20_000_000, codec: Codec::H264, limit: None, stems: false };
            let mut e = Edit::new(&i);
            e.segments = vec![(2.0, 5.0), (8.0, 10.0)];
            let txt = |t: &str, y: f32, boxed: bool, s: f64, en: f64| TextItem { text: t.into(), font: 0, x: 0.5, y, size: 0.1, color: [255, 255, 255], outline: !boxed, boxed, caps: false, start: s, end: en };
            e.texts = vec![txt("ŞĞİ Efsane Vuruş 🔥", 0.2, false, 0.0, 99.0), txt("kutulu", 0.8, true, 2.0, 3.0)];
            let mut v = Edit::new(&i);
            v.aspect = Aspect::Vertical;
            for (n, e, o) in [("kes", &e, base), ("dikey", &v, Opts { height: 1080, ..base }), ("discord", &Edit::new(&i), Opts { limit: Some(10 << 20), ..base }), ("mini", &Edit::new(&i), Opts { limit: Some(2 << 20), ..base })] {
                let t = std::time::Instant::now();
                let p = dir.join(format!("{n}.mp4"));
                let r = export(src, &p, e, &o, &Default::default());
                println!("{n}: {r:?} {:.2}s {:.2} MB {:?}", t.elapsed().as_secs_f32(), std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0) as f64 / 1048576.0, probe(&p).map(|i| (i.duration, i.width, i.height, i.fps)));
            }
        }
        // Tepki algılayıcıyı eldeki kliplerin ayrı kanallarıyla dener: tepki <klasör> [en çok klip] [bitrim]
        Some("tepki") => {
            use rustmoments::engine::react::React;
            use rustmoments::media::decode::AudioReader;
            let clips = rustmoments::ui::library::scan(std::path::Path::new(&a[2]));
            let max = a.get(3).and_then(|x| x.parse().ok()).unwrap_or(100usize);
            let mut v: Vec<_> = clips.into_iter().filter(|c| (15.0..400.0).contains(&c.dur)).skip(a.get(5).and_then(|x| x.parse().ok()).unwrap_or(0)).step_by(a.get(6).and_then(|x| x.parse().ok()).unwrap_or(1)).filter_map(|c| {
                let i = rustmoments::media::mp4::probe(&c.path).ok()?;
                let n = |k: &str| i.audio.iter().position(|x| x == k);
                Some((n("Mikrofon"), n("Sohbet"), c))
            }).filter(|x| x.0.is_some() || x.1.is_some()).take(max).collect();
            // Eskiden yeniye, tek bir uzun oturum gibi
            v.reverse();
            let mut r: Vec<React> = (0..3).map(|_| React::new()).collect();
            let (mut t, mut total) = (0i64, 0.0);
            let mut n = [0usize; 3];
            // Klibin sonuna kalan süreye göre dağılım (10 sn'lik dilimler)
            let mut hist = [[0usize; 12]; 3];
            let mut span = [0.0f64; 12];
            let mut work = std::time::Duration::ZERO;
            let mut on = [None; 3];
            for (m, c, clip) in &v {
                let mut rd: Vec<_> = [m, c].iter().map(|k| k.and_then(|k| AudioReader::open(&clip.path, k).ok())).collect();
                let mut line = String::new();
                for f in 0..(clip.dur * 48000.0 / 1024.0) as i64 {
                    let mut b = [[0f32; 2048]; 2];
                    for (rd, b) in rd.iter_mut().zip(&mut b) {
                        if let Some(x) = rd {
                            let _ = x.mix(f * 1024, b, 1.0);
                        }
                    }
                    let mono: Vec<f32> = b[0].chunks_exact(2).map(|x| x[0]).collect();
                    let left = clip.dur - f as f64 * 1024.0 / 48000.0;
                    let k = ((left / 10.0) as usize).min(11);
                    span[k] += 1024.0 / 48000.0;
                    let w = std::time::Instant::now();
                    for (s, r) in r.iter_mut().enumerate() {
                        r.mic(&mono);
                        r.chat(&b[1]);
                        let e = r.step(t, 1024.0 / 48000.0, s).map(|x| x.0);
                        if e.is_some() && e != on[s] {
                            n[s] += 1;
                            hist[s][k] += 1;
                            line += &format!(" {}@-{left:.0}", ["az", "orta", "çok"][s]);
                        }
                        on[s] = e;
                    }
                    work += w.elapsed();
                    t += 213_333;
                }
                total += clip.dur;
                if a.get(4).is_some() {
                    println!("{:<44}{:4.0}s {line}", clip.name.chars().take(42).collect::<String>(), clip.dur);
                }
            }
            println!("{} klip, {:.0} dk; tepki az/orta/çok: {n:?}; saatte {:?}", v.len(), total / 60.0, n.map(|x| (x as f64 / total * 3600.0).round()));
            for (s, h) in hist.iter().enumerate() {
                println!("  sona kalan 10'ar sn, dakikada ({}): {}", ["az", "orta", "çok"][s], h.iter().zip(&span).take(6).map(|(n, s)| format!("{:.2}", *n as f64 / s.max(1.0) * 60.0)).collect::<Vec<_>>().join(" "));
            }
            println!("  işlem süresi: gerçek zamanın %{:.4}'i (üçü birden)", work.as_secs_f64() / total * 100.0);
        }
        // Bir ses kanalını 16 kHz mono ham f32 olarak yazar: ham <klip> <kanal adı> <çıktı>
        Some("ham") => {
            let p = std::path::Path::new(&a[2]);
            let i = rustmoments::media::mp4::probe(p).unwrap();
            let k = i.audio.iter().position(|x| *x == a[3]).expect("kanal yok");
            let mut r = rustmoments::media::decode::AudioReader::open(p, k).unwrap();
            let n = (i.duration * 48000.0) as usize / 960;
            let mut out = vec![];
            for f in 0..n {
                let mut b = [0f32; 1920];
                let _ = r.mix(f as i64 * 960, &mut b, 1.0);
                out.extend(b.chunks_exact(6).flat_map(|x| ((x[0] + x[2] + x[4]) / 3.0).to_le_bytes()));
            }
            std::fs::write(&a[4], out).unwrap();
        }
        // Ses tanımayı ham 16 kHz f32 dosyada dener: duy <model.bin> <adlar.csv> <ham>…
        Some("duy") => {
            let ear = rustmoments::engine::hear::Ear::new(Box::leak(std::fs::read(&a[2]).unwrap().into_boxed_slice()));
            let names: Vec<String> = std::fs::read_to_string(&a[3]).unwrap().lines().skip(1).map(|l| l.splitn(3, ',').nth(2).unwrap().trim_matches('"').to_string()).collect();
            for p in &a[4..] {
                let x: Vec<f32> = std::fs::read(p).unwrap().chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
                println!("== {p}");
                let (t, mut n) = (std::time::Instant::now(), 0);
                for (i, w) in x.windows(rustmoments::engine::hear::LEN).step_by(16000).enumerate() {
                    let r = ear.listen(w);
                    n += 1;
                    let mut o: Vec<_> = r.iter().zip(&ear.classes).collect();
                    o.sort_by(|a, b| b.0.total_cmp(a.0));
                    let db = 10.0 * (w.iter().map(|x| x * x).sum::<f32>() / w.len() as f32 + 1e-12).log10();
                    println!("{i:3}s {db:4.0}dB {}", o.iter().take(5).map(|(p, c)| format!("{} {p:.2}", names[**c])).collect::<Vec<_>>().join(", "));
                }
                println!("bir bakış {:.1} ms", t.elapsed().as_secs_f64() * 1e3 / n as f64);
            }
        }
        // Kliplerin sohbet ve mikrofonunda duyulanları satır satır döker: dok <model.bin> <klasör> <atla> <adet> <saniye sınırı>
        Some("dok") => {
            use rustmoments::engine::hear::{Ear, LEN};
            let ear = Ear::new(Box::leak(std::fs::read(&a[2]).unwrap().into_boxed_slice()));
            let n = |i: usize| a[i].parse::<usize>().unwrap();
            let t0 = std::time::Instant::now();
            let clips = rustmoments::ui::library::scan(std::path::Path::new(&a[3]));
            for c in clips.iter().filter(|c| (20.0..130.0).contains(&c.dur) && !c.auto).skip(n(4)).step_by(n(5)) {
                if t0.elapsed().as_secs() > n(6) as u64 {
                    break;
                }
                let Ok(i) = rustmoments::media::mp4::probe(&c.path) else { continue };
                for ch in ["Mikrofon", "Sohbet"] {
                    let Some(k) = i.audio.iter().position(|x| x == ch) else { continue };
                    let Ok(mut r) = rustmoments::media::decode::AudioReader::open(&c.path, k) else { continue };
                    let mut x = vec![];
                    for f in 0..(c.dur * 50.0) as i64 {
                        let mut b = [0f32; 1920];
                        let _ = r.mix(f * 960, &mut b, 1.0);
                        x.extend(b.chunks_exact(6).map(|x| (x[0] + x[2] + x[4]) / 3.0));
                    }
                    for (j, w) in x.windows(LEN).step_by(8000).enumerate() {
                        let db = 10.0 * (w.iter().map(|x| x * x).sum::<f32>() / w.len() as f32 + 1e-12).log10();
                        if db < -50.0 {
                            continue;
                        }
                        let r = ear.listen(w);
                        let m = |v: &[usize]| v.iter().map(|k| r[*k]).fold(0.0, f32::max);
                        println!("{}\t{ch}\t{:.1}\t{:.1}\t{db:.0}\t{:.3}\t{:.3}\t{:.3}\t{:.3}\t{:.3}\t{:.3}", c.name, c.dur, j as f64 / 2.0 + 1.0, m(&[13, 15, 16, 17, 18]), m(&[6, 7, 8, 9]), m(&[11]), m(&[35, 396]), m(&[0]), m(&[61, 65, 10]));
                    }
                }
            }
        }
        // Modelin bir bakışının süresi: geniş ve eski komutlarla
        Some("hiz") => {
            let ear = rustmoments::engine::hear::Ear::built_in();
            let x: Vec<f32> = (0..rustmoments::engine::hear::LEN).map(|i| (i as f32 * 0.3).sin() * (i as f32 / 700.0).sin() * 0.2).collect();
            let mut t = [vec![], vec![]];
            for i in 0..400 {
                let s = std::time::Instant::now();
                std::hint::black_box(if i % 2 == 0 { ear.run(&x, true) } else { ear.run(&x, false) });
                t[i % 2].push(s.elapsed().as_secs_f64() * 1e3);
            }
            for (n, t) in ["geniş", "eski"].iter().zip(&mut t) {
                t.sort_by(f64::total_cmp);
                println!("{n}: en iyi {:.2} ms, ortanca {:.2} ms", t[0], t[100]);
            }
        }
        // Kodlayıcı yükü: gerçek kareleri GPU'da tutup saatinde besler: yuk <klip> <başlangıç sn> <kare> <çıktı|-> <Mbps> [hevc]
        Some("yuk") => unsafe {
            use rustmoments::engine::{encoder::*, gpu::Gpu};
            use rustmoments::media::decode::VideoReader;
            use windows::Win32::Graphics::Direct3D11::*;
            use windows::Win32::Graphics::Dxgi::Common::*;
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            let gpu = Gpu::new(rustmoments::engine::gpu::adapter_for_monitor(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY))).unwrap();
            let p = std::path::Path::new(&a[2]);
            let i = rustmoments::media::mp4::probe(p).unwrap();
            let n: usize = a[4].parse().unwrap();
            let bx = D3D11_BOX { left: 0, top: 0, front: 0, right: i.width & !1, bottom: i.height & !1, back: 1 };
            let mut pool = vec![];
            {
                let mut r = VideoReader::open(&gpu, p).unwrap();
                r.seek(a[3].parse().unwrap()).unwrap();
                while let (true, Some(f)) = (pool.len() < n, r.next().unwrap()) {
                    let d = D3D11_TEXTURE2D_DESC { Width: bx.right, Height: bx.bottom, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_NV12, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32, ..Default::default() };
                    let mut t = None;
                    gpu.dev.CreateTexture2D(&d, None, Some(&mut t)).unwrap();
                    let t = t.unwrap();
                    gpu.ctx.CopySubresourceRegion(&t, 0, 0, 0, 0, &f.tex, f.sub, Some(&bx));
                    pool.push(t);
                }
            }
            let mut enc = VideoEncoder::new(&gpu, &EncoderCfg { codec: if a.len() > 7 { Codec::Hevc } else { Codec::H264 }, width: bx.right, height: bx.bottom, fps: 60, bitrate: a[6].parse::<u32>().unwrap() * 1_000_000, offline: false }).unwrap();
            let mut out = vec![];
            let mut push = |p: Packet, params: &[Vec<u8>]| {
                if p.key {
                    for x in params { out.extend([0, 0, 0, 1]); out.extend(x); }
                }
                let mut d = &p.data[..];
                while d.len() > 4 {
                    let l = u32::from_be_bytes(d[..4].try_into().unwrap()) as usize;
                    out.extend([0, 0, 0, 1]);
                    out.extend(&d[4..4 + l]);
                    d = &d[4 + l..];
                }
            };
            let mut lat = vec![];
            let t0 = std::time::Instant::now();
            println!("HAZIR {} kare {}x{}", pool.len(), bx.right, bx.bottom);
            for (k, t) in pool.iter().enumerate() {
                let due = Duration::from_secs_f64(k as f64 / 60.0);
                std::thread::sleep(due.saturating_sub(t0.elapsed()));
                let s = std::time::Instant::now();
                enc.wait_ready(&mut push).unwrap();
                let (s2, tex, sub) = enc.frame().expect("kare yok");
                gpu.ctx.CopySubresourceRegion(&tex, sub, 0, 0, 0, t, 0, None);
                enc.submit(&s2, k as i64 * 10_000_000 / 60, 10_000_000 / 60).unwrap();
                lat.push(s.elapsed().as_secs_f64() * 1e3);
            }
            enc.finish(&mut push).unwrap();
            lat.sort_by(f64::total_cmp);
            println!("BITTI {:.2}s bekleme en çok {:.1} ms, boyut {} KB", t0.elapsed().as_secs_f64(), lat.last().unwrap(), out.len() / 1024);
            if a[5] != "-" { std::fs::write(&a[5], &out).unwrap(); }
        },
        // Kartı dolduran sahte oyun; saniyedeki kare sayısını yazar: agir <saniye> <kopya/kare> [dur]
        Some("agir") => {
            use windows::Win32::Graphics::Direct3D11::*;
            use windows::Win32::Graphics::Dxgi::{Common::*, *};
            use winit::{application::ApplicationHandler, event::WindowEvent, event_loop::*, raw_window_handle::*, window::*};
            struct W(Option<Window>);
            impl ApplicationHandler for W {
                fn resumed(&mut self, l: &ActiveEventLoop) {
                    let at = Window::default_attributes().with_title("RM Yuk").with_decorations(false).with_active(false).with_inner_size(winit::dpi::PhysicalSize::new(1920, 1080)).with_position(winit::dpi::PhysicalPosition::new(-9000, -9000));
                    self.0 = Some(l.create_window(at).unwrap());
                }
                fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
            }
            let mut l = EventLoop::new().unwrap();
            let mut w = W(None);
            use winit::platform::pump_events::EventLoopExtPumpEvents;
            while w.0.is_none() {
                l.pump_app_events(Some(Duration::from_millis(10)), &mut w);
            }
            let RawWindowHandle::Win32(h) = w.0.as_ref().unwrap().window_handle().unwrap().as_raw() else { panic!() };
            unsafe {
                let gpu = rustmoments::engine::gpu::Gpu::new(rustmoments::engine::gpu::adapter_for_monitor(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY))).unwrap();
                let fac: IDXGIFactory2 = CreateDXGIFactory1().unwrap();
                let d = DXGI_SWAP_CHAIN_DESC1 { Width: 1920, Height: 1080, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT, BufferCount: 3, SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD, Flags: DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32, ..Default::default() };
                let sc = fac.CreateSwapChainForHwnd(&gpu.dev, windows::Win32::Foundation::HWND(h.hwnd.get() as _), &d, None, None).unwrap();
                let td = D3D11_TEXTURE2D_DESC { Width: 3840, Height: 2160, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_R16G16B16A16_FLOAT, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32, ..Default::default() };
                let (mut x, mut y) = (None, None);
                gpu.dev.CreateTexture2D(&td, None, Some(&mut x)).unwrap();
                gpu.dev.CreateTexture2D(&td, None, Some(&mut y)).unwrap();
                let (x, y) = (x.unwrap(), y.unwrap());
                let copies: usize = a[3].parse().unwrap();
                let (t0, mut mark, mut n, mut k) = (std::time::Instant::now(), std::time::Instant::now(), 0, 0u32);
                while t0.elapsed().as_secs() < a[2].parse().unwrap() {
                    l.pump_app_events(Some(Duration::ZERO), &mut w);
                    // Dördüncü değer verilirse: 8-14. saniyeler arasında görüntü donar
                    if a.len() > 4 {
                        std::thread::sleep(Duration::from_millis(4));
                        if (8.0..14.0).contains(&t0.elapsed().as_secs_f64()) {
                            continue;
                        }
                    }
                    for _ in 0..copies / 2 {
                        gpu.ctx.CopyResource(&x, &y);
                        gpu.ctx.CopyResource(&y, &x);
                    }
                    let b: ID3D11Texture2D = sc.GetBuffer(0).unwrap();
                    let mut v = None;
                    gpu.dev.CreateRenderTargetView(&b, None, Some(&mut v)).unwrap();
                    k += 1;
                    gpu.ctx.ClearRenderTargetView(v.as_ref().unwrap(), &[(k % 97) as f32 / 97.0, 0.4, 0.3, 1.0]);
                    let _ = sc.Present(0, DXGI_PRESENT_ALLOW_TEARING);
                    n += 1;
                    let e = mark.elapsed().as_secs_f64();
                    if e >= 1.0 {
                        println!("{:.0} {:.1}", t0.elapsed().as_secs_f64(), n as f64 / e);
                        (mark, n) = (std::time::Instant::now(), 0);
                    }
                }
            }
        }
        // Pano denemesi: kullanıcının panosuna dokunmamak için ayrı pencere istasyonunda
        Some("clip") => unsafe {
            use windows::Win32::System::{DataExchange::*, StationsAndDesktops::*};
            use windows::Win32::UI::Shell::*;
            let ws = CreateWindowStationW(PCWSTR::null(), 0, 0x37F, None).unwrap();
            SetProcessWindowStation(ws).unwrap();
            rustmoments::discord::copy_file(std::path::Path::new(&a[2])).unwrap();
            OpenClipboard(None).unwrap();
            let h = GetClipboardData(15).unwrap();
            let mut b = [0u16; 600];
            let n = DragQueryFileW(HDROP(h.0), 0, Some(&mut b));
            println!("PANO {} dosya: {}", DragQueryFileW(HDROP(h.0), u32::MAX, None), String::from_utf16_lossy(&b[..n as usize]));
            let _ = CloseClipboard();
        },
        _ => println!("komut?"),
    }
}
