use crate::client::input::ViewportRect;
use anyhow::{anyhow, bail, ensure, Context, Result};
use bytes::Bytes;
use std::ffi::c_void;
use std::mem::{size_of, ManuallyDrop};
use std::ptr;
use std::slice;
use windows::core::{s, w, Interface, GUID, HRESULT, PCSTR};
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_MODE_DESC, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory, IDXGIFactory1, IDXGISwapChain,
    DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_EFFECT_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

#[derive(Clone, Copy, Debug)]
struct Nv12Layout {
    stride: usize,
    rows: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl Nv12Layout {
    fn packed(width: usize, height: usize) -> Self {
        Self {
            stride: width,
            rows: height,
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    unsafe fn from_type(mt: &IMFMediaType) -> Result<Self> {
        let size = mt.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as usize, size as u32 as usize);
        ensure!((2..=8192).contains(&w) && (2..=8192).contains(&h), "invalid NV12 size");
        let mut layout = Self::packed(w, h);
        layout.stride = mt.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(w as u32) as usize;
        for key in [MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE] {
            let mut area = MFVideoArea::default();
            let bytes =
                slice::from_raw_parts_mut(ptr::addr_of_mut!(area).cast(), size_of::<MFVideoArea>());
            if mt.GetBlob(&key, bytes, None).is_ok() {
                let (x, y) = (area.OffsetX.value as i32, area.OffsetY.value as i32);
                let (cw, ch) = (area.Area.cx, area.Area.cy);
                if x >= 0
                    && y >= 0
                    && cw >= 2
                    && ch >= 2
                    && cw <= w as i32 - x
                    && ch <= h as i32 - y
                {
                    layout.x = x as usize & !1;
                    layout.y = y as usize & !1;
                    layout.width = cw as usize & !1;
                    layout.height = ch as usize & !1;
                    break;
                }
            }
        }
        Ok(layout)
    }
}

struct CasSharpenPass {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    cb: ID3D11Buffer,
}

#[repr(C)]
struct CasConstants {
    inv_w: f32,
    inv_h: f32,
    sharpness: f32,
    _pad: f32,
}

const CAS_VS_HLSL: &str = r#"
struct VSOut { float4 pos : SV_POSITION; float2 uv : TEXCOORD0; };
VSOut main(uint id : SV_VertexID) {
    VSOut o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.uv = uv;
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}
"#;

const CAS_PS_HLSL: &str = r#"
Texture2D tex : register(t0);
SamplerState smp : register(s0);
cbuffer Params : register(b0) { float2 invSize; float sharpness; float pad; };
float4 main(float4 pos : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET {
    float3 e = tex.Sample(smp, uv).rgb;
    if (sharpness <= 0.001) return float4(e, 1.0);
    float3 b = tex.Sample(smp, uv + float2(0.0, -invSize.y)).rgb;
    float3 d = tex.Sample(smp, uv + float2(-invSize.x, 0.0)).rgb;
    float3 f = tex.Sample(smp, uv + float2(invSize.x, 0.0)).rgb;
    float3 h = tex.Sample(smp, uv + float2(0.0, invSize.y)).rgb;
    float3 mn = min(min(min(d, e), min(f, b)), h);
    float3 mx = max(max(max(d, e), max(f, b)), h);
    float3 amp = saturate(min(mn, 1.0 - mx) * rcp(max(mx, 1e-4)));
    amp = sqrt(amp);
    float s = saturate(sharpness);
    float peak = -rcp(lerp(8.0, 5.0, s));
    float3 w = amp * peak * s;
    float3 outColor = (e + (b + d + f + h) * w) * rcp(1.0 + 4.0 * w);
    return float4(saturate(outColor), 1.0);
}
"#;

unsafe fn compile_hlsl(source: &str, target: PCSTR) -> Option<Vec<u8>> {
    type D3DCompileFn = unsafe extern "system" fn(
        *const c_void,
        usize,
        PCSTR,
        *const c_void,
        *const c_void,
        PCSTR,
        PCSTR,
        u32,
        u32,
        *mut *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT;

    let module = LoadLibraryW(w!("d3dcompiler_47.dll")).ok()?;
    let proc = GetProcAddress(module, s!("D3DCompile"))?;
    let d3d_compile: D3DCompileFn = std::mem::transmute(proc);

    let mut code_ptr: *mut c_void = ptr::null_mut();
    let mut err_ptr: *mut c_void = ptr::null_mut();
    let hr = d3d_compile(
        source.as_ptr().cast(),
        source.len(),
        PCSTR::null(),
        ptr::null(),
        ptr::null(),
        s!("main"),
        target,
        1 << 15, // D3DCOMPILE_OPTIMIZATION_LEVEL3
        0,
        &mut code_ptr,
        &mut err_ptr,
    );
    if !err_ptr.is_null() {
        let _err_blob = ID3DBlob::from_raw(err_ptr);
    }
    if hr.is_err() || code_ptr.is_null() {
        return None;
    }
    let blob = ID3DBlob::from_raw(code_ptr);
    let ptr = blob.GetBufferPointer() as *const u8;
    let len = blob.GetBufferSize();
    if ptr.is_null() || len == 0 {
        return None;
    }
    Some(slice::from_raw_parts(ptr, len).to_vec())
}

impl CasSharpenPass {
    unsafe fn try_new(device: &ID3D11Device) -> Option<Self> {
        let vs_bytes = compile_hlsl(CAS_VS_HLSL, s!("vs_5_0"))?;
        let ps_bytes = compile_hlsl(CAS_PS_HLSL, s!("ps_5_0"))?;

        let mut vs = None;
        device.CreateVertexShader(&vs_bytes, None, Some(&mut vs)).ok()?;
        let mut ps = None;
        device.CreatePixelShader(&ps_bytes, None, Some(&mut ps)).ok()?;

        let samp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        device.CreateSamplerState(&samp_desc, Some(&mut sampler)).ok()?;

        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<CasConstants>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let mut cb = None;
        device.CreateBuffer(&cb_desc, None, Some(&mut cb)).ok()?;

        log::info!("Client D3D11 CAS sharpen shader initialized");
        Some(Self {
            vs: vs?,
            ps: ps?,
            sampler: sampler?,
            cb: cb?,
        })
    }
}

/// Hardware H.264 decoder (Media Foundation + DXVA) paired with a zero-copy
/// D3D11 VideoProcessor NV12 -> BGRA renderer presenting directly to an HWND.
pub struct D3D11VideoPlayer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    swap_chain: IDXGISwapChain,
    back_buffer_w: u32,
    back_buffer_h: u32,

    vp_enum: Option<ID3D11VideoProcessorEnumerator>,
    vp: Option<ID3D11VideoProcessor>,
    out_view: Option<ID3D11VideoProcessorOutputView>,
    cas_pass: Option<CasSharpenPass>,
    cas_tex: Option<ID3D11Texture2D>,
    cas_srv: Option<ID3D11ShaderResourceView>,
    cas_vp_out: Option<ID3D11VideoProcessorOutputView>,
    back_rtv: Option<ID3D11RenderTargetView>,
    sharpness: f32,
    vp_src_w: u32,
    vp_src_h: u32,
    vp_dst_w: u32,
    vp_dst_h: u32,

    upload_tex: Option<ID3D11Texture2D>,
    upload_w: u32,
    upload_h: u32,

    mft: IMFTransform,
    dxgi_manager: Option<IMFDXGIDeviceManager>,
    layout: Nv12Layout,
    out_info: MFT_OUTPUT_STREAM_INFO,
    got_first_keyframe: bool,
    pub zero_copy_frames: u64,
    pub cpu_upload_frames: u64,
    pub stream_changes: u64,
    pub frames_in: u64,
    pub frames_out: u64,
    pub last_pts_lag_ms: i64,
    last_in_pts_us: u64,
    logged_sps: bool,
}

unsafe fn pick_best_gpu_adapter() -> Option<(IDXGIAdapter1, String)> {
    let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
    let mut best: Option<(IDXGIAdapter1, String, usize)> = None;
    for idx in 0..16u32 {
        let Ok(adapter) = factory.EnumAdapters1(idx) else {
            break;
        };
        let Ok(desc) = adapter.GetDesc1() else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        let vram = desc.DedicatedVideoMemory;
        if best.as_ref().map_or(true, |(_, _, bv)| vram > *bv) {
            best = Some((adapter, name, vram));
        }
    }
    best.map(|(a, n, _)| (a, n))
}

impl D3D11VideoPlayer {
    pub unsafe fn new(hwnd: HWND, init_w: u32, init_h: u32, win_w: u32, win_h: u32) -> Result<Self> {
        let mut device = None;
        let mut context = None;
        let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let picked = pick_best_gpu_adapter();
        if let Some((adapter, name)) = &picked {
            let res = D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            );
            if res.is_ok() && device.is_some() {
                log::info!("Client D3D11 using high-performance GPU: {name}");
            } else {
                device = None;
                context = None;
            }
        }
        if device.is_none() {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice")?;
            log::info!("Client D3D11 using default hardware GPU");
        }
        let device = device.context("missing ID3D11Device")?;
        let context = context.context("missing ID3D11DeviceContext")?;
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);

        let video_device: ID3D11VideoDevice = device.cast().context("ID3D11VideoDevice")?;
        let video_context: ID3D11VideoContext = context.cast().context("ID3D11VideoContext")?;

        let dxgi_device: IDXGIDevice = device.cast()?;
        let adapter = dxgi_device.GetAdapter()?;
        let factory: IDXGIFactory = adapter.GetParent()?;

        let bw = win_w.max(2);
        let bh = win_h.max(2);
        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: bw,
                Height: bh,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ..Default::default()
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            OutputWindow: hwnd,
            Windowed: true.into(),
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            Flags: 0,
        };
        let mut swap_chain = None;
        factory.CreateSwapChain(&device, &desc, &mut swap_chain).ok()?;
        let swap_chain = swap_chain.context("CreateSwapChain")?;

        let (mft, dxgi_manager, layout, out_info) =
            Self::create_decoder(&device, init_w.max(640) as usize, init_h.max(480) as usize)?;
        let cas_pass = CasSharpenPass::try_new(&device);

        let player = Self {
            device,
            context,
            video_device,
            video_context,
            swap_chain,
            back_buffer_w: bw,
            back_buffer_h: bh,
            vp_enum: None,
            vp: None,
            out_view: None,
            cas_pass,
            cas_tex: None,
            cas_srv: None,
            cas_vp_out: None,
            back_rtv: None,
            sharpness: 0.45,
            vp_src_w: 0,
            vp_src_h: 0,
            vp_dst_w: 0,
            vp_dst_h: 0,
            upload_tex: None,
            upload_w: 0,
            upload_h: 0,
            mft,
            dxgi_manager,
            layout,
            out_info,
            got_first_keyframe: false,
            zero_copy_frames: 0,
            cpu_upload_frames: 0,
            stream_changes: 0,
            frames_in: 0,
            frames_out: 0,
            last_pts_lag_ms: 0,
            last_in_pts_us: 0,
            logged_sps: false,
        };
        player.clear_black();
        Ok(player)
    }

