#![windows_subsystem = "windows"]

mod audio;
mod caret;
mod gui;
mod hid;
mod input;
mod privacy;
mod sysinfo;
mod video;

use anyhow::Result;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use zhichi_host_core::{
    run_server_with_state, CaretRect, CursorSnapshot, EncodedAudioPacket, EncodedVideoPacket,
    HostConfig, HostPlatform, HostRuntimeState, VideoStreamConfig,
};
use zhichi_proto::{HostOs, MouseButtonKind, TouchPhase, VideoCodec};

use crate::input::WinInputEngine;
use crate::privacy::PrivacyController;

struct WindowsPlatform {
    input: WinInputEngine,
    privacy: Arc<PrivacyController>,
}

impl WindowsPlatform {
    fn new(privacy: Arc<PrivacyController>) -> Self {
        Self {
            input: WinInputEngine::new(),
            privacy,
        }
    }
}

impl HostPlatform for WindowsPlatform {
    fn host_os(&self) -> HostOs {
        HostOs::Windows
    }

    fn display_size(&self) -> (u16, u16) {
        video::primary_display_size()
    }

    fn run_video_pipeline(
        &self,
        initial: VideoStreamConfig,
        stop: Arc<AtomicBool>,
        force_keyframe: Arc<AtomicBool>,
        target_fps: Arc<AtomicU8>,
        target_bitrate_kbps: Arc<AtomicU32>,
        on_packet: Box<dyn FnMut(EncodedVideoPacket) + Send>,
    ) -> Result<()> {
        video::run_win_video_pipeline(
            initial,
            stop,
            force_keyframe,
            target_fps,
            target_bitrate_kbps,
            on_packet,
        )
    }

    fn run_audio_pipeline(
        &self,
        stop: Arc<AtomicBool>,
        enabled: Arc<AtomicBool>,
        on_packet: Box<dyn FnMut(EncodedAudioPacket) + Send>,
    ) -> Result<()> {
        audio::run_win_audio_pipeline(stop, enabled, on_packet)
    }

    fn mouse_move_relative(&self, dx: i16, dy: i16) {
        self.input.mouse_move_relative(dx, dy);
    }

    fn mouse_move_absolute(&self, x: i32, y: i32) {
        self.input.mouse_move_absolute(x, y);
    }

    fn mouse_button(&self, button: MouseButtonKind, down: bool) {
        self.input.mouse_button(button, down);
    }

    fn mouse_wheel(&self, dx: i16, dy: i16) {
        self.input.mouse_wheel(dx, dy);
    }

    fn key_event(&self, usb_hid: u16, down: bool) {
        self.input.key_event(usb_hid, down);
    }

    fn touch_event(&self, slot: u8, phase: TouchPhase, x: i32, y: i32) {
        self.input.touch_event(slot, phase, x, y);
    }

    fn pen_event(&self, phase: TouchPhase, flags: u8, x: i32, y: i32, pressure: u16) {
        self.input.pen_event(phase, flags, x, y, pressure);
    }

    fn release_all_inputs(&self) {
        self.input.release_all();
    }

    fn cursor_snapshot(&self) -> Option<CursorSnapshot> {
        caret::query_cursor_snapshot()
    }

    fn focused_text_caret_rect(&self) -> Option<CaretRect> {
        caret::query_focused_text_caret()
    }

    fn set_clipboard_text(&self, text: &str) {
        sysinfo::write_clipboard_text(text);
    }

    fn set_privacy_mode(&self, enabled: bool) -> (bool, u8) {
        self.privacy.set_enabled(enabled)
    }

    fn is_privacy_mode_active(&self) -> bool {
        self.privacy.is_enabled()
    }
}

