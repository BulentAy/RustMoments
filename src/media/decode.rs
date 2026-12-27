//! Media Foundation Source Reader: GPU'da video, PCM ses çözme.
use super::mp4::{aac_track, probe, video_skip, AacTrack, Info};
use crate::engine::aac::FRAME_100NS;
use crate::engine::encoder::mf_startup;
use crate::engine::gpu::Gpu;
use crate::util::{Ctx, Res};
use std::mem::ManuallyDrop;
use std::path::Path;
use windows::core::{Interface, GUID, HSTRING};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::SHCreateMemStream;

const ALL: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

#[derive(Clone)]
pub struct Frame {
    _s: IMFSample,
    pub tex: ID3D11Texture2D,
    pub sub: u32,
    /// saniye
    pub pts: f64,
}
unsafe impl Send for Frame {}
impl Frame {
    pub fn tex_size(&self) -> (u32, u32) {
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe { self.tex.GetDesc(&mut d) };
        (d.Width, d.Height)
    }
}

pub struct VideoReader {
    r: IMFSourceReader,
    _mgr: IMFDXGIDeviceManager,
    pub info: Info,
    /// Karelerin gerçek boyutu. Gerilmiş 4:3 oyunlarda dosyada yazan gösterim boyutundan dardır.
    coded: (u32, u32),
    /// Dosyanın atlanan başı (sn); Windows bunu düşmeden verir, ses kanalları düşülmüştür
    skip: f64,
}
unsafe impl Send for VideoReader {}

fn seek(r: &IMFSourceReader, t: f64) -> Res<()> {
    unsafe {
        let _ = r.Flush(ALL);
        r.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from((t.max(0.0) * 1e7) as i64)).ctx(tr!("konumlama", "seeking"))
    }
}

fn read(r: &IMFSourceReader, stream: u32) -> Res<Option<(IMFSample, f64)>> {
    unsafe {
        loop {
            let (mut fl, mut ts, mut s) = (0u32, 0i64, None);
            r.ReadSample(stream, 0, None, Some(&mut fl), Some(&mut ts), Some(&mut s)).ctx(tr!("çözme", "decoding"))?;
            if fl & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(tr!("dosya çözülemedi", "could not decode the file").into());
            }
            if let Some(s) = s {
                return Ok(Some((s, ts as f64 / 1e7)));
            }
            if fl & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
        }
    }
}

