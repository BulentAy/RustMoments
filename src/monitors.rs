//! Takılı monitörler ve tüm ekran kaydı için seçilen.
use crate::util::from_wide;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::*;

#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// Bilgisayar yeniden açılınca da değişmeyen aygıt yolu; ayara bu yazılır
    pub id: String,
    /// Üreticinin verdiği ad; dizüstü ekranında boş olabilir
    pub name: String,
    pub handle: isize,
    /// Masaüstündeki yeri (x, y, en, boy)
    pub at: (i32, i32, i32, i32),
    pub primary: bool,
}

impl Monitor {
    /// `n`, listedeki sırası
    pub fn label(&self, n: usize) -> String {
        if self.name.is_empty() { trf!("Monitör {}", "Monitor {}", n + 1) } else { format!("{} · {}", n + 1, self.name) }
    }
}

fn info(h: HMONITOR) -> Option<MONITORINFOEXW> {
    let mut m = MONITORINFOEXW::default();
    m.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    unsafe { GetMonitorInfoW(h, &mut m.monitorInfo) }.as_bool().then_some(m)
}

/// (Windows'un ekran adı, aygıt yolu, görünen ad)
fn names() -> Vec<(String, String, String)> {
    let mut out = vec![];
    unsafe {
        let (mut np, mut nm) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return out;
        }
        let (mut p, mut m) = (vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize], vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize]);
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, p.as_mut_ptr(), &mut nm, m.as_mut_ptr(), None).is_err() {
            return out;
        }
        for p in &p[..np as usize] {
            let mut s = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            s.header = DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, size: std::mem::size_of_val(&s) as u32, adapterId: p.sourceInfo.adapterId, id: p.sourceInfo.id };
            let mut t = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            t.header = DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, size: std::mem::size_of_val(&t) as u32, adapterId: p.targetInfo.adapterId, id: p.targetInfo.id };
            if DisplayConfigGetDeviceInfo(&mut s.header) == 0 && DisplayConfigGetDeviceInfo(&mut t.header) == 0 {
                out.push((from_wide(&s.viewGdiDeviceName), from_wide(&t.monitorDevicePath), from_wide(&t.monitorFriendlyDeviceName).trim().to_string()));
            }
        }
    }
    out
}

/// Takılı monitörler: önce ana monitör, ardından soldan sağa.
pub fn list() -> Vec<Monitor> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> windows::core::BOOL {
        (*(l.0 as *mut Vec<HMONITOR>)).push(h);
        true.into()
    }
    let mut all: Vec<HMONITOR> = vec![];
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut all as *mut _ as isize));
    }
    let names = names();
    let mut v: Vec<Monitor> = all.into_iter().filter_map(|h| {
        let m = info(h)?;
        let (dev, r) = (from_wide(&m.szDevice), m.monitorInfo.rcMonitor);
        let (id, name) = names.iter().find(|n| n.0 == dev).map_or((dev, String::new()), |n| (n.1.clone(), n.2.clone()));
        Some(Monitor { id, name, handle: h.0 as isize, at: (r.left, r.top, r.right - r.left, r.bottom - r.top), primary: m.monitorInfo.dwFlags & 1 != 0 })
    }).collect();
    v.sort_by_key(|m| (!m.primary, m.at.0, m.at.1));
    v
}

/// Ayardaki monitör; seçilmemişse ya da takılı değilse ana monitör.
pub fn pick<'a>(list: &'a [Monitor], id: &str) -> Option<&'a Monitor> {
    list.iter().find(|m| m.id == id).or_else(|| list.iter().find(|m| m.primary)).or(list.first())
}

pub fn chosen(id: &str) -> isize {
    let main = || unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) }.0 as isize;
    if id.is_empty() { main() } else { pick(&list(), id).map_or_else(main, |m| m.handle) }
}

/// İkisi aynı ekran mı. Çözünürlük değişince numara yenilenebilir; o zaman ekranın adına bakılır.
/// Artık bulunmayan ekran için karar verilmez, yakalama kendisi biter.
pub fn same(a: isize, b: isize) -> bool {
    let name = |h: isize| info(HMONITOR(h as _)).map(|m| m.szDevice);
    a == b || name(a).is_none_or(|n| Some(n) == name(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_monitor_falls_back_to_primary() {
        let m = |id: &str, primary| Monitor { id: id.into(), name: String::new(), handle: 0, at: (0, 0, 1920, 1080), primary };
        let v = [m("a", false), m("b", true), m("c", false)];
        assert_eq!(pick(&v, "c").unwrap().id, "c");
        assert_eq!(pick(&v, "").unwrap().id, "b");
        assert_eq!(pick(&v, "takili degil").unwrap().id, "b");
        assert!(pick(&[], "a").is_none());
    }
}