fn run_video_self_test() -> Result<()> {
    log::info!("Running 2-second DXGI + Media Foundation hardware encode self-test...");
    let stop = Arc::new(AtomicBool::new(false));
    let force_kf = Arc::new(AtomicBool::new(true));
    let fps = Arc::new(AtomicU8::new(60));
    let bitrate = Arc::new(AtomicU32::new(16_000));

    let stop_bg = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        stop_bg.store(true, Ordering::Relaxed);
    });

    let started = Instant::now();
    let stats = Arc::new(std::sync::Mutex::new((0u32, 0u32, 0usize, None::<VideoCodec>)));
    let stats_cb = stats.clone();

    video::run_win_video_pipeline(
        VideoStreamConfig {
            codec: VideoCodec::H265,
            fps: 60,
            bitrate_kbps: 16_000,
        },
        stop,
        force_kf,
        fps,
        bitrate,
        Box::new(move |pkt| {
            let mut s = stats_cb.lock().unwrap();
            s.0 += 1;
            if pkt.is_keyframe {
                s.1 += 1;
            }
            s.2 += pkt.data.len();
            s.3 = Some(pkt.codec);
        }),
    )?;

    let (frames, keyframes, total_bytes, codec_used) = *stats.lock().unwrap();
    let secs = started.elapsed().as_secs_f64().max(0.001);
    log::info!(
        "Self-test PASSED: codec={codec_used:?} frames={frames} keyframes={keyframes} bytes={total_bytes} ({:.1} fps)",
        frames as f64 / secs
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let cli_mode = args.iter().any(|a| {
        a == "--self-test-video"
            || a == "--self-test-encoder"
            || a == "--self-test-audio"
            || a == "--self-test-privacy"
            || a == "--headless"
    });
    if cli_mode {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mut log_builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if !cli_mode {
        if let Some(log_path) = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("zhichi-host.log")))
        {
            if let Ok(file) = std::fs::File::create(&log_path) {
                log_builder.target(env_logger::Target::Pipe(Box::new(file)));
            }
        }
    }
    log_builder.init();

    if args.iter().any(|a| a == "--self-test-video") {
        return run_video_self_test();
    }
    if args.iter().any(|a| a == "--self-test-encoder") {
        return video::run_encoder_only_self_test();
    }
    if args.iter().any(|a| a == "--self-test-audio") {
        return audio::run_audio_self_test();
    }
    if args.iter().any(|a| a == "--self-test-privacy") {
        return privacy::run_privacy_self_test();
    }

    let config_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("zhichi-host.toml")))
        .unwrap_or_else(|| PathBuf::from("zhichi-host.toml"));

    let config = HostConfig::load_or_create(&config_path)?;
    let runtime = Arc::new(HostRuntimeState::new(config_path, config));
    let privacy = Arc::new(PrivacyController::new());
    let platform = Arc::new(WindowsPlatform::new(privacy.clone()));

    if args.iter().any(|a| a == "--headless") {
        let rt = tokio::runtime::Runtime::new()?;
        return rt.block_on(run_server_with_state(runtime, platform));
    }

    // Single-instance guard: focus existing window instead of double-binding port 21980
    let _instance_mutex = unsafe {
        let handle = CreateMutexW(None, false, w!("Local\\ZhichiHostWinSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            gui::focus_existing_instance();
            return Ok(());
        }
        handle
    };

    // Spawn async server on a dedicated background runtime thread
    let server_state = runtime.clone();
    let server_platform = platform.clone();
    std::thread::Builder::new()
        .name("zhichi-server".into())
        .spawn(move || {
            match tokio::runtime::Runtime::new() {
                Ok(rt) => {
                    if let Err(e) = rt.block_on(run_server_with_state(server_state.clone(), server_platform)) {
                        log::error!("Zhichi server exited: {e:#}");
                        server_state.set_error(Some(format!("{e:#}")));
                    }
                }
                Err(e) => {
                    server_state.set_error(Some(format!("tokio runtime: {e:#}")));
                }
            }
        })?;

    let start_minimized = args.iter().any(|a| a == "--minimized");
    gui::run_gui(runtime, privacy, start_minimized)
}