impl VideoReader {
    pub fn open(gpu: &Gpu, p: &Path) -> Res<Self> {
        mf_startup();
        let info = probe(p)?;
        if info.width == 0 {
            return Err(tr!("dosyada video yok", "the file has no video").into());
        }
        unsafe {
            let (mut token, mut mgr) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut mgr).ctx("DXGI")?;
            let mgr = mgr.unwrap();
            mgr.ResetDevice(&gpu.dev, token).ctx("DXGI")?;
            let mut a = None;
            MFCreateAttributes(&mut a, 3).ctx(tr!("okuyucu", "reader"))?;
            let a = a.unwrap();
            a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &mgr).ctx(tr!("okuyucu", "reader"))?;
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1).ctx(tr!("okuyucu", "reader"))?;
            let r = MFCreateSourceReaderFromURL(&HSTRING::from(p), &a).ctx(tr!("video açılamadı", "could not open the video"))?;
            r.SetStreamSelection(ALL, false).ctx(tr!("okuyucu", "reader"))?;
            r.SetStreamSelection(VIDEO, true).ctx(tr!("okuyucu", "reader"))?;
            let t = MFCreateMediaType().ctx(tr!("okuyucu", "reader"))?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ctx(tr!("okuyucu", "reader"))?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).ctx(tr!("okuyucu", "reader"))?;
            r.SetCurrentMediaType(VIDEO, None, &t).ctx(tr!("video çözücü", "video decoder"))?;
            let size = r.GetNativeMediaType(VIDEO, 0).and_then(|t| t.GetUINT64(&MF_MT_FRAME_SIZE)).unwrap_or(0);
            let coded = if size >> 32 > 0 && size as u32 > 0 { ((size >> 32) as u32, size as u32) } else { (info.width, info.height) };
            Ok(Self { r, _mgr: mgr, info, coded, skip: video_skip(p) })
        }
    }

    /// Gösterim boyutundaki alanın karedeki karşılığı
    pub fn area(&self, r: RECT) -> RECT {
        let i = &self.info;
        if self.coded == (i.width, i.height) {
            return r;
        }
        let f = |v: i32, to: u32, of: u32| (v as f64 * to as f64 / of.max(1) as f64 / 2.0).round() as i32 * 2;
        RECT { left: f(r.left, self.coded.0, i.width), top: f(r.top, self.coded.1, i.height), right: f(r.right, self.coded.0, i.width), bottom: f(r.bottom, self.coded.1, i.height) }
    }

    /// Önceki anahtar kareye konumlanır; istenen ana kadar `next` ile ilerlenir.
    pub fn seek(&mut self, t: f64) -> Res<()> {
        seek(&self.r, t + self.skip)
    }

    pub fn next(&mut self) -> Res<Option<Frame>> {
        let (s, pts) = loop {
            let Some((s, t)) = read(&self.r, VIDEO)? else { return Ok(None) };
            // Atlanan baştaki kareler gösterilmez
            if t - self.skip > -0.002 {
                break (s, (t - self.skip).max(0.0));
            }
        };
        unsafe {
            let b: IMFDXGIBuffer = s.GetBufferByIndex(0).ctx(tr!("kare", "frame"))?.cast().ctx(tr!("kare GPU'da değil", "the frame is not on the GPU"))?;
            let mut p = std::ptr::null_mut();
            b.GetResource(&ID3D11Texture2D::IID, &mut p).ctx(tr!("kare", "frame"))?;
            Ok(Some(Frame { tex: ID3D11Texture2D::from_raw(p), sub: b.GetSubresourceIndex().ctx(tr!("kare", "frame"))?, _s: s, pts }))
        }
    }
}

/// Dosyadan doğrudan okunup çözülen AAC kanalı. MF kaynak okuyucusu birden çok ses kanalını
/// dosyadakinden farklı sırada ve ayırt edici kimlik olmadan verdiği için kullanılır.
struct AacDecoder {
    f: std::fs::File,
    t: AacTrack,
    next: usize,
    mft: IMFTransform,
    outb: IMFMediaBuffer,
}

