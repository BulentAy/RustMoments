//! Yakalama + ses iş parçacıklarını yönetir; replay ve elle kayıt çıkışlarını üretir.
use super::audio::{self, Channel};
use super::capture;
use super::ring::Ring;
use crate::config::{CaptureMode, Codec, Config};
use crate::media::mp4::{Kind, Muxer, TrackDesc};
use crate::util::{log, now_100ns, sanitize, timestamp, unique_path, Ctx, Res};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// 0 = ekran kaydı
    pub hwnd: isize,
    pub monitor: isize,
    pub pid: u32,
    pub name: String,
}

/// Kayıt sürerken değişebilen ayarlar (ses seviyeleri, mikrofon efektleri).
pub struct Live {
    gen: AtomicU32,
    cfg: Mutex<Config>,
}
impl Live {
    pub fn new(c: &Config) -> Self {
        Self { gen: AtomicU32::new(0), cfg: Mutex::new(c.clone()) }
    }
    pub fn gen(&self) -> u32 {
        self.gen.load(Ordering::Acquire)
    }
    pub fn get(&self) -> Config {
        self.cfg.lock().unwrap().clone()
    }
    pub fn set(&self, c: &Config) {
        *self.cfg.lock().unwrap() = c.clone();
        self.gen.fetch_add(1, Ordering::Release);
    }
}

/// Tepkiden kendiliğinden alınan kliplerin ad eki; galeri onları bundan tanır
pub const AUTO: &str = " tepki";

/// Uzatılmış kopyanın adına eklenir
pub const WIDE: &str = " (16x9)";

/// Klip tepkiden mi alındı (yeniden adlandırılan klip artık kullanıcınındır)
pub fn is_auto(stem: &str) -> bool {
    // Aynı saniyede ikinci klip: "… tepki (2)"
    let s = stem.rsplit_once(" (").filter(|x| x.1.strip_suffix(')').is_some_and(|n| n.parse::<u32>().is_ok())).map_or(stem, |x| x.0);
    // 16:9'a uzatılmış kopya da otomatik kliptir
    s.strip_suffix(WIDE).unwrap_or(s).ends_with(AUTO)
}

#[derive(Default)]
pub struct Stats {
    pub fps_x10: AtomicU32,
    pub dropped: AtomicU32,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub encoder: Mutex<String>,
    pub error: Mutex<String>,
    /// Kaynak boyutu değişti: motor yeni boyutla yeniden başlatılmalı
    pub restart: AtomicBool,
    pub ended: AtomicBool,
    /// Algılanan son tepkinin ilk ve son anı (100 ns); 0 = yok
    pub react: (AtomicI64, AtomicI64),
}

pub struct Sink {
    ring: Ring,
    codec: Codec,
    size: (u32, u32),
    params: Vec<Vec<u8>>,
    audio_names: Vec<String>,
    file: Option<(Muxer, bool)>,
    file_error: Option<String>,
}

impl Sink {
    pub fn set_size(&mut self, w: u32, h: u32) {
        self.size = (w, h);
    }

    pub fn video(&mut self, data: &mut [u8], pts: i64, dur: i64, key: bool, params: &[Vec<u8>]) -> Res<()> {
        if self.params.is_empty() && !params.is_empty() {
            self.params = params.to_vec();
        }
        if let Some((m, started)) = &mut self.file {
            if key && !*started {
                m.set_params(0, params);
                *started = true;
            }
            if *started {
                if let Err(e) = m.sample(0, data, pts, dur, key) {
                    self.file_error = Some(e);
                }
            }
        }
        self.ring.push(0, key, pts, dur as u32, data)
    }

    pub fn audio(&mut self, track: usize, data: &mut [u8], pts: i64) -> Res<()> {
        if let Some((m, true)) = &mut self.file {
            if let Err(e) = m.sample(track, data, pts, super::aac::FRAME_100NS, true) {
                self.file_error = Some(e);
            }
        }
        self.ring.push(track as u8, true, pts, super::aac::FRAME_100NS as u32, data)
    }

    fn tracks(&self) -> Vec<TrackDesc> {
        let mut t = vec![TrackDesc { name: "Video".into(), kind: Kind::Video { codec: self.codec, w: self.size.0, h: self.size.1, params: self.params.clone() } }];
        t.extend(self.audio_names.iter().enumerate().map(|(i, n)| TrackDesc { name: n.clone(), kind: Kind::Audio { bitrate: if i == 0 { 192_000 } else { 128_000 } } }));
        t
    }
}

pub const MIX: &str = "Karışım";

pub struct Engine {
    pub target: Target,
    pub stats: Arc<Stats>,
    pub live: Arc<Live>,
    sink: Arc<Mutex<Sink>>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    clips_dir: PathBuf,
    rec_since: Option<i64>,
}

