use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{s, w};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::Input::Pointer::{
    InitializeTouchInjection, InjectTouchInput, POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN,
    POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE,
    POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO, TOUCH_FEEDBACK_DEFAULT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, POINTER_INPUT_TYPE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, TOUCH_MASK_CONTACTAREA, TOUCH_MASK_ORIENTATION,
    TOUCH_MASK_PRESSURE, XBUTTON1, XBUTTON2,
};
use zhichi_proto::{MouseButtonKind, TouchPhase};

use crate::hid::usb_hid_to_win_scancode;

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

#[derive(Debug, Clone, Copy)]
struct ActiveTouch {
    x: i32,
    y: i32,
}

#[derive(Debug, Clone, Copy, Default)]
struct ActivePen {
    active: bool,
    x: i32,
    y: i32,
    pressure: u32,
    eraser: bool,
}

struct PointerState {
    touch_ready: bool,
    touches: HashMap<u8, ActiveTouch>,
    pen_probed: bool,
    create_synth_fn: Option<CreateSyntheticPointerDeviceFn>,
    inject_synth_fn: Option<InjectSyntheticPointerInputFn>,
    pen_device: usize, // HSYNTHETICPOINTERDEVICE stored as usize for Send
    pen: ActivePen,
    last_inject_at: Option<Instant>,
    heartbeat_started: bool,
}

impl Default for PointerState {
    fn default() -> Self {
        Self {
            touch_ready: false,
            touches: HashMap::new(),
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

fn virtual_screen_bounds() -> (i32, i32, i32, i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        (vx, vy, vx + vw - 1, vy + vh - 1)
    }
}

fn make_touch_contact(
    vscreen: (i32, i32, i32, i32),
    id: u8,
    x: i32,
    y: i32,
    flags: windows::Win32::UI::Input::Pointer::POINTER_FLAGS,
) -> POINTER_TOUCH_INFO {
    let (vx, vy, max_x, max_y) = vscreen;
    let cx = x.clamp(vx, max_x);
    let cy = y.clamp(vy, max_y);
    let rc = RECT {
        left: (cx - 2).max(vx),
        top: (cy - 2).max(vy),
        right: (cx + 2).min(max_x),
        bottom: (cy + 2).min(max_y),
    };
    POINTER_TOUCH_INFO {
        pointerInfo: POINTER_INFO {
            pointerType: POINTER_INPUT_TYPE(PT_TOUCH_VALUE),
            pointerId: id as u32,
            frameId: 0,
            pointerFlags: flags,
            sourceDevice: Default::default(),
            hwndTarget: Default::default(),
            ptPixelLocation: POINT { x: cx, y: cy },
            ptHimetricLocation: POINT::default(),
            // MSDN: ptPixelLocationRaw & rcContactRaw MUST be zero for InjectTouchInput
            // or Windows rejects every contact with ERROR_INVALID_PARAMETER (87).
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
        touchMask: TOUCH_MASK_CONTACTAREA | TOUCH_MASK_ORIENTATION | TOUCH_MASK_PRESSURE,
        rcContact: rc,
        rcContactRaw: RECT::default(),
        orientation: 90,
        pressure: 512,
    }
}

fn make_pen_type_info(
    vscreen: (i32, i32, i32, i32),
    x: i32,
    y: i32,
    flags: windows::Win32::UI::Input::Pointer::POINTER_FLAGS,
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
            if InitializeTouchInjection(10, TOUCH_FEEDBACK_DEFAULT).is_ok() {
                self.touch_ready = true;
                return true;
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
                }
            }
        }
        self.pen_device != 0 && self.inject_synth_fn.is_some()
    }