    unsafe fn create_decoder(
        device: &ID3D11Device,
        width: usize,
        height: usize,
    ) -> Result<(IMFTransform, Option<IMFDXGIDeviceManager>, Nv12Layout, MFT_OUTPUT_STREAM_INFO)>
    {
        if let Ok(hw) = Self::configure_mft(Some(device), width, height) {
            log::info!("Client H.264 decoder initialized (DXVA hardware zero-copy)");
            return Ok(hw);
        }
        log::warn!("Client DXVA unavailable, falling back to system-memory H.264 MFT");
        Self::configure_mft(None, width, height)
    }

    unsafe fn configure_mft(
        device: Option<&ID3D11Device>,
        width: usize,
        height: usize,
    ) -> Result<(IMFTransform, Option<IMFDXGIDeviceManager>, Nv12Layout, MFT_OUTPUT_STREAM_INFO)>
    {
        const CLSID_MSH264_DECODER: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);
        const CODECAPI_AV_LOW_LATENCY_MODE: GUID =
            GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
        const CODECAPI_AV_DEC_VIDEO_FAST_DECODE_MODE: GUID =
            GUID::from_u128(0x6b529f7d_d3b1_49c6_a999_9ec6911bedbf);
        const CODECAPI_AV_DEC_NUM_WORKER_THREADS: GUID =
            GUID::from_u128(0x9561c3e8_ea9e_4435_9b1e_a93e691894d8);

