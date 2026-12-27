//! D3D11 aygıtı ve GPU üzerinde renk dönüşümü / ölçekleme (video işlemci).
use crate::util::{Ctx, Res};
use std::mem::ManuallyDrop;
use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::{HMODULE, LUID, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::HMONITOR;

#[derive(Clone)]
pub struct Gpu {
    pub dev: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    pub luid: LUID,
    pub name: String,
}

pub fn adapter_for_monitor(mon: HMONITOR) -> Option<IDXGIAdapter1> {
    unsafe {
        let f: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut i = 0;
        while let Ok(a) = f.EnumAdapters1(i) {
            let mut j = 0;
            while let Ok(o) = a.EnumOutputs(j) {
                if o.GetDesc().map(|d| d.Monitor == mon).unwrap_or(false) {
                    return Some(a);
                }
                j += 1;
            }
            i += 1;
        }
        None
    }
}

impl Gpu {
    pub fn new(adapter: Option<IDXGIAdapter1>) -> Res<Self> {
        unsafe {
            let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(
                adapter.as_ref().and_then(|a| a.cast::<IDXGIAdapter>().ok()).as_ref(),
                if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE },
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
            .ctx(tr!("D3D11 aygıtı açılamadı", "could not open the D3D11 device"))?;
            let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
            let mt: ID3D11Multithread = dev.cast().ctx("ID3D11Multithread")?;
            let _ = mt.SetMultithreadProtected(true);
            let d: IDXGIDevice = dev.cast().ctx("IDXGIDevice")?;
            let desc = d.GetAdapter().and_then(|a| a.GetDesc()).ctx(tr!("adaptör bilgisi", "adapter information"))?;
            Ok(Self { dev, ctx, luid: desc.AdapterLuid, name: crate::util::from_wide(&desc.Description) })
        }
    }

    pub fn texture(&self, w: u32, h: u32, fmt: DXGI_FORMAT, bind: D3D11_BIND_FLAG) -> Res<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut t = None;
        unsafe { self.dev.CreateTexture2D(&desc, None, Some(&mut t)).ctx(tr!("doku oluşturulamadı", "could not create a texture"))? };
        Ok(t.unwrap())
    }

    /// BGRA dokuyu CPU belleğine okur (küçük resimler ve testler için).
    pub fn read_bgra(&self, tex: &ID3D11Texture2D) -> Res<(u32, u32, Vec<u8>)> {
        unsafe {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut d);
            d.Usage = D3D11_USAGE_STAGING;
            d.BindFlags = 0;
            d.MiscFlags = 0;
            d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut st = None;
            self.dev.CreateTexture2D(&d, None, Some(&mut st)).ctx("staging")?;
            let st = st.unwrap();
            self.ctx.CopyResource(&st, tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)).ctx("Map")?;
            let row = d.Width as usize * 4;
            let mut out = vec![0u8; row * d.Height as usize];
            for (y, line) in out.chunks_exact_mut(row).enumerate() {
                std::ptr::copy_nonoverlapping((m.pData as *const u8).add(y * m.RowPitch as usize), line.as_mut_ptr(), row);
            }
            self.ctx.Unmap(&st, 0);
            Ok((d.Width, d.Height, out))
        }
    }
}

