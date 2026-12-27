//! Bağımlılıksız MP4 yazıcı (çok ses kanallı, faststart) ve hafif üstbilgi okuyucu.
use crate::config::Codec;
use crate::util::{Ctx, Res};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub enum Kind {
    Video { codec: Codec, w: u32, h: u32, params: Vec<Vec<u8>> },
    /// AAC-LC 48 kHz stereo
    Audio { bitrate: u32 },
}

#[derive(Clone)]
pub struct TrackDesc {
    pub kind: Kind,
    pub name: String,
}

struct Track {
    d: TrackDesc,
    scale: u32,
    sizes: Vec<u32>,
    /// Zaman ölçeğinde örnek başlangıçları
    times: Vec<u64>,
    last_dur: u32,
    keys: Vec<u32>,
    /// (dosya konumu, örnek sayısı)
    chunks: Vec<(u64, u32)>,
}

pub struct Muxer {
    f: BufWriter<File>,
    path: PathBuf,
    pos: u64,
    reserve: u32,
    t0: Option<i64>,
    tracks: Vec<Track>,
    last_track: usize,
    done: bool,
}

const RESERVE_AT: u64 = 32;

struct B(Vec<u8>);
impl B {
    fn u8(&mut self, v: u8) -> &mut Self { self.0.push(v); self }
    fn u16(&mut self, v: u16) -> &mut Self { self.0.extend(v.to_be_bytes()); self }
    fn u32(&mut self, v: u32) -> &mut Self { self.0.extend(v.to_be_bytes()); self }
    fn u64(&mut self, v: u64) -> &mut Self { self.0.extend(v.to_be_bytes()); self }
    fn raw(&mut self, v: &[u8]) -> &mut Self { self.0.extend_from_slice(v); self }
    fn zero(&mut self, n: usize) -> &mut Self { self.0.resize(self.0.len() + n, 0); self }
    fn bx(&mut self, t: &[u8; 4], f: impl FnOnce(&mut B)) -> &mut Self {
        let at = self.0.len();
        self.u32(0).raw(t);
        f(self);
        let n = (self.0.len() - at) as u32;
        self.0[at..at + 4].copy_from_slice(&n.to_be_bytes());
        self
    }
    fn matrix(&mut self) -> &mut Self {
        for v in [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000] { self.u32(v); }
        self
    }
}

impl Muxer {
    /// `expected_samples`: üstbilgi için dosya başında ayrılacak yerin tahmini (0 = sona yaz).
    pub fn create(path: &Path, tracks: Vec<TrackDesc>, expected_samples: usize) -> Res<Self> {
        let f = File::create(path).ctx(tr!("dosya oluşturulamadı", "could not create the file"))?;
        let reserve = if expected_samples == 0 { 0 } else { (expected_samples * 20 + 8192) as u32 };
        let mut m = Self {
            f: BufWriter::with_capacity(256 * 1024, f),
            path: path.into(),
            pos: 0,
            reserve,
            t0: None,
            tracks: tracks
                .into_iter()
                .map(|d| Track { scale: if matches!(d.kind, Kind::Video { .. }) { 90000 } else { 48000 }, d, sizes: vec![], times: vec![], last_dur: 0, keys: vec![], chunks: vec![] })
                .collect(),
            last_track: usize::MAX,
            done: false,
        };
        let mut b = B(vec![]);
        b.bx(b"ftyp", |b| { b.raw(b"isom").u32(0x200).raw(b"isomiso2avc1mp41"); });
        debug_assert_eq!(b.0.len() as u64, RESERVE_AT);
        if reserve > 0 {
            b.bx(b"free", |b| { b.zero(reserve as usize - 8); });
        }
        b.u32(1).raw(b"mdat").u64(16);
        m.put(&b.0)?;
        Ok(m)
    }

    fn put(&mut self, d: &[u8]) -> Res<()> {
        self.f.write_all(d).ctx(tr!("yazma hatası", "write error"))?;
        self.pos += d.len() as u64;
        Ok(())
    }

