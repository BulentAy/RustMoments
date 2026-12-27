//! SteelSeries Aerox 3 Wireless: DPI, polling hızı ve ışık. SteelSeries GG gerekmez.
//! Komutlar rivalcfg projesinin (WTFPL) çözdüğü protokoldendir. DPI ve polling farenin hafızasında kalır;
//! renkler kalmaz, bu yüzden fare her açıldığında kayıt servisi onları yeniden gönderir.
use crate::config::{Light, MouseConfig};
use crate::util::{config_dir, from_wide, log, Ctx, Res};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::{CreateEventW, ResetEvent};
use windows::Win32::System::IO::*;

pub const POLLING: [u32; 4] = [125, 250, 500, 1000];
pub const DPI_MIN: u32 = 100;
pub const DPI_MAX: u32 = 18000;
pub const DPI_LEVELS: usize = 5;

/// (ürün kimliği, kablosuz alıcı mı); kablo takılıyken alıcı da görünür, kablo önce denenir
const MODELS: [(&str, bool); 4] = [("183a", false), ("187a", false), ("1838", true), ("1878", true)];
/// Alıcı üzerinden giden komutların işareti
const WIRELESS: u8 = 0x40;
const BATTERY: u8 = 0x92;
const POLL: u8 = 0x2B;
/// Polling hızı değişince fare yaklaşık bir buçuk saniye kopar
const RELINK: Duration = Duration::from_secs(5);
/// Ayarları farenin hafızasına yazar
const SAVE: u8 = 0x11;
/// Yanıt 10-20 ms'de gelir. Başka bir program da fareyle konuşuyorsa yanıtlar kaybolabilir, soru yinelenir
const REPLY: Duration = Duration::from_millis(60);
const TRIES: usize = 8;
/// Fareyi boğmamak için komutlar arası bekleme
const GAP: Duration = Duration::from_millis(50);
/// Farenin açılıp açılmadığına bakma aralığı
const EVERY: Duration = Duration::from_secs(5);
/// İki bakış arasında kapanıp açılan fare (ya da uyuyup uyanan bilgisayar) fark edilmez; renkler bu arayla tazelenir
const REFRESH: Duration = Duration::from_secs(20);

/// TrueMove Air algılayıcısının 100'er adımlık DPI kodları (100, 200, … 18000)
#[rustfmt::skip]
const DPI: [u8; 180] = [
    0x00, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x10, 0x11, 0x12, 0x13, 0x14, 0x16, 0x17,
    0x18, 0x19, 0x1A, 0x1B, 0x1D, 0x1E, 0x1F, 0x20, 0x21, 0x23, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x2C, 0x2D, 0x2E, 0x2F,
    0x30, 0x32, 0x33, 0x34, 0x35, 0x36, 0x38, 0x39, 0x3A, 0x3B, 0x3C, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x44, 0x45, 0x46, 0x47,
    0x48, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x50, 0x51, 0x52, 0x53, 0x54, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x5C, 0x5D, 0x5E, 0x5F,
    0x60, 0x62, 0x63, 0x64, 0x65, 0x66, 0x68, 0x69, 0x6A, 0x6B, 0x6C, 0x6E, 0x6F, 0x70, 0x71, 0x72, 0x74, 0x75, 0x76, 0x77,
    0x78, 0x7A, 0x7B, 0x7C, 0x7D, 0x7E, 0x80, 0x81, 0x82, 0x83, 0x84, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x8C, 0x8D, 0x8E, 0x8F,
    0x90, 0x92, 0x93, 0x94, 0x95, 0x96, 0x98, 0x99, 0x9A, 0x9B, 0x9C, 0x9E, 0x9F, 0xA0, 0xA1, 0xA2, 0xA4, 0xA5, 0xA6, 0xA7,
    0xA8, 0xAA, 0xAB, 0xAC, 0xAD, 0xAE, 0xB0, 0xB1, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xBB, 0xBC, 0xBD,
    0xBF, 0xC0, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCC, 0xCD, 0xCF, 0xD0, 0xD1, 0xD2, 0xD3, 0xD5, 0xD6,
];

fn dpi_code(dpi: u32) -> u8 {
    DPI[(dpi.clamp(DPI_MIN, DPI_MAX) / 100 - 1) as usize]
}

