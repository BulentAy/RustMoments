//! Media Foundation donanım video encoder'ı (AMD AMF / NVIDIA NVENC / Intel QSV).
use super::gpu::Gpu;
use crate::config::Codec;
use crate::util::{from_wide, Ctx, Res};
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::{E_NOTIMPL, LUID};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::*;

pub fn mf_startup() {
    use std::sync::Once;
    static O: Once = Once::new();
    O.call_once(|| unsafe {
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
            crate::util::log(&format!("MFStartup: {e}"));
        }
    });
}

fn var_u32(v: u32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 { vt: VT_UI4, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: VARIANT_0_0_0 { ulVal: v } }),
        },
    }
}

pub fn pack(a: u32, b: u32) -> u64 {
    (a as u64) << 32 | b as u64
}

pub struct Packet<'a> {
    /// AVCC / HVCC biçimi (4 bayt uzunluk önekli NAL)
    pub data: &'a mut [u8],
    pub pts: i64,
    pub key: bool,
}

pub struct VideoEncoder {
    mft: IMFTransform,
    ev: IMFMediaEventGenerator,
    alloc: IMFVideoSampleAllocatorEx,
    _mgr: IMFDXGIDeviceManager,
    in_id: u32,
    out_id: u32,
    need: u32,
    codec: Codec,
    /// Parametre setleri: H.264 [SPS,PPS], HEVC [VPS,SPS,PPS]
    pub params: Vec<Vec<u8>>,
    pub name: String,
    pub size: (u32, u32),
    scratch: Vec<u8>,
    drained: bool,
    /// Gönderilip henüz sıkışmış hâli gelmeyen karelerin zamanları
    sent: VecDeque<i64>,
    dur: i64,
    shifted: bool,
}
unsafe impl Send for VideoEncoder {}

pub struct EncoderCfg {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    /// Dışa aktarma: gerçek zamanlı kısıt yok, kalite öncelikli
    pub offline: bool,
}

fn find_hw(codec: Codec, luid: LUID) -> Res<(IMFActivate, String)> {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: if codec == Codec::H264 { MFVideoFormat_H264 } else { MFVideoFormat_HEVC },
        };
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1).ctx("attr")?;
        let attrs = attrs.unwrap();
        let lb = std::slice::from_raw_parts(&luid as *const _ as *const u8, std::mem::size_of::<LUID>());
        attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, lb).ctx("luid")?;
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0;
        MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), Some(&output), &attrs, &mut list, &mut n)
            .ctx(tr!("encoder listesi", "encoder list"))?;
        let mut found = None;
        for i in 0..n as usize {
            let a = (*list.add(i)).take();
            if found.is_none() {
                found = a;
            }
        }
        if !list.is_null() {
            CoTaskMemFree(Some(list as _));
        }
        let a = found.ok_or(tr!("Bu ekran kartında uygun donanım encoder'ı bulunamadı (sürücüyü güncelleyin)", "No suitable hardware encoder found on this graphics card (update the driver)"))?;
        let mut buf = [0u16; 128];
        let _ = a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None);
        Ok((a, from_wide(&buf)))
    }
}