    /// `pts`/`dur` 100 ns biriminde. İlk çağrı video anahtar karesi olmalı; o an sıfır noktasıdır.
    pub fn sample(&mut self, track: usize, data: &[u8], pts: i64, dur: i64, key: bool) -> Res<()> {
        let t0 = *self.t0.get_or_insert(pts);
        if pts < t0 {
            return Ok(());
        }
        let pos = self.pos;
        let new_chunk = self.last_track != track;
        let t = &mut self.tracks[track];
        let conv = |v: i64| ((v as i128 * t.scale as i128 + 5_000_000) / 10_000_000) as u64;
        let mut at = conv(pts - t0);
        let d = conv(dur) as u32;
        if let Some(&last) = t.times.last() {
            // Ses paketleri tam 1024 örnektir; yuvarlama titremesini temizle
            if matches!(t.d.kind, Kind::Audio { .. }) && at.abs_diff(last + t.last_dur as u64) <= 2 {
                at = last + t.last_dur as u64;
            }
            at = at.max(last + 1);
        }
        t.times.push(at);
        t.last_dur = d;
        t.sizes.push(data.len() as u32);
        if key {
            t.keys.push(t.sizes.len() as u32);
        }
        if new_chunk {
            t.chunks.push((pos, 1));
        } else {
            t.chunks.last_mut().unwrap().1 += 1;
        }
        self.last_track = track;
        self.put(data)
    }

    /// Kanala yazılan paket sayısı
    pub fn count(&self, track: usize) -> usize {
        self.tracks[track].sizes.len()
    }

    pub fn set_params(&mut self, track: usize, p: &[Vec<u8>]) {
        if let Kind::Video { params, .. } = &mut self.tracks[track].d.kind {
            if params.is_empty() {
                *params = p.to_vec();
            }
        }
    }

    pub fn duration(&self) -> f64 {
        self.tracks.iter().filter_map(|t| t.times.last().map(|&l| (l + t.last_dur as u64) as f64 / t.scale as f64)).fold(0.0, f64::max)
    }

    pub fn finish(mut self) -> Res<PathBuf> {
        if self.tracks[0].sizes.is_empty() {
            return Err(tr!("kaydedilecek kare yok", "no frames to save").into());
        }
        let mdat = RESERVE_AT + self.reserve as u64;
        let end = self.pos;
        let moov = self.moov();
        let f = &mut self.f;
        if (moov.len() + 8) as u32 <= self.reserve {
            f.seek(SeekFrom::Start(RESERVE_AT)).ctx(tr!("yazma hatası", "write error"))?;
            f.write_all(&moov).ctx(tr!("yazma hatası", "write error"))?;
            f.write_all(&(self.reserve - moov.len() as u32).to_be_bytes()).ctx(tr!("yazma hatası", "write error"))?;
            f.write_all(b"free").ctx(tr!("yazma hatası", "write error"))?;
        } else {
            f.write_all(&moov).ctx(tr!("yazma hatası", "write error"))?;
        }
        f.seek(SeekFrom::Start(mdat + 8)).ctx(tr!("yazma hatası", "write error"))?;
        f.write_all(&(end - mdat).to_be_bytes()).ctx(tr!("yazma hatası", "write error"))?;
        f.flush().ctx(tr!("yazma hatası", "write error"))?;
        self.done = true;
        Ok(self.path.clone())
    }

    fn moov(&self) -> Vec<u8> {
        let ms = |t: &Track| t.times.last().map(|&l| (l + t.last_dur as u64) * 1000 / t.scale as u64).unwrap_or(0) as u32;
        let total = self.tracks.iter().map(ms).max().unwrap_or(0);
        let mut b = B(vec![]);
        b.bx(b"moov", |b| {
            b.bx(b"mvhd", |b| {
                b.u32(0).u32(0).u32(0).u32(1000).u32(total).u32(0x10000).u16(0x100).zero(10).matrix().zero(24).u32(self.tracks.len() as u32 + 1);
            });
            for (i, t) in self.tracks.iter().enumerate().filter(|(_, t)| !t.sizes.is_empty()) {
                trak(b, i, t, ms(t));
            }
        });
        b.0
    }
}

