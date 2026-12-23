use crate::client::files::{format_size, local_share_dir};
use crate::client::input::{
    llhook_key_to_usb_hid, remap_hid_for_host, win_scancode_to_usb_hid, ViewportRect,
};
use crate::client::session::{ClientSessionHandle, ConnectionPhase};
use crate::client::ClientConnectConfig;
use anyhow::{anyhow, Result};
use std::collections::HashSet;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Once;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, InvalidateRect,
    SetBkMode, SetTextColor, DT_CENTER, DT_SINGLELINE, DT_VCENTER, HBRUSH, MONITOR_DEFAULTTONEAREST,
    MonitorFromPoint, MonitorFromWindow, GetMonitorInfoW, MONITORINFO, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_F11, VK_LWIN, VK_MENU, VK_RWIN,
    VK_SHIFT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
    RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, FileOpenDialog, IFileOpenDialog, ShellExecuteW,
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, HDROP, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use zhichi_proto::{ControlMessage, HostOs, MouseButtonKind};

const VIEWER_CLASS: PCWSTR = w!("ZhichiRemoteViewerClass");
const TIMER_STATUS: usize = 1;
const TIMER_MOUSE_FLUSH: usize = 2;
const DWMWA_USE_IMMERSIVE_DARK_MODE: i32 = 20;

const MENU_UPLOAD_FILES: usize = 2001;
const MENU_OPEN_LOCAL_SHARE: usize = 2002;
const MENU_REFRESH_REMOTE: usize = 2003;
const MENU_DOWNLOAD_BASE: usize = 3000;

#[link(name = "imm32")]
extern "system" {
    fn ImmAssociateContext(hwnd: isize, himc: isize) -> isize;
}

static REGISTER_VIEWER_CLASS: Once = Once::new();
static ACTIVE_VIEWER_HWND: AtomicIsize = AtomicIsize::new(0);
static INTERCEPT_WIN_KEY: AtomicBool = AtomicBool::new(false);
static FULLSCREEN_MAC_CAPTURE: AtomicBool = AtomicBool::new(false);
static F11_IS_DOWN: AtomicBool = AtomicBool::new(false);

const WM_APP_RAW_KEY: u32 = WM_APP + 61;
const WM_APP_TOGGLE_FULLSCREEN: u32 = WM_APP + 62;

const BTN_LEFT: u8 = 1 << 0;
const BTN_RIGHT: u8 = 1 << 1;
const BTN_MIDDLE: u8 = 1 << 2;
const BTN_BACK: u8 = 1 << 3;
const BTN_FORWARD: u8 = 1 << 4;

struct ViewerState {
    hwnd: HWND,
    cfg: ClientConnectConfig,
    session: Option<ClientSessionHandle>,
    pressed_hids: HashSet<u16>,
    pressed_buttons: u8,
    fullscreen: bool,
    saved_style: i32,
    saved_rect: RECT,
    hook: Option<HHOOK>,
    hide_local_cursor: bool,
    relative_mouse_lock: bool,
    relative_anchor: Option<POINT>,
    rel_rem_x: f64,
    rel_rem_y: f64,
    pending_rel_dx: i32,
    pending_rel_dy: i32,
    last_sent_mouse: Option<(i32, i32)>,
    pending_mouse: Option<(i32, i32)>,
    last_mouse_send: Instant,
    last_rel_send: Instant,
}

