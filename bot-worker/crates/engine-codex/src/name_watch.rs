//! Tells when named files change, appear or vanish: what Node's `fs.watch` on
//! their directories does for the model catalog.
//!
//! The operating system reports that something happened (kqueue, inotify or
//! change notifications, nothing is polled). Which name it was is then read
//! from the files themselves, so unrelated writes next to them stay quiet.
use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};

use tb_js::Deferred;

/// One watch over several directories; dropping it ends it.
pub struct NameWatch(Deferred<()>);

impl Drop for NameWatch {
    fn drop(&mut self) {
        self.0.resolve(());
    }
}

/// Changes whenever the content or the file itself changes.
type Version = (u64, u64, u64, i128, i128);

#[cfg(unix)]
fn version(info: &Metadata) -> Version {
    use std::os::unix::fs::MetadataExt;
    let nanoseconds = |seconds: i64, rest: i64| i128::from(seconds) * 1_000_000_000 + i128::from(rest);
    (info.dev(), info.ino(), info.size(), nanoseconds(info.mtime(), info.mtime_nsec()), nanoseconds(info.ctime(), info.ctime_nsec()))
}

#[cfg(windows)]
fn version(info: &Metadata) -> Version {
    use std::os::windows::fs::MetadataExt;
    (0, info.creation_time(), info.file_size(), i128::from(info.last_write_time()) * 100, i128::from(info.file_attributes()))
}