impl VideoEncoder {
    pub fn new(gpu: &Gpu, c: &EncoderCfg) -> Res<Self> {
        mf_startup();
        unsafe {
            let (act, name) = find_hw(c.codec, gpu.luid)?;
            let mft: IMFTransform = act.ActivateObject().ctx(tr!("encoder açılamadı", "could not open the encoder"))?;
            let at = mft.GetAttributes().ctx(tr!("encoder öznitelikleri", "encoder attributes"))?;
            let _ = at.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);

            let (mut token, mut mgr) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut mgr).ctx(tr!("DXGI yöneticisi", "DXGI manager"))?;
            let mgr = mgr.unwrap();
            mgr.ResetDevice(&gpu.dev, token).ctx(tr!("DXGI yöneticisi", "DXGI manager"))?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize).ctx(tr!("encoder D3D11 bağlanamadı", "could not connect the encoder to D3D11"))?;

            let (mut iid, mut oid) = ([0u32; 1], [0u32; 1]);
            if let Err(e) = mft.GetStreamIDs(&mut iid, &mut oid) {
                if e.code() != E_NOTIMPL {
                    return Err(format!("GetStreamIDs: {e}"));
                }
                (iid, oid) = ([0], [0]);
            }

            if let Ok(api) = mft.cast::<ICodecAPI>() {
                let set = |id: &GUID, v: VARIANT, what: &str| {
                    if let Err(e) = api.SetValue(id, &v) {
                        crate::util::log(&format!("encoder ayarı {what} desteklenmiyor: {e}"));
                    }
                };
                set(&CODECAPI_AVEncCommonRateControlMode, var_u32(eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32), "VBR");
                set(&CODECAPI_AVEncCommonMeanBitRate, var_u32(c.bitrate), "bitrate");
                set(&CODECAPI_AVEncCommonMaxBitRate, var_u32(c.bitrate / 2 * 3), "tepe bitrate");
                set(&CODECAPI_AVEncMPVGOPSize, var_u32((c.fps / 2).max(12)), "GOP");
                set(&CODECAPI_AVEncMPVDefaultBPictureCount, var_u32(0), "B-kare");
                // AMD'de kodlama biriminin yükünü üçte bir azaltır; 1080p60'ta 20 Mbps'de ölçülebilir kalite kaybı yok.
                // Piksel başına az bit düşen dışa aktarmalarda kalite öncelikli kalır.
                let rich = c.bitrate as f64 / (c.width as f64 * c.height as f64 * c.fps as f64) > 0.14;
                if !c.offline || rich {
                    set(&CODECAPI_AVEncCommonQualityVsSpeed, var_u32(33), tr!("hız", "speed"));
                }
                // Düşük gecikme kipi bilerek açılmaz: AMD o kipte aynı anda tek kare alıyor, oyun kartı
                // doldurunca karelerin yarısı atlanıyordu. Çıkan görüntü iki kipte bit bit aynı.
            }

            let ot = MFCreateMediaType().ctx(tr!("tür", "type"))?;
            ot.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ctx(tr!("tür", "type"))?;
            ot.SetGUID(&MF_MT_SUBTYPE, if c.codec == Codec::H264 { &MFVideoFormat_H264 } else { &MFVideoFormat_HEVC }).ctx(tr!("tür", "type"))?;
            ot.SetUINT32(&MF_MT_AVG_BITRATE, c.bitrate).ctx(tr!("tür", "type"))?;
            ot.SetUINT64(&MF_MT_FRAME_SIZE, pack(c.width, c.height)).ctx(tr!("tür", "type"))?;
            ot.SetUINT64(&MF_MT_FRAME_RATE, pack(c.fps, 1)).ctx(tr!("tür", "type"))?;
            ot.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).ctx(tr!("tür", "type"))?;
            ot.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).ctx(tr!("tür", "type"))?;
            let profile = if c.codec == Codec::H264 { eAVEncH264VProfile_High.0 } else { eAVEncH265VProfile_Main_420_8.0 };
            ot.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32).ctx(tr!("tür", "type"))?;
            set_709(&ot)?;
            mft.SetOutputType(oid[0], &ot, 0).ctx(tr!("encoder çıkış biçimi", "encoder output format"))?;

            let it = MFCreateMediaType().ctx(tr!("tür", "type"))?;
            it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ctx(tr!("tür", "type"))?;
            it.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).ctx(tr!("tür", "type"))?;
            it.SetUINT64(&MF_MT_FRAME_SIZE, pack(c.width, c.height)).ctx(tr!("tür", "type"))?;
            it.SetUINT64(&MF_MT_FRAME_RATE, pack(c.fps, 1)).ctx(tr!("tür", "type"))?;
            it.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).ctx(tr!("tür", "type"))?;
            it.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).ctx(tr!("tür", "type"))?;
            set_709(&it)?;
            mft.SetInputType(iid[0], &it, 0).ctx(tr!("encoder giriş biçimi", "encoder input format"))?;

            // NV12 kare havuzu: encoder işini bitirince kareler kendiliğinden geri döner.
            let mut p = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut p).ctx(tr!("kare havuzu", "frame pool"))?;
            let alloc = IMFVideoSampleAllocatorEx::from_raw(p);
            alloc.SetDirectXManager(&mgr).ctx(tr!("kare havuzu", "frame pool"))?;
            let mut pa = None;
            MFCreateAttributes(&mut pa, 2).ctx(tr!("kare havuzu", "frame pool"))?;
            let pa = pa.unwrap();
            pa.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32).ctx(tr!("kare havuzu", "frame pool"))?;
            pa.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32).ctx(tr!("kare havuzu", "frame pool"))?;
            alloc.InitializeSampleAllocatorEx(3, if c.offline { 32 } else { 12 }, &pa, &it).ctx(tr!("kare havuzu", "frame pool"))?;

            let ev: IMFMediaEventGenerator = mft.cast().ctx(tr!("encoder asenkron değil", "the encoder is not asynchronous"))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).ctx("encoder")?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).ctx("encoder")?;
            Ok(Self {
                mft,
                ev,
                alloc,
                _mgr: mgr,
                in_id: iid[0],
                out_id: oid[0],
                need: 0,
                codec: c.codec,
                params: vec![],
                name,
                size: (c.width, c.height),
                scratch: vec![],
                drained: false,
                sent: VecDeque::new(),
                dur: 0,
                shifted: false,
            })
        }
    }

    /// Boş NV12 kare. `None` = encoder geride, bu kareyi atla.
    pub fn frame(&self) -> Option<(IMFSample, ID3D11Texture2D, u32)> {
        unsafe {
            let s = self.alloc.AllocateSample().ok()?;
            let b: IMFDXGIBuffer = s.GetBufferByIndex(0).ok()?.cast().ok()?;
            let mut p = std::ptr::null_mut();
            b.GetResource(&ID3D11Texture2D::IID, &mut p).ok()?;
            Some((s, ID3D11Texture2D::from_raw(p), b.GetSubresourceIndex().ok()?))
        }
    }

    pub fn ready(&self) -> bool {
        self.need > 0
    }

    pub fn submit(&mut self, s: &IMFSample, pts: i64, dur: i64) -> Res<()> {
        unsafe {
            s.SetSampleTime(pts).ctx(tr!("zaman", "time"))?;
            s.SetSampleDuration(dur).ctx(tr!("süre", "duration"))?;
            self.mft.ProcessInput(self.in_id, s, 0).ctx("ProcessInput")?;
            self.need = self.need.saturating_sub(1);
            if self.sent.len() >= 256 {
                self.sent.pop_front();
            }
            self.sent.push_back(pts);
            self.dur = dur;
            Ok(())
        }
    }

    fn event(&mut self, wait: bool, out: &mut dyn FnMut(Packet, &[Vec<u8>])) -> Res<bool> {
        unsafe {
            let e = match self.ev.GetEvent(if wait { MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0) } else { MF_EVENT_FLAG_NO_WAIT }) {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(false),
                Err(e) => return Err(trf!("encoder olayı: {e}", "encoder event: {e}")),
            };
            if let Ok(st) = e.GetStatus() {
                st.ok().ctx(tr!("encoder hatası", "encoder error"))?;
            }
            let t = MF_EVENT_TYPE(e.GetType().ctx(tr!("olay", "event"))? as i32);
            if t == METransformNeedInput {
                self.need += 1;
            } else if t == METransformHaveOutput {
                self.output(out)?;
            } else if t == METransformDrainComplete {
                self.drained = true;
            }
            Ok(true)
        }
    }

    /// Bekleyen tüm olayları bloklamadan işler.
    pub fn poll(&mut self, out: &mut dyn FnMut(Packet, &[Vec<u8>])) -> Res<()> {
        while self.event(false, out)? {}
        Ok(())
    }

    /// Encoder yeni kare isteyene dek bekler (dışa aktarma).
    pub fn wait_ready(&mut self, out: &mut dyn FnMut(Packet, &[Vec<u8>])) -> Res<()> {
        self.poll(out)?;
        while self.need == 0 {
            self.event(true, out)?;
        }
        Ok(())
    }

    /// En az bir encoder olayı işlenene dek bekler (kare havuzu boşaldığında).
    pub fn wait_event(&mut self, out: &mut dyn FnMut(Packet, &[Vec<u8>])) -> Res<()> {
        self.event(true, out).map(|_| ())
    }

    pub fn finish(&mut self, out: &mut dyn FnMut(Packet, &[Vec<u8>])) -> Res<()> {
        unsafe {
            self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0).ctx(tr!("bitiş", "finish"))?;
            self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).ctx(tr!("bitiş", "finish"))?;
        }
        while !self.drained {
            self.event(true, out)?;
        }
        Ok(())
    }

    unsafe fn output(&mut self, out: &mut dyn FnMut(Packet, &[Vec<u8>])) -> Res<()> {
        let mut b = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: self.out_id, ..Default::default() }];
        let mut st = 0;
        let r = self.mft.ProcessOutput(0, &mut b, &mut st);
        let sample = ManuallyDrop::take(&mut b[0].pSample);
        drop(ManuallyDrop::take(&mut b[0].pEvents));
        if let Err(e) = r {
            if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                let t = self.mft.GetOutputAvailableType(self.out_id, 0).ctx(tr!("çıkış türü", "output type"))?;
                self.mft.SetOutputType(self.out_id, &t, 0).ctx(tr!("çıkış türü", "output type"))?;
                return Ok(());
            }
            return Err(format!("ProcessOutput: {e}"));
        }
        let Some(s) = sample else { return Ok(()) };
        let got = s.GetSampleTime().unwrap_or(i64::MIN / 2);
        let pts = own_time(&mut self.sent, got, self.dur);
        if (pts - got).abs() > self.dur && !std::mem::replace(&mut self.shifted, true) {
            crate::util::log(&format!("{} kare zamanını kaydırıyor: {pts} yerine {got}", self.name));
        }
        let mut key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        let buf = s.ConvertToContiguousBuffer().ctx(tr!("tampon", "buffer"))?;
        let (mut p, mut len) = (std::ptr::null_mut(), 0);
        buf.Lock(&mut p, None, Some(&mut len)).ctx(tr!("tampon", "buffer"))?;
        let raw = std::slice::from_raw_parts(p, len as usize);
        self.scratch.clear();
        let mut params: Vec<Vec<u8>> = vec![];
        for nal in nals(raw) {
            let (is_param, skip, idr) = match self.codec {
                Codec::H264 => {
                    let t = nal[0] & 31;
                    (t == 7 || t == 8, t == 9, t == 5)
                }
                Codec::Hevc => {
                    let t = nal[0] >> 1 & 63;
                    ((32..=34).contains(&t), t == 35, (16..=21).contains(&t))
                }
            };
            key |= idr;
            if is_param {
                params.push(nal.to_vec());
            } else if !skip {
                self.scratch.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                self.scratch.extend_from_slice(nal);
            }
        }
        let _ = buf.Unlock();
        let full = if self.codec == Codec::H264 { 2 } else { 3 };
        if params.len() >= full {
            self.params = params;
        } else if self.params.is_empty() {
            if let Ok(t) = self.mft.GetOutputCurrentType(self.out_id) {
                if let Ok(n) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                    let mut h = vec![0u8; n as usize];
                    if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut h, None).is_ok() {
                        self.params = nals(&h).map(|n| n.to_vec()).collect();
                    }
                }
            }
        }
        if !self.scratch.is_empty() {
            out(Packet { data: &mut self.scratch, pts, key }, &self.params);
        }
        Ok(())
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.alloc.UninitializeSampleAllocator();
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

