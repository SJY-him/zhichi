use anyhow::{anyhow, bail, Context, Result};
use bytes::Bytes;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::core::{IInspectable, Interface, GUID};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorEnumerator1,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_RESOURCE_MISC_GDI_COMPATIBLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12,
    DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource, IDXGISurface1, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{DeleteObject, HMONITOR};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator, IMFTransform,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer,
    MFCreateMediaType, MFCreateSample, MFShutdown, MFStartup, MFTEnumEx, MFMediaType_Video,
    MFSampleExtension_CleanPoint, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFSTARTUP_NOSOCKET,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, GetSystemMetrics, CURSORINFO, CURSOR_SHOWING,
    DI_NORMAL, ICONINFO, SM_CXSCREEN, SM_CYSCREEN,
};
use zhichi_host_core::{DisplayRegion, EncodedVideoPacket, VideoStreamConfig, WindowTarget};
use zhichi_proto::VideoCodec;

// Exact Windows SDK codecapi.h GUIDs (ICodecAPI)
const CODECAPI_AV_LOW_LATENCY_MODE: GUID =
    GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee); // UINT32 (0/1)
const CODECAPI_AV_ENC_COMMON_LOW_LATENCY: GUID =
    GUID::from_u128(0x9d3ecd55_89e8_490a_970a_0c9548d5a56e); // BOOL
const CODECAPI_AV_ENC_COMMON_REAL_TIME: GUID =
    GUID::from_u128(0x143a0ff6_a131_43da_b81e_98fbb8ec378e); // BOOL
const CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED: GUID =
    GUID::from_u128(0x98332df8_03cd_476b_89fa_3f9e442dec9f); // UINT32 (0=fastest..100=best)
const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: GUID =
    GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345); // UINT32 (1)
const CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE: GUID =
    GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52); // UINT32 (bps)
const CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE: GUID =
    GUID::from_u128(0x9651eae4_39b9_4ebf_85ef_d7f444ec7465); // UINT32 (bps)
const CODECAPI_AV_ENC_COMMON_BUFFER_SIZE: GUID =
    GUID::from_u128(0x0db96574_b6a4_4c8b_8106_3773de0310cd); // UINT32 (bytes)
const CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE: GUID =
    GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423); // UINT32 (0=CBR, 1=PeakVBR, 4=LowDelayVBR)
const CODECAPI_AV_ENC_MPV_GOP_SIZE: GUID =
    GUID::from_u128(0x95f31b26_95a4_41aa_9303_246a7fc6eef1); // UINT32
const CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT: GUID =
    GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2); // UINT32
const CODECAPI_AV_ENC_VIDEO_MIN_QP: GUID =
    GUID::from_u128(0x0ee22c6a_a37c_4568_b5f1_9d4c2b3ab886); // UINT32
const CODECAPI_AV_ENC_VIDEO_MAX_QP: GUID =
    GUID::from_u128(0x3daf6f66_a6a7_45e0_a8e5_f2743f46a3a2); // UINT32
const CODECAPI_AV_ENC_H264_CABAC_ENABLE: GUID =
    GUID::from_u128(0xee6cad62_d305_4248_a50e_e1b255f7caf8); // BOOL

// Exact Windows SDK mfapi.h video color metadata GUIDs
const MF_MT_VIDEO_CHROMA_SITING: GUID =
    GUID::from_u128(0x65df2370_c773_4c33_aa64_843e068efb0c);
const MF_MT_TRANSFER_FUNCTION: GUID =
    GUID::from_u128(0x5fb0fce9_be5c_4935_a811_ec838f8eed93);
const MF_MT_VIDEO_PRIMARIES: GUID =
    GUID::from_u128(0xdbfbe4d7_0740_4ee0_8192_850ab0e21935);
const MF_MT_YUV_MATRIX: GUID =
    GUID::from_u128(0x3e23d450_2c75_4d25_a00e_b91670d12327);
const MF_MT_VIDEO_NOMINAL_RANGE: GUID =
    GUID::from_u128(0xc21b8ee5_b956_4071_8daf_325edf5cab11);

const MF_VIDEO_TRANSFER_MATRIX_BT709: u32 = 1;
const MF_VIDEO_PRIMARIES_BT709: u32 = 2;
const MF_VIDEO_TRANS_FUNC_709: u32 = 5;
const MF_NOMINAL_RANGE_0_255: u32 = 1;
const MF_NOMINAL_RANGE_16_235: u32 = 2;
const MF_VIDEO_CHROMA_SUBSAMPLING_MPEG2: u32 = 5; // Horizontally_Cosited | Vertically_Aligned (Left)

const RC_MODE_CBR: u32 = 0;
const RC_MODE_PEAK_CONSTRAINED_VBR: u32 = 1;
const RC_MODE_LOW_DELAY_VBR: u32 = 4;
// mfobjects.h: METransformUnknown=600, METransformNeedInput=601, METransformHaveOutput=602
const ME_TRANSFORM_NEED_INPUT: u32 = 601;
const ME_TRANSFORM_HAVE_OUTPUT: u32 = 602;
const MF_EVENT_FLAG_NO_WAIT: u32 = 1;
const HRESULT_MF_E_NO_EVENTS_AVAILABLE: i32 = 0xC00D3E80u32 as i32;

// ICodecAPI COM interface (minimal raw vtable wrapper via windows::core::interface or raw GUID)
// Using windows::Win32::Media::MediaFoundation::ICodecAPI is also available in Win32_Media_MediaFoundation.
use windows::Win32::Media::MediaFoundation::ICodecAPI;

fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

pub fn primary_display_size() -> (u16, u16) {
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(1280) as u16;
        let h = GetSystemMetrics(SM_CYSCREEN).max(720) as u16;
        (w, h)
    }
}

const NV12_RING_LEN: usize = 4;

struct GpuBgraToNv12 {
    video_context: ID3D11VideoContext,
    _video_device: ID3D11VideoDevice,
    processor: ID3D11VideoProcessor,
    _enumerator: ID3D11VideoProcessorEnumerator,
    raw_desktop_bgra: ID3D11Texture2D,
    gdi_cursor_tex: Option<ID3D11Texture2D>,
    bgra_copy: ID3D11Texture2D,
    width: u32,
    height: u32,
    bgra_input_view: ID3D11VideoProcessorInputView,
    nv12_ring: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    nv12_index: usize,
    desktop_left: i32,
    desktop_top: i32,
    full_range: bool,
}

