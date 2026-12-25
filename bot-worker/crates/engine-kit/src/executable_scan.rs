//! What launch code asks the file system. The questions are a trait so that
//! Windows search order can be checked on any machine.
use crate::env::Platform;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileInfo {
    pub is_file: bool,
    pub is_dir: bool,
    pub size: u64,
}

pub trait Files {
    /// `accessSync(file, X_OK)` (`F_OK` on Windows) and `statSync(file).isFile()`.
    fn runnable(&self, file: &str, platform: Platform) -> bool;
    /// `statSync`, following links.
    fn stat(&self, file: &str) -> Option<FileInfo>;
    /// The first `limit` bytes of a file.
    fn read(&self, file: &str, limit: usize) -> Option<Vec<u8>>;
}

/// The real file system. Short synchronous calls, as in the original.
#[derive(Clone, Copy, Debug, Default)]
pub struct Disk;

impl Files for Disk {
    fn runnable(&self, file: &str, platform: Platform) -> bool {
        accessible(file, platform) && std::fs::metadata(file).is_ok_and(|info| info.is_file())
    }

    fn stat(&self, file: &str) -> Option<FileInfo> {
        let info = std::fs::metadata(file).ok()?;
        Some(FileInfo { is_file: info.is_file(), is_dir: info.is_dir(), size: info.len() })
    }

    fn read(&self, file: &str, limit: usize) -> Option<Vec<u8>> {
        use std::io::Read;
        let mut content = Vec::new();
        std::fs::File::open(file).ok()?.take(limit as u64).read_to_end(&mut content).ok()?;
        Some(content)
    }
}

#[cfg(unix)]
fn accessible(file: &str, platform: Platform) -> bool {
    let Ok(name) = std::ffi::CString::new(file) else { return false };
    let mode = if platform.is_windows() { libc::F_OK } else { libc::X_OK };
    // SAFETY: `name` is a valid C string for the duration of the call.
    unsafe { libc::access(name.as_ptr(), mode) == 0 }
}

#[cfg(windows)]
fn accessible(file: &str, _platform: Platform) -> bool {
    std::path::Path::new(file).exists()
}
