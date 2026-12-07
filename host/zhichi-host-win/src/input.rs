use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::core::{s, w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, POINT, RECT};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::Input::Pointer::{
    InitializeTouchInjection, InjectTouchInput, POINTER_FLAGS, POINTER_FLAG_CANCELED,
    POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_UP,
    POINTER_FLAG_UPDATE, POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
    TOUCH_FEEDBACK_DEFAULT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId,
    SendMessageTimeoutW, WindowFromPoint, GA_ROOT, POINTER_INPUT_TYPE, SMTO_ABORTIFHUNG,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    TOUCH_MASK_CONTACTAREA, TOUCH_MASK_ORIENTATION, TOUCH_MASK_PRESSURE, WM_NCHITTEST, XBUTTON1,
    XBUTTON2,
};
use zhichi_proto::{MouseButtonKind, TouchPhase};

use crate::hid::usb_hid_to_win_scancode;

pub const ZHICHI_INPUT_EXTRA_INFO: usize = 0x5A48_4943;

static LAST_REMOTE_TOUCH_MS: AtomicU64 = AtomicU64::new(0);

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn is_recent_remote_touch() -> bool {
    let last = LAST_REMOTE_TOUCH_MS.load(Ordering::Relaxed);
    last != 0 && now_unix_ms().saturating_sub(last) <= 600
}

const MAX_TOUCH_CONTACTS: usize = 10;
const CONTACT_HALF_SIZE_PX: i32 = 2;
const SHELL_HOLD_SLOP_PX: i32 = 10;
const DOUBLE_TAP_SNAP_PX: i32 = 36;
const DOUBLE_TAP_WINDOW_MS: u64 = 500;

const PT_TOUCH_VALUE: i32 = 2;
const PT_PEN_VALUE: i32 = 3;
const POINTER_FEEDBACK_DEFAULT_U32: u32 = 1;
const PEN_FLAG_NONE_U32: u32 = 0x0000_0000;
const PEN_FLAG_ERASER_U32: u32 = 0x0000_0004;
const PEN_MASK_PRESSURE_U32: u32 = 0x0000_0001;

#[repr(C)]
#[derive(Copy, Clone)]
union SyntheticPointerUnion {
    touch_info: POINTER_TOUCH_INFO,
    pen_info: POINTER_PEN_INFO,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct SyntheticPointerTypeInfo {
    pointer_type: u32,
    info: SyntheticPointerUnion,
}

type CreateSyntheticPointerDeviceFn = unsafe extern "system" fn(u32, u32, u32) -> *mut c_void;
type InjectSyntheticPointerInputFn =
    unsafe extern "system" fn(*mut c_void, *const SyntheticPointerTypeInfo, u32) -> i32;

#[derive(Copy, Clone)]
struct ContactSlot {
    active: bool,
    x: i32,
    y: i32,
    down_x: i32,
    down_y: i32,
    down_at: Option<Instant>,
    moved_past_slop: bool,
    is_shell_icon: bool,
}

const EMPTY_SLOT: ContactSlot = ContactSlot {
    active: false,
    x: 0,
    y: 0,
    down_x: 0,
    down_y: 0,
    down_at: None,
    moved_past_slop: false,
    is_shell_icon: false,
};

#[derive(Copy, Clone, Default)]
struct ActivePen {
    active: bool,
    x: i32,
    y: i32,
    pressure: u32,
    eraser: bool,
    mouse_fallback: bool,
}

struct PointerState {
    touch_ready: bool,
    contacts: [ContactSlot; MAX_TOUCH_CONTACTS],
    mouse_fallback: bool,
    mouse_slot: usize,
    mouse_down_pos: (i32, i32),
    mouse_drag_slop: bool,
    mouse_moved_past_slop: bool,
    ignore_slot: Option<usize>,
    last_tap: Option<(i32, i32, Instant)>,
    vscreen: (i32, i32, i32, i32),

    pen_probed: bool,
    create_synth_fn: Option<CreateSyntheticPointerDeviceFn>,
    inject_synth_fn: Option<InjectSyntheticPointerInputFn>,
    pen_device: usize,
    pen: ActivePen,

    last_inject_at: Option<Instant>,
    heartbeat_started: bool,
}

impl Default for PointerState {
    fn default() -> Self {
        Self {
            touch_ready: false,
            contacts: [EMPTY_SLOT; MAX_TOUCH_CONTACTS],
            mouse_fallback: false,
            mouse_slot: 0,
            mouse_down_pos: (0, 0),
            mouse_drag_slop: false,
            mouse_moved_past_slop: false,
            ignore_slot: None,
            last_tap: None,
            vscreen: (0, 0, 2559, 1599),
            pen_probed: false,
            create_synth_fn: None,
            inject_synth_fn: None,
            pen_device: 0,
            pen: ActivePen::default(),
            last_inject_at: None,
            heartbeat_started: false,
        }
    }
}

impl PointerState {
    fn active_count(&self) -> usize {
        self.contacts.iter().filter(|c| c.active).count()
    }

