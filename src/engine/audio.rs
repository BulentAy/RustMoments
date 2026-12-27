//! WASAPI yakalama: Ses (oyun), Sohbet (Discord vb.) ve Mikrofon; hepsi süreç bazlı ayrılır.
//! Okuyucu iş parçacığı akışları 10 ms'de bir boşaltır; karıştırıcı 40 ms'de bir uyanır.
//! Tüm kaynaklar QPC zaman çizgisine hizalanır.
use super::aac::{Aac, FRAME};
use super::dsp::MicChain;
use super::react::React;
use super::recorder::{Live, Sink, Stats};
use crate::util::{log, now_100ns, Ctx, Res};
use std::collections::{HashMap, VecDeque};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use windows::core::{implement, w, IUnknown, Interface, Ref, HSTRING};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::StructuredStorage::{PropVariantToStringAlloc, PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW};
use windows::Win32::System::Variant::VT_BLOB;

const RATE: i64 = 48000;
/// Kaynak gecikmelerini soğuran sabit pay (120 ms)
const LATENCY: i64 = 5760;
const TICK: Duration = Duration::from_millis(40);
/// Süreç sesi akışı istenen tampondan bağımsız olarak yalnızca ~30 ms tutar; geç okunan paket kaybolur.
const POLL: Duration = Duration::from_millis(10);

#[derive(Clone, Debug, PartialEq)]
pub enum Src {
    /// Tüm sistem sesi
    System,
    /// Yalnızca bu süreç ağacı
    Include(u32),
    /// Bu süreç ağacı dışındaki her şey
    Exclude(u32),
    /// Bu hoparlörden çıkan her şey
    Speaker(String),
    /// Mikrofon (boş = varsayılan)
    Mic(String),
}

/// Klipteki mantıksal kanal; hangi süreçten yakalanacağı çalışırken belli olur.
#[derive(Clone, Debug, PartialEq)]
pub enum Channel {
    /// Bir oyunun sesi; None = sohbet uygulaması dışındaki her şey
    Main(Option<u32>),
    Chat,
    /// Kullanıcının seçtiği hoparlör; `chat` hangi ses düzeyinin geçerli olduğunu belirler
    Speaker { id: String, chat: bool },
    Mic(String),
}

impl Channel {
    /// `chats`: çalışan sohbet uygulamaları; ilki "dışındaki her şey" için dışarıda bırakılır
    fn sources(&self, chats: &[u32]) -> Vec<Src> {
        match self {
            Channel::Main(Some(pid)) => vec![Src::Include(*pid)],
            Channel::Main(None) => vec![chats.first().map_or(Src::System, |&p| Src::Exclude(p))],
            Channel::Chat => chats.iter().map(|&p| Src::Include(p)).collect(),
            Channel::Speaker { id, .. } => vec![Src::Speaker(id.clone())],
            Channel::Mic(id) => vec![Src::Mic(id.clone())],
        }
    }
}

const CHAT_APPS: [&str; 7] = ["discord.exe", "discordptb.exe", "discordcanary.exe", "ts3client_win64.exe", "ts3client_win32.exe", "teamspeak.exe", "mumble.exe"];

/// Sürecin aynı adlı en üst atası: Discord'un sesi alt süreçlerinden çıkar.
fn chat_root(procs: &HashMap<u32, (u32, String)>, mut pid: u32) -> Option<u32> {
    let is_chat = |p: u32| procs.get(&p).is_some_and(|x| CHAT_APPS.contains(&x.1.as_str()));
    if !is_chat(pid) {
        return None;
    }
    // Yeniden kullanılmış PID'ler döngü oluşturabilir
    for _ in 0..8 {
        let parent = procs[&pid].0;
        if parent == pid || !is_chat(parent) {
            break;
        }
        pid = parent;
    }
    Some(pid)
}

/// Çalışan sohbet uygulamalarının kök süreçleri (Discord ve Canary aynı anda açık olabilir).
/// Sesi çalan başta gelir; durum değişmedikçe sıra korunur.
pub fn find_chats(current: &[u32]) -> Vec<u32> {
    let mut procs = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return current.to_vec() };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            procs.insert(e.th32ProcessID, (e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase()));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    let mut roots: Vec<u32> = procs.keys().filter_map(|&p| chat_root(&procs, p)).collect();
    roots.sort();
    roots.dedup();
    if roots.len() > 1 {
        let on: Vec<u32> = playing_pids().into_iter().filter_map(|p| chat_root(&procs, p)).collect();
        roots.sort_by_key(|r| (!on.contains(r), current.first() != Some(r)));
    }
    roots
}

