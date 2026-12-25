//! Synchronous file calls for work that runs as a whole on a blocking thread:
//! mirroring a profile touches every file of a package tree, and one hop to
//! another thread per call would cost more than the calls. Errors keep Node's
//! code and message. The calls a test must be able to fail are a trait.
use std::fs::File;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use tb_js::JsError;
use tb_js::string::compare_code_units;

/// An error that can leave a worker thread.
#[derive(Clone, Debug)]
pub struct Fault {
    pub message: String,
    pub code: Option<String>,
}

pub type Done<T = ()> = Result<T, Fault>;

impl Fault {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None }
    }

    pub fn coded(code: &str, message: impl Into<String>) -> Self {
        Self { message: message.into(), code: Some(code.to_owned()) }
    }

    pub fn is(&self, codes: &[&str]) -> bool {
        self.code.as_deref().is_some_and(|code| codes.contains(&code))
    }
}

impl From<JsError> for Fault {
    fn from(error: JsError) -> Self {
        Self { message: error.message().to_owned(), code: error.code().map(str::to_owned) }
    }
}

impl From<Fault> for JsError {
    fn from(fault: Fault) -> Self {
        let error = JsError::new(fault.message);
        match fault.code {
            Some(code) => error.with_code(code),
            None => error,
        }
    }
}

fn at<T>(result: io::Result<T>, call: &str, path: &str) -> Done<T> {
    result.map_err(|error| tb_js::fs::io_error(&error, call, Some(Path::new(path))).into())
}

/// `lstat` or `stat`, in Node's numbers.
#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub is_file: bool,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    pub mtime_ms: f64,
    pub mode: u32,
}

impl Info {
    pub fn of(info: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        let mode = std::os::unix::fs::MetadataExt::mode(info);
        #[cfg(not(unix))]
        let mode = if info.permissions().readonly() { 0o444 } else { 0o666 };
        let kind = info.file_type();
        Self {
            is_file: kind.is_file(),
            is_dir: kind.is_dir() && !is_reparse_link(info),
            is_link: kind.is_symlink() || is_reparse_link(info),
            size: info.len(),
            mtime_ms: ms(info.modified()),
            mode,
        }
    }
}

/// `mtimeMs`: `sec * 1000 + nsec / 1000000` in doubles, as Node computes it.
fn ms(time: io::Result<SystemTime>) -> f64 {
    let Ok(time) = time else { return 0.0 };
    match time.duration_since(UNIX_EPOCH) {
        Ok(since) => since.as_secs() as f64 * 1e3 + f64::from(since.subsec_nanos()) / 1e6,
        Err(before) => -before.duration().as_secs_f64() * 1e3,
    }
}

/// What shows that an open file was changed while it was read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    pub is_file: bool,
    pub size: u64,
    pub mtime_ms: f64,
    pub ctime_ms: f64,
}

impl Stamp {
    pub fn of(file: &File) -> io::Result<Self> {
        let info = file.metadata()?;
        #[cfg(unix)]
        let ctime_ms = {
            use std::os::unix::fs::MetadataExt;
            info.ctime() as f64 * 1e3 + info.ctime_nsec() as f64 / 1e6
        };
        // The standard library does not show it on Windows; size and write time decide there.
        #[cfg(not(unix))]
        let ctime_ms = 0.0;
        Ok(Self { is_file: info.is_file(), size: info.len(), mtime_ms: ms(info.modified()), ctime_ms })
    }
}

/// Opens a file only to read it; a pipe in its place does not hold the read.
pub fn open_to_read(path: &str) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    options.open(path)
}

/// A Windows junction reports itself as a link only on some paths of the
/// standard library; Node always treats it as one.
#[cfg(windows)]
fn is_reparse_link(info: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::FileTypeExt;
    info.file_type().is_symlink_dir() || info.file_type().is_symlink_file()
}
#[cfg(not(windows))]
fn is_reparse_link(_: &std::fs::Metadata) -> bool {
    false
}

pub fn stat(path: &str) -> Done<Info> {
    at(std::fs::metadata(path), "stat", path).map(|info| Info::of(&info))
}

pub fn lstat(path: &str) -> Done<Info> {
    at(std::fs::symlink_metadata(path), "lstat", path).map(|info| Info::of(&info))
}

