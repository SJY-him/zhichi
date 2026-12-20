//! Native ViGEmBus client. Each slot owns a share of the same overlapped file.
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Foundation::{ERROR_IO_PENDING, ERROR_NO_MORE_ITEMS, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
};
use zhichi_host_core::{GamepadInputState, GamepadRumbleEvent};
use zhichi_proto::MAX_GAMEPAD_SLOTS;

const GUID_DEVINTERFACE_BUSENUM_VIGEM: GUID = GUID::from_u128(0x96e42b22_f5e9_42f8_b043_ed0f932f014f);
const IOCTL_VIGEM_PLUGIN_TARGET: u32 = 0x002AA004;
const IOCTL_VIGEM_UNPLUG_TARGET: u32 = 0x002AA008;
const IOCTL_VIGEM_CHECK_VERSION: u32 = 0x002AA00C;
const IOCTL_VIGEM_WAIT_DEVICE_READY: u32 = 0x002AA010;
const IOCTL_XUSB_REQUEST_NOTIFICATION: u32 = 0x002AE804;
const IOCTL_XUSB_SUBMIT_REPORT: u32 = 0x002AA808;

#[repr(C)]
struct VigemCheckVersion {
    size: u32,
    version: u32,
}

#[repr(C)]
struct VigemPluginTarget {
    size: u32,
    serial_no: u32,
    target_type: u32,
    vendor_id: u16,
    product_id: u16,
}

#[repr(C)]
struct VigemUnplugTarget {
    size: u32,
    serial_no: u32,
}

#[repr(C)]
struct VigemWaitDeviceReady {
    size: u32,
    serial_no: u32,
}

#[repr(C)]
#[derive(Default)]
struct XusbReport {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
}

impl From<GamepadInputState> for XusbReport {
    fn from(state: GamepadInputState) -> Self {
        Self {
            buttons: state.buttons,
            left_trigger: state.left_trigger,
            right_trigger: state.right_trigger,
            thumb_lx: state.thumb_lx,
            thumb_ly: state.thumb_ly,
            thumb_rx: state.thumb_rx,
            thumb_ry: state.thumb_ry,
        }
    }
}

#[repr(C)]
struct XusbSubmitReport {
    size: u32,
    serial_no: u32,
    report: XusbReport,
}

#[repr(C)]
#[derive(Default)]
struct XusbRequestNotification {
    size: u32,
    serial_no: u32,
    large_motor: u8,
    small_motor: u8,
    led_number: u8,
    _reserved: u8,
}

fn handle(file: &OwnedHandle) -> HANDLE {
    HANDLE(file.as_raw_handle())
}

fn event() -> Result<OwnedHandle> {
    unsafe { Ok(OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None)?.0)) }
}

// A different event for every request, including synchronous submissions. The
// OVERLAPPED, event and request stay alive until completion on every pending path.
fn ioctl<T>(bus: &OwnedHandle, code: u32, input: &T) -> Result<()> {
    let done = event()?;
    let mut ov = OVERLAPPED { hEvent: handle(&done), ..Default::default() };
    unsafe {
        if let Err(e) = DeviceIoControl(handle(bus), code, Some(std::ptr::from_ref(input).cast()),
            size_of::<T>() as u32, None, 0, None, Some(&mut ov)) {
            if e.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(e.into());
            }
        }
        GetOverlappedResult(handle(bus), &ov, &mut 0, true)?;
    }
    Ok(())
}

struct DeviceList(HDEVINFO);

impl Drop for DeviceList {
    fn drop(&mut self) {
        unsafe { let _ = SetupDiDestroyDeviceInfoList(self.0); }
    }
}