/// Şu anda ses çalan süreçler.
fn playing_pids() -> Vec<u32> {
    let go = || -> windows::core::Result<Vec<u32>> {
        unsafe {
            let c = enumerator()?.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let mut v = vec![];
            for i in 0..c.GetCount()? {
                let l = c.Item(i)?.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)?.GetSessionEnumerator()?;
                for k in 0..l.GetCount()? {
                    let s: IAudioSessionControl2 = l.GetSession(k)?.cast()?;
                    if s.GetState()? == AudioSessionStateActive {
                        v.push(s.GetProcessId()?);
                    }
                }
            }
            Ok(v)
        }
    };
    go().unwrap_or_default()
}

#[derive(Clone)]
pub struct Device {
    pub id: String,
    pub name: String,
}

fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

pub fn list_mics() -> Vec<Device> {
    list(eCapture)
}

pub fn list_speakers() -> Vec<Device> {
    list(eRender)
}

/// Hoparlörün anlık seviyesi; ses yakalamadan, Windows'un kendi göstergesinden okunur.
pub struct SpeakerMeter(IAudioMeterInformation);

impl SpeakerMeter {
    pub fn open(id: &str) -> Option<Self> {
        unsafe { enumerator().ok()?.GetDevice(&HSTRING::from(id)).ok()?.Activate(CLSCTX_ALL, None).ok().map(Self) }
    }
    pub fn level(&self) -> f32 {
        unsafe { self.0.GetPeakValue().unwrap_or(0.0) }
    }
}

fn list(flow: EDataFlow) -> Vec<Device> {
    let go = || -> windows::core::Result<Vec<Device>> {
        unsafe {
            let c = enumerator()?.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
            let mut v = vec![];
            for i in 0..c.GetCount()? {
                let d = c.Item(i)?;
                let id = d.GetId()?;
                let ids = id.to_string().unwrap_or_default();
                CoTaskMemFree(Some(id.0 as _));
                let n = PropVariantToStringAlloc(&d.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?)?;
                let name = n.to_string().unwrap_or_default();
                CoTaskMemFree(Some(n.0 as _));
                v.push(Device { id: ids, name });
            }
            Ok(v)
        }
    };
    go().unwrap_or_default()
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Done(mpsc::SyncSender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _: Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

fn process_client(pid: u32, include: bool) -> Res<IAudioClient> {
    unsafe {
        let mut p = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: if include { PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE } else { PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE },
                },
            },
        };
        // PROPVARIANT'ın Drop'u yığındaki blob'u serbest bırakmaya kalkmasın
        let pv = ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { blob: BLOB { cbSize: std::mem::size_of_val(&p) as u32, pBlobData: &mut p as *mut _ as *mut u8 } },
                }),
            },
        });
        let (tx, rx) = mpsc::sync_channel(1);
        let h: IActivateAudioInterfaceCompletionHandler = Done(tx).into();
        let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*pv), &h).ctx(tr!("süreç sesi", "app audio"))?;
        rx.recv_timeout(Duration::from_secs(3)).map_err(|_| tr!("süreç sesi zaman aşımı", "app audio timed out").to_string())?;
        let (mut hr, mut unk): (windows::core::HRESULT, Option<IUnknown>) = (Default::default(), None);
        op.GetActivateResult(&mut hr, &mut unk).ctx(tr!("süreç sesi", "app audio"))?;
        hr.ok().ctx(tr!("süreç sesi", "app audio"))?;
        unk.ok_or(tr!("süreç sesi", "app audio"))?.cast().ctx(tr!("süreç sesi", "app audio"))
    }
}

fn format_f32() -> WAVEFORMATEX {
    WAVEFORMATEX { wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16, nChannels: 2, nSamplesPerSec: 48000, nAvgBytesPerSec: 48000 * 8, nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0 }
}

/// Açık bir yakalama akışı.
pub struct Stream {
    client: IAudioClient,
    cap: IAudioCaptureClient,
    /// Mikrofon yerel biçimde açılır (kanal sayısı); loopback hep stereo
    channels: usize,
}
unsafe impl Send for Stream {}

