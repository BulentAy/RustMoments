//! egui için küçük D3D11 çizici. Video önizleme dokuları aynı aygıttan kopyasız gösterilir.
use crate::engine::gpu::Gpu;
use crate::util::{Ctx, Res};
use egui::epaint::{ImageData, Primitive, Vertex};
use egui::{TextureId, TexturesDelta};
use std::collections::HashMap;
use windows::core::{s, Interface, PCSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

const HLSL: &str = r#"
cbuffer C : register(b0) { float2 screen; float2 pad; };
struct V { float4 pos : SV_POSITION; float2 uv : TEXCOORD0; float4 col : COLOR0; };
V vs(float2 p : POSITION, float2 uv : TEXCOORD0, float4 c : COLOR0) {
  V o; o.pos = float4(p.x / screen.x * 2 - 1, 1 - p.y / screen.y * 2, 0, 1); o.uv = uv; o.col = c; return o;
}
Texture2D t : register(t0); SamplerState s : register(s0);
float4 ps(V i) : SV_TARGET { return i.col * t.Sample(s, i.uv); }
"#;

pub struct Painter {
    gpu: Gpu,
    sc: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    il: ID3D11InputLayout,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    sampler: ID3D11SamplerState,
    cb: ID3D11Buffer,
    vb: Option<(ID3D11Buffer, usize)>,
    ib: Option<(ID3D11Buffer, usize)>,
    tex: HashMap<TextureId, (ID3D11Texture2D, ID3D11ShaderResourceView)>,
    verts: Vec<Vertex>,
    idx: Vec<u32>,
    size: (u32, u32),
    #[cfg(feature = "uitest")]
    pub shot: Option<std::path::PathBuf>,
}

fn compile(entry: PCSTR, target: PCSTR) -> Res<ID3DBlob> {
    unsafe {
        let mut b = None;
        D3DCompile(HLSL.as_ptr() as _, HLSL.len(), PCSTR::null(), None, None, entry, target, 0, 0, &mut b, None).ctx("gölgelendirici")?;
        Ok(b.unwrap())
    }
}
unsafe fn bytes(b: &ID3DBlob) -> &[u8] {
    std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())
}

pub fn srv(gpu: &Gpu, t: &ID3D11Texture2D) -> Res<ID3D11ShaderResourceView> {
    let mut v = None;
    unsafe { gpu.dev.CreateShaderResourceView(t, None, Some(&mut v)).ctx("doku")? };
    Ok(v.unwrap())
}

