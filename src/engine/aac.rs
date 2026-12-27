//! Media Foundation AAC-LC encoder (48 kHz stereo).
use super::encoder::mf_startup;
use crate::util::{Ctx, Res};
use std::mem::ManuallyDrop;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

pub const FRAME: usize = 1024;
pub const FRAME_100NS: i64 = 213_333;

pub struct Aac {
    mft: IMFTransform,
    inb: IMFMediaBuffer,
    outb: IMFMediaBuffer,
    pcm: Vec<i16>,
}
unsafe impl Send for Aac {}

impl Aac {
    pub fn new(bitrate: u32) -> Res<Self> {
        mf_startup();
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER).ctx("AAC encoder")?;
            let mk = |sub: &windows::core::GUID| -> windows::core::Result<IMFMediaType> {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                t.SetGUID(&MF_MT_SUBTYPE, sub)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000)?;
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                Ok(t)
            };
            let o = mk(&MFAudioFormat_AAC).ctx("AAC")?;
            o.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate / 8).ctx("AAC")?;
            mft.SetOutputType(0, &o, 0).ctx(tr!("AAC çıkış", "AAC output"))?;
            let i = mk(&MFAudioFormat_PCM).ctx("AAC")?;
            i.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4).ctx("AAC")?;
            i.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192000).ctx("AAC")?;
            mft.SetInputType(0, &i, 0).ctx(tr!("AAC giriş", "AAC input"))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).ctx("AAC")?;
            let n = mft.GetOutputStreamInfo(0).ctx("AAC")?.cbSize.max(8192);
            Ok(Self { mft, inb: MFCreateMemoryBuffer(4 * FRAME as u32).ctx("AAC")?, outb: MFCreateMemoryBuffer(n).ctx("AAC")?, pcm: vec![0; FRAME * 2] })
        }
    }

    /// Tam 1024 stereo örnek alır; hazır paketleri zaman damgasıyla verir.
    pub fn encode(&mut self, frame: &[f32], pts: i64, out: &mut dyn FnMut(&mut [u8], i64) -> Res<()>) -> Res<()> {
        debug_assert_eq!(frame.len(), FRAME * 2);
        for (d, s) in self.pcm.iter_mut().zip(frame) {
            *d = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        }
        unsafe {
            // MFT girişe referans tutabildiği için her karede tek küçük tampon yeniden kullanılır,
            // çıkış ise hemen ardından tamamen boşaltılır.
            let mut p = std::ptr::null_mut();
            self.inb.Lock(&mut p, None, None).ctx("AAC")?;
            std::ptr::copy_nonoverlapping(self.pcm.as_ptr() as *const u8, p, self.pcm.len() * 2);
            self.inb.Unlock().ctx("AAC")?;
            self.inb.SetCurrentLength(self.pcm.len() as u32 * 2).ctx("AAC")?;
            let s = MFCreateSample().ctx("AAC")?;
            s.AddBuffer(&self.inb).ctx("AAC")?;
            s.SetSampleTime(pts).ctx("AAC")?;
            s.SetSampleDuration(FRAME_100NS).ctx("AAC")?;
            self.mft.ProcessInput(0, &s, 0).ctx(tr!("AAC giriş", "AAC input"))?;
            loop {
                let o = MFCreateSample().ctx("AAC")?;
                self.outb.SetCurrentLength(0).ctx("AAC")?;
                o.AddBuffer(&self.outb).ctx("AAC")?;
                let mut b = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(Some(o)), ..Default::default() }];
                let mut st = 0;
                let r = self.mft.ProcessOutput(0, &mut b, &mut st);
                let o = ManuallyDrop::take(&mut b[0].pSample);
                drop(ManuallyDrop::take(&mut b[0].pEvents));
                match r {
                    Ok(()) => {
                        let t = o.as_ref().and_then(|o| o.GetSampleTime().ok()).unwrap_or(pts); // encoder geriden gelir ama paketi kendi anıyla damgalar
                        let (mut p, mut n) = (std::ptr::null_mut(), 0);
                        self.outb.Lock(&mut p, None, Some(&mut n)).ctx("AAC")?;
                        let r = if n > 0 { out(std::slice::from_raw_parts_mut(p, n as usize), t) } else { Ok(()) };
                        self.outb.Unlock().ctx("AAC")?;
                        r?;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) => return Err(trf!("AAC çıkış: {e}", "AAC output: {e}")),
                }
            }
        }
    }
}
