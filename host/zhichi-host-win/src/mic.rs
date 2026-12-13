use crate::audio::{initialize_shared, SampleFormat};
use anyhow::{ensure, Result};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, EDataFlow, ERole, IAudioClient,
    IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    StructuredStorage::{PropVariantClear, PropVariantToString},
    CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use zhichi_host_core::MicAudioPacket;
use zhichi_proto::AudioCodec;

#[derive(Default)]
pub struct WinMicController {
    worker: Mutex<Option<Worker>>,
}

#[derive(Default)]
struct Stream {
    stop: AtomicBool,
    pcm: Mutex<PcmQueue>,
    packets: AtomicU64,
    peak: AtomicU32,
}

struct Worker {
    stream: Arc<Stream>,
    thread: JoinHandle<()>,
}

impl WinMicController {
    pub fn set_enabled(&self, enabled: bool) -> (bool, u8) {
        let mut slot = self.worker.lock().unwrap();
        if enabled && slot.as_ref().is_some_and(|w| !w.thread.is_finished()) {
            return (true, 0);
        }
        if let Some(worker) = slot.take() {
            worker.stream.stop.store(true, Ordering::Release);
            let _ = worker.thread.join();
        }
        if !enabled {
            return (false, 0);
        }

        // All WASAPI and policy objects live and die on the same COM thread.
        let stream = Arc::new(Stream::default());
        let input = stream.clone();
        let (ready, status) = mpsc::sync_channel(1);
        let handle = thread::Builder::new()
            .name("zhichi-mic".into())
            .spawn(move || {
                if let Err(e) = unsafe { render(&input, ready) } {
                    log::warn!("Remote microphone stopped: {e:#}");
                }
            });
        let Ok(thread) = handle else {
            return (false, 2);
        };
        let code = status.recv().unwrap_or(2);
        if code != 0 {
            let _ = thread.join();
            return (false, code);
        }
        *slot = Some(Worker { stream, thread });
        (true, 0)
    }

    pub fn push(&self, packet: MicAudioPacket) {
        if let Some(worker) = self.worker.lock().unwrap().as_ref() {
            let mut max_abs: u32 = 0;
            for chunk in packet.data.chunks_exact(2) {
                let s = i16::from_le_bytes([chunk[0], chunk[1]]).unsigned_abs() as u32;
                if s > max_abs {
                    max_abs = s;
                }
            }
            worker.stream.packets.fetch_add(1, Ordering::Relaxed);
            worker.stream.peak.fetch_max(max_abs, Ordering::Relaxed);
            worker.stream.pcm.lock().unwrap().push(packet);
        }
    }
}

impl Drop for WinMicController {
    fn drop(&mut self) {
        self.set_enabled(false);
    }
}

fn priority(flow: EDataFlow, name: &str) -> u8 {
    let name = name.to_ascii_lowercase();
    let vb = name.contains("vb-audio");
    let cable = name.contains("vb-audio virtual cable");
    let generic = name.contains("virtual audio cable");
    if flow == eRender {
        let multichannel = name.contains("16 ch");
        if cable && !multichannel {
            return 2;
        }
        u8::from(name.contains("cable input") || (vb && !multichannel) || generic)
    } else {
        let output = name.contains("cable output");
        if output && cable {
            return 2;
        }
        u8::from(output || vb || generic)
    }
}

unsafe fn friendly_name(device: &IMMDevice) -> Result<String> {
    const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };
    let store = device.OpenPropertyStore(STGM_READ)?;
    let mut value = store.GetValue(&FRIENDLY_NAME)?;
    let mut name = [0u16; 1024];
    let result = PropVariantToString(&value, &mut name);
    PropVariantClear(&mut value)?;
    result?;
    let n = name.iter().position(|&ch| ch == 0).unwrap_or(name.len());
    Ok(String::from_utf16_lossy(&name[..n]))
}

