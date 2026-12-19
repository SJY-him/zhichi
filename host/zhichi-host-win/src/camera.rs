//! LocalSystem owns registration, the DXVA decoder and the writable view.
//! The FrameServer DLL opens a read-only view and always presents the same format.
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::{
    collections::VecDeque, ffi::c_void, mem::{size_of, ManuallyDrop},
    os::windows::ffi::OsStrExt, path::Path, ptr, slice,
    sync::{atomic::{fence, AtomicI32, AtomicI64, Ordering}, mpsc, Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
};
use windows::{
    core::{s, w, Interface, GUID, HRESULT, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, FreeLibrary, LocalFree, HLOCAL, HMODULE, INVALID_HANDLE_VALUE},
        Graphics::{Direct3D::D3D_DRIVER_TYPE_HARDWARE, Direct3D11::*},
        Media::MediaFoundation::*,
        Security::{Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
                   PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES},
        System::{Com::*, LibraryLoader::{GetProcAddress, LoadLibraryW}, Memory::*, Registry::*},
    },
};
use zhichi_host_core::CameraPacket;

const W: usize = 1280;
const H: usize = 720;
const BYTES: usize = W * H * 3 / 2;
const MAP_SIZE: usize = size_of::<Header>() + 2 * BYTES;
const CLSID: &str = "{7C5D8A21-4B39-4E8A-9F12-6A3E7B4C9101}";
const SDDL: PCWSTR = w!("D:(A;;GA;;;SY)(A;;GRGW;;;BA)(A;;GR;;;LS)(A;;GR;;;AU)(A;;GR;;;AC)");

#[repr(C)]
struct Header {
    magic: u32,
    version: u32,
    width: u32,
    height: u32,
    active: AtomicI32,
    active_slot: AtomicI32,
    frame_seq: AtomicI64,
    pts_us: AtomicI64,
    reserved: [u8; 24],
}

fn security_descriptor() -> Result<SecurityDescriptor> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(SDDL, SDDL_REVISION_1, &mut sd, None)? };
    Ok(SecurityDescriptor(sd))
}

struct SecurityDescriptor(PSECURITY_DESCRIPTOR);
impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        unsafe { let _ = LocalFree(Some(HLOCAL(self.0.0))); }
    }
}

struct Mapping {
    handle: windows::Win32::Foundation::HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}
impl Mapping {
    unsafe fn create() -> Result<Self> {
        let sd = security_descriptor()?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0.0,
            ..Default::default()
        };
        let handle = CreateFileMappingW(INVALID_HANDLE_VALUE, Some(&sa), PAGE_READWRITE,
            0, MAP_SIZE as u32, w!(r"Global\ZhichiVCamFrameV1"))?;
        let view = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, MAP_SIZE);
        if view.Value.is_null() {
            let _ = CloseHandle(handle);
            bail!("MapViewOfFile failed");
        }
        // Keep `handle` open for the entire lifetime of the virtual camera so
        // `Global\ZhichiVCamFrameV1` remains visible to FrameServer's OpenFileMappingW.
        let map = Self { handle, view };
        view.Value.cast::<Header>().write(Header {
            magic: 0x5A435643, version: 1, width: W as u32, height: H as u32,
            active: AtomicI32::new(0), active_slot: AtomicI32::new(0),
            frame_seq: AtomicI64::new(0), pts_us: AtomicI64::new(0), reserved: [0; 24],
        });
        map.black();
        map.header().active.store(1, Ordering::Release);
        Ok(map)
    }

    fn header(&self) -> &Header { unsafe { &*self.view.Value.cast::<Header>() } }

    unsafe fn slot(&self, index: usize) -> *mut u8 {
        self.view.Value.cast::<u8>().add(size_of::<Header>() + index * BYTES)
    }

    unsafe fn black(&self) {
        for i in 0..2 {
            self.slot(i).write_bytes(16, W*H);
            self.slot(i).add(W*H).write_bytes(128, W*H/2);
        }
    }

    unsafe fn publish(&mut self, src: &[u8], layout: Layout, pts: i64) -> Result<()> {
        let h = self.header();
        let slot = 1 - (h.active_slot.load(Ordering::Relaxed) & 1);
        let dst = slice::from_raw_parts_mut(self.slot(slot as usize), BYTES);
        scale_nv12_to_1280x720(src, layout, dst)?;
        h.pts_us.store(pts, Ordering::Relaxed);
        fence(Ordering::Release);
        h.active_slot.store(slot, Ordering::Release);
        let seq = h.frame_seq.fetch_add(1, Ordering::Release) + 1;
        if seq == 1 {
            log::info!("Remote camera published first decoded NV12 frame ({}x{})", layout.width, layout.height);
        }
        Ok(())
    }
}
impl Drop for Mapping {
    fn drop(&mut self) {
        self.header().active.store(0, Ordering::Release);
        unsafe {
            self.black();
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn registry_key() -> String { format!(r"SOFTWARE\Classes\CLSID\{CLSID}") }

fn ensure_vcam_registered(dll_path: &Path) -> Result<()> {
    ensure!(dll_path.is_file(), "missing {}", dll_path.display());
    let set = |key: &str, name: PCWSTR, data: Vec<u16>| -> Result<()> {
        let key = wide(key.as_ref());
        unsafe {
            RegSetKeyValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), name, REG_SZ.0,
                Some(data.as_ptr().cast()), (data.len() * 2) as u32).ok()?;
        }
        Ok(())
    };
    let key = registry_key();
    set(&key, PCWSTR::null(), wide("Zhichi Virtual Camera".as_ref()))?;
    let server = format!(r"{key}\InprocServer32");
    set(&server, PCWSTR::null(), wide(dll_path.as_os_str()))?;
    set(&server, w!("ThreadingModel"), wide("Both".as_ref()))
}

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) { unsafe { let _ = FreeLibrary(self.0); } }
}