impl AacDecoder {
    fn new(p: &Path, t: AacTrack) -> Res<Self> {
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&CMSAACDecMFT, None, CLSCTX_INPROC_SERVER).ctx(tr!("AAC çözücü", "AAC decoder"))?;
            let i = MFCreateMediaType().ctx("AAC")?;
            i.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ctx("AAC")?;
            i.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).ctx("AAC")?;
            i.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).ctx("AAC")?;
            i.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000).ctx("AAC")?;
            i.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).ctx("AAC")?;
            // HEAACWAVEINFO'nun WAVEFORMATEX sonrası: ham paket + AudioSpecificConfig
            let mut u = vec![0u8; 12];
            u.extend(&t.asc);
            i.SetBlob(&MF_MT_USER_DATA, &u).ctx("AAC")?;
            mft.SetInputType(0, &i, 0).ctx(tr!("AAC giriş", "AAC input"))?;
            let mut k = 0;
            let o = loop {
                let o = mft.GetOutputAvailableType(0, k).ctx(tr!("AAC çıkış", "AAC output"))?;
                if o.GetGUID(&MF_MT_SUBTYPE).is_ok_and(|g| g == MFAudioFormat_Float) && o.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) == Ok(2) {
                    break o;
                }
                k += 1;
            };
            mft.SetOutputType(0, &o, 0).ctx(tr!("AAC çıkış", "AAC output"))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).ctx("AAC")?;
            let n = mft.GetOutputStreamInfo(0).ctx("AAC")?.cbSize.max(65536);
            Ok(Self { f: std::fs::File::open(p).ctx(tr!("açılamadı", "could not open"))?, t, next: 0, mft, outb: MFCreateMemoryBuffer(n).ctx("AAC")? })
        }
    }

    fn seek(&mut self, t: f64) -> Res<()> {
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0).ctx("AAC")? };
        self.next = self.t.samples.partition_point(|s| s.2 < t).saturating_sub(1);
        Ok(())
    }

    /// Sıradaki çözülmüş parça; `false` = bitti
    fn next(&mut self, f: &mut dyn FnMut(&[f32], f64)) -> Res<bool> {
        use std::os::windows::fs::FileExt;
        unsafe {
            loop {
                let o = MFCreateSample().ctx("AAC")?;
                self.outb.SetCurrentLength(0).ctx("AAC")?;
                o.AddBuffer(&self.outb).ctx("AAC")?;
                let mut b = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(Some(o)), ..Default::default() }];
                let r = self.mft.ProcessOutput(0, &mut b, &mut 0);
                let o = ManuallyDrop::take(&mut b[0].pSample);
                drop(ManuallyDrop::take(&mut b[0].pEvents));
                match r {
                    Ok(()) => {
                        let t = o.ctx_none()?.GetSampleTime().unwrap_or(0) as f64 / 1e7;
                        let (mut p, mut n) = (std::ptr::null_mut(), 0);
                        self.outb.Lock(&mut p, None, Some(&mut n)).ctx("AAC")?;
                        f(std::slice::from_raw_parts(p as *const f32, n as usize / 4), t);
                        self.outb.Unlock().ctx("AAC")?;
                        return Ok(true);
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {}
                    Err(e) => return Err(trf!("AAC çözme: {e}", "AAC decoding: {e}")),
                }
                let Some(&(pos, len, t)) = self.t.samples.get(self.next) else { return Ok(false) };
                self.next += 1;
                let b = MFCreateMemoryBuffer(len).ctx("AAC")?;
                let mut p = std::ptr::null_mut();
                b.Lock(&mut p, None, None).ctx("AAC")?;
                let n = self.f.seek_read(std::slice::from_raw_parts_mut(p, len as usize), pos);
                b.Unlock().ctx("AAC")?;
                if n.ctx(tr!("okunamadı", "could not read"))? != len as usize {
                    return Ok(false);
                }
                b.SetCurrentLength(len).ctx("AAC")?;
                let s = MFCreateSample().ctx("AAC")?;
                s.AddBuffer(&b).ctx("AAC")?;
                s.SetSampleTime((t * 1e7).round() as i64).ctx("AAC")?;
                s.SetSampleDuration(FRAME_100NS).ctx("AAC")?;
                self.mft.ProcessInput(0, &s, 0).ctx(tr!("AAC giriş", "AAC input"))?;
            }
        }
    }
}

trait CtxNone<T> {
    fn ctx_none(self) -> Res<T>;
}
impl<T> CtxNone<T> for Option<T> {
    fn ctx_none(self) -> Res<T> {
        self.ok_or_else(|| tr!("AAC çözme", "AAC decoding").into())
    }
}

enum Source {
    Aac(AacDecoder),
    /// Başka programların AAC dışı ya da 48 kHz stereo olmayan dosyaları
    Mf(IMFSourceReader, u32),
}

/// Tek ses kanalını 48 kHz stereo f32 olarak okur.
pub struct AudioReader {
    src: Source,
    buf: Vec<f32>,
    /// `buf` başlangıcının örnek indeksi
    at: i64,
    eof: bool,
}
unsafe impl Send for AudioReader {}

impl AudioReader {
    /// `n`: dosyadaki kaçıncı ses kanalı
    pub fn open(p: &Path, n: usize) -> Res<Self> {
        mf_startup();
        let src = match aac_track(p, n)? {
            Some(t) if t.rate == 48000 && t.channels == 2 => Source::Aac(AacDecoder::new(p, t)?),
            _ => Self::open_mf(p, n)?,
        };
        Ok(Self { src, buf: vec![], at: 0, eof: false })
    }