impl GpuBgraToNv12 {
    unsafe fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        desktop_left: i32,
        desktop_top: i32,
    ) -> Result<Self> {
        let video_device: ID3D11VideoDevice = device.cast().context("ID3D11VideoDevice")?;
        let video_context: ID3D11VideoContext = context.cast().context("ID3D11VideoContext")?;

        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: width,
            InputHeight: height,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: width,
            OutputHeight: height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator = video_device
            .CreateVideoProcessorEnumerator(&content_desc)
            .context("CreateVideoProcessorEnumerator")?;
        let processor = video_device
            .CreateVideoProcessor(&enumerator, 0)
            .context("CreateVideoProcessor")?;

        // Disable driver-default video auto-processing (denoise / edge softening / film filters)
        // which noticeably softens crisp game textures, HUD edges, and small text.
        video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

        // Configure explicit BT.709 color conversion (prefer Full-Range 0-255, fallback Studio 16-235)
        // so D3D11 output matches both encoder VUI metadata and iPad Metal shader reconstruction.
        let mut full_range = false;
        if let Ok(vc1) = video_context.cast::<ID3D11VideoContext1>() {
            let supports_full = enumerator
                .cast::<ID3D11VideoProcessorEnumerator1>()
                .ok()
                .and_then(|e1| {
                    e1.CheckVideoProcessorFormatConversion(
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                        DXGI_FORMAT_NV12,
                        DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
                    )
                    .ok()
                })
                .map(|b| b.as_bool())
                .unwrap_or(true);
            let out_cs = if supports_full {
                full_range = true;
                DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709
            } else {
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709
            };
            vc1.VideoProcessorSetStreamColorSpace1(
                &processor,
                0,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            vc1.VideoProcessorSetOutputColorSpace1(&processor, out_cs);
            log::info!(
                "D3D11 VideoProcessor ColorSpace1: BT.709 {} (auto-processing OFF)",
                if full_range { "Full 0-255" } else { "Studio 16-235" }
            );
        } else {
            // Legacy D3D11_VIDEO_PROCESSOR_COLOR_SPACE bitfield:
            // bit0: Usage(0=playback), bit1: RGB_Range(0=full), bit2: YCbCr_Matrix(1=BT.709),
            // bit3: xvYCC(0), bits4..5: Nominal_Range (2 = 0_255, 1 = 16_235)
            let in_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | (2 << 4),
            };
            let out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | (2 << 4),
            };
            video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &in_cs);
            video_context.VideoProcessorSetOutputColorSpace(&processor, &out_cs);
            full_range = true;
            log::info!("D3D11 VideoProcessor legacy ColorSpace: BT.709 Full 0-255 (auto-processing OFF)");
        }

        let bgra_flags = enumerator
            .CheckVideoProcessorFormat(DXGI_FORMAT_B8G8R8A8_UNORM)
            .unwrap_or(0);
        let nv12_flags = enumerator
            .CheckVideoProcessorFormat(DXGI_FORMAT_NV12)
            .unwrap_or(0);
        log::info!(
            "D3D11 VideoProcessor formats: BGRA=0x{bgra_flags:X} NV12=0x{nv12_flags:X} ({width}x{height})"
        );

        let raw_desc = D3D11_TEXTURE2D_DESC {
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
            BindFlags: 0,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut raw_desktop_bgra = None;
        device
            .CreateTexture2D(&raw_desc, None, Some(&mut raw_desktop_bgra))
            .context("CreateTexture2D raw_desktop_bgra")?;
        let raw_desktop_bgra = raw_desktop_bgra.unwrap();

        // GDI-compatible BGRA texture for compositing the real Windows cursor (custom skins,
        // I-beam, hand, animated cursors; automatically hidden when CURSOR_SHOWING == 0 in 3D games).
        let gdi_desc = D3D11_TEXTURE2D_DESC {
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
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_GDI_COMPATIBLE.0 as u32,
        };
        let mut gdi_cursor_tex = None;
        if let Err(e) = device.CreateTexture2D(&gdi_desc, None, Some(&mut gdi_cursor_tex)) {
            log::warn!("GDI-compatible cursor texture unavailable: {e}");
        }

        let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };

        // Different GPU drivers (Intel / NVIDIA / AMD) vary on accepted BindFlags for VPIV.
        let bgra_bind_candidates: [u32; 4] = [
            0,
            D3D11_BIND_RENDER_TARGET.0 as u32,
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ];
        let mut bgra_pair: Option<(ID3D11Texture2D, ID3D11VideoProcessorInputView)> = None;
        let mut last_in_err = anyhow!("no BGRA input view candidate succeeded");
        for bind_flags in bgra_bind_candidates {
            let bgra_desc = D3D11_TEXTURE2D_DESC {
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
                BindFlags: bind_flags,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            if let Err(e) = device.CreateTexture2D(&bgra_desc, None, Some(&mut tex)) {
                last_in_err = anyhow!("CreateTexture2D BGRA (bind=0x{bind_flags:X}): {e}");
                continue;
            }
            let tex = tex.unwrap();
            let mut view = None;
            match video_device.CreateVideoProcessorInputView(
                &tex,
                &enumerator,
                &in_view_desc,
                Some(&mut view),
            ) {
                Ok(()) => {
                    log::info!("CreateVideoProcessorInputView succeeded with BindFlags=0x{bind_flags:X}");
                    bgra_pair = Some((tex, view.unwrap()));
                    break;
                }
                Err(e) => {
                    log::debug!("CreateVideoProcessorInputView failed for BindFlags=0x{bind_flags:X}: {e}");
                    last_in_err = anyhow!("CreateVideoProcessorInputView (bind=0x{bind_flags:X}): {e}");
                }
            }
        }
        let (bgra_copy, bgra_input_view) = bgra_pair.ok_or(last_in_err)?;

        let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPOV {
                    MipSlice: 0,
                },
            },
        };
        let nv12_bind_candidates: [u32; 2] = [
            D3D11_BIND_RENDER_TARGET.0 as u32,
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ];
        let mut nv12_ring: Option<Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>> = None;
        let mut last_out_err = anyhow!("no NV12 output view candidate succeeded");
        for bind_flags in nv12_bind_candidates {
            let nv12_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: bind_flags,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut ring = Vec::with_capacity(NV12_RING_LEN);
            let mut ok = true;
            for _ in 0..NV12_RING_LEN {
                let mut tex = None;
                if let Err(e) = device.CreateTexture2D(&nv12_desc, None, Some(&mut tex)) {
                    last_out_err = anyhow!("CreateTexture2D NV12 (bind=0x{bind_flags:X}): {e}");
                    ok = false;
                    break;
                }
                let tex = tex.unwrap();
                let mut view = None;
                match video_device.CreateVideoProcessorOutputView(
                    &tex,
                    &enumerator,
                    &out_view_desc,
                    Some(&mut view),
                ) {
                    Ok(()) => ring.push((tex, view.unwrap())),
                    Err(e) => {
                        log::debug!("CreateVideoProcessorOutputView failed for BindFlags=0x{bind_flags:X}: {e}");
                        last_out_err =
                            anyhow!("CreateVideoProcessorOutputView (bind=0x{bind_flags:X}): {e}");
                        ok = false;
                        break;
                    }
                }
            }
            if ok && ring.len() == NV12_RING_LEN {
                log::info!(
                    "CreateVideoProcessorOutputView succeeded with BindFlags=0x{bind_flags:X} ({NV12_RING_LEN}-slot NV12 ring)"
                );
                nv12_ring = Some(ring);
                break;
            }
        }
        let nv12_ring = nv12_ring.ok_or(last_out_err)?;

        Ok(Self {
            video_context,
            _video_device: video_device,
            processor,
            _enumerator: enumerator,
            raw_desktop_bgra,
            gdi_cursor_tex,
            bgra_copy,
            width,
            height,
            bgra_input_view,
            nv12_ring,
            nv12_index: 0,
            desktop_left,
            desktop_top,
            full_range,
        })
    }

    fn is_full_range(&self) -> bool {
        self.full_range
    }

    fn current_nv12_tex(&self) -> &ID3D11Texture2D {
        &self.nv12_ring[self.nv12_index].0
    }

    fn current_bgra_tex(&self) -> &ID3D11Texture2D {
        &self.bgra_copy
    }

    unsafe fn update_raw_desktop(&self, context: &ID3D11DeviceContext, src_bgra: &ID3D11Texture2D) {
        context.CopyResource(&self.raw_desktop_bgra, src_bgra);
    }

    unsafe fn composite_cursor_and_convert(
        &mut self,
        context: &ID3D11DeviceContext,
        need_nv12: bool,
    ) -> Result<()> {
        if let Some(gdi_tex) = &self.gdi_cursor_tex {
            context.CopyResource(gdi_tex, &self.raw_desktop_bgra);
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if GetCursorInfo(&mut ci).is_ok()
                && (ci.flags.0 & CURSOR_SHOWING.0) != 0
                && !ci.hCursor.is_invalid()
            {
                let mut hot_x = 0i32;
                let mut hot_y = 0i32;
                let mut ii = ICONINFO::default();
                if GetIconInfo(ci.hCursor.into(), &mut ii).is_ok() {
                    hot_x = ii.xHotspot as i32;
                    hot_y = ii.yHotspot as i32;
                    if !ii.hbmMask.is_invalid() {
                        let _ = DeleteObject(ii.hbmMask.into());
                    }
                    if !ii.hbmColor.is_invalid() {
                        let _ = DeleteObject(ii.hbmColor.into());
                    }
                }
                let draw_x = ci.ptScreenPos.x - self.desktop_left - hot_x;
                let draw_y = ci.ptScreenPos.y - self.desktop_top - hot_y;
                if let Ok(surf) = gdi_tex.cast::<IDXGISurface1>() {
                    if let Ok(hdc) = surf.GetDC(false) {
                        let _ = DrawIconEx(
                            hdc,
                            draw_x,
                            draw_y,
                            ci.hCursor.into(),
                            0,
                            0,
                            0,
                            None,
                            DI_NORMAL,
                        );
                        let _ = surf.ReleaseDC(None);
                    }
                }
            }
            context.CopyResource(&self.bgra_copy, gdi_tex);
        } else {
            context.CopyResource(&self.bgra_copy, &self.raw_desktop_bgra);
        }

        if need_nv12 {
            self.nv12_index = (self.nv12_index + 1) % self.nv12_ring.len();
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(self.bgra_input_view.clone())),
                ..Default::default()
            };
            let mut streams = [stream];
            let res = self.video_context.VideoProcessorBlt(
                &self.processor,
                &self.nv12_ring[self.nv12_index].1,
                0,
                &streams,
            );
            let _ = std::mem::ManuallyDrop::take(&mut streams[0].pInputSurface);
            res.context("VideoProcessorBlt")?;
        }
        context.Flush();
        Ok(())
    }

    /// Direct GPU BGRA copy (+ optional NV12 conversion) for Windows Graphics Capture
    /// (where DWM already composites the hardware cursor into `src_bgra`).
    unsafe fn convert_bgra_direct(
        &mut self,
        context: &ID3D11DeviceContext,
        src_bgra: &ID3D11Texture2D,
        need_nv12: bool,
    ) -> Result<()> {
        let mut source = D3D11_TEXTURE2D_DESC::default();
        src_bgra.GetDesc(&mut source);
        if (source.Width, source.Height) == (self.width, self.height) {
            context.CopyResource(&self.bgra_copy, src_bgra);
        } else {
            anyhow::ensure!(source.Width >= self.width && source.Height >= self.height,
                "capture texture is smaller than the encode dimensions");
            let crop = D3D11_BOX { right: self.width, bottom: self.height, back: 1, ..Default::default() };
            context.CopySubresourceRegion(&self.bgra_copy, 0, 0, 0, 0, src_bgra, 0, Some(&crop));
        }
        if need_nv12 {
            self.nv12_index = (self.nv12_index + 1) % self.nv12_ring.len();
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(self.bgra_input_view.clone())),
                ..Default::default()
            };
            let mut streams = [stream];
            let res = self.video_context.VideoProcessorBlt(
                &self.processor,
                &self.nv12_ring[self.nv12_index].1,
                0,
                &streams,
            );
            let _ = std::mem::ManuallyDrop::take(&mut streams[0].pInputSurface);
            res.context("VideoProcessorBlt(direct)")?;
        }
        context.Flush();
        Ok(())
    }
}

