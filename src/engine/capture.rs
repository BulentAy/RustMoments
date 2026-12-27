//! Windows Graphics Capture → GPU'da NV12 → donanım encoder. Kareler sistem belleğine hiç inmez.
use super::encoder::{EncoderCfg, VideoEncoder};
use super::gpu::{adapter_for_monitor, fit, Converter, Gpu};
use super::screen::{wide_width, Screen};
use super::recorder::{Sink, Stats, Target};
use crate::config::Config;
use crate::util::{log, now_100ns, Ctx, Res};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Arc, Mutex};
use windows::core::{factory, Interface};
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{CloseHandle, HWND, POINT, RECT};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{ClientToScreen, HMONITOR};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow};

/// Pencere çerçevesi hariç, yakalanan görüntü içindeki istemci alanı.
fn client_crop(hwnd: HWND, content: (i32, i32)) -> RECT {
    let full = RECT { left: 0, top: 0, right: content.0, bottom: content.1 };
    unsafe {
        let mut fr = RECT::default();
        let mut cr = RECT::default();
        let mut o = POINT::default();
        if hwnd.is_invalid()
            || DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut fr as *mut _ as _, 16).is_err()
            || GetClientRect(hwnd, &mut cr).is_err()
            || !ClientToScreen(hwnd, &mut o).as_bool()
        {
            return full;
        }
        let r = RECT {
            left: (o.x - fr.left).clamp(0, content.0),
            top: (o.y - fr.top).clamp(0, content.1),
            right: (o.x - fr.left + cr.right).clamp(0, content.0),
            bottom: (o.y - fr.top + cr.bottom).clamp(0, content.1),
        };
        if r.right - r.left < 64 || r.bottom - r.top < 64 {
            return full;
        }
        // Tek sayılı boyutta (ör. 1081) ölçekleyip bulanıklaştırmak yerine bir pikseli at
        RECT { right: r.right - (r.right - r.left) % 2, bottom: r.bottom - (r.bottom - r.top) % 2, ..r }
    }
}

/// Görüntü bu süre hiç değişmediyse (oyun arkada, yükleme takıldı, boş masaüstü) her karede
/// yeniden sıkıştırmak yerine seyrek kare yeter; ilk değişiklikte tam hıza dönülür.
const STILL: i64 = 2_500_000;
const STILL_STEP: i64 = 1_000_000;

/// Bu kare sıkıştırılmalı mı: `fresh` gönderilmemiş yeni görüntü var, `changed` son değişiklik, `sent` son gönderilen
fn worth_sending(now: i64, fresh: bool, changed: i64, sent: i64) -> bool {
    fresh || now - changed < STILL || now - sent >= STILL_STEP
}

/// Oyundan başka bir programa geçildi mi
fn behind(t: &Target) -> bool {
    // Denemelerde odağı almayan örnek oyun önde sayılır
    #[cfg(feature = "uitest")]
    if std::env::var_os("RUSTMOMENT_ONDE").is_some() {
        return false;
    }
    unsafe {
        let f = GetForegroundWindow();
        let mut pid = 0;
        t.hwnd != 0 && f.0 as isize != t.hwnd && {
            GetWindowThreadProcessId(f, Some(&mut pid));
            pid != t.pid
        }
    }
}

fn output_size(src: (i32, i32), height: u32) -> (u32, u32) {
    let (w, h) = (src.0.max(64) as f64, src.1.max(64) as f64);
    let mut s = if height > 0 && h > height as f64 { height as f64 / h } else { 1.0 };
    // H.264 donanım sınırı
    s = s.min(4096.0 / w).min(2304.0 / h);
    let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(64);
    (even(w * s), even(h * s))
}

/// Kaydın boyutu; `wide`: kare 16:9'a uzatılacak
fn record_size(crop: &RECT, wide: bool, height: u32) -> (u32, u32) {
    let (w, h) = (crop.right - crop.left, crop.bottom - crop.top);
    output_size((if wide { wide_width(h as f64).round() as i32 } else { w }, h), height)
}

