#![windows_subsystem = "windows"]

mod audio;
mod camera;
mod caret;
mod client;
mod clipboard_img;
mod gui;
mod driver;
mod gamepad;
mod hid;
mod input;
mod ipc;
mod mic;
mod nvenc;
mod privacy;
mod service;
mod sysinfo;
mod video;
mod window_capture;
mod window_worker;
mod virtual_display;

use anyhow::Result;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use zhichi_host_core::{
    run_server_with_shutdown, run_server_with_state, CaretRect, CursorSnapshot, EncodedAudioPacket,
    CameraPacket, GamepadInputState, GamepadRumbleEvent,
    EncodedVideoPacket, HostConfig, HostPlatform, HostRuntimeState, MicAudioPacket, VideoStreamConfig,
};
use zhichi_proto::{HostOs, MouseButtonKind, TouchPhase, VideoCodec};

use crate::input::WinInputEngine;
use crate::privacy::PrivacyController;

struct WindowsPlatform {
    input: WinInputEngine,
    gamepads: gamepad::WinGamepadManager,
    mic: mic::WinMicController,
    camera: camera::WinCameraController,
    privacy: Arc<PrivacyController>,
}

impl WindowsPlatform {
    fn new(privacy: Arc<PrivacyController>) -> Self {
        Self {
            input: WinInputEngine::new(),
            gamepads: gamepad::WinGamepadManager::default(),
            mic: mic::WinMicController::default(),
            camera: camera::WinCameraController::default(),
            privacy,
        }
    }
}

impl HostPlatform for WindowsPlatform {
    type WindowSource = window_worker::Source;
    fn host_os(&self) -> HostOs {
        HostOs::Windows
    }

    fn set_gamepad_rumble_callback(&self, cb: Option<Box<dyn Fn(GamepadRumbleEvent) + Send + Sync>>) {
        self.gamepads.set_rumble_callback(cb);
    }

    fn gamepad_connect(&self, slot: u8, connected: bool) -> bool {
        self.gamepads.set_connected(slot, connected)
    }

    fn gamepad_state(&self, state: GamepadInputState) {
        self.gamepads.submit(state);
    }

    fn disconnect_all_gamepads(&self) {
        self.gamepads.disconnect_all();
    }

    fn display_size(&self) -> (u16, u16) {
        video::primary_display_size()
    }

    fn has_active_display(&self) -> bool {
        virtual_display::has_active_display()
    }

    fn attach_display(
        &self,
        width: u16,
        height: u16,
        fps: u8,
        primary: bool,
    ) -> Result<zhichi_host_core::DisplayLease> {
        virtual_display::attach(width, height, fps, primary)
    }

    fn list_windows(&self) -> Result<Vec<(usize, u32, String)>> {
        window_capture::list()
    }

    fn prepare_window(&self, handle: usize, pid: u32) -> Result<(zhichi_host_core::WindowTarget, Option<Self::WindowSource>)> {
        if std::env::args().any(|arg| arg == "--server-worker") {
            let (target, source) = window_worker::Source::start(handle, pid)?;
            return Ok((target, Some(source)));
        }
        Ok((window_capture::prepare(handle, pid)?, None))
    }

    fn activate_window(&self, window: zhichi_host_core::WindowTarget) {
        window_capture::activate(window);
    }

    fn window_region(&self, window: zhichi_host_core::WindowTarget) -> Option<zhichi_host_core::DisplayRegion> {
        window_capture::region(window)
    }

    fn window_focused(&self, window: zhichi_host_core::WindowTarget) -> bool {
        window_capture::focused(window)
    }

    fn window_contains_point(&self, window: zhichi_host_core::WindowTarget, x: i32, y: i32) -> bool {
        window_capture::contains_point(window, x, y)
    }

