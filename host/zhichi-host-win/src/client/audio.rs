use crate::audio::{initialize_shared, SampleFormat};
use anyhow::{Context, Result};
use bytes::Bytes;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use zhichi_proto::AudioCodec;

#[derive(Default)]
struct StereoQueue {
    frames: VecDeque<(i16, i16)>,
    rate: u32,
    phase: u64,
}

impl StereoQueue {
    fn push(&mut self, codec: AudioCodec, sample_rate: u32, channels: u8, data: &Bytes) {
        if codec != AudioCodec::Pcm16Le
            || !(8_000..=192_000).contains(&sample_rate)
            || channels == 0
            || data.is_empty()
        {
            return;
        }
        let stride = channels as usize * 2;
        if data.len() % stride != 0 {
            return;
        }
        if self.rate != sample_rate {
            self.frames.clear();
            self.rate = sample_rate;
            self.phase = 0;
        }
        let limit = sample_rate as usize * 160 / 1000;
        let skip = data.len().saturating_sub(limit * stride);
        let chunks = data[skip..].chunks_exact(stride);
        let overflow = (self.frames.len() + chunks.len()).saturating_sub(limit);
        if overflow > 0 || skip > 0 {
            self.frames.drain(..overflow);
            self.phase = 0;
        }
        for frame in chunks {
            let l = i16::from_le_bytes([frame[0], frame[1]]);
            let r = if channels >= 2 {
                i16::from_le_bytes([frame[2], frame[3]])
            } else {
                l
            };
            self.frames.push_back((l, r));
        }
    }

    fn pull(&mut self, dst_rate: u32, out_frames: usize) -> Option<Vec<(i16, i16)>> {
        if self.frames.is_empty() || self.rate == 0 || dst_rate == 0 {
            return None;
        }
        let step = ((self.rate as u64) << 16) / dst_rate as u64;
        let mut out = Vec::with_capacity(out_frames);
        for _ in 0..out_frames {
            let idx = (self.phase >> 16) as usize;
            if idx >= self.frames.len() {
                break;
            }
            let frac = (self.phase & 0xFFFF) as i32;
            let (l0, r0) = self.frames[idx];
            let (l1, r1) = self.frames.get(idx + 1).copied().unwrap_or((l0, r0));
            let l = l0 as i32 + (((l1 as i32 - l0 as i32) * frac) >> 16);
            let r = r0 as i32 + (((r1 as i32 - r0 as i32) * frac) >> 16);
            out.push((l as i16, r as i16));
            self.phase += step;
        }
        let consumed = (self.phase >> 16) as usize;
        if consumed > 0 {
            let drain = consumed.min(self.frames.len());
            self.frames.drain(..drain);
            self.phase &= 0xFFFF;
        }
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }
}

pub struct ClientAudioPlayer {
    stop: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    queue: Arc<Mutex<StereoQueue>>,
    thread: Option<JoinHandle<()>>,
}

impl ClientAudioPlayer {
    pub fn start(enabled: bool) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let enabled_flag = Arc::new(AtomicBool::new(enabled));
        let queue = Arc::new(Mutex::new(StereoQueue::default()));

        let s = stop.clone();
        let e = enabled_flag.clone();
        let q = queue.clone();
        let thread = thread::Builder::new()
            .name("zhichi-client-audio".into())
            .spawn(move || {
                if let Err(err) = unsafe { run_render_loop(&s, &e, &q) } {
                    log::warn!("Client WASAPI playback stopped: {err:#}");
                }
            })
            .ok();

        Self {
            stop,
            enabled: enabled_flag,
            queue,
            thread,
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
        if !enabled {
            self.queue.lock().unwrap().frames.clear();
        }
    }

    pub fn push(&self, codec: AudioCodec, sample_rate: u32, channels: u8, data: &Bytes) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        self.queue
            .lock()
            .unwrap()
            .push(codec, sample_rate, channels, data);
    }
}

impl Drop for ClientAudioPlayer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

unsafe fn run_render_loop(
    stop: &AtomicBool,
    enabled: &AtomicBool,
    queue: &Mutex<StereoQueue>,
) -> Result<()> {
    CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    let _com = ComGuard;

    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .context("CoCreateInstance MMDeviceEnumerator")?;
    let device = enumerator
        .GetDefaultAudioEndpoint(eRender, eConsole)
        .context("GetDefaultAudioEndpoint")?;
    let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let (dst_rate, dst_channels, dst_fmt) = initialize_shared(&audio_client, 0, 800_000)?;
    let buffer_frames = audio_client.GetBufferSize()? as usize;
    let render: IAudioRenderClient = audio_client.GetService()?;
    audio_client.Start()?;

    while !stop.load(Ordering::Acquire) {
        let padding = audio_client.GetCurrentPadding()? as usize;
        let available = buffer_frames.saturating_sub(padding);
        if available < 128 {
            thread::sleep(Duration::from_millis(4));
            continue;
        }
        let frames_to_write = available.min((dst_rate as usize / 50).max(256));
        let samples = if enabled.load(Ordering::Relaxed) {
            queue.lock().unwrap().pull(dst_rate, frames_to_write)
        } else {
            None
        };

        let ptr = render.GetBuffer(frames_to_write as u32)?;
        if let Some(samples) = samples {
            match dst_fmt {
                SampleFormat::Float32 => {
                    let out = std::slice::from_raw_parts_mut(
                        ptr as *mut f32,
                        frames_to_write * dst_channels,
                    );
                    out.fill(0.0);
                    for (i, (l, r)) in samples.iter().enumerate() {
                        let base = i * dst_channels;
                        out[base] = *l as f32 / 32768.0;
                        if dst_channels >= 2 {
                            out[base + 1] = *r as f32 / 32768.0;
                        }
                    }
                }
                SampleFormat::Int16 => {
                    let out = std::slice::from_raw_parts_mut(
                        ptr as *mut i16,
                        frames_to_write * dst_channels,
                    );
                    out.fill(0);
                    for (i, (l, r)) in samples.iter().enumerate() {
                        let base = i * dst_channels;
                        out[base] = *l;
                        if dst_channels >= 2 {
                            out[base + 1] = *r;
                        }
                    }
                }
            }
            render.ReleaseBuffer(frames_to_write as u32, 0)?;
        } else {
            render.ReleaseBuffer(frames_to_write as u32, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        }
        thread::sleep(Duration::from_millis(5));
    }

    let _ = audio_client.Stop();
    Ok(())
}
