//! Amyuni USBMMIDD v2 or legacy virtual-display-rs v0.3.1.
//! Only attach an additional monitor. Never change a saved Windows display mode.
use anyhow::{bail, ensure, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::mem::size_of;
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::Display::{
    SetDisplayConfig, SDC_APPLY, SDC_TOPOLOGY_EXTEND, SDC_TOPOLOGY_EXTERNAL, SDC_TOPOLOGY_INTERNAL,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, POINT, POINTL};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, CDS_NORESET, CDS_SET_PRIMARY, CDS_TYPE, DISP_CHANGE_SUCCESSFUL,
    DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromPoint, DEVMODEW,
    DISPLAY_DEVICEW, DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP,
    DISPLAY_DEVICE_PRIMARY_DEVICE, ENUM_CURRENT_SETTINGS, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE,
};
use zhichi_host_core::{DisplayLease, DisplayRegion};

const PIPE: &str = r"\\.\pipe\virtualdisplaydriver";
// v0.3.1 exposes connector indices 0..=9. Do not share this driver with another controller.
const CONNECTOR: u32 = 9;
const DRIVER_EDID: &str = "MONITOR\\CHY0000\\";
const AMYUNI_MONITORS_KEY: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\WUDF\Services\usbmmIdd\Parameters\Monitors";

struct Connection(File);

impl Drop for Connection {
    fn drop(&mut self) {
        let remove = format!(r#"{{"Remove":[{CONNECTOR}]}}"#);
        if let Err(e) = self.0.write_all(remove.as_bytes()) {
            log::error!("Could not detach iPad display: {e}");
        }
    }
}

fn add_message(width: u16, height: u16, fps: u8) -> String {
    format!(
        r#"{{"Add":[{{"id":{CONNECTOR},"modes":[{{"width":{width},"height":{height},"refresh_rate":{fps}}}]}}]}}"#
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Screen {
    name: String,
    primary: bool,
    virtual_driver: bool,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    refresh: u32,
}

fn wide(data: &[u16]) -> String {
    String::from_utf16_lossy(&data[..data.iter().position(|x| *x == 0).unwrap_or(data.len())])
}

fn device() -> DISPLAY_DEVICEW {
    DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    }
}

fn is_amyuni(path: &str) -> bool {
    // Resolve the monitor interface to its parent. Generic Non-PnP names
    // alone cannot distinguish this display from a physical monitor.
    let Some((id, _)) = path.strip_prefix(r"\\?\").and_then(|s| s.rsplit_once('#')) else {
        return false;
    };
    let id: Vec<u16> = id
        .replace('#', "\\")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    unsafe {
        let (mut node, mut parent) = (0, 0);
        let mut hw = [0u16; 256];
        let mut bytes = (hw.len() * 2) as u32;
        CM_Locate_DevNodeW(&mut node, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) == CR_SUCCESS
            && CM_Get_Parent(&mut parent, node, 0) == CR_SUCCESS
            && CM_Get_DevNode_Registry_PropertyW(
                parent,
                CM_DRP_HARDWAREID,
                None,
                Some(hw.as_mut_ptr().cast()),
                &mut bytes,
                0,
            ) == CR_SUCCESS
            && wide(&hw).eq_ignore_ascii_case("usbmmidd")
    }
}

pub fn in_use() -> Result<bool> {
    Ok(screens(false)?.iter().any(|s| s.virtual_driver))
}

pub fn has_active_display() -> bool {
    crate::service::sync_thread_to_input_desktop();
    screens(false).map(|s| !s.is_empty()).unwrap_or(false)
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn read_reg_sz(hkey: HKEY, name: &str) -> Option<String> {
    let wname = to_wide(name);
    let mut ty = REG_VALUE_TYPE(0);
    let mut bytes = 0u32;
    unsafe {
        if RegQueryValueExW(hkey, PCWSTR(wname.as_ptr()), None, Some(&mut ty), None, Some(&mut bytes))
            != ERROR_SUCCESS
            || bytes < 2
        {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize + 1) / 2];
        if RegQueryValueExW(
            hkey,
            PCWSTR(wname.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        ) != ERROR_SUCCESS
        {
            return None;
        }
        Some(wide(&buf))
    }
}

fn write_reg_sz(hkey: HKEY, name: &str, value: &str) -> Result<()> {
    let wname = to_wide(name);
    let wval = to_wide(value);
    let data: Vec<u8> = wval.iter().flat_map(|u| u.to_le_bytes()).collect();
    let err = unsafe {
        RegSetValueExW(hkey, PCWSTR(wname.as_ptr()), None, REG_SZ, Some(&data))
    };
    ensure!(err == ERROR_SUCCESS, "RegSetValueExW({name}) failed: {err:?}");
    Ok(())
}

/// Ensures `{width},{height}` is registered in Amyuni's 10 monitor mode slots before `enableidd 1`.
/// Returns `Ok(Some(old_slot0))` if slot `"0"` was temporarily overwritten and should be restored on drop.
fn ensure_amyuni_mode_registered(width: u16, height: u16) -> Result<Option<Option<String>>> {
    let target = format!("{width},{height}");
    let subkey = to_wide(AMYUNI_MONITORS_KEY);
    let mut hkey = HKEY::default();
    let open_ro = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_READ,
            &mut hkey,
        )
    };
    if open_ro != ERROR_SUCCESS {
        return Ok(None);
    }
    let mut found = false;
    for slot in 0..=9 {
        let name = slot.to_string();
        if let Some(val) = read_reg_sz(hkey, &name) {
            if val.trim() == target {
                found = true;
                break;
            }
        }
    }
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if found {
        return Ok(None);
    }

    let mut rw_key = HKEY::default();
    let open_rw = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_READ | KEY_SET_VALUE,
            &mut rw_key,
        )
    };
    ensure!(
        open_rw == ERROR_SUCCESS,
        "cannot register custom Amyuni resolution {width}x{height} (registry access {open_rw:?})"
    );
    let old_val = read_reg_sz(rw_key, "0");
    let res = write_reg_sz(rw_key, "0", &target);
    unsafe {
        let _ = RegCloseKey(rw_key);
    }
    res?;
    log::info!(
        "Temporarily registered custom Amyuni mode {target} in slot 0 (previous={old_val:?})"
    );
    Ok(Some(old_val))
}

