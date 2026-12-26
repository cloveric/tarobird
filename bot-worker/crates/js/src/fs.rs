//! `node:fs/promises` with Node's error codes and messages. Blocking calls run
//! on the small blocking pool, never on the event loop.
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use tokio::fs;
use tokio::io::AsyncWriteExt;

use crate::error::{JsError, Res};
use crate::path::{is_sep, plain, resolve, root_with_separators};
use crate::promise::blocking;

/// The standard library does not name this kind yet.
#[cfg(unix)]
const ELOOP: i32 = if cfg!(any(target_os = "linux", target_os = "android")) { 40 } else { 62 };

fn code_of(error: &io::Error) -> &'static str {
    use io::ErrorKind::*;
    #[cfg(unix)]
    if let Some(raw) = error.raw_os_error() {
        // Kinds the standard library does not separate the way Node does.
        match raw {
            1 => return "EPERM",
            13 => return "EACCES",
            16 => return "EBUSY",
            22 => return "EINVAL",
            23 => return "ENFILE",
            24 => return "EMFILE",
            ELOOP => return "ELOOP",
            _ => {}
        }
    }
    #[cfg(windows)]
    if let Some(raw) = error.raw_os_error() {
        match raw {
            // ERROR_TOO_MANY_OPEN_FILES
            4 => return "EMFILE",
            // ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD
            5 | 1314 => return "EPERM",
            32 | 33 => return "EBUSY",
            // ERROR_INVALID_NAME, also for a part of the path that is too long.
            123 => return "ENOENT",
            // ERROR_CANT_RESOLVE_FILENAME
            1921 => return "ELOOP",
            _ => {}
        }
    }
    match error.kind() {
        NotFound => "ENOENT",
        PermissionDenied => "EACCES",
        AlreadyExists => "EEXIST",
        NotADirectory => "ENOTDIR",
        IsADirectory => "EISDIR",
        DirectoryNotEmpty => "ENOTEMPTY",
        StorageFull => "ENOSPC",
        ReadOnlyFilesystem => "EROFS",
        CrossesDevices => "EXDEV",
        ResourceBusy => "EBUSY",
        InvalidFilename => "ENAMETOOLONG",
        InvalidInput => "EINVAL",
        Unsupported => "ENOTSUP",
        ConnectionRefused => "ECONNREFUSED",
        ConnectionReset => "ECONNRESET",
        BrokenPipe => "EPIPE",
        AddrInUse => "EADDRINUSE",
        TimedOut => "ETIMEDOUT",
        _ => "EIO",
    }
}

fn text_of(code: &str) -> &'static str {
    match code {
        "ENOENT" => "no such file or directory",
        "EACCES" => "permission denied",
        "EPERM" => "operation not permitted",
        "EEXIST" => "file already exists",
        "ENOTDIR" => "not a directory",
        "EISDIR" => "illegal operation on a directory",
        "ENOTEMPTY" => "directory not empty",
        "ENOSPC" => "no space left on device",
        "EROFS" => "read-only file system",
        "EXDEV" => "cross-device link not permitted",
        "EBUSY" => "resource busy or locked",
        "EINVAL" => "invalid argument",
        "ENAMETOOLONG" => "name too long",
        "ELOOP" => "too many symbolic links encountered",
        "EMFILE" => "too many open files",
        "ENFILE" => "file table overflow",
        "ENOTSUP" => "operation not supported on socket",
        "ECONNREFUSED" => "connection refused",
        "ECONNRESET" => "connection reset by peer",
        "EPIPE" => "broken pipe",
        "EADDRINUSE" => "address already in use",
        "ETIMEDOUT" => "connection timed out",
        _ => "i/o error",
    }
}

/// The error Node throws for a failed system call.
pub fn io_error(error: &io::Error, call: &str, path: Option<&Path>) -> JsError {
    let code = code_of(error);
    let mut message = format!("{code}: {}", text_of(code));
    if !call.is_empty() {
        message.push_str(&format!(", {call}"));
    }
    if let Some(path) = path {
        message.push_str(&format!(" '{}'", path.display()));
    }
    JsError::new(message).with_code(code)
}