struct Camera {
    camera: IMFVirtualCamera,
    // Keep the entry point's module loaded until after the COM release.
    _module: Library,
}

impl Camera {
    unsafe fn create() -> Result<Self> {
        type Create = unsafe extern "system" fn(i32, i32, i32, PCWSTR, PCWSTR, *const GUID, u32, *mut *mut c_void) -> HRESULT;
        let module = Library(LoadLibraryW(w!("mfsensorgroup.dll"))?);
        let proc = GetProcAddress(module.0, s!("MFCreateVirtualCamera")).context("Windows 11 required")?;
        let create: Create = std::mem::transmute(proc);
        let dll = std::env::current_exe()?.with_file_name("zhichi-vcam.dll");
        ensure_vcam_registered(&dll)?;
        let id = wide(CLSID.as_ref());
        let mut raw = ptr::null_mut();
        // Software source, session lifetime, all users (worker runs as SYSTEM).
        create(0, 0, 1, w!("咫尺远程摄像头"), PCWSTR(id.as_ptr()), ptr::null(), 0, &mut raw).ok()?;
        ensure!(!raw.is_null(), "null virtual camera");
        Ok(Self { camera: IMFVirtualCamera::from_raw(raw), _module: module })
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        unsafe {
            let _ = self.camera.Stop();
            let _ = self.camera.Remove();
            let _ = self.camera.Shutdown();
        }
    }
}

#[derive(Default)]
struct Pending {
    stop: bool,
    frames: VecDeque<CameraPacket>,
}
impl Pending {
    fn push(&mut self, packet: CameraPacket) {
        if self.frames.len() == 3 {
            if let Some(index) = self.frames.iter().position(|p| !p.is_keyframe) {
                self.frames.remove(index);
            } else if packet.is_keyframe {
                self.frames.pop_front();
            } else {
                return;
            }
        }
        self.frames.push_back(packet);
    }
}

#[derive(Default)]
struct Queue {
    pending: Mutex<Pending>,
    available: Condvar,
}
impl Queue {
    fn next(&self) -> Option<CameraPacket> {
        let pending = self.pending.lock().unwrap();
        let mut pending = self.available.wait_while(pending, |p| !p.stop && p.frames.is_empty()).unwrap();
        if pending.stop { None } else { pending.frames.pop_front() }
    }
}

