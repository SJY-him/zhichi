use anyhow::{anyhow, bail, Context, Result};
use bytes::Bytes;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::time::Instant;
use windows::core::Interface;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_AYUV, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1};
use zhichi_proto::VideoCodec;

#[repr(C)]
struct ZhichiNvencOpaque {
    _private: [u8; 0],
}

extern "C" {
    fn zhichi_nvenc_create(
        d3d11_device: *mut c_void,
        d3d11_input_texture: *mut c_void,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        is_hevc: c_int,
        is_yuv444: c_int,
        input_fmt_code: c_int,
        err_buf: *mut c_char,
        err_cap: c_int,
    ) -> *mut ZhichiNvencOpaque;

    fn zhichi_nvenc_reconfigure(
        h: *mut ZhichiNvencOpaque,
        fps: u32,
        bitrate_kbps: u32,
    ) -> c_int;

    fn zhichi_nvenc_encode(
        h: *mut ZhichiNvencOpaque,
        pts_100ns: u64,
        duration_100ns: u64,
        force_idr: c_int,
        out_ptr: *mut *const u8,
        out_len: *mut u32,
        out_is_kf: *mut c_int,
        out_avg_qp: *mut u32,
        err_buf: *mut c_char,
        err_cap: c_int,
    ) -> c_int;

    fn zhichi_nvenc_unlock(h: *mut ZhichiNvencOpaque);
    fn zhichi_nvenc_destroy(h: *mut ZhichiNvencOpaque);
}

const NVIDIA_VENDOR_ID: u32 = 0x10DE;
pub const NVENC_INPUT_FMT_ARGB: i32 = 0;
pub const NVENC_INPUT_FMT_AYUV: i32 = 1;

fn err_buf_to_string(buf: &[c_char]) -> String {
    unsafe {
        CStr::from_ptr(buf.as_ptr())
            .to_string_lossy()
            .into_owned()
    }
}

fn luid_eq(a: LUID, b: LUID) -> bool {
    a.LowPart == b.LowPart && a.HighPart == b.HighPart
}

unsafe fn find_nvidia_adapter() -> Result<(IDXGIAdapter1, String, LUID)> {
    let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
    let mut idx = 0u32;
    while let Ok(adapter) = factory.EnumAdapters1(idx) {
        idx += 1;
        if let Ok(desc) = adapter.GetDesc1() {
            if desc.VendorId == NVIDIA_VENDOR_ID {
                let end = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end]);
                return Ok((adapter, name, desc.AdapterLuid));
            }
        }
    }
    bail!("no NVIDIA DXGI adapter found")
}

unsafe fn device_adapter_luid(device: &ID3D11Device) -> Option<LUID> {
    let dxgi_dev: IDXGIDevice = device.cast().ok()?;
    let adapter = dxgi_dev.GetAdapter().ok()?;
    let desc = adapter.GetDesc().ok()?;
    Some(desc.AdapterLuid)
}

unsafe fn create_d3d11_on_adapter(
    adapter: &IDXGIAdapter1,
) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let feature_levels = [D3D_FEATURE_LEVEL_11_0];
    let mut device = None;
    let mut context = None;
    D3D11CreateDevice(
        adapter,
        D3D_DRIVER_TYPE_UNKNOWN,
        Default::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        Some(&feature_levels),
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut context),
    )
    .context("D3D11CreateDevice(NVIDIA)")?;
    let device = device.ok_or_else(|| anyhow!("NVIDIA D3D11 device null"))?;
    let context = context.ok_or_else(|| anyhow!("NVIDIA D3D11 context null"))?;
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }
    Ok((device, context))
}

pub struct NvencEncoder {
    handle: *mut ZhichiNvencOpaque,
    pub codec: VideoCodec,
    nv_device: ID3D11Device,
    nv_context: ID3D11DeviceContext,
    nv_input_tex: ID3D11Texture2D,
    same_adapter: bool,
    cap_staging_bgra: Option<ID3D11Texture2D>,
    ayuv_cpu_buf: Vec<u8>,
    use_ayuv: bool,
    width: u32,
    height: u32,
    adapter_name: String,
}

// Handle is owned exclusively by the single video pipeline OS thread.
unsafe impl Send for NvencEncoder {}

impl NvencEncoder {
    pub fn new(
        capture_device: &ID3D11Device,
        width: u32,
        height: u32,
        codec: VideoCodec,
        fps: u8,
        bitrate_kbps: u32,
    ) -> Result<Self> {
        Self::new_with_input_fmt(
            capture_device,
            width,
            height,
            codec,
            fps,
            bitrate_kbps,
            NVENC_INPUT_FMT_ARGB,
        )
    }