/// `fileVersion`: `missing`, or what identifies this state of the file.
pub fn file_version(file: &str) -> io::Result<String> {
    match std::fs::metadata(file) {
        Ok(info) => {
            let (device, inode, size, modified, changed) = version(&info);
            Ok(format!("{device}:{inode}:{size}:{modified}:{changed}"))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok("missing".to_owned()),
        Err(error) => Err(error),
    }
}

/// The names of interest in each directory.
pub type Targets = HashMap<String, HashSet<String>>;

struct Known {
    path: PathBuf,
    version: Option<Version>,
}

impl Known {
    fn read(path: &Path) -> Option<Version> {
        std::fs::symlink_metadata(path).ok().map(|info| version(&info))
    }

    /// `None`: as before. `Some(true)`: another file has the name now, or none.
    fn update(&mut self) -> Option<bool> {
        let next = Self::read(&self.path);
        if next == self.version {
            return None;
        }
        let identity = |version: Option<Version>| version.map(|(device, inode, ..)| (device, inode));
        let renamed = identity(next) != identity(self.version);
        self.version = next;
        Some(renamed)
    }
}

impl NameWatch {
    /// Calls `changed(renamed)` after a change. A directory that cannot be
    /// watched is left out; when the watch itself fails, `changed(false)` is
    /// its last call.
    pub fn start(targets: &Targets, changed: impl Fn(bool) + 'static) -> Self {
        let stop: Deferred<()> = Deferred::new();
        let paths = targets.iter().flat_map(|(directory, names)| names.iter().map(move |name| Path::new(directory).join(name)));
        let mut known: Vec<Known> = paths.map(|path| Known { path, version: None }).collect();
        if let Ok(mut source) = platform::Source::open(targets) {
            for file in &mut known {
                file.version = Known::read(&file.path);
            }
            let stopped = stop.promise();
            tb_js::spawn(async move {
                loop {
                    let event = tokio::select! {
                        biased;
                        _ = stopped.clone() => return,
                        event = source.wait() => event,
                    };
                    if event.is_err() {
                        changed(false);
                        return;
                    }
                    source.follow(known.iter().map(|file| file.path.as_path()));
                    let changes: Vec<bool> = known.iter_mut().filter_map(Known::update).collect();
                    if !changes.is_empty() {
                        changed(changes.contains(&true));
                    }
                }
            });
        }
        Self(stop)
    }
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd", target_os = "netbsd", target_os = "openbsd", target_os = "dragonfly"))]
mod platform {
    use std::collections::HashMap;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};

    use tokio::io::Interest;
    use tokio::io::unix::AsyncFd;

    use super::Targets;

    /// A directory reports its entries, only the file itself reports writing.
    pub struct Source {
        queue: AsyncFd<OwnedFd>,
        _directories: Vec<File>,
        files: HashMap<PathBuf, (u64, File)>,
    }

    fn open(path: &Path) -> io::Result<File> {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let flags = libc::O_EVTONLY;
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let flags = libc::O_NONBLOCK;
        OpenOptions::new().read(true).custom_flags(flags | libc::O_CLOEXEC).open(path)
    }

    impl Source {
        pub fn open(targets: &Targets) -> io::Result<Self> {
            // SAFETY: a plain system call; the descriptor is owned right away.
            let queue = unsafe {
                let descriptor = libc::kqueue();
                if descriptor < 0 {
                    return Err(io::Error::last_os_error());
                }
                libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC);
                OwnedFd::from_raw_fd(descriptor)
            };
            // SAFETY: `queue` owns the descriptor and always returns the same one.
            let queue = unsafe { AsyncFd::register_with_interest(queue, Interest::READABLE) }?;
            let mut source = Self { queue, _directories: Vec::new(), files: HashMap::new() };
            for (directory, names) in targets {
                let Ok(handle) = open(Path::new(directory)) else { continue };
                if source.register(&handle).is_ok() {
                    source._directories.push(handle);
                    let files: Vec<PathBuf> = names.iter().map(|name| Path::new(directory).join(name)).collect();
                    source.follow(files.iter().map(PathBuf::as_path));
                }
            }
            Ok(source)
        }

        fn register(&self, file: &File) -> io::Result<()> {
            // SAFETY: both descriptors are open, and the event is copied by the call.
            let result = unsafe {
                let mut event: libc::kevent = std::mem::zeroed();
                event.ident = file.as_raw_fd() as _;
                event.filter = libc::EVFILT_VNODE;
                event.flags = libc::EV_ADD | libc::EV_CLEAR;
                event.fflags = libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_ATTRIB | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE;
                libc::kevent(self.queue.get_ref().as_raw_fd(), &event, 1, std::ptr::null_mut(), 0, std::ptr::null())
            };
            if result < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
        }

        /// Watches the files that have the names now.
        pub fn follow<'a>(&mut self, paths: impl Iterator<Item = &'a Path>) {
            for path in paths {
                let inode = std::fs::metadata(path).ok().map(|info| info.ino());
                if self.files.get(path).map(|(inode, _)| *inode) == inode {
                    continue;
                }
                self.files.remove(path);
                if let Some(inode) = inode
                    && let Ok(file) = open(path)
                    && self.register(&file).is_ok()
                {
                    self.files.insert(path.to_owned(), (inode, file));
                }
            }
        }

        pub async fn wait(&mut self) -> io::Result<()> {
            loop {
                let mut ready = self.queue.readable().await?;
                let mut any = false;
                loop {
                    // SAFETY: the buffer holds as many events as the call is told.
                    let count = unsafe {
                        let mut events: [libc::kevent; 16] = std::mem::zeroed();
                        let now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
                        libc::kevent(ready.get_inner().as_raw_fd(), std::ptr::null(), 0, events.as_mut_ptr(), 16, &now)
                    };
                    if count < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    any |= count > 0;
                    if count == 0 {
                        break;
                    }
                }
                ready.clear_ready();
                if any {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod platform {
    use std::collections::{HashMap, HashSet};
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::path::Path;

    use tokio::io::Interest;
    use tokio::io::unix::AsyncFd;

    use super::Targets;

    const HEADER: usize = std::mem::size_of::<libc::inotify_event>();

    pub struct Source {
        queue: AsyncFd<OwnedFd>,
        names: HashMap<i32, HashSet<String>>,
    }

    impl Source {
        pub fn open(targets: &Targets) -> io::Result<Self> {
            // SAFETY: a plain system call; the descriptor is owned right away.
            let queue = unsafe {
                let descriptor = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
                if descriptor < 0 {
                    return Err(io::Error::last_os_error());
                }
                OwnedFd::from_raw_fd(descriptor)
            };
            // SAFETY: `queue` owns the descriptor and always returns the same one.
            let queue = unsafe { AsyncFd::register_with_interest(queue, Interest::READABLE) }?;
            let mask = libc::IN_ATTRIB
                | libc::IN_CREATE
                | libc::IN_MODIFY
                | libc::IN_DELETE
                | libc::IN_DELETE_SELF
                | libc::IN_MOVE_SELF
                | libc::IN_MOVED_FROM
                | libc::IN_MOVED_TO;
            let mut names = HashMap::new();
            for (directory, wanted) in targets {
                let Ok(directory) = CString::new(directory.as_str()) else { continue };
                // SAFETY: the path is a valid C string for the length of the call.
                let watch = unsafe { libc::inotify_add_watch(queue.get_ref().as_raw_fd(), directory.as_ptr(), mask) };
                if watch >= 0 {
                    // Two paths can lead to the same directory.
                    names.entry(watch).or_insert_with(HashSet::new).extend(wanted.iter().cloned());
                }
            }
            Ok(Self { queue, names })
        }

        pub fn follow<'a>(&mut self, _paths: impl Iterator<Item = &'a Path>) {}

        fn concerns(&self, mut events: &[u8]) -> bool {
            while events.len() >= HEADER {
                let field = |at: usize| u32::from_ne_bytes([events[at], events[at + 1], events[at + 2], events[at + 3]]);
                let (watch, length) = (field(0) as i32, field(12) as usize);
                let end = (HEADER + length).min(events.len());
                let name = events[HEADER..end].split(|byte| *byte == 0).next().unwrap_or_default();
                // Without a name it is the directory itself, or lost events.
                if name.is_empty() || self.names.get(&watch).is_some_and(|names| std::str::from_utf8(name).is_ok_and(|name| names.contains(name))) {
                    return true;
                }
                events = &events[end..];
            }
            false
        }

        pub async fn wait(&mut self) -> io::Result<()> {
            loop {
                let mut ready = self.queue.readable().await?;
                let mut any = false;
                loop {
                    let mut buffer = [0_u8; 8192];
                    // SAFETY: the buffer is as long as the call is told.
                    let count = unsafe { libc::read(ready.get_inner().as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
                    if count < 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() == io::ErrorKind::WouldBlock {
                            break;
                        }
                        return Err(error);
                    }
                    any |= self.concerns(&buffer[..count as usize]);
                    if count == 0 {
                        break;
                    }
                }
                ready.clear_ready();
                if any {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::Arc;

    use tokio::sync::Notify;
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
        FILE_NOTIFY_CHANGE_SECURITY, FILE_NOTIFY_CHANGE_SIZE, FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    };
    use windows_sys::Win32::System::Threading::{INFINITE, RegisterWaitForSingleObject, UnregisterWaitEx, WT_EXECUTEINWAITTHREAD};

    use super::Targets;

    struct Context {
        change: HANDLE,
        /// Shared with the system's wait thread, which reports the change.
        signal: Arc<Notify>,
    }

    struct Registration {
        wait: HANDLE,
        context: Box<Context>,
    }

    impl Drop for Registration {
        fn drop(&mut self) {
            // SAFETY: both handles are open; the first call returns only after a
            // running callback, so nobody uses the context afterwards.
            unsafe {
                UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE);
                FindCloseChangeNotification(self.context.change);
            }
        }
    }

    pub struct Source {
        signal: Arc<Notify>,
        _registrations: Vec<Registration>,
    }

    unsafe extern "system" fn changed(context: *mut c_void, _timed_out: bool) {
        // SAFETY: the registration keeps its context until this can no longer run.
        let context = unsafe { &*context.cast::<Context>() };
        // SAFETY: the handle stays open as long as the context.
        unsafe { FindNextChangeNotification(context.change) };
        context.signal.notify_one();
    }

    impl Source {
        pub fn open(targets: &Targets) -> io::Result<Self> {
            let signal = Arc::new(Notify::new());
            let filter = FILE_NOTIFY_CHANGE_FILE_NAME
                | FILE_NOTIFY_CHANGE_DIR_NAME
                | FILE_NOTIFY_CHANGE_ATTRIBUTES
                | FILE_NOTIFY_CHANGE_SIZE
                | FILE_NOTIFY_CHANGE_LAST_WRITE
                | FILE_NOTIFY_CHANGE_CREATION
                | FILE_NOTIFY_CHANGE_SECURITY;
            let mut registrations = Vec::new();
            for directory in targets.keys() {
                let wide: Vec<u16> = Path::new(directory).as_os_str().encode_wide().chain([0]).collect();
                // SAFETY: the path ends with a zero.
                let change = unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 0, filter) };
                if change == INVALID_HANDLE_VALUE || change.is_null() {
                    continue;
                }
                let context = Box::new(Context { change, signal: signal.clone() });
                let mut wait: HANDLE = std::ptr::null_mut();
                // SAFETY: the boxed context keeps its address until the wait is unregistered.
                let registered = unsafe {
                    RegisterWaitForSingleObject(&mut wait, change, Some(changed), std::ptr::from_ref(&*context).cast(), INFINITE, WT_EXECUTEINWAITTHREAD)
                };
                if registered == 0 {
                    // SAFETY: nothing else uses the handle.
                    unsafe { FindCloseChangeNotification(change) };
                    continue;
                }
                registrations.push(Registration { wait, context });
            }
            Ok(Self { signal, _registrations: registrations })
        }

        pub fn follow<'a>(&mut self, _paths: impl Iterator<Item = &'a Path>) {}

        pub async fn wait(&mut self) -> io::Result<()> {
            self.signal.notified().await;
            Ok(())
        }
    }
}