impl Drop for Muxer {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn trak(b: &mut B, i: usize, t: &Track, ms: u32) {
    let (w, h, video) = match &t.d.kind {
        Kind::Video { w, h, .. } => (*w, *h, true),
        _ => (0, 0, false),
    };
    b.bx(b"trak", |b| {
        b.bx(b"tkhd", |b| {
            // Oynatıcılar yalnızca ilk ses kanalını (karışım) etkin görsün
            let flags = if i <= 1 { 3 } else { 2 };
            b.u32(flags).u32(0).u32(0).u32(i as u32 + 1).u32(0).u32(ms).zero(8).u16(0).u16(if video { 0 } else { 1 });
            b.u16(if video { 0 } else { 0x100 }).u16(0).matrix().u32(w << 16).u32(h << 16);
        });
        let start = t.times[0];
        if start > 0 {
            b.bx(b"edts", |b| {
                b.bx(b"elst", |b| {
                    let gap = (start * 1000 / t.scale as u64) as u32;
                    b.u32(0).u32(2).u32(gap).u32(u32::MAX).u32(0x10000).u32(ms - gap).u32(0).u32(0x10000);
                });
            });
        }
        b.bx(b"mdia", |b| {
            b.bx(b"mdhd", |b| {
                // v1: 64 bit süre (uzun kayıtlar)
                b.u32(1 << 24).u64(0).u64(0).u32(t.scale).u64(t.times.last().unwrap() + t.last_dur as u64 - start).u16(0x55C4).u16(0);
            });
            b.bx(b"hdlr", |b| {
                b.u32(0).u32(0).raw(if video { b"vide" } else { b"soun" }).zero(12).raw(t.d.name.as_bytes()).u8(0);
            });
            b.bx(b"minf", |b| {
                if video {
                    b.bx(b"vmhd", |b| { b.u32(1).zero(8); });
                } else {
                    b.bx(b"smhd", |b| { b.u32(0).u32(0); });
                }
                b.bx(b"dinf", |b| { b.bx(b"dref", |b| { b.u32(0).u32(1).bx(b"url ", |b| { b.u32(1); }); }); });
                b.bx(b"stbl", |b| stbl(b, t));
            });
        });
    });
}

fn stbl(b: &mut B, t: &Track) {
    b.bx(b"stsd", |b| {
        b.u32(0).u32(1);
        match &t.d.kind {
            Kind::Video { codec, w, h, params } => {
                let tag = if *codec == Codec::H264 { b"avc1" } else { b"hvc1" };
                b.bx(tag, |b| {
                    b.zero(6).u16(1).zero(16).u16(*w as u16).u16(*h as u16).u32(0x480000).u32(0x480000).u32(0).u16(1).zero(32).u16(24).u16(0xFFFF);
                    if *codec == Codec::H264 { avcc(b, params) } else { hvcc(b, params) }
                    b.bx(b"colr", |b| { b.raw(b"nclx").u16(1).u16(1).u16(1).u8(0); });
                });
            }
            Kind::Audio { bitrate } => {
                b.bx(b"mp4a", |b| {
                    b.zero(6).u16(1).zero(8).u16(2).u16(16).u32(0).u32(48000 << 16);
                    b.bx(b"esds", |b| {
                        b.u32(0).u8(3).u8(25).u16(0).u8(0);
                        b.u8(4).u8(17).u8(0x40).u8(0x15).u8(0).u8(0x18).u8(0).u32(*bitrate).u32(*bitrate);
                        b.u8(5).u8(2).u8(0x11).u8(0x90); // AAC-LC, 48 kHz, stereo
                        b.u8(6).u8(1).u8(2);
                    });
                });
            }
        }
    });
    b.bx(b"stts", |b| {
        let mut runs: Vec<(u32, u32)> = vec![];
        for i in 0..t.times.len() {
            let d = t.times.get(i + 1).map(|n| (n - t.times[i]) as u32).unwrap_or(t.last_dur);
            match runs.last_mut() {
                Some(r) if r.1 == d => r.0 += 1,
                _ => runs.push((1, d)),
            }
        }
        b.u32(0).u32(runs.len() as u32);
        for (n, d) in runs { b.u32(n).u32(d); }
    });
    if matches!(t.d.kind, Kind::Video { .. }) {
        b.bx(b"stss", |b| {
            b.u32(0).u32(t.keys.len() as u32);
            for k in &t.keys { b.u32(*k); }
        });
    }
    b.bx(b"stsc", |b| {
        let mut runs: Vec<(u32, u32)> = vec![];
        for (i, c) in t.chunks.iter().enumerate() {
            if runs.last().is_none_or(|r| r.1 != c.1) { runs.push((i as u32 + 1, c.1)); }
        }
        b.u32(0).u32(runs.len() as u32);
        for (i, n) in runs { b.u32(i).u32(n).u32(1); }
    });
    b.bx(b"stsz", |b| {
        b.u32(0).u32(0).u32(t.sizes.len() as u32);
        for s in &t.sizes { b.u32(*s); }
    });
    if t.chunks.last().is_some_and(|c| c.0 > u32::MAX as u64) {
        b.bx(b"co64", |b| {
            b.u32(0).u32(t.chunks.len() as u32);
            for c in &t.chunks { b.u64(c.0); }
        });
    } else {
        b.bx(b"stco", |b| {
            b.u32(0).u32(t.chunks.len() as u32);
            for c in &t.chunks { b.u32(c.0 as u32); }
        });
    }
}

fn avcc(b: &mut B, p: &[Vec<u8>]) {
    let sps: Vec<_> = p.iter().filter(|n| n[0] & 31 == 7).collect();
    let pps: Vec<_> = p.iter().filter(|n| n[0] & 31 == 8).collect();
    let Some(s) = sps.first().filter(|s| s.len() >= 4) else { return };
    b.bx(b"avcC", |b| {
        b.u8(1).u8(s[1]).u8(s[2]).u8(s[3]).u8(0xFF).u8(0xE0 | sps.len() as u8);
        for n in &sps { b.u16(n.len() as u16).raw(n); }
        b.u8(pps.len() as u8);
        for n in &pps { b.u16(n.len() as u16).raw(n); }
        if s[1] >= 100 { b.u8(0xFD).u8(0xF8).u8(0xF8).u8(0); }
    });
}

fn hvcc(b: &mut B, p: &[Vec<u8>]) {
    let ty = |n: &Vec<u8>| n[0] >> 1 & 63;
    let Some(sps) = p.iter().find(|n| ty(n) == 33) else { return };
    // Emülasyon önleme baytlarını at, profile_tier_level 3. bayttan başlar
    let mut r = vec![];
    for &x in sps.iter() {
        if x == 3 && r.ends_with(&[0, 0]) { continue; }
        r.push(x);
    }
    if r.len() < 15 { return; }
    b.bx(b"hvcC", |b| {
        b.u8(1).raw(&r[3..15]).u16(0xF000).u8(0xFC).u8(0xFD).u8(0xF8).u8(0xF8).u16(0).u8(0x0F).u8(3);
        for t in [32u8, 33, 34] {
            let l: Vec<_> = p.iter().filter(|n| ty(n) == t).collect();
            b.u8(0x80 | t).u16(l.len() as u16);
            for n in l { b.u16(n.len() as u16).raw(n); }
        }
    });
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub audio: Vec<String>,
}

impl Info {
    /// Ses, Sohbet, Mikrofon ayrı ve karışık kanal yok: çoğu oynatıcı ve Discord yalnızca ilkini çalar
    pub fn separate(&self) -> bool {
        self.audio.len() > 1 && self.audio.iter().all(|n| matches!(n.as_str(), "Ses" | "Sohbet" | "Mikrofon"))
    }
}

/// Yalnızca `moov` kutusunu okur; medya verisine dokunmaz.
pub fn probe(path: &Path) -> Res<Info> {
    Ok(parse_moov(&read_moov(path)?))
}

fn read_moov(path: &Path) -> Res<Vec<u8>> {
    let mut f = File::open(path).ctx(tr!("açılamadı", "could not open"))?;
    let len = f.metadata().ctx(tr!("açılamadı", "could not open"))?.len();
    let mut pos = 0u64;
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos)).ctx(tr!("okunamadı", "could not read"))?;
        let mut h = [0u8; 16];
        let n = f.read(&mut h).ctx(tr!("okunamadı", "could not read"))?;
        if n < 8 { break; }
        let mut size = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
        let mut hl = 8;
        if size == 1 && n == 16 {
            size = u64::from_be_bytes(h[8..].try_into().unwrap());
            hl = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < hl || size > len - pos { break; }
        if &h[4..8] == b"moov" {
            if size > 64 << 20 { return Err(tr!("üstbilgi çok büyük", "the header is too large").into()); }
            f.seek(SeekFrom::Start(pos + hl)).ctx(tr!("okunamadı", "could not read"))?;
            let mut d = vec![0u8; (size - hl) as usize];
            f.read_exact(&mut d).ctx(tr!("okunamadı", "could not read"))?;
            return Ok(d);
        }
        pos += size;
    }
    Err(tr!("geçerli bir MP4 değil", "not a valid MP4").into())
}