    pub fn new_with_input_fmt(
        capture_device: &ID3D11Device,
        width: u32,
        height: u32,
        codec: VideoCodec,
        fps: u8,
        bitrate_kbps: u32,
        input_fmt_code: i32,
    ) -> Result<Self> {
        unsafe {
            let (nv_adapter, adapter_name, nv_luid) = find_nvidia_adapter()?;
            let cap_luid = device_adapter_luid(capture_device);
            let same_adapter = cap_luid.is_some_and(|l| luid_eq(l, nv_luid));

            let (nv_device, nv_context) = if same_adapter {
                let ctx = capture_device
                    .GetImmediateContext()
                    .context("GetImmediateContext(same_adapter)")?;
                (capture_device.clone(), ctx)
            } else {
                create_d3d11_on_adapter(&nv_adapter)?
            };

            let use_ayuv = input_fmt_code == NVENC_INPUT_FMT_AYUV;
            let dxgi_fmt = if use_ayuv {
                DXGI_FORMAT_AYUV
            } else {
                DXGI_FORMAT_B8G8R8A8_UNORM
            };

            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: dxgi_fmt,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut nv_input_tex = None;
            nv_device
                .CreateTexture2D(&tex_desc, None, Some(&mut nv_input_tex))
                .context("CreateTexture2D nv_input_tex")?;
            let nv_input_tex = nv_input_tex.unwrap();

            let cap_staging_bgra = if same_adapter && !use_ayuv {
                None
            } else {
                let st_desc = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut st = None;
                capture_device
                    .CreateTexture2D(&st_desc, None, Some(&mut st))
                    .context("CreateTexture2D cap_staging_bgra")?;
                st
            };

            let (is_hevc, is_yuv444) = match codec {
                VideoCodec::H265_444 => (1, 1),
                VideoCodec::H265 => (1, 0),
                VideoCodec::H264 => (0, 0),
            };

            let mut err_buf = [0 as c_char; 256];
            let handle = zhichi_nvenc_create(
                nv_device.as_raw(),
                nv_input_tex.as_raw(),
                width,
                height,
                fps as u32,
                bitrate_kbps,
                is_hevc,
                is_yuv444,
                input_fmt_code,
                err_buf.as_mut_ptr(),
                err_buf.len() as c_int,
            );
            if handle.is_null() {
                bail!("NVENC init failed: {}", err_buf_to_string(&err_buf));
            }

            let ayuv_cpu_buf = if use_ayuv {
                vec![0u8; (width * height * 4) as usize]
            } else {
                Vec::new()
            };

            log::info!(
                "NVIDIA NVENC initialized on '{adapter_name}': codec={codec:?} fmt={} same_gpu={same_adapter} {width}x{height}@{fps}fps {bitrate_kbps}kbps (VBR + SpatialAQ + BT.709 Full)",
                if use_ayuv { "AYUV" } else { "ARGB(BGRA)" }
            );

            Ok(Self {
                handle,
                codec,
                nv_device,
                nv_context,
                nv_input_tex,
                same_adapter,
                cap_staging_bgra,
                ayuv_cpu_buf,
                use_ayuv,
                width,
                height,
                adapter_name,
            })
        }
    }

    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub fn reconfigure(&self, fps: u8, bitrate_kbps: u32) -> bool {
        let ok = unsafe { zhichi_nvenc_reconfigure(self.handle, fps as u32, bitrate_kbps) != 0 };
        if ok {
            log::info!(
                "NVENC reconfigured live -> {fps}fps {bitrate_kbps}kbps (codec={:?})",
                self.codec
            );
        } else {
            log::warn!("NVENC live reconfigure failed ({fps}fps {bitrate_kbps}kbps), will rebuild");
        }
        ok
    }