/// Windows Graphics Capture (WGC) monitor backend: runs through DWM's dedicated capture
/// visual tree so `WDA_EXCLUDEFROMCAPTURE` privacy screens never cause Acrylic flicker
/// when Start Menu, Notification Center, or Alt+Tab overlays open on Windows 11.
struct WgcCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    _d3d_device: IDirect3DDevice,
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    frame_signal: Arc<(Mutex<bool>, Condvar)>,
    closed: Arc<AtomicBool>,
    width: u32,
    height: u32,
    capture_size: windows::Graphics::SizeInt32,
    converter: GpuBgraToNv12,
    has_frame: bool,
}

impl WgcCapture {
    fn new(display: Option<DisplayRegion>, window: Option<WindowTarget>) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
            let (adapter, hmonitor, desktop_left, desktop_top) = if display.is_some() || window.is_some() {
                // Indirect displays need not be DXGI outputs. WGC can capture their
                // HMONITOR onto a separate hardware D3D device (prefer NVENC).
                let mut hardware = None;
                let mut index = 0;
                while let Ok(adapter) = factory.EnumAdapters1(index) {
                    index += 1;
                    let desc = adapter.GetDesc1()?;
                    if desc.Flags & windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                        continue;
                    }
                    let nvidia = desc.VendorId == 0x10de;
                    if hardware.is_none() || nvidia {
                        hardware = Some(adapter);
                    }
                    if nvidia { break; }
                }
                let (monitor, x, y) = display.map_or((0, 0, 0), |r| (r.monitor, r.x, r.y));
                (hardware.context("no hardware adapter for WGC")?, HMONITOR(monitor as _), x, y)
            } else {
                let (adapter, _, desc) = capture_output(&factory, None)?;
                (adapter, desc.Monitor, desc.DesktopCoordinates.left, desc.DesktopCoordinates.top)
            };

            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice(WGC)")?;

            let device = device.ok_or_else(|| anyhow!("D3D11 device null"))?;
            let context = context.ok_or_else(|| anyhow!("D3D11 context null"))?;
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let dxgi_device: IDXGIDevice = device.cast().context("cast IDXGIDevice")?;
            let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
                .context("CreateDirect3D11DeviceFromDXGIDevice")?;
            let d3d_device: IDirect3DDevice = inspectable.cast().context("cast IDirect3DDevice")?;

            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .context("GraphicsCaptureItem factory")?;
            let item: GraphicsCaptureItem = if let Some(window) = window {
                crate::window_capture::capture_item(window.handle)?
            } else {
                interop.CreateForMonitor(hmonitor).context("CreateForMonitor")?
            };

            let item_size = item.Size().context("GraphicsCaptureItem::Size")?;
            if item_size.Width <= 0 || item_size.Height <= 0 {
                bail!("invalid WGC item size {}x{}", item_size.Width, item_size.Height);
            }
            if display.is_some_and(|r| item_size.Width != i32::from(r.width)
                || item_size.Height != i32::from(r.height)) {
                bail!("virtual WGC size changed");
            }
            let (cap_w, cap_h) = if let Some(w) = window {
                anyhow::ensure!((item_size.Width, item_size.Height) == (w.raw_width.into(), w.raw_height.into()),
                    "window size changed during connection");
                (u32::from(w.width()), u32::from(w.height()))
            } else {
                (item_size.Width as u32, item_size.Height as u32)
            };

            let converter =
                GpuBgraToNv12::new(&device, &context, cap_w, cap_h, desktop_left, desktop_top)?;

            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &d3d_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                item_size,
            )
            .context("Direct3D11CaptureFramePool::CreateFreeThreaded")?;

            let frame_signal = Arc::new((Mutex::new(false), Condvar::new()));
            {
                let sig = frame_signal.clone();
                let handler =
                    TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                        let (lock, cvar) = &*sig;
                        if let Ok(mut ready) = lock.lock() {
                            *ready = true;
                            cvar.notify_one();
                        }
                        Ok(())
                    });
                pool.FrameArrived(&handler).context("pool.FrameArrived")?;
            }

            let closed = Arc::new(AtomicBool::new(false));
            {
                let closed_flag = closed.clone();
                let sig = frame_signal.clone();
                let handler =
                    TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                        closed_flag.store(true, Ordering::Relaxed);
                        let (lock, cvar) = &*sig;
                        if let Ok(mut ready) = lock.lock() {
                            *ready = true;
                            cvar.notify_one();
                        }
                        Ok(())
                    });
                item.Closed(&handler).context("item.Closed")?;
            }

            let session = pool
                .CreateCaptureSession(&item)
                .context("CreateCaptureSession")?;
            if window.is_none() { let _ = session.SetIsBorderRequired(false); }
            let _ = session.SetIsCursorCaptureEnabled(true);
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 0 });
            session.StartCapture().context("StartCapture")?;

            log::info!(
                "Windows Graphics Capture ready: {cap_w}x{cap_h} (zero-copy GPU + DWM cursor, WDA-safe)"
            );
            Ok(Self {
                device,
                context,
                _d3d_device: d3d_device,
                _item: item,
                pool,
                session,
                frame_signal,
                closed,
                width: cap_w,
                height: cap_h,
                capture_size: item_size,
                converter,
                has_frame: false,
            })
        }
    }

    fn drain_latest_frame(&self) -> Option<Direct3D11CaptureFrame> {
        let mut latest = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            latest = Some(frame);
        }
        latest
    }

    fn capture_frame(&mut self, timeout_ms: u32, need_nv12: bool) -> Result<bool> {
        if self.closed.load(Ordering::Relaxed) {
            bail!("WGC capture item closed");
        }
        let mut latest = self.drain_latest_frame();
        if latest.is_none() {
            let (lock, cvar) = &*self.frame_signal;
            if let Ok(guard) = lock.lock() {
                if !*guard {
                    let (mut g, _) = cvar
                        .wait_timeout(guard, Duration::from_millis(timeout_ms as u64))
                        .unwrap_or_else(|e| e.into_inner());
                    *g = false;
                } else {
                    let mut g = guard;
                    *g = false;
                }
            }
            if self.closed.load(Ordering::Relaxed) {
                bail!("WGC capture item closed");
            }
            latest = self.drain_latest_frame();
        }

        let Some(frame) = latest else {
            return Ok(false);
        };

        unsafe {
            let sz = frame.ContentSize().context("frame.ContentSize")?;
            if sz.Width != self.capture_size.Width || sz.Height != self.capture_size.Height {
                bail!(
                    "WGC capture size changed: {}x{} -> {}x{}",
                    self.width,
                    self.height,
                    sz.Width,
                    sz.Height
                );
            }
            let surface = frame.Surface().context("frame.Surface")?;
            let access: IDirect3DDxgiInterfaceAccess =
                surface.cast().context("cast IDirect3DDxgiInterfaceAccess")?;
            let src_tex: ID3D11Texture2D = access.GetInterface().context("GetInterface ID3D11Texture2D")?;
            self.converter
                .convert_bgra_direct(&self.context, &src_tex, need_nv12)?;
            self.has_frame = true;
            Ok(true)
        }
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

enum CaptureBackend {
    Wgc(WgcCapture),
    Dxgi(DxgiCapture),
}

impl CaptureBackend {
    fn is_wgc(&self) -> bool {
        matches!(self, Self::Wgc(_))
    }

    fn device(&self) -> &ID3D11Device {
        match self {
            Self::Wgc(c) => &c.device,
            Self::Dxgi(c) => &c.device,
        }
    }

    fn context(&self) -> &ID3D11DeviceContext {
        match self {
            Self::Wgc(c) => &c.context,
            Self::Dxgi(c) => &c.context,
        }
    }

    fn width(&self) -> u32 {
        match self {
            Self::Wgc(c) => c.width,
            Self::Dxgi(c) => c.width,
        }
    }

    fn height(&self) -> u32 {
        match self {
            Self::Wgc(c) => c.height,
            Self::Dxgi(c) => c.height,
        }
    }

    fn has_frame(&self) -> bool {
        match self {
            Self::Wgc(c) => c.has_frame,
            Self::Dxgi(c) => c.has_frame,
        }
    }

    fn current_nv12_tex(&self) -> &ID3D11Texture2D {
        match self {
            Self::Wgc(c) => c.converter.current_nv12_tex(),
            Self::Dxgi(c) => c.converter.current_nv12_tex(),
        }
    }

    fn current_bgra_tex(&self) -> &ID3D11Texture2D {
        match self {
            Self::Wgc(c) => c.converter.current_bgra_tex(),
            Self::Dxgi(c) => c.converter.current_bgra_tex(),
        }
    }

    fn is_full_range(&self) -> bool {
        match self {
            Self::Wgc(c) => c.converter.is_full_range(),
            Self::Dxgi(c) => c.converter.is_full_range(),
        }
    }

    fn capture_frame(&mut self, timeout_ms: u32, need_nv12: bool) -> Result<bool> {
        match self {
            Self::Wgc(c) => c.capture_frame(timeout_ms, need_nv12),
            Self::Dxgi(c) => c.capture_frame(timeout_ms, need_nv12),
        }
    }
}

struct DxgiCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    width: u32,
    height: u32,
    converter: GpuBgraToNv12,
    has_frame: bool,
}