pub fn run(t: &Target, cfg: &Config, sink: Arc<Mutex<Sink>>, stats: &Stats, stop: &AtomicBool) -> Res<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let hwnd = HWND(t.hwnd as _);
        let gpu = Gpu::new(adapter_for_monitor(HMONITOR(t.monitor as _)))?;
        let dxgi: IDXGIDevice = gpu.dev.cast().ctx("DXGI")?;
        let _ = dxgi.SetGPUThreadPriority(7);
        let d3d: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi).ctx(tr!("WinRT aygıtı", "WinRT device"))?.cast().ctx(tr!("WinRT aygıtı", "WinRT device"))?;

        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ctx(tr!("ekran yakalama desteklenmiyor", "screen capture is not supported"))?;
        let item: GraphicsCaptureItem = if t.hwnd != 0 { interop.CreateForWindow(hwnd) } else { interop.CreateForMonitor(HMONITOR(t.monitor as _)) }.ctx(tr!("yakalama başlatılamadı", "could not start capture"))?;
        let mut size = item.Size().ctx(tr!("boyut", "size"))?;
        let fmt = DirectXPixelFormat::B8G8R8A8UIntNormalized;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, fmt, 3, size).ctx(tr!("kare havuzu", "frame pool"))?;
        let ses = pool.CreateCaptureSession(&item).ctx(tr!("yakalama oturumu", "capture session"))?;
        let _ = ses.SetIsCursorCaptureEnabled(cfg.cursor);
        let _ = ses.SetIsBorderRequired(false);
        let step = 10_000_000 / cfg.fps as i64;
        // Yüksek Hz ekranlarda DWM'in gereksiz kopya üretmesini engeller
        let _ = ses.SetMinUpdateInterval(TimeSpan { Duration: step / 2 });

        let mut crop = client_crop(hwnd, (size.Width, size.Height));
        let mut screen = Screen::default();
        let mut stretches = |c: &RECT| cfg.stretch && screen.stretches(hwnd, HMONITOR(t.monitor as _), (c.right - c.left, c.bottom - c.top));
        let mut wide = stretches(&crop);
        let out = record_size(&crop, wide, cfg.height);
        let mut enc = VideoEncoder::new(&gpu, &EncoderCfg { codec: cfg.codec, width: out.0, height: out.1, fps: cfg.fps, bitrate: cfg.bitrate_mbps * 1_000_000, offline: false })?;
        stats.width.store(out.0, Relaxed);
        stats.height.store(out.1, Relaxed);
        *stats.encoder.lock().unwrap() = format!("{} · {}", gpu.name, if cfg.codec == crate::config::Codec::H264 { "H.264" } else { "HEVC" });
        sink.lock().unwrap().set_size(out.0, out.1);
        ses.StartCapture().ctx(tr!("yakalama başlatılamadı", "could not start capture"))?;
        log(&format!("yakalama: {}x{} → {}x{}{} @{} | {}", size.Width, size.Height, out.0, out.1, if wide { " (uzatıldı)" } else { "" }, cfg.fps, enc.name));

        let timer = CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).ctx(tr!("zamanlayıcı", "timer"))?;
        let mut conv: Option<Converter> = None;
        let mut last: Option<(Direct3D11CaptureFrame, ID3D11Texture2D)> = None;
        let start = now_100ns();
        let (mut tick, mut sent, mut mark, mut mark_sent) = (0i64, 0u64, start, 0u64);
        let mut mismatch = 0;
        // Oyuna dönerken ekran modu pencereden geç oturur; uzatma ancak iki denetim üst üste "dar değil" derse bırakılır
        let (mut flat, mut recheck) = (0, 0i64);
        let (mut fresh, mut changed, mut last_sent) = (false, start, start);

        let result = (|| -> Res<()> {
            while !stop.load(Relaxed) {
                tick += 1;
                let due = start + (tick as i128 * 10_000_000 / cfg.fps as i128) as i64;
                let now = now_100ns();
                if due > now {
                    let rel = -(due - now);
                    if SetWaitableTimer(timer, &rel, 0, None, None, false).is_ok() {
                        WaitForSingleObject(timer, 100);
                    }
                } else if now - due > step * 4 {
                    // Sistem takıldıysa kaçan kareleri kovalamaya çalışma
                    let behind = (now - due) / step;
                    tick += behind;
                    stats.dropped.fetch_add(behind as u32, Relaxed);
                    continue;
                }

                {
                    let push = |p: super::encoder::Packet, params: &[Vec<u8>]| sink.lock().unwrap().video(p.data, p.pts, step, p.key, params);
                    let mut err = Ok(());
                    enc.poll(&mut |p, params| {
                        if err.is_ok() {
                            err = push(p, params);
                        }
                    })?;
                    err?;
                }

                if t.hwnd != 0 && tick % 30 == 0 && !IsWindow(Some(hwnd)).as_bool() {
                    return Ok(());
                }
                // Oyun arkadayken son görüntüsü bekler; küçülen ya da kararan pencere kayda girmez
                let away = last.is_some() && behind(t);
                while let Some(f) = (!away).then(|| pool.TryGetNextFrame().ok()).flatten() {
                    let a: IDirect3DDxgiInterfaceAccess = f.Surface().ctx(tr!("kare", "frame"))?.cast().ctx(tr!("kare", "frame"))?;
                    let tex: ID3D11Texture2D = a.GetInterface().ctx(tr!("kare", "frame"))?;
                    if let Some((old, _)) = last.replace((f, tex)) {
                        let _ = old.Close();
                    }
                    (fresh, changed) = (true, due);
                }
                let Some((f, tex)) = &last else { continue };

                let cs = f.ContentSize().ctx(tr!("kare", "frame"))?;
                if away {
                    mismatch = 0;
                } else if tick % 30 == 0 || tick == recheck {
                    let was = (std::mem::replace(&mut crop, client_crop(hwnd, (cs.Width, cs.Height))), wide);
                    let now = stretches(&crop);
                    flat = if now { 0 } else { flat + 1 };
                    wide = now || wide && flat < 2;
                    fresh |= was != (crop, wide);
                    let min = t.hwnd != 0 && IsIconic(hwnd).as_bool();
                    let want = record_size(&crop, wide, cfg.height);
                    mismatch = if want != out && !min { mismatch + 1 } else { 0 };
                    if mismatch * 30 > cfg.fps as i64 * 2 {
                        stats.restart.store(true, Release);
                    }
                }

                if !worth_sending(due, fresh, changed, last_sent) {
                    // Önceki kare ekranda kalıyor; eksik sayılmaz
                    sent += 1;
                } else if !enc.ready() {
                    stats.dropped.fetch_add(1, Relaxed);
                } else if let Some((s, nv12, sub)) = enc.frame() {
                    let mut d = Default::default();
                    tex.GetDesc(&mut d);
                    let ins = (d.Width, d.Height);
                    if conv.as_ref().is_none_or(|c| c.in_size != ins) {
                        conv = Some(Converter::new(&gpu, ins, DXGI_FORMAT_B8G8R8A8_UNORM, out, DXGI_FORMAT_NV12)?);
                    }
                    let src = RECT { left: crop.left.min(ins.0 as i32 - 2), top: crop.top.min(ins.1 as i32 - 2), right: crop.right.min(ins.0 as i32), bottom: crop.bottom.min(ins.1 as i32) };
                    // Süren kayıtta çözünürlük değişirse de görüntü ekrandaki gibi kalır
                    let (sw, sh) = ((src.right - src.left) as u32, (src.bottom - src.top) as u32);
                    let dst = fit((if wide { wide_width(sh as f64).round() as u32 } else { sw }, sh), out);
                    conv.as_mut().unwrap().blt(tex, 0, &nv12, sub, src, dst)?;
                    enc.submit(&s, due, step)?;
                    sent += 1;
                    (fresh, last_sent) = (false, due);
                } else {
                    stats.dropped.fetch_add(1, Relaxed);
                }

                if (cs.Width, cs.Height) != (size.Width, size.Height) && cs.Width > 0 && cs.Height > 0 {
                    size = cs;
                    if let Some((old, _)) = last.take() {
                        let _ = old.Close();
                    }
                    conv = None;
                    pool.Recreate(&d3d, fmt, 3, size).ctx(tr!("kare havuzu", "frame pool"))?;
                    crop = client_crop(hwnd, (cs.Width, cs.Height));
                    wide = stretches(&crop);
                    recheck = tick + 6;
                }
                if due - mark >= 10_000_000 {
                    stats.fps_x10.store(((sent - mark_sent) as f64 * 1e8 / (due - mark) as f64).round() as u32, Relaxed);
                    (mark, mark_sent) = (due, sent);
                }
            }
            Ok(())
        })();
        if let Some((f, _)) = last.take() {
            let _ = f.Close();
        }
        let _ = ses.Close();
        let _ = pool.Close();
        let _ = CloseHandle(timer);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn still_picture_is_sent_rarely() {
        let step = 166_667;
        let (mut changed, mut sent, mut n) = (0, 0, [0; 3]);
        for i in 1..=900i64 {
            let t = i * step;
            // 5 sn 30 kare/sn oyun, 5 sn duran görüntü, 5 sn 60 kare/sn oyun
            let part = ((i - 1) / 300) as usize;
            let fresh = match part { 0 => i % 2 == 0, 1 => false, _ => true };
            if fresh {
                changed = t;
            }
            if worth_sending(t, fresh, changed, sent) {
                sent = t;
                n[part] += 1;
            }
        }
        // Yavaş oyunda bile kare hızı sabit kalır; yalnızca gerçekten duran görüntü seyrekleşir
        assert_eq!((n[0], n[2]), (300, 300));
        assert!((50..=70).contains(&n[1]), "{n:?}");
    }
}
