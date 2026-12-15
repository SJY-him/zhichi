use super::{ControlMessage as Msg, HostRuntimeState};
use anyhow::{bail, ensure, Context, Result};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc::Sender;
use zhichi_proto::SharedFileEntry;

const MAX_SIZE: u64 = 2 * 1024 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;
pub(super) type Bulk = (Msg, Option<Arc<AtomicBool>>);

fn sanitize_filename(name: &str) -> Option<String> {
    if name.is_empty() || name.len() > 200 || name.ends_with(['.', ' '])
        || name.chars().any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c))
        || name.to_ascii_lowercase().ends_with(".zhichi.part")
    {
        return None;
    }
    // Device names remain reserved even when followed by an extension.
    let base = name.split('.').next()?.trim_end().to_ascii_uppercase();
    if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || base.strip_prefix("COM").or_else(|| base.strip_prefix("LPT"))
            .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
    {
        return None;
    }
    Some(name.to_owned())
}

fn regular(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return false; } // reparse point
    }
    meta.is_file()
}

fn list(dir: &Path) -> Result<Vec<SharedFileEntry>> {
    fs::create_dir_all(dir)?;
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)?.flatten() {
        let Some(name) = entry.file_name().to_str().and_then(sanitize_filename) else { continue };
        let Ok(meta) = entry.metadata() else { continue };
        if !regular(&meta) { continue; }
        let modified_unix_ms = meta.modified().ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        files.push(SharedFileEntry { name, size: meta.len(), modified_unix_ms });
    }
    files.sort_unstable_by_key(|f| std::cmp::Reverse(f.modified_unix_ms));
    files.truncate(256);
    Ok(files)
}

