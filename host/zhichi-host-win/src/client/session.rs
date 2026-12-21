use crate::client::audio::ClientAudioPlayer;
use crate::client::video::D3D11VideoPlayer;
use crate::client::ClientConnectConfig;
use crate::sysinfo::{clipboard_sequence_number, read_clipboard_text, write_clipboard_text};
use anyhow::{bail, Context, Result};
use bytes::Bytes;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use windows::Win32::Foundation::HWND;
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_FULL, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use zhichi_proto::{
    clipboard_hash, compute_auth_hmac, read_control_message, write_control_message, ControlMessage,
    HostOs, VideoCodec, VideoControlAction, VIDEO_FLAG_KEYFRAME,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionPhase {
    Connecting,
    Connected,
    Failed(String),
    Disconnected,
}

pub struct SessionStatus {
    pub phase: ConnectionPhase,
    pub host_os: HostOs,
    pub remote_w: u16,
    pub remote_h: u16,
    pub video_w: u32,
    pub video_h: u32,
    pub fps: u32,
    pub rtt_ms: u32,
    pub first_frame: bool,
}

impl Default for SessionStatus {
    fn default() -> Self {
        Self {
            phase: ConnectionPhase::Connecting,
            host_os: HostOs::MacOs,
            remote_w: 1920,
            remote_h: 1080,
            video_w: 1920,
            video_h: 1080,
            fps: 0,
            rtt_ms: 0,
            first_frame: false,
        }
    }
}

struct PendingVideo {
    stop: bool,
    resize: Option<(u32, u32)>,
    waiting_keyframe: bool,
    frames: VecDeque<(Bytes, u64, bool)>,
}

struct VideoQueue {
    state: Mutex<PendingVideo>,
    cv: Condvar,
}

impl VideoQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(PendingVideo {
                stop: false,
                resize: None,
                waiting_keyframe: false,
                frames: VecDeque::with_capacity(16),
            }),
            cv: Condvar::new(),
        }
    }

    /// Returns true if the caller should request a fresh IDR keyframe due to severe backlog.
    /// Never removes an individual P-frame from the middle of the H.264 stream (which corrupts
    /// reference frames and causes severe visual artifacts).
    fn push_frame(&self, data: Bytes, pts_us: u64, keyframe: bool) -> bool {
        let mut guard = self.state.lock().unwrap();
        if keyframe {
            guard.waiting_keyframe = false;
            if guard.frames.len() >= 2 {
                // Safe catch-up: jump directly to the new IDR keyframe with zero corruption.
                guard.frames.clear();
            }
            guard.frames.push_back((data, pts_us, true));
            self.cv.notify_one();
            return false;
        }

        if guard.waiting_keyframe {
            return false;
        }

        if guard.frames.len() >= 32 {
            guard.frames.clear();
            guard.waiting_keyframe = true;
            return true;
        }

        guard.frames.push_back((data, pts_us, false));
        self.cv.notify_one();
        false
    }

    fn request_resize(&self, w: u32, h: u32) {
        let mut guard = self.state.lock().unwrap();
        guard.resize = Some((w, h));
        self.cv.notify_one();
    }

    fn stop(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.stop = true;
        self.cv.notify_all();
    }
}

pub struct ClientSessionHandle {
    status: Arc<Mutex<SessionStatus>>,
    stop: Arc<AtomicBool>,
    tx: Mutex<Option<mpsc::Sender<ControlMessage>>>,
    video_queue: Arc<VideoQueue>,
    audio: Arc<ClientAudioPlayer>,
    net_thread: Option<JoinHandle<()>>,
    video_thread: Option<JoinHandle<()>>,
}