fn lights(c: &MouseConfig) -> Vec<Vec<u8>> {
    let zones = |k: [[u8; 3]; 3]| (0u8..).zip(k).map(|(z, [r, g, b])| vec![0x21, 0x01, z, r, g, b]).collect();
    let mut v: Vec<Vec<u8>> = match c.light {
        Light::Rainbow => vec![vec![0x22, 0xFF]],
        Light::Fixed => zones(c.colors),
        Light::Off => zones([[0; 3]; 3]),
    };
    let [r, g, b] = c.react_color;
    v.push(if c.react { vec![0x26, 1, 0, r, g, b] } else { vec![0x26, 0, 0, 0, 0, 0] });
    v
}

/// Farenin kapanınca unuttuğu ışıklar. Gökkuşağı hafızadan başlar, yinelenirse baştan sarar
fn forgotten(c: &MouseConfig) -> Vec<Vec<u8>> {
    if c.light != Light::Fixed && !c.react {
        return vec![];
    }
    lights(c).into_iter().filter(|x| x[0] != 0x22).collect()
}

/// Farenin hafızasına yazılacak değişiklikler. DPI yalnızca değişince gönderilir: komut ilk kademeye döndürür.
fn changes(old: Option<&MouseConfig>, c: &MouseConfig) -> Vec<Vec<u8>> {
    let mut v = vec![];
    if old.is_none_or(|o| o.polling != c.polling) {
        v.push(vec![POLL, POLLING.iter().rev().position(|&p| p == c.polling).unwrap_or(0) as u8]);
    }
    if old.is_none_or(|o| o.dpi != c.dpi) {
        let mut d = vec![0x2D, c.dpi.len() as u8, 0];
        d.extend(c.dpi.iter().map(|&x| dpi_code(x)));
        v.push(d);
    }
    // Servis yetişene dek fare hangi ışıkla açılsın
    let start = |c: &MouseConfig| vec![0x27, (c.light == Light::Rainbow) as u8, c.react as u8];
    if old.is_none_or(|o| start(o) != start(c)) {
        v.push(start(c));
    }
    v
}

/// Şarj: (yüzde, şarj oluyor mu)
fn battery(b: u8) -> Option<(u8, bool)> {
    let v = (b & 0x7F).checked_sub(1)? as u32 * 5;
    (v <= 100).then_some((v as u8, b & 0x80 != 0))
}

struct Dev {
    h: HANDLE,
    ev: HANDLE,
    out: usize,
    inp: usize,
    flag: u8,
}

impl Drop for Dev {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.h);
            let _ = CloseHandle(self.ev);
        }
    }
}