unsafe fn capture_output(
    factory: &IDXGIFactory1,
    display: Option<DisplayRegion>,
) -> Result<(IDXGIAdapter1, IDXGIOutput1, windows::Win32::Graphics::Dxgi::DXGI_OUTPUT_DESC)> {
    let mut index = 0;
    while let Ok(adapter) = factory.EnumAdapters1(index) {
        index += 1;
        let mut output_index = 0;
        while let Ok(output) = adapter.EnumOutputs(output_index) {
            output_index += 1;
            let Ok(desc) = output.GetDesc() else { continue };
            let rect = desc.DesktopCoordinates;
            if desc.Monitor.is_invalid() || !desc.AttachedToDesktop.as_bool()
                || rect.right <= rect.left || rect.bottom <= rect.top {
                continue;
            }
            let matches = match display {
                Some(r) => desc.Monitor.0 as usize == r.monitor
                    && (rect.left, rect.top) == (r.x, r.y)
                    && rect.right - rect.left == i32::from(r.width)
                    && rect.bottom - rect.top == i32::from(r.height),
                None => rect.left == 0 && rect.top == 0,
            };
            if matches {
                return Ok((adapter, output.cast()?, desc));
            }
        }
    }
    bail!("requested monitor has no matching DXGI output")
}

impl DxgiCapture {
    fn new(display: Option<DisplayRegion>) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
            let (adapter, output1, desc) = capture_output(&factory, display)?;
            let rect = desc.DesktopCoordinates;
            let (desktop_left, desktop_top) = (rect.left, rect.top);
            let width = (rect.right - rect.left) as u32;
            let height = (rect.bottom - rect.top) as u32;

            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice")?;

            let device = device.ok_or_else(|| anyhow!("D3D11 device null"))?;
            let context = context.ok_or_else(|| anyhow!("D3D11 context null"))?;

            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let duplication = output1
                .DuplicateOutput(&device)
                .context("IDXGIOutput1::DuplicateOutput")?;

            let converter =
                GpuBgraToNv12::new(&device, &context, width, height, desktop_left, desktop_top)?;

            log::info!("DXGI Desktop Duplication ready: {width}x{height} (GPU NV12 + real cursor compositor active)");
            Ok(Self {
                device,
                context,
                duplication,
                width,
                height,
                converter,
                has_frame: false,
            })
        }
    }

    /// Acquires the next desktop/cursor frame and updates `bgra_copy` (+ optional NV12) in VRAM.
    /// Returns `Ok(true)` if desktop pixels or mouse cursor changed, `Ok(false)` on timeout.
    fn capture_frame(&mut self, timeout_ms: u32, need_nv12: bool) -> Result<bool> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            match self
                .duplication
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
            {
                Ok(()) => {
                    let desktop_updated = info.AccumulatedFrames > 0 || !self.has_frame;
                    let mouse_updated = info.LastMouseUpdateTime != 0;
                    if desktop_updated {
                        if let Some(res) = resource {
                            if let Ok(src_tex) = res.cast::<ID3D11Texture2D>() {
                                self.converter.update_raw_desktop(&self.context, &src_tex);
                                self.has_frame = true;
                            }
                        }
                    }
                    let _ = self.duplication.ReleaseFrame();

                    if self.has_frame && (desktop_updated || mouse_updated) {
                        if let Err(e) = self
                            .converter
                            .composite_cursor_and_convert(&self.context, need_nv12)
                        {
                            log::warn!("GPU cursor composite / convert error: {e:#}");
                            return Ok(false);
                        }
                        return Ok(true);
                    }
                    Ok(false)
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(false),
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    bail!("DXGI_ERROR_ACCESS_LOST")
                }
                Err(e) => Err(e.into()),
            }
        }
    }
}

struct MfEncoder {
    transform: IMFTransform,
    activate: IMFActivate,
    event_gen: Option<IMFMediaEventGenerator>,
    codec: VideoCodec,
    _dxgi_mgr: Option<IMFDXGIDeviceManager>,
    uses_d3d_manager: bool,
    staging_nv12: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    provides_samples: bool,
    output_buf_size: u32,
    pending_inputs: u32,
}