fn open_interface(devices: &DeviceList, interface: &SP_DEVICE_INTERFACE_DATA) -> Result<OwnedHandle> {
    #[cfg(target_pointer_width = "64")]
    const DETAIL_CB_SIZE: u32 = 8;
    #[cfg(target_pointer_width = "32")]
    const DETAIL_CB_SIZE: u32 = 6;
    unsafe {
        let mut bytes = 0;
        let _ = SetupDiGetDeviceInterfaceDetailW(devices.0, interface, None, 0, Some(&mut bytes), None);
        if bytes < DETAIL_CB_SIZE {
            bail!("ViGEmBus interface has no path");
        }
        // Allocate a DWORD-aligned variable length structure including the UTF-16 path.
        let mut storage = vec![0u32; (bytes as usize).div_ceil(4)];
        let detail = storage.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        (*detail).cbSize = DETAIL_CB_SIZE;
        SetupDiGetDeviceInterfaceDetailW(devices.0, interface, Some(detail), bytes, None, None)
            .with_context(|| format!("SetupDiGetDeviceInterfaceDetailW(bytes={bytes}, cbSize={DETAIL_CB_SIZE})"))?;
        let path = PCWSTR(std::ptr::addr_of!((*detail).DevicePath).cast());
        const GENERIC_READ_WRITE: u32 = 0x8000_0000 | 0x4000_0000;
        let file = CreateFileW(path, GENERIC_READ_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED, None)
            .context("CreateFileW ViGEmBus")?;
        let bus = OwnedHandle::from_raw_handle(file.0);
        ioctl(&bus, IOCTL_VIGEM_CHECK_VERSION, &VigemCheckVersion {
            size: size_of::<VigemCheckVersion>() as u32,
            version: 0x0001,
        }).context("IOCTL_VIGEM_CHECK_VERSION")?;
        Ok(bus)
    }
}

fn open_bus() -> Result<OwnedHandle> {
    let guid = &GUID_DEVINTERFACE_BUSENUM_VIGEM;
    let devices = DeviceList(unsafe {
        SetupDiGetClassDevsW(Some(guid), None, None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE)?
    });
    let mut last_err = None;
    for index in 0.. {
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if let Err(e) = unsafe { SetupDiEnumDeviceInterfaces(devices.0, None, guid, index, &mut interface) } {
            if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
                break;
            }
            return Err(e.into());
        }
        match open_interface(&devices, &interface) {
            Ok(bus) => return Ok(bus),
            Err(e) => {
                log::warn!("ViGEmBus interface {index}: {e:#}");
                last_err = Some(e);
            }
        }
    }
    match last_err {
        Some(e) => Err(e),
        None => bail!("no compatible ViGEmBus interface"),
    }
}

type RumbleCallback = Box<dyn Fn(GamepadRumbleEvent) + Send + Sync>;
type Callback = Arc<Mutex<Option<RumbleCallback>>>;

fn notifications(bus: &OwnedHandle, stop: &OwnedHandle, slot: u8, callback: Callback) -> Result<()> {
    let done = event()?;
    let events = [handle(&done), handle(stop)];
    let mut last = None;
    let mut logged_rumble = false;
    while unsafe { WaitForSingleObject(handle(stop), 0) } != WAIT_OBJECT_0 {
        let mut message = XusbRequestNotification {
            size: size_of::<XusbRequestNotification>() as u32,
            serial_no: u32::from(slot) + 1,
            ..Default::default()
        };
        let mut ov = OVERLAPPED { hEvent: events[0], ..Default::default() };
        let mut received = 0;
        unsafe {
            ResetEvent(events[0])?;
            let len = message.size;
            let buffer = std::ptr::from_mut(&mut message).cast();
            if let Err(e) = DeviceIoControl(handle(bus), IOCTL_XUSB_REQUEST_NOTIFICATION,
                Some(buffer), len, Some(buffer), len, None, Some(&mut ov)) {
                if e.code() != ERROR_IO_PENDING.to_hresult() {
                    return Err(e.into());
                }
            }
            if WaitForMultipleObjects(&events, false, INFINITE) != WAIT_OBJECT_0 {
                // Cancel only this slot's pending request. Completion can race cancellation.
                let _ = CancelIoEx(handle(bus), Some(&ov));
                let _ = GetOverlappedResult(handle(bus), &ov, &mut received, true);
                return Ok(());
            }
            GetOverlappedResult(handle(bus), &ov, &mut received, true)?;
            if WaitForSingleObject(handle(stop), 0) == WAIT_OBJECT_0 {
                return Ok(());
            }
        }
        if received < 10 {
            bail!("short XUSB notification ({received} bytes)");
        }
        let update = GamepadRumbleEvent {
            slot,
            large_motor: message.large_motor,
            small_motor: message.small_motor,
        };
        if last != Some(update) {
            last = Some(update);
            if !logged_rumble && (update.large_motor > 0 || update.small_motor > 0) {
                logged_rumble = true;
                log::info!(
                    "ViGEmBus slot {slot} rumble forwarded: large={}, small={}",
                    update.large_motor,
                    update.small_motor
                );
            }
            if let Some(cb) = callback.lock().unwrap().as_ref() {
                cb(update);
            }
        }
    }
    Ok(())
}