fn find() -> Option<(String, bool)> {
    let all = unsafe {
        let g = HidD_GetHidGuid();
        let mut n = 0;
        if CM_Get_Device_Interface_List_SizeW(&mut n, &g, PCWSTR::null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS || n == 0 {
            return None;
        }
        let mut b = vec![0u16; n as usize];
        if CM_Get_Device_Interface_ListW(&g, PCWSTR::null(), &mut b, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
            return None;
        }
        b.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect::<Vec<_>>()
    };
    pick(&all)
}

/// Ayar komutlarını alan arabirim (3 numara)
fn pick(all: &[String]) -> Option<(String, bool)> {
    MODELS.iter().find_map(|(pid, air)| {
        let id = format!("vid_1038&pid_{pid}&mi_03");
        all.iter().find(|p| p.to_lowercase().contains(&id)).map(|p| (p.clone(), *air))
    })
}

impl Dev {
    fn open(path: &str, air: bool) -> Res<Self> {
        unsafe {
            let ev = CreateEventW(None, true, false, PCWSTR::null()).ctx("fare")?;
            let h = match CreateFileW(&HSTRING::from(path), GENERIC_READ.0 | GENERIC_WRITE.0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None) {
                Ok(h) => h,
                Err(e) => {
                    let _ = CloseHandle(ev);
                    return Err(format!("{}: {e}", tr!("fare açılamadı", "could not open the mouse")));
                }
            };
            let mut d = Self { h, ev, out: 0, inp: 0, flag: if air { WIRELESS } else { 0 } };
            let (mut p, mut caps) = (PHIDP_PREPARSED_DATA::default(), HIDP_CAPS::default());
            if HidD_GetPreparsedData(h, &mut p) {
                let _ = HidP_GetCaps(p, &mut caps);
                HidD_FreePreparsedData(p);
            }
            (d.out, d.inp) = (caps.OutputReportByteLength as usize, caps.InputReportByteLength as usize);
            if d.out < 16 || d.inp < 3 { Err(tr!("fare beklenen arabirimi sunmuyor", "the mouse does not offer the expected interface").into()) } else { Ok(d) }
        }
    }

    /// Başlatılmış okuma/yazmayı en çok `wait` kadar bekler; dönünce arabellek serbesttir.
    unsafe fn finish(&self, r: windows::core::Result<()>, o: &OVERLAPPED, wait: Duration) -> Option<usize> {
        if r.is_err_and(|e| e.code() != ERROR_IO_PENDING.to_hresult()) {
            return None;
        }
        let mut n = 0;
        if GetOverlappedResultEx(self.h, o, &mut n, wait.as_millis() as u32, false).is_ok() {
            return Some(n as usize);
        }
        let _ = CancelIoEx(self.h, Some(o));
        // İptal ile bitiş yarışabilir; sonuç kesinleşmeden dönülmez
        GetOverlappedResult(self.h, o, &mut n, true).is_ok().then_some(n as usize)
    }

    fn overlapped(&self) -> OVERLAPPED {
        unsafe {
            let _ = ResetEvent(self.ev);
        }
        OVERLAPPED { hEvent: self.ev, ..Default::default() }
    }

    fn send(&self, cmd: &[u8]) -> Res<()> {
        let mut b = vec![0u8; self.out];
        // İlk bayt rapor kimliğidir (0)
        b[1..=cmd.len()].copy_from_slice(cmd);
        b[1] |= self.flag;
        let mut o = self.overlapped();
        unsafe {
            HidD_FlushQueue(self.h);
            let r = WriteFile(self.h, Some(&b), None, Some(&mut o));
            self.finish(r, &o, Duration::from_millis(500)).map(|_| ()).ok_or_else(|| tr!("fareye yazılamadı", "could not write to the mouse").into())
        }
    }

    /// Komutun yanıtı. Başka programların (GG) sorularına gelen yanıtlar da buraya düşer, atlanır.
    fn reply(&self, cmd: u8, wait: Duration) -> Option<Vec<u8>> {
        let end = Instant::now() + wait;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let mut b = vec![0u8; self.inp];
            let mut o = self.overlapped();
            let n = unsafe {
                let r = ReadFile(self.h, Some(&mut b), None, Some(&mut o));
                self.finish(r, &o, left)?
            };
            if n > 2 && b[1] == cmd | self.flag {
                return Some(b[1..n].to_vec());
            }
        }
    }

    /// Fare kapalıysa ya da uyuyorsa `None`
    fn battery(&self) -> Option<(u8, bool)> {
        // Fare kaydettikten sonra ilk soruya boş (0) yanıt verir; ikincisi doğrudur
        (0..3).find_map(|i| {
            if i > 0 {
                std::thread::sleep(GAP);
            }
            battery(self.ask(&[BATTERY]).ok()??[1])
        })
    }

    /// Yanıt gelene dek gönderir; bütün komutlar yinelenince aynı sonucu verir.
    fn ask(&self, cmd: &[u8]) -> Res<Option<Vec<u8>>> {
        for _ in 0..TRIES {
            self.send(cmd)?;
            if let Some(r) = self.reply(cmd[0], REPLY) {
                return Ok(Some(r));
            }
        }
        Ok(None)
    }

    fn run(&self, cmds: &[Vec<u8>]) -> Res<()> {
        for c in cmds {
            if c[0] == POLL {
                self.send(c)?;
                std::thread::sleep(Duration::from_millis(200));
                let end = Instant::now() + RELINK;
                while self.battery().is_none() {
                    if Instant::now() > end {
                        return Err(tr!("polling hızı değişince fare geri bağlanmadı", "the mouse did not reconnect after the polling change").into());
                    }
                }
            // Kabloda ayar komutlarının yanıtı yoktur
            } else if self.flag == 0 {
                self.send(c)?;
            } else if self.ask(c)?.is_none() {
                return Err(tr!("fare yanıt vermedi", "the mouse did not answer").into());
            }
            std::thread::sleep(GAP);
        }
        Ok(())
    }

    /// Yanıtı yoktur; hafıza yıpranmasın diye yinelenmez.
    fn save(&self) -> Res<()> {
        self.send(&[SAVE, 0])?;
        std::thread::sleep(Duration::from_millis(250));
        self.battery().map(|_| ()).ok_or_else(|| tr!("fare kaydederken kapandı", "the mouse turned off while saving").into())
    }
}

/// Servisin fareye en son ne yazdığı; arayüz bunu okur
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Debug)]
#[serde(default)]
pub struct Done {
    pub applied: Option<MouseConfig>,
    pub error: String,
}

