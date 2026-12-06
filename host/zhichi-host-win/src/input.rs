use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VIRTUAL_KEY,
};
use windows::Win32::UI::Input::Pointer::{
    InitializeTouchInjection, InjectTouchInput, POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN,
    POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE, POINTER_FLAG_NONE, POINTER_FLAG_UP,
    POINTER_FLAG_UPDATE, POINTER_INFO, POINTER_TOUCH_INFO, TOUCH_FEEDBACK_DEFAULT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, POINTER_INPUT_TYPE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, TOUCH_MASK_CONTACTAREA, TOUCH_MASK_ORIENTATION,
    TOUCH_MASK_PRESSURE, XBUTTON1, XBUTTON2,
};
use zhichi_proto::{MouseButtonKind, TouchPhase};

use crate::hid::usb_hid_to_win_scancode;

const PT_TOUCH_VALUE: i32 = 2;

#[derive(Debug, Clone, Copy)]
struct ActiveTouch {
    x: i32,
    y: i32,
}

pub struct WinInputEngine {
    pressed_keys: Mutex<HashSet<u16>>,
    touch_ready: Mutex<bool>,
    touches: Mutex<HashMap<u8, ActiveTouch>>,
}

impl WinInputEngine {
    pub fn new() -> Self {
        Self {
            pressed_keys: Mutex::new(HashSet::new()),
            touch_ready: Mutex::new(false),
            touches: Mutex::new(HashMap::new()),
        }
    }

    fn ensure_touch_initialized(&self) -> bool {
        let mut ready = self.touch_ready.lock().unwrap();
        if *ready {
            return true;
        }
        unsafe {
            if InitializeTouchInjection(10, TOUCH_FEEDBACK_DEFAULT).is_ok() {
                *ready = true;
                return true;
            }
        }
        false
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
        if !self.ensure_touch_initialized() {
            // Fallback to mouse click if touch injection is unavailable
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

        let mut map = self.touches.lock().unwrap();
        match phase {
            TouchPhase::Down => {
                map.insert(slot, ActiveTouch { x, y });
            }
            TouchPhase::Move => {
                map.insert(slot, ActiveTouch { x, y });
            }
            TouchPhase::Up | TouchPhase::Cancel => {
                if !map.contains_key(&slot) {
                    return;
                }
            }
        }

        let mut contacts = Vec::with_capacity(map.len());
        for (&id, &pt) in map.iter() {
            let is_target = id == slot;
            let flags = if is_target {
                match phase {
                    TouchPhase::Down => {
                        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    }
                    TouchPhase::Move => {
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
                    }
                    TouchPhase::Up => POINTER_FLAG_UP,
                    TouchPhase::Cancel => POINTER_FLAG_UP | POINTER_FLAG_CANCELED,
                }
            } else {
                POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
            };
            let px = if is_target { x } else { pt.x };
            let py = if is_target { y } else { pt.y };
            contacts.push(POINTER_TOUCH_INFO {
                pointerInfo: POINTER_INFO {
                    pointerType: POINTER_INPUT_TYPE(PT_TOUCH_VALUE),
                    pointerId: id as u32 + 1,
                    frameId: 0,
                    pointerFlags: flags,
                    sourceDevice: Default::default(),
                    hwndTarget: Default::default(),
                    ptPixelLocation: POINT { x: px, y: py },
                    ptHimetricLocation: POINT::default(),
                    ptPixelLocationRaw: POINT { x: px, y: py },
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
                rcContact: windows::Win32::Foundation::RECT {
                    left: px - 2,
                    top: py - 2,
                    right: px + 2,
                    bottom: py + 2,
                },
                rcContactRaw: windows::Win32::Foundation::RECT {
                    left: px - 2,
                    top: py - 2,
                    right: px + 2,
                    bottom: py + 2,
                },
                orientation: 90,
                pressure: 512,
            });
        }

        if matches!(phase, TouchPhase::Up | TouchPhase::Cancel) {
            map.remove(&slot);
        }
        drop(map);

        if !contacts.is_empty() {
            unsafe {
                let _ = InjectTouchInput(&contacts);
            }
        }
    }

    pub fn pen_event(&self, phase: TouchPhase, _flags: u8, x: i32, y: i32, _pressure: u16) {
        // M1 clean mouse-precision fallback for stylus; M2 upgrades to CreateSyntheticPointerDevice(PT_PEN).
        self.mouse_move_absolute(x, y);
        match phase {
            TouchPhase::Down => self.mouse_button(MouseButtonKind::Left, true),
            TouchPhase::Up | TouchPhase::Cancel => self.mouse_button(MouseButtonKind::Left, false),
            TouchPhase::Move => {}
        }
    }

    pub fn release_all(&self) {
        let keys: Vec<u16> = {
            let mut guard = self.pressed_keys.lock().unwrap();
            guard.drain().collect()
        };
        for hid in keys {
            self.key_event(hid, false);
        }
        let active_slots: Vec<(u8, ActiveTouch)> = {
            let guard = self.touches.lock().unwrap();
            guard.iter().map(|(&k, &v)| (k, v)).collect()
        };
        for (slot, pt) in active_slots {
            self.touch_event(slot, TouchPhase::Cancel, pt.x, pt.y);
        }
        let _ = POINTER_FLAG_NONE;
    }
}