struct Slot {
    bus: Arc<OwnedHandle>,
    serial_no: u32,
    stop: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
}

impl Slot {
    fn connect(bus: Arc<OwnedHandle>, slot: u8, callback: Callback) -> Result<Self> {
        let serial_no = u32::from(slot) + 1;
        let stop = Arc::new(event()?);
        ioctl(&bus, IOCTL_VIGEM_PLUGIN_TARGET, &VigemPluginTarget {
            size: size_of::<VigemPluginTarget>() as u32,
            serial_no,
            target_type: 0,
            vendor_id: 0x045E,
            product_id: 0x028E,
        })?;
        // From here on, Drop also rolls back a thread creation failure.
        let mut target = Self { bus: bus.clone(), serial_no, stop: stop.clone(), worker: None };
        if let Err(e) = ioctl(&bus, IOCTL_VIGEM_WAIT_DEVICE_READY, &VigemWaitDeviceReady {
            size: size_of::<VigemWaitDeviceReady>() as u32,
            serial_no,
        }) {
            log::warn!("ViGEmBus slot {slot} readiness unavailable: {e:#}");
        }
        target.worker = Some(thread::Builder::new()
            .name(format!("zhichi-x360-rumble-{slot}"))
            .spawn(move || {
                if let Err(e) = notifications(&bus, &stop, slot, callback) {
                    log::warn!("ViGEmBus slot {slot} notifications stopped: {e:#}");
                }
            })?);
        log::info!("ViGEmBus virtual Xbox 360 gamepad plugged on slot {slot} (serial {serial_no})");
        Ok(target)
    }

