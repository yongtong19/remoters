//! Windows 11 per-window WGC (`CreateForWindow`) + D3D11 GPU Texture Atlas capture.
//!
//! Captures each visible, non-minimized Coherence window via its own WGC session
//! (capped at [`MAX_ATLAS_WINDOWS`] LRU), composites dirty windows directly on the GPU
//! into a tiered BGRA D3D11 Atlas canvas (`1920x1080` / `2560x1440` / `3840x2160`)
//! with zero CPU readback, and feeds the single Atlas texture into the existing
//! NVENC / AMF / QSV / MFT hardware encoder stream.

use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use remoters_core::CoherenceWindowRect;
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::{
            Direct3D::{
                D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE2D, ID3DBlob,
            },
            Direct3D11::{
                D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
                D3D11_BOX, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER,
                D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_SAMPLER_DESC,
                D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, ID3D11Buffer, ID3D11Device,
                ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11SamplerState,
                ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
            },
            Dxgi::{
                Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                IDXGIDevice,
            },
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
};
use windows_core::{HRESULT, IInspectable, Interface, factory};

use crate::coherence_atlas::{
    AtlasLayout, AtlasLayoutPlanner, AtlasPlacement, AtlasWindowTarget, CoherenceAtlasBridge,
    MAX_ATLAS_WINDOWS, PublishedAtlasLayout,
};

use super::{
    capture::{AcquiredInput, InputLease},
    common::{CaptureWake, VideoDevice, query_qpc_100ns},
};

const ATLAS_BG_RGBA: [f32; 4] = [0.055, 0.067, 0.090, 1.0];
const CREATE_FAILURE_BACKOFF: Duration = Duration::from_secs(5);
const INITIAL_PAINT_GRACE: Duration = Duration::from_millis(50);
const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;

#[link(name = "user32")]
unsafe extern "system" {
    fn IsWindow(hwnd: *mut c_void) -> i32;
    fn IsIconic(hwnd: *mut c_void) -> i32;
    fn IsWindowVisible(hwnd: *mut c_void) -> i32;
    fn GetWindowRect(hwnd: *mut c_void, lp_rect: *mut RECT) -> i32;
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(
        hwnd: *mut c_void,
        dw_attribute: u32,
        pv_attribute: *mut c_void,
        cb_attribute: u32,
    ) -> i32;
}

#[link(name = "d3dcompiler")]
unsafe extern "system" {
    fn D3DCompile(
        p_src_data: *const c_void,
        src_data_size: usize,
        p_source_name: *const u8,
        p_defines: *const c_void,
        p_include: *const c_void,
        p_entrypoint: *const u8,
        p_target: *const u8,
        flags1: u32,
        flags2: u32,
        pp_code: *mut *mut c_void,
        pp_error_msgs: *mut *mut c_void,
    ) -> HRESULT;
}