fn at<T>(result: io::Result<T>, call: &str, path: &Path) -> Res<T> {
    result.map_err(|error| io_error(&error, call, Some(path)))
}

pub fn is_missing(error: &JsError) -> bool {
    error.has_code("ENOENT")
}

/// `Ok(None)` when the file does not exist.
pub fn optional<T>(result: Res<T>) -> Res<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

pub async fn read(path: impl AsRef<Path>) -> Res<Vec<u8>> {
    at(fs::read(path.as_ref()).await, "open", path.as_ref())
}

/// UTF-8 text; invalid bytes become U+FFFD as in Node.
pub async fn read_text(path: impl AsRef<Path>) -> Res<String> {
    let bytes = read(path).await?;
    Ok(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    })
}

/// How `write` opens its file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Flag {
    /// `w`
    Replace,
    /// `wx`
    CreateNew,
    /// `a`
    Append,
}

/// `writeFile(path, data, { mode, flag })`. `mode` applies to a new file.
pub async fn write(path: impl AsRef<Path>, data: impl AsRef<[u8]>, mode: Option<u32>, flag: Flag) -> Res {
    let path = path.as_ref();
    let mut options = fs::OpenOptions::new();
    match flag {
        Flag::Replace => options.write(true).create(true).truncate(true),
        Flag::CreateNew => options.write(true).create_new(true),
        Flag::Append => options.append(true).create(true),
    };
    #[cfg(unix)]
    if let Some(mode) = mode {
        options.mode(mode);
    }
    let _ = mode;
    let mut file = at(options.open(path).await, "open", path)?;
    at(file.write_all(data.as_ref()).await, "write", path)?;
    at(file.flush().await, "write", path)
}

/// `mkdir(path, { recursive: true, mode })`
pub async fn mkdir_all(path: impl AsRef<Path>, mode: Option<u32>) -> Res {
    let (path, whole) = (path.as_ref(), path.as_ref().to_owned());
    at(blocking(move || make_with_parents(whole, mode)).await?, "mkdir", path)
}

/// Step by step as Node does it. The standard library reports `EEXIST` when
/// another process removes the directory between the failed creation and the
/// check that follows; Node reports `ENOENT` there, and the file mutex retries
/// on exactly that.
fn make_with_parents(path: PathBuf, mode: Option<u32>) -> io::Result<()> {
    use io::ErrorKind::{AlreadyExists, NotADirectory};
    // The error can stay although the parent is there: a name that Windows does
    // not allow, a folder in `/proc`. Each path is tried a second time only.
    let mut tried: Vec<PathBuf> = Vec::new();
    let mut pending = vec![path];
    while let Some(next) = pending.pop() {
        // CreateDirectory reports access denied even for an existing drive root.
        #[cfg(windows)]
        if next.has_root() && next.parent().is_none() && next.is_dir() {
            continue;
        }
        let error = match make(&next, mode) {
            Ok(()) => continue,
            Err(error) => error,
        };
        match code_of(&error) {
            "EACCES" | "ENOSPC" | "ENOTDIR" | "EPERM" => return Err(error),
            "ENOENT" if tried.contains(&next) => return Err(error),
            "ENOENT" => {
                tried.push(next.clone());
                if let Some(parent) = next.parent().filter(|parent| !parent.as_os_str().is_empty()) {
                    let parent = parent.to_owned();
                    pending.push(next);
                    pending.push(parent);
                } else if pending.is_empty() {
                    return Err(AlreadyExists.into());
                }
            }
            code => {
                let below_a_file = code == "EEXIST" && !pending.is_empty();
                match std::fs::metadata(&next) {
                    Ok(info) if info.is_dir() => {}
                    _ if below_a_file => return Err(NotADirectory.into()),
                    Ok(_) => return Err(AlreadyExists.into()),
                    Err(missing) => return Err(missing),
                }
            }
        }
    }
    Ok(())
}

/// `mkdir(path, { mode })`
pub async fn mkdir(path: impl AsRef<Path>, mode: Option<u32>) -> Res {
    let (path, whole) = (path.as_ref(), path.as_ref().to_owned());
    at(blocking(move || make(&whole, mode)).await?, "mkdir", path)
}