fn restore_amyuni_slot_zero(old_val: Option<&str>) -> Result<()> {
    let subkey = to_wide(AMYUNI_MONITORS_KEY);
    let mut rw_key = HKEY::default();
    let open_rw = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut rw_key,
        )
    };
    ensure!(open_rw == ERROR_SUCCESS, "RegOpenKeyExW restore failed: {open_rw:?}");
    let res = match old_val {
        Some(v) => write_reg_sz(rw_key, "0", v),
        None => {
            let wname = to_wide("0");
            let err = unsafe { RegDeleteValueW(rw_key, PCWSTR(wname.as_ptr())) };
            if err == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(anyhow::anyhow!("RegDeleteValueW(0) failed: {err:?}"))
            }
        }
    };
    unsafe {
        let _ = RegCloseKey(rw_key);
    }
    res
}

struct Amyuni {
    primary_mode: bool,
    slot_backup: Option<Option<String>>,
}
impl Drop for Amyuni {
    fn drop(&mut self) {
        if let Err(e) = crate::driver::monitor(false) {
            log::error!("Could not detach Amyuni display: {e:#}");
        }
        if let Some(old_val) = self.slot_backup.take() {
            if let Err(e) = restore_amyuni_slot_zero(old_val.as_deref()) {
                log::warn!("Could not restore Amyuni mode slot 0: {e:#}");
            }
        }
        if self.primary_mode {
            std::thread::sleep(Duration::from_millis(250));
            if !has_active_display() {
                let _ = unsafe { SetDisplayConfig(None, None, SDC_TOPOLOGY_INTERNAL | SDC_APPLY) };
            }
        }
    }
}