fn boxes(d: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut p = 0;
    std::iter::from_fn(move || {
        let h = d.get(p..p + 8)?;
        let n = u32::from_be_bytes(h[..4].try_into().unwrap()) as usize;
        let body = d.get(p + 8..p.checked_add(n)?)?;
        p += n;
        Some((&h[4..], body))
    })
}
fn find<'a>(d: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(d, |d, t| boxes(d).find(|b| b.0 == t.as_slice()).map(|b| b.1))
}
fn be32(d: &[u8], at: usize) -> u32 {
    d.get(at..at + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).unwrap_or(0)
}

/// Görüntü paketlerinin zamanı ve boyu. Hareketli sahnede paketler büyür, duran ekranda küçülür.
pub fn video_load(path: &Path) -> Vec<(f64, u32)> {
    let Ok(d) = read_moov(path) else { return vec![] };
    let t = boxes(&d).find(|b| b.0 == b"trak" && find(b.1, &[b"mdia", b"hdlr"]).is_some_and(|h| h.get(8..12) == Some(b"vide")));
    let read = |t: &[u8]| {
        let mdhd = find(t, &[b"mdia", b"mdhd"])?;
        let scale = be32(mdhd, if mdhd.first() == Some(&1) { 20 } else { 12 }).max(1) as f64;
        let stbl = find(t, &[b"mdia", b"minf", b"stbl"])?;
        let (stsz, stts) = (find(stbl, &[b"stsz"])?, find(stbl, &[b"stts"])?);
        let mut out = vec![];
        let mut at = 0u64;
        for i in 0..be32(stts, 4) as usize {
            for _ in 0..be32(stts, 8 + i * 8) {
                let k = 12 + out.len() * 4;
                if k + 4 > stsz.len() {
                    return Some(out);
                }
                out.push((at as f64 / scale, be32(stsz, k)));
                at += be32(stts, 12 + i * 8) as u64;
            }
        }
        Some(out)
    };
    t.and_then(|t| read(t.1)).unwrap_or_default()
}