    fn refresh_vscreen(&mut self) {
        self.vscreen = virtual_screen_bounds();
    }
}

fn virtual_screen_bounds() -> (i32, i32, i32, i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        (vx, vy, vx + vw - 1, vy + vh - 1)
    }
}

fn get_window_class(hwnd: windows::Win32::Foundation::HWND) -> String {
    if hwnd.is_invalid() {
        return String::new();
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len > 0 {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        String::new()
    }
}

fn get_window_process_name(hwnd: windows::Win32::Foundation::HWND) -> String {
    if hwnd.is_invalid() {
        return String::new();
    }
    unsafe {
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return String::new();
        }
        let Ok(hproc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 260];
        let mut sz = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            hproc,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut sz,
        )
        .is_ok();
        let _ = CloseHandle(hproc);
        if ok && sz > 0 {
            String::from_utf16_lossy(&buf[..sz as usize]).to_lowercase()
        } else {
            String::new()
        }
    }
}

/// Detects Windows taskbar and taskbar overflow/shell tray surfaces where direct
/// mouse left-click works reliably on the first tap even while a maximized app window
/// holds foreground focus (avoiding Win11 XAML taskbar touch-focus swallow / edge gestures).
fn is_taskbar_window(x: i32, y: i32) -> bool {
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        if hwnd.is_invalid() {
            return false;
        }
        let cls = get_window_class(hwnd);
        let root = GetAncestor(hwnd, GA_ROOT);
        let root_cls = if !root.is_invalid() && root != hwnd {
            get_window_class(root)
        } else {
            cls.clone()
        };

        let is_tray_cls = |c: &str| {
            matches!(
                c,
                "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "MSTaskListWClass"
                    | "MSTaskSwWClass"
                    | "TrayNotifyWnd"
                    | "ReBarWindow32"
                    | "Start"
                    | "TopLevelWindowForOverflowXamlIsland"
            )
        };
        is_tray_cls(&cls) || is_tray_cls(&root_cls)
    }
}

/// Ported directly from verified RustDesk desktop/Coodesker touch handling:
/// detects Desktop/Explorer/Coodesker shell icon views so single-tap slop &
/// double-tap snapping work reliably on desktop icons without affecting normal apps.
fn is_desktop_or_shell_icon_window(x: i32, y: i32) -> bool {
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        if hwnd.is_invalid() {
            return false;
        }
        let cls = get_window_class(hwnd);
        let proc_path = get_window_process_name(hwnd);
        cls == "SysListView32"
            || cls == "DirectUIHWND"
            || cls == "SHELLDLL_DefView"
            || cls == "Progman"
            || cls == "WorkerW"
            || proc_path.contains("coodesker")
    }
}

fn is_chrome_ht(ht: isize) -> bool {
    // HTCAPTION(2), HTSYSMENU(3), HTMINBUTTON(8), HTMAXBUTTON(9),
    // HTLEFT..HTBOTTOMRIGHT(10..=17), HTCLOSE(20)
    matches!(ht, 2 | 3 | 8 | 9 | 10..=17 | 20)
}

fn query_ht(hwnd: windows::Win32::Foundation::HWND, x: i32, y: i32) -> isize {
    unsafe {
        let lparam = ((y as u16 as u32) << 16 | (x as u16 as u32)) as isize;
        let mut res: usize = 0;
        let ok = SendMessageTimeoutW(
            hwnd,
            WM_NCHITTEST,
            windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(lparam),
            SMTO_ABORTIFHUNG,
            15,
            Some(&mut res),
        );
        if ok.0 != 0 {
            res as isize
        } else {
            0
        }
    }
}

/// Detects window titlebars, resize edges, and caption buttons where mouse left-drag
/// behaves far more reliably than touch injection on Win32 windows.
fn is_non_client_chrome(x: i32, y: i32) -> bool {
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        if hwnd.is_invalid() {
            return false;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let check_hwnd = if !root.is_invalid() { root } else { hwnd };
        let mut rc = RECT::default();
        if GetWindowRect(check_hwnd, &mut rc).is_ok() {
            let near_top = y <= rc.top + 64;
            let near_edge = x <= rc.left + 14 || x >= rc.right - 14 || y >= rc.bottom - 14;
            if !near_top && !near_edge {
                return false;
            }
        }
        if is_chrome_ht(query_ht(hwnd, x, y)) {
            return true;
        }
        if !root.is_invalid() && root != hwnd && is_chrome_ht(query_ht(root, x, y)) {
            return true;
        }
        false
    }
}

