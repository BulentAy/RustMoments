//! Geliştirici aracı: motoru arayüzsüz çalıştırır.
//!   dev capture <saniye> [pencere başlığı]   → klip kaydeder, CPU/RAM ölçer
//!   dev fare                                 → SteelSeries faresinin durumunu okur, bir şey yazmaz
use rustmoment::config::{CaptureMode, Codec, Config};
use rustmoment::engine::recorder::{Engine, Target};
use rustmoment::util::*;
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
                println!("{:?} ({} ms)", rustmoment::mouse::info(), t.elapsed().as_millis());
            }
        }
        // Oyun içi bildirimin kayma ve solma eğrisi (RUSTMOMENT_BACKGROUND=1 ile ekran dışında)
        Some("bildirim") => unsafe {
            let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap();
            let t = rustmoment::daemon::toast::Toast::new(inst.into());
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
            use rustmoment::ipc::{Shared, State, Status};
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
            rustmoment::engine::audio::list_speakers().iter().for_each(|d| println!("{}|{}", d.id, d.name));
        }
        // Duyulmayacak kadar kısık bir tonu seçilen hoparlöre çalar: ton <aygıt> <Hz> <saniye>
        Some("ton") => {
            unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
            let (hz, secs): (f32, f32) = (a[3].parse().unwrap(), a[4].parse().unwrap());
            let r = rustmoment::engine::render::Renderer::open_on(Some(&a[2]), 200).unwrap();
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
            use rustmoment::engine::audio::{Src, Stream};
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
            use rustmoment::media::{export::*, mp4::probe};
            unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
            let src = std::path::Path::new(&a[2]);
            let o = Opts { height: 0, fps: 0, bitrate: a[4].parse::<u32>().unwrap() * 1_000_000, codec: if a.len() > 5 { Codec::Hevc } else { Codec::H264 }, limit: None, stems: false };
            println!("{:?}", export(src, std::path::Path::new(&a[3]), &Edit::new(&probe(src).unwrap()), &o, &Default::default()));
        }
        Some("export") => {
            use rustmoment::media::{export::*, mp4::probe};
            unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
            let (src, dir) = (std::path::Path::new(&a[2]), std::path::Path::new(&a[3]));
            let i = probe(src).unwrap();
            println!("{i:?}");
            let base = Opts { height: 0, fps: 0, bitrate: 20_000_000, codec: Codec::H264, limit: None, stems: false };
            let mut e = Edit::new(&i);
            e.segments = vec![(2.0, 5.0), (8.0, 10.0)];
            let txt = |t: &str, y: f32, boxed: bool, s: f64, en: f64| TextItem { text: t.into(), font: 0, x: 0.5, y, size: 0.1, color: [255, 255, 255], outline: !boxed, boxed, start: s, end: en };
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
            use rustmoment::engine::react::React;
            use rustmoment::media::decode::AudioReader;
            let clips = rustmoment::ui::library::scan(std::path::Path::new(&a[2]));
            let max = a.get(3).and_then(|x| x.parse().ok()).unwrap_or(100usize);
            let mut v: Vec<_> = clips.into_iter().filter(|c| (15.0..400.0).contains(&c.dur)).filter_map(|c| {
                let i = rustmoment::media::mp4::probe(&c.path).ok()?;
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
            for (m, c, clip) in &v {
                let mut rd: Vec<_> = [m, c].iter().map(|k| k.and_then(|k| AudioReader::open(&clip.path, k).ok())).collect();
                let mut on = [None; 3];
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
        // Pano denemesi: kullanıcının panosuna dokunmamak için ayrı pencere istasyonunda
        Some("clip") => unsafe {
            use windows::Win32::System::{DataExchange::*, StationsAndDesktops::*};
            use windows::Win32::UI::Shell::*;
            let ws = CreateWindowStationW(PCWSTR::null(), 0, 0x37F, None).unwrap();
            SetProcessWindowStation(ws).unwrap();
            rustmoment::discord::copy_file(std::path::Path::new(&a[2])).unwrap();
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