impl Engine {
    pub fn start(target: Target, cfg: &Config) -> Res<Self> {
        let whole = target.pid == 0 || cfg.mode == CaptureMode::Desktop || cfg.other_apps;
        let mut srcs = vec![];
        if cfg.game_audio {
            let auto = Channel::Main((!whole).then_some(target.pid));
            srcs.push((if cfg.game_device.is_empty() { auto } else { Channel::Speaker { id: cfg.game_device.clone(), chat: false } }, "Ses"));
        }
        if cfg.chat_audio {
            srcs.push((if cfg.chat_device.is_empty() { Channel::Chat } else { Channel::Speaker { id: cfg.chat_device.clone(), chat: true } }, "Sohbet"));
        }
        if cfg.mic.enabled {
            srcs.push((Channel::Mic(cfg.mic.device.clone()), "Mikrofon"));
        }
        let mut names = vec![];
        if srcs.len() == 1 {
            names.push(srcs[0].1.to_string());
        } else if srcs.len() > 1 {
            names.push(MIX.to_string());
            names.extend(srcs.iter().map(|s| s.1.to_string()));
        }

        // VBR tepe payı + kaydetme sırasında üzerine yazılmaması için 8 sn fazlalık
        let bps = cfg.bitrate_mbps as u64 * 1_200_000 + 800_000;
        let ring = Ring::new(bps / 8 * (cfg.clip_seconds as u64 + 8), (cfg.clip_seconds as i64 + 8) * 10_000_000, cfg.ring_in_ram)?;
        let sink = Arc::new(Mutex::new(Sink { ring, codec: cfg.codec, size: (0, 0), params: vec![], audio_names: names, file: None, file_error: None }));
        let (stats, stop, live) = (Arc::new(Stats::default()), Arc::new(AtomicBool::new(false)), Arc::new(Live::new(cfg)));

        let mut threads = vec![];
        {
            let (t, c, k, s, x) = (target.clone(), cfg.clone(), sink.clone(), stats.clone(), stop.clone());
            threads.push(
                std::thread::Builder::new()
                    .name("video".into())
                    .stack_size(512 * 1024)
                    .spawn(move || {
                        if let Err(e) = capture::run(&t, &c, k, &s, &x) {
                            log(&format!("video motoru durdu: {e}"));
                            *s.error.lock().unwrap() = e;
                        }
                        s.ended.store(true, Ordering::Release);
                    })
                    .ctx("iş parçacığı")?,
            );
        }
        if !srcs.is_empty() {
            let srcs = srcs.into_iter().map(|s| s.0).collect();
            let (k, l, s, x) = (sink.clone(), live.clone(), stats.clone(), stop.clone());
            threads.push(
                std::thread::Builder::new()
                    .name("ses".into())
                    .stack_size(512 * 1024)
                    .spawn(move || {
                        if let Err(e) = audio::run(srcs, k, l, s.clone(), x) {
                            log(&format!("ses motoru durdu: {e}"));
                            *s.error.lock().unwrap() = e;
                        }
                    })
                    .ctx("iş parçacığı")?,
            );
        }
        log(&format!("kayıt motoru başladı: {target:?}"));
        Ok(Self { target, stats, live, sink, stop, threads, clips_dir: cfg.clips_dir.clone().into(), rec_since: None })
    }

    pub fn buffered(&self) -> f64 {
        self.sink.lock().unwrap().ring.span_secs()
    }

    fn new_path(&self, suffix: &str) -> Res<PathBuf> {
        let name = sanitize(&self.target.name);
        let dir = self.clips_dir.join(&name);
        std::fs::create_dir_all(&dir).ctx("klip klasörü oluşturulamadı")?;
        Ok(unique_path(&dir, &format!("{name} {}{suffix}", timestamp()), "mp4"))
    }

    /// Son `secs` saniyeyi arka planda dosyaya yazar.
    pub fn save_clip(&self, secs: u32, auto: bool, done: impl FnOnce(Res<PathBuf>) + Send + 'static) {
        let end = now_100ns();
        let sink = self.sink.clone();
        let path = self.new_path(if auto { AUTO } else { "" });
        std::thread::spawn(move || {
            let go = || -> Res<PathBuf> {
                let path = path?;
                // Ses hattının sabit gecikmesi kadar bekle ki klibin sonu sessiz kalmasın
                std::thread::sleep(Duration::from_millis(220));
                let (pkts, data, tracks) = {
                    let s = sink.lock().unwrap();
                    (s.ring.select(secs as i64 * 10_000_000, end), s.ring.data.clone(), s.tracks())
                };
                if pkts.is_empty() {
                    return Err("tamponda henüz görüntü yok".into());
                }
                let mut m = Muxer::create(&path, tracks, pkts.len())?;
                let mut buf = vec![];
                // İlk video anahtar karesi sıfır noktasını belirler
                let first = pkts.iter().position(|p| p.track == 0).unwrap_or(0);
                for p in std::iter::once(&pkts[first]).chain(pkts[..first].iter()).chain(pkts[first + 1..].iter()) {
                    data.read(p, &mut buf)?;
                    m.sample(p.track as usize, &buf, p.pts, p.dur as i64, p.key)?;
                }
                m.finish()
            };
            done(go());
        });
    }

    pub fn recording_secs(&self) -> Option<u32> {
        self.rec_since.map(|t| ((now_100ns() - t) / 10_000_000) as u32)
    }

    pub fn take_file_error(&self) -> Option<String> {
        self.sink.lock().unwrap().file_error.take()
    }

    pub fn start_record(&mut self) -> Res<()> {
        let p = self.new_path(" kayıt")?;
        let mut s = self.sink.lock().unwrap();
        let t = s.tracks();
        s.file = Some((Muxer::create(&p, t, 0)?, false));
        s.file_error = None;
        self.rec_since = Some(now_100ns());
        Ok(())
    }

    pub fn stop_record(&mut self) -> Option<Res<PathBuf>> {
        self.rec_since = None;
        let f = self.sink.lock().unwrap().file.take();
        f.map(|(m, _)| m.finish())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(Err(e)) = self.stop_record() {
            log(&format!("kayıt kapatılamadı: {e}"));
        }
        self.stop.store(true, Ordering::Release);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        log("kayıt motoru durdu");
    }
}