    fn run_video_pipeline(
        &self,
        initial: VideoStreamConfig,
        window_source: Option<Self::WindowSource>,
        stop: Arc<AtomicBool>,
        force_keyframe: Arc<AtomicBool>,
        target_codec: Arc<AtomicU8>,
        target_fps: Arc<AtomicU8>,
        target_bitrate_kbps: Arc<AtomicU32>,
        on_packet: Box<dyn FnMut(EncodedVideoPacket) + Send>,
    ) -> Result<()> {
        if let Some(source) = window_source {
            return source.stream(stop, force_keyframe, target_codec, target_fps, target_bitrate_kbps, on_packet);
        }
        video::run_win_video_pipeline(
            initial,
            stop,
            force_keyframe,
            target_codec,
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

    fn set_camera_enabled(&self, enabled: bool, _facing: u8) -> (bool, u8) {
        self.camera.set_enabled(enabled)
    }

    fn push_camera_frame(&self, packet: CameraPacket) {
        self.camera.push(packet);
    }

    fn camera_failed(&self) -> bool {
        self.camera.failed()
    }

    fn set_mic_enabled(&self, enabled: bool) -> (bool, u8) {
        self.mic.set_enabled(enabled)
    }

    fn push_mic_audio(&self, packet: MicAudioPacket) {
        self.mic.push(packet);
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

    fn get_clipboard_text(&self) -> Option<String> {
        sysinfo::read_clipboard_text()
    }

    fn set_clipboard_image(&self, data: &[u8]) {
        clipboard_img::write_clipboard_image(data);
    }

    fn get_clipboard_image(&self) -> Option<Vec<u8>> {
        clipboard_img::read_clipboard_image()
    }

    fn clipboard_sequence_number(&self) -> u32 {
        sysinfo::clipboard_sequence_number()
    }

    fn set_privacy_mode(&self, enabled: bool) -> (bool, u8) {
        self.privacy.set_enabled(enabled)
    }

    fn is_privacy_mode_active(&self) -> bool {
        self.privacy.is_enabled()
    }
}

struct ActiveEmbedded {
    shutdown: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// Manages the optional in-process server used when Windows Service Mode is OFF.
/// Can be stopped cleanly in <50 ms when switching to Service Mode, and restarted when uninstalling.
pub struct EmbeddedServerController {
    runtime: Arc<HostRuntimeState>,
    platform: Arc<WindowsPlatform>,
    inner: Mutex<Option<ActiveEmbedded>>,
}

impl EmbeddedServerController {
    fn new(runtime: Arc<HostRuntimeState>, platform: Arc<WindowsPlatform>) -> Self {
        Self {
            runtime,
            platform,
            inner: Mutex::new(None),
        }
    }

    pub fn start(&self) {
        let mut guard = self.inner.lock().unwrap();
        if guard.is_some() {
            return;
        }
        let shutdown = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(tokio::sync::Notify::new());
        let st = self.runtime.clone();
        let plat = self.platform.clone();
        let sd = shutdown.clone();
        let nf = notify.clone();

        let handle = std::thread::Builder::new()
            .name("zhichi-server".into())
            .spawn(move || {
                match tokio::runtime::Runtime::new() {
                    Ok(rt) => {
                        if let Err(e) =
                            rt.block_on(run_server_with_shutdown(st.clone(), plat, sd, nf))
                        {
                            log::error!("Zhichi standalone server exited: {e:#}");
                            st.set_error(Some(format!("{e:#}")));
                        }
                    }
                    Err(e) => {
                        st.set_error(Some(format!("tokio runtime: {e:#}")));
                    }
                }
            })
            .ok();

        *guard = Some(ActiveEmbedded {
            shutdown,
            notify,
            handle,
        });
    }

    pub fn stop(&self) {
        let taken = {
            let mut guard = self.inner.lock().unwrap();
            guard.take()
        };
        if let Some(mut active) = taken {
            active.shutdown.store(true, Ordering::Relaxed);
            active.notify.notify_waiters();
            if let Some(h) = active.handle.take() {
                let _ = h.join();
            }
        }
    }
}

fn run_video_self_test() -> Result<()> {
    log::info!("Running 2-second DXGI + Media Foundation hardware encode self-test...");
    let stop = Arc::new(AtomicBool::new(false));
    let force_kf = Arc::new(AtomicBool::new(true));
    let codec = Arc::new(AtomicU8::new(VideoCodec::H265_444 as u8));
    let fps = Arc::new(AtomicU8::new(60));
    let bitrate = Arc::new(AtomicU32::new(20_000));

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
            display: None,
            window: None,
            codec: VideoCodec::H265_444,
            fps: 60,
            bitrate_kbps: 20_000,
        },
        stop,
        force_kf,
        codec,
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

fn init_logging(log_filename: Option<&str>) {
    let mut log_builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if let Some(name) = log_filename {
        if let Some(log_path) = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(name)))
        {
            if let Ok(file) = std::fs::File::create(&log_path) {
                log_builder.target(env_logger::Target::Pipe(Box::new(file)));
            }
        }
    }
    log_builder.init();
}

fn config_file_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("zhichi-host.toml")))
        .unwrap_or_else(|| PathBuf::from("zhichi-host.toml"))
}