fn make(path: &Path, mode: Option<u32>) -> io::Result<()> {
    #[cfg_attr(windows, allow(unused_mut, reason = "there is no mode to set"))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    if let Some(mode) = mode {
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, mode);
    }
    let _ = mode;
    builder.create(path)
}

/// `process.getuid?.()`
pub fn uid() -> Option<u32> {
    #[cfg(unix)]
    // SAFETY: has no arguments and cannot fail.
    return Some(unsafe { libc::getuid() });
    #[cfg(windows)]
    return None;
}

/// A directory of this user itself, not a link to one.
pub fn is_own_directory(path: impl AsRef<Path>) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|info| {
        #[cfg(unix)]
        let own = Some(std::os::unix::fs::MetadataExt::uid(&info)) == uid();
        #[cfg(not(unix))]
        let own = true;
        info.is_dir() && own
    })
}

/// `mkdirSync(path, { mode: 0o700 })`
pub fn mkdir_private_sync(path: impl AsRef<Path>) -> Res {
    at(make(path.as_ref(), Some(0o700)), "mkdir", path.as_ref())
}

/// `mkdtemp(prefix)`: a new directory only its owner can read, named by six
/// letters and digits after the prefix.
pub async fn mkdtemp(prefix: impl Into<String>) -> Res<String> {
    let prefix = prefix.into();
    let whole = prefix.clone();
    temporary(blocking(move || make_temporary(&whole)).await?, &prefix)
}

/// `mkdtempSync(prefix)`
pub fn mkdtemp_sync(prefix: &str) -> Res<String> {
    temporary(make_temporary(prefix), prefix)
}

fn temporary(made: io::Result<String>, prefix: &str) -> Res<String> {
    at(made, "mkdtemp", Path::new(&format!("{prefix}XXXXXX")))
}

fn make_temporary(prefix: &str) -> io::Result<String> {
    const LETTERS: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    loop {
        let suffix: String = crate::hash::random_bytes(6).iter().map(|byte| char::from(LETTERS[usize::from(*byte) % LETTERS.len()])).collect();
        let directory = format!("{prefix}{suffix}");
        match make(Path::new(&directory), Some(0o700)) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            made => return made.map(|()| directory),
        }
    }
}

/// Waits, for little more than a second, until nobody has the target open.
/// Windows refuses to replace a file while somebody reads it, and several Bots
/// read and replace the same files when they start together.
pub async fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Res {
    let (from, to) = (from.as_ref(), to.as_ref());
    patiently(cfg!(windows), async || fs::rename(from, to).await).await.map_err(|error| error_between(&error, "rename", from, to))
}

async fn patiently(windows: bool, attempt: impl AsyncFn() -> io::Result<()>) -> io::Result<()> {
    let mut wait = 10;
    loop {
        match attempt().await {
            Err(error) if windows && wait <= 640 && matches!(code_of(&error), "EPERM" | "EACCES" | "EBUSY") => {}
            done => return done,
        }
        tokio::time::sleep(Duration::from_millis(wait)).await;
        wait *= 2;
    }
}

/// The error of a call with a source and a target.
fn error_between(error: &io::Error, call: &str, from: &Path, to: &Path) -> JsError {
    let base = io_error(error, call, Some(from));
    let code = base.code().unwrap_or("EIO").to_owned();
    JsError::new(format!("{} -> '{}'", base.message(), to.display())).with_code(code)
}

pub async fn unlink(path: impl AsRef<Path>) -> Res {
    at(fs::remove_file(path.as_ref()).await, "unlink", path.as_ref())
}

pub async fn rmdir(path: impl AsRef<Path>) -> Res {
    at(fs::remove_dir(path.as_ref()).await, "rmdir", path.as_ref())
}

/// `rm(path, { recursive: true, force: true })`. Never follows a symlink.
pub async fn rm_all(path: impl AsRef<Path>) -> Res {
    rm_all_retry(path, 0, 0).await
}