unsafe fn find_cable(devices: &IMMDeviceEnumerator, flow: EDataFlow) -> Result<Option<IMMDevice>> {
    let active = devices.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
    let mut fallback = None;
    for index in 0..active.GetCount()? {
        let Ok(device) = active.Item(index) else {
            continue;
        };
        let Ok(name) = friendly_name(&device) else {
            continue;
        };
        match priority(flow, &name) {
            2 => return Ok(Some(device)),
            1 if fallback.is_none() => fallback = Some(device),
            _ => {}
        }
    }
    Ok(fallback)
}

unsafe fn device_id(device: &IMMDevice) -> Result<Vec<u16>> {
    let id = device.GetId()?;
    ensure!(!id.is_null(), "empty endpoint ID");
    let mut copy = id.as_wide().to_vec();
    CoTaskMemFree(Some(id.0.cast()));
    copy.push(0);
    Ok(copy)
}

const POLICY_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

#[repr(transparent)]
#[derive(Clone)]
struct IPolicyConfig(IUnknown);

#[repr(C)]
struct PolicyVtable {
    unknown: IUnknown_Vtbl,
    // Slots 3..12 are GetMixFormat through SetPropertyValue (including ResetDeviceFormat).
    unused: [usize; 10],
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT, // 13
}

unsafe impl Interface for IPolicyConfig {
    type Vtable = PolicyVtable;
    const IID: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
}

struct CaptureDefaults {
    policy: IPolicyConfig,
    saved: Vec<(ERole, Vec<u16>)>,
}

impl CaptureDefaults {
    unsafe fn set(&self, id: &[u16], role: ERole) -> windows::core::Result<()> {
        (self.policy.vtable().set_default_endpoint)(self.policy.as_raw(), PCWSTR(id.as_ptr()), role)
            .ok()
    }

    unsafe fn switch(devices: &IMMDeviceEnumerator, capture: &IMMDevice) -> Result<Self> {
        let cable = device_id(capture)?;
        let mut guard = Self {
            policy: CoCreateInstance(&POLICY_CLIENT, None, CLSCTX_ALL)?,
            saved: Vec::new(),
        };
        // Snapshot every role before changing any: Windows can link console and multimedia.
        let roles = [eConsole, eMultimedia, eCommunications];
        for role in roles {
            if let Ok(default_dev) = devices.GetDefaultAudioEndpoint(eCapture, role) {
                if let Ok(original) = device_id(&default_dev) {
                    if original != cable {
                        guard.saved.push((role, original));
                    }
                }
            }
        }
        for role in roles {
            guard.set(&cable, role)?;
        }
        Ok(guard)
    }
}

impl Drop for CaptureDefaults {
    fn drop(&mut self) {
        for (role, id) in &self.saved {
            if let Err(e) = unsafe { self.set(id, *role) } {
                log::warn!("Failed restoring capture role {role:?}: {e}");
            }
        }
    }
}

// Source-rate mono queue. Keep the fractional position across packets and WASAPI periods.
#[derive(Default)]
struct PcmQueue {
    samples: VecDeque<i16>,
    rate: u32,
    phase: u64,
}

impl PcmQueue {
    fn push(&mut self, packet: MicAudioPacket) {
        let stride = packet.channels as usize * 2;
        let rate = packet.sample_rate;
        if packet.codec != AudioCodec::Pcm16Le
            || stride == 0
            || !(8_000..=384_000).contains(&rate)
            || packet.data.is_empty()
            || packet.data.len() % stride != 0
        {
            return;
        }
        if rate != self.rate {
            self.samples.clear();
            self.rate = rate;
            self.phase = 0;
        }
        let limit = rate as usize * 160 / 1000;
        let skip = packet.data.len().saturating_sub(limit * stride);
        let frames = packet.data[skip..].chunks_exact(stride);
        let drop_count = (self.samples.len() + frames.len()).saturating_sub(limit);
        if drop_count > 0 || skip > 0 {
            self.samples.drain(..drop_count);
            self.phase = 0;
        }
        self.samples
            .extend(frames.map(|f| i16::from_le_bytes([f[0], f[1]])));
    }

