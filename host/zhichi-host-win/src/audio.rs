use anyhow::{bail, Context, Result};
use bytes::{BufMut, BytesMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::GUID;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use zhichi_host_core::EncodedAudioPacket;
use zhichi_proto::AudioCodec;

const TARGET_SAMPLE_RATE: u32 = 48_000;
const TARGET_CHANNELS: u8 = 2;
/// 20 ms per audio frame at 48 kHz stereo = 960 frames = 3840 bytes (16-bit LE PCM)
const CHUNK_FRAMES: usize = 960;
const CHUNK_BYTES: usize = CHUNK_FRAMES * 2 * 2;

const WAVE_FORMAT_PCM_TAG: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;

const KSDATAFORMAT_SUBTYPE_PCM: GUID =
    GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

#[derive(Debug, Clone, Copy)]
pub(crate) enum SampleFormat {
    Float32,
    Int16,
}

pub(crate) unsafe fn initialize_shared(
    audio_client: &IAudioClient,
    flags: u32,
    duration: i64,
) -> Result<(u32, usize, SampleFormat)> {
    let mix_ptr: *mut WAVEFORMATEX = audio_client.GetMixFormat().context("GetMixFormat")?;
    if mix_ptr.is_null() {
        bail!("WASAPI GetMixFormat returned null");
    }
    let wf = std::ptr::read_unaligned(mix_ptr);
    let sample_rate = wf.nSamplesPerSec;
    let channels = wf.nChannels as usize;
    let bits = { wf.wBitsPerSample };
    let fmt_tag = { wf.wFormatTag };

    let sample_format = match fmt_tag {
        WAVE_FORMAT_IEEE_FLOAT_TAG if bits == 32 => SampleFormat::Float32,
        WAVE_FORMAT_PCM_TAG if bits == 16 => SampleFormat::Int16,
        WAVE_FORMAT_EXTENSIBLE_TAG if wf.cbSize >= 22 => {
            let ext = std::ptr::read_unaligned(mix_ptr as *const WAVEFORMATEXTENSIBLE);
            let sub = { ext.SubFormat };
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
                SampleFormat::Float32
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM && bits == 16 {
                SampleFormat::Int16
            } else {
                CoTaskMemFree(Some(mix_ptr as *const _));
                bail!("unsupported WASAPI extensible format bits={bits}");
            }
        }
        tag => {
            CoTaskMemFree(Some(mix_ptr as *const _));
            bail!("unsupported WASAPI format tag={tag} bits={bits}");
        }
    };

    if sample_rate == 0 || channels == 0 || wf.nBlockAlign as usize != channels * (bits as usize / 8) {
        CoTaskMemFree(Some(mix_ptr as *const _));
        bail!("invalid WASAPI mix format");
    }
    let init_res = audio_client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        flags,
        duration,
        0,
        mix_ptr,
        None,
    );
    CoTaskMemFree(Some(mix_ptr as *const _));
    init_res.context("IAudioClient::Initialize")?;
    Ok((sample_rate, channels, sample_format))
}

struct WasapiLoopback {
    audio_client: IAudioClient,
    capture_client: IAudioCaptureClient,
    sample_rate: u32,
    channels: usize,
    sample_format: SampleFormat,
}

impl WasapiLoopback {
    unsafe fn open_default() -> Result<Self> {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("CoCreateInstance MMDeviceEnumerator")?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("GetDefaultAudioEndpoint(eRender, eConsole)")?;
        let audio_client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .context("IMMDevice::Activate IAudioClient")?;

        // Keep the 120 ms loopback ring independent of the mic render buffer.
        let (sample_rate, channels, sample_format) =
            initialize_shared(&audio_client, AUDCLNT_STREAMFLAGS_LOOPBACK, 1_200_000)?;

        let capture_client: IAudioCaptureClient = audio_client
            .GetService()
            .context("IAudioClient::GetService IAudioCaptureClient")?;
        audio_client.Start().context("IAudioClient::Start")?;

        log::info!(
            "WASAPI loopback ready: {sample_rate}Hz {channels}ch {sample_format:?} -> 48000Hz 2ch PCM16LE"
        );
        Ok(Self {
            audio_client,
            capture_client,
            sample_rate,
            channels,
            sample_format,
        })
    }
}

impl Drop for WasapiLoopback {
    fn drop(&mut self) {
        unsafe {
            let _ = self.audio_client.Stop();
        }
    }
}