/// With `maxRetries` and `retryDelay`, for files Windows still holds open.
pub async fn rm_all_retry(path: impl AsRef<Path>, retries: u32, delay_ms: u64) -> Res {
    let path = path.as_ref();
    let mut attempt = 0;
    loop {
        let result = match fs::symlink_metadata(path).await {
            Err(error) => Err(error),
            #[cfg(windows)]
            Ok(info) if std::os::windows::fs::FileTypeExt::is_symlink_dir(&info.file_type()) => fs::remove_dir(path).await,
            Ok(info) if info.is_dir() => fs::remove_dir_all(path).await,
            Ok(_) => fs::remove_file(path).await,
        };
        match result {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                let error = io_error(&error, "rm", Some(path));
                let transient = matches!(error.code(), Some("EBUSY" | "EMFILE" | "ENFILE" | "ENOTEMPTY" | "EPERM"));
                if !transient || attempt >= retries {
                    return Err(error);
                }
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(delay_ms * u64::from(attempt))).await;
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
}

/// `readdir(path, { withFileTypes: true })`. Node sorts by name, but not on
/// Windows: there the order is that of the file system.
pub async fn read_dir(path: impl AsRef<Path>) -> Res<Vec<Entry>> {
    let path = path.as_ref();
    let mut reader = at(fs::read_dir(path).await, "scandir", path)?;
    let mut out = Vec::new();
    while let Some(entry) = at(reader.next_entry().await, "scandir", path)? {
        let Ok(kind) = entry.file_type().await else { continue };
        out.push(Entry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry.path(),
            is_dir: kind.is_dir(),
            is_file: kind.is_file(),
            is_symlink: kind.is_symlink(),
        });
    }
    if cfg!(not(windows)) {
        out.sort_by(|a, b| a.name.cmp(&b.name));
    }
    Ok(out)
}

pub async fn names(path: impl AsRef<Path>) -> Res<Vec<String>> {
    Ok(read_dir(path).await?.into_iter().map(|entry| entry.name).collect())
}

/// `stat` / `lstat` results in the units JavaScript uses.
#[derive(Clone, Debug, PartialEq)]
pub struct Stat {
    pub size: u64,
    pub mtime_ms: f64,
    pub ctime_ms: f64,
    pub birthtime_ms: f64,
    pub mode: u32,
    pub dev: u64,
    pub ino: u64,
    pub nlink: u64,
    pub uid: u32,
    pub is_file: bool,
    pub is_dir: bool,
    pub is_symlink: bool,
}

/// The standard library does not show the volume, the number and the change
/// time of a file on Windows, so there `dev` and `ino` are 0; `describe_file`
/// has them.
pub fn describe(info: &std::fs::Metadata) -> Stat {
    // Another order of the operations gives other last digits than Node's.
    let ms = |time: io::Result<std::time::SystemTime>| {
        let age = time.ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok());
        age.map_or(0.0, |age| age.as_secs() as f64 * 1e3 + f64::from(age.subsec_nanos()) / 1e6)
    };
    let mtime_ms = ms(info.modified());
    #[cfg(unix)]
    let (mode, dev, ino, nlink, uid, ctime_ms) = {
        use std::os::unix::fs::MetadataExt;
        (info.mode(), info.dev(), info.ino(), info.nlink(), info.uid(), info.ctime() as f64 * 1e3 + info.ctime_nsec() as f64 / 1e6)
    };
    #[cfg(not(unix))]
    let (mode, dev, ino, nlink, uid, ctime_ms) = (if info.permissions().readonly() { 0o444 } else { 0o666 }, 0, 0, 1, 0, mtime_ms);
    let kind = info.file_type();
    Stat {
        size: info.len(),
        mtime_ms,
        ctime_ms,
        birthtime_ms: ms(info.created()),
        mode,
        dev,
        ino,
        nlink,
        uid,
        is_file: kind.is_file(),
        is_dir: kind.is_dir(),
        is_symlink: kind.is_symlink(),
    }
}

