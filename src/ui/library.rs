//! Klip kütüphanesi: klasör taraması ve küçük resim iş parçacığı.
use crate::engine::gpu::Gpu;
use crate::engine::recorder::is_auto;
use crate::media::image::{self, Image};
use crate::media::mp4::probe;
use egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::SystemTime;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

#[derive(Clone, Debug)]
pub struct Clip {
    pub path: PathBuf,
    pub name: String,
    pub game: String,
    pub dur: f64,
    pub size: u64,
    pub time: SystemTime,
    /// Tepkiden kendiliğinden alındı
    pub auto: bool,
    /// 16:9'dan dar yatay görüntü (4:3 gibi)
    pub narrow: bool,
}

enum Thumb {
    Loading,
    Ready(TextureHandle, u64),
    Failed,
}

pub struct Library {
    pub clips: Vec<Clip>,
    /// Oyunlar ve klip sayıları, çoktan aza
    pub games: Vec<(String, usize)>,
    pub loading: bool,
    /// Yalnızca bu klipler (oyun sonu özeti penceresi klasörü taramaz)
    pub only: Option<Vec<PathBuf>>,
    rx: Option<Receiver<Vec<Clip>>>,
    thumbs: HashMap<PathBuf, Thumb>,
    want: Sender<(PathBuf, f64, Option<f64>)>,
    got: Receiver<(PathBuf, Option<ColorImage>)>,
}

pub fn to_color(i: &Image) -> ColorImage {
    ColorImage::new([i.w as usize, i.h as usize], i.bgra.chunks_exact(4).map(|p| Color32::from_rgba_premultiplied(p[2], p[1], p[0], p[3])).collect())
}

/// En uzun kalan parçanın ortası
pub fn middle(kept: &[(f64, f64)]) -> Option<f64> {
    kept.iter().max_by(|a, b| (a.1 - a.0).total_cmp(&(b.1 - b.0))).map(|s| (s.0 + s.1) / 2.0)
}

fn one(p: PathBuf, game: &str) -> Option<Clip> {
    if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")) {
        return None;
    }
    // Yazımı süren kayıtların üstbilgisi olmaz ve listelenmez
    let (Ok(m), Ok(i)) = (std::fs::metadata(&p), probe(&p)) else { return None };
    let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    (i.width != 0).then(|| Clip {
        auto: is_auto(&name),
        narrow: crate::engine::screen::is_narrow(i.width, i.height),
        name,
        game: crate::lang::folder(game).into(),
        dur: i.duration,
        size: m.len(),
        time: m.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        path: p,
    })
}

pub fn scan(dir: &Path) -> Vec<Clip> {
    let mut v = vec![];
    let mut add = |p: PathBuf, game: &str| v.extend(one(p, game));
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            let g = e.file_name().to_string_lossy().into_owned();
            for f in std::fs::read_dir(&p).into_iter().flatten().flatten() {
                add(f.path(), &g);
            }
        } else {
            add(p, tr!("Diğer", "Other"));
        }
    }
    v.sort_by(|a, b| b.time.cmp(&a.time));
    v
}

impl Library {
    pub fn new(ctx: &egui::Context, gpu: &Gpu) -> Self {
        let (want, jobs) = channel::<(PathBuf, f64, Option<f64>)>();
        let (tx, got) = channel();
        let (g, c) = (gpu.clone(), ctx.clone());
        std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            // Son istenen önce: hızlı kaydırınca ekrandakiler geçilenleri beklemesin
            let mut todo = vec![];
            loop {
                if todo.is_empty() {
                    let Ok(j) = jobs.recv() else { break };
                    todo.push(j);
                }
                todo.extend(jobs.try_iter());
                let Some((p, d, at)) = todo.pop() else { continue };
                let i = image::thumbnail(&g, &p, d, at).map(|i| to_color(&i)).ok();
                if tx.send((p, i)).is_err() {
                    break;
                }
                c.request_repaint();
            }
        });
        Self { clips: vec![], games: vec![], loading: false, only: None, rx: None, thumbs: HashMap::new(), want, got }
    }

    pub fn refresh(&mut self, ctx: &egui::Context, dir: &str) {
        let (tx, rx) = channel();
        let (d, c, only) = (PathBuf::from(dir), ctx.clone(), self.only.clone());
        self.loading = true;
        self.rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(match only {
                Some(v) => v.into_iter().filter_map(|p| {
                    let g = p.parent()?.file_name()?.to_string_lossy().into_owned();
                    one(p, &g)
                }).collect(),
                None => scan(&d),
            });
            c.request_repaint();
        });
    }

    /// Liste yenilendiyse `true`
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut fresh = false;
        if let Some(v) = self.rx.as_ref().and_then(|r| r.try_recv().ok()) {
            self.games.clear();
            for c in &v {
                match self.games.iter_mut().find(|g| g.0 == c.game) {
                    Some(g) => g.1 += 1,
                    None => self.games.push((c.game.clone(), 1)),
                }
            }
            self.games.sort_by(|a, b| b.1.cmp(&a.1));
            self.clips = v;
            fresh = true;
            self.loading = false;
            self.rx = None;
            self.thumbs.retain(|p, _| self.clips.iter().any(|c| c.path == *p));
        }
        let now = ctx.cumulative_pass_nr();
        while let Ok((p, i)) = self.got.try_recv() {
            let t = match i {
                Some(i) => Thumb::Ready(ctx.load_texture("k", i, TextureOptions::LINEAR), now),
                None => Thumb::Failed,
            };
            self.thumbs.insert(p, t);
        }
        // Ekranda olmayan resimleri bellekte biriktirme
        if self.thumbs.len() > 24 {
            self.thumbs.retain(|_, t| !matches!(t, Thumb::Ready(_, u) if now > *u + 120));
        }
        fresh
    }

    /// Resim yeniden alınsın
    pub fn forget(&mut self, p: &Path) {
        self.thumbs.remove(p);
    }

    /// `kept`: kesilen klibin kalan parçaları; resim oradan alınır
    pub fn thumb(&mut self, ctx: &egui::Context, c: &Clip, kept: &[(f64, f64)]) -> Option<egui::TextureId> {
        match self.thumbs.get_mut(&c.path) {
            Some(Thumb::Ready(t, u)) => {
                *u = ctx.cumulative_pass_nr();
                Some(t.id())
            }
            Some(_) => None,
            None => {
                self.thumbs.insert(c.path.clone(), Thumb::Loading);
                let _ = self.want.send((c.path.clone(), c.dur, middle(kept)));
                None
            }
        }
    }
}