#[inline]
fn f32_to_i16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// Converts captured frames (arbitrary sample rate, channels, Float32/Int16)
/// to interleaved 48 kHz stereo Int16LE samples appended to `out`.
fn convert_and_resample_to_48k_stereo(
    raw: &[u8],
    frames: usize,
    src_rate: u32,
    src_ch: usize,
    fmt: SampleFormat,
    out: &mut BytesMut,
) {
    if frames == 0 {
        return;
    }

    // Fast path: 48 kHz stereo Float32 (99% of Windows 11 desktops)
    if src_rate == TARGET_SAMPLE_RATE && src_ch >= 2 && matches!(fmt, SampleFormat::Float32) {
        let stride = src_ch * 4;
        out.reserve(frames * 4);
        for i in 0..frames {
            let off = i * stride;
            if off + 8 > raw.len() {
                break;
            }
            let l = f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
            let r = f32::from_le_bytes([raw[off + 4], raw[off + 5], raw[off + 6], raw[off + 7]]);
            out.put_i16_le(f32_to_i16(l));
            out.put_i16_le(f32_to_i16(r));
        }
        return;
    }

    // Extract stereo f32 frames first
    let mut stereo: Vec<(f32, f32)> = Vec::with_capacity(frames);
    match fmt {
        SampleFormat::Float32 => {
            let stride = src_ch * 4;
            for i in 0..frames {
                let off = i * stride;
                if off + 4 > raw.len() {
                    break;
                }
                let l = f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
                let r = if src_ch >= 2 && off + 8 <= raw.len() {
                    f32::from_le_bytes([raw[off + 4], raw[off + 5], raw[off + 6], raw[off + 7]])
                } else {
                    l
                };
                stereo.push((l, r));
            }
        }
        SampleFormat::Int16 => {
            let stride = src_ch * 2;
            for i in 0..frames {
                let off = i * stride;
                if off + 2 > raw.len() {
                    break;
                }
                let l = i16::from_le_bytes([raw[off], raw[off + 1]]) as f32 / 32768.0;
                let r = if src_ch >= 2 && off + 4 <= raw.len() {
                    i16::from_le_bytes([raw[off + 2], raw[off + 3]]) as f32 / 32768.0
                } else {
                    l
                };
                stereo.push((l, r));
            }
        }
    }

    if stereo.is_empty() {
        return;
    }

    if src_rate == TARGET_SAMPLE_RATE {
        out.reserve(stereo.len() * 4);
        for (l, r) in stereo {
            out.put_i16_le(f32_to_i16(l));
            out.put_i16_le(f32_to_i16(r));
        }
        return;
    }

    // Linear interpolation resampler to 48 kHz
    let out_frames = ((stereo.len() as f64) * (TARGET_SAMPLE_RATE as f64) / (src_rate as f64))
        .round()
        .max(1.0) as usize;
    let step = (stereo.len() as f64) / (out_frames as f64);
    out.reserve(out_frames * 4);
    for i in 0..out_frames {
        let pos = (i as f64) * step;
        let idx0 = (pos.floor() as usize).min(stereo.len() - 1);
        let idx1 = (idx0 + 1).min(stereo.len() - 1);
        let frac = (pos - idx0 as f64) as f32;
        let l = stereo[idx0].0 + (stereo[idx1].0 - stereo[idx0].0) * frac;
        let r = stereo[idx0].1 + (stereo[idx1].1 - stereo[idx0].1) * frac;
        out.put_i16_le(f32_to_i16(l));
        out.put_i16_le(f32_to_i16(r));
    }
}

fn is_silent_pcm16(chunk: &[u8]) -> bool {
    let mut i = 0;
    while i + 1 < chunk.len() {
        let s = i16::from_le_bytes([chunk[i], chunk[i + 1]]);
        if s.unsigned_abs() > 2 {
            return false;
        }
        i += 2;
    }
    true
}

