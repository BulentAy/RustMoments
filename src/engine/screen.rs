//! Ekranın o anki ve asıl çözünürlüğü: dar çözünürlükte oynanan oyun ekranda 16:9'a uzar, yakalanan kare uzamaz.
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND};
use windows::Win32::Graphics::Gdi::*;

/// Bundan dar görüntü (3:2, 4:3, 5:4, 16:10 …) uzatılabilir
const NARROW: f64 = 1.7;

pub fn is_narrow(w: u32, h: u32) -> bool {
    // Kare ve dikey görüntü zaten başka amaçlıdır
    h > 0 && (1.1..NARROW).contains(&(w as f64 / h as f64))
}

fn is_wide(w: u32, h: u32) -> bool {
    h > 0 && (NARROW..1.86).contains(&(w as f64 / h as f64))
}

/// Aynı yükseklikte 16:9 genişlik
pub fn wide_width(h: f64) -> f64 {
    h * 16.0 / 9.0
}

/// Yalnızca 16:9 ekran dar bir çözünürlükteyken ve görüntü ekranı kaplıyorken uzatılır; penceredeki 4:3 oyun olduğu gibi kalır.
fn stretched(src: (i32, i32), screen: (i32, i32), native: (u32, u32)) -> bool {
    is_narrow(screen.0.max(0) as u32, screen.1.max(0) as u32) && is_wide(native.0, native.1) && src.0 >= screen.0 - 2 && src.1 >= screen.1 - 2
}

#[derive(Default)]
pub struct Screen {
    /// Son sorulan ekran ve asıl çözünürlüğü; sorgu ucuz değildir
    known: Option<(isize, (u32, u32))>,
}

impl Screen {
    /// Yakalanan `src` boyutundaki görüntü ekranda 16:9'a uzamış mı görünüyor
    pub fn stretches(&mut self, hwnd: HWND, monitor: HMONITOR, src: (i32, i32)) -> bool {
        unsafe {
            let m = if hwnd.is_invalid() { monitor } else { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut i = MONITORINFOEXW::default();
            i.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if !GetMonitorInfoW(m, &mut i as *mut _ as _).as_bool() {
                return false;
            }
            let r = i.monitorInfo.rcMonitor;
            #[allow(unused_mut)]
            let mut now = (r.right - r.left, r.bottom - r.top);
            // Denemeler ekranın çözünürlüğünü değiştirmeden dar ekranı taklit eder
            #[cfg(feature = "uitest")]
            if let Some((w, h)) = std::env::var("RUSTMOMENT_EKRAN").ok().and_then(|s| s.split_once('x').and_then(|(w, h)| w.parse().ok().zip(h.parse().ok()))) {
                now = (w, h);
            }
            if !is_narrow(now.0.max(0) as u32, now.1.max(0) as u32) {
                return false;
            }
            let native = match self.known {
                Some((k, n)) if k == m.0 as isize => n,
                _ => {
                    // Ekran modu değişirken sorgu başarısız olabilir; sonraki denetimde yeniden sorulur
                    let Some(n) = native(&i.szDevice) else { return false };
                    crate::util::log(&format!("dar çözünürlük: ekran {}x{}, asıl {}x{}", now.0, now.1, n.0, n.1));
                    self.known = Some((m.0 as isize, n));
                    n
                }
            };
            stretched(src, now, native)
        }
    }
}

/// Ekranın kendi (üreticinin önerdiği) çözünürlüğü
fn native(device: &[u16; 32]) -> Option<(u32, u32)> {
    unsafe {
        let (mut np, mut nm) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) != ERROR_SUCCESS {
            return None;
        }
        paths[..np as usize].iter().find_map(|p| {
            let mut s = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            s.header = DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, size: std::mem::size_of_val(&s) as u32, adapterId: p.sourceInfo.adapterId, id: p.sourceInfo.id };
            if DisplayConfigGetDeviceInfo(&mut s as *mut _ as _) != 0 || s.viewGdiDeviceName != *device {
                return None;
            }
            let mut t = DISPLAYCONFIG_TARGET_PREFERRED_MODE::default();
            t.header = DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_PREFERRED_MODE, size: std::mem::size_of_val(&t) as u32, adapterId: p.targetInfo.adapterId, id: p.targetInfo.id };
            (DisplayConfigGetDeviceInfo(&mut t as *mut _ as _) == 0).then_some((t.width, t.height))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretches_only_full_screen_narrow_modes() {
        let hd = (1920, 1080);
        for s in [(1568, 1080), (1440, 1080), (1280, 960), (1280, 1024), (1680, 1050)] {
            assert!(stretched(s, s, hd), "{s:?}");
        }
        // Asıl çözünürlükte pencerede 4:3 oyun; dar modda ekranı kaplamayan pencere
        assert!(!stretched((1440, 1080), (1920, 1080), hd));
        assert!(!stretched((1024, 768), (1440, 1080), hd));
        // 16:10, ultra geniş ve dikey ekran; bilinmeyen asıl çözünürlük
        assert!(!stretched((1920, 1200), (1920, 1200), (1920, 1200)));
        assert!(!stretched((2560, 1080), (2560, 1080), (3440, 1440)));
        assert!(!stretched((1080, 1920), (1080, 1920), hd));
        assert!(!stretched((1568, 1080), (1568, 1080), (0, 0)));
    }

    #[test]
    fn wide_copy_stays_automatic() {
        use crate::engine::recorder::{is_auto, AUTO, WIDE};
        assert!(is_auto(&format!("X{}{WIDE}", AUTO[0])) && is_auto(&format!("X{}{WIDE} (2)", AUTO[1])) && is_auto(&format!("X{} (2)", AUTO[0])));
        assert!(!is_auto(&format!("X{WIDE}")));
    }

    #[test]
    fn asks_windows_for_native_size() {
        unsafe {
            let m = MonitorFromPoint(Default::default(), MONITOR_DEFAULTTOPRIMARY);
            let mut i = MONITORINFOEXW::default();
            i.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            // Ekransız makinede sorulacak bir şey yok
            if GetMonitorInfoW(m, &mut i as *mut _ as _).as_bool() {
                let n = native(&i.szDevice);
                println!("asıl çözünürlük {n:?}");
                assert!(n.is_none_or(|n| n.0 >= 640 && n.1 >= 480));
            }
        }
    }
}