    fn submit(&self, report: XusbReport) -> Result<()> {
        ioctl(&self.bus, IOCTL_XUSB_SUBMIT_REPORT, &XusbSubmitReport {
            size: size_of::<XusbSubmitReport>() as u32,
            serial_no: self.serial_no,
            report,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        unsafe { let _ = SetEvent(handle(&self.stop)); }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = self.submit(XusbReport::default());
        if let Err(e) = ioctl(&self.bus, IOCTL_VIGEM_UNPLUG_TARGET, &VigemUnplugTarget {
            size: size_of::<VigemUnplugTarget>() as u32,
            serial_no: self.serial_no,
        }) {
            log::warn!("ViGEmBus unplug serial {}: {e:#}", self.serial_no);
        }
    }
}

#[derive(Default)]
struct Devices {
    slots: [Option<Slot>; MAX_GAMEPAD_SLOTS as usize],
    retry_at: [Option<Instant>; MAX_GAMEPAD_SLOTS as usize],
}

impl Devices {
    fn connect(&mut self, slot: u8, callback: &Callback) -> bool {
        let index = slot as usize;
        if self.slots[index].is_some() {
            return true;
        }
        // Avoid enumerating a missing bus at the controller sampling rate.
        if self.retry_at[index].is_some_and(|time| Instant::now() < time) {
            return false;
        }
        let bus = match self.slots.iter().flatten().next() {
            Some(device) => Ok(device.bus.clone()),
            None => open_bus().map(Arc::new),
        };
        match bus.and_then(|bus| Slot::connect(bus, slot, callback.clone())) {
            Ok(target) => {
                self.slots[index] = Some(target);
                self.retry_at[index] = None;
                true
            }
            Err(e) => {
                log::warn!("ViGEmBus slot {slot} unavailable: {e:#}");
                self.retry_at[index] = Some(Instant::now() + Duration::from_secs(2));
                false
            }
        }
    }
}

#[derive(Default)]
pub struct WinGamepadManager {
    devices: Mutex<Devices>,
    callback: Callback,
}

impl WinGamepadManager {
    pub fn set_rumble_callback(&self, callback: Option<RumbleCallback>) {
        *self.callback.lock().unwrap() = callback;
    }

    pub fn set_connected(&self, slot: u8, connected: bool) -> bool {
        if slot >= MAX_GAMEPAD_SLOTS {
            return false;
        }
        let mut devices = self.devices.lock().unwrap();
        devices.retry_at[slot as usize] = None;
        if connected {
            devices.connect(slot, &self.callback)
        } else {
            devices.slots[slot as usize] = None;
            true
        }
    }

    pub fn submit(&self, state: GamepadInputState) {
        if state.slot >= MAX_GAMEPAD_SLOTS {
            return;
        }
        let mut devices = self.devices.lock().unwrap();
        if !devices.connect(state.slot, &self.callback) {
            return;
        }
        let slot = &mut devices.slots[state.slot as usize];
        if let Some(target) = slot {
            if let Err(e) = target.submit(state.into()) {
                log::warn!("ViGEmBus slot {} report failed: {e:#}", state.slot);
                *slot = None;
                devices.retry_at[state.slot as usize] = Some(Instant::now() + Duration::from_secs(2));
            }
        }
    }

    pub fn disconnect_all(&self) {
        // Dropping the final slot releases the shared bus handle.
        *self.devices.lock().unwrap() = Devices::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_layouts() {
        assert_eq!(size_of::<VigemCheckVersion>(), 8);
        assert_eq!(size_of::<VigemPluginTarget>(), 16);
        assert_eq!(size_of::<VigemUnplugTarget>(), 8);
        assert_eq!(size_of::<VigemWaitDeviceReady>(), 8);
        assert_eq!(size_of::<XusbReport>(), 12);
        assert_eq!(size_of::<XusbSubmitReport>(), 20);
        assert_eq!(size_of::<XusbRequestNotification>(), 12);
        assert_eq!(std::mem::offset_of!(XusbRequestNotification, large_motor), 8);
        assert_eq!(std::mem::offset_of!(XusbRequestNotification, small_motor), 9);
    }

    #[test]
    fn bus_codes() {
        assert_eq!(IOCTL_VIGEM_PLUGIN_TARGET, 0x002AA004);
        assert_eq!(IOCTL_VIGEM_UNPLUG_TARGET, 0x002AA008);
        assert_eq!(IOCTL_VIGEM_CHECK_VERSION, 0x002AA00C);
        assert_eq!(IOCTL_VIGEM_WAIT_DEVICE_READY, 0x002AA010);
        assert_eq!(IOCTL_XUSB_REQUEST_NOTIFICATION, 0x002AE804);
        assert_eq!(IOCTL_XUSB_SUBMIT_REPORT, 0x002AA808);
    }

    #[test]
    fn xusb_button_masks_pass_through() {
        // D-pad, Start/Back, stick clicks, bumpers, Guide, A/B/X/Y.
        let masks = [
            0x0001, 0x0002, 0x0004, 0x0008, 0x0010, 0x0020, 0x0040, 0x0080,
            0x0100, 0x0200, 0x0400, 0x1000, 0x2000, 0x4000, 0x8000,
        ];
        let mut combined = 0;
        for buttons in masks {
            let report = XusbReport::from(GamepadInputState { buttons, ..Default::default() });
            assert_eq!(report.buttons, buttons);
            combined |= report.buttons;
        }
        assert_eq!(combined, 0xf7ff);
    }

    #[test]
    fn open_local_vigem_bus_if_present() {
        let res = open_bus();
        eprintln!("open_bus result: {:?}", res.as_ref().map(|_| "OK"));
        if let Err(e) = &res {
            eprintln!("open_bus err: {e:#}");
        }
    }
}