fn ensure_extend_topology() -> Result<()> {
    let code = unsafe { SetDisplayConfig(None, None, SDC_TOPOLOGY_EXTEND | SDC_APPLY) };
    ensure!(
        code == ERROR_SUCCESS.0 as i32,
        "SetDisplayConfig(SDC_TOPOLOGY_EXTEND) failed: {code}"
    );
    log::info!("Switched Windows display topology to Extend for virtual iPad display");
    Ok(())
}

fn ensure_external_topology() -> Result<()> {
    let code = unsafe { SetDisplayConfig(None, None, SDC_TOPOLOGY_EXTERNAL | SDC_APPLY) };
    ensure!(
        code == ERROR_SUCCESS.0 as i32,
        "SetDisplayConfig(SDC_TOPOLOGY_EXTERNAL) failed: {code}"
    );
    log::info!("Switched Windows display topology to External (virtual primary)");
    Ok(())
}

fn promote_virtual_to_primary(all: &[Screen], virt: &Screen) -> Result<()> {
    let shift_x = -virt.x;
    let shift_y = -virt.y;
    for s in all {
        let name = to_wide(&s.name);
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            dmFields: DM_POSITION,
            ..Default::default()
        };
        mode.Anonymous1.Anonymous2.dmPosition = POINTL {
            x: s.x + shift_x,
            y: s.y + shift_y,
        };
        let flags = if s.name == virt.name {
            CDS_SET_PRIMARY | CDS_NORESET
        } else {
            CDS_NORESET
        };
        let code = unsafe {
            ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&mode), None, flags, None)
        };
        ensure!(
            code == DISP_CHANGE_SUCCESSFUL,
            "stage primary shift on {} failed: {code:?}",
            s.name
        );
    }
    let commit = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
    ensure!(
        commit == DISP_CHANGE_SUCCESSFUL,
        "commit primary display shift failed: {commit:?}"
    );
    log::info!("Promoted virtual display {} to primary at (0,0)", virt.name);
    Ok(())
}

fn set_mode(screen: &Screen, width: u16, height: u16, allow_primary: bool) -> Result<()> {
    ensure!(
        screen.virtual_driver && (allow_primary || !screen.primary),
        "not an eligible virtual monitor"
    );
    let name = to_wide(&screen.name);
    let mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        dmFields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY,
        dmPelsWidth: width.into(),
        dmPelsHeight: height.into(),
        dmDisplayFrequency: 60,
        ..Default::default()
    };
    let code = unsafe {
        ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&mode), None, CDS_TYPE(0), None)
    };
    ensure!(
        code == DISP_CHANGE_SUCCESSFUL,
        "Amyuni display mode {width}x{height} unavailable: {code:?}"
    );
    Ok(())
}

fn screens(reject_existing: bool) -> Result<Vec<Screen>> {
    let mut result = vec![];
    unsafe {
        for i in 0.. {
            let mut adapter = device();
            if !EnumDisplayDevicesW(PCWSTR::null(), i, &mut adapter, 0).as_bool() {
                break;
            }
            let name = PCWSTR(adapter.DeviceName.as_ptr());
            let mut virtual_driver = false;
            let mut active = 0;
            for j in 0.. {
                let mut monitor = device();
                if !EnumDisplayDevicesW(name, j, &mut monitor, 0).as_bool() {
                    break;
                }
                let mut interface = device();
                let amyuni = EnumDisplayDevicesW(name, j, &mut interface, 1).as_bool()
                    && is_amyuni(&wide(&interface.DeviceID));
                let is_driver = amyuni
                    || wide(&monitor.DeviceID)
                        .to_ascii_uppercase()
                        .starts_with(DRIVER_EDID);
                ensure!(
                    !reject_existing
                        || !is_driver
                        || !monitor.StateFlags.contains(DISPLAY_DEVICE_ACTIVE),
                    "virtual driver already in use"
                );
                if monitor.StateFlags.contains(DISPLAY_DEVICE_ACTIVE) {
                    active += 1;
                    virtual_driver |= is_driver;
                }
            }
            if !adapter
                .StateFlags
                .contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP)
            {
                continue;
            }
            ensure!(!virtual_driver || active == 1, "virtual monitor is cloned");
            let mut mode = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            ensure!(
                EnumDisplaySettingsW(name, ENUM_CURRENT_SETTINGS, &mut mode).as_bool(),
                "display mode unavailable"
            );
            let pos = mode.Anonymous1.Anonymous2.dmPosition;
            result.push(Screen {
                name: wide(&adapter.DeviceName),
                primary: adapter.StateFlags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE),
                virtual_driver,
                x: pos.x,
                y: pos.y,
                width: mode.dmPelsWidth,
                height: mode.dmPelsHeight,
                refresh: mode.dmDisplayFrequency,
            });
        }
    }
    Ok(result)
}

