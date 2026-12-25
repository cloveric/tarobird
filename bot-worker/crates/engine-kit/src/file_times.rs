//! `statSync` with the exact numbers Node prints: they go into signatures and
//! revisions that must stay the same when the native worker takes over.
use std::io;

use tb_js::JsError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileTimes {
    pub is_file: bool,
    pub is_dir: bool,
    pub is_link: bool,
    pub dev: u64,
    pub size: u64,
    pub ino: u64,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
}

impl FileTimes {
    pub fn read(file: &str) -> Option<Self> {
        Self::stat(file).ok()
    }

    /// `statSync(file)`, or `lstatSync` with `follow` off. Fails with Node's
    /// error codes.
    pub fn stat(file: &str) -> Result<Self, JsError> {
        system(file, true).map_err(|error| tb_js::fs::io_error(&error, "stat", Some(file.as_ref())))
    }

    pub fn lstat(file: &str) -> Result<Self, JsError> {
        system(file, false).map_err(|error| tb_js::fs::io_error(&error, "lstat", Some(file.as_ref())))
    }

    pub fn mtime_ms(&self) -> f64 {
        ms(self.mtime_ns)
    }

    pub fn ctime_ms(&self) -> f64 {
        ms(self.ctime_ns)
    }
}

/// `sec * 1000 + nsec / 1000000` in doubles; another order of the operations
/// gives other last digits.
fn ms(ns: i128) -> f64 {
    ns.div_euclid(1_000_000_000) as f64 * 1e3 + ns.rem_euclid(1_000_000_000) as f64 / 1e6
}

#[cfg(unix)]
fn system(file: &str, follow: bool) -> io::Result<FileTimes> {
    let info = if follow { std::fs::metadata(file)? } else { std::fs::symlink_metadata(file)? };
    Ok(of(&info))
}

#[cfg(unix)]
pub(crate) fn of(info: &std::fs::Metadata) -> FileTimes {
    use std::os::unix::fs::MetadataExt;
    let ns = |seconds: i64, nanos: i64| i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
    FileTimes {
        is_file: info.is_file(),
        is_dir: info.is_dir(),
        is_link: info.is_symlink(),
        dev: info.dev(),
        size: info.len(),
        ino: info.ino(),
        mtime_ns: ns(info.mtime(), info.mtime_nsec()),
        ctime_ns: ns(info.ctime(), info.ctime_nsec()),
    }
}

/// The standard library shows neither the change time nor the file number.
#[cfg(windows)]
fn system(file: &str, follow: bool) -> io::Result<FileTimes> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES};

    let flags = FILE_FLAG_BACKUP_SEMANTICS | if follow { 0 } else { FILE_FLAG_OPEN_REPARSE_POINT };
    let mut info = of(&std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(flags).open(file)?)?;
    if info.is_link {
        // libuv gives a link the length of its target, as Unix does.
        info.size = std::fs::read_link(file)?.to_string_lossy().len() as u64;
    }
    Ok(info)
}

#[cfg(windows)]
pub(crate) fn of(file: &std::fs::File) -> io::Result<FileTimes> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    };

    let handle = file.as_raw_handle();
    // SAFETY: the handle is open, and both structures are plain data of the
    // size given to the calls that fill them.
    let (basic, info) = unsafe {
        let mut basic: FILE_BASIC_INFO = std::mem::zeroed();
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        let size = size_of::<FILE_BASIC_INFO>() as u32;
        if GetFileInformationByHandleEx(handle, FileBasicInfo, (&raw mut basic).cast(), size) == 0 || GetFileInformationByHandle(handle, &mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        (basic, info)
    };
    let kind = file.metadata()?;
    // Hundreds of nanoseconds since 1601.
    let ns = |time: i64| (i128::from(time) - 116_444_736_000_000_000) * 100;
    Ok(FileTimes {
        is_file: kind.is_file(),
        is_dir: kind.is_dir(),
        is_link: kind.is_symlink(),
        dev: u64::from(info.dwVolumeSerialNumber),
        size: if kind.is_dir() { 0 } else { u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow) },
        ino: u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
        mtime_ns: ns(basic.LastWriteTime),
        ctime_ns: ns(basic.ChangeTime),
    })
}

/// The same for an open file.
pub(crate) fn of_open(file: &std::fs::File) -> io::Result<FileTimes> {
    #[cfg(unix)]
    return file.metadata().map(|info| of(&info));
    #[cfg(windows)]
    return of(file);
}

/// `${stat.dev}:${stat.ino}` of an open file.
pub fn identity(file: &std::fs::File) -> io::Result<String> {
    of_open(file).map(|times| format!("{}:{}", times.dev, times.ino))
}

/// `realpathSync`. The system's own call also corrects upper and lower case,
/// which would give another string than Node's for the same file.
pub fn real_path(file: &str) -> io::Result<String> {
    tb_js::fs::realpath_sync(file).map_err(|(_, _, error)| error)
}
