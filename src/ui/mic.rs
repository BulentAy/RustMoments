//! Mikrofon sayfasındaki canlı seviye göstergesi ve "kendini dinle".
use crate::config::MicConfig;
use crate::engine::audio::{Src, Stream};
use crate::engine::dsp::MicChain;
use crate::engine::render::Renderer;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

struct Sh {
    stop: AtomicBool,
    listen: AtomicBool,
    a: AtomicU32,
    b: AtomicU32,
    cfg: Mutex<(MicConfig, bool)>,
    err: Mutex<String>,
}

pub struct MicTest {
    s: Arc<Sh>,
    device: String,
    last: MicConfig,
}

impl MicTest {
    pub fn start(cfg: &MicConfig) -> Self {
        let s = Arc::new(Sh { stop: AtomicBool::new(false), listen: AtomicBool::new(false), a: AtomicU32::new(0), b: AtomicU32::new(0), cfg: Mutex::new((cfg.clone(), true)), err: Mutex::default() });
        let (t, dev) = (s.clone(), cfg.device.clone());
        std::thread::spawn(move || {
            if let Err(e) = run(&t, &dev) {
                *t.err.lock().unwrap() = e;
            }
        });
        Self { s, device: cfg.device.clone(), last: cfg.clone() }
    }
    /// Cihaz değiştiyse `false`: yeniden başlatılmalı.
    pub fn update(&mut self, c: &MicConfig) -> bool {
        if self.last != *c {
            self.last = c.clone();
            *self.s.cfg.lock().unwrap() = (c.clone(), true);
        }
        self.device == c.device
    }
    pub fn levels(&self) -> (f32, f32) {
        (f32::from_bits(self.s.a.load(Relaxed)), f32::from_bits(self.s.b.load(Relaxed)))
    }
    pub fn error(&self) -> String {
        self.s.err.lock().unwrap().clone()
    }
    pub fn listening(&self) -> bool {
        self.s.listen.load(Relaxed)
    }
    pub fn listen(&self, on: bool) {
        self.s.listen.store(on, Relaxed);
    }
}
impl Drop for MicTest {
    fn drop(&mut self) {
        self.s.stop.store(true, Relaxed);
    }
}

fn run(s: &Sh, dev: &str) -> crate::util::Res<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut st = Stream::open(&Src::Mic(dev.into()))?;
    let mut chain = MicChain::new(&s.cfg.lock().unwrap().0);
    let mut out: Option<Renderer> = None;
    let (mut wet, mut mono, mut lr) = (vec![], vec![], vec![]);
    while !s.stop.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(10));
        {
            let mut c = s.cfg.lock().unwrap();
            if std::mem::take(&mut c.1) {
                chain.configure(&c.0);
            }
        }
        wet.clear();
        st.read(&mut |d, ch, _| {
            mono.clear();
            mono.extend(d.chunks_exact(ch).map(|x| x.iter().sum::<f32>() / ch as f32));
            chain.push(&mono, &mut wet);
        })?;
        if !wet.is_empty() {
            for (a, l) in [(&s.a, chain.level_in), (&s.b, chain.level_out)] {
                a.store(l.max(f32::from_bits(a.load(Relaxed)) * 0.88).to_bits(), Relaxed);
            }
        }
        if s.listen.load(Relaxed) {
            if out.is_none() {
                let r = Renderer::open(80)?;
                r.write(&[0.0; 1920])?;
                r.start()?;
                out = Some(r);
            }
            let r = out.as_ref().unwrap();
            lr.clear();
            lr.extend(wet.iter().flat_map(|&x| [x, x]));
            lr.truncate(r.space()? * 2);
            r.write(&lr)?;
        } else {
            out = None;
        }
    }
    Ok(())
}