struct Worker {
    input: Arc<Queue>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
pub struct WinCameraController(Mutex<Option<Worker>>);
impl WinCameraController {
    pub fn set_enabled(&self, enabled: bool) -> (bool, u8) {
        let mut worker = self.0.lock().unwrap();
        if enabled && worker.as_ref().is_some_and(|w| !w.thread.is_finished()) {
            return (true, 0); // Live facing switch, keep the registered device.
        }
        if let Some(w) = worker.take() {
            w.input.pending.lock().unwrap().stop = true;
            w.input.available.notify_one();
            let _ = w.thread.join();
        }
        if !enabled { return (false, 0); }
        let input = Arc::new(Queue::default());
        let queue = input.clone();
        let (ready, status) = mpsc::sync_channel(1);
        let thread = thread::Builder::new().name("zhichi-camera".into()).spawn(move || {
            if let Err(e) = unsafe { run(&queue, ready) } {
                log::warn!("Remote camera stopped: {e:#}");
            }
        });
        let Ok(thread) = thread else { return (false, 2) };
        let code = status.recv().unwrap_or(2);
        if code == 0 {
            *worker = Some(Worker { input, thread });
        } else {
            let _ = thread.join();
        }
        (code == 0, code)
    }

    pub fn failed(&self) -> bool {
        self.0.lock().unwrap().as_ref().is_some_and(|w| w.thread.is_finished())
    }

    pub fn push(&self, packet: CameraPacket) {
        if let Some(w) = self.0.lock().unwrap().as_ref() {
            w.input.pending.lock().unwrap().push(packet);
            w.input.available.notify_one();
        }
    }
}
impl Drop for WinCameraController {
    fn drop(&mut self) { self.set_enabled(false); }
}

unsafe fn run(queue: &Queue, ready: mpsc::SyncSender<u8>) -> Result<()> {
    CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    struct Apartment;
    impl Drop for Apartment { fn drop(&mut self) { unsafe { CoUninitialize(); } } }
    let _apt = Apartment;
    MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    struct Foundation;
    impl Drop for Foundation { fn drop(&mut self) { unsafe { let _ = MFShutdown(); } } }
    let _mf = Foundation;
    let camera = match Camera::create() {
        Ok(c) => c,
        Err(e) => { let _ = ready.send(1); return Err(e); }
    };
    let mut decoder = Decoder::new(true, W, H)?;
    let mut map = Mapping::create()?;
    camera.camera.Start(None)?;
    ready.send(0)?;
    let result = decoder.stream(queue, &mut map);
    map.header().active.store(0, Ordering::Release);
    drop(camera);
    result
}

#[derive(Clone, Copy, Debug)]
struct Layout {
    stride: usize,
    rows: usize, // coded luma height; UV begins after padding
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl Layout {
    fn packed(width: usize, height: usize) -> Self {
        Self { stride: width, rows: height, x: 0, y: 0, width, height }
    }

    unsafe fn from_type(mt: &IMFMediaType) -> Result<Self> {
        let size = mt.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as usize, size as u32 as usize);
        ensure!((2..=8192).contains(&w) && (2..=8192).contains(&h), "invalid NV12 format");
        let mut layout = Layout::packed(w, h);
        layout.stride = mt.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(w as u32) as usize;
        ensure!((w..=65536).contains(&layout.stride), "invalid NV12 stride");
        for key in [MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE] {
            let mut area = MFVideoArea::default();
            let bytes = slice::from_raw_parts_mut(ptr::addr_of_mut!(area).cast(), size_of::<MFVideoArea>());
            if mt.GetBlob(&key, bytes, None).is_ok() {
                let (x,y) = (area.OffsetX.value as i32, area.OffsetY.value as i32);
                let (cw,ch) = (area.Area.cx, area.Area.cy);
                if x >= 0 && y >= 0 && cw >= 2 && ch >= 2 && cw <= w as i32 - x && ch <= h as i32 - y {
                    layout.x = x as usize & !1;
                    layout.y = y as usize & !1;
                    layout.width = cw as usize & !1;
                    layout.height = ch as usize & !1;
                    break;
                }
            }
        }
        Ok(layout)
    }
}

fn scale_nv12_to_1280x720(src: &[u8], l: Layout, dst: &mut [u8]) -> Result<()> {
    let Layout { stride, rows, x, y, width, height } = l;
    ensure!(dst.len() == BYTES && width >= 2 && height >= 2 && stride <= 65536 && rows <= 8192 &&
        (width | height | x | y | rows) & 1 == 0 && x+width <= stride && y+height <= rows &&
        src.len() >= stride * (rows + (y+height)/2 - 1) + x+width, "short or invalid NV12 frame");
    if width == W && height == H && stride == W && rows == H {
        dst.copy_from_slice(&src[..BYTES]);
        return Ok(());
    }
    let dw = (W.min(width*H/height) & !1).max(2);
    let dh = (H.min(height*W/width) & !1).max(2);
    let left = ((W-dw)/2) & !1;
    let top = ((H-dh)/2) & !1;
    if dw != W || dh != H {
        dst[..W*H].fill(16);
        dst[W*H..].fill(128);
    }
    // Map luma columns once per frame. UV pairs use the even luma column's
    // corresponding chroma pair so scaling never interchanges U and V.
    let mut columns = [0usize; W];
    for (i, col) in columns[..dw].iter_mut().enumerate() { *col = i*width/dw; }
    for (uv, base, target, step) in [(false,0,0,1), (true,stride*rows,W*H,2)] {
        for row in 0..dh/step {
            let start = base + (y/step + row*height/dh)*stride + x;
            let offset = target + (top/step+row)*W + left;
            let input = &src[start..start+width];
            let output = &mut dst[offset..offset+dw];
            if dw == width {
                output.copy_from_slice(input);
            } else if uv {
                for i in (0..dw).step_by(2) {
                    let col = columns[i] & !1;
                    output[i..i+2].copy_from_slice(&input[col..col+2]);
                }
            } else {
                for (v, &col) in output.iter_mut().zip(&columns) { *v = input[col]; }
            }
        }
    }
    Ok(())
}

unsafe fn enable_dxva(mft: &IMFTransform) -> Result<IMFDXGIDeviceManager> {
    ensure!(mft.GetAttributes()?.GetUINT32(&MF_SA_D3D11_AWARE)? != 0, "MFT has no D3D11 support");
    let mut device = None;
    D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(),
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        None, D3D11_SDK_VERSION, Some(&mut device), None, None)?;
    let device = device.context("D3D11 device")?;
    let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
    let (mut token, mut manager) = (0, None);
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager = manager.context("DXGI manager")?;
    manager.ResetDevice(&device, token)?;
    mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
    Ok(manager)
}

