use anyhow::{anyhow, bail, Context, Result};
use bytes::Bytes;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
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
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
use zhichi_host_core::{EncodedVideoPacket, VideoStreamConfig};
use zhichi_proto::VideoCodec;

// Standard Windows CodecAPI GUIDs (ICodecAPI)
const CODECAPI_AV_LOW_LATENCY_MODE: GUID =
    GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: GUID =
    GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);
const CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE: GUID =
    GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
const CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE: GUID =
    GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c8025d);
const ME_TRANSFORM_NEED_INPUT: u32 = 600;
const ME_TRANSFORM_HAVE_OUTPUT: u32 = 601;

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

struct DxgiCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    width: u32,
    height: u32,
    // GPU BGRA -> NV12 converter
    video_context: ID3D11VideoContext,
    _video_device: ID3D11VideoDevice,
    processor: ID3D11VideoProcessor,
    _enumerator: ID3D11VideoProcessorEnumerator,
    bgra_copy: ID3D11Texture2D,
    bgra_input_view: ID3D11VideoProcessorInputView,
    nv12_tex: ID3D11Texture2D,
    nv12_output_view: ID3D11VideoProcessorOutputView,
    has_frame: bool,
}

impl DxgiCapture {
    fn new() -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
            let mut chosen: Option<(IDXGIAdapter1, IDXGIOutput1, u32, u32)> = None;

            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                adapter_idx += 1;
                if let Ok(output) = adapter.EnumOutputs(0) {
                    if let Ok(desc) = output.GetDesc() {
                        let w = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left)
                            .max(0) as u32;
                        let h = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top)
                            .max(0) as u32;
                        if w > 0 && h > 0 {
                            if let Ok(out1) = output.cast::<IDXGIOutput1>() {
                                chosen = Some((adapter, out1, w, h));
                                break;
                            }
                        }
                    }
                }
            }

            let (adapter, output1, width, height) =
                chosen.ok_or_else(|| anyhow!("no active DXGI desktop output found"))?;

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

            // Create GPU BGRA -> NV12 video processor
            let video_device: ID3D11VideoDevice = device.cast().context("ID3D11VideoDevice")?;
            let video_context: ID3D11VideoContext =
                context.cast().context("ID3D11VideoContext")?;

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
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut bgra_copy = None;
            device
                .CreateTexture2D(&bgra_desc, None, Some(&mut bgra_copy))
                .context("CreateTexture2D BGRA")?;
            let bgra_copy = bgra_copy.unwrap();

            let mut bgra_input_view = None;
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
            video_device
                .CreateVideoProcessorInputView(
                    &bgra_copy,
                    &enumerator,
                    &in_view_desc,
                    Some(&mut bgra_input_view),
                )
                .context("CreateVideoProcessorInputView")?;
            let bgra_input_view = bgra_input_view.unwrap();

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
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut nv12_tex = None;
            device
                .CreateTexture2D(&nv12_desc, None, Some(&mut nv12_tex))
                .context("CreateTexture2D NV12")?;
            let nv12_tex = nv12_tex.unwrap();

            let mut nv12_output_view = None;
            let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: windows::Win32::Graphics::Direct3D11::D3D11_TEX2D_VPOV {
                        MipSlice: 0,
                    },
                },
            };
            video_device
                .CreateVideoProcessorOutputView(
                    &nv12_tex,
                    &enumerator,
                    &out_view_desc,
                    Some(&mut nv12_output_view),
                )
                .context("CreateVideoProcessorOutputView")?;
            let nv12_output_view = nv12_output_view.unwrap();

            log::info!("DXGI Desktop Duplication ready: {width}x{height} (GPU NV12 converter active)");
            Ok(Self {
                device,
                context,
                duplication,
                width,
                height,
                video_context,
                _video_device: video_device,
                processor,
                _enumerator: enumerator,
                bgra_copy,
                bgra_input_view,
                nv12_tex,
                nv12_output_view,
                has_frame: false,
            })
        }
    }

    /// Acquires the next desktop frame (if updated) and updates `nv12_tex` in VRAM.
    /// Returns `Ok(true)` if a new frame was captured, `Ok(false)` on timeout.
    fn capture_nv12(&mut self, timeout_ms: u32) -> Result<bool> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            match self
                .duplication
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
            {
                Ok(()) => {
                    if let Some(res) = resource {
                        if let Ok(src_tex) = res.cast::<ID3D11Texture2D>() {
                            self.context.CopyResource(&self.bgra_copy, &src_tex);
                            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                                Enable: true.into(),
                                pInputSurface: std::mem::ManuallyDrop::new(Some(
                                    self.bgra_input_view.clone(),
                                )),
                                ..Default::default()
                            };
                            let blt_res = self.video_context.VideoProcessorBlt(
                                &self.processor,
                                &self.nv12_output_view,
                                0,
                                &[stream],
                            );
                            let _ = blt_res;
                            self.has_frame = true;
                        }
                    }
                    let _ = self.duplication.ReleaseFrame();
                    Ok(self.has_frame)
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
    event_gen: Option<IMFMediaEventGenerator>,
    codec: VideoCodec,
    _dxgi_mgr: IMFDXGIDeviceManager,
    provides_samples: bool,
    output_buf_size: u32,
}

