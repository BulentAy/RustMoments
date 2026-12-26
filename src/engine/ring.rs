//! Sıkıştırılmış paketler için dairesel tampon. Varsayılan olarak diskte tutulur,
//! böylece uzun replay süreleri bile süreç belleğini büyütmez.
use crate::util::{Ctx, Res};
use std::collections::VecDeque;
use std::fs::File;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meta {
    pub track: u8,
    pub key: bool,
    pub pts: i64,
    pub dur: u32,
    pub len: u32,
    off: u64,
}

enum Store {
    Disk(File),
    Ram(Mutex<Box<[u8]>>),
}

pub struct Data {
    store: Store,
    cap: u64,
    head: AtomicU64,
}

impl Data {
    fn rw(&self, off: u64, buf: &mut [u8], write: bool) -> Res<()> {
        let pos = off % self.cap;
        let first = ((self.cap - pos) as usize).min(buf.len());
        let (a, b) = buf.split_at_mut(first);
        for (p, part) in [(pos, a), (0, b)] {
            let mut done = 0;
            while done < part.len() {
                let at = p + done as u64;
                done += match (&self.store, write) {
                    (Store::Disk(f), true) => f.seek_write(&part[done..], at).ctx("tampon yazılamadı (disk dolu olabilir)")?,
                    (Store::Disk(f), false) => match f.seek_read(&mut part[done..], at).ctx("tampon okunamadı")? {
                        0 => return Err("tampon beklenmedik şekilde bitti".into()),
                        n => n,
                    },
                    (Store::Ram(m), w) => {
                        let mut g = m.lock().unwrap();
                        let s = &mut g[at as usize..at as usize + part.len()];
                        if w { s.copy_from_slice(part) } else { part.copy_from_slice(s) }
                        part.len()
                    }
                };
            }
        }
        Ok(())
    }

    /// Paketi okur; kayıt sürerken üzerine yazıldıysa hata döner.
    pub fn read(&self, m: &Meta, out: &mut Vec<u8>) -> Res<()> {
        out.resize(m.len as usize, 0);
        self.rw(m.off, out, false)?;
        if self.head.load(Ordering::SeqCst) > m.off + self.cap {
            return Err("disk çok yavaş: klip kaydedilirken tampon doldu".into());
        }
        Ok(())
    }
}

pub struct Ring {
    pub data: Arc<Data>,
    pkts: VecDeque<Meta>,
}

impl Ring {
    pub fn new(cap: u64, in_ram: bool) -> Res<Self> {
        let store = if in_ram {
            Store::Ram(Mutex::new(vec![0u8; cap as usize].into_boxed_slice()))
        } else {
            const DELETE_ON_CLOSE: u32 = 0x0400_0000;
            let p = crate::util::cache_dir().join(format!("replay-{}.tmp", std::process::id()));
            Store::Disk(
                std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).custom_flags(DELETE_ON_CLOSE).open(p).ctx("replay tamponu açılamadı")?,
            )
        };
        Ok(Self { data: Arc::new(Data { store, cap, head: AtomicU64::new(0) }), pkts: VecDeque::new() })
    }

    pub fn push(&mut self, track: u8, key: bool, pts: i64, dur: u32, data: &mut [u8]) -> Res<()> {
        let len = data.len() as u64;
        if len == 0 || len > self.data.cap {
            return Ok(());
        }
        let off = self.data.head.load(Ordering::Relaxed);
        while self.pkts.front().is_some_and(|p| p.off + self.data.cap < off + len) {
            self.pkts.pop_front();
        }
        // Okuyucu, üzerine yazma başlamadan önce haberdar olmalı.
        self.data.head.store(off + len, Ordering::SeqCst);
        self.data.rw(off, data, true)?;
        self.pkts.push_back(Meta { track, key, pts, dur, len: len as u32, off });
        Ok(())
    }

    /// `until` anına kadarki son `span` (100 ns) süreyi, bir anahtar kareden başlayarak seçer.
    pub fn select(&self, span: i64, until: i64) -> Vec<Meta> {
        let Some(end) = self.pkts.iter().rev().find(|p| p.track == 0 && p.pts <= until).map(|p| p.pts) else { return vec![] };
        let from = end - span;
        let keys = || self.pkts.iter().filter(|p| p.track == 0 && p.key);
        let Some(start) = keys().rev().find(|p| p.pts <= from).or_else(|| keys().next()).map(|p| p.pts) else { return vec![] };
        self.pkts.iter().filter(|p| p.pts >= start && p.pts <= end).copied().collect()
    }

    pub fn span_secs(&self) -> f64 {
        let first = self.pkts.iter().find(|p| p.track == 0 && p.key).map(|p| p.pts);
        let last = self.pkts.iter().rev().find(|p| p.track == 0).map(|p| p.pts);
        first.zip(last).map(|(a, b)| (b - a) as f64 / 1e7).unwrap_or(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn run(ram: bool) {
        let mut r = Ring::new(10_000, ram).unwrap();
        for i in 0..500i64 {
            let mut d = vec![i as u8; 100 + (i as usize * 37) % 300];
            r.push(0, i % 10 == 0, i * 100, 100, &mut d).unwrap();
        }
        let s = r.select(1500, i64::MAX);
        assert!(s[0].key && s[0].pts <= 49900 - 1500);
        assert_eq!(s.last().unwrap().pts, 49900);
        let mut b = vec![];
        for m in &s {
            r.data.read(m, &mut b).unwrap();
            assert!(b.iter().all(|&x| x == (m.pts / 100) as u8), "sarma sonrası veri bozuk");
        }
        // Eski bir paketin üzerine yazıldığında fark edilmeli
        let old = s[0];
        for i in 500..600i64 {
            r.push(0, false, i * 100, 100, &mut vec![0; 200]).unwrap();
        }
        assert!(r.data.read(&old, &mut b).is_err());
    }
    #[test]
    fn disk_ring() {
        run(false)
    }
    #[test]
    fn ram_ring() {
        run(true)
    }
}