/// `handle.stat()`
pub fn describe_file(file: &std::fs::File) -> io::Result<Stat> {
    let stat = describe(&file.metadata()?);
    #[cfg(windows)]
    let stat = {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        };
        let handle = file.as_raw_handle();
        // SAFETY: the handle is open, and both structures are plain data of
        // the size given to the calls that fill them.
        let (basic, info) = unsafe {
            let mut basic: FILE_BASIC_INFO = std::mem::zeroed();
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            let size = size_of::<FILE_BASIC_INFO>() as u32;
            if GetFileInformationByHandleEx(handle, FileBasicInfo, (&raw mut basic).cast(), size) == 0 || GetFileInformationByHandle(handle, &mut info) == 0 {
                return Err(io::Error::last_os_error());
            }
            (basic, info)
        };
        // Hundreds of nanoseconds since 1601.
        let changed = basic.ChangeTime - 116_444_736_000_000_000;
        Stat {
            ctime_ms: changed.div_euclid(10_000_000) as f64 * 1e3 + (changed.rem_euclid(10_000_000) * 100) as f64 / 1e6,
            dev: u64::from(info.dwVolumeSerialNumber),
            ino: u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
            nlink: u64::from(info.nNumberOfLinks),
            ..stat
        }
    };
    Ok(stat)
}

#[cfg(not(windows))]
async fn stat_path(path: &Path, follow: bool) -> io::Result<Stat> {
    let info = if follow { fs::metadata(path).await } else { fs::symlink_metadata(path).await };
    info.map(|info| describe(&info))
}

#[cfg(windows)]
async fn stat_path(path: &Path, follow: bool) -> io::Result<Stat> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES};

    let path = path.to_owned();
    let work = tokio::task::spawn_blocking(move || {
        let flags = FILE_FLAG_BACKUP_SEMANTICS | if follow { 0 } else { FILE_FLAG_OPEN_REPARSE_POINT };
        let opened = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(flags).open(&path);
        // The standard library also knows files that cannot be opened.
        opened.and_then(|file| describe_file(&file)).or_else(|_| {
            let info = if follow { std::fs::metadata(&path) } else { std::fs::symlink_metadata(&path) };
            info.map(|info| describe(&info))
        })
    });
    work.await.unwrap_or_else(|error| Err(io::Error::other(error)))
}

pub async fn stat(path: impl AsRef<Path>) -> Res<Stat> {
    at(stat_path(path.as_ref(), true).await, "stat", path.as_ref())
}

pub async fn lstat(path: impl AsRef<Path>) -> Res<Stat> {
    at(stat_path(path.as_ref(), false).await, "lstat", path.as_ref())
}

/// `access(path)` succeeded.
pub async fn exists(path: impl AsRef<Path>) -> bool {
    fs::metadata(path.as_ref()).await.is_ok()
}

pub async fn realpath(path: impl AsRef<Path>) -> Res<String> {
    let real = at(fs::canonicalize(path.as_ref()).await, "realpath", path.as_ref())?;
    Ok(crate::path::plain(real).to_string_lossy().into_owned())
}