struct Decoder {
    mft: IMFTransform,
    manager: Option<IMFDXGIDeviceManager>,
    layout: Layout,
    info: MFT_OUTPUT_STREAM_INFO,
}

impl Decoder {
    unsafe fn new(hardware: bool, width: usize, height: usize) -> Result<Self> {
        if hardware {
            match Self::configure(true, width, height) {
                Ok(d) => return Ok(d),
                Err(e) => log::warn!("Camera DXVA unavailable, using system-memory MFT: {e:#}"),
            }
        }
        Self::configure(false, width, height)
    }

    unsafe fn configure(hardware: bool, width: usize, height: usize) -> Result<Self> {
        const H264_DECODER: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);
        let mft: IMFTransform = CoCreateInstance(&H264_DECODER, None, CLSCTX_INPROC_SERVER)?;
        let manager = if hardware { Some(enable_dxva(&mft)?) } else { None };
        if let Ok(attrs) = mft.GetAttributes() {
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        }
        let input = MFCreateMediaType()?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        input.SetUINT64(&MF_MT_FRAME_SIZE, (width as u64)<<32 | height as u64)?;
        input.SetUINT64(&MF_MT_FRAME_RATE, 30u64<<32 | 1)?;
        input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        mft.SetInputType(0, &input, 0)?;
        let mut decoder = Self { mft, manager, layout: Layout::packed(width,height), info: Default::default() };
        decoder.select_nv12()?;
        decoder.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        decoder.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(decoder)
    }

    unsafe fn select_nv12(&mut self) -> Result<()> {
        for index in 0..32 {
            let mt = self.mft.GetOutputAvailableType(0,index)?;
            if mt.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                self.mft.SetOutputType(0, &mt, 0)?;
                self.layout = Layout::from_type(&self.mft.GetOutputCurrentType(0)?)?;
                self.info = self.mft.GetOutputStreamInfo(0)?;
                return Ok(());
            }
        }
        bail!("H.264 decoder did not offer NV12")
    }

    unsafe fn stream(&mut self, queue: &Queue, map: &mut Mapping) -> Result<()> {
        let mut expected = None;
        let mut recovering = false;
        while let Some(packet) = queue.next() {
            let gap = expected != Some(packet.seq);
            if gap && !packet.is_keyframe { continue; }
            expected = Some(packet.seq.wrapping_add(1));
            let (w,h) = (packet.width as usize, packet.height as usize);
            ensure!((2..=4096).contains(&w) && (2..=4096).contains(&h), "invalid camera dimensions");
            if let Err(e) = self.decode(&packet, gap, map) {
                log::warn!("Camera decoder reset: {e:#}");
                if recovering { return Err(e); }
                recovering = true;
                *self = Self::new(false,w,h)?;
                if packet.is_keyframe {
                    self.decode(&packet, true, map)?;
                } else {
                    expected = None;
                }
            } else {
                recovering = false;
            }
        }
        Ok(())
    }

    unsafe fn decode(&mut self, p: &CameraPacket, discontinuity: bool, map: &mut Mapping) -> Result<()> {
        let sample = MFCreateSample()?;
        let len = p.data.len() as u32;
        let input = MFCreateMemoryBuffer(len)?;
        let mut bytes = ptr::null_mut();
        input.Lock(&mut bytes, None, None)?;
        ptr::copy_nonoverlapping(p.data.as_ptr(), bytes, p.data.len());
        input.Unlock()?;
        input.SetCurrentLength(len)?;
        sample.AddBuffer(&input)?;
        sample.SetSampleTime((p.pts_us as i64).saturating_mul(10))?;
        sample.SetSampleDuration(333333)?;
        if p.is_keyframe { sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?; }
        if discontinuity { sample.SetUINT32(&MFSampleExtension_Discontinuity, 1)?; }
        if let Err(e) = self.mft.ProcessInput(0,&sample,0) {
            if e.code() != MF_E_NOTACCEPTING { return Err(e.into()); }
            self.drain(map)?;
            self.mft.ProcessInput(0,&sample,0)?;
        }
        self.drain(map)
    }

    unsafe fn drain(&mut self, map: &mut Mapping) -> Result<()> {
        loop {
            let mut output = MFT_OUTPUT_DATA_BUFFER::default();
            if self.info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                let sample = MFCreateSample()?;
                let size = self.info.cbSize.max((self.layout.stride*self.layout.rows*3/2) as u32);
                let buf = MFCreateAlignedMemoryBuffer(size, self.info.cbAlignment.saturating_sub(1))?;
                sample.AddBuffer(&buf)?;
                output.pSample = ManuallyDrop::new(Some(sample));
            }
            let result = self.mft.ProcessOutput(0, slice::from_mut(&mut output), &mut 0);
            let sample = ManuallyDrop::take(&mut output.pSample);
            drop(ManuallyDrop::take(&mut output.pEvents));
            match result {
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.select_nv12()?;
                    continue;
                }
                Err(e) => return Err(e.into()),
                Ok(_) => {}
            }
            if output.dwStatus & 0x300 == 0x300 { continue; }
            let sample = sample.context("missing decoder output")?;
            let pts = sample.GetSampleTime().unwrap_or_default()/10;
            let buffer = sample.GetBufferByIndex(0)?;
            let mut layout = self.layout;
            if let Ok(two) = buffer.cast::<IMF2DBuffer2>() {
                let (mut first, mut base, mut pitch, mut len) = (ptr::null_mut(),ptr::null_mut(),0,0);
                two.Lock2DSize(MF2DBuffer_LockFlags_Read,&mut first,&mut pitch,&mut base,&mut len)?;
                let offset = (first as usize).wrapping_sub(base as usize);
                let result = if pitch > 0 && offset < len as usize {
                    layout.stride = pitch as usize;
                    let data = slice::from_raw_parts(first, len as usize - offset);
                    map.publish(data,layout,pts)
                } else { Err(anyhow!("invalid NV12 surface")) };
                two.Unlock2D()?;
                result?;
            } else {
                let (mut bytes, mut len) = (ptr::null_mut(), 0);
                buffer.Lock(&mut bytes,None,Some(&mut len))?;
                let result = map.publish(slice::from_raw_parts(bytes,len as usize), layout,pts);
                buffer.Unlock()?;
                result?;
            }
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH,0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING,0);
            if self.manager.is_some() { let _ = self.mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER,0); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_layout_matches_dll() {
        use std::mem::offset_of;
        assert_eq!(size_of::<Header>(), 64);
        assert_eq!(offset_of!(Header, active), 16);
        assert_eq!(offset_of!(Header, active_slot), 20);
        assert_eq!(offset_of!(Header, frame_seq), 24);
        assert_eq!(offset_of!(Header, pts_us), 32);
        assert_eq!(MAP_SIZE, 2_764_864);
    }

    #[test]
    fn landscape_exact_copy() {
        let src: Vec<u8> = (0..BYTES).map(|i| i as u8).collect();
        let mut dst = vec![0; BYTES];
        scale_nv12_to_1280x720(&src, Layout::packed(W,H), &mut dst).unwrap();
        assert_eq!(src, dst);
    }

    #[test]
    fn portrait_centered_with_neutral_bars() {
        let mut src = vec![155; BYTES];
        for uv in src[W*H..].chunks_exact_mut(2) { uv.copy_from_slice(&[51, 217]); }
        let mut dst = vec![0; BYTES];
        scale_nv12_to_1280x720(&src, Layout::packed(H,W), &mut dst).unwrap();
        for row in dst[..W*H].chunks_exact(W) {
            assert!(row[..438].iter().chain(&row[842..]).all(|&y| y == 16));
            assert!(row[438..842].iter().all(|&y| y == 155));
        }
        for row in dst[W*H..].chunks_exact(W) {
            assert!(row[..438].iter().chain(&row[842..]).all(|&v| v == 128));
            assert!(row[438..842].chunks_exact(2).all(|uv| uv == [51,217]));
        }
    }

    #[test]
    fn stride_aperture_and_bounds() {
        let l = Layout { stride: 1344, rows: 736, x: 8, y: 4, width: W, height: H };
        let mut src = vec![0; l.stride*l.rows*3/2];
        src[4*l.stride+8] = 42;
        src[(l.rows+2)*l.stride+8] = 93;
        let mut dst = vec![0; BYTES];
        scale_nv12_to_1280x720(&src, l, &mut dst).unwrap();
        assert_eq!((dst[0],dst[W*H]), (42,93));
        assert!(scale_nv12_to_1280x720(&src[..BYTES],l,&mut dst).is_err());
    }

    #[test]
    fn registration_without_machine_changes() {
        assert_eq!(registry_key(), r"SOFTWARE\Classes\CLSID\{7C5D8A21-4B39-4E8A-9F12-6A3E7B4C9101}");
        assert_eq!(wide("咫尺".as_ref()), [0x54ab, 0x5c3a, 0]);
        assert!(ensure_vcam_registered(Path::new("")).is_err());
        let descriptor = security_descriptor().unwrap();
        assert!(!descriptor.0.0.is_null());
        let text = unsafe { SDDL.to_string().unwrap() };
        for sid in ["LS","AU","AC"] { assert!(text.contains(&format!("(A;;GR;;;{sid})"))); }
    }

    #[test]
    fn bounded_queue_prefers_keyframes() {
        let mut q = Pending::default();
        for seq in 0..6 {
            q.push(CameraPacket {
                seq, is_keyframe: seq % 3 == 0, width: 1280, height: 720,
                pts_us: 0, data: bytes::Bytes::new(),
            });
        }
        assert_eq!(q.frames.iter().map(|p| p.seq).collect::<Vec<_>>(), [0,3,5]);
    }
}