/// Görüntünün dosyada atlanan başı (sn). Başka programların B kareli ya da kopyalanarak kesilmiş videolarında olur.
pub fn video_skip(path: &Path) -> f64 {
    let Ok(d) = read_moov(path) else { return 0.0 };
    let t = boxes(&d).find(|b| b.0 == b"trak" && find(b.1, &[b"mdia", b"hdlr"]).is_some_and(|h| h.get(8..12) == Some(b"vide")));
    let Some((t, h)) = t.and_then(|t| Some((t.1, find(t.1, &[b"mdia", b"mdhd"])?))) else { return 0.0 };
    edits(&d, t).1 as f64 / be32(h, if h.first() == Some(&1) { 20 } else { 12 }).max(1) as f64
}

/// Bir AAC kanalının dosyadaki paketleri
pub struct AacTrack {
    pub rate: u32,
    pub channels: u32,
    /// AudioSpecificConfig
    pub asc: Vec<u8>,
    /// (konum, boy, saniye)
    pub samples: Vec<(u64, u32, f64)>,
}

/// Kanalın düzenleme listesi: baştaki boşluk (sn) ve atlanan pay (kanalın zaman biriminde)
fn edits(moov: &[u8], t: &[u8]) -> (f64, i64) {
    let (mut gap, mut skip) = (0f64, 0i64);
    if let (Some(e), Some(h)) = (find(t, &[b"edts", b"elst"]), find(moov, &[b"mvhd"])) {
        let ms = be32(h, if h.first() == Some(&1) { 20 } else { 12 }).max(1) as f64;
        let v1 = e.first() == Some(&1);
        for i in 0..be32(e, 4) as usize {
            let a = 8 + i * if v1 { 20 } else { 12 };
            let (dur, at) = if v1 {
                ((be32(e, a) as u64) << 32 | be32(e, a + 4) as u64, ((be32(e, a + 8) as u64) << 32 | be32(e, a + 12) as u64) as i64)
            } else {
                (be32(e, a) as u64, be32(e, a + 4) as i32 as i64)
            };
            if at >= 0 {
                skip = at;
                break;
            }
            gap += dur as f64 / ms;
        }
    }
    (gap, skip)
}

