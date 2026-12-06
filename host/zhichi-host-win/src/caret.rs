use std::mem;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationTextPattern, IUIAutomationTextPattern2,
    IUIAutomationValuePattern, UIA_ComboBoxControlTypeId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_TextPattern2Id, UIA_TextPatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics,
    GetWindowThreadProcessId, CURSORINFO, CURSOR_SHOWING, GUITHREADINFO, GUI_CARETBLINKING,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use zhichi_host_core::{CaretRect, CursorSnapshot};

pub fn query_cursor_snapshot() -> Option<CursorSnapshot> {
    unsafe {
        let mut ci = CURSORINFO {
            cbSize: mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut ci).is_err() {
            return None;
        }
        let visible = (ci.flags.0 & CURSOR_SHOWING.0) != 0 && !ci.hCursor.is_invalid();
        Some(CursorSnapshot {
            visible,
            x: ci.ptScreenPos.x,
            y: ci.ptScreenPos.y,
        })
    }
}

fn is_valid_screen_caret_rect(left: i32, top: i32, right: i32, bottom: i32) -> bool {
    if right < left || bottom < top {
        return false;
    }
    if left == 0 && top == 0 && right == 0 && bottom == 0 {
        return false;
    }
    let w = right - left;
    let h = bottom - top;
    if h <= 0 || h > 420 || w > 4096 {
        return false;
    }
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            return true;
        }
        right >= vx - 64 && left <= vx + vw + 64 && bottom >= vy - 64 && top <= vy + vh + 64
    }
}

unsafe fn extract_first_rect(psa: *mut SAFEARRAY) -> Option<CaretRect> {
    if psa.is_null() {
        return None;
    }
    let mut out = None;
    if let (Ok(lb), Ok(ub)) = (SafeArrayGetLBound(psa, 1), SafeArrayGetUBound(psa, 1)) {
        let count = (ub - lb + 1) as isize;
        if count >= 4 {
            let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            if SafeArrayAccessData(psa, &mut ptr).is_ok() && !ptr.is_null() {
                let slice = std::slice::from_raw_parts(ptr as *const f64, count as usize);
                for chunk in slice.chunks_exact(4) {
                    let (x, y, w, h) = (chunk[0], chunk[1], chunk[2], chunk[3]);
                    if x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && h > 0.0 {
                        let left = x.round() as i32;
                        let top = y.round() as i32;
                        let right = (x + w.max(2.0)).round() as i32;
                        let bottom = (y + h.max(12.0)).round() as i32;
                        if is_valid_screen_caret_rect(left, top, right, bottom) {
                            out = Some(CaretRect {
                                left,
                                top,
                                right,
                                bottom,
                            });
                            break;
                        }
                    }
                }
                let _ = SafeArrayUnaccessData(psa);
            }
        }
    }
    let _ = SafeArrayDestroy(psa);
    out
}

fn query_via_uia() -> Option<CaretRect> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit = hr.is_ok();
        let res = (|| -> Option<CaretRect> {
            let uia: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
            let elem = uia.GetFocusedElement().ok()?;

            if let Ok(tp2) =
                elem.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
            {
                let mut active = windows::core::BOOL(0);
                if let Ok(range) = tp2.GetCaretRange(&mut active) {
                    if let Ok(psa) = range.GetBoundingRectangles() {
                        if let Some(r) = extract_first_rect(psa) {
                            return Some(r);
                        }
                    }
                }
            }

            if let Ok(tp) = elem.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            {
                if let Ok(sel) = tp.GetSelection() {
                    if sel.Length().unwrap_or(0) > 0 {
                        if let Ok(range) = sel.GetElement(0) {
                            if let Ok(psa) = range.GetBoundingRectangles() {
                                if let Some(r) = extract_first_rect(psa) {
                                    return Some(r);
                                }
                            }
                        }
                    }
                }
            }

            let ctrl_type = elem.CurrentControlType().ok();
            let is_text = matches!(
                ctrl_type,
                Some(t)
                    if t == UIA_EditControlTypeId
                        || t == UIA_ComboBoxControlTypeId
                        || t == UIA_DocumentControlTypeId
            );
            let is_editable = elem
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .ok()
                .and_then(|vp| vp.CurrentIsReadOnly().ok())
                .map(|ro| !ro.as_bool())
                .unwrap_or(false);

            if is_text || is_editable {
                if let Ok(br) = elem.CurrentBoundingRectangle() {
                    let w = br.right - br.left;
                    let h = br.bottom - br.top;
                    if w >= 8 && h >= 8 && h <= 380 {
                        if is_valid_screen_caret_rect(br.left, br.top, br.right, br.bottom) {
                            return Some(CaretRect {
                                left: br.left,
                                top: br.top,
                                right: br.right,
                                bottom: br.bottom,
                            });
                        }
                    } else if w >= 16 && h > 380 {
                        let mut pt = POINT::default();
                        if GetCursorPos(&mut pt).is_ok()
                            && pt.x >= br.left
                            && pt.x <= br.right
                            && pt.y >= br.top
                            && pt.y <= br.bottom
                        {
                            let left = pt.x;
                            let top = (pt.y - 12).max(br.top);
                            let right = pt.x + 2;
                            let bottom = (pt.y + 20).min(br.bottom);
                            if is_valid_screen_caret_rect(left, top, right, bottom) {
                                return Some(CaretRect {
                                    left,
                                    top,
                                    right,
                                    bottom,
                                });
                            }
                        }
                    }
                }
            }
            None
        })();
        if should_uninit {
            CoUninitialize();
        }
        res
    }
}

pub fn query_focused_text_caret() -> Option<CaretRect> {
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.is_invalid() {
            let tid = GetWindowThreadProcessId(fg, None);
            if tid != 0 {
                let mut gui = GUITHREADINFO {
                    cbSize: mem::size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                if GetGUIThreadInfo(tid, &mut gui).is_ok() && !gui.hwndCaret.is_invalid() {
                    let rc = gui.rcCaret;
                    let cw = rc.right - rc.left;
                    let ch = rc.bottom - rc.top;
                    let is_blinking = (gui.flags.0 & GUI_CARETBLINKING.0) != 0;
                    let is_non_origin = rc.left > 0 || rc.top > 0;
                    if (is_blinking || is_non_origin) && ch >= 6 && cw <= 64 {
                        let mut tl = POINT {
                            x: rc.left,
                            y: rc.top,
                        };
                        let mut br = POINT {
                            x: rc.right.max(rc.left + 2),
                            y: rc.bottom.max(rc.top + 18),
                        };
                        if ClientToScreen(gui.hwndCaret, &mut tl).as_bool()
                            && ClientToScreen(gui.hwndCaret, &mut br).as_bool()
                            && is_valid_screen_caret_rect(tl.x, tl.y, br.x, br.y)
                        {
                            return Some(CaretRect {
                                left: tl.x,
                                top: tl.y,
                                right: br.x,
                                bottom: br.y,
                            });
                        }
                    }
                }
            }
        }
    }
    query_via_uia()
}