impl Stream {
    pub fn open(src: &Src) -> Res<Self> {
        unsafe {
            let (client, loopback) = match src {
                Src::Include(p) => (process_client(*p, true)?, true),
                Src::Exclude(p) => (process_client(*p, false)?, true),
                Src::System => {
                    let d = enumerator().and_then(|e| e.GetDefaultAudioEndpoint(eRender, eConsole)).ctx(tr!("ses çıkışı yok", "no audio output"))?;
                    (d.Activate::<IAudioClient>(CLSCTX_ALL, None).ctx(tr!("ses çıkışı", "audio output"))?, true)
                }
                Src::Speaker(id) => {
                    // Bağlı değilse başka aygıta geçilmez; takılınca kendiliğinden bağlanılır
                    let d = enumerator().and_then(|e| e.GetDevice(&HSTRING::from(id.as_str()))).ctx(tr!("hoparlör bulunamadı", "speaker not found"))?;
                    (d.Activate::<IAudioClient>(CLSCTX_ALL, None).ctx(tr!("hoparlör bağlı değil", "the speaker is not connected"))?, true)
                }
                Src::Mic(id) => {
                    let e = enumerator().ctx(tr!("ses", "audio"))?;
                    let d = if id.is_empty() { None } else { e.GetDevice(&HSTRING::from(id.as_str())).ok() };
                    let d = match d {
                        Some(d) if d.GetState().map(|s| s == DEVICE_STATE_ACTIVE).unwrap_or(false) => d,
                        _ => e.GetDefaultAudioEndpoint(eCapture, eConsole).ctx(tr!("mikrofon bulunamadı", "microphone not found"))?,
                    };
                    (d.Activate::<IAudioClient>(CLSCTX_ALL, None).ctx(tr!("mikrofon", "microphone"))?, false)
                }
            };
            let mut f = format_f32();
            if !loopback {
                // Kanal sayısını cihazdan al: tek kanala bağlı mikrofonlarda seviye yarıya inmesin
                if let Ok(m) = client.GetMixFormat() {
                    let float = (*m).wFormatTag == WAVE_FORMAT_IEEE_FLOAT as u16
                        || ((*m).wFormatTag == WAVE_FORMAT_EXTENSIBLE as u16 && { (*(m as *const WAVEFORMATEXTENSIBLE)).SubFormat } == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
                    if float && (*m).nChannels == 1 {
                        f.nChannels = 1;
                        f.nBlockAlign = 4;
                        f.nAvgBytesPerSec = 48000 * 4;
                    }
                    CoTaskMemFree(Some(m as _));
                }
            }
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY | if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &f, None).ctx(tr!("ses akışı açılamadı", "could not open the audio stream"))?;
            let cap: IAudioCaptureClient = client.GetService().ctx(tr!("ses akışı", "audio stream"))?;
            client.Start().ctx(tr!("ses akışı", "audio stream"))?;
            Ok(Self { client, cap, channels: f.nChannels as usize })
        }
    }