impl MfEncoder {
    fn new(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        cfg: VideoStreamConfig,
        full_range: bool,
    ) -> Result<Self> {
        // Prefer requested codec hardware encoder, fallback to H.264 hardware, then software.
        // Note: MF MFTs operate on NV12 (4:2:0), so H265_444 gracefully degrades to H265 here.
        let candidates = match cfg.codec {
            VideoCodec::H265 | VideoCodec::H265_444 => [
                (VideoCodec::H265, true),
                (VideoCodec::H264, true),
                (VideoCodec::H264, false),
            ],
            VideoCodec::H264 => [
                (VideoCodec::H264, true),
                (VideoCodec::H265, true),
                (VideoCodec::H264, false),
            ],
        };

        let mut last_err = anyhow!("no Media Foundation video encoder available");
        for (codec, hardware) in candidates {
            match Self::try_create(
                device,
                width,
                height,
                codec,
                cfg.fps,
                cfg.bitrate_kbps,
                hardware,
                full_range,
            ) {
                Ok(enc) => {
                    log::info!(
                        "Media Foundation encoder initialized: codec={codec:?} hardware={hardware} d3d={} async={} {width}x{height}@{}fps {}kbps range={}",
                        enc.uses_d3d_manager,
                        enc.event_gen.is_some(),
                        cfg.fps,
                        cfg.bitrate_kbps,
                        if full_range { "full" } else { "studio" }
                    );
                    return Ok(enc);
                }
                Err(e) => {
                    log::warn!(
                        "Encoder candidate codec={codec:?} hardware={hardware} unavailable: {e:#}"
                    );
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    #[allow(clippy::too_many_arguments)]
    fn try_create(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        codec: VideoCodec,
        fps: u8,
        bitrate_kbps: u32,
        hardware: bool,
        full_range: bool,
    ) -> Result<Self> {
        unsafe {
            let subtype = match codec {
                VideoCodec::H265 | VideoCodec::H265_444 => MFVideoFormat_HEVC,
                VideoCodec::H264 => MFVideoFormat_H264,
            };
            let output_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: subtype,
            };
            let flags = if hardware {
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
            } else {
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
            };

            let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                None,
                Some(&output_info),
                &mut activates_ptr,
                &mut count,
            )
            .context("MFTEnumEx")?;

            if count == 0 || activates_ptr.is_null() {
                bail!("no matching MFT found");
            }

            // Take ownership of every IMFActivate from the CoTaskMem array and free the array immediately.
            let mut activates = Vec::with_capacity(count as usize);
            for i in 0..(count as usize) {
                if let Some(act) = std::ptr::read(activates_ptr.add(i)) {
                    activates.push(act);
                }
            }
            CoTaskMemFree(Some(activates_ptr as *const _));

            let mut last_err = anyhow!("no matching MFT succeeded initialization");
            for (idx, act) in activates.into_iter().enumerate() {
                let name = Self::mft_friendly_name(&act);
                log::debug!("Trying MFT candidate #{idx}: '{name}' (codec={codec:?}, hw={hardware})");
                match Self::init_one_mft(
                    device,
                    act.clone(),
                    width,
                    height,
                    codec,
                    subtype,
                    fps,
                    bitrate_kbps,
                    hardware,
                    full_range,
                ) {
                    Ok(enc) => {
                        log::info!("Selected MFT #{idx}: '{name}'");
                        return Ok(enc);
                    }
                    Err(e) => {
                        log::debug!(
                            "MFT candidate #{idx} '{name}' (codec={codec:?}, hw={hardware}) failed: {e:#}"
                        );
                        let _ = act.ShutdownObject();
                        last_err = e;
                    }
                }
            }
            Err(last_err)
        }
    }

    unsafe fn mft_friendly_name(act: &IMFActivate) -> String {
        use windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute;
        if let Ok(len) = act.GetStringLength(&MFT_FRIENDLY_NAME_Attribute) {
            let mut buf = vec![0u16; (len as usize) + 1];
            if act
                .GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None)
                .is_ok()
            {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                return String::from_utf16_lossy(&buf[..end]);
            }
        }
        "<unknown>".to_string()
    }

    unsafe fn calc_rate_params(bitrate_kbps: u32) -> (u32, u32, u32) {
        let mean_bps = bitrate_kbps.saturating_mul(1000);
        // Allow 1.35x short-term VBR bursts on rapid game camera turns while staying
        // friendly to virtual TUN / TCP links (e.g. EasyTier).
        let max_bps = mean_bps.saturating_mul(27).saturating_div(20).min(135_000_000);
        // VBV buffer ~0.25s in BYTES (codecapi.h AVEncCommonBufferSize is in bytes):
        // spacious enough to prevent single-frame QP collapse without giant startup bursts.
        let vbv_bytes = (mean_bps / 32).max(192 * 1024);
        (mean_bps, max_bps, vbv_bytes)
    }

    unsafe fn apply_codec_api_settings(
        codec_api: &ICodecAPI,
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u8,
        bitrate_kbps: u32,
        log_summary: bool,
    ) {
        let (mean_bps, max_bps, vbv_bytes) = Self::calc_rate_params(bitrate_kbps);

        // AVLowLatencyMode takes DWORD/UINT32 (1 = enabled), AVEncCommonLowLatency takes BOOL.
        let low_lat_u32 = VARIANT::from(1u32);
        let r_ll_mode = codec_api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &low_lat_u32);
        let low_lat_bool = VARIANT::from(true);
        let r_ll_common = codec_api.SetValue(&CODECAPI_AV_ENC_COMMON_LOW_LATENCY, &low_lat_bool);
        let r_realtime = codec_api.SetValue(&CODECAPI_AV_ENC_COMMON_REAL_TIME, &low_lat_bool);

        let no_bframes = VARIANT::from(0u32);
        let r_bframes = codec_api.SetValue(&CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT, &no_bframes);

        // Prefer LowDelayVBR (4) -> PeakConstrainedVBR (1) -> CBR (0).
        // Avoids strict single-frame CBR filler padding and QP spikes during rapid 3D camera movement.
        let mut chosen_rc = "default";
        for (mode, label) in [
            (RC_MODE_LOW_DELAY_VBR, "LowDelayVBR"),
            (RC_MODE_PEAK_CONSTRAINED_VBR, "PeakConstrainedVBR"),
            (RC_MODE_CBR, "CBR"),
        ] {
            let v = VARIANT::from(mode);
            if codec_api
                .SetValue(&CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE, &v)
                .is_ok()
            {
                chosen_rc = label;
                break;
            }
        }

        // Balance visual detail with real-time encode throughput (0=fastest..100=best quality).
        // Balanced (50 -> Intel QSV TU4) yields noticeably cleaner textures than TU7 at 60fps;
        // drop to 0 for high-refresh (>60fps) or >1600p so frame pacing stays locked.
        let pixels = (width as u64) * (height as u64);
        let qvs_val: u32 = if fps > 60 || pixels > 2560 * 1600 {
            0
        } else {
            50
        };
        let qvs = VARIANT::from(qvs_val);
        let r_qvs = codec_api.SetValue(&CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED, &qvs);

        // Long GOP (~60s): avoids 2-second IDR bitrate spikes/breathing in games; loss recovery uses on-demand IDR.
        let gop_frames = (fps as u32).saturating_mul(60).max(1800);
        let gop_v = VARIANT::from(gop_frames);
        let r_gop = codec_api.SetValue(&CODECAPI_AV_ENC_MPV_GOP_SIZE, &gop_v);

        let mean_v = VARIANT::from(mean_bps);
        let r_mean = codec_api.SetValue(&CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE, &mean_v);
        let max_v = VARIANT::from(max_bps);
        let r_max = codec_api.SetValue(&CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE, &max_v);
        let buf_v = VARIANT::from(vbv_bytes);
        let r_buf = codec_api.SetValue(&CODECAPI_AV_ENC_COMMON_BUFFER_SIZE, &buf_v);

        // Soft QP guardrails prevent sudden heavy blur while allowing high detail on static/low-motion frames.
        let min_qp = VARIANT::from(12u32);
        let max_qp = VARIANT::from(38u32);
        let r_min_qp = codec_api.SetValue(&CODECAPI_AV_ENC_VIDEO_MIN_QP, &min_qp);
        let r_max_qp = codec_api.SetValue(&CODECAPI_AV_ENC_VIDEO_MAX_QP, &max_qp);

        if codec == VideoCodec::H264 {
            let cabac = VARIANT::from(true);
            let _ = codec_api.SetValue(&CODECAPI_AV_ENC_H264_CABAC_ENABLE, &cabac);
        }

        if log_summary {
            log::info!(
                "MFT ICodecAPI configured: rc={chosen_rc} mean={}kbps max={}kbps vbv={}KB gop={gop_frames} qvs={qvs_val}(ok={}) ll=(mode:{} common:{} rt:{}) b0={} qp=(min:{} max:{}) mean_ok={} max_ok={} buf_ok={} gop_ok={}",
                mean_bps / 1000,
                max_bps / 1000,
                vbv_bytes / 1024,
                r_qvs.is_ok(),
                r_ll_mode.is_ok(),
                r_ll_common.is_ok(),
                r_realtime.is_ok(),
                r_bframes.is_ok(),
                r_min_qp.is_ok(),
                r_max_qp.is_ok(),
                r_mean.is_ok(),
                r_max.is_ok(),
                r_buf.is_ok(),
                r_gop.is_ok(),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn init_one_mft(
        device: &ID3D11Device,
        activate: IMFActivate,
        width: u32,
        height: u32,
        codec: VideoCodec,
        subtype: GUID,
        fps: u8,
        bitrate_kbps: u32,
        hardware: bool,
        full_range: bool,
    ) -> Result<Self> {
        let transform: IMFTransform = activate
            .ActivateObject()
            .context("IMFActivate::ActivateObject")?;

        // Unlock async MFT if needed
        let mut is_async = false;
        if let Ok(attrs) = transform.GetAttributes() {
            if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                is_async = true;
            }
        }

        // Try binding D3D11 device manager so hardware encoders consume VRAM NV12 directly.
        // If rejected (e.g., cross-GPU or software MFT), gracefully fall back to CPU NV12 buffers.
        let mut dxgi_mgr_opt: Option<IMFDXGIDeviceManager> = None;
        let mut uses_d3d_manager = false;
        if hardware {
            let mut reset_token = 0u32;
            let mut dxgi_mgr: Option<IMFDXGIDeviceManager> = None;
            if MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_mgr).is_ok() {
                if let Some(mgr) = dxgi_mgr {
                    if mgr.ResetDevice(device, reset_token).is_ok() {
                        if let Ok(mgr_unk) = mgr.cast::<windows::core::IUnknown>() {
                            if transform
                                .ProcessMessage(
                                    MFT_MESSAGE_SET_D3D_MANAGER,
                                    mgr_unk.as_raw() as usize,
                                )
                                .is_ok()
                            {
                                uses_d3d_manager = true;
                                dxgi_mgr_opt = Some(mgr);
                            }
                        }
                    }
                }
            }
        }

        // Pre-configure low-latency properties before media type negotiation (required by some MFTs).
        let codec_api_opt = transform.cast::<ICodecAPI>().ok();
        if let Some(ref codec_api) = codec_api_opt {
            Self::apply_codec_api_settings(codec_api, codec, width, height, fps, bitrate_kbps, false);
        }

        let nominal_range = if full_range {
            MF_NOMINAL_RANGE_0_255
        } else {
            MF_NOMINAL_RANGE_16_235
        };

        // Output media type (HEVC / H264 Annex-B) with BT.709 color VUI metadata (safe fallback if rejected).
        let build_out_type = |with_color: bool| -> Result<_> {
            let t = MFCreateMediaType().context("MFCreateMediaType output")?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            t.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, 2)?; // Progressive
            t.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps as u32, 1))?;
            if with_color {
                let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MF_VIDEO_TRANSFER_MATRIX_BT709);
                let _ = t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MF_VIDEO_PRIMARIES_BT709);
                let _ = t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MF_VIDEO_TRANS_FUNC_709);
                let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, nominal_range);
                let _ = t.SetUINT32(&MF_MT_VIDEO_CHROMA_SITING, MF_VIDEO_CHROMA_SUBSAMPLING_MPEG2);
            }
            Ok(t)
        };
        let out_type_color = build_out_type(true)?;
        if let Err(e) = transform.SetOutputType(0, &out_type_color, 0) {
            log::debug!("SetOutputType with BT.709 color metadata rejected ({e}), retrying basic type");
            let out_type_basic = build_out_type(false)?;
            transform
                .SetOutputType(0, &out_type_basic, 0)
                .context("SetOutputType")?;
        }

        // Input media type (NV12) with matching BT.709 color metadata (safe fallback if rejected).
        let build_in_type = |with_color: bool| -> Result<_> {
            let t = MFCreateMediaType().context("MFCreateMediaType input")?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, 2)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps as u32, 1))?;
            if with_color {
                let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MF_VIDEO_TRANSFER_MATRIX_BT709);
                let _ = t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MF_VIDEO_PRIMARIES_BT709);
                let _ = t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MF_VIDEO_TRANS_FUNC_709);
                let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, nominal_range);
                let _ = t.SetUINT32(&MF_MT_VIDEO_CHROMA_SITING, MF_VIDEO_CHROMA_SUBSAMPLING_MPEG2);
            }
            Ok(t)
        };
        let in_type_color = build_in_type(true)?;
        if let Err(e) = transform.SetInputType(0, &in_type_color, 0) {
            log::debug!("SetInputType with BT.709 color metadata rejected ({e}), retrying basic type");
            let in_type_basic = build_in_type(false)?;
            transform
                .SetInputType(0, &in_type_basic, 0)
                .context("SetInputType")?;
        }

        // Re-apply ICodecAPI AFTER SetOutputType/SetInputType because many hardware MFTs
        // (Intel QSV / NVIDIA / AMD) reset or only accept RC/Quality/VBV properties post-negotiation.
        if let Some(ref codec_api) = codec_api_opt {
            Self::apply_codec_api_settings(codec_api, codec, width, height, fps, bitrate_kbps, true);
        }

        let out_info = transform
            .GetOutputStreamInfo(0)
            .context("GetOutputStreamInfo")?;
        let provides_samples =
            (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
        let output_buf_size = out_info.cbSize.max(512 * 1024);

        let staging_nv12 = if uses_d3d_manager {
            None
        } else {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut tex = None;
            device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .context("CreateTexture2D staging NV12")?;
            tex
        };

        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

        let event_gen = if is_async {
            transform.cast::<IMFMediaEventGenerator>().ok()
        } else {
            None
        };

        Ok(Self {
            transform,
            activate,
            event_gen,
            codec,
            _dxgi_mgr: dxgi_mgr_opt,
            uses_d3d_manager,
            staging_nv12,
            width,
            height,
            provides_samples,
            output_buf_size,
            pending_inputs: 0,
        })
    }

    fn force_keyframe(&self) {
        unsafe {
            if let Ok(codec_api) = self.transform.cast::<ICodecAPI>() {
                // codecapi.h: CODECAPI_AVEncVideoForceKeyFrame takes UINT32 (VT_UI4 = 1), NOT BOOL!
                let v = VARIANT::from(1u32);
                if let Err(e) = codec_api.SetValue(&CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, &v) {
                    log::debug!("CODECAPI_AVEncVideoForceKeyFrame(1u32) failed: {e}");
                }
            }
        }
    }

    fn update_bitrate(&self, bitrate_kbps: u32) -> bool {
        unsafe {
            if let Ok(codec_api) = self.transform.cast::<ICodecAPI>() {
                let (mean_bps, max_bps, vbv_bytes) = Self::calc_rate_params(bitrate_kbps);
                let mean_v = VARIANT::from(mean_bps);
                let ok = codec_api
                    .SetValue(&CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE, &mean_v)
                    .is_ok();
                let max_v = VARIANT::from(max_bps);
                let _ = codec_api.SetValue(&CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE, &max_v);
                let buf_v = VARIANT::from(vbv_bytes);
                let _ = codec_api.SetValue(&CODECAPI_AV_ENC_COMMON_BUFFER_SIZE, &buf_v);
                if ok {
                    log::info!(
                        "Updated encoder bitrate live -> mean={}kbps max={}kbps vbv={}KB",
                        mean_bps / 1000,
                        max_bps / 1000,
                        vbv_bytes / 1024
                    );
                } else {
                    log::warn!("Live bitrate update to {bitrate_kbps}kbps rejected by MFT, will rebuild encoder");
                }
                return ok;
            }
            false
        }
    }

    unsafe fn make_input_buffer(
        &self,
        context: &ID3D11DeviceContext,
        nv12_tex: &ID3D11Texture2D,
    ) -> Result<IMFMediaBuffer> {
        if self.uses_d3d_manager {
            return MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_tex, 0, false)
                .context("MFCreateDXGISurfaceBuffer");
        }
        let staging = self
            .staging_nv12
            .as_ref()
            .ok_or_else(|| anyhow!("missing staging NV12 texture"))?;
        context.CopyResource(staging, nv12_tex);

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .context("Map staging NV12")?;

        let w = self.width as usize;
        let h = self.height as usize;
        let uv_h = h / 2;
        let total_len = w * (h + uv_h);
        let mem_buf = windows::Win32::Media::MediaFoundation::MFCreateMemoryBuffer(total_len as u32)
            .context("MFCreateMemoryBuffer NV12")?;
        let mut dst_ptr: *mut u8 = std::ptr::null_mut();
        mem_buf.Lock(&mut dst_ptr, None, None)?;

        let src_base = mapped.pData as *const u8;
        let pitch = mapped.RowPitch as usize;
        for row in 0..h {
            std::ptr::copy_nonoverlapping(src_base.add(row * pitch), dst_ptr.add(row * w), w);
        }
        let src_uv = src_base.add(h * pitch);
        let dst_uv = dst_ptr.add(h * w);
        for row in 0..uv_h {
            std::ptr::copy_nonoverlapping(src_uv.add(row * pitch), dst_uv.add(row * w), w);
        }

        mem_buf.Unlock()?;
        mem_buf.SetCurrentLength(total_len as u32)?;
        context.Unmap(staging, 0);
        Ok(mem_buf)
    }

    unsafe fn poll_async_events(
        &mut self,
        ev_gen: &IMFMediaEventGenerator,
        packets: &mut Vec<(Bytes, bool)>,
    ) -> Result<bool> {
        let mut saw_any = false;
        loop {
            match ev_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(MF_EVENT_FLAG_NO_WAIT)) {
                Ok(ev) => {
                    saw_any = true;
                    let ev_type = ev.GetType().context("IMFMediaEvent::GetType")?;
                    let ev_status = ev.GetStatus();
                    log::debug!("MFT event type={ev_type} status={ev_status:?}");
                    if ev_type == ME_TRANSFORM_NEED_INPUT {
                        self.pending_inputs = self.pending_inputs.saturating_add(1);
                    } else if ev_type == ME_TRANSFORM_HAVE_OUTPUT {
                        if let Some(pkt) = self.drain_one_output().context("drain_one_output(async)")? {
                            packets.push(pkt);
                        }
                    }
                }
                Err(e) if e.code().0 == HRESULT_MF_E_NO_EVENTS_AVAILABLE => break,
                Err(e) => return Err(e).context("IMFMediaEventGenerator::GetEvent(NO_WAIT)"),
            }
        }
        Ok(saw_any)
    }

    fn encode_surface(
        &mut self,
        context: &ID3D11DeviceContext,
        nv12_tex: &ID3D11Texture2D,
        pts_100ns: i64,
        duration_100ns: i64,
        force_kf: bool,
    ) -> Result<Vec<(Bytes, bool)>> {
        if force_kf {
            self.force_keyframe();
        }
        unsafe {
            let sample = MFCreateSample().context("MFCreateSample")?;
            let buf = self.make_input_buffer(context, nv12_tex)?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(pts_100ns)?;
            sample.SetSampleDuration(duration_100ns)?;

            let mut packets = Vec::new();
            if let Some(ev_gen) = self.event_gen.clone() {
                // Drain any already-queued MFT events without blocking.
                self.poll_async_events(&ev_gen, &mut packets)?;

                // Wait briefly for an input slot if none is queued yet.
                let input_deadline = Instant::now() + Duration::from_millis(80);
                while self.pending_inputs == 0 && Instant::now() < input_deadline {
                    std::thread::sleep(Duration::from_millis(1));
                    self.poll_async_events(&ev_gen, &mut packets)?;
                }

                if self.pending_inputs > 0 {
                    self.transform
                        .ProcessInput(0, &sample, 0)
                        .context("IMFTransform::ProcessInput(async)")?;
                    self.pending_inputs -= 1;

                    // Collect output packets without ever deadlocking if the MFT wants
                    // another pre-roll frame first.
                    let out_deadline = Instant::now() + Duration::from_millis(40);
                    let initial_pkts = packets.len();
                    let initial_need = self.pending_inputs;
                    while Instant::now() < out_deadline {
                        self.poll_async_events(&ev_gen, &mut packets)?;
                        if packets.len() > initial_pkts || self.pending_inputs > initial_need {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            } else {
                // Sync MFT direct call
                self.transform.ProcessInput(0, &sample, 0)?;
                loop {
                    match self.drain_one_output() {
                        Ok(Some(pkt)) => packets.push(pkt),
                        Ok(None) => break,
                        Err(e) => return Err(e),
                    }
                }
            }
            Ok(packets)
        }
    }

    unsafe fn drain_one_output(&self) -> Result<Option<(Bytes, bool)>> {
        let mut out_sample = if self.provides_samples {
            None
        } else {
            let s = MFCreateSample()?;
            let b = windows::Win32::Media::MediaFoundation::MFCreateMemoryBuffer(
                self.output_buf_size,
            )?;
            s.AddBuffer(&b)?;
            Some(s)
        };

        let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(out_sample.take()),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let hr = self.transform.ProcessOutput(0, &mut out_buf, &mut status);
        let produced_sample = std::mem::ManuallyDrop::take(&mut out_buf[0].pSample);
        let _events = std::mem::ManuallyDrop::take(&mut out_buf[0].pEvents);

        if let Err(e) = hr {
            if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                return Ok(None);
            }
            return Err(e).context("IMFTransform::ProcessOutput");
        }

        let Some(sample) = produced_sample else {
            return Ok(None);
        };
        let is_keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        let media_buf = sample.ConvertToContiguousBuffer()?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut cur_len = 0u32;
        media_buf.Lock(&mut ptr, None, Some(&mut cur_len))?;
        let data = if !ptr.is_null() && cur_len > 0 {
            Bytes::copy_from_slice(std::slice::from_raw_parts(ptr, cur_len as usize))
        } else {
            Bytes::new()
        };
        media_buf.Unlock()?;

        if data.is_empty() {
            Ok(None)
        } else {
            Ok(Some((data, is_keyframe)))
        }
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}

/// Standalone hardware encoder self-test that does not require interactive DXGI desktop access.
pub fn run_encoder_only_self_test() -> Result<()> {
    unsafe {
        let _timer_guard = HighResTimerGuard::new();
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit_com = hr.is_ok();
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).context("MFStartup")?;

        let result = (|| -> Result<()> {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
            let adapter: IDXGIAdapter1 = factory.EnumAdapters1(0).context("EnumAdapters1(0)")?;
            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice")?;
            let device = device.unwrap();
            let context = context.unwrap();
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let width = 2560u32;
            let height = 1600u32;
            let mut converter = GpuBgraToNv12::new(&device, &context, width, height, 0, 0)?;

            let src_bgra_desc = D3D11_TEXTURE2D_DESC {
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
            let mut src_bgra = None;
            device
                .CreateTexture2D(&src_bgra_desc, None, Some(&mut src_bgra))
                .context("CreateTexture2D synthetic BGRA")?;
            let src_bgra = src_bgra.unwrap();

            converter.update_raw_desktop(&context, &src_bgra);
            converter.composite_cursor_and_convert(&context, true)?;

            let mut encoder = MfEncoder::new(
                &device,
                width,
                height,
                VideoStreamConfig {
                    display: None,
                    window: None,
                    codec: VideoCodec::H265,
                    fps: 60,
                    bitrate_kbps: 20_000,
                },
                converter.is_full_range(),
            )?;

            // Pre-upload 4 smoothly panning textured BGRA surfaces to VRAM (4px pan/frame,
            // realistic 3D camera motion) to benchmark true GPU VideoProcessor + hardware MFT latency.
            let mut vram_frames = Vec::with_capacity(4);
            let mut cpu_bgra = vec![0u8; (width * height * 4) as usize];
            for variant in 0..4u32 {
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
                        cpu_bgra[idx] = if checker != 0 { 200u8.saturating_sub(grad) } else { 40 + grad };
                        cpu_bgra[idx + 1] = ((sx >> 2) & 0xFF) as u8;
                        cpu_bgra[idx + 2] = ((y >> 2) & 0xFF) as u8;
                        cpu_bgra[idx + 3] = 255;
                    }
                }
                let mut tex = None;
                device
                    .CreateTexture2D(&src_bgra_desc, None, Some(&mut tex))
                    .context("CreateTexture2D synthetic BGRA variant")?;
                let tex = tex.unwrap();
                context.UpdateSubresource(
                    &tex,
                    0,
                    None,
                    cpu_bgra.as_ptr() as *const _,
                    width * 4,
                    0,
                );
                vram_frames.push(tex);
            }
            context.Flush();

            let mut total_frames = 0u32;
            let mut keyframes = 0u32;
            let mut total_bytes = 0usize;
            let mut max_p_bytes = 0usize;
            let mut min_p_bytes = usize::MAX;
            let mut pure_convert_us = 0u128;
            let mut pure_encode_us = 0u128;
            let mut steady_encode_us = 0u128;
            let mut steady_count = 0u32;
            let mut first_enc_ms = 0.0f64;
            for i in 0..60i64 {
                let t0 = Instant::now();
                converter.convert_bgra_direct(&context, &vram_frames[(i as usize) % vram_frames.len()], true)?;
                let t1 = Instant::now();
                let pkts = encoder.encode_surface(
                    &context,
                    converter.current_nv12_tex(),
                    i * 166_666,
                    166_666,
                    i == 0 || i == 30,
                )?;
                let t2 = Instant::now();
                pure_convert_us += (t1 - t0).as_micros();
                let enc_us = (t2 - t1).as_micros();
                pure_encode_us += enc_us;
                if i == 0 {
                    first_enc_ms = enc_us as f64 / 1000.0;
                } else if i >= 5 {
                    steady_encode_us += enc_us;
                    steady_count += 1;
                }
                for (data, is_kf) in pkts {
                    total_frames += 1;
                    if is_kf {
                        keyframes += 1;
                    } else {
                        max_p_bytes = max_p_bytes.max(data.len());
                        min_p_bytes = min_p_bytes.min(data.len());
                    }
                    total_bytes += data.len();
                    if total_frames == 1 {
                        let head: Vec<String> =
                            data.iter().take(128).map(|b| format!("{b:02X}")).collect();
                        log::info!(
                            "Encoded frame #1 (SPS/PPS header): codec={:?} kf={is_kf} bytes={} head={}",
                            encoder.codec,
                            data.len(),
                            head.join(" ")
                        );
                    } else if total_frames <= 4 || is_kf {
                        let head: Vec<String> =
                            data.iter().take(24).map(|b| format!("{b:02X}")).collect();
                        log::info!(
                            "Encoded frame #{total_frames}: codec={:?} kf={is_kf} bytes={} head={}",
                            encoder.codec,
                            data.len(),
                            head.join(" ")
                        );
                    }
                }
            }
            if total_frames == 0 {
                bail!("encoder produced 0 frames out of 30 inputs");
            }
            if keyframes < 2 {
                bail!("force_keyframe did not produce second IDR (keyframes={keyframes})");
            }
            let avg_conv_ms = (pure_convert_us as f64 / 1000.0) / (total_frames as f64);
            let avg_enc_ms = (pure_encode_us as f64 / 1000.0) / (total_frames as f64);
            let steady_enc_ms = (steady_encode_us as f64 / 1000.0) / (steady_count.max(1) as f64);
            let simulated_mbps = (total_bytes as f64 * 8.0) / (total_frames as f64 / 60.0) / 1_000_000.0;
            log::info!(
                "Encoder-only self-test PASSED: codec={:?} frames={total_frames} keyframes={keyframes} bytes={total_bytes} (~{simulated_mbps:.1} Mbps @60fps, P-frame min={min_p_bytes}B max={max_p_bytes}B, avg_convert={avg_conv_ms:.2}ms first_enc={first_enc_ms:.2}ms steady_enc={steady_enc_ms:.2}ms avg_enc={avg_enc_ms:.2}ms)",
                encoder.codec
            );
            Ok(())
        })();

        let _ = MFShutdown();
        if should_uninit_com {
            CoUninitialize();
        }
        result
    }
}