impl ViewerState {
    fn toggle_fullscreen(&mut self) {
        self.release_all_keys();
        unsafe {
            if !self.fullscreen {
                self.saved_style = GetWindowLongW(self.hwnd, GWL_STYLE);
                let _ = GetWindowRect(self.hwnd, &mut self.saved_rect);
                let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(monitor, &mut mi).as_bool() {
                    let new_style = (self.saved_style as u32) & !(WS_OVERLAPPEDWINDOW.0);
                    SetWindowLongW(self.hwnd, GWL_STYLE, new_style as i32);
                    let r = mi.rcMonitor;
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_TOP),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                    );
                    self.fullscreen = true;
                }
            } else {
                SetWindowLongW(self.hwnd, GWL_STYLE, self.saved_style);
                let r = self.saved_rect;
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
                self.fullscreen = false;
            }
            FULLSCREEN_MAC_CAPTURE.store(self.fullscreen, Ordering::Relaxed);
            self.update_title();
        }
    }

    fn send_hid_key(&mut self, raw_hid: u16, down: bool) {
        let host_os = self
            .session
            .as_ref()
            .map(|s| s.snapshot().host_os)
            .unwrap_or(HostOs::MacOs);
        let mapped = remap_hid_for_host(raw_hid, host_os, self.cfg.swap_ctrl_cmd, self.fullscreen);
        if down {
            self.pressed_hids.insert(mapped);
        } else {
            self.pressed_hids.remove(&mapped);
        }
        if let Some(session) = &self.session {
            session.send(ControlMessage::KeyEvent {
                usb_hid: mapped,
                down,
            });
        }
    }

    fn release_all_keys(&mut self) {
        let keys: Vec<u16> = self.pressed_hids.drain().collect();
        if let Some(session) = &self.session {
            for hid in keys {
                session.send(ControlMessage::KeyEvent {
                    usb_hid: hid,
                    down: false,
                });
            }
        }
    }

    fn button_bit(button: MouseButtonKind) -> u8 {
        match button {
            MouseButtonKind::Left => BTN_LEFT,
            MouseButtonKind::Right => BTN_RIGHT,
            MouseButtonKind::Middle => BTN_MIDDLE,
            MouseButtonKind::Back => BTN_BACK,
            MouseButtonKind::Forward => BTN_FORWARD,
        }
    }

    fn is_relative_mouse_active(&self) -> bool {
        self.relative_mouse_lock
    }

    fn capture_relative_anchor(&mut self) {
        unsafe {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_ok() {
                self.relative_anchor = Some(pt);
            }
        }
    }

    fn release_all_mouse_buttons(&mut self, release_capture: bool) {
        self.flush_pending_mouse();
        let mask = self.pressed_buttons;
        self.pressed_buttons = 0;
        self.relative_mouse_lock = false;
        self.relative_anchor = None;
        self.rel_rem_x = 0.0;
        self.rel_rem_y = 0.0;
        if release_capture {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        if let Some(session) = &self.session {
            for (bit, btn) in [
                (BTN_LEFT, MouseButtonKind::Left),
                (BTN_RIGHT, MouseButtonKind::Right),
                (BTN_MIDDLE, MouseButtonKind::Middle),
                (BTN_BACK, MouseButtonKind::Back),
                (BTN_FORWARD, MouseButtonKind::Forward),
            ] {
                if (mask & bit) != 0 {
                    session.send(ControlMessage::MouseButton {
                        button: btn,
                        down: false,
                    });
                }
            }
        }
    }

    fn handle_mouse_button(&mut self, button: MouseButtonKind, down: bool, lparam: Option<LPARAM>) {
        let bit = Self::button_bit(button);
        let was_relative = self.is_relative_mouse_active();
        if !was_relative {
            if let Some(lp) = lparam {
                if let Some((rx, ry)) = self.map_mouse_xy(lp) {
                    self.send_mouse_move(rx, ry, true);
                }
            }
        } else {
            self.flush_pending_mouse();
        }

        if down {
            if self.pressed_buttons == 0 {
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            self.pressed_buttons |= bit;
        } else {
            self.pressed_buttons &= !bit;
            if self.pressed_buttons == 0 && !self.relative_mouse_lock {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
        }

        let now_relative = self.is_relative_mouse_active();
        if now_relative && !was_relative {
            self.rel_rem_x = 0.0;
            self.rel_rem_y = 0.0;
            self.pending_rel_dx = 0;
            self.pending_rel_dy = 0;
            self.capture_relative_anchor();
        } else if !now_relative && was_relative {
            self.relative_anchor = None;
            self.rel_rem_x = 0.0;
            self.rel_rem_y = 0.0;
        }

        if let Some(session) = &self.session {
            session.send(ControlMessage::MouseButton { button, down });
        }
    }

    fn mouse_scale_to_remote(&self) -> (f64, f64) {
        let Some(session) = &self.session else {
            return (1.0, 1.0);
        };
        let snap = session.snapshot();
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let cw = (rc.right - rc.left).max(1);
        let ch = (rc.bottom - rc.top).max(1);
        let vp = ViewportRect::fit(cw, ch, snap.video_w.max(2), snap.video_h.max(2));
        let sx = snap.remote_w.max(2) as f64 / vp.width.max(1) as f64;
        let sy = snap.remote_h.max(2) as f64 / vp.height.max(1) as f64;
        (sx, sy)
    }

    fn enqueue_relative_mouse(&mut self, raw_dx: i32, raw_dy: i32) {
        if raw_dx == 0 && raw_dy == 0 {
            return;
        }
        let (sx, sy) = self.mouse_scale_to_remote();
        self.rel_rem_x += raw_dx as f64 * sx;
        self.rel_rem_y += raw_dy as f64 * sy;
        let ix = self.rel_rem_x.trunc() as i32;
        let iy = self.rel_rem_y.trunc() as i32;
        self.rel_rem_x -= ix as f64;
        self.rel_rem_y -= iy as f64;
        if ix == 0 && iy == 0 {
            return;
        }
        self.pending_rel_dx = self.pending_rel_dx.saturating_add(ix);
        self.pending_rel_dy = self.pending_rel_dy.saturating_add(iy);
        let now = Instant::now();
        if now.duration_since(self.last_rel_send) >= Duration::from_millis(8) {
            self.flush_pending_relative();
        }
    }

    fn flush_pending_relative(&mut self) {
        let dx = self.pending_rel_dx;
        let dy = self.pending_rel_dy;
        if dx == 0 && dy == 0 {
            return;
        }
        self.pending_rel_dx = 0;
        self.pending_rel_dy = 0;
        self.last_rel_send = Instant::now();
        if let Some(session) = &self.session {
            session.send(ControlMessage::MouseMoveRelative {
                dx: dx.clamp(-32000, 32000) as i16,
                dy: dy.clamp(-32000, 32000) as i16,
            });
        }
    }

    fn recenter_cursor_if_needed(&self) {
        let Some(anchor) = self.relative_anchor else {
            return;
        };
        unsafe {
            let mut cur = POINT::default();
            if GetCursorPos(&mut cur).is_ok() {
                if (cur.x - anchor.x).abs() > 40 || (cur.y - anchor.y).abs() > 40 {
                    let _ = SetCursorPos(anchor.x, anchor.y);
                }
            }
        }
    }

    fn handle_raw_mouse_input(&mut self, lparam: LPARAM) {
        let connected = self
            .session
            .as_ref()
            .map(|s| matches!(s.snapshot().phase, ConnectionPhase::Connected))
            .unwrap_or(false);
        if !connected {
            return;
        }
        let rel_active = self.is_relative_mouse_active();
        let any_drag = self.pressed_buttons != 0;
        if !rel_active && !any_drag {
            return;
        }

        unsafe {
            let hraw = HRAWINPUT(lparam.0 as *mut _);
            let mut raw = RAWINPUT::default();
            let mut size = std::mem::size_of::<RAWINPUT>() as u32;
            let got = GetRawInputData(
                hraw,
                RID_INPUT,
                Some(&mut raw as *mut _ as *mut _),
                &mut size,
                std::mem::size_of::<RAWINPUTHEADER>() as u32,
            );
            if got == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
                return;
            }
            let mouse = raw.data.mouse;
            // Ignore absolute digitizer/touchpad packets (MOUSE_MOVE_ABSOLUTE = 0x01);
            // only consume true relative hardware deltas.
            if (mouse.usFlags.0 & 0x01) != 0 {
                return;
            }
            let dx = mouse.lLastX;
            let dy = mouse.lLastY;
            if dx == 0 && dy == 0 {
                return;
            }
            if rel_active {
                self.enqueue_relative_mouse(dx, dy);
                self.recenter_cursor_if_needed();
            } else if any_drag {
                // During any button drag (left/right/middle), keep exact 1:1 absolute tracking
                // inside the viewport so releasing never snaps back, and spill over into relative
                // deltas only when pinned at the viewport or local monitor edge.
                let mut edge_x = false;
                let mut edge_y = false;
                if let Some((lx, ly)) = self.last_sent_mouse {
                    if let Some(session) = &self.session {
                        let snap = session.snapshot();
                        let max_x = snap.remote_w.saturating_sub(1) as i32;
                        let max_y = snap.remote_h.saturating_sub(1) as i32;
                        edge_x = (lx <= 0 && dx < 0) || (lx >= max_x && dx > 0);
                        edge_y = (ly <= 0 && dy < 0) || (ly >= max_y && dy > 0);
                    }
                }
                if !edge_x || !edge_y {
                    let mut cur = POINT::default();
                    if GetCursorPos(&mut cur).is_ok() {
                        let mon = MonitorFromPoint(cur, MONITOR_DEFAULTTONEAREST);
                        let mut mi = MONITORINFO {
                            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                            ..Default::default()
                        };
                        if GetMonitorInfoW(mon, &mut mi).as_bool() {
                            let r = mi.rcMonitor;
                            if (cur.x <= r.left && dx < 0) || (cur.x >= r.right - 1 && dx > 0) {
                                edge_x = true;
                            }
                            if (cur.y <= r.top && dy < 0) || (cur.y >= r.bottom - 1 && dy > 0) {
                                edge_y = true;
                            }
                        }
                    }
                }
                if edge_x || edge_y {
                    self.enqueue_relative_mouse(
                        if edge_x { dx } else { 0 },
                        if edge_y { dy } else { 0 },
                    );
                }
            }
        }
    }

    fn send_mouse_move(&mut self, rx: i32, ry: i32, force: bool) {
        if self.last_sent_mouse == Some((rx, ry)) {
            self.pending_mouse = None;
            return;
        }
        let now = Instant::now();
        if !force && now.duration_since(self.last_mouse_send) < Duration::from_millis(8) {
            // Retain the final micro-adjustment so a 10ms timer flushes it even when hand stops.
            self.pending_mouse = Some((rx, ry));
            return;
        }
        self.pending_mouse = None;
        self.last_sent_mouse = Some((rx, ry));
        self.last_mouse_send = now;
        if let Some(session) = &self.session {
            session.send(ControlMessage::MouseMoveAbsolute { x: rx, y: ry });
        }
    }

    fn flush_pending_mouse(&mut self) {
        if let Some((rx, ry)) = self.pending_mouse.take() {
            self.send_mouse_move(rx, ry, true);
        }
        self.flush_pending_relative();
    }

    fn map_mouse_xy(&self, lparam: LPARAM) -> Option<(i32, i32)> {
        let session = self.session.as_ref()?;
        let snap = session.snapshot();
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let cw = (rc.right - rc.left).max(1);
        let ch = (rc.bottom - rc.top).max(1);
        let vp = ViewportRect::fit(cw, ch, snap.video_w.max(2), snap.video_h.max(2));
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        Some(vp.map_client_to_remote(x, y, snap.remote_w.max(2), snap.remote_h.max(2)))
    }

    unsafe fn update_title(&self) {
        let title = if let Some(session) = &self.session {
            let snap = session.snapshot();
            let os_label = match snap.host_os {
                HostOs::MacOs => "macOS",
                HostOs::Windows => "Windows",
            };
            let keymap = if snap.host_os == HostOs::MacOs {
                if self.cfg.swap_ctrl_cmd {
                    " · Ctrl↔Cmd"
                } else {
                    " · Win↔Cmd"
                }
            } else {
                ""
            };
            let mute = if self.cfg.audio_enabled { "" } else { " · 静音" };
            let rel_tag = if self.relative_mouse_lock { " · 相对鼠标" } else { "" };
            let sharp_tag = if self.cfg.sharpness <= 0.01 {
                ""
            } else if self.cfg.sharpness < 0.35 {
                " · 锐化轻"
            } else if self.cfg.sharpness < 0.60 {
                " · 锐化中"
            } else {
                " · 锐化高"
            };
            let xfer = snap
                .transfer_notice
                .as_deref()
                .map(|t| format!(" · [{t}]"))
                .unwrap_or_default();
            match snap.phase {
                ConnectionPhase::Connecting => {
                    format!("咫尺 · 正在连接 {}:{} ...", self.cfg.host, self.cfg.port)
                }
                ConnectionPhase::Connected => format!(
                    "咫尺 · {} ({}) · {}x{} · {}fps · {}ms{}{}{}{}{} · F11全屏Mac键位 · Ctrl+Alt+T文件",
                    self.cfg.host,
                    os_label,
                    snap.video_w,
                    snap.video_h,
                    snap.fps,
                    snap.rtt_ms,
                    keymap,
                    mute,
                    sharp_tag,
                    rel_tag,
                    xfer
                ),
                ConnectionPhase::Failed(err) => {
                    format!("咫尺 · 连接失败 ({}) · {}", self.cfg.host, err)
                }
                ConnectionPhase::Disconnected => {
                    format!("咫尺 · 连接已断开 ({})", self.cfg.host)
                }
            }
        } else {
            format!("咫尺 · {}", self.cfg.host)
        };
        let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
    }

    unsafe fn open_file_menu(&mut self) {
        let Some(session) = &self.session else { return };
        session.refresh_remote_files();
        let snap = session.snapshot();

        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, MENU_UPLOAD_FILES, w!("上传文件到远端共享目录…"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN_LOCAL_SHARE, w!("打开本地共享文件夹"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_REFRESH_REMOTE, w!("刷新远端文件列表"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let shown: Vec<_> = snap.remote_files.iter().take(30).collect();
        if shown.is_empty() {
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w!("远端共享目录暂无文件"));
        } else {
            for (idx, entry) in shown.iter().enumerate() {
                let label = format!("下载 {} ({})", entry.name, format_size(entry.size));
                let wide: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
                let _ = AppendMenuW(menu, MF_STRING, MENU_DOWNLOAD_BASE + idx, PCWSTR(wide.as_ptr()));
            }
        }

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(self.hwnd);
        if let Ok(cur) = LoadCursorW(None, IDC_ARROW) {
            SetCursor(Some(cur));
        }
        let chosen = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD,
            pt.x,
            pt.y,
            Some(0),
            self.hwnd,
            None,
        )
        .0 as usize;
        let _ = DestroyMenu(menu);

        match chosen {
            MENU_UPLOAD_FILES => {
                if let Some(paths) = pick_files_to_upload(self.hwnd) {
                    if let Some(s) = &self.session {
                        s.upload_files(paths);
                    }
                }
            }
            MENU_OPEN_LOCAL_SHARE => {
                let dir = local_share_dir();
                let _ = std::fs::create_dir_all(&dir);
                let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
                ShellExecuteW(
                    Some(self.hwnd),
                    w!("open"),
                    PCWSTR(wide.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOW,
                );
            }
            MENU_REFRESH_REMOTE => {
                if let Some(s) = &self.session {
                    s.refresh_remote_files();
                }
            }
            id if id >= MENU_DOWNLOAD_BASE => {
                let idx = id - MENU_DOWNLOAD_BASE;
                if let Some(entry) = shown.get(idx) {
                    if let Some(s) = &self.session {
                        s.download_remote_file(entry.name.clone());
                    }
                }
            }
            _ => {}
        }
    }
}

unsafe fn pick_files_to_upload(hwnd: HWND) -> Option<Vec<PathBuf>> {
    let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let need_uninit = hr.is_ok();
    let result = (|| -> Result<Vec<PathBuf>> {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM | FOS_ALLOWMULTISELECT)?;
        dialog.Show(Some(hwnd))?;
        let items = dialog.GetResults()?;
        let count = items.GetCount()?;
        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            if let Ok(item) = items.GetItemAt(i) {
                if let Ok(raw) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                    if let Ok(s) = raw.to_string() {
                        paths.push(PathBuf::from(s));
                    }
                    CoTaskMemFree(Some(raw.0.cast()));
                }
            }
        }
        Ok(paths)
    })()
    .ok();
    if need_uninit {
        CoUninitialize();
    }
    result.filter(|v| !v.is_empty())
}

unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code == HC_ACTION as i32 && INTERCEPT_WIN_KEY.load(Ordering::Relaxed) {
        let active_raw = ACTIVE_VIEWER_HWND.load(Ordering::Relaxed);
        if active_raw != 0 {
            let viewer_hwnd = HWND(active_raw as *mut _);
            if GetForegroundWindow() == viewer_hwnd {
                let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                let vk = kb.vkCode as u16;
                let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);

                // F11 always toggles fullscreen regardless of mode and is never forwarded to macOS.
                if vk == VK_F11.0 {
                    if down {
                        if !F11_IS_DOWN.swap(true, Ordering::Relaxed) {
                            let _ = PostMessageW(
                                Some(viewer_hwnd),
                                WM_APP_TOGGLE_FULLSCREEN,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    } else {
                        F11_IS_DOWN.store(false, Ordering::Relaxed);
                    }
                    return LRESULT(1);
                }

                // In fullscreen mode, capture all keys directly so Alt+Tab, Alt+Space,
                // Alt+F4, Ctrl+Space, Win+Space, etc. pass straight through in Mac layout.
                if FULLSCREEN_MAC_CAPTURE.load(Ordering::Relaxed) {
                    let extended = (kb.flags.0 & LLKHF_EXTENDED.0) != 0;
                    if let Some(hid) = llhook_key_to_usb_hid(vk, kb.scanCode as u16, extended) {
                        let _ = PostMessageW(
                            Some(viewer_hwnd),
                            WM_APP_RAW_KEY,
                            WPARAM(hid as usize),
                            LPARAM(if down { 1 } else { 0 }),
                        );
                        return LRESULT(1);
                    }
                } else if vk == VK_LWIN.0 || vk == VK_RWIN.0 {
                    let hid = if vk == VK_LWIN.0 { 0xE3usize } else { 0xE7usize };
                    let _ = PostMessageW(
                        Some(viewer_hwnd),
                        WM_APP_RAW_KEY,
                        WPARAM(hid),
                        LPARAM(if down { 1 } else { 0 }),
                    );
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

pub fn run_viewer_window(cfg: ClientConnectConfig) -> Result<()> {
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        REGISTER_VIEWER_CLASS.call_once(|| {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(viewer_wnd_proc),
                hInstance: hinstance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: VIEWER_CLASS,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        });

        let scr_w = GetSystemMetrics(SM_CXSCREEN).max(1280);
        let scr_h = GetSystemMetrics(SM_CYSCREEN).max(800);
        let init_w = ((scr_w as f32 * 0.82) as i32).clamp(960, 1600);
        let init_h = ((scr_h as f32 * 0.82) as i32).clamp(600, 1000);
        let x = (scr_w - init_w) / 2;
        let y = (scr_h - init_h) / 2;

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            VIEWER_CLASS,
            w!("咫尺 · 正在连接..."),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            init_w,
            init_h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )?;
        if hwnd.is_invalid() {
            return Err(anyhow!("创建远控窗口失败"));
        }

        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(DWMWA_USE_IMMERSIVE_DARK_MODE),
            &dark as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        // Disable local Windows IME on the viewer window so Chinese IME never hijacks remote keys.
        let _ = ImmAssociateContext(hwnd.0 as isize, 0);

        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let cw = (rc.right - rc.left).max(2) as u32;
        let ch = (rc.bottom - rc.top).max(2) as u32;

        let session = ClientSessionHandle::start(cfg.clone(), hwnd, cw, ch);
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), None, 0).ok();

        let rid = RAWINPUTDEVICE {
            usUsagePage: 0x01, // HID_USAGE_PAGE_GENERIC
            usUsage: 0x02,     // HID_USAGE_GENERIC_MOUSE
            dwFlags: RAWINPUTDEVICE_FLAGS(0),
            hwndTarget: hwnd,
        };
        let _ = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32);

        let now = Instant::now() - Duration::from_secs(1);
        let state = Box::new(ViewerState {
            hwnd,
            cfg,
            session: Some(session),
            pressed_hids: HashSet::new(),
            pressed_buttons: 0,
            fullscreen: false,
            saved_style: 0,
            saved_rect: RECT::default(),
            hook,
            hide_local_cursor: true,
            relative_mouse_lock: false,
            relative_anchor: None,
            rel_rem_x: 0.0,
            rel_rem_y: 0.0,
            pending_rel_dx: 0,
            pending_rel_dy: 0,
            last_sent_mouse: None,
            pending_mouse: None,
            last_mouse_send: now,
            last_rel_send: now,
        });
        let raw_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);
        ACTIVE_VIEWER_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        INTERCEPT_WIN_KEY.store(true, Ordering::Relaxed);
        FULLSCREEN_MAC_CAPTURE.store(false, Ordering::Relaxed);
        F11_IS_DOWN.store(false, Ordering::Relaxed);

        let _ = SetTimer(Some(hwnd), TIMER_STATUS, 350, None);
        let _ = SetTimer(Some(hwnd), TIMER_MOUSE_FLUSH, 10, None);
        DragAcceptFiles(hwnd, true);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        (*raw_ptr).update_title();

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

unsafe extern "system" fn viewer_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewerState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut _);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            let mut paths = Vec::with_capacity(count as usize);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len > 0 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    let written = DragQueryFileW(hdrop, i, Some(&mut buf));
                    if written > 0 {
                        let s = String::from_utf16_lossy(&buf[..written as usize]);
                        paths.push(PathBuf::from(s));
                    }
                }
            }
            DragFinish(hdrop);
            if !paths.is_empty() {
                if let Some(session) = &state.session {
                    session.upload_files(paths);
                }
                state.update_title();
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let show_overlay = state
                .session
                .as_ref()
                .map(|s| {
                    let snap = s.snapshot();
                    !snap.first_frame || !matches!(snap.phase, ConnectionPhase::Connected)
                })
                .unwrap_or(true);
            if show_overlay && !hdc.is_invalid() {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let brush: HBRUSH = CreateSolidBrush(COLORREF(0x00121212));
                FillRect(hdc, &rc, brush);
                let _ = DeleteObject(brush.into());
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(0x00E6E6E6));
                let text = match state.session.as_ref().map(|s| s.snapshot().phase) {
                    Some(ConnectionPhase::Connecting) => {
                        format!("正在连接 {}:{} ...", state.cfg.host, state.cfg.port)
                    }
                    Some(ConnectionPhase::Connected) => "等待首帧画面...".to_string(),
                    Some(ConnectionPhase::Failed(err)) => format!("连接失败：{err}"),
                    _ => "远程连接已断开".to_string(),
                };
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                DrawTextW(hdc, &mut wide, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w >= 2 && h >= 2 {
                if let Some(session) = &state.session {
                    session.notify_resize(w, h);
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_MOUSE_FLUSH => {
            state.flush_pending_mouse();
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_STATUS => {
            state.update_title();
            let needs_paint = state
                .session
                .as_ref()
                .map(|s| {
                    let snap = s.snapshot();
                    !snap.first_frame || !matches!(snap.phase, ConnectionPhase::Connected)
                })
                .unwrap_or(true);
            if needs_paint {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            ACTIVE_VIEWER_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
            INTERCEPT_WIN_KEY.store(true, Ordering::Relaxed);
            FULLSCREEN_MAC_CAPTURE.store(state.fullscreen, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            INTERCEPT_WIN_KEY.store(false, Ordering::Relaxed);
            FULLSCREEN_MAC_CAPTURE.store(false, Ordering::Relaxed);
            F11_IS_DOWN.store(false, Ordering::Relaxed);
            state.release_all_keys();
            state.release_all_mouse_buttons(true);
            state.update_title();
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if HWND(lparam.0 as *mut _) != hwnd && state.pressed_buttons != 0 {
                state.release_all_mouse_buttons(false);
                state.update_title();
            }
            LRESULT(0)
        }
        WM_INPUT => {
            state.handle_raw_mouse_input(lparam);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT && state.hide_local_cursor {
                let connected = state
                    .session
                    .as_ref()
                    .map(|s| {
                        let snap = s.snapshot();
                        snap.first_frame && matches!(snap.phase, ConnectionPhase::Connected)
                    })
                    .unwrap_or(false);
                if connected {
                    SetCursor(None);
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            if !state.is_relative_mouse_active() {
                if let Some((rx, ry)) = state.map_mouse_xy(lparam) {
                    state.send_mouse_move(rx, ry, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            state.handle_mouse_button(MouseButtonKind::Left, true, Some(lparam));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            state.handle_mouse_button(MouseButtonKind::Left, false, Some(lparam));
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
            state.handle_mouse_button(MouseButtonKind::Right, true, Some(lparam));
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            state.handle_mouse_button(MouseButtonKind::Right, false, Some(lparam));
            LRESULT(0)
        }
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
            state.handle_mouse_button(MouseButtonKind::Middle, true, Some(lparam));
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            state.handle_mouse_button(MouseButtonKind::Middle, false, Some(lparam));
            LRESULT(0)
        }
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP => {
            let xbtn = ((wparam.0 >> 16) & 0xFFFF) as u16;
            let button = if xbtn == 1 {
                MouseButtonKind::Back
            } else {
                MouseButtonKind::Forward
            };
            let down = msg != WM_XBUTTONUP;
            state.handle_mouse_button(button, down, Some(lparam));
            LRESULT(1)
        }
        WM_MOUSEWHEEL => {
            let dy = ((wparam.0 >> 16) & 0xFFFF) as i16;
            if let Some(session) = &state.session {
                session.send(ControlMessage::MouseWheel { dx: 0, dy });
            }
            LRESULT(0)
        }
        WM_MOUSEHWHEEL => {
            let dx = -(((wparam.0 >> 16) & 0xFFFF) as i16);
            if let Some(session) = &state.session {
                session.send(ControlMessage::MouseWheel { dx, dy: 0 });
            }
            LRESULT(0)
        }
        WM_APP_RAW_KEY => {
            let hid = wparam.0 as u16;
            let down = lparam.0 != 0;
            state.send_hid_key(hid, down);
            LRESULT(0)
        }
        WM_APP_TOGGLE_FULLSCREEN => {
            state.toggle_fullscreen();
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            let vk = wparam.0 as u16;
            if down && vk == VK_F11.0 {
                state.toggle_fullscreen();
                return LRESULT(0);
            }

            let ctrl_down = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            let alt_down = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
            let shift_down = (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;

            if down && !state.fullscreen && ctrl_down && alt_down && !shift_down {
                if vk == b'F' as u16 {
                    state.toggle_fullscreen();
                    return LRESULT(0);
                }
                if vk == b'M' as u16 {
                    state.release_all_keys();
                    state.cfg.swap_ctrl_cmd = !state.cfg.swap_ctrl_cmd;
                    let _ = state.cfg.save(&ClientConnectConfig::config_path());
                    state.update_title();
                    return LRESULT(0);
                }
                if vk == b'A' as u16 {
                    state.cfg.audio_enabled = !state.cfg.audio_enabled;
                    if let Some(session) = &state.session {
                        session.set_audio_enabled(state.cfg.audio_enabled);
                    }
                    state.update_title();
                    return LRESULT(0);
                }
                if vk == b'C' as u16 {
                    state.hide_local_cursor = !state.hide_local_cursor;
                    if !state.hide_local_cursor {
                        if let Ok(cur) = LoadCursorW(None, IDC_ARROW) {
                            SetCursor(Some(cur));
                        }
                    } else {
                        SetCursor(None);
                    }
                    return LRESULT(0);
                }
                if vk == b'G' as u16 {
                    state.relative_mouse_lock = !state.relative_mouse_lock;
                    if state.relative_mouse_lock {
                        state.capture_relative_anchor();
                        state.rel_rem_x = 0.0;
                        state.rel_rem_y = 0.0;
                        SetCapture(hwnd);
                    } else {
                        state.relative_anchor = None;
                        if state.pressed_buttons == 0 {
                            let _ = ReleaseCapture();
                        }
                    }
                    state.update_title();
                    return LRESULT(0);
                }
                if vk == b'S' as u16 {
                    let next = if state.cfg.sharpness < 0.1 {
                        0.25
                    } else if state.cfg.sharpness < 0.35 {
                        0.45
                    } else if state.cfg.sharpness < 0.60 {
                        0.75
                    } else {
                        0.0
                    };
                    state.cfg.sharpness = next;
                    let _ = state.cfg.save(&ClientConnectConfig::config_path());
                    if let Some(session) = &state.session {
                        session.set_sharpness(next);
                        session.request_keyframe(state.cfg.fps, state.cfg.bitrate_kbps);
                    }
                    state.update_title();
                    return LRESULT(0);
                }
                if vk == b'T' as u16 {
                    state.release_all_keys();
                    state.open_file_menu();
                    state.update_title();
                    return LRESULT(0);
                }
                if vk == b'K' as u16 {
                    if let Some(session) = &state.session {
                        session.request_keyframe(state.cfg.fps, state.cfg.bitrate_kbps);
                    }
                    return LRESULT(0);
                }
                if vk == b'Q' as u16 {
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
            }

            let scancode = ((lparam.0 >> 16) & 0xFF) as u16;
            let extended = ((lparam.0 >> 24) & 1) != 0;
            if let Some(hid) = win_scancode_to_usb_hid(scancode, extended) {
                state.send_hid_key(hid, down);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), TIMER_STATUS);
            let _ = KillTimer(Some(hwnd), TIMER_MOUSE_FLUSH);
            INTERCEPT_WIN_KEY.store(false, Ordering::Relaxed);
            FULLSCREEN_MAC_CAPTURE.store(false, Ordering::Relaxed);
            F11_IS_DOWN.store(false, Ordering::Relaxed);
            if ACTIVE_VIEWER_HWND.load(Ordering::Relaxed) == hwnd.0 as isize {
                ACTIVE_VIEWER_HWND.store(0, Ordering::Relaxed);
            }
            if let Some(hook) = state.hook.take() {
                let _ = UnhookWindowsHookEx(hook);
            }
            state.release_all_keys();
            state.release_all_mouse_buttons(true);
            if let Some(mut session) = state.session.take() {
                session.shutdown();
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