/// Dokular arasında GPU'nun sabit fonksiyonlu video biriminde dönüşüm + kırpma + ölçekleme.
pub struct Converter {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext1,
    en: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    pub in_size: (u32, u32),
    pub out_size: (u32, u32),
    ins: Vec<(usize, u32, ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    outs: Vec<(usize, u32, ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
}

fn color_space(fmt: DXGI_FORMAT) -> DXGI_COLOR_SPACE_TYPE {
    if fmt == DXGI_FORMAT_NV12 { DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709 } else { DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709 }
}

impl Converter {
    pub fn new(gpu: &Gpu, in_size: (u32, u32), in_fmt: DXGI_FORMAT, out_size: (u32, u32), out_fmt: DXGI_FORMAT) -> Res<Self> {
        unsafe {
            let vdev: ID3D11VideoDevice = gpu.dev.cast().ctx("ID3D11VideoDevice")?;
            let vctx: ID3D11VideoContext1 = gpu.ctx.cast().ctx("ID3D11VideoContext1")?;
            let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: in_size.0,
                InputHeight: in_size.1,
                OutputFrameRate: rate,
                OutputWidth: out_size.0,
                OutputHeight: out_size.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let en = vdev.CreateVideoProcessorEnumerator(&desc).ctx(tr!("video işlemci", "video processor"))?;
            let vp = vdev.CreateVideoProcessor(&en, 0).ctx(tr!("video işlemci", "video processor"))?;
            vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            // Sürücünün "görüntü iyileştirme" filtreleri kaydın renklerini değiştirmesin.
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            vctx.VideoProcessorSetStreamColorSpace1(&vp, 0, color_space(in_fmt));
            vctx.VideoProcessorSetOutputColorSpace1(&vp, color_space(out_fmt));
            Ok(Self { vdev, vctx, en, vp, in_size, out_size, ins: vec![], outs: vec![] })
        }
    }

    pub fn blt(&mut self, input: &ID3D11Texture2D, in_sub: u32, out: &ID3D11Texture2D, out_sub: u32, src: RECT, dst: RECT) -> Res<()> {
        unsafe {
            let ik = (input.as_raw() as usize, in_sub);
            let iv = match self.ins.iter().find(|e| (e.0, e.1) == ik) {
                Some(e) => e.3.clone(),
                None => {
                    let d = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                        FourCC: 0,
                        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: in_sub } },
                    };
                    let mut v = None;
                    self.vdev.CreateVideoProcessorInputView(input, &self.en, &d, Some(&mut v)).ctx(tr!("giriş görünümü", "input view"))?;
                    let v = v.unwrap();
                    if self.ins.len() >= 24 {
                        self.ins.remove(0);
                    }
                    self.ins.push((ik.0, ik.1, input.clone(), v.clone()));
                    v
                }
            };
            let ok = (out.as_raw() as usize, out_sub);
            let ov = match self.outs.iter().find(|e| (e.0, e.1) == ok) {
                Some(e) => e.3.clone(),
                None => {
                    let mut td = D3D11_TEXTURE2D_DESC::default();
                    out.GetDesc(&mut td);
                    let d = if td.ArraySize > 1 {
                        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
                            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                                Texture2DArray: D3D11_TEX2D_ARRAY_VPOV { MipSlice: 0, FirstArraySlice: out_sub, ArraySize: 1 },
                            },
                        }
                    } else {
                        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
                        }
                    };
                    let mut v = None;
                    self.vdev.CreateVideoProcessorOutputView(out, &self.en, &d, Some(&mut v)).ctx(tr!("çıkış görünümü", "output view"))?;
                    let v = v.unwrap();
                    if self.outs.len() >= 24 {
                        self.outs.remove(0);
                    }
                    self.outs.push((ok.0, ok.1, out.clone(), v.clone()));
                    v
                }
            };
            self.vctx.VideoProcessorSetStreamSourceRect(&self.vp, 0, true, Some(&src));
            self.vctx.VideoProcessorSetStreamDestRect(&self.vp, 0, true, Some(&dst));
            let mut st = [D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: ManuallyDrop::new(Some(iv)), ..Default::default() }];
            let r = self.vctx.VideoProcessorBlt(&self.vp, &ov, 0, &st);
            ManuallyDrop::drop(&mut st[0].pInputSurface);
            r.ctx("VideoProcessorBlt")
        }
    }
}

/// `src` oranını koruyarak `out` içine ortalar (gerekirse siyah bant).
pub fn fit(src: (u32, u32), out: (u32, u32)) -> RECT {
    let s = (out.0 as f64 / src.0 as f64).min(out.1 as f64 / src.1 as f64);
    let w = ((src.0 as f64 * s).round() as i32).min(out.0 as i32);
    let h = ((src.1 as f64 * s).round() as i32).min(out.1 as i32);
    // 1-2 piksellik yuvarlama farkı için bant bırakma
    let w = if out.0 as i32 - w <= 2 { out.0 as i32 } else { w };
    let h = if out.1 as i32 - h <= 2 { out.1 as i32 } else { h };
    let (x, y) = ((out.0 as i32 - w) / 2, (out.1 as i32 - h) / 2);
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

pub fn compile(src: &str, entry: PCSTR, target: PCSTR) -> Res<ID3DBlob> {
    unsafe {
        let (mut b, mut err) = (None, None);
        let r = D3DCompile(src.as_ptr() as _, src.len(), PCSTR::null(), None, None, entry, target, 0, 0, &mut b, Some(&mut err));
        r.map_err(|e| trf!("gölgelendirici: {e} {}", "shader: {e} {}", err.map(|b: ID3DBlob| String::from_utf8_lossy(bytes(&b)).into_owned()).unwrap_or_default()))?;
        Ok(b.unwrap())
    }
}
pub unsafe fn bytes(b: &ID3DBlob) -> &[u8] {
    std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())
}

pub fn srv(gpu: &Gpu, t: &ID3D11Texture2D) -> Res<ID3D11ShaderResourceView> {
    let mut v = None;
    unsafe { gpu.dev.CreateShaderResourceView(t, None, Some(&mut v)).ctx(tr!("doku", "texture"))? };
    Ok(v.unwrap())
}