impl Painter {
    pub fn new(gpu: &Gpu, hwnd: HWND, w: u32, h: u32) -> Res<Self> {
        unsafe {
            let d = &gpu.dev;
            let f: IDXGIFactory2 = d.cast::<IDXGIDevice>().and_then(|d| d.GetAdapter()).and_then(|a| a.GetParent()).ctx("DXGI")?;
            let sc = f
                .CreateSwapChainForHwnd(
                    d,
                    hwnd,
                    &DXGI_SWAP_CHAIN_DESC1 {
                        Width: w.max(1),
                        Height: h.max(1),
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                        BufferCount: 2,
                        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                        Scaling: DXGI_SCALING_NONE,
                        ..Default::default()
                    },
                    None,
                    None,
                )
                .ctx("pencere yüzeyi")?;
            let _ = f.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
            let (vb, pb) = (compile(s!("vs"), s!("vs_4_0"))?, compile(s!("ps"), s!("ps_4_0"))?);
            let (mut vs, mut ps, mut il, mut blend, mut raster, mut sampler, mut cb) = (None, None, None, None, None, None, None);
            d.CreateVertexShader(bytes(&vb), None, Some(&mut vs)).ctx("vs")?;
            d.CreatePixelShader(bytes(&pb), None, Some(&mut ps)).ctx("ps")?;
            let el = |n: PCSTR, f, o| D3D11_INPUT_ELEMENT_DESC { SemanticName: n, SemanticIndex: 0, Format: f, InputSlot: 0, AlignedByteOffset: o, InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA, InstanceDataStepRate: 0 };
            d.CreateInputLayout(
                &[el(s!("POSITION"), DXGI_FORMAT_R32G32_FLOAT, 0), el(s!("TEXCOORD"), DXGI_FORMAT_R32G32_FLOAT, 8), el(s!("COLOR"), DXGI_FORMAT_R8G8B8A8_UNORM, 16)],
                bytes(&vb),
                Some(&mut il),
            )
            .ctx("il")?;
            let mut bd = D3D11_BLEND_DESC::default();
            bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            d.CreateBlendState(&bd, Some(&mut blend)).ctx("blend")?;
            d.CreateRasterizerState(&D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, ScissorEnable: true.into(), DepthClipEnable: true.into(), ..Default::default() }, Some(&mut raster)).ctx("raster")?;
            d.CreateSamplerState(
                &D3D11_SAMPLER_DESC { Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR, AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP, AddressW: D3D11_TEXTURE_ADDRESS_CLAMP, MaxLOD: f32::MAX, ..Default::default() },
                Some(&mut sampler),
            )
            .ctx("sampler")?;
            d.CreateBuffer(&D3D11_BUFFER_DESC { ByteWidth: 16, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() }, None, Some(&mut cb)).ctx("cb")?;
            Ok(Self {
                gpu: gpu.clone(),
                sc,
                rtv: None,
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                il: il.unwrap(),
                blend: blend.unwrap(),
                raster: raster.unwrap(),
                sampler: sampler.unwrap(),
                cb: cb.unwrap(),
                vb: None,
                ib: None,
                tex: HashMap::new(),
                verts: vec![],
                idx: vec![],
                size: (w.max(1), h.max(1)), #[cfg(feature = "uitest")] shot: None })
        }
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 || (w, h) == self.size {
            return;
        }
        self.rtv = None;
        self.size = (w, h);
        unsafe {
            self.gpu.ctx.OMSetRenderTargets(None, None);
            let _ = self.sc.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0));
        }
    }

    fn update(&mut self, d: &TexturesDelta) -> Res<()> {
        for (id, delta) in &d.set {
            let ImageData::Color(img) = &delta.image;
            let [w, h] = img.size;
            let px = img.pixels.as_ptr() as *const std::ffi::c_void;
            unsafe {
                if let (Some([x, y]), Some((t, _))) = (delta.pos, self.tex.get(id)) {
                    let b = D3D11_BOX { left: x as u32, top: y as u32, front: 0, right: (x + w) as u32, bottom: (y + h) as u32, back: 1 };
                    self.gpu.ctx.UpdateSubresource(t, 0, Some(&b), px, w as u32 * 4, 0);
                } else {
                    let desc = D3D11_TEXTURE2D_DESC {
                        Width: w as u32,
                        Height: h as u32,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                        ..Default::default()
                    };
                    let init = D3D11_SUBRESOURCE_DATA { pSysMem: px, SysMemPitch: w as u32 * 4, SysMemSlicePitch: 0 };
                    let mut t = None;
                    self.gpu.dev.CreateTexture2D(&desc, Some(&init), Some(&mut t)).ctx("doku")?;
                    let t = t.unwrap();
                    let v = srv(&self.gpu, &t)?;
                    self.tex.insert(*id, (t, v));
                }
            }
        }
        Ok(())
    }

    unsafe fn upload<T>(gpu: &Gpu, slot: &mut Option<(ID3D11Buffer, usize)>, data: &[T], bind: D3D11_BIND_FLAG) -> Res<()> {
        let n = std::mem::size_of_val(data);
        if slot.as_ref().is_none_or(|s| s.1 < n) {
            let cap = (n * 3 / 2).max(64 * 1024);
            let mut b = None;
            let d = D3D11_BUFFER_DESC { ByteWidth: cap as u32, Usage: D3D11_USAGE_DYNAMIC, BindFlags: bind.0 as u32, CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32, ..Default::default() };
            gpu.dev.CreateBuffer(&d, None, Some(&mut b)).ctx("tampon")?;
            *slot = Some((b.unwrap(), cap));
        }
        let b = &slot.as_ref().unwrap().0;
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        gpu.ctx.Map(b, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m)).ctx("tampon")?;
        std::ptr::copy_nonoverlapping(data.as_ptr() as *const u8, m.pData as *mut u8, n);
        gpu.ctx.Unmap(b, 0);
        Ok(())
    }

    pub fn paint(&mut self, prims: &[egui::ClippedPrimitive], d: &TexturesDelta, ppp: f32, native: &HashMap<u64, ID3D11ShaderResourceView>, clear: [f32; 4]) -> Res<()> {
        self.update(d)?;
        unsafe {
            if self.rtv.is_none() {
                let bb: ID3D11Texture2D = self.sc.GetBuffer(0).ctx("yüzey")?;
                let mut v = None;
                self.gpu.dev.CreateRenderTargetView(&bb, None, Some(&mut v)).ctx("yüzey")?;
                self.rtv = v;
            }
            self.verts.clear();
            self.idx.clear();
            for p in prims {
                if let Primitive::Mesh(m) = &p.primitive {
                    self.verts.extend_from_slice(&m.vertices);
                    self.idx.extend_from_slice(&m.indices);
                }
            }
            let c = self.gpu.ctx.clone();
            // Video iş parçacığı aynı bağlamı kullanır; durum kurulumu + çizim bölünmesin
            let mt: ID3D11Multithread = c.cast().ctx("D3D11")?;
            mt.Enter();
            let r = (|| -> Res<()> {
                c.ClearRenderTargetView(self.rtv.as_ref().unwrap(), &clear);
                if self.idx.is_empty() {
                    return Ok(());
                }
                Self::upload(&self.gpu, &mut self.vb, &self.verts, D3D11_BIND_VERTEX_BUFFER)?;
                Self::upload(&self.gpu, &mut self.ib, &self.idx, D3D11_BIND_INDEX_BUFFER)?;
                let (w, h) = (self.size.0 as f32, self.size.1 as f32);
                let cb = [w / ppp, h / ppp, 0.0, 0.0f32];
                c.UpdateSubresource(&self.cb, 0, None, cb.as_ptr() as _, 0, 0);
                c.OMSetRenderTargets(Some(&[self.rtv.clone()]), None);
                c.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w, Height: h, MinDepth: 0.0, MaxDepth: 1.0 }]));
                c.RSSetState(&self.raster);
                c.OMSetBlendState(&self.blend, None, u32::MAX);
                c.IASetInputLayout(&self.il);
                c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                c.IASetVertexBuffers(0, 1, Some(&self.vb.as_ref().map(|v| v.0.clone())), Some(&(std::mem::size_of::<Vertex>() as u32)), Some(&0));
                c.IASetIndexBuffer(&self.ib.as_ref().unwrap().0, DXGI_FORMAT_R32_UINT, 0);
                c.VSSetShader(&self.vs, None);
                c.PSSetShader(&self.ps, None);
                c.VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
                c.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
                let (mut vo, mut io) = (0i32, 0u32);
                for p in prims {
                    let Primitive::Mesh(m) = &p.primitive else { continue };
                    let v = match m.texture_id {
                        TextureId::User(n) => native.get(&n),
                        id => self.tex.get(&id).map(|t| &t.1),
                    };
                    let q = p.clip_rect;
                    let r = RECT {
                        left: (q.min.x * ppp).round().clamp(0.0, w) as i32,
                        top: (q.min.y * ppp).round().clamp(0.0, h) as i32,
                        right: (q.max.x * ppp).round().clamp(0.0, w) as i32,
                        bottom: (q.max.y * ppp).round().clamp(0.0, h) as i32,
                    };
                    if let (Some(v), true) = (v, r.right > r.left && r.bottom > r.top) {
                        c.RSSetScissorRects(Some(&[r]));
                        c.PSSetShaderResources(0, Some(&[Some(v.clone())]));
                        c.DrawIndexed(m.indices.len() as u32, io, vo);
                    }
                    vo += m.vertices.len() as i32;
                    io += m.indices.len() as u32;
                }
                c.PSSetShaderResources(0, Some(&[None]));
                c.OMSetRenderTargets(None, None);
                Ok(())
            })();
            mt.Leave();
            r?;
            #[cfg(feature = "uitest")]
            if let Some(p) = self.shot.take() {
                let (w, h, bgra) = self.gpu.read_bgra(&self.sc.GetBuffer(0).ctx("yüzey")?)?;
                crate::media::image::save_image(&p, &crate::media::image::Image { w, h, bgra })?;
                println!("cekildi");
            }
            self.sc.Present(1, DXGI_PRESENT(0)).ok().ctx("ekran kartı bağlantısı koptu")?;
        }
        for id in &d.free {
            self.tex.remove(id);
        }
        Ok(())
    }
}