/// Dosyadaki `n`. ses kanalı; AAC değilse ya da tablo beklenmedikse `None`.
pub fn aac_track(path: &Path, n: usize) -> Res<Option<AacTrack>> {
    let d = read_moov(path)?;
    let t = boxes(&d).filter(|b| b.0 == b"trak" && find(b.1, &[b"mdia", b"hdlr"]).is_some_and(|h| h.get(8..12) == Some(b"soun"))).nth(n);
    Ok(t.and_then(|t| parse_aac(&d, t.1)))
}

fn parse_aac(moov: &[u8], t: &[u8]) -> Option<AacTrack> {
    let stbl = find(t, &[b"mdia", b"minf", b"stbl"])?;
    let entry = find(stbl, &[b"stsd"])?.get(8..)?;
    let mp4a = find(entry, &[b"mp4a"])?;
    let esds = find(mp4a.get(28..)?, &[b"esds"])?;
    // ES (3) > DecoderConfig (4) > DecoderSpecificInfo (5)
    let mut p = 4;
    let asc = loop {
        let tag = *esds.get(p)?;
        p += 1;
        let mut len = 0usize;
        loop {
            let b = *esds.get(p)?;
            p += 1;
            len = len << 7 | (b & 0x7F) as usize;
            if b & 0x80 == 0 {
                break;
            }
        }
        match tag {
            3 => p += 3,
            4 => p += 13,
            5 => break esds.get(p..p + len)?.to_vec(),
            _ => p += len,
        }
    };
    let mdhd = find(t, &[b"mdia", b"mdhd"])?;
    let scale = be32(mdhd, if mdhd.first() == Some(&1) { 20 } else { 12 }).max(1) as f64;
    let (gap, skip) = edits(moov, t);
    let stsz = find(stbl, &[b"stsz"])?;
    let (fixed, count) = (be32(stsz, 4), be32(stsz, 8) as usize);
    if fixed == 0 && stsz.len() < 12 + count * 4 {
        return None;
    }
    let mut times = Vec::with_capacity(count);
    let stts = find(stbl, &[b"stts"])?;
    let mut at = 0i64;
    for i in 0..be32(stts, 4) as usize {
        for _ in 0..be32(stts, 8 + i * 8) {
            if times.len() == count {
                break;
            }
            times.push(gap + (at - skip) as f64 / scale);
            at += be32(stts, 12 + i * 8) as i64;
        }
    }
    let (co, wide) = match find(stbl, &[b"stco"]) {
        Some(c) => (c, false),
        None => (find(stbl, &[b"co64"])?, true),
    };
    let stsc = find(stbl, &[b"stsc"])?;
    let (runs, mut run, mut k) = (be32(stsc, 4) as usize, 0, 0);
    let mut samples = Vec::with_capacity(count);
    for c in 0..be32(co, 4) as usize {
        let mut pos = if wide { (be32(co, 8 + c * 8) as u64) << 32 | be32(co, 12 + c * 8) as u64 } else { be32(co, 8 + c * 4) as u64 };
        while run + 1 < runs && be32(stsc, 8 + (run + 1) * 12) as usize <= c + 1 {
            run += 1;
        }
        for _ in 0..be32(stsc, 12 + run * 12) {
            if k >= times.len() {
                break;
            }
            let z = if fixed != 0 { fixed } else { be32(stsz, 12 + k * 4) };
            samples.push((pos, z, times[k]));
            pos += z as u64;
            k += 1;
        }
    }
    Some(AacTrack { rate: be32(mp4a, 24) >> 16, channels: be32(mp4a, 16) >> 16, asc, samples })
}