        let mft: IMFTransform = CoCreateInstance(&CLSID_MSH264_DECODER, None, CLSCTX_INPROC_SERVER)?;
        if let Ok(attrs) = mft.GetAttributes() {
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            let _ = attrs.SetUINT32(&CODECAPI_AV_LOW_LATENCY_MODE, 1);
        }
        if let Ok(api) = mft.cast::<ICodecAPI>() {
            let v1 = VARIANT::from(1u32);
            let _ = api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &v1);
            let _ = api.SetValue(&CODECAPI_AV_DEC_VIDEO_FAST_DECODE_MODE, &v1);
            let _ = api.SetValue(&CODECAPI_AV_DEC_NUM_WORKER_THREADS, &v1);
        }

        let mut manager = None;
        if let Some(dev) = device {
            if mft
                .GetAttributes()
                .ok()
                .and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok())
                .unwrap_or(0)
                != 0
            {
                let (mut token, mut mgr) = (0u32, None);
                MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
                if let Some(mgr) = mgr {
                    mgr.ResetDevice(dev, token)?;
                    mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)?;
                    manager = Some(mgr);
                }
            }
        }
        if let Ok(attrs) = mft.GetAttributes() {
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            let _ = attrs.SetUINT32(&CODECAPI_AV_LOW_LATENCY_MODE, 1);
        }
        let input = MFCreateMediaType()?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        input.SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)?;
        input.SetUINT64(&MF_MT_FRAME_RATE, (120u64 << 32) | 1)?;
        input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        mft.SetInputType(0, &input, 0)?;

        let (layout, out_info) = Self::select_nv12_output(&mft)?;
        if let Ok(api) = mft.cast::<ICodecAPI>() {
            let v1 = VARIANT::from(1u32);
            let _ = api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &v1);
            let _ = api.SetValue(&CODECAPI_AV_DEC_NUM_WORKER_THREADS, &v1);
        }
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok((mft, manager, layout, out_info))
    }

    unsafe fn select_nv12_output(mft: &IMFTransform) -> Result<(Nv12Layout, MFT_OUTPUT_STREAM_INFO)> {
        for idx in 0..32 {
            let mt = mft.GetOutputAvailableType(0, idx)?;
            if mt.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                mft.SetOutputType(0, &mt, 0)?;
                let layout = Nv12Layout::from_type(&mft.GetOutputCurrentType(0)?)?;
                let info = mft.GetOutputStreamInfo(0)?;
                return Ok((layout, info));
            }
        }
        bail!("H.264 decoder did not offer NV12 output")
    }

    pub unsafe fn resize(&mut self, width: u32, height: u32) {
        let w = width.max(2);
        let h = height.max(2);
        if w == self.back_buffer_w && h == self.back_buffer_h {
            return;
        }
        self.context.ClearState();
        self.out_view = None;
        self.cas_vp_out = None;
        self.cas_srv = None;
        self.cas_tex = None;
        self.back_rtv = None;
        self.vp = None;
        self.vp_enum = None;
        if self
            .swap_chain
            .ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG(0))
            .is_ok()
        {
            self.back_buffer_w = w;
            self.back_buffer_h = h;
            self.clear_black();
        }
    }

    pub fn set_sharpness(&mut self, value: f32) {
        self.sharpness = value.clamp(0.0, 1.0);
    }

    pub fn current_video_size(&self) -> (u32, u32) {
        (self.layout.width as u32, self.layout.height as u32)
    }

    pub unsafe fn clear_black(&self) {
        if let Ok(back) = self.swap_chain.GetBuffer::<ID3D11Texture2D>(0) {
            let mut rtv = None;
            if self.device.CreateRenderTargetView(&back, None, Some(&mut rtv)).is_ok() {
                if let Some(rtv) = rtv {
                    self.context.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
                    let _ = self.swap_chain.Present(0, windows::Win32::Graphics::Dxgi::DXGI_PRESENT(0));
                }
            }
        }
    }

    pub unsafe fn decode_and_present(
        &mut self,
        data: &Bytes,
        pts_us: u64,
        is_keyframe: bool,
        present: bool,
    ) -> Result<bool> {
        if !self.got_first_keyframe {
            if !is_keyframe {
                return Ok(false);
            }
            self.got_first_keyframe = true;
        }

        let patched_buf = if is_keyframe {
            crate::client::sps::patch_annexb_sps_zero_reorder(data)
        } else {
            None
        };
        if is_keyframe && !self.logged_sps {
            self.logged_sps = true;
            let raw_hex = crate::client::sps::extract_sps_hex(data).unwrap_or_default();
            let patched_hex = patched_buf
                .as_deref()
                .and_then(crate::client::sps::extract_sps_hex)
                .unwrap_or_default();
            log::info!("Client SPS zero-reorder patch: raw=[{raw_hex}] -> patched=[{patched_hex}]");
        }
        let slice_data: &[u8] = patched_buf.as_deref().unwrap_or(data);

        let sample = MFCreateSample()?;
        let len = slice_data.len() as u32;
        let input = MFCreateMemoryBuffer(len)?;
        let mut ptr_bytes = ptr::null_mut();
        input.Lock(&mut ptr_bytes, None, None)?;
        ptr::copy_nonoverlapping(slice_data.as_ptr(), ptr_bytes, slice_data.len());
        input.Unlock()?;
        input.SetCurrentLength(len)?;
        sample.AddBuffer(&input)?;
        sample.SetSampleTime((pts_us as i64).saturating_mul(10))?;
        sample.SetSampleDuration(166_667)?;
        if is_keyframe {
            sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
        }

        if let Err(e) = self.mft.ProcessInput(0, &sample, 0) {
            if e.code() != MF_E_NOTACCEPTING {
                return Err(e.into());
            }
            self.drain_and_render(false)?;
            self.mft.ProcessInput(0, &sample, 0)?;
        }
        self.frames_in += 1;
        self.last_in_pts_us = pts_us;
        self.drain_and_render(present)
    }

    unsafe fn drain_and_render(&mut self, present: bool) -> Result<bool> {
        let mut presented = false;
        loop {
            let mut output = MFT_OUTPUT_DATA_BUFFER::default();
            if self.out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                let sample = MFCreateSample()?;
                let size = self
                    .out_info
                    .cbSize
                    .max((self.layout.stride * self.layout.rows * 3 / 2) as u32);
                let buf =
                    MFCreateAlignedMemoryBuffer(size, self.out_info.cbAlignment.saturating_sub(1))?;
                sample.AddBuffer(&buf)?;
                output.pSample = ManuallyDrop::new(Some(sample));
            }
            let res = self.mft.ProcessOutput(0, slice::from_mut(&mut output), &mut 0);
            let sample = ManuallyDrop::take(&mut output.pSample);
            drop(ManuallyDrop::take(&mut output.pEvents));
            match res {
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(presented),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.stream_changes += 1;
                    let (layout, info) = Self::select_nv12_output(&self.mft)?;
                    self.layout = layout;
                    self.out_info = info;
                    continue;
                }
                Err(e) => return Err(e.into()),
                Ok(_) => {}
            }
            if output.dwStatus & 0x300 == 0x300 {
                continue;
            }
            let Some(sample) = sample else { continue };
            self.frames_out += 1;
            if let Ok(out_pts_100ns) = sample.GetSampleTime() {
                let out_pts_us = (out_pts_100ns / 10).max(0) as u64;
                self.last_pts_lag_ms =
                    (self.last_in_pts_us as i64 - out_pts_us as i64) / 1000;
            }
            if !present {
                // Frame decoded to keep H.264 reference chain intact; skip GPU blit/present
                // because newer frames are already waiting in the queue.
                continue;
            }
            let buffer = sample.GetBufferByIndex(0)?;

            if let Ok(dxgi_buf) = buffer.cast::<IMFDXGIBuffer>() {
                let mut tex: Option<ID3D11Texture2D> = None;
                if dxgi_buf
                    .GetResource(&ID3D11Texture2D::IID, (&mut tex as *mut Option<ID3D11Texture2D>).cast())
                    .is_ok()
                {
                    if let Some(tex) = tex {
                        let subresource = dxgi_buf.GetSubresourceIndex().unwrap_or(0);
                        self.zero_copy_frames += 1;
                        self.render_nv12_texture(&tex, subresource)?;
                        presented = true;
                        continue;
                    }
                }
            }

            // Fallback: copy CPU NV12 buffer into staging/dynamic GPU NV12 texture
            self.cpu_upload_frames += 1;
            let tex = self.upload_cpu_nv12(&buffer)?;
            self.render_nv12_texture(&tex, 0)?;
            presented = true;
        }
    }

    unsafe fn upload_cpu_nv12(&mut self, buffer: &IMFMediaBuffer) -> Result<ID3D11Texture2D> {
        let w = (self.layout.width as u32).max(2) & !1;
        let h = (self.layout.height as u32).max(2) & !1;
        if self.upload_tex.is_none() || self.upload_w != w || self.upload_h != h {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
            };
            let mut tex = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            self.upload_tex = tex;
            self.upload_w = w;
            self.upload_h = h;
        }
        let tex = self.upload_tex.clone().context("upload_tex")?;

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.context.Map(&tex, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
        let copy_res = (|| -> Result<()> {
            let dst_pitch = mapped.RowPitch as usize;
            let dst_base = mapped.pData as *mut u8;
            if let Ok(two) = buffer.cast::<IMF2DBuffer2>() {
                let (mut first, mut base, mut pitch, mut len) =
                    (ptr::null_mut(), ptr::null_mut(), 0, 0);
                two.Lock2DSize(
                    MF2DBuffer_LockFlags_Read,
                    &mut first,
                    &mut pitch,
                    &mut base,
                    &mut len,
                )?;
                let res = if pitch > 0 {
                    let src_pitch = pitch as usize;
                    let src_y = first.add(self.layout.y * src_pitch + self.layout.x);
                    for row in 0..h as usize {
                        ptr::copy_nonoverlapping(
                            src_y.add(row * src_pitch),
                            dst_base.add(row * dst_pitch),
                            w as usize,
                        );
                    }
                    let src_uv = first.add(
                        (self.layout.rows + self.layout.y / 2) * src_pitch + self.layout.x,
                    );
                    let dst_uv = dst_base.add(h as usize * dst_pitch);
                    for row in 0..(h as usize / 2) {
                        ptr::copy_nonoverlapping(
                            src_uv.add(row * src_pitch),
                            dst_uv.add(row * dst_pitch),
                            w as usize,
                        );
                    }
                    Ok(())
                } else {
                    Err(anyhow!("negative NV12 pitch"))
                };
                two.Unlock2D()?;
                res
            } else {
                let (mut bytes, mut _len) = (ptr::null_mut(), 0);
                buffer.Lock(&mut bytes, None, Some(&mut _len))?;
                let src_pitch = self.layout.stride;
                let src_y = bytes.add(self.layout.y * src_pitch + self.layout.x);
                for row in 0..h as usize {
                    ptr::copy_nonoverlapping(
                        src_y.add(row * src_pitch),
                        dst_base.add(row * dst_pitch),
                        w as usize,
                    );
                }
                let src_uv = bytes
                    .add((self.layout.rows + self.layout.y / 2) * src_pitch + self.layout.x);
                let dst_uv = dst_base.add(h as usize * dst_pitch);
                for row in 0..(h as usize / 2) {
                    ptr::copy_nonoverlapping(
                        src_uv.add(row * src_pitch),
                        dst_uv.add(row * dst_pitch),
                        w as usize,
                    );
                }
                buffer.Unlock()?;
                Ok(())
            }
        })();
        self.context.Unmap(&tex, 0);
        copy_res?;
        Ok(tex)
    }

    unsafe fn ensure_video_processor(&mut self, src_w: u32, src_h: u32) -> Result<()> {
        if self.vp.is_some()
            && self.vp_src_w == src_w
            && self.vp_src_h == src_h
            && self.vp_dst_w == self.back_buffer_w
            && self.vp_dst_h == self.back_buffer_h
        {
            return Ok(());
        }
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: windows::Win32::Graphics::Dxgi::Common::DXGI_RATIONAL {
                Numerator: 120,
                Denominator: 1,
            },
            InputWidth: src_w,
            InputHeight: src_h,
            OutputFrameRate: windows::Win32::Graphics::Dxgi::Common::DXGI_RATIONAL {
                Numerator: 120,
                Denominator: 1,
            },
            OutputWidth: self.back_buffer_w,
            OutputHeight: self.back_buffer_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let vp_enum = self.video_device.CreateVideoProcessorEnumerator(&desc)?;
        let vp = self.video_device.CreateVideoProcessor(&vp_enum, 0)?;

        // BT.709 Full-Range (0-255) matching macOS ScreenCaptureKit FullRange NV12 (zero GPU overhead)
        let in_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
            _bitfield: (1u32 << 2) | (2u32 << 4),
        };
        let out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
            _bitfield: 2u32 << 4,
        };
        self.video_context.VideoProcessorSetStreamColorSpace(&vp, 0, &in_cs);
        self.video_context.VideoProcessorSetOutputColorSpace(&vp, &out_cs);
        self.video_context
            .VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
        self.video_context.VideoProcessorSetOutputBackgroundColor(
            &vp,
            false,
            &D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA {
                        R: 0.0,
                        G: 0.0,
                        B: 0.0,
                        A: 1.0,
                    },
                },
            },
        );

        let back_buffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
        let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut out_view = None;
        self.video_device.CreateVideoProcessorOutputView(
            &back_buffer,
            &vp_enum,
            &out_view_desc,
            Some(&mut out_view),
        )?;

        let mut cas_tex = None;
        let mut cas_srv = None;
        let mut cas_vp_out = None;
        let mut back_rtv = None;
        if self.cas_pass.is_some() {
            let td = D3D11_TEXTURE2D_DESC {
                Width: self.back_buffer_w,
                Height: self.back_buffer_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            if self.device.CreateTexture2D(&td, None, Some(&mut cas_tex)).is_ok() {
                if let Some(ref ctex) = cas_tex {
                    let _ = self.device.CreateShaderResourceView(ctex, None, Some(&mut cas_srv));
                    let _ = self.video_device.CreateVideoProcessorOutputView(
                        ctex,
                        &vp_enum,
                        &out_view_desc,
                        Some(&mut cas_vp_out),
                    );
                    let _ = self.device.CreateRenderTargetView(&back_buffer, None, Some(&mut back_rtv));
                }
            }
        }

        self.vp_enum = Some(vp_enum);
        self.vp = Some(vp);
        self.out_view = out_view;
        self.cas_tex = cas_tex;
        self.cas_srv = cas_srv;
        self.cas_vp_out = cas_vp_out;
        self.back_rtv = back_rtv;
        self.vp_src_w = src_w;
        self.vp_src_h = src_h;
        self.vp_dst_w = self.back_buffer_w;
        self.vp_dst_h = self.back_buffer_h;
        Ok(())
    }

    unsafe fn render_nv12_texture(&mut self, tex: &ID3D11Texture2D, subresource: u32) -> Result<()> {
        let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut tex_desc);
        let src_w = self.layout.width.min(tex_desc.Width as usize) as u32;
        let src_h = self.layout.height.min(tex_desc.Height as usize) as u32;
        self.ensure_video_processor(tex_desc.Width, tex_desc.Height)?;

        let vp_enum = self.vp_enum.as_ref().context("vp_enum")?;
        let vp = self.vp.as_ref().context("vp")?;
        let out_view = self.out_view.as_ref().context("out_view")?;

        let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: subresource,
                },
            },
        };
        let mut in_view = None;
        self.video_device.CreateVideoProcessorInputView(
            tex,
            vp_enum,
            &in_view_desc,
            Some(&mut in_view),
        )?;
        let in_view = in_view.context("input view")?;

        let src_rect = RECT {
            left: self.layout.x as i32,
            top: self.layout.y as i32,
            right: (self.layout.x as u32 + src_w) as i32,
            bottom: (self.layout.y as u32 + src_h) as i32,
        };
        let fit = ViewportRect::fit(
            self.back_buffer_w as i32,
            self.back_buffer_h as i32,
            src_w,
            src_h,
        );
        let dst_rect = RECT {
            left: fit.left,
            top: fit.top,
            right: fit.left + fit.width,
            bottom: fit.top + fit.height,
        };
        let target_rect = RECT {
            left: 0,
            top: 0,
            right: self.back_buffer_w as i32,
            bottom: self.back_buffer_h as i32,
        };

        self.video_context
            .VideoProcessorSetStreamSourceRect(vp, 0, true, Some(&src_rect));
        self.video_context
            .VideoProcessorSetStreamDestRect(vp, 0, true, Some(&dst_rect));
        self.video_context
            .VideoProcessorSetOutputTargetRect(vp, true, Some(&target_rect));

        let use_cas = self.sharpness > 0.001
            && self.cas_pass.is_some()
            && self.cas_vp_out.is_some()
            && self.cas_srv.is_some()
            && self.back_rtv.is_some();
        let target_vp_view = if use_cas {
            self.cas_vp_out.as_ref().context("cas_vp_out")?
        } else {
            out_view
        };

        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(in_view)),
            ..Default::default()
        };
        let blt_res = self
            .video_context
            .VideoProcessorBlt(vp, target_vp_view, 0, slice::from_ref(&stream));
        drop(ManuallyDrop::take(&mut stream.pInputSurface));
        blt_res?;

        if use_cas {
            if let (Some(cas), Some(srv), Some(rtv)) =
                (&self.cas_pass, &self.cas_srv, &self.back_rtv)
            {
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                if self
                    .context
                    .Map(&cas.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                    .is_ok()
                {
                    let c = CasConstants {
                        inv_w: 1.0 / (self.back_buffer_w.max(1) as f32),
                        inv_h: 1.0 / (self.back_buffer_h.max(1) as f32),
                        sharpness: self.sharpness,
                        _pad: 0.0,
                    };
                    ptr::copy_nonoverlapping(&c, mapped.pData as *mut CasConstants, 1);
                    self.context.Unmap(&cas.cb, 0);
                }

                let vp_rect = D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: self.back_buffer_w as f32,
                    Height: self.back_buffer_h as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                };
                self.context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
                self.context.RSSetViewports(Some(&[vp_rect]));
                self.context.IASetInputLayout(None);
                self.context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                self.context.VSSetShader(&cas.vs, None);
                self.context.PSSetShader(&cas.ps, None);
                self.context.PSSetSamplers(0, Some(&[Some(cas.sampler.clone())]));
                self.context.PSSetConstantBuffers(0, Some(&[Some(cas.cb.clone())]));
                self.context.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
                self.context.Draw(3, 0);
                // Unbind SRV immediately so the next frame's VideoProcessorBlt has exclusive write access.
                self.context.PSSetShaderResources(0, Some(&[None]));
                self.context.OMSetRenderTargets(None, None);
            }
        }

        let _ = self
            .swap_chain
            .Present(0, windows::Win32::Graphics::Dxgi::DXGI_PRESENT(0));
        Ok(())
    }
}