const ATLAS_BLIT_HLSL: &str = r#"
cbuffer AtlasBlitParams : register(b0) {
    float2 uv_origin;
    float2 uv_size;
    float2 tap_offset;
    float2 _pad;
};
struct VSOut {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
};
VSOut vs_atlas(uint id : SV_VertexID) {
    VSOut o;
    float2 grid = float2((id << 1) & 2, id & 2);
    o.pos = float4(grid * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.uv = uv_origin + grid * uv_size;
    return o;
}
Texture2D<float4> SrcTex : register(t0);
SamplerState LinearSamp : register(s0);
float4 ps_atlas(VSOut i) : SV_TARGET {
    float2 uv_min = uv_origin;
    float2 uv_max = uv_origin + uv_size;
    float2 d = tap_offset;
    float3 c0 = SrcTex.SampleLevel(LinearSamp, clamp(i.uv + float2(-d.x, -d.y), uv_min, uv_max), 0).rgb;
    float3 c1 = SrcTex.SampleLevel(LinearSamp, clamp(i.uv + float2( d.x, -d.y), uv_min, uv_max), 0).rgb;
    float3 c2 = SrcTex.SampleLevel(LinearSamp, clamp(i.uv + float2(-d.x,  d.y), uv_min, uv_max), 0).rgb;
    float3 c3 = SrcTex.SampleLevel(LinearSamp, clamp(i.uv + float2( d.x,  d.y), uv_min, uv_max), 0).rgb;
    return float4((c0 + c1 + c2 + c3) * 0.25, 1.0);
}
"#;

#[repr(C)]
struct AtlasBlitConstants {
    uv_origin: [f32; 2],
    uv_size: [f32; 2],
    tap_offset: [f32; 2],
    _pad: [f32; 2],
}

fn compile_atlas_hlsl(entry: &[u8], target: &[u8]) -> Result<Vec<u8>> {
    let mut code_raw: *mut c_void = std::ptr::null_mut();
    let mut err_raw: *mut c_void = std::ptr::null_mut();
    let hr = unsafe {
        D3DCompile(
            ATLAS_BLIT_HLSL.as_ptr().cast(),
            ATLAS_BLIT_HLSL.len(),
            b"atlas_blit.hlsl\0".as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            entry.as_ptr(),
            target.as_ptr(),
            1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
            0,
            &mut code_raw,
            &mut err_raw,
        )
    };
    let err_blob: Option<ID3DBlob> =
        (!err_raw.is_null()).then(|| unsafe { ID3DBlob::from_raw(err_raw) });
    if hr.is_err() {
        let msg = err_blob
            .as_ref()
            .map(|blob| unsafe {
                let ptr = blob.GetBufferPointer().cast::<u8>();
                let len = blob.GetBufferSize();
                String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned()
            })
            .unwrap_or_default();
        return Err(anyhow!(
            "D3DCompile atlas shader failed ({hr:?}) for {}: {}",
            String::from_utf8_lossy(entry),
            msg.trim()
        ));
    }
    ensure!(!code_raw.is_null(), "D3DCompile returned null shader blob.");
    let code_blob: ID3DBlob = unsafe { ID3DBlob::from_raw(code_raw) };
    let bytes = unsafe {
        std::slice::from_raw_parts(
            code_blob.GetBufferPointer().cast::<u8>(),
            code_blob.GetBufferSize(),
        )
    };
    Ok(bytes.to_vec())
}

/// GPU bilinear shader blitter used when packing downscaled unfocused windows into the Atlas.
struct AtlasBlitter {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    cbuf: ID3D11Buffer,
    staging_srv_tex: Option<(ID3D11Texture2D, u32, u32, DXGI_FORMAT)>,
}

impl AtlasBlitter {
    fn new(device: &ID3D11Device) -> Result<Self> {
        let vs_bytes = compile_atlas_hlsl(b"vs_atlas\0", b"vs_5_0\0")?;
        let ps_bytes = compile_atlas_hlsl(b"ps_atlas\0", b"ps_5_0\0")?;

        let mut vs = None;
        let mut ps = None;
        unsafe {
            device.CreateVertexShader(&vs_bytes, None, Some(&mut vs))?;
            device.CreatePixelShader(&ps_bytes, None, Some(&mut ps))?;
        }
        let samp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        unsafe { device.CreateSamplerState(&samp_desc, Some(&mut sampler)) }?;

        let cbuf_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<AtlasBlitConstants>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let mut cbuf = None;
        unsafe { device.CreateBuffer(&cbuf_desc, None, Some(&mut cbuf)) }?;

        Ok(Self {
            vs: vs.context("Missing Atlas blitter vertex shader.")?,
            ps: ps.context("Missing Atlas blitter pixel shader.")?,
            sampler: sampler.context("Missing Atlas blitter sampler.")?,
            cbuf: cbuf.context("Missing Atlas blitter constant buffer.")?,
            staging_srv_tex: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn blit(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_tex: &ID3D11Texture2D,
        src_crop: (u32, u32, u32, u32),
        dst_rtv: &ID3D11RenderTargetView,
        dst_rect: CoherenceWindowRect,
    ) -> Result<()> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_tex.GetDesc(&mut desc) };
        if desc.Width == 0 || desc.Height == 0 || dst_rect.width == 0 || dst_rect.height == 0 {
            return Ok(());
        }

        let srv_tex = if (desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32) != 0 {
            src_tex.clone()
        } else {
            let need_new = !matches!(
                self.staging_srv_tex,
                Some((_, w, h, fmt)) if w == desc.Width && h == desc.Height && fmt == desc.Format
            );
            if need_new {
                let sdesc = D3D11_TEXTURE2D_DESC {
                    Width: desc.Width,
                    Height: desc.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: desc.Format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    ..Default::default()
                };
                let mut tex = None;
                unsafe { device.CreateTexture2D(&sdesc, None, Some(&mut tex)) }?;
                let tex = tex.context("Could not allocate Atlas staging SRV texture.")?;
                self.staging_srv_tex = Some((tex, desc.Width, desc.Height, desc.Format));
            }
            let copy_tex = self.staging_srv_tex.as_ref().unwrap().0.clone();
            unsafe { context.CopyResource(&copy_tex, src_tex) };
            copy_tex
        };

        let mut srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: desc.Format,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        srv_desc.Anonymous.Texture2D.MostDetailedMip = 0;
        srv_desc.Anonymous.Texture2D.MipLevels = 1;
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        unsafe { device.CreateShaderResourceView(&srv_tex, Some(&srv_desc), Some(&mut srv)) }?;
        let srv = srv.context("Could not create Atlas source SRV.")?;

        let (sx, sy, sw, sh) = src_crop;
        let tw = desc.Width.max(1) as f32;
        let th = desc.Height.max(1) as f32;
        let tap_x = if sw > dst_rect.width {
            (0.25 * (sw as f32 / dst_rect.width.max(1) as f32) / tw).clamp(0.0, 0.02)
        } else {
            0.0
        };
        let tap_y = if sh > dst_rect.height {
            (0.25 * (sh as f32 / dst_rect.height.max(1) as f32) / th).clamp(0.0, 0.02)
        } else {
            0.0
        };
        let constants = AtlasBlitConstants {
            uv_origin: [
                (sx as f32 / tw).clamp(0.0, 1.0),
                (sy as f32 / th).clamp(0.0, 1.0),
            ],
            uv_size: [
                (sw as f32 / tw).clamp(0.0, 1.0),
                (sh as f32 / th).clamp(0.0, 1.0),
            ],
            tap_offset: [tap_x, tap_y],
            _pad: [0.0, 0.0],
        };
        let vp = D3D11_VIEWPORT {
            TopLeftX: dst_rect.x as f32,
            TopLeftY: dst_rect.y as f32,
            Width: dst_rect.width as f32,
            Height: dst_rect.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        unsafe {
            context.UpdateSubresource(
                &self.cbuf,
                0,
                None,
                (&constants as *const AtlasBlitConstants).cast(),
                0,
                0,
            );
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.RSSetState(None);
            context.RSSetViewports(Some(&[vp]));
            context.OMSetBlendState(None, None, 0xffff_ffff);
            context.OMSetDepthStencilState(None, 0);
            context.OMSetRenderTargets(Some(&[Some(dst_rtv.clone())]), None);
            context.VSSetShader(&self.vs, None);
            context.VSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            context.PSSetShader(&self.ps, None);
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            context.PSSetShaderResources(0, Some(&[Some(srv)]));
            context.Draw(3, 0);
            context.OMSetRenderTargets(None, None);
            context.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }
}

fn is_hwnd_capturable(window_id: u64) -> bool {
    let Ok(ptr) = usize::try_from(window_id) else {
        return false;
    };
    if ptr == 0 {
        return false;
    }
    let hwnd = ptr as *mut c_void;
    unsafe { IsWindow(hwnd) != 0 && IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 }
}

/// Computes the invisible DWM drop-shadow / resize border insets `(left, top, right, bottom)`
/// so WGC `CreateForWindow` textures match `DWMWA_EXTENDED_FRAME_BOUNDS` 1:1.
fn query_dwm_insets(window_id: u64) -> (u32, u32, u32, u32) {
    let Ok(ptr) = usize::try_from(window_id) else {
        return (0, 0, 0, 0);
    };
    if ptr == 0 {
        return (0, 0, 0, 0);
    }
    let hwnd = ptr as *mut c_void;
    let mut win_rect = RECT::default();
    let mut ext_rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut win_rect) } == 0 {
        return (0, 0, 0, 0);
    }
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut ext_rect as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if hr != 0 || ext_rect.right <= ext_rect.left || ext_rect.bottom <= ext_rect.top {
        return (0, 0, 0, 0);
    }
    let l = (ext_rect.left - win_rect.left).clamp(0, 32) as u32;
    let t = (ext_rect.top - win_rect.top).clamp(0, 32) as u32;
    let r = (win_rect.right - ext_rect.right).clamp(0, 32) as u32;
    let b = (win_rect.bottom - ext_rect.bottom).clamp(0, 32) as u32;
    (l, t, r, b)
}

fn compute_cropped_source_rect(
    window_id: u64,
    content_w: u32,
    content_h: u32,
) -> (u32, u32, u32, u32) {
    let (in_l, in_t, in_r, in_b) = query_dwm_insets(window_id);
    if in_l.saturating_add(in_r).saturating_add(16) <= content_w
        && in_t.saturating_add(in_b).saturating_add(16) <= content_h
    {
        (in_l, in_t, content_w - in_l - in_r, content_h - in_t - in_b)
    } else {
        (0, 0, content_w.max(2), content_h.max(2))
    }
}

struct WindowSession {
    window_id: u64,
    item: GraphicsCaptureItem,
    closed_token: i64,
    pool: Direct3D11CaptureFramePool,
    arrived_token: i64,
    session: GraphicsCaptureSession,
    pool_size: SizeInt32,
    dirty: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    last_tex: Option<(ID3D11Texture2D, u32, u32, DXGI_FORMAT)>,
    crop_rect: (u32, u32, u32, u32),
    has_frame: bool,
    last_stamp: i64,
}

impl WindowSession {
    fn start(
        window_id: u64,
        interop: &IGraphicsCaptureItemInterop,
        capture_device: &IDirect3DDevice,
        wake: &Arc<CaptureWake>,
    ) -> Result<Self> {
        let hwnd_ptr = usize::try_from(window_id).context("HWND out of range")? as *mut c_void;
        ensure!(!hwnd_ptr.is_null(), "Null HWND");
        let hwnd = HWND(hwnd_ptr);
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
            .with_context(|| format!("WGC CreateForWindow failed for HWND {window_id:#x}"))?;
        let raw_size = item.Size()?;
        ensure!(
            raw_size.Width >= 2 && raw_size.Height >= 2,
            "WGC item size {}x{} too small",
            raw_size.Width,
            raw_size.Height
        );

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            capture_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            raw_size,
        )
        .context("Could not create per-window WGC frame pool.")?;

        let dirty = Arc::new(AtomicBool::new(true));
        let dirty_cb = Arc::clone(&dirty);
        let wake_arrived = Arc::clone(wake);
        let arrived_token = pool.FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            IInspectable,
        >::new(move |_, _| {
            dirty_cb.store(true, Ordering::Release);
            wake_arrived.signal();
            Ok(())
        }))?;

        let closed = Arc::new(AtomicBool::new(false));
        let closed_cb = Arc::clone(&closed);
        let wake_closed = Arc::clone(wake);
        let closed_token = item.Closed(
            &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                closed_cb.store(true, Ordering::Release);
                wake_closed.signal();
                Ok(())
            }),
        )?;

        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture()?;

        let initial_crop =
            compute_cropped_source_rect(window_id, raw_size.Width as u32, raw_size.Height as u32);

        Ok(Self {
            window_id,
            item,
            closed_token,
            pool,
            arrived_token,
            session,
            pool_size: raw_size,
            dirty,
            closed,
            last_tex: None,
            crop_rect: initial_crop,
            has_frame: false,
            last_stamp: 0,
        })
    }

    fn drain_latest_frame(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        capture_device: &IDirect3DDevice,
    ) -> Result<Option<(i64, i64, bool)>> {
        let mut newest: Option<Direct3D11CaptureFrame> = None;
        let mut arrived_100ns = 0i64;
        while let Ok(next) = self.pool.TryGetNextFrame() {
            let size = next.ContentSize()?;
            if size.Width < 2 || size.Height < 2 {
                let _ = next.Close();
                continue;
            }
            if size.Width != self.pool_size.Width || size.Height != self.pool_size.Height {
                let _ = next.Close();
                if let Some(old) = newest.take() {
                    let _ = old.Close();
                }
                self.pool_size = size;
                self.pool.Recreate(
                    capture_device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    size,
                )?;
                return Ok(None);
            }
            arrived_100ns = query_qpc_100ns();
            if let Some(old) = newest.replace(next) {
                let _ = old.Close();
            }
        }

        let Some(frame) = newest else {
            return Ok(None);
        };
        let stamp = frame
            .SystemRelativeTime()
            .map(|t| t.Duration)
            .unwrap_or_else(|_| query_qpc_100ns());
        if self.has_frame && stamp <= self.last_stamp {
            let _ = frame.Close();
            return Ok(None);
        }

        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let src_tex: ID3D11Texture2D = unsafe { access.GetInterface() }?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_tex.GetDesc(&mut desc) };
        let content_w = u32::try_from(self.pool_size.Width.max(2))
            .unwrap_or(desc.Width)
            .min(desc.Width);
        let content_h = u32::try_from(self.pool_size.Height.max(2))
            .unwrap_or(desc.Height)
            .min(desc.Height);

        let need_realloc = !matches!(
            self.last_tex,
            Some((_, w, h, fmt)) if w == desc.Width && h == desc.Height && fmt == desc.Format
        );
        if need_realloc {
            let cache_desc = D3D11_TEXTURE2D_DESC {
                Width: desc.Width.max(2),
                Height: desc.Height.max(2),
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                ..Default::default()
            };
            let mut cached = None;
            unsafe { device.CreateTexture2D(&cache_desc, None, Some(&mut cached)) }?;
            let cached = cached.context("Could not allocate cached window GPU texture.")?;
            self.last_tex = Some((cached, desc.Width, desc.Height, desc.Format));
        }

        let cache_tex = self.last_tex.as_ref().unwrap().0.clone();
        unsafe {
            context.CopyResource(&cache_tex, &src_tex);
        }
        let _ = frame.Close();

        let next_crop = compute_cropped_source_rect(self.window_id, content_w, content_h);
        let size_changed = next_crop.2 != self.crop_rect.2 || next_crop.3 != self.crop_rect.3;
        self.crop_rect = next_crop;
        self.last_stamp = stamp;
        self.has_frame = true;

        Ok(Some((stamp, arrived_100ns, size_changed)))
    }
}