fn make_touch_contact(
    vscreen: (i32, i32, i32, i32),
    pointer_id: u32,
    x: i32,
    y: i32,
    flags: POINTER_FLAGS,
) -> POINTER_TOUCH_INFO {
    let (vx, vy, max_x, max_y) = vscreen;
    let cx = x.clamp(vx, max_x);
    let cy = y.clamp(vy, max_y);
    let is_up = (flags.0 & POINTER_FLAG_UP.0) != 0;
    let rc = if is_up {
        RECT::default()
    } else {
        RECT {
            left: (cx - CONTACT_HALF_SIZE_PX).max(vx),
            top: (cy - CONTACT_HALF_SIZE_PX).max(vy),
            right: (cx + CONTACT_HALF_SIZE_PX).min(max_x),
            bottom: (cy + CONTACT_HALF_SIZE_PX).min(max_y),
        }
    };
    POINTER_TOUCH_INFO {
        pointerInfo: POINTER_INFO {
            pointerType: POINTER_INPUT_TYPE(PT_TOUCH_VALUE),
            pointerId: pointer_id,
            frameId: 0,
            pointerFlags: flags,
            sourceDevice: Default::default(),
            hwndTarget: Default::default(),
            ptPixelLocation: POINT { x: cx, y: cy },
            ptHimetricLocation: POINT::default(),
            ptPixelLocationRaw: POINT::default(),
            ptHimetricLocationRaw: POINT::default(),
            dwTime: 0,
            historyCount: 0,
            InputData: 0,
            dwKeyStates: 0,
            PerformanceCount: 0,
            ButtonChangeType: Default::default(),
        },
        touchFlags: 0,
        touchMask: if is_up {
            0
        } else {
            TOUCH_MASK_CONTACTAREA | TOUCH_MASK_ORIENTATION | TOUCH_MASK_PRESSURE
        },
        rcContact: rc,
        rcContactRaw: RECT::default(),
        orientation: if is_up { 0 } else { 90 },
        pressure: if is_up { 0 } else { 512 },
    }
}

fn make_pen_type_info(
    vscreen: (i32, i32, i32, i32),
    x: i32,
    y: i32,
    flags: POINTER_FLAGS,
    pressure: u32,
    eraser: bool,
) -> SyntheticPointerTypeInfo {
    let (vx, vy, max_x, max_y) = vscreen;
    let cx = x.clamp(vx, max_x);
    let cy = y.clamp(vy, max_y);
    let pen_info = POINTER_PEN_INFO {
        pointerInfo: POINTER_INFO {
            pointerType: POINTER_INPUT_TYPE(PT_PEN_VALUE),
            pointerId: 0,
            frameId: 0,
            pointerFlags: flags,
            sourceDevice: Default::default(),
            hwndTarget: Default::default(),
            ptPixelLocation: POINT { x: cx, y: cy },
            ptHimetricLocation: POINT::default(),
            ptPixelLocationRaw: POINT::default(),
            ptHimetricLocationRaw: POINT::default(),
            dwTime: 0,
            historyCount: 0,
            InputData: 0,
            dwKeyStates: 0,
            PerformanceCount: 0,
            ButtonChangeType: Default::default(),
        },
        penFlags: if eraser {
            PEN_FLAG_ERASER_U32
        } else {
            PEN_FLAG_NONE_U32
        },
        penMask: PEN_MASK_PRESSURE_U32,
        pressure: pressure.min(1024),
        rotation: 0,
        tiltX: 0,
        tiltY: 0,
    };
    SyntheticPointerTypeInfo {
        pointer_type: PT_PEN_VALUE as u32,
        info: SyntheticPointerUnion { pen_info },
    }
}

impl PointerState {
    fn ensure_touch_ready(&mut self) -> bool {
        if self.touch_ready {
            return true;
        }
        unsafe {
            match InitializeTouchInjection(MAX_TOUCH_CONTACTS as u32, TOUCH_FEEDBACK_DEFAULT) {
                Ok(()) => {
                    self.touch_ready = true;
                    log::info!("Windows native touch injection initialized (10 contacts)");
                    return true;
                }
                Err(e) => {
                    log::warn!("InitializeTouchInjection failed: {e}");
                }
            }
        }
        false
    }