    pub fn encode_bgra(
        &mut self,
        capture_context: &ID3D11DeviceContext,
        src_bgra: &ID3D11Texture2D,
        pts_100ns: i64,
        duration_100ns: i64,
        force_idr: bool,
    ) -> Result<(Bytes, bool, u32)> {
        unsafe {
            if self.same_adapter && !self.use_ayuv {
                self.nv_context.CopyResource(&self.nv_input_tex, src_bgra);
                self.nv_context.Flush();
            } else {
                let staging = self
                    .cap_staging_bgra
                    .as_ref()
                    .ok_or_else(|| anyhow!("missing cap_staging_bgra"))?;
                capture_context.CopyResource(staging, src_bgra);

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                capture_context
                    .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .context("Map cap_staging_bgra")?;

                if self.use_ayuv {
                    convert_bgra_to_ayuv_bt709_full(
                        mapped.pData as *const u8,
                        mapped.RowPitch as usize,
                        self.width as usize,
                        self.height as usize,
                        &mut self.ayuv_cpu_buf,
                    );
                    self.nv_context.UpdateSubresource(
                        &self.nv_input_tex,
                        0,
                        None,
                        self.ayuv_cpu_buf.as_ptr() as *const _,
                        self.width * 4,
                        0,
                    );
                } else {
                    self.nv_context.UpdateSubresource(
                        &self.nv_input_tex,
                        0,
                        None,
                        mapped.pData,
                        mapped.RowPitch,
                        0,
                    );
                }
                capture_context.Unmap(staging, 0);
                self.nv_context.Flush();
            }

            let mut out_ptr: *const u8 = std::ptr::null();
            let mut out_len: u32 = 0;
            let mut out_kf: c_int = 0;
            let mut out_qp: u32 = 0;
            let mut err_buf = [0 as c_char; 256];

            let ok = zhichi_nvenc_encode(
                self.handle,
                pts_100ns.max(0) as u64,
                duration_100ns.max(0) as u64,
                if force_idr { 1 } else { 0 },
                &mut out_ptr,
                &mut out_len,
                &mut out_kf,
                &mut out_qp,
                err_buf.as_mut_ptr(),
                err_buf.len() as c_int,
            );
            if ok == 0 {
                bail!("NVENC encode failed: {}", err_buf_to_string(&err_buf));
            }

            let data = if !out_ptr.is_null() && out_len > 0 {
                Bytes::copy_from_slice(std::slice::from_raw_parts(out_ptr, out_len as usize))
            } else {
                Bytes::new()
            };
            zhichi_nvenc_unlock(self.handle);
            Ok((data, out_kf != 0, out_qp))
        }
    }
}

impl Drop for NvencEncoder {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                zhichi_nvenc_destroy(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
        let _ = &self.nv_device;
    }
}

/// Exact BT.709 Full-Range (0..255) BGRA -> AYUV ([V, U, Y, A]) conversion.
fn convert_bgra_to_ayuv_bt709_full(
    src: *const u8,
    src_pitch: usize,
    width: usize,
    height: usize,
    dst: &mut [u8],
) {
    // BT.709 full-range 16-bit fixed-point coefficients (scale = 65536):
    // Y  =  0.2126*R + 0.7152*G + 0.0722*B
    // Cb = -0.114572*R - 0.385428*G + 0.500000*B + 128
    // Cr =  0.500000*R - 0.454153*G - 0.045847*B + 128
    for row in 0..height {
        let srow = unsafe { std::slice::from_raw_parts(src.add(row * src_pitch), width * 4) };
        let drow = &mut dst[row * width * 4..(row + 1) * width * 4];
        for x in 0..width {
            let i = x * 4;
            let b = srow[i] as i32;
            let g = srow[i + 1] as i32;
            let r = srow[i + 2] as i32;
            let y = ((13933 * r + 46871 * g + 4732 * b + 32768) >> 16).clamp(0, 255) as u8;
            let u = (((-7509 * r - 25259 * g + 32768 * b + 32768) >> 16) + 128).clamp(0, 255) as u8;
            let v = (((32768 * r - 29763 * g - 3005 * b + 32768) >> 16) + 128).clamp(0, 255) as u8;
            drow[i] = v;
            drow[i + 1] = u;
            drow[i + 2] = y;
            drow[i + 3] = 255;
        }
    }
}