impl Drop for WindowSession {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.arrived_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn create_atlas_canvas(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, ID3D11RenderTargetView)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width.max(2),
        Height: height.max(2),
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ..Default::default()
    };
    let mut tex = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }?;
    let tex = tex.context("Could not allocate Coherence Atlas BGRA texture.")?;
    let mut rtv = None;
    unsafe { device.CreateRenderTargetView(&tex, None, Some(&mut rtv)) }?;
    let rtv = rtv.context("Could not create Coherence Atlas RTV.")?;
    Ok((tex, rtv))
}

/// Per-window WGC GPU Texture Atlas capture backend feeding the single hardware encoder pipeline.
pub(super) struct WgcWindowAtlasCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    capture_device: IDirect3DDevice,
    interop: IGraphicsCaptureItemInterop,
    wake: Arc<CaptureWake>,
    bridge: Arc<CoherenceAtlasBridge>,
    sessions: HashMap<u64, WindowSession>,
    failed_backoff: HashMap<u64, Instant>,
    planner: AtlasLayoutPlanner,
    current_layout: Option<AtlasLayout>,
    atlas_canvas: Option<(ID3D11Texture2D, ID3D11RenderTargetView, u32, u32)>,
    blitter: Option<AtlasBlitter>,
    last_targets: Vec<AtlasWindowTarget>,
    last_desired_revision: u64,
    published_revision: u64,
    started_at: Instant,
    has_published_first_frame: bool,
    log_enabled: bool,
}