const ES_CONTINUOUS: u32 = 0x8000_0000;
const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;

extern "system" {
    fn SetThreadExecutionState(es_flags: u32) -> u32;
}

#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(u_period: u32) -> u32;
    fn timeEndPeriod(u_period: u32) -> u32;
}

struct HighResTimerGuard(bool);

impl HighResTimerGuard {
    fn new() -> Self {
        let ok = unsafe { timeBeginPeriod(1) == 0 };
        Self(ok)
    }
}

impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                let _ = timeEndPeriod(1);
            }
        }
    }
}

fn set_display_keep_awake(active: bool) {
    unsafe {
        let flags = if active {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        let _ = SetThreadExecutionState(flags);
    }
}

/// Sends a zero-net-movement mouse nudge tagged as Zhichi remote input so Windows wakes
/// a turned-off monitor and DWM immediately emits frame #0 even on a static desktop.
fn wake_display_nudge() {
    unsafe {
        let inputs = [
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 1,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE,
                        time: 0,
                        dwExtraInfo: crate::input::ZHICHI_INPUT_EXTRA_INFO,
                    },
                },
            },
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: -1,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE,
                        time: 0,
                        dwExtraInfo: crate::input::ZHICHI_INPUT_EXTRA_INFO,
                    },
                },
            },
        ];
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