/// Continuously captures Windows system loopback audio, auto-recovering across
/// default device switches (headphone plug/unplug, Bluetooth changes).
pub fn run_win_audio_pipeline(
    stop: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    mut on_packet: Box<dyn FnMut(EncodedAudioPacket) + Send>,
) -> Result<()> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit = hr.is_ok();

        let mut seq = 0u32;
        let started = Instant::now();
        let mut pcm_buf = BytesMut::with_capacity(CHUNK_BYTES * 8);
        let mut loopback_opt: Option<WasapiLoopback> = None;
        let mut consecutive_silent_chunks: u32 = 100; // start idle until real sound plays

        while !stop.load(Ordering::Relaxed) {
            if loopback_opt.is_none() {
                match WasapiLoopback::open_default() {
                    Ok(lb) => {
                        loopback_opt = Some(lb);
                        pcm_buf.clear();
                    }
                    Err(e) => {
                        log::debug!("WASAPI loopback unavailable ({e:#}), retrying in 500ms");
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                }
            }

            let lb = loopback_opt.as_ref().unwrap();
            let mut got_packet = false;
            loop {
                let next_frames = match lb.capture_client.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(e) => {
                        log::warn!("WASAPI device lost ({e}), reinitializing default audio endpoint...");
                        loopback_opt = None;
                        std::thread::sleep(Duration::from_millis(300));
                        break;
                    }
                };
                if next_frames == 0 {
                    break;
                }
                got_packet = true;

                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                if let Err(e) = lb.capture_client.GetBuffer(
                    &mut data_ptr,
                    &mut num_frames,
                    &mut flags,
                    None,
                    None,
                ) {
                    log::warn!("WASAPI GetBuffer error ({e}), reinitializing...");
                    loopback_opt = None;
                    std::thread::sleep(Duration::from_millis(300));
                    break;
                }

                let is_silent_flag = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
                let want_send = enabled.load(Ordering::Relaxed);
                if want_send && num_frames > 0 {
                    if is_silent_flag || data_ptr.is_null() {
                        // Only keep feeding zero-PCM during brief pauses (< 600ms) so audio never chops;
                        // once truly idle, stop filling to keep zero idle bandwidth.
                        if consecutive_silent_chunks < 30 {
                            let zero_frames = ((num_frames as u64 * TARGET_SAMPLE_RATE as u64)
                                / (lb.sample_rate as u64).max(1)) as usize;
                            pcm_buf.put_bytes(0, zero_frames * 4);
                        }
                    } else {
                        let bytes_per_sample = match lb.sample_format {
                            SampleFormat::Float32 => 4,
                            SampleFormat::Int16 => 2,
                        };
                        let byte_len = (num_frames as usize) * lb.channels * bytes_per_sample;
                        let slice = std::slice::from_raw_parts(data_ptr, byte_len);
                        convert_and_resample_to_48k_stereo(
                            slice,
                            num_frames as usize,
                            lb.sample_rate,
                            lb.channels,
                            lb.sample_format,
                            &mut pcm_buf,
                        );
                    }
                } else if !want_send {
                    pcm_buf.clear();
                    consecutive_silent_chunks = 100;
                }

                let _ = lb.capture_client.ReleaseBuffer(num_frames);

                while pcm_buf.len() >= CHUNK_BYTES {
                    let chunk = pcm_buf.split_to(CHUNK_BYTES).freeze();
                    if is_silent_pcm16(&chunk) {
                        consecutive_silent_chunks = consecutive_silent_chunks.saturating_add(1);
                        if consecutive_silent_chunks > 30 {
                            continue;
                        }
                    } else {
                        consecutive_silent_chunks = 0;
                    }
                    seq = seq.wrapping_add(1);
                    on_packet(EncodedAudioPacket {
                        seq,
                        codec: AudioCodec::Pcm16Le,
                        sample_rate: TARGET_SAMPLE_RATE,
                        channels: TARGET_CHANNELS,
                        pts_us: started.elapsed().as_micros() as u64,
                        data: chunk,
                    });
                }
            }

            if !got_packet {
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        drop(loopback_opt);
        if should_uninit {
            CoUninitialize();
        }
        Ok(())
    }
}

pub fn run_audio_self_test() -> Result<()> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit = hr.is_ok();
        let res = (|| -> Result<()> {
            let lb = WasapiLoopback::open_default()?;
            log::info!(
                "WASAPI self-test PASSED: opened default render loopback ({}Hz {}ch {:?})",
                lb.sample_rate,
                lb.channels,
                lb.sample_format
            );
            std::thread::sleep(Duration::from_millis(120));
            let _ = lb.capture_client.GetNextPacketSize()?;
            Ok(())
        })();
        if should_uninit {
            CoUninitialize();
        }
        res
    }
}