impl Done {
    fn path() -> PathBuf {
        config_dir().join("fare.json")
    }
    pub fn load() -> Self {
        std::fs::read(Self::path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    fn save(&self) -> bool {
        let tmp = Self::path().with_extension("tmp");
        let r = serde_json::to_vec(self).ctx("fare").and_then(|b| std::fs::write(&tmp, b).ctx("fare")).and_then(|_| std::fs::rename(&tmp, Self::path()).ctx("fare"));
        r.inspect_err(|e| log(&format!("fare durumu yazılamadı: {e}"))).is_ok()
    }
}

/// Fareye yazan tek yer: servisteki iş parçacığı
pub struct Worker(Sender<MouseConfig>);

impl Worker {
    pub fn start(cfg: MouseConfig) -> Self {
        let (tx, rx) = channel();
        std::thread::spawn(move || work(cfg, rx));
        Self(tx)
    }
    pub fn set(&self, cfg: &MouseConfig) {
        let _ = self.0.send(cfg.clone());
    }
}

/// Süren bir hatada farenin hafızasına durmadan yazılmasın: 5 sn, 10 sn, … en çok 10 dk
fn pause(fails: u32) -> Duration {
    (EVERY * 2u32.pow(fails.saturating_sub(1).min(7))).min(Duration::from_secs(600))
}

fn work(mut cfg: MouseConfig, rx: Receiver<MouseConfig>) {
    let mut done = Done::load();
    // Işıkları gönderilmiş (açık) farenin yolu ve gönderme anı
    let mut lit = None;
    let mut stored = true;
    let mut fails = 0;
    loop {
        let was = done.clone();
        if cfg.on {
            done.error = step(&cfg, &mut done.applied, &mut lit).err().unwrap_or_default();
            fails = if done.error.is_empty() { 0 } else { fails + 1 };
        } else {
            // Yönetilmezken fareyi başka program değiştirebilir; açılınca hepsi yeniden yazılır
            (done, lit) = (Done::default(), None);
        }
        if done != was || !stored {
            if !done.error.is_empty() && done.error != was.error {
                log(&format!("fare: {}", done.error));
            }
            stored = done.save();
        }
        let next = if cfg.on { rx.recv_timeout(pause(fails)) } else { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) };
        match next {
            Ok(c) => {
                cfg = rx.try_iter().last().unwrap_or(c);
                fails = 0;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn step(cfg: &MouseConfig, applied: &mut Option<MouseConfig>, lit: &mut Option<(String, Instant)>) -> Res<()> {
    // GG hem sürekli renk gönderir hem fare her bağlandığında kendi ayarlarını geri yazar.
    // O açıkken fareye dokunulmaz; kapanınca hepsi yeniden yazılır
    if gg_running() {
        (*applied, *lit) = (None, None);
        return Ok(());
    }
    let Some((path, air)) = find() else {
        *lit = None;
        return Ok(());
    };
    let d = Dev::open(&path, air).inspect_err(|_| *lit = None)?;
    if d.battery().is_none() {
        *lit = None;
        return Ok(());
    }
    if let Some((_, at)) = lit.as_mut().filter(|l| l.0 == path && applied.as_ref() == Some(cfg)) {
        if at.elapsed() >= REFRESH {
            *at = Instant::now();
            d.run(&forgotten(cfg))?;
        }
        return Ok(());
    }
    *lit = None;
    let keep = changes(applied.as_ref(), cfg);
    if !keep.is_empty() {
        // Yarıda kalırsa farede ne olduğu bilinmez, hepsi yeniden yazılır
        *applied = None;
    }
    d.run(&keep)?;
    d.run(&lights(cfg))?;
    if !keep.is_empty() {
        d.save()?;
    }
    log(&format!("fare ayarları gönderildi ({})", if air { "kablosuz" } else { "kablolu" }));
    *applied = Some(cfg.clone());
    *lit = Some((path, Instant::now()));
    Ok(())
}

/// Arayüzde görünen durum
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Info {
    pub found: bool,
    pub wireless: bool,
    /// `None`: fare kapalı ya da uyuyor
    pub battery: Option<(u8, bool)>,
    /// SteelSeries GG açık: aynı ayarları o da yazar
    pub gg: bool,
    pub done: Done,
}

pub fn info() -> Info {
    let f = find();
    Info {
        found: f.is_some(),
        wireless: f.as_ref().is_some_and(|x| x.1),
        battery: f.and_then(|(p, air)| Dev::open(&p, air).ok()?.battery()),
        gg: gg_running(),
        done: Done::load(),
    }
}

/// Durumu iki saniyede bir gönderir; alıcısı bırakılınca durur.
pub fn watch(wake: impl Fn() + Send + 'static) -> Receiver<Info> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        while tx.send(info()).is_ok() {
            wake();
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    rx
}

fn gg_running() -> bool {
    // Denemeler GG açıkken de yazabilsin
    if cfg!(feature = "uitest") && std::env::var_os("RUSTMOMENT_GG_YOK").is_some() {
        return false;
    }
    unsafe {
        let Ok(s) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(s, &mut e).is_ok();
        let mut hit = false;
        while ok && !hit {
            hit = from_wide(&e.szExeFile).eq_ignore_ascii_case("SteelSeriesEngine.exe");
            ok = Process32NextW(s, &mut e).is_ok();
        }
        let _ = CloseHandle(s);
        hit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> MouseConfig {
        MouseConfig { on: true, dpi: vec![800], polling: 1000, light: Light::Fixed, colors: [[1, 2, 3], [4, 5, 6], [7, 8, 9]], react: false, react_color: [255; 3] }
    }

    #[test]
    fn encodes_like_rivalcfg() {
        assert_eq!([100, 200, 800, 1400, 3200, 15100, 18000].map(dpi_code), [0x00, 0x02, 0x09, 0x10, 0x26, 0xB4, 0xD6]);
        assert!(DPI.windows(2).all(|w| w[0] < w[1]));
        let c = MouseConfig { dpi: vec![400, 800, 1600], ..cfg() };
        assert_eq!(changes(None, &c), [vec![0x2B, 0], vec![0x2D, 3, 0, 0x04, 0x09, 0x12], vec![0x27, 0, 0]]);
        assert_eq!([125, 250, 500, 1000].map(|polling| changes(None, &MouseConfig { polling, ..cfg() })[0][1]), [3, 2, 1, 0]);
        assert_eq!(lights(&cfg()), [vec![0x21, 1, 0, 1, 2, 3], vec![0x21, 1, 1, 4, 5, 6], vec![0x21, 1, 2, 7, 8, 9], vec![0x26, 0, 0, 0, 0, 0]]);
        let r = MouseConfig { light: Light::Rainbow, react: true, react_color: [9, 8, 7], ..cfg() };
        assert_eq!(lights(&r), [vec![0x22, 0xFF], vec![0x26, 1, 0, 9, 8, 7]]);
        assert!(lights(&MouseConfig { light: Light::Off, ..cfg() })[..3].iter().all(|c| c[3..] == [0; 3]));
    }

    #[test]
    fn backs_off_on_errors() {
        assert_eq!([0, 1, 2, 3, 8, 99].map(|n| pause(n).as_secs()), [5, 5, 10, 20, 600, 600]);
    }

    #[test]
    fn refreshes_only_what_mouse_forgets() {
        let c = cfg();
        assert_eq!(forgotten(&c), lights(&c));
        let r = MouseConfig { light: Light::Rainbow, ..c };
        assert!(forgotten(&r).is_empty());
        assert_eq!(forgotten(&MouseConfig { react: true, ..r }), [vec![0x26, 1, 0, 255, 255, 255]]);
    }

    #[test]
    fn writes_only_what_changed() {
        let c = cfg();
        assert!(changes(Some(&c), &c).is_empty());
        // Renk değişince DPI kademesi sıfırlanmamalı
        assert!(changes(Some(&c), &MouseConfig { colors: [[0; 3]; 3], ..c.clone() }).is_empty());
        assert_eq!(changes(Some(&c), &MouseConfig { polling: 500, ..c.clone() }), [vec![0x2B, 1]]);
        assert_eq!(changes(Some(&c), &MouseConfig { light: Light::Rainbow, ..c.clone() }), [vec![0x27, 1, 0]]);
    }

    #[test]
    fn reads_battery_and_picks_cable_first() {
        assert_eq!((battery(21), battery(0x80 | 11), battery(1)), (Some((100, false)), Some((50, true)), Some((0, false))));
        assert_eq!((battery(0), battery(0x7F)), (None, None));
        let p = |pid: &str, mi: &str| format!(r"\\?\HID#VID_1038&PID_{pid}&MI_{mi}#7&0&0000#{{guid}}");
        assert_eq!(pick(&[p("1838", "03"), p("183A", "04"), p("183A", "03")]), Some((p("183A", "03"), false)));
        assert_eq!(pick(&[p("1838", "00"), p("1838", "03")]), Some((p("1838", "03"), true)));
        assert_eq!(pick(&[p("1836", "03")]), None);
    }
}