fn extension<'a>(
    before: &[Screen],
    after: &'a [Screen],
    width: u16,
    height: u16,
    fps: u8,
) -> Option<&'a Screen> {
    if after.len() != before.len() + 1 || !before.iter().all(|old| after.contains(old)) {
        return None;
    }
    after.iter().find(|s| {
        s.virtual_driver
            && !s.primary
            && s.width == u32::from(width)
            && s.height == u32::from(height)
            && s.refresh.abs_diff(u32::from(fps)) <= 1
            && before.iter().all(|old| {
                old.name != s.name
                    && (s.x + s.width as i32 <= old.x
                        || old.x + old.width as i32 <= s.x
                        || s.y + s.height as i32 <= old.y
                        || old.y + old.height as i32 <= s.y)
            })
    })
}

pub fn check_region(r: DisplayRegion) -> Result<()> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        ensure!(
            GetMonitorInfoW(HMONITOR(r.monitor as _), &mut info).as_bool(),
            "iPad monitor detached"
        );
    }
    let rect = info.rcMonitor;
    let is_primary = (info.dwFlags & 1) != 0;
    ensure!(
        is_primary == r.primary
            && (rect.left, rect.top) == (r.x, r.y)
            && rect.right - rect.left == i32::from(r.width)
            && rect.bottom - rect.top == i32::from(r.height),
        "iPad monitor geometry changed"
    );
    Ok(())
}

pub fn attach(width: u16, height: u16, fps: u8, primary: bool) -> Result<DisplayLease> {
    crate::service::sync_thread_to_input_desktop();
    let before = screens(true)?;
    if !primary {
        ensure!(
            before.iter().any(|s| s.primary),
            "no existing primary display"
        );
    }
    let amyuni = crate::driver::configured();
    let guard: Box<dyn Send + Sync> = if amyuni {
        ensure!(fps == 60, "Amyuni only supports 60 Hz");
        let slot_backup = ensure_amyuni_mode_registered(width, height)?;
        if let Err(e) = crate::driver::monitor(true) {
            if let Some(old_val) = slot_backup {
                let _ = restore_amyuni_slot_zero(old_val.as_deref());
            }
            return Err(e);
        }
        Box::new(Amyuni {
            primary_mode: primary,
            slot_backup,
        })
    } else {
        let mut pipe = OpenOptions::new()
            .write(true)
            .security_qos_flags(0)
            .open(PIPE)
            .context("configure the iPad display in the Windows host")?;
        pipe.write_all(add_message(width, height, fps).as_bytes())?;
        Box::new(Connection(pipe))
    };

    if primary {
        return wait_primary_display(amyuni, width, height, fps, guard);
    }
    wait_extended_display(&before, amyuni, width, height, fps, guard)
}