    /// Bekleyen paketleri verir: (örnekler, kanal sayısı, QPC zamanı)
    pub fn read(&mut self, f: &mut dyn FnMut(&[f32], usize, i64)) -> Res<()> {
        unsafe {
            while self.cap.GetNextPacketSize().ctx(tr!("ses cihazı", "audio device"))? > 0 {
                let (mut p, mut n, mut fl, mut qpc) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                self.cap.GetBuffer(&mut p, &mut n, &mut fl, None, Some(&mut qpc)).ctx(tr!("ses cihazı", "audio device"))?;
                let len = n as usize * self.channels;
                let t = if qpc == 0 || fl & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 { now_100ns() - n as i64 * 10_000_000 / RATE } else { qpc as i64 };
                if fl & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || p.is_null() {
                    f(&vec![0.0; len], self.channels, t);
                } else {
                    f(std::slice::from_raw_parts(p as *const f32, len), self.channels, t);
                }
                self.cap.ReleaseBuffer(n).ctx(tr!("ses cihazı", "audio device"))?;
            }
            Ok(())
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Zaman çizgisine oturtulmuş stereo FIFO.
struct Line {
    q: VecDeque<[f32; 2]>,
    /// Kuyruğun sonunun zaman çizgisindeki örnek indeksi
    end: i64,
    drift: f32,
}

impl Line {
    fn new(at: i64) -> Self {
        Self { q: VecDeque::new(), end: at, drift: 0.0 }
    }
    fn add(&mut self, frames: &[[f32; 2]], at: i64) {
        let d = at - self.end;
        let mut f = frames;
        if d.abs() > 1440 {
            self.drift = 0.0;
            if d > 0 {
                self.pad(at);
            } else {
                f = &f[(-d as usize).min(f.len())..];
            }
        } else {
            // Cihaz saati ile QPC arasındaki yavaş kaymayı tek örneklik düzeltmelerle gider
            self.drift += (d as f32 - self.drift) * 0.02;
            if self.drift > 240.0 && !f.is_empty() {
                self.q.push_back(f[0]);
                self.end += 1;
            } else if self.drift < -240.0 && f.len() > 1 {
                f = &f[1..];
            }
        }
        self.q.extend(f);
        self.end += f.len() as i64;
    }
    fn pad(&mut self, to: i64) {
        if to > self.end {
            self.q.resize(self.q.len() + (to - self.end) as usize, [0.0; 2]);
            self.end = to;
        }
    }
}

/// Okuyucudan karıştırıcıya geçen ham ses
#[derive(Default)]
struct Queue {
    data: Vec<f32>,
    /// (örnek sayısı, kanal sayısı, QPC zamanı)
    packets: Vec<(usize, usize, i64)>,
    err: Option<String>,
}
type Feed = Arc<Mutex<Queue>>;

/// Akışları boşaltan yüksek öncelikli döngü. AAC, disk ya da aygıt açma gibi yavaş işler
/// burada yapılmaz; yoksa seste delikler oluşur. Gönderen uç kapanınca biter.
fn pump(rx: mpsc::Receiver<(Stream, Feed)>) {
    let task = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        AvSetMmThreadCharacteristicsW(w!("Audio"), &mut 0)
    };
    let mut v: Vec<(Stream, Feed)> = vec![];
    loop {
        std::thread::sleep(POLL);
        loop {
            match rx.try_recv() {
                Ok(x) => v.push(x),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    drop(v);
                    if let Ok(t) = task {
                        let _ = unsafe { AvRevertMmThreadCharacteristics(t) };
                    }
                    return;
                }
            }
        }
        v.retain_mut(|(s, q)| {
            // Karıştırıcı bu kaynağı bıraktı
            if Arc::strong_count(q) == 1 {
                return false;
            }
            let mut q = q.lock().unwrap();
            let r = s.read(&mut |d, ch, t| {
                q.data.extend_from_slice(d);
                q.packets.push((d.len(), ch, t));
            });
            if let Err(e) = r {
                q.err = Some(e);
                return false;
            }
            true
        });
    }
}

struct Input {
    src: Src,
    stream: Option<Feed>,
    retry_at: i64,
    line: Line,
    warned: bool,
}

struct Source {
    ch: Channel,
    inputs: Vec<Input>,
    mic: Option<MicChain>,
    enc: Option<Aac>,
    volume: f32,
}

impl Source {
    /// Kaynak listesi değişince süren akışlara dokunmadan yenilerini ekler.
    fn update(&mut self, chats: &[u32], pos: i64) {
        let want = self.ch.sources(chats);
        self.inputs.retain(|i| want.contains(&i.src));
        for src in want {
            if !self.inputs.iter().any(|i| i.src == src) {
                self.inputs.push(Input { src, stream: None, retry_at: 0, line: Line::new(pos), warned: false });
            }
        }
    }
}

pub fn run(channels: Vec<Channel>, sink: Arc<Mutex<Sink>>, live: Arc<Live>, stats: Arc<Stats>, stop: Arc<AtomicBool>) -> Res<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let start = now_100ns();
    let idx = |t: i64| ((t - start) as i128 * RATE as i128 / 10_000_000) as i64;
    let time = |i: i64| start + (i as i128 * 10_000_000 / RATE as i128) as i64;
    let mut cfg = live.get();
    let mut gen = live.gen();
    let multi = channels.len() > 1;
    // Oyundan sonra açılan Discord da yakalansın diye düzenli aranır
    let needs_chat = channels.iter().any(|c| matches!(c, Channel::Chat | Channel::Main(None)));
    let (mut chats, mut chat_check) = (vec![], 0i64);
    let mut ss = vec![];
    for ch in channels {
        ss.push(Source {
            mic: matches!(ch, Channel::Mic(_)).then(|| MicChain::new(&cfg.mic)),
            enc: if multi { Some(Aac::new(128_000)?) } else { None },
            ch,
            inputs: vec![],
            volume: 1.0,
        });
    }
    ss.iter_mut().for_each(|s: &mut Source| s.update(&[], 0));
    let mut mix_enc = Aac::new(192_000)?;
    let mut pos = 0i64;
    let (mut mix, mut stem) = (vec![0f32; FRAME * 2], vec![0f32; FRAME * 2]);
    let (mut frames, mut mono, mut wet) = (vec![], vec![], vec![]);
    let mut first = true;
    let mut react: Option<React> = None;
    // Denemelerde sohbet sesi dosyadan gelir; kimsenin konuşması kaydedilmez
    #[cfg(feature = "uitest")]
    let mut fake = std::env::var_os("RUSTMOMENT_SOHBET").map(|p| crate::media::decode::AudioReader::open_any(std::path::Path::new(&p))).transpose()?;
    let mut got = Queue::default();
    let (feeds, rx) = mpsc::channel();
    let reader = std::thread::Builder::new().name(tr!("ses okuyucu", "audio reader").into()).spawn(move || pump(rx)).ctx(tr!("ses", "audio"))?;

    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(TICK);
        if first || live.gen() != gen {
            first = false;
            gen = live.gen();
            cfg = live.get();
            if react.is_some() != cfg.auto_clip {
                react = cfg.auto_clip.then(React::resume);
            }
            for s in &mut ss {
                s.volume = match s.ch {
                    Channel::Main(_) | Channel::Speaker { chat: false, .. } => cfg.game_volume,
                    Channel::Chat | Channel::Speaker { chat: true, .. } => cfg.chat_volume,
                    Channel::Mic(_) => 1.0,
                };
                if let Some(m) = &mut s.mic {
                    m.configure(&cfg.mic);
                }
            }
        }
        if needs_chat && now_100ns() >= chat_check {
            chat_check = now_100ns() + 30_000_000;
            let c = find_chats(&chats);
            if c != chats {
                log(&format!("sohbet uygulamaları: {c:?}"));
                chats = c;
                ss.iter_mut().for_each(|s| s.update(&chats, pos));
            }
        }
        let target = idx(now_100ns()) - LATENCY;
        for s in &mut ss {
            let mic = &mut s.mic;
            for i in &mut s.inputs {
                if i.stream.is_none() && now_100ns() >= i.retry_at {
                    i.retry_at = now_100ns() + 20_000_000;
                    match Stream::open(&i.src) {
                        Ok(x) => {
                            let q = Feed::default();
                            let _ = feeds.send((x, q.clone()));
                            i.stream = Some(q);
                            i.warned = false;
                        }
                        Err(e) if !i.warned => {
                            i.warned = true;
                            log(&format!("ses kaynağı {:?}: {e}", i.src));
                        }
                        Err(_) => {}
                    }
                }
                if let Some(q) = &i.stream {
                    let line = &mut i.line;
                    got.data.clear();
                    got.packets.clear();
                    std::mem::swap(&mut *q.lock().unwrap(), &mut got);
                    let mut rest = &got.data[..];
                    for &(n, ch, t) in &got.packets {
                        let (d, r) = rest.split_at(n);
                        rest = r;
                        frames.clear();
                        if let Some(m) = mic {
                            mono.clear();
                            if ch == 1 {
                                mono.extend_from_slice(d);
                            } else {
                                // Tek tarafı dolu stereo mikrofonlarda dolu kanalı al
                                let (l, r) = d.chunks_exact(2).fold((0f32, 0f32), |a, x| (a.0.max(x[0].abs()), a.1.max(x[1].abs())));
                                let (a, b) = if l < r * 0.01 { (0.0, 1.0) } else if r < l * 0.01 { (1.0, 0.0) } else { (0.5, 0.5) };
                                mono.extend(d.chunks_exact(2).map(|x| x[0] * a + x[1] * b));
                            }
                            if let Some(r) = react.as_mut().filter(|_| cfg.auto_from != 2) {
                                r.mic(&mono);
                            }
                            wet.clear();
                            m.push(&mono, &mut wet);
                            frames.extend(wet.iter().map(|&x| [x, x]));
                        } else {
                            frames.extend(d.chunks_exact(2).map(|x| [x[0], x[1]]));
                        }
                        if !frames.is_empty() {
                            // Saati ileri giden aygıt kuyruğu büyütemesin
                            line.add(&frames, idx(t).min(target + LATENCY));
                        }
                    }
                    if let Some(e) = got.err.take() {
                        log(&format!("ses kaynağı koptu, yeniden bağlanılacak: {e}"));
                        i.stream = None;
                    }
                }
                i.line.pad(target);
            }
        }