/// Karenin bizim verdiğimiz zamanı. Bazı sürücüler kareyi başka bir zamanla geri verir; dosyanın
/// başlangıcı ona göre belirlenirse sesin tamamı başlangıçtan önce kalıp atılır.
fn own_time(sent: &mut VecDeque<i64>, got: i64, dur: i64) -> i64 {
    let i = sent.iter().position(|p| (p - got).abs() <= dur / 2).unwrap_or(0);
    sent.remove(i).unwrap_or(got)
}

fn set_709(t: &IMFMediaType) -> Res<()> {
    unsafe {
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32).ctx(tr!("renk", "color"))?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32).ctx(tr!("renk", "color"))?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32).ctx(tr!("renk", "color"))?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32).ctx(tr!("renk", "color"))
    }
}

/// Annex-B akışındaki NAL birimleri (başlangıç kodları hariç).
pub fn nals(d: &[u8]) -> impl Iterator<Item = &[u8]> {
    fn next(d: &[u8], from: usize) -> Option<(usize, usize)> {
        let mut i = from;
        while i + 3 <= d.len() {
            // 3. bayt 1'den büyükse bu 3 konumun hiçbirinde başlangıç kodu olamaz
            if d[i + 2] > 1 {
                i += 3;
            } else if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
                return Some((if i > from && d[i - 1] == 0 { i - 1 } else { i }, i + 3));
            } else {
                i += 1;
            }
        }
        None
    }
    let mut cur = next(d, 0).map(|x| x.1);
    std::iter::from_fn(move || loop {
        let s = cur?;
        let (end, nx) = match next(d, s) {
            Some((e, n)) => (e, Some(n)),
            None => (d.len(), None),
        };
        cur = nx;
        if end > s {
            return Some(&d[s..end]);
        }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn frames_keep_their_own_time() {
        for shift in [0, 3, 36_000_000_000, -500_000, i64::MIN / 2] {
            let mut q: std::collections::VecDeque<i64> = (0..5).map(|i| i * 166_667).collect();
            for i in 0..5 {
                assert_eq!(super::own_time(&mut q, i * 166_667 + shift, 166_667), i * 166_667);
            }
        }
    }
    #[test]
    fn splits_annexb() {
        let d = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9, 9, 9];
        let v: Vec<&[u8]> = super::nals(&d).collect();
        assert_eq!(v, vec![&[0x67u8, 1, 2][..], &[0x68, 3][..], &[0x65, 9, 9, 9][..]]);
    }
}