/// A failed system call, before it becomes an `io_error`.
pub type FailedCall = (&'static str, PathBuf, io::Error);

/// `realpathSync(path)`, which Node implements itself instead of asking the
/// system: it follows symlinks and Windows junctions but keeps the typed letter
/// case and a mapped drive letter; the system would turn that into a UNC path
/// that cmd.exe cannot start in.
pub fn realpath_sync(path: &str) -> Result<String, FailedCall> {
    let lstat = |base: &str| std::fs::symlink_metadata(base).map_err(|error| ("lstat", PathBuf::from(base), error));
    let mut path = resolve(&[path]);
    let mut position = root_with_separators(&path);
    let mut known_hard = HashSet::new();
    let mut seen_links: HashMap<(u64, u64), String> = HashMap::new();
    // On Windows the root itself may be missing.
    let check_root = |root: &str| if cfg!(windows) { lstat(root).map(|_| ()) } else { Ok(()) };
    check_root(&path[..position])?;
    while position < path.len() {
        let previous = position;
        let separator = path[position..].find(is_sep);
        let end = separator.map_or(path.len(), |length| position + length);
        position = separator.map_or(end, |_| end + 1);
        let base = &path[..end];
        if known_hard.contains(base) {
            continue;
        }
        let info = lstat(base)?;
        if !info.file_type().is_symlink() {
            known_hard.insert(base.to_owned());
            continue;
        }
        let id = {
            let stat = describe(&info);
            (stat.dev, stat.ino)
        };
        let target = match seen_links.get(&id).filter(|_| cfg!(not(windows))) {
            Some(target) => target.clone(),
            None => {
                std::fs::metadata(base).map_err(|error| ("stat", PathBuf::from(base), error))?;
                let target = std::fs::read_link(base).map_err(|error| ("readlink", PathBuf::from(base), error))?;
                let target = plain(target).to_string_lossy().into_owned();
                seen_links.insert(id, target.clone());
                target
            }
        };
        // Resolve the link, then start over.
        let link = resolve(&[&path[..previous], &target]);
        path = resolve(&[&link, &path[position..]]);
        position = root_with_separators(&path);
        check_root(&path[..position])?;
    }
    Ok(path)
}

pub async fn chmod(path: impl AsRef<Path>, mode: u32) -> Res {
    let path = path.as_ref();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        at(fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).await, "chmod", path)
    }
    #[cfg(not(unix))]
    {
        // Node only maps the write bit on Windows.
        let mut permissions = at(fs::metadata(path).await, "chmod", path)?.permissions();
        permissions.set_readonly(mode & 0o200 == 0);
        at(fs::set_permissions(path, permissions).await, "chmod", path)
    }
}

/// `copyFile(from, to)`; with `exclusive`, an existing target is an error.
pub async fn copy(from: impl AsRef<Path>, to: impl AsRef<Path>, exclusive: bool) -> Res {
    let (from, to) = (from.as_ref().to_owned(), to.as_ref().to_owned());
    if exclusive {
        // Reserve the name first so that nobody else's file is replaced.
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true).open(&to).await.map_err(|error| error_between(&error, "copyfile", &from, &to))?;
        if let Err(error) = fs::copy(&from, &to).await {
            let _ = fs::remove_file(&to).await;
            return Err(error_between(&error, "copyfile", &from, &to));
        }
        return Ok(());
    }
    fs::copy(&from, &to).await.map(|_| ()).map_err(|error| error_between(&error, "copyfile", &from, &to))
}

/// `open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)`: refuses a symbolic link and
/// does not wait for the other end of a pipe on Unix. On Windows inspect the
/// opened reparse point itself, without a check-then-open race.
pub fn open_no_follow(path: impl AsRef<Path>) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT};

        let file = options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            // ERROR_CANT_RESOLVE_FILENAME maps to ELOOP.
            return Err(io::Error::from_raw_os_error(1921));
        }
        Ok(file)
    }
    #[cfg(not(windows))]
    options.open(path)
}