enum VideoEncoder {
    Nvenc(crate::nvenc::NvencEncoder),
    Mf(MfEncoder),
}

impl VideoEncoder {
    fn new(
        capture_device: &ID3D11Device,
        width: u32,
        height: u32,
        cfg: VideoStreamConfig,
        full_range: bool,
    ) -> Result<Self> {
        // 1. Prefer native NVIDIA NVENC (supports true HEVC 4:4:4 + Spatial AQ + ultra-low latency).
        match crate::nvenc::NvencEncoder::new(
            capture_device,
            width,
            height,
            cfg.codec,
            cfg.fps,
            cfg.bitrate_kbps,
        ) {
            Ok(nv) => return Ok(Self::Nvenc(nv)),
            Err(e) => {
                log::info!("Native NVENC ({:?}) unavailable ({e:#}); trying fallback", cfg.codec);
            }
        }
        // If 4:4:4 was requested on an older NVIDIA GPU without 4:4:4, try NVENC 4:2:0 first.
        if cfg.codec == VideoCodec::H265_444 {
            if let Ok(nv) = crate::nvenc::NvencEncoder::new(
                capture_device,
                width,
                height,
                VideoCodec::H265,
                cfg.fps,
                cfg.bitrate_kbps,
            ) {
                log::info!("NVENC fell back from HEVC 4:4:4 to HEVC 4:2:0");
                return Ok(Self::Nvenc(nv));
            }
        }
        // 2. Fallback to Windows Media Foundation hardware/software MFT (Intel QSV / AMD AMF / SW).
        let mf = MfEncoder::new(capture_device, width, height, cfg, full_range)?;
        Ok(Self::Mf(mf))
    }

    fn codec(&self) -> VideoCodec {
        match self {
            Self::Nvenc(nv) => nv.codec,
            Self::Mf(mf) => mf.codec,
        }
    }

    fn needs_nv12(&self) -> bool {
        matches!(self, Self::Mf(_))
    }

    fn reconfigure(&self, fps: u8, bitrate_kbps: u32, fps_changed: bool) -> bool {
        match self {
            Self::Nvenc(nv) => nv.reconfigure(fps, bitrate_kbps),
            Self::Mf(mf) => {
                if fps_changed {
                    false
                } else {
                    mf.update_bitrate(bitrate_kbps)
                }
            }
        }
    }