impl ClientSessionHandle {
    pub fn start(cfg: ClientConnectConfig, hwnd: HWND, win_w: u32, win_h: u32) -> Self {
        let status = Arc::new(Mutex::new(SessionStatus::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let video_queue = Arc::new(VideoQueue::new());
        let audio = Arc::new(ClientAudioPlayer::start(cfg.audio_enabled));

        let (tx_ctrl, rx_ctrl) = mpsc::channel::<ControlMessage>(512);
        let tx_holder = Mutex::new(Some(tx_ctrl.clone()));

        let hwnd_raw = hwnd.0 as isize;
        let vq = video_queue.clone();
        let st_v = status.clone();
        let video_thread = thread::Builder::new()
            .name("zhichi-client-video".into())
            .spawn(move || {
                if let Err(e) = unsafe {
                    run_video_render_thread(HWND(hwnd_raw as *mut _), win_w, win_h, vq, st_v)
                } {
                    log::warn!("Client video renderer stopped: {e:#}");
                }
            })
            .ok();

        let st_n = status.clone();
        let stop_n = stop.clone();
        let vq_n = video_queue.clone();
        let aud_n = audio.clone();
        let net_thread = thread::Builder::new()
            .name("zhichi-client-net".into())
            .spawn(move || {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => {
                        let res = rt.block_on(run_network_loop(
                            cfg,
                            rx_ctrl,
                            tx_ctrl,
                            st_n.clone(),
                            stop_n.clone(),
                            vq_n,
                            aud_n,
                        ));
                        if let Err(e) = res {
                            if !stop_n.load(Ordering::Relaxed) {
                                log::warn!("Client session error: {e:#}");
                                st_n.lock().unwrap().phase =
                                    ConnectionPhase::Failed(format!("{e:#}"));
                            }
                        } else if !stop_n.load(Ordering::Relaxed) {
                            st_n.lock().unwrap().phase = ConnectionPhase::Disconnected;
                        }
                    }
                    Err(e) => {
                        st_n.lock().unwrap().phase =
                            ConnectionPhase::Failed(format!("runtime error: {e}"));
                    }
                }
            })
            .ok();

        Self {
            status,
            stop,
            tx: tx_holder,
            video_queue,
            audio,
            net_thread,
            video_thread,
        }
    }

    pub fn snapshot(&self) -> SessionStatus {
        let g = self.status.lock().unwrap();
        SessionStatus {
            phase: g.phase.clone(),
            host_os: g.host_os,
            remote_w: g.remote_w,
            remote_h: g.remote_h,
            video_w: g.video_w,
            video_h: g.video_h,
            fps: g.fps,
            rtt_ms: g.rtt_ms,
            first_frame: g.first_frame,
        }
    }

    pub fn send(&self, msg: ControlMessage) {
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.try_send(msg);
        }
    }

    pub fn set_audio_enabled(&self, enabled: bool) {
        self.audio.set_enabled(enabled);
        self.send(ControlMessage::AudioControl { enabled });
    }

    pub fn request_keyframe(&self, fps: u8, bitrate_kbps: u32) {
        self.send(ControlMessage::VideoControl {
            action: VideoControlAction::RequestKeyFrame,
            codec: VideoCodec::H264,
            fps,
            bitrate_kbps,
        });
    }

    pub fn notify_resize(&self, w: u32, h: u32) {
        self.video_queue.request_resize(w, h);
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        *self.tx.lock().unwrap() = None;
        self.video_queue.stop();
        if let Some(t) = self.net_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.video_thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for ClientSessionHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

unsafe fn run_video_render_thread(
    hwnd: HWND,
    init_win_w: u32,
    init_win_h: u32,
    queue: Arc<VideoQueue>,
    status: Arc<Mutex<SessionStatus>>,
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

    MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    struct MfGuard;
    impl Drop for MfGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = MFShutdown();
            }
        }
    }
    let _mf = MfGuard;

    let mut player = D3D11VideoPlayer::new(hwnd, 1920, 1080, init_win_w, init_win_h)?;
    let mut fps_frames = 0u32;
    let mut fps_tick = Instant::now();
    let mut stat_tick = Instant::now();
    let mut stat_frames = 0u32;
    let mut stat_bytes = 0usize;
    let mut stat_decode_us = 0u64;
    let mut stat_max_decode_us = 0u64;
    let mut stat_max_q = 0usize;

    loop {
        let (resize, frame, q_len, remaining_after_pop) = {
            let mut guard = queue.state.lock().unwrap();
            while !guard.stop && guard.resize.is_none() && guard.frames.is_empty() {
                guard = queue.cv.wait(guard).unwrap();
            }
            if guard.stop {
                break;
            }
            let r = guard.resize.take();
            let q = guard.frames.len();
            let f = guard.frames.pop_front();
            let rem = guard.frames.len();
            (r, f, q, rem)
        };
        stat_max_q = stat_max_q.max(q_len);

        if let Some((w, h)) = resize {
            player.resize(w, h);
        }

        if let Some((data, pts_us, is_kf)) = frame {
            let frame_len = data.len();
            let should_present = remaining_after_pop == 0;
            let t0 = Instant::now();
            match player.decode_and_present(&data, pts_us, is_kf, should_present) {
                Ok(presented) => {
                    let dec_us = t0.elapsed().as_micros() as u64;
                    stat_frames += 1;
                    stat_bytes += frame_len;
                    stat_decode_us += dec_us;
                    stat_max_decode_us = stat_max_decode_us.max(dec_us);

                    let (vw, vh) = player.current_video_size();
                    if presented {
                        fps_frames += 1;
                    }
                    let elapsed = fps_tick.elapsed();
                    let mut st = status.lock().unwrap();
                    if presented {
                        st.first_frame = true;
                    }
                    if vw >= 2 && vh >= 2 {
                        st.video_w = vw;
                        st.video_h = vh;
                        st.remote_w = vw as u16;
                        st.remote_h = vh as u16;
                    }
                    if elapsed >= Duration::from_secs(1) {
                        st.fps = ((fps_frames as f64) / elapsed.as_secs_f64()).round() as u32;
                        fps_frames = 0;
                        fps_tick = Instant::now();
                    }
                    if stat_tick.elapsed() >= Duration::from_secs(3) && stat_frames > 0 {
                        let avg_ms = (stat_decode_us as f64 / stat_frames as f64) / 1000.0;
                        let max_ms = stat_max_decode_us as f64 / 1000.0;
                        let avg_kb = (stat_bytes as f64 / stat_frames as f64) / 1024.0;
                        log::info!(
                            "Client video telemetry: {}x{} fps={} rtt={}ms decode_avg={:.1}ms decode_max={:.1}ms frame_avg={:.1}KB q_max={} zc={} cpu={} sc={} in={} out={} pts_lag={}ms",
                            vw, vh, st.fps, st.rtt_ms, avg_ms, max_ms, avg_kb, stat_max_q,
                            player.zero_copy_frames, player.cpu_upload_frames, player.stream_changes,
                            player.frames_in, player.frames_out, player.last_pts_lag_ms
                        );
                        stat_tick = Instant::now();
                        stat_frames = 0;
                        stat_bytes = 0;
                        stat_decode_us = 0;
                        stat_max_decode_us = 0;
                        stat_max_q = 0;
                    }
                }
                Err(e) => {
                    log::warn!("Client video frame decode error (rebuilding decoder): {e:#}");
                    let (vw, vh) = player.current_video_size();
                    if let Ok(rebuilt) =
                        D3D11VideoPlayer::new(hwnd, vw.max(640), vh.max(480), init_win_w, init_win_h)
                    {
                        player = rebuilt;
                    }
                }
            }
        }
    }

    Ok(())
}