/// `handle.sync()`, for blocking threads. macOS cannot flush the drive on every
/// file system; libuv then falls back to weaker barriers where the standard
/// library gives up.
pub fn sync_handle(file: &std::fs::File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let fd = file.as_raw_fd();
        // SAFETY: the descriptor stays open for the whole call.
        let done = unsafe { libc::fcntl(fd, libc::F_FULLFSYNC) == 0 || libc::fcntl(fd, libc::F_BARRIERFSYNC) == 0 || libc::fsync(fd) == 0 };
        if done { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
    #[cfg(not(target_os = "macos"))]
    file.sync_all()
}

async fn sync_open(path: &Path, write: bool) -> Res {
    let owned = path.to_owned();
    let done = blocking(move || {
        let file = std::fs::OpenOptions::new().read(true).write(write).open(owned).map_err(|error| ("open", error))?;
        sync_handle(&file).map_err(|error| ("fsync", error))
    });
    done.await?.map_err(|(call, error)| io_error(&error, call, Some(path)))
}

/// `handle.sync()` for a file, opened writable as Windows requires.
pub async fn sync_file(path: impl AsRef<Path>) -> Res {
    sync_open(path.as_ref(), true).await
}

/// Makes a rename durable. Not every platform can sync a directory.
pub async fn sync_dir(path: impl AsRef<Path>) -> Res {
    if cfg!(windows) {
        // Opening a directory fails there with one of the codes below.
        return Ok(());
    }
    match sync_open(path.as_ref(), false).await {
        Err(error) if matches!(error.code(), Some("EPERM" | "EINVAL" | "ENOTSUP" | "EISDIR")) => Ok(()),
        other => other,
    }
}

/// Writes through a temporary sibling and renames it into place, so a reader
/// sees either the old file or the complete new one.
pub async fn write_atomic(path: impl AsRef<Path>, data: impl AsRef<[u8]>, mode: u32) -> Res {
    let path = path.as_ref();
    let directory = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = directory.join(format!("{name}.{}.tmp", crate::hash::uuid()));
    let result = async {
        write(&temporary, data, Some(mode), Flag::Replace).await?;
        sync_file(&temporary).await?;
        rename(&temporary, path).await
    }
    .await;
    if result.is_err() {
        let _ = unlink(&temporary).await;
        return result;
    }
    sync_dir(directory).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn removes_a_directory_junction_without_touching_its_target() {
        let dir = std::env::temp_dir().join(format!("tb-js-{}", crate::hash::uuid()));
        std::fs::create_dir_all(dir.join("target")).unwrap();
        let file = dir.join("target/keep");
        std::fs::write(&file, "keep").unwrap();
        let made = std::process::Command::new("cmd.exe").args(["/d", "/c", "mklink", "/J", "link", "target"]).current_dir(&dir).output().unwrap();
        assert!(made.status.success());
        let link = dir.join("link");
        assert!(lstat(&link).await.unwrap().is_symlink);
        assert!(!is_own_directory(&link));
        assert!(open_no_follow(&link).is_err());
        rm_all(&link).await.unwrap();
        assert!(!link.try_exists().unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
        rm_all(&dir).await.unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn an_existing_drive_root_is_a_directory() {
        let temp = std::env::temp_dir();
        let root = temp.ancestors().last().unwrap();
        assert!(root.is_absolute() && root.is_dir());
        mkdir_all(root, None).await.unwrap();
        assert!(stat(root).await.unwrap().is_dir);
    }

    #[cfg(windows)]
    #[test]
    fn no_follow_opens_regular_files_and_refuses_file_links() {
        let dir = std::env::temp_dir().join(format!("tb-js-{}", crate::hash::uuid()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("file");
        let link = dir.join("link");
        std::fs::write(&file, "ok").unwrap();
        assert!(open_no_follow(&file).unwrap().metadata().unwrap().is_file());
        match std::os::windows::fs::symlink_file(&file, &link) {
            Ok(()) => assert!(open_no_follow(&link).is_err()),
            Err(e) if e.raw_os_error() == Some(1314) => eprintln!("File symlink requires a privilege unavailable on this host"),
            Err(e) => panic!("{e}"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn codes_and_messages_are_those_of_node() {
        let of = |raw| io_error(&io::Error::from_raw_os_error(raw), "open", Some(Path::new("x"))).message().to_owned();
        let (long, looped) = ("ENAMETOOLONG: name too long, open 'x'", "ELOOP: too many symbolic links encountered, open 'x'");
        #[cfg(windows)]
        let raw = [(206, long), (1921, looped), (123, "ENOENT: no such file or directory, open 'x'")];
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let raw = [(36, long), (40, looped), (22, "EINVAL: invalid argument, open 'x'")];
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
        let raw = [(63, long), (62, looped), (22, "EINVAL: invalid argument, open 'x'")];
        for (raw, message) in raw {
            assert_eq!(of(raw), message);
        }
    }

    #[tokio::test]
    async fn a_file_that_somebody_reads_is_replaced_later() {
        let raw = if cfg!(windows) { (5, 2) } else { (1, 2) };
        let run = async |windows: bool, raw: i32, failures: u32| {
            let calls = std::cell::Cell::new(0);
            let done = patiently(windows, async || {
                calls.set(calls.get() + 1);
                if calls.get() > failures { Ok(()) } else { Err(io::Error::from_raw_os_error(raw)) }
            });
            (done.await.is_ok(), calls.get())
        };
        assert_eq!(run(true, raw.0, 3).await, (true, 4));
        assert_eq!(run(true, raw.0, 100).await, (false, 8));
        assert_eq!(run(true, raw.1, 1).await, (false, 1));
        assert_eq!(run(false, raw.0, 1).await, (false, 1));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn an_open_target_is_replaced_once_it_is_closed() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::path::PathBuf::from(mkdtemp_sync(&crate::path::join(&[&crate::path::tmp(), "tb-js-"])).unwrap());
        let (from, to) = (dir.join("new"), dir.join("state.json"));
        std::fs::write(&from, "new").unwrap();
        std::fs::write(&to, "old").unwrap();
        let reader = std::fs::OpenOptions::new().read(true).share_mode(1).open(&to).unwrap();
        assert!(std::fs::rename(&from, &to).is_err());
        let closing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(reader);
        });
        rename(&from, &to).await.unwrap();
        closing.join().unwrap();
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "new");
        rm_all(&dir).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn names_a_long_name_and_a_loop_of_links() {
        let dir = std::env::temp_dir().join(format!("tb-js-{}", crate::hash::uuid()));
        std::fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink("b", dir.join("a")).unwrap();
        std::os::unix::fs::symlink("a", dir.join("b")).unwrap();
        let (looped, long) = (dir.join("a"), dir.join("a".repeat(300)));
        assert!(stat(&looped).await.unwrap_err().has_code("ELOOP"));
        assert!(realpath(&looped).await.unwrap_err().has_code("ELOOP"));
        assert!(read(&long).await.unwrap_err().has_code("ENAMETOOLONG"));
        assert!(mkdir(&long, None).await.unwrap_err().has_code("ENAMETOOLONG"));
        rm_all(&dir).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_directory_that_cannot_be_made_is_an_error() {
        let base = mkdtemp_sync(&crate::path::join(&[&crate::path::tmp(), "tb-js-"])).unwrap();
        // Its parent is `base`, and that is there.
        assert!(mkdir_all(format!("{base}/new/."), None).await.unwrap_err().has_code("ENOENT"));
        mkdir_all(format!("{base}/a/b/c"), None).await.unwrap();
        mkdir_all(format!("{base}/a/b/c"), None).await.unwrap();
        write(format!("{base}/file"), "", None, Flag::Replace).await.unwrap();
        assert!(mkdir_all(format!("{base}/file"), None).await.unwrap_err().has_code("EEXIST"));
        assert!(mkdir_all(format!("{base}/file/a/b"), None).await.unwrap_err().has_code("ENOTDIR"));
        rm_all(&base).await.unwrap();
    }

    #[tokio::test]
    async fn a_temporary_directory_is_new_and_private() {
        let prefix = crate::path::join(&[&crate::path::tmp(), "tb-js-"]);
        let (one, two) = (mkdtemp(prefix.as_str()).await.unwrap(), mkdtemp_sync(&prefix).unwrap());
        assert!(one != two && one.len() == prefix.len() + 6 && one.starts_with(&prefix));
        #[cfg(unix)]
        assert_eq!(stat(&one).await.unwrap().mode & 0o777, 0o700);
        let missing = crate::path::join(&[&one, "none", "x-"]);
        assert_eq!(mkdtemp_sync(&missing).unwrap_err().message(), format!("ENOENT: no such file or directory, mkdtemp '{missing}XXXXXX'"));
        rm_all(&one).await.unwrap();
        rm_all(&two).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_time_has_the_last_digits_of_node() {
        let file = std::env::temp_dir().join(format!("tb-js-{}", crate::hash::uuid()));
        let handle = std::fs::File::create(&file).unwrap();
        handle.set_modified(UNIX_EPOCH + Duration::new(1_766_600_000, 250_000_001)).unwrap();
        let info = stat(&file).await.unwrap();
        assert_eq!(info.mtime_ms, 1_766_600_000_250.0);
        assert_eq!(info, describe_file(&handle).unwrap());
        assert_eq!(copy(&file, &file, true).await.unwrap_err().message(), format!("EEXIST: file already exists, copyfile '{0}' -> '{0}'", file.display()));
        rm_all(&file).await.unwrap();
    }
}