/// En sık aralıklı çeyrekteki karelerin hızı
fn moving_fps(mdhd: &[u8], stts: &[u8]) -> Option<f32> {
    let scale = be32(mdhd, if mdhd.first() == Some(&1) { 20 } else { 12 });
    let mut v: Vec<(u32, u32)> = (0..be32(stts, 4) as usize).take_while(|i| 16 + i * 8 <= stts.len()).map(|i| (be32(stts, 12 + i * 8), be32(stts, 8 + i * 8))).filter(|x| x.0 > 0).collect();
    v.sort_unstable();
    let mut left = v.iter().map(|x| x.1 as u64).sum::<u64>() / 4;
    v.iter().find(|x| {
        let hit = left < x.1 as u64;
        left = left.saturating_sub(x.1 as u64);
        hit
    }).map(|x| scale as f32 / x.0 as f32)
}

fn parse_moov(d: &[u8]) -> Info {
    let mut i = Info::default();
    if let Some(m) = find(d, &[b"mvhd"]) {
        let (scale, dur) = if m.first() == Some(&1) { (be32(m, 20), (be32(m, 24) as u64) << 32 | be32(m, 28) as u64) } else { (be32(m, 12), be32(m, 16) as u64) };
        i.duration = dur as f64 / scale.max(1) as f64;
    }
    for (_, t) in boxes(d).filter(|b| b.0 == b"trak") {
        let Some(h) = find(t, &[b"mdia", b"hdlr"]).filter(|h| h.len() >= 24) else { continue };
        if &h[8..12] == b"vide" {
            if let Some(k) = find(t, &[b"tkhd"]).filter(|k| k.len() >= 8) {
                i.width = be32(k, k.len() - 8) >> 16;
                i.height = be32(k, k.len() - 4) >> 16;
            }
            let n = find(t, &[b"mdia", b"minf", b"stbl", b"stsz"]).map(|s| be32(s, 8)).unwrap_or(0);
            i.fps = (n as f64 / i.duration.max(0.001)) as f32;
            // Duran bölümlerde kareler seyrek yazılır; ortalama yanıltır, hareketli bölümün hızı geçerlidir
            if let Some(f) = find(t, &[b"mdia", b"mdhd"]).zip(find(t, &[b"mdia", b"minf", b"stbl", b"stts"])).and_then(|(h, s)| moving_fps(h, s)) {
                if i.fps < f * 0.9 {
                    i.fps = f;
                }
            }
        } else if &h[8..12] == b"soun" {
            let n = String::from_utf8_lossy(&h[24..]).trim_matches('\0').to_string();
            // SteelSeries Moments kliplerinin kanal adları
            i.audio.push(match n.as_str() {
                "Game" => "Ses".into(),
                "Chat" => "Sohbet".into(),
                "Mic" => "Mikrofon".into(),
                _ => n,
            });
        }
    }
    i
}