    /// Windows'un açabildiği herhangi bir ses ya da video dosyası (mp3, wav, m4a, flac…)
    pub fn open_any(p: &Path) -> Res<Self> {
        mf_startup();
        Ok(Self { src: Self::open_mf(p, 0)?, buf: vec![], at: 0, eof: false })
    }

    /// Programın içine gömülü ses
    pub fn open_mem(d: &[u8]) -> Res<Self> {
        mf_startup();
        let r = unsafe {
            let s = SHCreateMemStream(Some(d)).ok_or(tr!("ses açılamadı", "could not open the audio"))?;
            let b = MFCreateMFByteStreamOnStream(&s).ctx(tr!("ses açılamadı", "could not open the audio"))?;
            MFCreateSourceReaderFromByteStream(&b, None).ctx(tr!("ses açılamadı", "could not open the audio"))?
        };
        Ok(Self { src: Self::select(r, 0)?, buf: vec![], at: 0, eof: false })
    }

    fn open_mf(p: &Path, n: usize) -> Res<Source> {
        unsafe {
            Self::select(MFCreateSourceReaderFromURL(&HSTRING::from(p), None).ctx(tr!("ses açılamadı", "could not open the audio"))?, n)
        }
    }

    fn select(r: IMFSourceReader, n: usize) -> Res<Source> {
        unsafe {
            r.SetStreamSelection(ALL, false).ctx(tr!("ses", "audio"))?;
            let mut ids = vec![];
            let mut i = 0;
            while let Ok(t) = r.GetNativeMediaType(i, 0) {
                if t.GetMajorType().map(|g| g == MFMediaType_Audio).unwrap_or(false) {
                    ids.push(i);
                }
                i += 1;
            }
            let stream = *ids.get(n).ok_or(tr!("ses kanalı yok", "no such audio track"))?;
            r.SetStreamSelection(stream, true).ctx(tr!("ses", "audio"))?;
            let t = MFCreateMediaType().ctx(tr!("ses", "audio"))?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ctx(tr!("ses", "audio"))?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float).ctx(tr!("ses", "audio"))?;
            t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000).ctx(tr!("ses", "audio"))?;
            t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).ctx(tr!("ses", "audio"))?;
            r.SetCurrentMediaType(stream, None, &t).ctx(tr!("ses çözücü", "audio decoder"))?;
            Ok(Source::Mf(r, stream))
        }
    }

    pub fn seek(&mut self, t: f64) -> Res<()> {
        self.buf.clear();
        self.eof = false;
        // Çözücünün ısınması için biraz geriden başla
        match &mut self.src {
            Source::Aac(a) => a.seek(t - 0.05)?,
            Source::Mf(r, _) => seek(r, t - 0.05)?,
        }
        self.at = i64::MIN;
        Ok(())
    }

    /// Sıradaki parça (örnekler, saniye); `false` = bitti
    fn next(&mut self, f: &mut dyn FnMut(&mut Vec<f32>, &mut i64, &[f32], f64)) -> Res<bool> {
        let (buf, at) = (&mut self.buf, &mut self.at);
        match &mut self.src {
            Source::Aac(a) => a.next(&mut |d, t| f(buf, at, d, t)),
            Source::Mf(r, i) => {
                let Some((s, pts)) = read(r, *i)? else { return Ok(false) };
                unsafe {
                    let b = s.ConvertToContiguousBuffer().ctx(tr!("ses", "audio"))?;
                    let (mut p, mut n) = (std::ptr::null_mut(), 0);
                    b.Lock(&mut p, None, Some(&mut n)).ctx(tr!("ses", "audio"))?;
                    f(buf, at, std::slice::from_raw_parts(p as *const f32, n as usize / 4), pts);
                    let _ = b.Unlock();
                }
                Ok(true)
            }
        }
    }

    fn fill(&mut self) -> Res<()> {
        self.eof = !self.next(&mut |buf, at, d, pts| {
            let idx = (pts * 48000.0).round() as i64;
            if buf.is_empty() {
                *at = idx;
            } else {
                // Kanalın kendi içindeki boşluklar sessizlikle dolar
                let gap = idx - (*at + buf.len() as i64 / 2);
                if gap > 64 {
                    buf.resize(buf.len() + gap as usize * 2, 0.0);
                }
            }
            buf.extend_from_slice(d);
        })?;
        Ok(())
    }

    /// `from` örnek indeksinden başlayan `out.len()/2` kareyi `out`a `gain` ile ekler. `false` = dosya bitti.
    pub fn mix(&mut self, from: i64, out: &mut [f32], gain: f32) -> Res<bool> {
        let end = from + out.len() as i64 / 2;
        while !self.eof && (self.buf.is_empty() || self.at + (self.buf.len() as i64 / 2) < end) {
            self.fill()?;
            let old = (from - self.at).clamp(0, self.buf.len() as i64 / 2) as usize * 2;
            if old > 0 && !self.buf.is_empty() {
                self.buf.drain(..old);
                self.at += old as i64 / 2;
            }
        }
        if self.buf.is_empty() {
            return Ok(!self.eof);
        }
        for (i, f) in out.chunks_exact_mut(2).enumerate() {
            let k = from + i as i64 - self.at;
            if k >= 0 {
                if let Some(s) = self.buf.get(k as usize * 2..k as usize * 2 + 2) {
                    f[0] += s[0] * gain;
                    f[1] += s[1] * gain;
                }
            }
        }
        let used = (end - self.at).clamp(0, self.buf.len() as i64 / 2) as usize;
        self.buf.drain(..used * 2);
        self.at += used as i64;
        Ok(!(self.eof && self.buf.is_empty()))
    }
}