    fn inject_touch_frame(
        &mut self,
        target: Option<(u8, TouchPhase, i32, i32)>,
        allow_reinit: bool,
    ) -> bool {
        if !self.ensure_touch_ready() || self.touches.is_empty() {
            return false;
        }
        let vscreen = virtual_screen_bounds();
        let mut contacts = Vec::with_capacity(self.touches.len());
        for (&id, &pt) in self.touches.iter() {
            let (flags, px, py) = match target {
                Some((t_id, phase, tx, ty)) if t_id == id => {
                    let f = match phase {
                        TouchPhase::Down => {
                            POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                        }
                        TouchPhase::Move => {
                            POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                        }
                        TouchPhase::Up => POINTER_FLAG_UP,
                        TouchPhase::Cancel => POINTER_FLAG_UP | POINTER_FLAG_CANCELED,
                    };
                    (f, tx, ty)
                }
                _ => (
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                    pt.x,
                    pt.y,
                ),
            };
            contacts.push(make_touch_contact(vscreen, id, px, py, flags));
        }

        let res = unsafe { InjectTouchInput(&contacts) };
        if res.is_ok() {
            self.last_inject_at = Some(Instant::now());
            return true;
        }
        if let Err(e) = res {
            log::warn!("InjectTouchInput failed ({} contacts): {e}", contacts.len());
        }

        if allow_reinit {
            // Re-initialize after desktop switch / UAC / lock screen recovery
            self.touch_ready = false;
            if self.ensure_touch_ready() {
                if unsafe { InjectTouchInput(&contacts).is_ok() } {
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
        flags: windows::Win32::UI::Input::Pointer::POINTER_FLAGS,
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
        let vscreen = virtual_screen_bounds();
        let info = make_pen_type_info(vscreen, x, y, flags, pressure, eraser);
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

    /// Background 30ms heartbeat thread keeps held touch & pen contacts alive
    /// so Windows does not time out long-press gestures (right-click, drag-select).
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
                let mut st = shared.lock().unwrap();
                let active = !st.touches.is_empty() || st.pen.active;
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
                if !st.touches.is_empty() {
                    let _ = st.inject_touch_frame(None, false);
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
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn mouse_move_absolute(&self, x: i32, y: i32) {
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
                        dwExtraInfo: 0,
                    },
                },
            };
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn mouse_button(&self, button: MouseButtonKind, down: bool) {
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
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn mouse_wheel(&self, dx: i16, dy: i16) {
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
                        dwExtraInfo: 0,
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
                        dwExtraInfo: 0,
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
        let mut pressed = self.pressed_keys.lock().unwrap();
        if down {
            pressed.insert(usb_hid);
            // Ctrl + Shift + Esc -> reliably launch Task Manager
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
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn touch_event(&self, slot: u8, phase: TouchPhase, x: i32, y: i32) {
        self.ensure_heartbeat();
        let mut st = self.pointer.lock().unwrap();
        if !st.ensure_touch_ready() {
            drop(st);
            self.mouse_move_absolute(x, y);
            match phase {
                TouchPhase::Down => self.mouse_button(MouseButtonKind::Left, true),
                TouchPhase::Up | TouchPhase::Cancel => {
                    self.mouse_button(MouseButtonKind::Left, false)
                }
                TouchPhase::Move => {}
            }
            return;
        }

        match phase {
            TouchPhase::Down => {
                st.touches.insert(slot, ActiveTouch { x, y });
            }
            TouchPhase::Move => {
                st.touches.insert(slot, ActiveTouch { x, y });
            }
            TouchPhase::Up | TouchPhase::Cancel => {
                if !st.touches.contains_key(&slot) {
                    return;
                }
            }
        }

        let ok = st.inject_touch_frame(Some((slot, phase, x, y)), true);
        if matches!(phase, TouchPhase::Up | TouchPhase::Cancel) {
            st.touches.remove(&slot);
        }
        if !ok {
            // Safety fallback to absolute mouse if Windows refuses touch injection (e.g. elevated UAC window)
            drop(st);
            self.mouse_move_absolute(x, y);
            match phase {
                TouchPhase::Down => self.mouse_button(MouseButtonKind::Left, true),
                TouchPhase::Up | TouchPhase::Cancel => {
                    self.mouse_button(MouseButtonKind::Left, false)
                }
                TouchPhase::Move => {}
            }
        }
    }

    pub fn pen_event(&self, phase: TouchPhase, flags: u8, x: i32, y: i32, pressure: u16) {
        self.ensure_heartbeat();
        let eraser = (flags & 0x01) != 0;
        let p = (pressure as u32).min(1024);

        let mut st = self.pointer.lock().unwrap();
        if st.ensure_pen_ready() {
            let ptr_flags = match phase {
                TouchPhase::Down => {
                    st.pen = ActivePen {
                        active: true,
                        x,
                        y,
                        pressure: p.max(1),
                        eraser,
                    };
                    POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                }
                TouchPhase::Move => {
                    st.pen = ActivePen {
                        active: true,
                        x,
                        y,
                        pressure: p.max(1),
                        eraser,
                    };
                    POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                }
                TouchPhase::Up => {
                    st.pen.active = false;
                    POINTER_FLAG_UP
                }
                TouchPhase::Cancel => {
                    st.pen.active = false;
                    POINTER_FLAG_UP | POINTER_FLAG_CANCELED
                }
            };
            if st.inject_pen_frame(x, y, ptr_flags, p, eraser, true) {
                return;
            }
        }
        drop(st);

        // Fallback to absolute mouse if synthetic pen device is unavailable
        self.mouse_move_absolute(x, y);
        match phase {
            TouchPhase::Down => self.mouse_button(MouseButtonKind::Left, true),
            TouchPhase::Up | TouchPhase::Cancel => self.mouse_button(MouseButtonKind::Left, false),
            TouchPhase::Move => {}
        }
    }

    pub fn release_all(&self) {
        let keys: Vec<u16> = self.pressed_keys.lock().unwrap().drain().collect();
        for hid in keys {
            self.key_event(hid, false);
        }

        let mut st = self.pointer.lock().unwrap();
        if !st.touches.is_empty() {
            let vscreen = virtual_screen_bounds();
            let contacts: Vec<POINTER_TOUCH_INFO> = st
                .touches
                .drain()
                .map(|(id, pt)| make_touch_contact(vscreen, id, pt.x, pt.y, POINTER_FLAG_UP))
                .collect();
            unsafe {
                let _ = InjectTouchInput(&contacts);
            }
        }
        if st.pen.active {
            let pen = st.pen;
            st.pen.active = false;
            let _ = st.inject_pen_frame(pen.x, pen.y, POINTER_FLAG_UP, 0, pen.eraser, false);
        }
    }
}