fn wait_primary_display(
    amyuni: bool,
    width: u16,
    height: u16,
    fps: u8,
    guard: Box<dyn Send + Sync>,
) -> Result<DisplayLease> {
    let mut switched_external = false;
    let mut switched_extend = false;
    let mut promoted = false;
    let mut changed_mode = false;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(8);
    let mut previous = None;
    let mut last_reason: Option<String> = None;

    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(150));
        let after = match screens(false) {
            Ok(s) => s,
            Err(e) => {
                previous = None;
                let msg = format!("{e:#}");
                if !switched_external && msg.contains("cloned") {
                    log::info!("Virtual primary attached in cloned mode; switching to External");
                    if let Err(err) = ensure_external_topology() {
                        log::warn!("{err:#}");
                        last_reason = Some(format!("{err:#}"));
                    }
                    switched_external = true;
                } else if !switched_extend && msg.contains("cloned") {
                    if let Err(err) = ensure_extend_topology() {
                        log::warn!("{err:#}");
                        last_reason = Some(format!("{err:#}"));
                    }
                    switched_extend = true;
                } else {
                    last_reason = Some(msg);
                }
                continue;
            }
        };

        let virt = after.iter().find(|s| s.virtual_driver);
        if !switched_external
            && virt.map_or(true, |v| !v.primary)
            && started.elapsed() >= Duration::from_millis(350)
        {
            if let Err(err) = ensure_external_topology() {
                log::warn!("{err:#}");
                last_reason = Some(format!("{err:#}"));
            }
            switched_external = true;
            continue;
        }

        let Some(virt) = virt else {
            previous = None;
            if !switched_extend && started.elapsed() >= Duration::from_millis(1200) {
                if let Err(err) = ensure_extend_topology() {
                    log::warn!("{err:#}");
                    last_reason = Some(format!("{err:#}"));
                }
                switched_extend = true;
            } else {
                last_reason = Some(format!("virtual primary not attached yet: {after:?}"));
            }
            continue;
        };

        if !virt.primary {
            previous = None;
            if !promoted && started.elapsed() >= Duration::from_millis(1200) {
                if let Err(err) = promote_virtual_to_primary(&after, virt) {
                    log::warn!("{err:#}");
                    last_reason = Some(format!("{err:#}"));
                }
                promoted = true;
            } else {
                last_reason = Some(format!("virtual display not yet primary: {after:?}"));
            }
            continue;
        }

        if amyuni
            && !changed_mode
            && ((virt.width, virt.height) != (u32::from(width), u32::from(height))
                || virt.refresh.abs_diff(u32::from(fps)) > 1)
        {
            set_mode(virt, width, height, true)?;
            changed_mode = true;
            previous = None;
            continue;
        }

        if virt.x != 0
            || virt.y != 0
            || virt.width != u32::from(width)
            || virt.height != u32::from(height)
            || virt.refresh.abs_diff(u32::from(fps)) > 1
        {
            previous = None;
            last_reason = Some(format!("virtual primary mode mismatch: {virt:?}"));
            continue;
        }

        let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTONULL) };
        let region = DisplayRegion {
            monitor: monitor.0 as usize,
            x: 0,
            y: 0,
            width,
            height,
            primary: true,
        };
        if !monitor.is_invalid() && check_region(region).is_ok() {
            if previous == Some(region) {
                log::info!(
                    "iPad virtual primary {} at (0,0) {width}x{height}@{fps}",
                    virt.name
                );
                return Ok(DisplayLease { region, guard });
            }
            previous = Some(region);
        } else {
            previous = None;
            last_reason = Some(format!("primary monitor region unstable for {}", virt.name));
        }
    }

    let detail = last_reason.unwrap_or_else(|| "timed out".to_owned());
    bail!("no virtual primary display matching {width}x{height}@{fps} ({detail})")
}