// MoveFileW fails if the destination exists, including when another writer wins a race.
#[cfg(windows)]
fn publish(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" { fn MoveFileW(from: *const u16, to: *const u16) -> i32; }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
    if unsafe { MoveFileW(wide(src).as_ptr(), wide(dst).as_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::hard_link(src, dst)?;
    fs::remove_file(src)
}

struct Upload {
    id: u32,
    part: PathBuf,
    file: Option<File>,
    name: String,
    size: u64,
    written: u64,
}

impl Drop for Upload {
    fn drop(&mut self) {
        drop(self.file.take());
        if !self.part.as_os_str().is_empty() { let _ = fs::remove_file(&self.part); }
    }
}

impl Upload {
    fn start(dir: &Path, id: u32, name: &str, size: u64) -> Result<Self> {
        let name = sanitize_filename(name).context("文件名无效")?;
        ensure!(size <= MAX_SIZE, "文件超过 2 GiB");
        fs::create_dir_all(dir)?;
        let part = dir.join(format!(".{id}.zhichi.part"));
        let file = File::options().write(true).create_new(true).open(&part)?;
        Ok(Self { id, part, file: Some(file), name, size, written: 0 })
    }

    fn chunk(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        ensure!(offset == self.written && !data.is_empty()
            && data.len() as u64 <= self.size - self.written, "文件分块无效");
        self.file.as_mut().unwrap().write_all(data)?;
        self.written += data.len() as u64;
        Ok(())
    }

    fn finish(mut self) -> Result<String> {
        let mut file = self.file.take().unwrap();
        file.flush()?;
        ensure!(self.written == self.size && file.metadata()?.len() == self.size, "文件不完整");
        drop(file);
        let path = Path::new(&self.name);
        let stem = path.file_stem().unwrap().to_str().unwrap();
        let ext = &self.name[stem.len()..];
        for n in 0..100_000 {
            let candidate = if n == 0 {
                self.name.clone()
            } else {
                let suffix = format!(" ({n}){ext}");
                let mut prefix = stem;
                while prefix.len() + suffix.len() > 200 && !prefix.is_empty() {
                    prefix = &prefix[..prefix.char_indices().next_back().unwrap().0];
                }
                ensure!(!prefix.is_empty(), "文件名过长");
                format!("{prefix}{suffix}")
            };
            match publish(&self.part, &self.part.with_file_name(&candidate)) {
                Ok(()) => {
                    self.part.clear();
                    return Ok(candidate);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        bail!("文件重名过多")
    }
}

async fn download(dir: PathBuf, id: u32, name: String, bulk: Sender<Bulk>,
                  cancel: Arc<AtomicBool>, stop: Arc<AtomicBool>) -> Result<()> {
    let name = sanitize_filename(&name).context("文件名无效")?;
    let path = dir.join(&name);
    ensure!(regular(&tokio::fs::symlink_metadata(&path).await?), "文件不可用");
    let mut opts = tokio::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    opts.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    let mut file = opts.open(path).await?;
    let meta = file.metadata().await?;
    ensure!(regular(&meta) && meta.len() <= MAX_SIZE, "文件不可用或超过 2 GiB");
    let size = meta.len();
    let send = |msg| bulk.send((msg, Some(cancel.clone())));
    if stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) { return Ok(()); }
    send(Msg::FileOffer { transfer_id: id, name, size }).await?;
    let mut offset = 0;
    while offset < size {
        if stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) { return Ok(()); }
        let mut data = vec![0; (size - offset).min(CHUNK as u64) as usize];
        file.read_exact(&mut data).await?;
        let len = data.len() as u64;
        send(Msg::FileChunk { transfer_id: id, offset, data: data.into() }).await?;
        offset += len;
    }
    if !stop.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
        send(Msg::FileComplete { transfer_id: id }).await?;
    }
    Ok(())
}

struct Download {
    id: u32,
    cancel: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Download {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.task.abort();
    }
}

#[derive(Default)]
pub(super) struct Transfers {
    upload: Option<Sender<Msg>>,
    download: Option<Download>,
    listing: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Transfers {
    fn drop(&mut self) {
        if let Some(task) = self.listing.take() { task.abort(); }
    }
}

// One bounded FIFO per session keeps filesystem calls off the input and video runtime.
fn upload_worker(
    mut rx: tokio::sync::mpsc::Receiver<Msg>, state: Arc<HostRuntimeState>,
    ctrl: Sender<Msg>, stop: Arc<AtomicBool>,
) {
    let mut upload: Option<Upload> = None;
    while let Some(msg) = rx.blocking_recv() {
        if stop.load(Ordering::Relaxed) { break; }
        let (id, result) = match msg {
            Msg::FileOffer { transfer_id: id, name, size } => {
                upload = None;
                match Upload::start(&state.effective_share_dir(), id, &name, size) {
                    Ok(u) => { upload = Some(u); continue; }
                    Err(e) => (id, Err(e)),
                }
            }
            Msg::FileChunk { transfer_id: id, offset, data } => {
                let Some(u) = upload.as_mut().filter(|u| u.id == id) else { continue };
                match u.chunk(offset, &data) {
                    Ok(()) => continue,
                    Err(e) => { upload = None; (id, Err(e)) }
                }
            }
            Msg::FileComplete { transfer_id: id } => {
                if !upload.as_ref().is_some_and(|u| u.id == id) { continue; }
                (id, upload.take().unwrap().finish())
            }
            Msg::FileCancel { transfer_id: id } | Msg::FileAck { transfer_id: id, .. } => {
                if upload.as_ref().is_some_and(|u| u.id == id) { upload = None; }
                continue;
            }
            _ => continue,
        };
        if ctrl.blocking_send(Msg::FileAck {
            transfer_id: id, ok: result.is_ok(), message: result.unwrap_or_else(|e| e.to_string()),
        }).is_err() { break; }
    }
}

impl Transfers {
    pub(super) async fn handle(&mut self, msg: Msg, state: &Arc<HostRuntimeState>,
                               ctrl: &Sender<Msg>, bulk: &Sender<Bulk>, stop: &Arc<AtomicBool>) {
        match msg {
            Msg::FileListRequest => {
                if self.listing.as_ref().is_some_and(|t| !t.is_finished()) { return; }
                let dir = state.effective_share_dir();
                let ctrl = ctrl.clone();
                self.listing = Some(tokio::spawn(async move {
                    let response = match tokio::task::spawn_blocking(move || list(&dir)).await {
                        Ok(Ok(entries)) => Msg::FileListResponse(entries),
                        _ => Msg::FileAck { transfer_id: 0, ok: false, message: "无法读取共享文件夹".into() },
                    };
                    let _ = ctrl.send(response).await;
                }));
                return;
            }
            Msg::FileDownloadRequest { transfer_id: id, name } => {
                let dir = state.effective_share_dir();
                let (ctrl, bulk, stop) = (ctrl.clone(), bulk.clone(), stop.clone());
                let cancel = Arc::new(AtomicBool::new(false));
                let flag = cancel.clone();
                let task = tokio::spawn(async move {
                    if let Err(e) = download(dir, id, name, bulk, flag, stop).await {
                        let _ = ctrl.send(Msg::FileAck {
                            transfer_id: id, ok: false, message: e.to_string(),
                        }).await;
                    }
                });
                self.download = Some(Download { id, cancel, task });
                return;
            }
            Msg::FileCancel { transfer_id: id } | Msg::FileAck { transfer_id: id, .. } => {
                if self.download.as_ref().is_some_and(|d| d.id == id) { self.download = None; }
            }
            Msg::FileOffer { .. } if self.upload.is_none() => {
                let (tx, rx) = tokio::sync::mpsc::channel(8);
                let (state, ctrl, stop) = (state.clone(), ctrl.clone(), stop.clone());
                tokio::task::spawn_blocking(move || upload_worker(rx, state, ctrl, stop));
                self.upload = Some(tx);
            }
            _ => {}
        }
        if let Some(tx) = &self.upload {
            let _ = tx.send(msg).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!("zhichi-{}", rand::random::<u64>()))
    }

    #[test]
    fn filenames() {
        for s in ["", ".", "..", "x.", "x ", "x/y", "x\\y", "x:y", "*", "?", "\"",
                  "<", ">", "|", "\n", "lpt1.txt", "NUL", ".8.ZHICHI.part", &"图".repeat(67)] {
            assert!(sanitize_filename(s).is_none(), "{s:?}");
        }
        assert!(sanitize_filename(&"a".repeat(200)).is_some());
        assert!(sanitize_filename("图 (2).png").is_some());
    }

    #[test]
    fn upload_cleanup_and_collisions() {
        let dir = temp();
        assert!(Upload::start(&dir, 1, "x", MAX_SIZE + 1).is_err());
        let mut u = Upload::start(&dir, 1, "x", 1).unwrap();
        assert!(u.chunk(1, b"a").is_err());
        assert!(u.chunk(0, b"aa").is_err());
        assert!(u.finish().is_err());
        assert!(!dir.join(".1.zhichi.part").exists());
        let unfinished = Upload::start(&dir, 1, "temp", 1).unwrap();
        for name in ["a.txt", "a (1).txt", "a (2).txt"] {
            let mut u = Upload::start(&dir, 2, "a.txt", 3).unwrap();
            u.chunk(0, b"ab").unwrap();
            u.chunk(2, b"c").unwrap();
            assert_eq!(u.finish().unwrap(), name);
            assert_eq!(fs::read(dir.join(name)).unwrap(), b"abc");
        }
        assert_eq!(list(&dir).unwrap().len(), 3);
        drop(unfinished);
        assert!(!dir.join(".1.zhichi.part").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn streaming_and_cancel() {
        let dir = temp();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("x"), vec![7; CHUNK+3]).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let flag = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(download(dir.clone(), 7, "x".into(), tx.clone(), flag.clone(), flag.clone()));
        assert!(matches!(rx.recv().await.unwrap().0, Msg::FileOffer { transfer_id: 7, .. }));
        for (pos, len) in [(0, CHUNK), (CHUNK as u64, 3)] {
            let Msg::FileChunk { offset, data, .. } = rx.recv().await.unwrap().0 else { panic!() };
            assert_eq!(offset, pos);
            assert_eq!(data.as_ref(), vec![7; len].as_slice());
        }
        assert_eq!(rx.recv().await.unwrap().0, Msg::FileComplete { transfer_id: 7 });
        task.await.unwrap().unwrap();
        flag.store(true, Ordering::Relaxed);
        download(dir.clone(), 8, "x".into(), tx, flag.clone(), flag).await.unwrap();
        assert!(rx.recv().await.is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn upload_worker_cancels_and_cleans_on_disconnect() {
        let dir = temp();
        let state = Arc::new(HostRuntimeState::new(dir.join("host.toml"), Default::default()));
        let share = state.effective_share_dir();
        let (ctrl, mut replies) = tokio::sync::mpsc::channel(4);
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        let worker = tokio::task::spawn_blocking(move || {
            upload_worker(rx, state, ctrl, Arc::new(AtomicBool::new(false)))
        });
        let offer = |id, size| Msg::FileOffer { transfer_id: id, name: "f".into(), size };
        tx.send(offer(2, 4)).await.unwrap();
        tx.send(Msg::FileCancel { transfer_id: 2 }).await.unwrap();
        tx.send(offer(3, 4)).await.unwrap();
        tx.send(Msg::FileChunk {
            transfer_id: 3, offset: 1, data: vec![7].into(),
        }).await.unwrap();
        assert!(matches!(replies.recv().await, Some(Msg::FileAck { transfer_id: 3, ok: false, .. })));
        assert!(!share.join(".2.zhichi.part").exists());
        assert!(!share.join(".3.zhichi.part").exists());
        tx.send(offer(4, 0)).await.unwrap();
        tx.send(Msg::FileComplete { transfer_id: 4 }).await.unwrap();
        assert!(matches!(replies.recv().await, Some(Msg::FileAck { transfer_id: 4, ok: true, .. })));
        tx.send(offer(5, 10)).await.unwrap();
        drop(tx);
        worker.await.unwrap();
        assert_eq!(fs::read_dir(&share).unwrap().count(), 1);
        assert!(share.join("f").is_file());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn share_path_and_reload() {
        let dir = temp();
        let path = dir.join("zhichi-host.toml");
        let host = HostRuntimeState::new(path.clone(), Default::default());
        let gui = HostRuntimeState::new(path, Default::default());
        assert_eq!(host.effective_share_dir(), dir.join("Share"));
        gui.set_share_dir(" custom ".into()).unwrap();
        host.reload_from_disk().unwrap();
        assert_eq!(host.effective_share_dir(), PathBuf::from("custom"));
        fs::remove_dir_all(dir).unwrap();
    }
}