        while pos + FRAME as i64 <= target {
            mix.fill(0.0);
            // Loopback sesi hoparlörden ~20 ms önce yakalar; görüntüyle hizalamak için ötele
            let pts = time(pos) + super::aac::FRAME_100NS;
            for (n, s) in ss.iter_mut().enumerate() {
                stem.fill(0.0);
                for i in &mut s.inputs {
                    for (k, f) in i.line.q.drain(..FRAME).enumerate() {
                        stem[k * 2] += f[0] * s.volume;
                        stem[k * 2 + 1] += f[1] * s.volume;
                    }
                }
                #[cfg(feature = "uitest")]
                if let (Some(f), Channel::Chat) = (&mut fake, &s.ch) {
                    stem.fill(0.0);
                    f.mix(pos, &mut stem, 1.0)?;
                }
                if let (Some(r), Channel::Chat | Channel::Speaker { chat: true, .. }) = (react.as_mut().filter(|_| cfg.auto_from != 1), &s.ch) {
                    r.chat(&stem);
                }
                mix.iter_mut().zip(&stem).for_each(|(m, x)| *m += x);
                if let Some(e) = &mut s.enc {
                    e.encode(&stem, pts, &mut |d, t| sink.lock().unwrap().audio(n + 2, d, t))?;
                }
            }
            if let Some((a, b)) = react.as_mut().and_then(|r| r.step(pts, FRAME as f32 / RATE as f32, cfg.auto_level as usize)) {
                stats.react.1.store(b, Ordering::Relaxed);
                stats.react.0.store(a, Ordering::Release);
            }
            for x in &mut mix {
                // Yumuşak sınırlama: kaynaklar üst üste binince patlamasın
                let a = x.abs();
                if a > 0.8 {
                    *x = x.signum() * (0.8 + 0.2 * ((a - 0.8) / 0.2).tanh());
                }
            }
            mix_enc.encode(&mix, pts, &mut |d, t| sink.lock().unwrap().audio(1, d, t))?;
            pos += FRAME as i64;
        }
    }
    if let Some(r) = react {
        r.keep();
    }
    drop(feeds);
    let _ = reader.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn line_fills_gaps_and_drops_overlap() {
        let mut l = Line::new(0);
        l.add(&[[1.0; 2]; 480], 0);
        l.add(&[[2.0; 2]; 480], 4800);
        assert_eq!(l.end, 5280);
        assert_eq!(l.q[480], [0.0; 2]);
        assert_eq!(l.q[4800], [2.0; 2]);
        l.add(&[[3.0; 2]; 4800], 2000);
        assert_eq!(l.end, 6800);
        assert_eq!(l.q.len(), 6800);
    }
    #[test]
    fn chat_app_root_is_found() {
        let p = |v: &[(u32, u32, &str)]| v.iter().map(|x| (x.0, (x.1, x.2.to_string()))).collect::<HashMap<_, _>>();
        let m = p(&[(1, 0, "explorer.exe"), (5, 1, "discord.exe"), (6, 5, "discord.exe"), (7, 6, "discord.exe"), (8, 1, "game.exe"), (9, 9, "mumble.exe")]);
        assert_eq!(chat_root(&m, 7), Some(5));
        assert_eq!(chat_root(&m, 5), Some(5));
        assert_eq!(chat_root(&m, 8), None);
        assert_eq!(chat_root(&m, 9), Some(9));
        assert_eq!(Channel::Main(None).sources(&[]), [Src::System]);
        assert_eq!(Channel::Main(None).sources(&[5, 9]), [Src::Exclude(5)]);
        assert_eq!(Channel::Main(Some(8)).sources(&[5]), [Src::Include(8)]);
        assert_eq!(Channel::Chat.sources(&[5, 9]), [Src::Include(5), Src::Include(9)]);
        assert!(Channel::Chat.sources(&[]).is_empty());
        assert_eq!(Channel::Speaker { id: "h".into(), chat: true }.sources(&[5]), [Src::Speaker("h".into())]);
    }
    #[test]
    fn line_tracks_clock_drift() {
        // Cihaz saati %0,1 hızlı: 10 dakikada kayma sınırlı kalmalı
        let mut l = Line::new(0);
        for i in 0..60000i64 {
            l.add(&[[0.0; 2]; 480], (i as f64 * 480.0 * 0.999) as i64);
            l.q.clear();
            assert!((l.end - ((i + 1) as f64 * 480.0 * 0.999) as i64).abs() < 1440);
        }
    }
}