    fn probe_pen_apis(&mut self) {
        if self.pen_probed {
            return;
        }
        self.pen_probed = true;
        unsafe {
            if let Ok(hmod) = GetModuleHandleW(w!("user32.dll")) {
                let p_create = GetProcAddress(hmod, s!("CreateSyntheticPointerDevice"));
                let p_inject = GetProcAddress(hmod, s!("InjectSyntheticPointerInput"));
                if let (Some(c), Some(i)) = (p_create, p_inject) {
                    self.create_synth_fn = Some(std::mem::transmute(c));
                    self.inject_synth_fn = Some(std::mem::transmute(i));
                }
            }
        }
    }

    fn ensure_pen_ready(&mut self) -> bool {
        self.probe_pen_apis();
        if self.pen_device == 0 {
            if let Some(create_fn) = self.create_synth_fn {
                let dev = unsafe { create_fn(PT_PEN_VALUE as u32, 1, POINTER_FEEDBACK_DEFAULT_U32) };
                if !dev.is_null() {
                    self.pen_device = dev as usize;
                    log::info!("Windows native Ink pen device initialized (PT_PEN)");
                }
            }
        }
        self.pen_device != 0 && self.inject_synth_fn.is_some()
    }

    /// Atomically injects all active touch contacts (matches RustDesk `inject_frame`).
    fn inject_frame(
        &mut self,
        changed: Option<(usize, POINTER_FLAGS)>,
        allow_reinit: bool,
    ) -> bool {
        if !self.ensure_touch_ready() {
            return false;
        }
        let vscreen = self.vscreen;
        let mut batch = Vec::with_capacity(MAX_TOUCH_CONTACTS);
        for slot in 0..MAX_TOUCH_CONTACTS {
            if let Some((cslot, cflags)) = changed {
                if cslot == slot {
                    let c = self.contacts[slot];
                    batch.push(make_touch_contact(vscreen, slot as u32, c.x, c.y, cflags));
                    continue;
                }
            }
            let c = self.contacts[slot];
            if c.active {
                batch.push(make_touch_contact(
                    vscreen,
                    slot as u32,
                    c.x,
                    c.y,
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                ));
            }
        }
        if batch.is_empty() {
            return true;
        }

        let res = unsafe { InjectTouchInput(&batch) };
        if res.is_ok() {
            self.last_inject_at = Some(Instant::now());
            return true;
        }
        if let Err(e) = res {
            let detail: Vec<String> = batch
                .iter()
                .map(|c| {
                    format!(
                        "id={} ({},{}) flags=0x{:X}",
                        c.pointerInfo.pointerId,
                        c.pointerInfo.ptPixelLocation.x,
                        c.pointerInfo.ptPixelLocation.y,
                        c.pointerInfo.pointerFlags.0
                    )
                })
                .collect();
            log::warn!(
                "InjectTouchInput failed ({} contacts [{}], reinit={allow_reinit}): {e}",
                batch.len(),
                detail.join("; ")
            );
        }

        if allow_reinit {
            self.touch_ready = false;
            if self.ensure_touch_ready() {
                if unsafe { InjectTouchInput(&batch).is_ok() } {
                    self.last_inject_at = Some(Instant::now());
                    return true;
                }
            }
        }
        false
    }

    fn inject_pen_frame(
        &mut self,
        x: i32,
        y: i32,
        flags: POINTER_FLAGS,
        pressure: u32,
        eraser: bool,
        allow_reinit: bool,
    ) -> bool {
        if !self.ensure_pen_ready() {
            return false;
        }
        let Some(inject_fn) = self.inject_synth_fn else {
            return false;
        };
        let info = make_pen_type_info(self.vscreen, x, y, flags, pressure, eraser);
        let ok = unsafe { inject_fn(self.pen_device as *mut c_void, &info, 1) != 0 };
        if ok {
            self.last_inject_at = Some(Instant::now());
            return true;
        }
        if allow_reinit {
            self.pen_device = 0;
            if self.ensure_pen_ready() {
                let ok2 = unsafe { inject_fn(self.pen_device as *mut c_void, &info, 1) != 0 };
                if ok2 {
                    self.last_inject_at = Some(Instant::now());
                    return true;
                }
            }
        }
        false
    }
}

pub struct WinInputEngine {
    pressed_keys: Mutex<HashSet<u16>>,
    pointer: Arc<Mutex<PointerState>>,
}

impl WinInputEngine {
    pub fn new() -> Self {
        Self {
            pressed_keys: Mutex::new(HashSet::new()),
            pointer: Arc::new(Mutex::new(PointerState::default())),
        }
    }