fn wait_extended_display(
    before: &[Screen],
    amyuni: bool,
    width: u16,
    height: u16,
    fps: u8,
    guard: Box<dyn Send + Sync>,
) -> Result<DisplayLease> {
    let mut extended = false;
    let mut changed = false;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(8);
    let mut previous = None;
    let mut last_reason: Option<String> = None;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(150));
        let after = match screens(false) {
            Ok(s) => s,
            Err(e) => {
                previous = None;
                let msg = format!("{e:#}");
                if !extended && msg.contains("cloned") {
                    log::info!("Virtual monitor attached in cloned mode; switching topology to Extend");
                    if let Err(err) = ensure_extend_topology() {
                        log::warn!("{err:#}");
                        last_reason = Some(format!("{err:#}"));
                    } else {
                        extended = true;
                        last_reason = None;
                    }
                } else {
                    last_reason = Some(msg);
                }
                continue;
            }
        };
        let has_secondary_virtual = after.iter().any(|s| s.virtual_driver && !s.primary);
        let original_intact = before.iter().all(|old| after.contains(old));
        if !extended
            && (!has_secondary_virtual || !original_intact)
            && started.elapsed() >= Duration::from_millis(350)
        {
            log::info!("Virtual monitor topology is not extended with original screens; switching topology to Extend");
            if let Err(err) = ensure_extend_topology() {
                log::warn!("{err:#}");
                last_reason = Some(format!("{err:#}"));
            } else {
                extended = true;
                last_reason = None;
            }
            continue;
        }
        if amyuni && !changed {
            if let Some(new) = after.iter().find(|s| s.virtual_driver && !s.primary) {
                if extension(
                    before,
                    &after,
                    new.width as u16,
                    new.height as u16,
                    new.refresh as u8,
                )
                .is_some()
                    && (new.width, new.height) != (u32::from(width), u32::from(height))
                {
                    set_mode(new, width, height, false)?;
                    changed = true;
                    continue;
                }
            }
        }
        let Some(screen) = extension(before, &after, width, height, fps) else {
            previous = None;
            last_reason = Some(format!("layout mismatch: before={before:?}, after={after:?}"));
            continue;
        };
        let (x, y) = (screen.x, screen.y);
        let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
        let region = DisplayRegion {
            monitor: monitor.0 as usize,
            x,
            y,
            width,
            height,
            primary: false,
        };
        if !monitor.is_invalid() && check_region(region).is_ok() {
            if previous == Some(region) {
                log::info!(
                    "iPad display {} at ({x},{y}) {width}x{height}@{fps}",
                    screen.name
                );
                return Ok(DisplayLease { region, guard });
            }
            previous = Some(region);
        } else {
            previous = None;
            last_reason = Some(format!("monitor region unstable for {}", screen.name));
        }
    }
    let detail = last_reason.unwrap_or_else(|| "timed out".to_owned());
    bail!(
        "no independent iPad extension matching {width}x{height}@{fps} with original layout intact ({detail})"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accept_an_independent_extension() {
        let primary = Screen {
            name: "a".into(),
            primary: true,
            virtual_driver: false,
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            refresh: 60,
        };
        let ipad = Screen {
            name: "b".into(),
            primary: false,
            virtual_driver: true,
            x: -2732,
            y: 0,
            width: 2732,
            height: 2048,
            refresh: 120,
        };
        let valid =
            |a, b| extension(std::slice::from_ref(&primary), &[a, b], 2732, 2048, 120).is_some();
        assert!(valid(primary.clone(), ipad.clone()));
        assert!(!valid(
            Screen {
                width: 1280,
                ..primary.clone()
            },
            ipad.clone()
        ));
        assert!(!valid(
            primary.clone(),
            Screen {
                primary: true,
                ..ipad.clone()
            }
        ));
        assert!(!valid(
            primary.clone(),
            Screen {
                x: 0,
                ..ipad.clone()
            }
        ));
        assert!(!valid(
            primary.clone(),
            Screen {
                virtual_driver: false,
                ..ipad.clone()
            }
        ));
        assert!(!valid(
            primary.clone(),
            Screen {
                refresh: 60,
                ..ipad
            }
        ));
    }

    #[test]
    fn message_matches_driver_031() {
        assert_eq!(
            add_message(2732, 2048, 120),
            r#"{"Add":[{"id":9,"modes":[{"width":2732,"height":2048,"refresh_rate":120}]}]}"#
        );
    }

    #[tokio::test]
    async fn drop_removes_only_the_session_connector() {
        use tokio::io::AsyncReadExt;
        use tokio::net::windows::named_pipe::ServerOptions;
        let path = format!(r"\\.\pipe\zhichi-test-{}", std::process::id());
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&path)
            .unwrap();
        let guard = Connection(OpenOptions::new().write(true).open(&path).unwrap());
        server.connect().await.unwrap();
        drop(guard);
        let mut received = [0; 64];
        let n = server.read(&mut received).await.unwrap();
        assert_eq!(&received[..n], br#"{"Remove":[9]}"#);
    }

    #[test]
    fn local_display_inventory_is_readable() {
        let all = screens(false).unwrap();
        eprintln!("Display inventory: {all:?}");
    }
}