impl WgcWindowAtlasCapture {
    pub(super) fn start(
        gpu: &VideoDevice,
        wake: &Arc<CaptureWake>,
        bridge: Arc<CoherenceAtlasBridge>,
        encoder_width: u32,
        encoder_height: u32,
        log_enabled: bool,
    ) -> Result<Self> {
        let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()
            .context("Could not get GraphicsCaptureItem interop factory for Atlas.")?;
        let dxgi: IDXGIDevice = gpu.device.cast()?;
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .context("Could not wrap D3D11 device for WGC Atlas.")?;
        let capture_device: IDirect3DDevice = inspectable.cast()?;

        let mut atlas = Self {
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            capture_device,
            interop,
            wake: Arc::clone(wake),
            bridge,
            sessions: HashMap::with_capacity(MAX_ATLAS_WINDOWS),
            failed_backoff: HashMap::new(),
            planner: AtlasLayoutPlanner::with_preferred_canvas(encoder_width, encoder_height),
            current_layout: None,
            atlas_canvas: None,
            blitter: None,
            last_targets: Vec::new(),
            last_desired_revision: 0,
            published_revision: 0,
            started_at: Instant::now(),
            has_published_first_frame: false,
            log_enabled,
        };
        let _ = atlas.sync_sessions();
        Ok(atlas)
    }