    fn ensure_heartbeat(&self) {
        let mut st = self.pointer.lock().unwrap();
        if st.heartbeat_started {
            return;
        }
        st.heartbeat_started = true;
        drop(st);

        let shared = self.pointer.clone();
        let _ = std::thread::Builder::new()
            .name("zhichi-touch-heartbeat".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(30));
                crate::service::sync_thread_to_input_desktop_throttled();
                let mut st = shared.lock().unwrap();
                let active = st.active_count() > 0 || st.pen.active;
                if !active {
                    continue;
                }
                let stale = st
                    .last_inject_at
                    .map(|t| t.elapsed() >= Duration::from_millis(45))
                    .unwrap_or(true);
                if !stale {
                    continue;
                }
                if st.active_count() > 0 {
                    let _ = st.inject_frame(None, false);
                }
                if st.pen.active {
                    let pen = st.pen;
                    let _ = st.inject_pen_frame(
                        pen.x,
                        pen.y,
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                        pen.pressure,
                        pen.eraser,
                        false,
                    );
                }
            });
    }

    pub fn mouse_move_relative(&self, dx: i16, dy: i16) {
        crate::service::sync_thread_to_input_desktop_throttled();
        if dx == 0 && dy == 0 {
            return;
        }
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: dx as i32,
                    dy: dy as i32,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: ZHICHI_INPUT_EXTRA_INFO,
                },
            },
        };
        unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn mouse_move_absolute(&self, x: i32, y: i32) {
        crate::service::sync_thread_to_input_desktop_throttled();
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            let nx = (((x - vx) as f64 / vw as f64) * 65535.0).round() as i32;
            let ny = (((y - vy) as f64 / vh as f64) * 65535.0).round() as i32;
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: nx.clamp(0, 65535),
                        dy: ny.clamp(0, 65535),
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        time: 0,
                        dwExtraInfo: ZHICHI_INPUT_EXTRA_INFO,
                    },
                },
            };
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn mouse_button(&self, button: MouseButtonKind, down: bool) {
        crate::service::sync_thread_to_input_desktop_throttled();
        let (flags, data) = match (button, down) {
            (MouseButtonKind::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (MouseButtonKind::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (MouseButtonKind::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseButtonKind::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (MouseButtonKind::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseButtonKind::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (MouseButtonKind::Back, true) => (MOUSEEVENTF_XDOWN, XBUTTON1 as u32),
            (MouseButtonKind::Back, false) => (MOUSEEVENTF_XUP, XBUTTON1 as u32),
            (MouseButtonKind::Forward, true) => (MOUSEEVENTF_XDOWN, XBUTTON2 as u32),
            (MouseButtonKind::Forward, false) => (MOUSEEVENTF_XUP, XBUTTON2 as u32),
        };
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: ZHICHI_INPUT_EXTRA_INFO,
                },
            },
        };
        unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn mouse_wheel(&self, dx: i16, dy: i16) {
        crate::service::sync_thread_to_input_desktop_throttled();
        let mut inputs = Vec::with_capacity(2);
        if dy != 0 {
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: (dy as i32) as u32,
                        dwFlags: MOUSEEVENTF_WHEEL,
                        time: 0,
                        dwExtraInfo: ZHICHI_INPUT_EXTRA_INFO,
                    },
                },
            });
        }
        if dx != 0 {
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: (dx as i32) as u32,
                        dwFlags: MOUSEEVENTF_HWHEEL,
                        time: 0,
                        dwExtraInfo: ZHICHI_INPUT_EXTRA_INFO,
                    },
                },
            });
        }
        if !inputs.is_empty() {
            unsafe {
                SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            }
        }
    }

    pub fn key_event(&self, usb_hid: u16, down: bool) {
        crate::service::sync_thread_to_input_desktop_throttled();
        let mut pressed = self.pressed_keys.lock().unwrap();
        if down {
            pressed.insert(usb_hid);
            let has_ctrl = pressed.contains(&0xE0) || pressed.contains(&0xE4);
            let has_shift = pressed.contains(&0xE1) || pressed.contains(&0xE5);
            if usb_hid == 0x29 && has_ctrl && has_shift {
                let _ = std::process::Command::new("taskmgr.exe").spawn();
            }
        } else {
            pressed.remove(&usb_hid);
        }
        drop(pressed);

        let Some((scancode, extended)) = usb_hid_to_win_scancode(usb_hid) else {
            return;
        };
        let mut flags = KEYEVENTF_SCANCODE;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: scancode,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: ZHICHI_INPUT_EXTRA_INFO,
                },
            },
        };
        unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn touch_event(&self, slot_u8: u8, phase: TouchPhase, x: i32, y: i32) {
        crate::service::sync_thread_to_input_desktop_throttled();
        LAST_REMOTE_TOUCH_MS.store(now_unix_ms(), Ordering::Relaxed);
        let slot = (slot_u8 as usize).min(MAX_TOUCH_CONTACTS - 1);
        self.ensure_heartbeat();

        match phase {
            TouchPhase::Down => self.touch_down(slot, x, y),
            TouchPhase::Move => self.touch_move(slot, x, y),
            TouchPhase::Up | TouchPhase::Cancel => self.touch_up(slot, x, y, phase == TouchPhase::Cancel),
        }
    }

    fn touch_down(&self, slot: usize, x: i32, y: i32) {
        let mut st = self.pointer.lock().unwrap();
        st.refresh_vscreen();
        if st.ignore_slot == Some(slot) {
            st.ignore_slot = None;
        }
        if st.mouse_fallback {
            if slot == st.mouse_slot {
                st.mouse_fallback = false;
                drop(st);
                self.mouse_button(MouseButtonKind::Left, false);
                st = self.pointer.lock().unwrap();
            } else {
                return;
            }
        }

        if st.contacts[slot].active {
            let _ = st.inject_frame(Some((slot, POINTER_FLAG_UP)), false);
            st.contacts[slot] = EMPTY_SLOT;
        }

        let active_before = st.active_count();
        let mut tx = x;
        let mut ty = y;
        let mut is_shell_icon = false;

        if active_before == 0 {
            let on_taskbar = is_taskbar_window(x, y);
            if on_taskbar || is_non_client_chrome(x, y) {
                st.last_tap = None;
                st.mouse_fallback = true;
                st.mouse_slot = slot;
                st.mouse_down_pos = (x, y);
                st.mouse_drag_slop = on_taskbar;
                st.mouse_moved_past_slop = !on_taskbar;
                drop(st);
                self.mouse_move_absolute(x, y);
                self.mouse_button(MouseButtonKind::Left, true);
                return;
            }

            is_shell_icon = is_desktop_or_shell_icon_window(x, y);
            if is_shell_icon {
                let mut snapped = false;
                if let Some((px, py, prev_up_at)) = st.last_tap.take() {
                    if prev_up_at.elapsed() <= Duration::from_millis(DOUBLE_TAP_WINDOW_MS)
                        && (x - px).abs() <= DOUBLE_TAP_SNAP_PX
                        && (y - py).abs() <= DOUBLE_TAP_SNAP_PX
                    {
                        tx = px;
                        ty = py;
                        snapped = true;
                    }
                }
                if snapped {
                    st.ignore_slot = Some(slot);
                    st.last_tap = None;
                    drop(st);
                    // Reliable desktop / Coodesker icon double-click
                    self.mouse_move_absolute(tx, ty);
                    self.mouse_button(MouseButtonKind::Left, true);
                    self.mouse_button(MouseButtonKind::Left, false);
                    std::thread::sleep(Duration::from_millis(25));
                    self.mouse_button(MouseButtonKind::Left, true);
                    self.mouse_button(MouseButtonKind::Left, false);
                    return;
                }
            } else {
                st.last_tap = None;
            }
        } else {
            st.last_tap = None;
            for c in st.contacts.iter_mut() {
                if c.active {
                    c.moved_past_slop = true;
                }
            }
        }

        st.contacts[slot].x = tx;
        st.contacts[slot].y = ty;
        let ok = st.inject_frame(
            Some((
                slot,
                POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
            )),
            active_before == 0,
        );
        if ok {
            let now = Instant::now();
            st.contacts[slot] = ContactSlot {
                active: true,
                x: tx,
                y: ty,
                down_x: tx,
                down_y: ty,
                down_at: if is_shell_icon && active_before == 0 {
                    Some(now)
                } else {
                    None
                },
                moved_past_slop: !is_shell_icon || active_before > 0,
                is_shell_icon,
            };
        } else if active_before == 0 {
            // Fallback to mouse click if touch injection fails on a privileged window
            st.mouse_fallback = true;
            st.mouse_slot = slot;
            drop(st);
            self.mouse_move_absolute(tx, ty);
            self.mouse_button(MouseButtonKind::Left, true);
        }
    }

    fn touch_move(&self, slot: usize, x: i32, y: i32) {
        let mut st = self.pointer.lock().unwrap();
        if st.ignore_slot == Some(slot) {
            return;
        }
        if st.mouse_fallback {
            if slot == st.mouse_slot {
                if st.mouse_drag_slop && !st.mouse_moved_past_slop {
                    let (dx0, dy0) = st.mouse_down_pos;
                    if (x - dx0).abs() <= SHELL_HOLD_SLOP_PX && (y - dy0).abs() <= SHELL_HOLD_SLOP_PX
                    {
                        return;
                    }
                    st.mouse_moved_past_slop = true;
                }
                drop(st);
                self.mouse_move_absolute(x, y);
            }
            return;
        }
        if !st.contacts[slot].active {
            st.refresh_vscreen();
            let active_before = st.active_count();
            st.contacts[slot].x = x;
            st.contacts[slot].y = y;
            if st.inject_frame(
                Some((
                    slot,
                    POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                )),
                active_before == 0,
            ) {
                st.contacts[slot] = ContactSlot {
                    active: true,
                    x,
                    y,
                    down_x: x,
                    down_y: y,
                    down_at: None,
                    moved_past_slop: true,
                    is_shell_icon: false,
                };
            }
            return;
        }

        if !st.contacts[slot].moved_past_slop {
            if (x - st.contacts[slot].down_x).abs() <= SHELL_HOLD_SLOP_PX
                && (y - st.contacts[slot].down_y).abs() <= SHELL_HOLD_SLOP_PX
            {
                return;
            }
            st.contacts[slot].moved_past_slop = true;
        }

        st.contacts[slot].x = x;
        st.contacts[slot].y = y;
        let _ = st.inject_frame(
            Some((
                slot,
                POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
            )),
            false,
        );
    }

    fn touch_up(&self, slot: usize, x: i32, y: i32, canceled: bool) {
        let mut st = self.pointer.lock().unwrap();
        if st.ignore_slot == Some(slot) {
            st.ignore_slot = None;
            return;
        }
        if st.mouse_fallback {
            if slot == st.mouse_slot {
                let (ux, uy) = if st.mouse_drag_slop && !st.mouse_moved_past_slop {
                    st.mouse_down_pos
                } else {
                    (x, y)
                };
                st.mouse_fallback = false;
                st.mouse_drag_slop = false;
                st.mouse_moved_past_slop = false;
                drop(st);
                self.mouse_move_absolute(ux, uy);
                self.mouse_button(MouseButtonKind::Left, false);
            }
            return;
        }
        if st.contacts[slot].active {
            let active_count = st.active_count();
            let c = st.contacts[slot];
            let (ux, uy) = if c.is_shell_icon && !c.moved_past_slop {
                (c.down_x, c.down_y)
            } else {
                (x, y)
            };
            st.contacts[slot].x = ux;
            st.contacts[slot].y = uy;
            let flags = if canceled {
                POINTER_FLAG_UP | POINTER_FLAG_CANCELED
            } else {
                POINTER_FLAG_UP
            };
            let _ = st.inject_frame(Some((slot, flags)), false);
            if !canceled
                && c.is_shell_icon
                && active_count == 1
                && (x - c.down_x).abs() <= 20
                && (y - c.down_y).abs() <= 20
                && c.down_at
                    .map(|d| d.elapsed() <= Duration::from_millis(450))
                    .unwrap_or(false)
            {
                st.last_tap = Some((ux, uy, Instant::now()));
            }
            st.contacts[slot] = EMPTY_SLOT;
            if st.active_count() == 0 && !st.pen.active {
                st.last_inject_at = None;
            }
        }
    }

    pub fn pen_event(&self, phase: TouchPhase, flags: u8, x: i32, y: i32, pressure: u16) {
        self.ensure_heartbeat();
        let eraser = (flags & 0x01) != 0;
        let p = (pressure as u32).min(1024);

        let mut st = self.pointer.lock().unwrap();
        st.refresh_vscreen();

        match phase {
            TouchPhase::Down => {
                if st.pen.mouse_fallback {
                    st.pen.mouse_fallback = false;
                    drop(st);
                    self.mouse_button(MouseButtonKind::Left, false);
                    st = self.pointer.lock().unwrap();
                }
                if st.pen.active {
                    let prev = st.pen;
                    let _ = st.inject_pen_frame(prev.x, prev.y, POINTER_FLAG_UP, 0, prev.eraser, false);
                    st.pen.active = false;
                }
                if is_non_client_chrome(x, y) {
                    st.pen.mouse_fallback = true;
                    drop(st);
                    self.mouse_move_absolute(x, y);
                    self.mouse_button(MouseButtonKind::Left, true);
                    return;
                }
                if st.inject_pen_frame(
                    x,
                    y,
                    POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                    p.max(1),
                    eraser,
                    true,
                ) {
                    st.pen = ActivePen {
                        active: true,
                        x,
                        y,
                        pressure: p.max(1),
                        eraser,
                        mouse_fallback: false,
                    };
                    return;
                }
                st.pen.mouse_fallback = true;
                drop(st);
                self.mouse_move_absolute(x, y);
                self.mouse_button(MouseButtonKind::Left, true);
            }
            TouchPhase::Move => {
                if st.pen.mouse_fallback {
                    drop(st);
                    self.mouse_move_absolute(x, y);
                    return;
                }
                let was_active = st.pen.active;
                let ptr_flags = if was_active {
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                } else {
                    POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                };
                if st.inject_pen_frame(x, y, ptr_flags, p.max(1), eraser, !was_active) {
                    st.pen = ActivePen {
                        active: true,
                        x,
                        y,
                        pressure: p.max(1),
                        eraser,
                        mouse_fallback: false,
                    };
                }
            }
            TouchPhase::Up | TouchPhase::Cancel => {
                if st.pen.mouse_fallback {
                    st.pen.mouse_fallback = false;
                    drop(st);
                    self.mouse_move_absolute(x, y);
                    self.mouse_button(MouseButtonKind::Left, false);
                    return;
                }
                if st.pen.active {
                    let up_flags = if phase == TouchPhase::Cancel {
                        POINTER_FLAG_UP | POINTER_FLAG_CANCELED
                    } else {
                        POINTER_FLAG_UP
                    };
                    let _ = st.inject_pen_frame(x, y, up_flags, 0, eraser, false);
                    st.pen = ActivePen::default();
                    if st.active_count() == 0 {
                        st.last_inject_at = None;
                    }
                }
            }
        }
    }

    pub fn release_all(&self) {
        let keys: Vec<u16> = self.pressed_keys.lock().unwrap().drain().collect();
        for hid in keys {
            self.key_event(hid, false);
        }

        let mut st = self.pointer.lock().unwrap();
        let need_mouse_up = st.mouse_fallback || st.pen.mouse_fallback;
        st.mouse_fallback = false;
        st.pen.mouse_fallback = false;
        st.ignore_slot = None;
        st.last_tap = None;

        if st.active_count() > 0 {
            let vscreen = st.vscreen;
            let mut batch = Vec::new();
            for slot in 0..MAX_TOUCH_CONTACTS {
                if st.contacts[slot].active {
                    let c = st.contacts[slot];
                    batch.push(make_touch_contact(vscreen, slot as u32, c.x, c.y, POINTER_FLAG_UP));
                    st.contacts[slot] = EMPTY_SLOT;
                }
            }
            if !batch.is_empty() {
                unsafe {
                    let _ = InjectTouchInput(&batch);
                }
            }
        }
        if st.pen.active {
            let pen = st.pen;
            st.pen = ActivePen::default();
            let _ = st.inject_pen_frame(pen.x, pen.y, POINTER_FLAG_UP, 0, pen.eraser, false);
        }
        st.last_inject_at = None;
        drop(st);

        if need_mouse_up {
            self.mouse_button(MouseButtonKind::Left, false);
        }
    }
}

