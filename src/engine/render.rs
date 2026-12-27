//! WASAPI ses çıkışı (önizleme oynatıcısı ve "kendini dinle").
use crate::util::{Ctx, Res};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

pub struct Renderer {
    client: IAudioClient,
    r: IAudioRenderClient,
    size: u32,
}

impl Renderer {
    pub fn open(ms: i64) -> Res<Self> {
        // Oynatıcı denemeleri kullanıcının hoparlöründen ses çıkarmasın
        #[cfg(feature = "uitest")]
        if let Ok(id) = std::env::var("RUSTMOMENT_OUT") {
            return Self::open_on(Some(&id), ms);
        }
        Self::open_on(None, ms)
    }
    /// `id`: hoparlör aygıtı; None = Windows varsayılanı
    pub fn open_on(id: Option<&str>, ms: i64) -> Res<Self> {
        unsafe {
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ctx(tr!("ses", "audio"))?;
            let d = match id {
                Some(i) => e.GetDevice(&windows::core::HSTRING::from(i)),
                None => e.GetDefaultAudioEndpoint(eRender, eConsole),
            }
            .ctx(tr!("ses çıkışı yok", "no audio output"))?;
            let client: IAudioClient = d.Activate(CLSCTX_ALL, None).ctx(tr!("ses çıkışı", "audio output"))?;
            let f = WAVEFORMATEX { wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16, nChannels: 2, nSamplesPerSec: 48000, nAvgBytesPerSec: 384000, nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0 };
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, ms * 10_000, 0, &f, None).ctx(tr!("ses çıkışı", "audio output"))?;
            let r = client.GetService().ctx(tr!("ses çıkışı", "audio output"))?;
            let size = client.GetBufferSize().ctx(tr!("ses çıkışı", "audio output"))?;
            Ok(Self { client, r, size })
        }
    }
    /// Yazılabilecek boş kare sayısı
    pub fn space(&self) -> Res<usize> {
        unsafe { Ok((self.size - self.client.GetCurrentPadding().ctx(tr!("ses çıkışı", "audio output"))?) as usize) }
    }
    pub fn write(&self, d: &[f32]) -> Res<()> {
        let n = d.len() as u32 / 2;
        if n == 0 {
            return Ok(());
        }
        unsafe {
            let p = self.r.GetBuffer(n).ctx(tr!("ses çıkışı", "audio output"))? as *mut f32;
            std::ptr::copy_nonoverlapping(d.as_ptr(), p, d.len());
            self.r.ReleaseBuffer(n, 0).ctx(tr!("ses çıkışı", "audio output"))
        }
    }
    pub fn start(&self) -> Res<()> {
        unsafe { self.client.Start().ctx(tr!("ses çıkışı", "audio output")) }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