    pub(super) fn has_capturable_sessions(&self) -> bool {
        !self.sessions.is_empty()
    }

    pub(super) fn desired_revision(&self) -> u64 {
        self.last_desired_revision
    }

    /// Synchronizes active WGC per-window sessions against `bridge.desired_snapshot()`.
    /// Immediately drops closed/minimized windows and respects [`MAX_ATLAS_WINDOWS`].
    fn sync_sessions(&mut self) -> bool {
        let now = Instant::now();
        let mut changed = false;

        // Immediately drop sessions whose window closed or became minimized.
        let dead_ids: Vec<u64> = self
            .sessions
            .iter()
            .filter_map(|(&id, s)| {
                (s.closed.load(Ordering::Acquire) || !is_hwnd_capturable(id)).then_some(id)
            })
            .collect();
        for id in dead_ids {
            self.sessions.remove(&id);
            changed = true;
        }

        let desired = self.bridge.desired_snapshot();
        if desired.revision != self.last_desired_revision {
            self.last_desired_revision = desired.revision;
            self.last_targets = desired.targets;
            let desired_ids: HashSet<u64> = self.last_targets.iter().map(|t| t.window_id).collect();
            let before = self.sessions.len();
            self.sessions.retain(|id, _| desired_ids.contains(id));
            if self.sessions.len() != before {
                changed = true;
            }
            self.failed_backoff.retain(|id, _| desired_ids.contains(id));
        }

        // Open WGC sessions for any newly requested capturable windows up to MAX_ATLAS_WINDOWS.
        for target in &self.last_targets {
            if self.sessions.len() >= MAX_ATLAS_WINDOWS {
                break;
            }
            let id = target.window_id;
            if self.sessions.contains_key(&id) {
                continue;
            }
            if let Some(&failed_at) = self.failed_backoff.get(&id)
                && now.saturating_duration_since(failed_at) < CREATE_FAILURE_BACKOFF
            {
                continue;
            }
            if !is_hwnd_capturable(id) {
                continue;
            }
            match WindowSession::start(id, &self.interop, &self.capture_device, &self.wake) {
                Ok(session) => {
                    self.sessions.insert(id, session);
                    self.failed_backoff.remove(&id);
                    changed = true;
                }
                Err(err) => {
                    self.failed_backoff.insert(id, now);
                    if self.log_enabled {
                        eprintln!(
                            "[remoters:win] WGC CreateForWindow skipped HWND={id:#x}: {err:#}"
                        );
                    }
                }
            }
        }

        changed
    }