impl MfEncoder {
    fn new(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        cfg: VideoStreamConfig,
    ) -> Result<Self> {
        // Prefer requested codec hardware encoder, fallback to H.264 hardware, then software.
        let candidates = match cfg.codec {
            VideoCodec::H265 => [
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
            match Self::try_create(device, width, height, codec, cfg.fps, cfg.bitrate_kbps, hardware)
            {
                Ok(enc) => {
                    log::info!(
                        "Media Foundation encoder initialized: codec={codec:?} hardware={hardware} {width}x{height}@{}fps {}kbps",
                        cfg.fps,
                        cfg.bitrate_kbps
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

    fn try_create(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        codec: VideoCodec,
        fps: u8,
        bitrate_kbps: u32,
        hardware: bool,
    ) -> Result<Self> {
        unsafe {
            let subtype = match codec {
                VideoCodec::H265 => MFVideoFormat_HEVC,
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

            let slice = std::slice::from_raw_parts(activates_ptr, count as usize);
            let mut activated: Option<IMFTransform> = None;
            for item in slice {
                if let Some(act) = item {
                    if let Ok(mft) = act.ActivateObject::<IMFTransform>() {
                        activated = Some(mft);
                        break;
                    }
                }
            }
            // Release array memory allocated by MFTEnumEx
            for item in slice {
                if let Some(act) = item {
                    let _ = act.ShutdownObject();
                }
            }
            CoTaskMemFree(Some(activates_ptr as *const _));

            let transform = activated.ok_or_else(|| anyhow!("failed to activate MFT"))?;

            // Unlock async MFT if needed
            let mut is_async = false;
            if let Ok(attrs) = transform.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                    is_async = true;
                }
            }

            // Bind D3D11 device manager so hardware encoders consume VRAM NV12 directly
            let mut reset_token = 0u32;
            let mut dxgi_mgr: Option<IMFDXGIDeviceManager> = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_mgr)
                .context("MFCreateDXGIDeviceManager")?;
            let dxgi_mgr = dxgi_mgr.ok_or_else(|| anyhow!("null dxgi device manager"))?;
            dxgi_mgr
                .ResetDevice(device, reset_token)
                .context("IMFDXGIDeviceManager::ResetDevice")?;

            let mgr_unk: windows::core::IUnknown = dxgi_mgr.cast()?;
            let _ = transform.ProcessMessage(
                MFT_MESSAGE_SET_D3D_MANAGER,
                mgr_unk.as_raw() as usize,
            );

            // Configure low-latency rate control via ICodecAPI before setting media types
            if let Ok(codec_api) = transform.cast::<ICodecAPI>() {
                let low_lat = VARIANT::from(true);
                let _ = codec_api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &low_lat);
                // 0 = CBR (consistent low-latency streaming)
                let rc_cbr = VARIANT::from(0u32);
                let _ = codec_api.SetValue(&CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE, &rc_cbr);
                let br = VARIANT::from(bitrate_kbps.saturating_mul(1000));
                let _ = codec_api.SetValue(&CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE, &br);
            }

            // Output media type (HEVC / H264 Annex-B)
            let out_type = MFCreateMediaType().context("MFCreateMediaType output")?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, 2)?; // Progressive
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps as u32, 1))?;
            transform
                .SetOutputType(0, &out_type, 0)
                .context("SetOutputType")?;

            // Input media type (NV12)
            let in_type = MFCreateMediaType().context("MFCreateMediaType input")?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, 2)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps as u32, 1))?;
            transform
                .SetInputType(0, &in_type, 0)
                .context("SetInputType")?;

            let out_info = transform
                .GetOutputStreamInfo(0)
                .context("GetOutputStreamInfo")?;
            let provides_samples =
                (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            let output_buf_size = out_info.cbSize.max(512 * 1024);

            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let event_gen = if is_async {
                transform.cast::<IMFMediaEventGenerator>().ok()
            } else {
                None
            };

            Ok(Self {
                transform,
                event_gen,
                codec,
                _dxgi_mgr: dxgi_mgr,
                provides_samples,
                output_buf_size,
            })
        }
    }

    fn force_keyframe(&self) {
        unsafe {
            if let Ok(codec_api) = self.transform.cast::<ICodecAPI>() {
                let v = VARIANT::from(true);
                let _ = codec_api.SetValue(&CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, &v);
            }
        }
    }

    fn update_bitrate(&self, bitrate_kbps: u32) {
        unsafe {
            if let Ok(codec_api) = self.transform.cast::<ICodecAPI>() {
                let v = VARIANT::from(bitrate_kbps.saturating_mul(1000));
                let _ = codec_api.SetValue(&CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE, &v);
            }
        }
    }

    fn encode_surface(
        &mut self,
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
            let buf: IMFMediaBuffer =
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_tex, 0, false)
                    .context("MFCreateDXGISurfaceBuffer")?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(pts_100ns)?;
            sample.SetSampleDuration(duration_100ns)?;

            let mut packets = Vec::new();
            if let Some(ev_gen) = self.event_gen.clone() {
                // Async MFT event-driven handshake
                let mut sent_input = false;
                let deadline = Instant::now() + Duration::from_millis(250);
                while Instant::now() < deadline {
                    let ev = ev_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
                    let ev_type = ev.GetType()?;
                    if ev_type == ME_TRANSFORM_NEED_INPUT && !sent_input {
                        self.transform.ProcessInput(0, &sample, 0)?;
                        sent_input = true;
                    } else if ev_type == ME_TRANSFORM_HAVE_OUTPUT {
                        if let Some(pkt) = self.drain_one_output()? {
                            packets.push(pkt);
                        }
                        if sent_input {
                            break;
                        }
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
        let produced_sample = std::mem::ManuallyDrop::into_inner(out_buf[0].pSample.clone());
        let _events = std::mem::ManuallyDrop::into_inner(out_buf[0].pEvents.clone());

        if let Err(e) = hr {
            if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                return Ok(None);
            }
            return Err(e.into());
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
        }
    }
}