/// Runs inside the active interactive console session as `LOCAL SYSTEM` (spawned by `--service`).
/// Owns TCP/UDP streaming, DXGI capture (Default + Winlogon/UAC), WASAPI audio, input injection,
/// privacy curtain, and the local Named Pipe IPC bridge to the user's desktop GUI.
fn run_service_worker() -> Result<()> {
    let config_path = config_file_path();
    let config = HostConfig::load_or_create(&config_path)?;
    let runtime = Arc::new(HostRuntimeState::new(config_path, config));
    let privacy = Arc::new(PrivacyController::new());
    let platform = Arc::new(WindowsPlatform::new(privacy.clone()));

    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_notify = Arc::new(tokio::sync::Notify::new());

    ipc::spawn_ipc_server(runtime.clone(), privacy.clone(), shutdown.clone());

    // Poll the Session-0 stop event so `sc stop ZhichiHostService` shuts down cleanly
    {
        let sd = shutdown.clone();
        let nf = shutdown_notify.clone();
        let priv_ref = privacy.clone();
        let plat_ref = platform.clone();
        std::thread::Builder::new()
            .name("zhichi-stop-watch".into())
            .spawn(move || {
                while !sd.load(Ordering::Relaxed) {
                    if service::is_worker_stop_signaled() {
                        log::info!("Worker stop event signaled by Session-0 service");
                        let _ = priv_ref.set_enabled(false);
                        plat_ref.release_all_inputs();
                        sd.store(true, Ordering::Relaxed);
                        nf.notify_waiters();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
            })?;
    }

    let rt = tokio::runtime::Runtime::new()?;
    let res = rt.block_on(run_server_with_shutdown(
        runtime,
        platform.clone(),
        shutdown.clone(),
        shutdown_notify,
    ));
    let _ = privacy.set_enabled(false);
    platform.release_all_inputs();
    shutdown.store(true, Ordering::Relaxed);
    res
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();

    let is_service = args.iter().any(|a| a == "--service");
    let is_worker = args.iter().any(|a| a == "--server-worker");
    let is_install = args.iter().any(|a| a == "--install-service");
    let is_uninstall = args.iter().any(|a| a == "--uninstall-service");

    let cli_mode = args.iter().any(|a| {
        a == "--self-test-video"
            || a == "--self-test-encoder"
            || a == "--self-test-nvenc"
            || a == "--self-test-nvenc-ayuv"
            || a == "--self-test-audio"
            || a == "--self-test-privacy"
            || a == "--self-test-service"
            || a == "--self-test-touch"
            || a == "--headless"
    });
    if cli_mode || is_install || is_uninstall {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    if args.get(1).map(String::as_str) == Some("--window-capture") {
        return window_worker::capture(&args[2..]);
    }

    if let Some(pos) = args.iter().position(|a| a == "--connect") {
        init_logging(Some("zhichi-client.log"));
        let raw_addr = args.get(pos + 1).map(String::as_str).unwrap_or("");
        let mut cfg = client::ClientConnectConfig::load_or_default(&client::ClientConnectConfig::config_path());
        if !raw_addr.is_empty() {
            let (h, p) = client::ClientConnectConfig::parse_address(raw_addr, cfg.port);
            cfg.host = h;
            cfg.port = p;
        }
        if let Some(spos) = args.iter().position(|a| a == "--secret") {
            if let Some(sec) = args.get(spos + 1) {
                cfg.secret = sec.clone();
            }
        }
        if cfg.host.is_empty() {
            anyhow::bail!("--connect requires host[:port]");
        }
        let _ = cfg.save(&client::ClientConnectConfig::config_path());
        return client::window::run_viewer_window(cfg);
    }

    if args.len() == 2 && matches!(args[1].as_str(), "--install-display" | "--remove-display") {
        init_logging(Some("zhichi-driver.log"));
        return driver::manage(args[1] == "--install-display").map_err(|e| {
            log::error!("{e:#}");
            e
        });
    }

    if is_service {
        init_logging(Some("zhichi-service.log"));
        return service::run_service_main();
    }
    if is_worker {
        init_logging(Some("zhichi-worker.log"));
        return run_service_worker();
    }
    if is_install {
        init_logging(None);
        return service::install_and_start_service();
    }
    if is_uninstall {
        init_logging(None);
        return service::uninstall_service();
    }

    if cli_mode {
        init_logging(None);
    } else {
        init_logging(Some("zhichi-host.log"));
    }

    if args.iter().any(|a| a == "--self-test-video") {
        return run_video_self_test();
    }
    if args.iter().any(|a| a == "--self-test-encoder") {
        return video::run_encoder_only_self_test();
    }
    if args.iter().any(|a| a == "--self-test-nvenc") {
        let dump = args
            .iter()
            .position(|a| a == "--dump")
            .and_then(|i| args.get(i + 1))
            .map(PathBuf::from);
        return nvenc::run_nvenc_self_test(dump.as_deref(), false);
    }
    if args.iter().any(|a| a == "--self-test-nvenc-ayuv") {
        let dump = args
            .iter()
            .position(|a| a == "--dump")
            .and_then(|i| args.get(i + 1))
            .map(PathBuf::from);
        return nvenc::run_nvenc_self_test(dump.as_deref(), true);
    }
    if args.iter().any(|a| a == "--self-test-audio") {
        return audio::run_audio_self_test();
    }
    if args.iter().any(|a| a == "--self-test-privacy") {
        return privacy::run_privacy_self_test();
    }
    if args.iter().any(|a| a == "--self-test-service") {
        return service::run_service_self_test();
    }
    if args.iter().any(|a| a == "--self-test-touch") {
        return input::run_touch_self_test();
    }

    let config_path = config_file_path();
    let config = HostConfig::load_or_create(&config_path)?;
    let runtime = Arc::new(HostRuntimeState::new(config_path, config));
    let privacy = Arc::new(PrivacyController::new());
    let platform = Arc::new(WindowsPlatform::new(privacy.clone()));

    if args.iter().any(|a| a == "--headless") {
        let rt = tokio::runtime::Runtime::new()?;
        return rt.block_on(run_server_with_state(runtime, platform));
    }

    // Single-instance guard for the interactive GUI process only
    let _instance_mutex = unsafe {
        let handle = CreateMutexW(None, false, w!("Local\\ZhichiHostWinSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            gui::focus_existing_instance();
            return Ok(());
        }
        handle
    };

    let embedded = Arc::new(EmbeddedServerController::new(runtime.clone(), platform));
    if !service::is_service_running() && ipc::query_status().is_none() {
        embedded.start();
    } else {
        log::info!("Detected active ZhichiHostService; desktop GUI running in Service-Backed mode");
    }

    let start_minimized = args.iter().any(|a| a == "--minimized");
    let res = gui::run_gui(runtime, privacy, embedded.clone(), start_minimized);
    embedded.stop();
    res
}