/// `None` when nothing is there.
pub fn lstat_optional(path: &str) -> Done<Option<Info>> {
    match lstat(path) {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.is(&["ENOENT", "ENOTDIR"]) => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn realpath(path: &str) -> Done<String> {
    at(std::fs::canonicalize(path), "realpath", path).map(|real| tb_js::path::plain(real).to_string_lossy().into_owned())
}

pub fn readlink(path: &str) -> Done<String> {
    at(std::fs::read_link(path), "readlink", path).map(|target| tb_js::path::plain(target).to_string_lossy().into_owned())
}

/// `(await readdir(directory)).sort()`; a missing directory has no names.
pub fn names(directory: &str) -> Done<Vec<String>> {
    let list = at(std::fs::read_dir(directory), "scandir", directory)
        .and_then(|entries| entries.map(|entry| at(entry, "scandir", directory).map(|entry| entry.file_name().to_string_lossy().into_owned())).collect());
    let mut names: Vec<String> = match list {
        Err(error) if error.is(&["ENOENT", "ENOTDIR"]) => return Ok(Vec::new()),
        other => other?,
    };
    names.sort_by(|a, b| compare_code_units(a, b));
    Ok(names)
}

pub fn read(path: &str) -> Done<Vec<u8>> {
    at(std::fs::read(path), "open", path)
}

fn make_directory(path: &str, mode: u32, recursive: bool) -> Done {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, mode);
    let _ = mode;
    at(builder.create(path), "mkdir", path)
}

pub fn mkdir(path: &str, mode: u32) -> Done {
    make_directory(path, mode, false)
}

/// `mkdir(path, { recursive: true, mode })`
pub fn mkdir_all(path: &str, mode: u32) -> Done {
    make_directory(path, mode, true)
}

/// `rm(path, { recursive: true })`
pub fn remove_tree(path: &str) -> Done {
    at(std::fs::remove_dir_all(path), "rm", path)
}

pub fn chmod(path: &str, mode: u32) -> Done {
    #[cfg(unix)]
    let result = std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode));
    // Node only maps the write bit on Windows.
    #[cfg(not(unix))]
    let result = std::fs::metadata(path).and_then(|info| {
        let mut permissions = info.permissions();
        permissions.set_readonly(mode & 0o200 == 0);
        std::fs::set_permissions(path, permissions)
    });
    at(result, "chmod", path)
}

pub fn rename(from: &str, to: &str) -> Done {
    std::fs::rename(from, to).map_err(|error| {
        let fault: Fault = tb_js::fs::io_error(&error, "rename", Some(Path::new(from))).into();
        Fault { message: format!("{} -> '{to}'", fault.message), ..fault }
    })
}

/// `rm(path, { force: true })` for a file or link.
pub fn remove_file_quietly(path: &str) {
    let _ = std::fs::remove_file(path);
}

/// `${file}.${process.pid}.${randomUUID()}.tmp`, renamed over the target.
pub fn write_private_file_atomically(path: &str, contents: &[u8]) -> Done {
    use std::io::Write;
    let temporary = format!("{path}.{}.{}.tmp", std::process::id(), tb_js::hash::uuid());
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        at(options.open(&temporary).and_then(|mut file| file.write_all(contents)), "open", &temporary)?;
        let _ = chmod(&temporary, 0o600);
        rename(&temporary, path)
    })();
    // After a successful rename there is nothing left to remove.
    if written.is_err() {
        remove_file_quietly(&temporary);
    }
    written
}

/// `fs.symlink` types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    File,
    Dir,
    Junction,
}

/// The calls whose failure a caller handles in its own way.
pub trait Disk: Sync {
    fn is_windows(&self) -> bool {
        cfg!(windows)
    }
    fn symlink(&self, target: &str, path: &str, kind: LinkKind) -> Done {
        symlink(target, path, kind)
    }
    /// `copyFile(source, target, COPYFILE_EXCL | COPYFILE_FICLONE)`
    fn copy(&self, source: &str, target: &str) -> Done {
        copy(source, target)
    }
    fn unlink(&self, path: &str) -> Done {
        at(std::fs::remove_file(path), "unlink", path)
    }
    fn rmdir(&self, path: &str) -> Done {
        at(std::fs::remove_dir(path), "rmdir", path)
    }
}

pub struct RealDisk;
impl Disk for RealDisk {}

fn copy(source: &str, target: &str) -> Done {
    // The target is a fresh name in our own directory. The standard library
    // clones on file systems that can, but only when the target is absent.
    if std::fs::symlink_metadata(target).is_ok() {
        return Err(Fault::coded("EEXIST", format!("EEXIST: file already exists, copyfile '{source}' -> '{target}'")));
    }
    std::fs::copy(source, target).map(|_| ()).map_err(|error| {
        let fault: Fault = tb_js::fs::io_error(&error, "copyfile", Some(Path::new(source))).into();
        Fault { message: format!("{} -> '{target}'", fault.message), ..fault }
    })
}

fn symlink(target: &str, path: &str, kind: LinkKind) -> Done {
    #[cfg(unix)]
    let result = {
        let _ = kind;
        std::os::unix::fs::symlink(target, path)
    };
    #[cfg(windows)]
    let result = match kind {
        LinkKind::File => std::os::windows::fs::symlink_file(target, path),
        LinkKind::Dir => std::os::windows::fs::symlink_dir(target, path),
        LinkKind::Junction => crate::junction::create(target, path),
    };
    result.map_err(|error| {
        let fault: Fault = tb_js::fs::io_error(&error, "symlink", Some(Path::new(target))).into();
        Fault { message: format!("{} -> '{path}'", fault.message), ..fault }
    })
}