pub fn run_win_video_pipeline(
    initial: VideoStreamConfig,
    stop: Arc<AtomicBool>,
    force_keyframe: Arc<AtomicBool>,
    target_fps: Arc<AtomicU8>,
    target_bitrate_kbps: Arc<AtomicU32>,
    mut on_packet: Box<dyn FnMut(EncodedVideoPacket) + Send>,
) -> Result<()> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit_com = hr.is_ok();
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).context("MFStartup")?;

        let result = (|| -> Result<()> {
            let mut capture = DxgiCapture::new()?;
            let mut encoder = MfEncoder::new(&capture.device, capture.width, capture.height, initial)?;
            let mut last_bitrate = initial.bitrate_kbps;
            let mut frame_id = 0u32;
            let started = Instant::now();
            let mut last_encode_at = Instant::now() - Duration::from_secs(1);

            while !stop.load(Ordering::Relaxed) {
                let fps = target_fps.load(Ordering::Relaxed).clamp(15, 120);
                let frame_interval = Duration::from_micros(1_000_000 / fps as u64);

                let cur_bitrate = target_bitrate_kbps.load(Ordering::Relaxed);
                if cur_bitrate != last_bitrate && cur_bitrate >= 1_000 {
                    encoder.update_bitrate(cur_bitrate);
                    last_bitrate = cur_bitrate;
                }

                let wait_ms = frame_interval.as_millis().clamp(4, 33) as u32;
                let updated = match capture.capture_nv12(wait_ms) {
                    Ok(u) => u,
                    Err(e) => {
                        log::warn!("DXGI capture lost ({e:#}), recreating pipeline...");
                        std::thread::sleep(Duration::from_millis(120));
                        capture = DxgiCapture::new()?;
                        encoder = MfEncoder::new(
                            &capture.device,
                            capture.width,
                            capture.height,
                            VideoStreamConfig {
                                codec: encoder.codec,
                                fps,
                                bitrate_kbps: last_bitrate,
                            },
                        )?;
                        force_keyframe.store(true, Ordering::Relaxed);
                        continue;
                    }
                };

                let kf_requested = force_keyframe.swap(false, Ordering::Relaxed);
                let elapsed = last_encode_at.elapsed();
                // Encode when screen changed, keyframe requested, or keepalive refresh (500ms)
                let should_encode = capture.has_frame
                    && (updated || kf_requested || elapsed >= Duration::from_millis(500));
                if !should_encode {
                    continue;
                }
                if !kf_requested && elapsed < frame_interval {
                    std::thread::sleep(frame_interval - elapsed);
                }

                let pts_us = started.elapsed().as_micros() as u64;
                let pts_100ns = (pts_us * 10) as i64;
                let dur_100ns = (frame_interval.as_micros() * 10) as i64;

                let encoded_list =
                    encoder.encode_surface(&capture.nv12_tex, pts_100ns, dur_100ns, kf_requested)?;
                last_encode_at = Instant::now();

                for (data, is_keyframe) in encoded_list {
                    frame_id = frame_id.wrapping_add(1);
                    on_packet(EncodedVideoPacket {
                        frame_id,
                        codec: encoder.codec,
                        is_keyframe,
                        pts_us,
                        data,
                    });
                }
            }
            Ok(())
        })();

        let _ = MFShutdown();
        if should_uninit_com {
            CoUninitialize();
        }
        result
    }
}