/// Zaman çizelgesindeki dalga biçimi: `n` tepe değeri (0..1).
pub fn waveform(p: &Path, track: usize, dur: f64, n: usize) -> Res<Vec<f32>> {
    let mut r = AudioReader::open(p, track)?;
    let mut out = vec![0f32; n];
    let total = (dur * 48000.0).max(1.0);
    while r.next(&mut |_, _, d, pts| {
        for (i, x) in d.iter().enumerate().step_by(4) {
            let k = ((pts * 48000.0 + i as f64 / 2.0) / total * n as f64) as usize;
            if let Some(o) = out.get_mut(k) {
                *o = o.max(x.abs());
            }
        }
    })? {}
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::aac::{Aac, FRAME};
    use crate::media::mp4::{Kind, Muxer, TrackDesc};
    #[test]
    fn audio_tracks_keep_file_order() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        mf_startup();
        let p = std::env::temp_dir().join(format!("rm-kanal-{}.mp4", std::process::id()));
        let amp = [0.05f32, 0.15, 0.3, 0.6];
        let tracks = amp.iter().map(|a| TrackDesc { name: a.to_string(), kind: Kind::Audio { bitrate: 128_000 } }).collect();
        let mut m = Muxer::create(&p, tracks, 0).unwrap();
        for (t, a) in amp.iter().enumerate() {
            let mut e = Aac::new(128_000).unwrap();
            for f in 0..60 {
                let pcm: Vec<f32> = (0..FRAME * 2).map(|i| ((f * FRAME + i / 2) as f32 * 0.05).sin() * a).collect();
                e.encode(&pcm, (f * FRAME) as i64 * 10_000_000 / 48000, &mut |d, t100| m.sample(t, d, t100, crate::engine::aac::FRAME_100NS, true)).unwrap();
            }
        }
        m.finish().unwrap();
        for (t, a) in amp.iter().enumerate() {
            let w = waveform(&p, t, 1.0, 10).unwrap();
            assert!((w[5] - a).abs() < a * 0.15, "kanal {t}: {} beklenen {a}", w[5]);
        }
        let _ = std::fs::remove_file(&p);
    }
}
