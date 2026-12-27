//! Arka plan süreci <-> arayüz: durum için paylaşımlı bellek, komutlar için pencere mesajı.
use crate::util::from_wide;
use std::sync::atomic::{fence, AtomicU32, Ordering};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_APP};

/// Test kopyası, kurulu olanla karışmasın diye ayrı adlar kullanır. Adlar program RustMoment iken kondu ve
/// öyle kalmalı: yeni sürüm, açık duran eskisini bunlarla bulup kapatır.
fn name(s: &str) -> HSTRING {
    if crate::util::isolated() { format!("{s}2").into() } else { s.into() }
}
pub fn daemon_class() -> HSTRING {
    name("RustMomentDaemon")
}
pub fn ui_class() -> HSTRING {
    name("RustMomentUI")
}
/// Oyun kapanınca açılan küçük özet penceresi
pub fn summary_class() -> HSTRING {
    name("RustMomentOzet")
}
pub const CMD: u32 = WM_APP + 10;

#[repr(usize)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    SaveClip = 1,
    ToggleRecord = 2,
    ReloadConfig = 3,
    Quit = 4,
    /// Yeni sürümle yeniden başla (kayıt sürüyorsa bitince)
    Restart = 5,
    /// Kullanıcı çıkıyor: açık pencere de kapanır
    Exit = 6,
    /// Simge menüsünden duraklatılan yakalamayı sürdür
    Resume = 7,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
#[repr(u32)]
pub enum State {
    #[default]
    Idle = 0,
    Buffering = 1,
    Recording = 2,
    Disabled = 3,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Raw {
    /// Alt 8 bit durum, üstü `Status::modes`; boyut eski sürümle aynı kalsın diye birlikte
    state: u32,
    pub buffer_secs: u32,
    pub fps_x10: u32,
    pub dropped: u32,
    /// Klip kaydedildikçe artar; galeri bununla yenilenir.
    pub clips: u32,
    pub width: u32,
    pub height: u32,
    pub record_secs: u32,
    game: [u16; 128],
    error: [u16; 256],
    encoder: [u16; 96],
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Status {
    pub state: State,
    pub buffer_secs: u32,
    pub fps: f32,
    pub dropped: u32,
    pub clips: u32,
    /// Kısayolla "ne yakalansın" değiştikçe artar; arayüz ayarı yeniden okur.
    pub modes: u32,
    pub width: u32,
    pub height: u32,
    pub record_secs: u32,
    pub game: String,
    pub error: String,
    pub encoder: String,
}

#[repr(C)]
struct Block {
    seq: AtomicU32,
    raw: Raw,
}

pub struct Shared {
    h: HANDLE,
    p: *mut Block,
}
unsafe impl Send for Shared {}

fn put(dst: &mut [u16], s: &str) {
    dst.fill(0);
    let n = dst.len() - 1;
    for (d, c) in dst[..n].iter_mut().zip(s.encode_utf16()) {
        *d = c;
    }
}

impl Shared {
    pub fn open() -> Option<Self> {
        unsafe {
            let size = std::mem::size_of::<Block>();
            let h = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size as u32, &name("Local\\RustMomentStatus")).ok()?;
            let v = MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, size);
            if v.Value.is_null() {
                let _ = CloseHandle(h);
                return None;
            }
            Some(Self { h, p: v.Value as *mut Block })
        }
    }

    pub fn write(&self, s: &Status) {
        unsafe {
            let b = &mut *self.p;
            let q = b.seq.load(Ordering::Relaxed) | 1;
            b.seq.store(q, Ordering::Relaxed);
            fence(Ordering::SeqCst);
            let r = &mut b.raw;
            r.state = s.state as u32 | s.modes << 8;
            r.buffer_secs = s.buffer_secs;
            r.fps_x10 = (s.fps * 10.0) as u32;
            r.dropped = s.dropped;
            r.clips = s.clips;
            r.width = s.width;
            r.height = s.height;
            r.record_secs = s.record_secs;
            put(&mut r.game, &s.game);
            put(&mut r.error, &s.error);
            put(&mut r.encoder, &s.encoder);
            fence(Ordering::SeqCst);
            b.seq.store(q.wrapping_add(1), Ordering::Relaxed);
        }
    }

    pub fn read(&self) -> Status {
        unsafe {
            let mut raw = std::ptr::read_volatile(&(*self.p).raw);
            for _ in 0..100 {
                let a = (*self.p).seq.load(Ordering::SeqCst);
                raw = std::ptr::read_volatile(&(*self.p).raw);
                fence(Ordering::SeqCst);
                if a & 1 == 0 && (*self.p).seq.load(Ordering::SeqCst) == a {
                    break;
                }
                std::thread::yield_now();
            }
            Status {
                state: match raw.state & 0xFF {
                    1 => State::Buffering,
                    2 => State::Recording,
                    3 => State::Disabled,
                    _ => State::Idle,
                },
                buffer_secs: raw.buffer_secs,
                fps: raw.fps_x10 as f32 / 10.0,
                dropped: raw.dropped,
                clips: raw.clips,
                modes: raw.state >> 8,
                width: raw.width,
                height: raw.height,
                record_secs: raw.record_secs,
                game: from_wide(&raw.game),
                error: from_wide(&raw.error),
                encoder: from_wide(&raw.encoder),
            }
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.p as _ });
            let _ = CloseHandle(self.h);
        }
    }
}

/// Aynı işi yapan ikinci süreci engeller. Pencere aramak yetmez: art arda iki açılışta ilkinin penceresi henüz yoktur.
/// `seen`: diğer süreç hazır. Yalnız kalındıysa `true`; kilit süreç kapanana dek bırakılmaz.
pub fn alone(what: &str, seen: impl Fn() -> bool) -> bool {
    unsafe {
        let Ok(m) = CreateMutexW(None, false, &name(&format!("Local\\RustMoment{what}"))) else { return !seen() };
        for _ in 0..150 {
            if matches!(WaitForSingleObject(m, 100), WAIT_OBJECT_0 | WAIT_ABANDONED) {
                break;
            }
            if seen() {
                return false;
            }
        }
    }
    // Kilidi tanımayan eski sürüm de açık olabilir
    !seen()
}

pub fn daemon_window() -> Option<HWND> {
    unsafe { FindWindowW(&daemon_class(), PCWSTR::null()).ok().filter(|h| !h.is_invalid()) }
}

pub fn send(cmd: Cmd) -> bool {
    daemon_window().is_some_and(|h| unsafe { PostMessageW(Some(h), CMD, WPARAM(cmd as usize), LPARAM(0)).is_ok() })
}