    fn blit_placement(
        &mut self,
        placement: &AtlasPlacement,
        atlas_tex: &ID3D11Texture2D,
        atlas_rtv: &ID3D11RenderTargetView,
        atlas_w: u32,
        atlas_h: u32,
    ) -> Result<()> {
        let Some(session) = self.sessions.get(&placement.window_id) else {
            return Ok(());
        };
        let Some((src_tex, tex_w, tex_h, src_fmt)) = session.last_tex.as_ref() else {
            return Ok(());
        };
        let (sx, sy, sw, sh) = session.crop_rect;
        let clamped_sx = sx.min(tex_w.saturating_sub(1));
        let clamped_sy = sy.min(tex_h.saturating_sub(1));
        let avail_w = tex_w.saturating_sub(clamped_sx);
        let avail_h = tex_h.saturating_sub(clamped_sy);
        let copy_w = sw.min(avail_w);
        let copy_h = sh.min(avail_h);
        if copy_w == 0 || copy_h == 0 {
            return Ok(());
        }

        let dst_x = placement.atlas_rect.x.max(0) as u32;
        let dst_y = placement.atlas_rect.y.max(0) as u32;
        let dst_w = placement.atlas_rect.width;
        let dst_h = placement.atlas_rect.height;
        if dst_x >= atlas_w || dst_y >= atlas_h || dst_w == 0 || dst_h == 0 {
            return Ok(());
        }

        // Fast zero-shader GPU path for 1:1 unscaled BGRA tiles.
        if !placement.needs_scale
            && *src_fmt == DXGI_FORMAT_B8G8R8A8_UNORM
            && copy_w == dst_w
            && copy_h == dst_h
            && dst_x.saturating_add(copy_w) <= atlas_w
            && dst_y.saturating_add(copy_h) <= atlas_h
        {
            let src_box = D3D11_BOX {
                left: clamped_sx,
                top: clamped_sy,
                front: 0,
                right: clamped_sx + copy_w,
                bottom: clamped_sy + copy_h,
                back: 1,
            };
            unsafe {
                self.context.CopySubresourceRegion(
                    atlas_tex,
                    0,
                    dst_x,
                    dst_y,
                    0,
                    src_tex,
                    0,
                    Some(&src_box),
                );
            }
            return Ok(());
        }

        // GPU bilinear shader blit for downscaled unfocused windows or mismatched dimensions.
        let src_tex_cloned = src_tex.clone();
        if self.blitter.is_none() {
            self.blitter = Some(AtlasBlitter::new(&self.device)?);
        }
        self.blitter.as_mut().unwrap().blit(
            &self.device,
            &self.context,
            &src_tex_cloned,
            (clamped_sx, clamped_sy, copy_w, copy_h),
            atlas_rtv,
            placement.atlas_rect,
        )
    }