    fn encode(
        &mut self,
        capture: &CaptureBackend,
        pts_100ns: i64,
        duration_100ns: i64,
        force_kf: bool,
    ) -> Result<Vec<(Bytes, bool)>> {
        match self {
            Self::Nvenc(nv) => {
                let (data, is_kf, _qp) = nv.encode_bgra(
                    capture.context(),
                    capture.current_bgra_tex(),
                    pts_100ns,
                    duration_100ns,
                    force_kf,
                )?;
                if data.is_empty() {
                    Ok(Vec::new())
                } else {
                    Ok(vec![(data, is_kf)])
                }
            }
            Self::Mf(mf) => mf.encode_surface(
                capture.context(),
                capture.current_nv12_tex(),
                pts_100ns,
                duration_100ns,
                force_kf,
            ),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_win_video_pipeline(
    initial: VideoStreamConfig,
    stop: Arc<AtomicBool>,
    force_keyframe: Arc<AtomicBool>,
    target_codec: Arc<AtomicU8>,
    target_fps: Arc<AtomicU8>,
    target_bitrate_kbps: Arc<AtomicU32>,
    mut on_packet: Box<dyn FnMut(EncodedVideoPacket) + Send>,
) -> Result<()> {
    unsafe {
        set_display_keep_awake(true);
        let _timer_guard = HighResTimerGuard::new();
        wake_display_nudge();

        let ro_ok = RoInitialize(RO_INIT_MULTITHREADED).is_ok();
        let should_uninit_com = if ro_ok {
            false
        } else {
            CoInitializeEx(None, COINIT_MULTITHREADED).is_ok()
        };
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).context("MFStartup")?;

        let result = (|| -> Result<()> {
            let mut last_requested_codec = initial.codec;
            let mut last_fps = initial.fps.clamp(15, 120);
            let mut last_bitrate = initial.bitrate_kbps.clamp(1_000, 100_000);
            let mut frame_id = 0u32;
            let started = Instant::now();
            let mut last_encode_at = Instant::now() - Duration::from_secs(1);
            let mut last_wake_nudge = Instant::now();
            let mut last_desktop_check = Instant::now();
            let mut wgc_unavailable = false;

            let mut capture_opt: Option<CaptureBackend> = None;
            let mut encoder_opt: Option<VideoEncoder> = None;

            while !stop.load(Ordering::Relaxed) {
                if (initial.display.is_some() || initial.window.is_some()) && frame_id == 0 && started.elapsed() > Duration::from_secs(10) {
                    bail!("timed out waiting for first capture frame");
                }
                let req_codec = VideoCodec::try_from(target_codec.load(Ordering::Relaxed))
                    .unwrap_or(last_requested_codec);
                let fps_limit = if initial.display.is_some() { initial.fps } else { 120 };
                let fps = target_fps.load(Ordering::Relaxed).clamp(15, fps_limit);
                let frame_interval = Duration::from_micros(1_000_000 / fps as u64);
                let cur_bitrate = target_bitrate_kbps
                    .load(Ordering::Relaxed)
                    .clamp(1_000, 100_000);

                // Periodically check for Lock Screen / UAC desktop transitions so WGC yields
                // cleanly to DXGI on `Winlogon` and resumes on `Default`.
                if capture_opt.is_some() && last_desktop_check.elapsed() >= Duration::from_millis(300) {
                    last_desktop_check = Instant::now();
                    if let Some(region) = initial.display {
                        crate::virtual_display::check_region(region)?;
                    }
                    let on_default = crate::service::active_input_desktop_is_default();
                    let using_wgc = capture_opt.as_ref().is_some_and(|c| c.is_wgc());
                    if let Some(window) = initial.window {
                        anyhow::ensure!(on_default && crate::window_capture::region(window).is_some(),
                            "window closed, minimized, resized, or desktop locked");
                    } else if using_wgc && !on_default {
                        log::info!("Active desktop left Default (Lock/UAC), switching WGC -> DXGI");
                        encoder_opt = None;
                        capture_opt = None;
                    } else if !using_wgc && on_default && !wgc_unavailable {
                        log::info!("Returned to Default desktop, switching DXGI -> WGC");
                        encoder_opt = None;
                        capture_opt = None;
                    }
                }

                // Lazily initialize capture first (only tear down capture when capture itself fails)
                if capture_opt.is_none() {
                    encoder_opt = None;
                    crate::service::sync_thread_to_input_desktop();
                    let on_default = crate::service::active_input_desktop_is_default();
                    if let Some(region) = initial.display {
                        crate::virtual_display::check_region(region)?;
                    }
                    let cap_res = if let Some(window) = initial.window {
                        anyhow::ensure!(on_default && crate::window_capture::region(window).is_some(),
                            "window is no longer available");
                        WgcCapture::new(None, Some(window)).map(CaptureBackend::Wgc)
                    } else if on_default && !wgc_unavailable {
                        match WgcCapture::new(initial.display, None) {
                            Ok(wgc) => Ok(CaptureBackend::Wgc(wgc)),
                            Err(e) => {
                                log::warn!("WgcCapture init failed ({e:#}), falling back to DXGI...");
                                wgc_unavailable = true;
                                DxgiCapture::new(initial.display).map(CaptureBackend::Dxgi)
                            }
                        }
                    } else {
                        DxgiCapture::new(initial.display).map(CaptureBackend::Dxgi)
                    };
                    match cap_res {
                        Ok(cap) => {
                            capture_opt = Some(cap);
                            last_wake_nudge = Instant::now() - Duration::from_millis(120);
                        }
                        Err(e) => {
                            if initial.window.is_some() {
                                return Err(e.context("cannot capture selected window"));
                            }
                            if initial.display.is_some() {
                                return Err(e.context("cannot capture iPad display"));
                            }
                            log::warn!("Capture init failed ({e:#}), retrying in 250ms...");
                            if last_wake_nudge.elapsed() >= Duration::from_millis(900) {
                                wake_display_nudge();
                                last_wake_nudge = Instant::now();
                            }
                            std::thread::sleep(Duration::from_millis(250));
                            continue;
                        }
                    }
                }

                // Lazily initialize / rebuild encoder independently without interrupting capture
                if encoder_opt.is_none() {
                    let cap = capture_opt.as_ref().unwrap();
                    match VideoEncoder::new(
                        cap.device(),
                        cap.width(),
                        cap.height(),
                        VideoStreamConfig {
                            display: initial.display,
                            window: initial.window,
                            codec: req_codec,
                            fps,
                            bitrate_kbps: cur_bitrate,
                        },
                        cap.is_full_range(),
                    ) {
                        Ok(enc) => {
                            last_requested_codec = req_codec;
                            last_fps = fps;
                            last_bitrate = cur_bitrate;
                            encoder_opt = Some(enc);
                            force_keyframe.store(true, Ordering::Relaxed);
                        }
                        Err(e) => {
                            if initial.window.is_some() { return Err(e.context("window encoder initialization failed")); }
                            log::warn!("VideoEncoder init failed ({e:#}), retrying in 250ms...");
                            std::thread::sleep(Duration::from_millis(250));
                            continue;
                        }
                    }
                }

                if req_codec != last_requested_codec {
                    log::info!("Requested codec changed {last_requested_codec:?} -> {req_codec:?}, rebuilding encoder");
                    last_requested_codec = req_codec;
                    encoder_opt = None;
                    continue;
                }

                let fps_changed = fps != last_fps;
                let br_changed = cur_bitrate != last_bitrate;
                if fps_changed || br_changed {
                    let ok = encoder_opt
                        .as_ref()
                        .is_some_and(|enc| enc.reconfigure(fps, cur_bitrate, fps_changed));
                    last_fps = fps;
                    last_bitrate = cur_bitrate;
                    if !ok {
                        encoder_opt = None;
                        continue;
                    }
                }

                let capture = capture_opt.as_mut().unwrap();
                let encoder = encoder_opt.as_mut().unwrap();

                // Pace BEFORE capturing so high-refresh DWM animations (Start Menu / Alt+Tab)
                // always deliver the freshest frame right on the target cadence without
                // overwriting in-flight GPU surfaces or encoding stale frames.
                if capture.has_frame() && frame_id > 0 && !force_keyframe.load(Ordering::Relaxed) {
                    let pre_elapsed = last_encode_at.elapsed();
                    if pre_elapsed < frame_interval {
                        std::thread::sleep(frame_interval - pre_elapsed);
                    }
                }

                let wait_ms = frame_interval.as_millis().clamp(4, 33) as u32;
                let updated = match capture.capture_frame(wait_ms, encoder.needs_nv12()) {
                    Ok(u) => u,
                    Err(e) => {
                        if initial.window.is_some() {
                            return Err(e.context("window capture ended"));
                        }
                        log::warn!("Capture lost ({e:#}), rebuilding capture+encoder...");
                        encoder_opt = None;
                        capture_opt = None;
                        std::thread::sleep(Duration::from_millis(180));
                        continue;
                    }
                };

                if !capture.has_frame() && last_wake_nudge.elapsed() >= Duration::from_millis(120) {
                    wake_display_nudge();
                    last_wake_nudge = Instant::now();
                }

                let kf_requested = force_keyframe.swap(false, Ordering::Relaxed);
                let elapsed = last_encode_at.elapsed();
                let should_encode = capture.has_frame()
                    && (frame_id == 0 || updated || kf_requested || elapsed >= Duration::from_millis(500));
                if !should_encode {
                    continue;
                }

                let pts_us = started.elapsed().as_micros() as u64;
                let pts_100ns = (pts_us * 10) as i64;
                let dur_100ns = (frame_interval.as_micros() * 10) as i64;

                let encoded_list = match encoder.encode(
                    capture,
                    pts_100ns,
                    dur_100ns,
                    kf_requested || frame_id == 0,
                ) {
                    Ok(list) => list,
                    Err(e) => {
                        if initial.window.is_some() { return Err(e.context("window encoding failed")); }
                        log::warn!("Hardware encode error ({e:#}), rebuilding encoder...");
                        encoder_opt = None;
                        capture_opt = None;
                        std::thread::sleep(Duration::from_millis(180));
                        continue;
                    }
                };
                last_encode_at = Instant::now();

                let actual_codec = encoder.codec();
                for (data, is_keyframe) in encoded_list {
                    frame_id = frame_id.wrapping_add(1);
                    on_packet(EncodedVideoPacket {
                        frame_id,
                        codec: actual_codec,
                        is_keyframe,
                        pts_us,
                        data,
                    });
                }
            }
            Ok(())
        })();

        set_display_keep_awake(false);
        let _ = MFShutdown();
        if ro_ok {
            RoUninitialize();
        } else if should_uninit_com {
            CoUninitialize();
        }
        result
    }
}
