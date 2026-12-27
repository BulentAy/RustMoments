//! Oyun üstü bildirim: tıklamayı geçiren küçük pencere + kısa ses. Kayda girmez.
use crate::util::wide;
use std::cell::{Cell, RefCell};
use std::sync::OnceLock;
use std::time::Instant;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

thread_local!(static TEXT: RefCell<(String, String, bool)> = const { RefCell::new((String::new(), String::new(), false)) });
const TIMER: usize = 7;
/// Kayarak giriş ve çıkış süresi, ekranda kalma süresi (ms)
const SLIDE: u32 = 200;
const STAY: u32 = 2800;
// Beliriş anı ve son konumu
thread_local!(static ANIM: Cell<(Option<Instant>, i32, i32)> = const { Cell::new((None, 0, 0)) });

/// Animasyonun o anki karesini uygular; sıradaki kareye kalan süreyi döndürür.
unsafe fn frame(h: HWND) -> Option<u32> {
    let (at, x, y) = ANIM.get();
    let ms = at?.elapsed().as_millis() as u32;
    let k = (ms.min(STAY.saturating_sub(ms)) as f32 / SLIDE as f32).clamp(0.0, 1.0);
    let k = 1.0 - (1.0 - k).powi(3);
    let _ = SetLayeredWindowAttributes(h, COLORREF(0), (245.0 * k) as u8, LWA_ALPHA);
    let _ = SetWindowPos(h, None, x + (20.0 * (1.0 - k)) as i32, y, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER);
    // Beklerken zamanlayıcı boşa çalışmaz
    (ms < STAY).then(|| if (SLIDE..STAY - SLIDE).contains(&ms) { STAY - SLIDE - ms } else { 15 })
}

pub struct Toast(HWND);

fn rgb(r: u32, g: u32, b: u32) -> COLORREF {
    COLORREF(r | g << 8 | b << 16)
}

unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_TIMER => {
            match frame(h) {
                Some(ms) => {
                    SetTimer(Some(h), TIMER, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(h), TIMER);
                    let _ = ShowWindow(h, SW_HIDE);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(h, &mut r);
            let s = GetDpiForWindow(h) as f32 / 96.0;
            let px = |v: f32| (v * s) as i32;
            TEXT.with_borrow(|(t, sub, err)| {
                let bg = CreateSolidBrush(rgb(43, 45, 49));
                FillRect(dc, &r, bg);
                let bar = CreateSolidBrush(if *err { rgb(237, 66, 69) } else { rgb(88, 101, 242) });
                FillRect(dc, &RECT { right: px(5.0), ..r }, bar);
                SetBkMode(dc, TRANSPARENT);
                for (txt, size, weight, col, y) in [(t, 16.0, 600, rgb(242, 244, 245), 12.0), (sub, 13.0, 400, rgb(168, 173, 184), 36.0)] {
                    // Boş dilimin işaretçisi geçersizdir; DrawTextW onu okumaya kalkıp çöker
                    if txt.is_empty() {
                        continue;
                    }
                    let f = CreateFontW(-px(size), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
                    let old = SelectObject(dc, f.into());
                    SetTextColor(dc, col);
                    let mut rc = RECT { left: px(20.0), top: px(y), right: r.right - px(14.0), bottom: r.bottom };
                    let mut b: Vec<u16> = txt.encode_utf16().collect();
                    DrawTextW(dc, &mut b, &mut rc, DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
                    SelectObject(dc, old);
                    let _ = DeleteObject(f.into());
                }
                let _ = DeleteObject(bg.into());
                let _ = DeleteObject(bar.into());
            });
            let _ = EndPaint(h, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, m, wp, lp),
    }
}

impl Toast {
    pub fn new(inst: HINSTANCE) -> Self {
        unsafe {
            let class = w!("RustMomentToast");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst, lpszClassName: class, ..Default::default() });
            let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let h = CreateWindowExW(ex, class, PCWSTR::null(), WS_POPUP, 0, 0, 10, 10, None, None, Some(inst), None).unwrap_or_default();
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 240, LWA_ALPHA);
            let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND as *const _ as _, 4);
            let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
            Self(h)
        }
    }

    pub fn show(&self, title: &str, sub: &str, err: bool) {
        unsafe {
            TEXT.with_borrow_mut(|t| *t = (title.into(), sub.into(), err));
            let fg = GetForegroundWindow();
            let mon = if fg.is_invalid() { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) } else { MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY) };
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let r = mi.rcMonitor;
            let _ = SetWindowPos(self.0, Some(HWND_TOPMOST), r.left + 24, r.top + 24, 10, 10, SWP_NOACTIVATE);
            let s = GetDpiForWindow(self.0) as f32 / 96.0;
            let (w, h) = ((330.0 * s) as i32, (66.0 * s) as i32);
            let x = if std::env::var_os("RUSTMOMENT_BACKGROUND").is_some() { -8000 } else { r.right - w - 24 };
            ANIM.set((Some(Instant::now()), x, r.top + 24));
            let _ = SetLayeredWindowAttributes(self.0, COLORREF(0), 0, LWA_ALPHA);
            let _ = SetWindowPos(self.0, Some(HWND_TOPMOST), x + 20, r.top + 24, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(self.0), None, true);
            SetTimer(Some(self.0), TIMER, 15, None);
        }
    }
}

/// İki notalı kısa "klip" sesi; dosya yerine ilk kullanımda üretilir.
pub fn chime() {
    static WAV: OnceLock<Vec<u8>> = OnceLock::new();
    let wav = WAV.get_or_init(|| {
        let n = 24000 * 22 / 100;
        let mut pcm = Vec::with_capacity(n * 2);
        for i in 0..n {
            let t = i as f32 / 24000.0;
            let note = |f: f32, at: f32| if t < at { 0.0 } else { let u = t - at; (u * f * std::f32::consts::TAU).sin() * (-u * 22.0).exp() * (u * 400.0).min(1.0) };
            pcm.extend((((note(880.0, 0.0) + note(1318.5, 0.07)) * 0.22 * 32767.0) as i16).to_le_bytes());
        }
        let mut w = b"RIFF".to_vec();
        w.extend((36 + pcm.len() as u32).to_le_bytes());
        w.extend(b"WAVEfmt ");
        w.extend(16u32.to_le_bytes());
        w.extend([1, 0, 1, 0]);
        w.extend(24000u32.to_le_bytes());
        w.extend(48000u32.to_le_bytes());
        w.extend([2, 0, 16, 0]);
        w.extend(b"data");
        w.extend((pcm.len() as u32).to_le_bytes());
        w.extend(pcm);
        w
    });
    unsafe {
        let _ = PlaySoundW(PCWSTR(wav.as_ptr() as _), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

pub fn message_box(text: &str) {
    let t = wide(text);
    unsafe {
        MessageBoxW(None, PCWSTR(t.as_ptr()), w!("RustMoments"), MB_ICONERROR);
    }
}