async fn run_network_loop(
    cfg: ClientConnectConfig,
    mut rx_ctrl: mpsc::Receiver<ControlMessage>,
    tx_ctrl: mpsc::Sender<ControlMessage>,
    status: Arc<Mutex<SessionStatus>>,
    stop: Arc<AtomicBool>,
    video_queue: Arc<VideoQueue>,
    audio: Arc<ClientAudioPlayer>,
) -> Result<()> {
    let addr = format!("{}:{}", cfg.host.trim(), cfg.port);
    let stream = tokio::time::timeout(Duration::from_secs(8), TcpStream::connect(&addr))
        .await
        .context("连接超时")?
        .with_context(|| format!("无法连接到 {addr}"))?;
    let _ = stream.set_nodelay(true);
    {
        let sock_ref = socket2::SockRef::from(&stream);
        let _ = sock_ref.set_recv_buffer_size(512 * 1024);
        let _ = sock_ref.set_send_buffer_size(128 * 1024);
    }

    let (mut reader, mut writer) = stream.into_split();

    let Some(ControlMessage::AuthChallenge {
        nonce,
        host_os,
        width,
        height,
        ..
    }) = tokio::time::timeout(Duration::from_secs(6), read_control_message(&mut reader))
        .await
        .context("等待握手超时")??
    else {
        bail!("未收到有效的握手挑战");
    };

    let hmac = compute_auth_hmac(&cfg.secret, &nonce);
    write_control_message(
        &mut writer,
        &ControlMessage::AuthResponse {
            hmac,
            client_udp_port: 0,
            prefer_codec: VideoCodec::H264,
            target_fps: cfg.fps.clamp(15, 120),
            bitrate_kbps: cfg.bitrate_kbps.clamp(1_000, 100_000),
            display: None,
            display_primary: false,
            window_mode: false,
        },
    )
    .await?;

    let Some(ControlMessage::AuthResult {
        ok,
        width: res_w,
        height: res_h,
        ..
    }) = tokio::time::timeout(Duration::from_secs(8), read_control_message(&mut reader))
        .await
        .context("认证响应超时")??
    else {
        bail!("未收到认证结果");
    };

    if !ok {
        bail!("连接口令错误");
    }

    let remote_w = if res_w >= 2 { res_w } else { width.max(640) };
    let remote_h = if res_h >= 2 { res_h } else { height.max(480) };
    {
        let mut st = status.lock().unwrap();
        st.phase = ConnectionPhase::Connected;
        st.host_os = host_os;
        st.remote_w = remote_w;
        st.remote_h = remote_h;
        st.video_w = remote_w as u32;
        st.video_h = remote_h as u32;
    }

    write_control_message(
        &mut writer,
        &ControlMessage::VideoControl {
            action: VideoControlAction::SetTransportTcp,
            codec: VideoCodec::H264,
            fps: cfg.fps.clamp(15, 120),
            bitrate_kbps: cfg.bitrate_kbps.clamp(1_000, 100_000),
        },
    )
    .await?;
    write_control_message(
        &mut writer,
        &ControlMessage::AudioControl {
            enabled: cfg.audio_enabled,
        },
    )
    .await?;

    let last_clip_hash: Arc<Mutex<Option<[u8; 32]>>> = Arc::new(Mutex::new(
        read_clipboard_text().map(|t| clipboard_hash(t.as_bytes())),
    ));
    let last_clip_seq = Arc::new(AtomicU32::new(clipboard_sequence_number()));
    let ping_epoch = Instant::now();
    let ping_counter = Arc::new(AtomicU64::new(0));

    // Periodic Ping + local clipboard text sync task
    let bg_stop = stop.clone();
    let bg_tx = tx_ctrl.clone();
    let bg_hash = last_clip_hash.clone();
    let bg_seq = last_clip_seq.clone();
    let bg_ping = ping_counter.clone();
    let bg_task = tokio::spawn(async move {
        let mut tick: u32 = 0;
        while !bg_stop.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(300)).await;
            tick = tick.wrapping_add(1);
            if tick % 7 == 0 {
                let ts = ping_epoch.elapsed().as_micros() as u64;
                bg_ping.store(ts, Ordering::Relaxed);
                let _ = bg_tx.try_send(ControlMessage::Ping { client_ts_us: ts });
            }
            let seq = clipboard_sequence_number();
            if seq != 0 && seq != bg_seq.load(Ordering::Relaxed) {
                bg_seq.store(seq, Ordering::Relaxed);
                if let Some(text) = read_clipboard_text()
                    .filter(|s| !s.is_empty() && s.len() <= 256 * 1024)
                {
                    let h = clipboard_hash(text.as_bytes());
                    let mut guard = bg_hash.lock().unwrap();
                    if *guard != Some(h) {
                        *guard = Some(h);
                        let _ = bg_tx.try_send(ControlMessage::ClipboardText(text));
                    }
                }
            }
        }
    });

    // Dedicated writer task
    let writer_stop = stop.clone();
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = rx_ctrl.recv().await {
            if writer_stop.load(Ordering::Relaxed) {
                break;
            }
            if write_control_message(&mut writer, &msg).await.is_err() {
                break;
            }
        }
    });

    // Main reader loop
    let read_res: Result<()> = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        match tokio::time::timeout(Duration::from_secs(12), read_control_message(&mut reader)).await
        {
            Ok(Ok(Some(msg))) => match msg {
                ControlMessage::VideoFrameTcp {
                    flags,
                    pts_us,
                    data,
                    ..
                } => {
                    let is_kf = (flags & VIDEO_FLAG_KEYFRAME) != 0;
                    if video_queue.push_frame(data, pts_us, is_kf) {
                        let _ = tx_ctrl.try_send(ControlMessage::VideoControl {
                            action: VideoControlAction::RequestKeyFrame,
                            codec: VideoCodec::H264,
                            fps: cfg.fps.clamp(15, 120),
                            bitrate_kbps: cfg.bitrate_kbps.clamp(1_000, 100_000),
                        });
                    }
                }
                ControlMessage::AudioFrame {
                    codec,
                    sample_rate,
                    channels,
                    data,
                    ..
                } => {
                    audio.push(codec, sample_rate, channels, &data);
                }
                ControlMessage::Pong { client_ts_us, .. } => {
                    let now_us = ping_epoch.elapsed().as_micros() as u64;
                    if now_us >= client_ts_us {
                        let rtt = ((now_us - client_ts_us) / 1000) as u32;
                        status.lock().unwrap().rtt_ms = rtt;
                    }
                }
                ControlMessage::ClipboardText(text) => {
                    if !text.is_empty() && text.len() <= 256 * 1024 {
                        let h = clipboard_hash(text.as_bytes());
                        *last_clip_hash.lock().unwrap() = Some(h);
                        write_clipboard_text(&text);
                        last_clip_seq.store(clipboard_sequence_number(), Ordering::Relaxed);
                    }
                }
                _ => {}
            },
            Ok(Ok(None)) => break Ok(()),
            Ok(Err(e)) => break Err(e),
            Err(_) => {
                // Keep-alive check: request keyframe if stream went quiet
                let _ = tx_ctrl.try_send(ControlMessage::Ping {
                    client_ts_us: ping_epoch.elapsed().as_micros() as u64,
                });
            }
        }
    };

    stop.store(true, Ordering::Release);
    bg_task.abort();
    writer_task.abort();
    read_res
}