impl Drop for D3D11VideoPlayer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if self.dxgi_manager.is_some() {
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    #[test]
    fn probe_mft_internal_buffering_on_local_gpu() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();

            let mut dev = None;
            if let Some((adapter, name)) = pick_best_gpu_adapter() {
                eprintln!("Probe GPU: {name}");
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    None,
                )
                .unwrap();
            }
            let dev = dev.unwrap();
            let _ = dev.cast::<ID3D11Multithread>().unwrap().SetMultithreadProtected(true);

            // Encode 10 2560x1600 H.264 frames with MF software/HW H.264 encoder (or nvenc)
            const CLSID_H264_ENC: GUID = GUID::from_u128(0x6ca50344_051a_4ded_9779_a43305165e35);
            let enc: IMFTransform = CoCreateInstance(&CLSID_H264_ENC, None, CLSCTX_INPROC_SERVER).unwrap();
            if let Ok(a) = enc.GetAttributes() { let _ = a.SetUINT32(&MF_LOW_LATENCY, 1); }
            let (w, h) = (1920u64, 1080u64);
            let out_mt = MFCreateMediaType().unwrap();
            out_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
            out_mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).unwrap();
            out_mt.SetUINT64(&MF_MT_FRAME_SIZE, (w << 32) | h).unwrap();
            out_mt.SetUINT64(&MF_MT_FRAME_RATE, (60u64 << 32) | 1).unwrap();
            out_mt.SetUINT32(&MF_MT_AVG_BITRATE, 10_000_000).unwrap();
            out_mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).unwrap();
            out_mt.SetUINT32(&MF_MT_MPEG2_PROFILE, 100).unwrap(); // High Profile (like macOS High_AutoLevel)
            enc.SetOutputType(0, &out_mt, 0).unwrap();
            let in_mt = MFCreateMediaType().unwrap();
            in_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
            in_mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).unwrap();
            in_mt.SetUINT64(&MF_MT_FRAME_SIZE, (w << 32) | h).unwrap();
            in_mt.SetUINT64(&MF_MT_FRAME_RATE, (60u64 << 32) | 1).unwrap();
            in_mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).unwrap();
            enc.SetInputType(0, &in_mt, 0).unwrap();
            let enc_out_info = enc.GetOutputStreamInfo(0).unwrap();
            enc.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).unwrap();
            enc.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).unwrap();

            let mut packets: Vec<(Vec<u8>, u64, bool)> = Vec::new();
            let nv12_len = (w * h * 3 / 2) as u32;
            for i in 0..12u64 {
                let s = MFCreateSample().unwrap();
                let b = MFCreateMemoryBuffer(nv12_len).unwrap();
                let mut p = ptr::null_mut();
                b.Lock(&mut p, None, None).unwrap();
                ptr::write_bytes(p, 30 + (i * 15) as u8, (w * h) as usize);
                ptr::write_bytes(p.add((w * h) as usize), 128, (w * h / 2) as usize);
                b.Unlock().unwrap();
                b.SetCurrentLength(nv12_len).unwrap();
                s.AddBuffer(&b).unwrap();
                s.SetSampleTime((i * 16_666 * 10) as i64).unwrap();
                s.SetSampleDuration(166_667).unwrap();
                enc.ProcessInput(0, &s, 0).unwrap();
                loop {
                    let mut ob = MFT_OUTPUT_DATA_BUFFER::default();
                    if enc_out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                        let os = MFCreateSample().unwrap();
                        let obuf = MFCreateMemoryBuffer(enc_out_info.cbSize.max(2 * 1024 * 1024)).unwrap();
                        os.AddBuffer(&obuf).unwrap();
                        ob.pSample = ManuallyDrop::new(Some(os));
                    }
                    let res = enc.ProcessOutput(0, slice::from_mut(&mut ob), &mut 0);
                    let os = ManuallyDrop::take(&mut ob.pSample);
                    drop(ManuallyDrop::take(&mut ob.pEvents));
                    match res {
                        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                        Err(e) => { eprintln!("enc loop err: {e:?}"); break; }
                        Ok(_) => {}
                    }
                    if let Some(os) = os {
                        let buf = os.GetBufferByIndex(0).unwrap();
                        let (mut bp, mut blen) = (ptr::null_mut(), 0);
                        buf.Lock(&mut bp, None, Some(&mut blen)).unwrap();
                        let v = slice::from_raw_parts(bp, blen as usize).to_vec();
                        buf.Unlock().unwrap();
                        let kf = os.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
                        let pts = (os.GetSampleTime().unwrap_or(0) / 10) as u64;
                        packets.push((v, pts, kf));
                    }
                }
            }
            let _ = enc.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
            loop {
                let mut ob = MFT_OUTPUT_DATA_BUFFER::default();
                if enc_out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                    let os = MFCreateSample().unwrap();
                    let obuf = MFCreateMemoryBuffer(enc_out_info.cbSize.max(2 * 1024 * 1024)).unwrap();
                    os.AddBuffer(&obuf).unwrap();
                    ob.pSample = ManuallyDrop::new(Some(os));
                }
                let res = enc.ProcessOutput(0, slice::from_mut(&mut ob), &mut 0);
                let os = ManuallyDrop::take(&mut ob.pSample);
                drop(ManuallyDrop::take(&mut ob.pEvents));
                match res {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(e) => { eprintln!("enc out err: {e:?}"); break; }
                    Ok(_) => {}
                }
                if let Some(os) = os {
                    let buf = os.GetBufferByIndex(0).unwrap();
                    let (mut bp, mut blen) = (ptr::null_mut(), 0);
                    buf.Lock(&mut bp, None, Some(&mut blen)).unwrap();
                    let v = slice::from_raw_parts(bp, blen as usize).to_vec();
                    buf.Unlock().unwrap();
                    let kf = os.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
                    let pts = (os.GetSampleTime().unwrap_or(0) / 10) as u64;
                    packets.push((v, pts, kf));
                }
            }
            eprintln!("Encoded {} packets", packets.len());
            assert!(!packets.is_empty());

            // 1) Simulate Apple VideoToolbox SPS (stripped VUI, no bitstream_restriction_flag)
            //    and measure buffered frames WITHOUT patch vs WITH patch!
            let run_decode = |label: &str, pkts: &[(Vec<u8>, u64, bool)]| -> usize {
                let (mft, _mgr, mut layout, mut info) =
                    D3D11VideoPlayer::configure_mft(Some(&dev), 1920, 1080).unwrap();
                let mut total_out = 0usize;
                for (idx, (data, pts, kf)) in pkts.iter().enumerate() {
                    let s = MFCreateSample().unwrap();
                    let b = MFCreateMemoryBuffer(data.len() as u32).unwrap();
                    let mut p = ptr::null_mut();
                    b.Lock(&mut p, None, None).unwrap();
                    ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                    b.Unlock().unwrap();
                    b.SetCurrentLength(data.len() as u32).unwrap();
                    s.AddBuffer(&b).unwrap();
                    s.SetSampleTime((*pts as i64) * 10).unwrap();
                    s.SetSampleDuration(166_667).unwrap();
                    if *kf { let _ = s.SetUINT32(&MFSampleExtension_CleanPoint, 1); }
                    mft.ProcessInput(0, &s, 0).unwrap();
                    loop {
                        let mut ob = MFT_OUTPUT_DATA_BUFFER::default();
                        if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                            let os = MFCreateSample().unwrap();
                            let obuf = MFCreateAlignedMemoryBuffer(
                                info.cbSize.max((layout.stride * layout.rows * 3 / 2) as u32),
                                info.cbAlignment.saturating_sub(1),
                            ).unwrap();
                            os.AddBuffer(&obuf).unwrap();
                            ob.pSample = ManuallyDrop::new(Some(os));
                        }
                        let res = mft.ProcessOutput(0, slice::from_mut(&mut ob), &mut 0);
                        let os = ManuallyDrop::take(&mut ob.pSample);
                        drop(ManuallyDrop::take(&mut ob.pEvents));
                        match res {
                            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                                let (l, i) = D3D11VideoPlayer::select_nv12_output(&mft).unwrap();
                                layout = l;
                                info = i;
                                continue;
                            }
                            Err(e) => panic!("ProcessOutput err: {e}"),
                            Ok(_) => {
                                if let Some(os) = os {
                                    let out_pts = (os.GetSampleTime().unwrap_or(0) / 10) as u64;
                                    total_out += 1;
                                    if label == "patched-zero-reorder" {
                                        assert_eq!(out_pts, *pts, "frame #{idx} PTS mismatch");
                                    }
                                }
                            }
                        }
                    }
                    if label == "patched-zero-reorder" {
                        assert_eq!(total_out, idx + 1, "frame #{idx} must output immediately with 0 buffering");
                    }
                    if idx < 3 || idx + 1 == pkts.len() {
                        eprintln!("  [{label}] in#{} -> total_out={} buffered={}", idx + 1, total_out, (idx + 1) - total_out);
                    }
                }
                drop(mft);
                drop(_mgr);
                pkts.len() - total_out
            };

            let stripped: Vec<(Vec<u8>, u64, bool)> = packets
                .iter()
                .map(|(d, pts, kf)| {
                    let nd = if *kf {
                        crate::client::sps::strip_annexb_sps_vui_for_test(d)
                    } else {
                        d.clone()
                    };
                    (nd, *pts, *kf)
                })
                .collect();
            let patched: Vec<(Vec<u8>, u64, bool)> = stripped
                .iter()
                .map(|(d, pts, kf)| {
                    let nd = if *kf {
                        crate::client::sps::patch_annexb_sps_zero_reorder(d).unwrap_or_else(|| d.clone())
                    } else {
                        d.clone()
                    };
                    (nd, *pts, *kf)
                })
                .collect();

            let buf_stripped = run_decode("stripped-no-vui", &stripped);
            let buf_patched = run_decode("patched-zero-reorder", &patched);
            eprintln!("SUMMARY: stripped_buffered={buf_stripped}, patched_buffered={buf_patched}");
            assert_eq!(buf_patched, 0, "patched SPS must yield 0 buffered frames");
            drop(enc);
            drop(dev);
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}