/// Standalone RTX NVENC HEVC 4:4:4 self-test:
/// tests ARGB direct input on the local NVIDIA GPU, dumps SPS/VUI header, measures
/// latency & bitrate, and optionally writes sample frame #1 to `dump_path` for color verification.
pub fn run_nvenc_self_test(dump_path: Option<&std::path::Path>, use_ayuv: bool) -> Result<()> {
    unsafe {
        // Use the primary display adapter (Intel iGPU on Optimus laptops) as the capture device
        // so the self-test benchmarks the exact real-world cross-GPU capture -> RTX NVENC path!
        let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
        let cap_adapter = factory.EnumAdapters1(0).context("EnumAdapters1(0)")?;
        let (device, context) = create_d3d11_on_adapter(&cap_adapter)?;

        let width = 2560u32;
        let height = 1600u32;
        let fmt_code = if use_ayuv {
            NVENC_INPUT_FMT_AYUV
        } else {
            NVENC_INPUT_FMT_ARGB
        };
        let mut enc = NvencEncoder::new_with_input_fmt(
            &device,
            width,
            height,
            VideoCodec::H265_444,
            60,
            20_000,
            fmt_code,
        )?;

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };

        // Frame 0: 5 vertical color bars (Red, Green, Blue, White, Black) for exact color verification.
        // Frames 1..3: panning textured pattern simulating 3D game motion.
        let mut vram_frames = Vec::with_capacity(4);
        let mut cpu_bgra = vec![0u8; (width * height * 4) as usize];
        for variant in 0..4u32 {
            if variant == 0 {
                let bar_w = width / 5;
                for y in 0..height {
                    let row = (y * width * 4) as usize;
                    for x in 0..width {
                        let bar = (x / bar_w).min(4);
                        let (r, g, b) = match bar {
                            0 => (255u8, 0u8, 0u8),
                            1 => (0, 255, 0),
                            2 => (0, 0, 255),
                            3 => (255, 255, 255),
                            _ => (0, 0, 0),
                        };
                        let idx = row + (x * 4) as usize;
                        cpu_bgra[idx] = b;
                        cpu_bgra[idx + 1] = g;
                        cpu_bgra[idx + 2] = r;
                        cpu_bgra[idx + 3] = 255;
                    }
                }
            } else {
                let shift = variant * 4;
                for y in 0..height {
                    let row = (y * width * 4) as usize;
                    let cy = y >> 5;
                    for x in 0..width {
                        let sx = x + shift;
                        let cx = sx >> 5;
                        let checker = ((cx ^ cy) & 1) as u8;
                        let grad = ((sx >> 3) & 0x3F) as u8;
                        let idx = row + (x * 4) as usize;
                        cpu_bgra[idx] = if checker != 0 {
                            200u8.saturating_sub(grad)
                        } else {
                            40 + grad
                        };
                        cpu_bgra[idx + 1] = ((sx >> 2) & 0xFF) as u8;
                        cpu_bgra[idx + 2] = ((y >> 2) & 0xFF) as u8;
                        cpu_bgra[idx + 3] = 255;
                    }
                }
            }
            let mut tex = None;
            device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .context("CreateTexture2D self-test")?;
            let tex = tex.unwrap();
            context.UpdateSubresource(&tex, 0, None, cpu_bgra.as_ptr() as *const _, width * 4, 0);
            vram_frames.push(tex);
        }
        context.Flush();

        let mut total_bytes = 0usize;
        let mut steady_us = 0u128;
        let mut steady_cnt = 0u32;
        let mut first_ms = 0.0f64;
        for i in 0..60i64 {
            let src = if i == 0 {
                &vram_frames[0]
            } else {
                &vram_frames[1 + ((i as usize) % 3)]
            };
            let t0 = Instant::now();
            let (data, is_kf, avg_qp) = enc.encode_bgra(
                &context,
                src,
                i * 166_666,
                166_666,
                i == 0 || i == 30,
            )?;
            let elapsed_us = t0.elapsed().as_micros();
            total_bytes += data.len();
            if i == 0 {
                first_ms = elapsed_us as f64 / 1000.0;
                let head: Vec<String> = data.iter().take(128).map(|b| format!("{b:02X}")).collect();
                log::info!(
                    "NVENC frame #1 (colorbars): kf={is_kf} qp={avg_qp} bytes={} head={}",
                    data.len(),
                    head.join(" ")
                );
                if let Some(path) = dump_path {
                    std::fs::write(path, &data)?;
                    log::info!("Dumped NVENC HEVC 4:4:4 frame #1 to {}", path.display());
                }
            } else {
                if i >= 5 {
                    steady_us += elapsed_us;
                    steady_cnt += 1;
                }
                if i <= 4 || is_kf {
                    log::info!(
                        "NVENC frame #{}: kf={is_kf} qp={avg_qp} bytes={}",
                        i + 1,
                        data.len()
                    );
                }
            }
        }
        let steady_ms = (steady_us as f64 / 1000.0) / (steady_cnt.max(1) as f64);
        let mbps = (total_bytes as f64 * 8.0) / 1_000_000.0;
        log::info!(
            "NVENC HEVC 4:4:4 self-test PASSED on '{}': frames=60 bytes={total_bytes} (~{mbps:.1} Mbps @60fps, first={first_ms:.2}ms steady={steady_ms:.2}ms/frame)",
            enc.adapter_name()
        );
        Ok(())
    }
}