    fn read(&mut self, rate: u32, out: &mut [f32]) -> usize {
        let denom = u64::from(rate);
        for (i, sample) in out.iter_mut().enumerate() {
            let Some(&a) = self.samples.front() else {
                return i;
            };
            let b = self.samples.get(1).copied().unwrap_or(a);
            let fraction = self.phase as f32 / rate as f32;
            *sample = (a as f32 + (b as f32 - a as f32) * fraction) / 32768.0;
            self.phase += self.rate as u64;
            let advance = (self.phase / denom) as usize;
            self.phase %= denom;
            self.samples.drain(..advance.min(self.samples.len()));
        }
        out.len()
    }
}

fn interleave(samples: &[f32], channels: usize, format: SampleFormat, output: &mut [u8]) {
    let width = match format {
        SampleFormat::Int16 => 2,
        SampleFormat::Float32 => 4,
    };
    output.fill(0);
    for (&sample, frame) in samples
        .iter()
        .zip(output.chunks_exact_mut(channels * width))
    {
        for channel in frame.chunks_exact_mut(width).take(2) {
            match format {
                SampleFormat::Int16 => {
                    let clamped = (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                    channel.copy_from_slice(&clamped.to_le_bytes());
                }
                SampleFormat::Float32 => channel.copy_from_slice(&sample.to_le_bytes()),
            }
        }
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

unsafe fn render(stream: &Stream, ready: mpsc::SyncSender<u8>) -> Result<()> {
    CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    let _com = Apartment;
    let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let Some(render) = find_cable(&devices, eRender)? else {
        ready.send(1)?;
        return Ok(());
    };
    let render_name = friendly_name(&render).unwrap_or_else(|_| "<unknown>".into());
    let client: IAudioClient = render.Activate(CLSCTX_ALL, None)?;
    let (rate, channels, format) = initialize_shared(&client, 0, 600_000)?;
    let stride = channels
        * match format {
            SampleFormat::Float32 => 4,
            SampleFormat::Int16 => 2,
        };
    let frames = client.GetBufferSize()?;
    ensure!(frames > 0, "empty WASAPI render buffer");
    let mut samples = vec![0.0; frames as usize];
    let output: IAudioRenderClient = client.GetService()?;
    let capture_dev = find_cable(&devices, eCapture)?;
    let capture_name = capture_dev
        .as_ref()
        .and_then(|d| friendly_name(d).ok())
        .unwrap_or_else(|| "<none>".into());
    let _defaults = capture_dev.and_then(|capture| {
        match CaptureDefaults::switch(&devices, &capture) {
            Ok(guard) => Some(guard),
            Err(e) => {
                log::warn!("Failed switching default capture device to virtual cable: {e:#}");
                None
            }
        }
    });

    client.Start()?;
    log::info!(
        "Remote microphone ENABLED: render='{render_name}' ({rate}Hz {channels}ch {format:?}, buf={frames}), capture='{capture_name}'"
    );
    ready.send(0)?;
    let mut last_log = Instant::now();
    let mut last_pkts: u64 = 0;
    while !stream.stop.load(Ordering::Acquire) {
        let padding = client.GetCurrentPadding()?;
        let available = frames.saturating_sub(padding);
        if available > 0 {
            let count = stream
                .pcm
                .lock()
                .unwrap()
                .read(rate, &mut samples[..available as usize]);
            if count > 0 {
                let buf = output.GetBuffer(count as u32)?;
                ensure!(!buf.is_null(), "empty WASAPI render pointer");
                let bytes = std::slice::from_raw_parts_mut(buf, count * stride);
                interleave(&samples[..count], channels, format, bytes);
                output.ReleaseBuffer(count as u32, 0)?;
            }
            // Leave room for the next 20 ms packet instead of filling the whole ring with silence.
            let silence = (frames / 2).saturating_sub(padding + count as u32);
            if silence > 0 {
                output.GetBuffer(silence)?;
                output.ReleaseBuffer(silence, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            }
        }
        if last_log.elapsed() >= Duration::from_secs(3) {
            let pkts = stream.packets.load(Ordering::Relaxed);
            let peak = stream.peak.swap(0, Ordering::Relaxed);
            if pkts != last_pkts {
                log::info!("Remote microphone rx: +{} pkts (total={pkts}, peak={peak})", pkts - last_pkts);
                last_pkts = pkts;
            }
            last_log = Instant::now();
        }
        thread::sleep(Duration::from_millis(5));
    }
    client.Stop()?;
    log::info!("Remote microphone DISABLED (total rx pkts={})", stream.packets.load(Ordering::Relaxed));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(samples: &[i16]) -> MicAudioPacket {
        MicAudioPacket {
            codec: AudioCodec::Pcm16Le,
            sample_rate: 48_000,
            channels: 1,
            data: samples
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<_>>()
                .into(),
        }
    }

    #[test]
    fn localized_cable_names_and_priority() {
        for name in ["扬声器", "Speakers", "CABLE Input"] {
            assert_eq!(
                priority(eRender, &format!("{name} (VB-Audio Virtual Cable)")),
                2
            );
        }
        assert_eq!(
            priority(eRender, "CABLE In 16 Ch (VB-Audio Virtual Cable)"),
            0
        );
        assert_eq!(priority(eRender, "扬声器 (Realtek)"), 0);
        assert_eq!(priority(eRender, "CABLE Input"), 1);
        assert_eq!(priority(eRender, "Line 1 (Virtual Audio Cable)"), 1);
        assert_eq!(
            priority(eCapture, "CABLE Output (VB-Audio Virtual Cable)"),
            2
        );
        assert_eq!(priority(eCapture, "Cable Output"), 1);
        assert_eq!(priority(eCapture, "Microphone (VB-Audio)"), 1);
        assert_eq!(priority(eCapture, "Microphone (USB)"), 0);
    }

    #[test]
    fn interpolate_and_upmix() {
        let mut pcm = PcmQueue::default();
        pcm.push(packet(&[0, 16384, -16384]));
        let mut samples = [0.0; 5];
        assert_eq!(pcm.read(96_000, &mut samples[..3]), 3);
        assert_eq!(pcm.read(96_000, &mut samples[3..]), 2);
        assert_eq!(samples, [0.0, 0.25, 0.5, 0.0, -0.5]);
        let mut bytes = [0xff; 12];
        interleave(&samples[4..], 3, SampleFormat::Float32, &mut bytes);
        assert_eq!(&bytes[..4], &(-0.5f32).to_le_bytes());
        assert_eq!(&bytes[4..8], &bytes[..4]);
        assert_eq!(&bytes[8..], &[0; 4]);
        interleave(&samples[1..3], 3, SampleFormat::Int16, &mut bytes);
        assert_eq!(bytes, [0, 32, 0, 32, 0, 0, 0, 64, 0, 64, 0, 0]);
    }

    #[test]
    fn downsample_and_bound_latency() {
        let mut pcm = PcmQueue::default();
        pcm.push(packet(&[100; 960]));
        let mut samples = [0.0; 960];
        assert_eq!(pcm.read(44_100, &mut samples), 882);
        assert_eq!(pcm.read(44_100, &mut samples), 0);
        for n in 0..10 {
            pcm.push(packet(&[n; 960]));
        }
        assert_eq!(pcm.samples.len(), 7680);
        assert_eq!(pcm.samples.front(), Some(&2));
        assert_eq!(pcm.samples.back(), Some(&9));
        assert_eq!(pcm.read(48_000, &mut samples), 960);
        let mut bytes = [0; 1920];
        interleave(&samples, 1, SampleFormat::Int16, &mut bytes);
        assert_eq!(bytes.as_slice(), packet(&[2; 960]).data.as_ref());
    }
}