pub fn run_touch_self_test() -> anyhow::Result<()> {
    unsafe {
        InitializeTouchInjection(MAX_TOUCH_CONTACTS as u32, TOUCH_FEEDBACK_DEFAULT)
            .map_err(|e| anyhow::anyhow!("InitializeTouchInjection: {e}"))?;
        let vs = virtual_screen_bounds();
        let down = make_touch_contact(
            vs,
            0,
            600,
            600,
            POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
        );
        let r_down = InjectTouchInput(&[down]);
        std::thread::sleep(Duration::from_millis(20));
        let up_mask7 = make_touch_contact(vs, 0, 600, 600, POINTER_FLAG_UP);
        let r_up7 = InjectTouchInput(&[up_mask7]);

        std::thread::sleep(Duration::from_millis(40));
        let r_down2 = InjectTouchInput(&[down]);
        std::thread::sleep(Duration::from_millis(20));
        let mut up_mask0 = make_touch_contact(vs, 0, 600, 600, POINTER_FLAG_UP);
        up_mask0.touchMask = 0;
        up_mask0.rcContact = RECT::default();
        up_mask0.orientation = 0;
        up_mask0.pressure = 0;
        let r_up0 = InjectTouchInput(&[up_mask0]);

        std::thread::sleep(Duration::from_millis(40));
        let r_down3 = InjectTouchInput(&[down]);
        std::thread::sleep(Duration::from_millis(20));
        let r_up_xt = std::thread::spawn(move || {
            let mut u = make_touch_contact(vs, 0, 600, 600, POINTER_FLAG_UP);
            u.touchMask = 0;
            u.rcContact = RECT::default();
            u.orientation = 0;
            u.pressure = 0;
            InjectTouchInput(&[u])
        })
        .join()
        .unwrap();

        let tray_hit = is_taskbar_window(1280, vs.3 - 10);
        log::info!(
            "TOUCH_TEST: vs={vs:?} tray_hit={tray_hit} | down1={r_down:?} up_mask7={r_up7:?} | down2={r_down2:?} up_mask0={r_up0:?} | down3={r_down3:?} up_xt={r_up_xt:?}"
        );
    }
    Ok(())
}