    pub(super) fn acquire(&mut self) -> Result<Option<AcquiredInput>> {
        let sessions_changed = self.sync_sessions();
        if self.sessions.is_empty() {
            self.current_layout = None;
            self.bridge.publish_layout(None);
            return Ok(None);
        }

        let mut dirty_windows: HashSet<u64> = HashSet::new();
        let mut size_changed = false;
        let mut newest_stamp = 0i64;
        let mut newest_arrived = 0i64;
        let mut failed_ids: Vec<u64> = Vec::new();

        for (&id, session) in &mut self.sessions {
            let was_dirty = session.dirty.swap(false, Ordering::AcqRel);
            if !was_dirty && session.has_frame {
                continue;
            }
            match session.drain_latest_frame(&self.device, &self.context, &self.capture_device) {
                Ok(Some((stamp, arrived_100ns, resized))) => {
                    dirty_windows.insert(id);
                    size_changed |= resized;
                    if stamp > newest_stamp {
                        newest_stamp = stamp;
                    }
                    if arrived_100ns > newest_arrived {
                        newest_arrived = arrived_100ns;
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    if self.log_enabled {
                        eprintln!(
                            "[remoters:win] WGC window frame error for HWND={id:#x}: {err:#}; dropping session"
                        );
                    }
                    failed_ids.push(id);
                }
            }
        }

        let mut dropped_failed = false;
        if !failed_ids.is_empty() {
            let now = Instant::now();
            for id in failed_ids {
                self.sessions.remove(&id);
                self.failed_backoff.insert(id, now);
                dropped_failed = true;
            }
            if self.sessions.is_empty() {
                self.current_layout = None;
                self.bridge.publish_layout(None);
                return Ok(None);
            }
        }

        let topology_changed = sessions_changed || dropped_failed || size_changed;
        if !topology_changed && dirty_windows.is_empty() && self.has_published_first_frame {
            return Ok(None);
        }

        // Wait briefly on startup so the very first Atlas IDR paints all open windows cleanly.
        if !self.has_published_first_frame {
            let ready_count = self.sessions.values().filter(|s| s.has_frame).count();
            if ready_count == 0 {
                return Ok(None);
            }
            if ready_count < self.sessions.len() && self.started_at.elapsed() < INITIAL_PAINT_GRACE
            {
                return Ok(None);
            }
        }

        // Replan layout whenever window topology or dimensions changed (or first frame).
        let mut layout_changed = false;
        if topology_changed || self.current_layout.is_none() || !self.has_published_first_frame {
            let mut active_inputs: Vec<AtlasWindowTarget> = Vec::with_capacity(self.sessions.len());
            for target in &self.last_targets {
                if let Some(session) = self.sessions.get(&target.window_id) {
                    let (w, h) = (session.crop_rect.2.max(2), session.crop_rect.3.max(2));
                    active_inputs.push(AtlasWindowTarget {
                        window_id: target.window_id,
                        width: w,
                        height: h,
                        is_focused: target.is_focused,
                        is_popup: target.is_popup,
                        z_order: target.z_order,
                    });
                }
            }
            let Some(next_layout) = self.planner.plan(&active_inputs, Instant::now()) else {
                self.current_layout = None;
                self.bridge.publish_layout(None);
                return Ok(None);
            };
            layout_changed = self.current_layout.as_ref() != Some(&next_layout);
            self.current_layout = Some(next_layout);
        }

        let layout = self.current_layout.clone().unwrap();
        let mut canvas_recreated = false;
        let need_canvas = !matches!(
            self.atlas_canvas,
            Some((_, _, w, h)) if w == layout.atlas_width && h == layout.atlas_height
        );
        if need_canvas {
            let (tex, rtv) =
                create_atlas_canvas(&self.device, layout.atlas_width, layout.atlas_height)?;
            self.atlas_canvas = Some((tex, rtv, layout.atlas_width, layout.atlas_height));
            canvas_recreated = true;
        }

        let (atlas_tex, atlas_rtv, atlas_w, atlas_h) = {
            let (tex, rtv, w, h) = self.atlas_canvas.as_ref().unwrap();
            (tex.clone(), rtv.clone(), *w, *h)
        };

        let need_full_redraw =
            canvas_recreated || layout.full_repack || !self.has_published_first_frame;
        if need_full_redraw {
            unsafe {
                self.context
                    .ClearRenderTargetView(&atlas_rtv, &ATLAS_BG_RGBA);
            }
            for placement in &layout.placements {
                let _ = self.blit_placement(placement, &atlas_tex, &atlas_rtv, atlas_w, atlas_h);
            }
        } else {
            // Event/dirty-driven fast path: blit ONLY windows whose WGC FrameArrived fired.
            for placement in &layout.placements {
                if dirty_windows.contains(&placement.window_id) {
                    let _ =
                        self.blit_placement(placement, &atlas_tex, &atlas_rtv, atlas_w, atlas_h);
                }
            }
        }
        unsafe {
            self.context.Flush();
        }

        if layout_changed || !self.has_published_first_frame {
            self.published_revision = self.published_revision.wrapping_add(1).max(1);
            self.bridge
                .publish_layout(Some(PublishedAtlasLayout::from_layout(
                    &layout,
                    self.published_revision,
                )));
        }
        self.has_published_first_frame = true;

        let now_100ns = query_qpc_100ns();
        let capture_stamp = if newest_stamp > 0 {
            newest_stamp
        } else {
            now_100ns
        };
        let arrived_100ns = if newest_arrived > 0 {
            newest_arrived
        } else {
            now_100ns
        };

        Ok(Some(AcquiredInput {
            texture: atlas_tex,
            source_width: atlas_w as i32,
            source_height: atlas_h as i32,
            capture_stamp,
            present_100ns: capture_stamp,
            arrived_100ns,
            _lease: InputLease::Atlas,
        }))
    }
}

impl Drop for WgcWindowAtlasCapture {
    fn drop(&mut self) {
        self.sessions.clear();
        self.atlas_canvas = None;
        self.blitter = None;
        self.bridge.publish_layout(None);
    }
}
