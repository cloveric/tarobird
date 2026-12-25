//! Starting processes on Unix the way libuv does: every pipe is a socket pair,
//! the program is searched in the `PATH` the child will see.
use std::cell::Cell;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, ExitStatus};
use std::rc::Rc;

use tb_js::{Deferred, JsError, Res};

use super::pipe::{Pipe, Transport, later};
use super::{Control, Exit, Signal, SpawnOptions, StartError, Started, Stdio};
use crate::env::Env;

const DEFAULT_PATH: &str = "/usr/bin:/bin";
const SHELL: &str = "/bin/sh";

impl From<io::Error> for StartError {
    fn from(error: io::Error) -> Self {
        let errno = error.raw_os_error().unwrap_or(libc::EIO);
        let code = match errno {
            libc::ENOENT => "ENOENT",
            libc::EACCES => "EACCES",
            libc::EAGAIN => "EAGAIN",
            libc::EMFILE => "EMFILE",
            libc::ENFILE => "ENFILE",
            libc::ENOMEM => "ENOMEM",
            libc::E2BIG => "E2BIG",
            libc::ENOEXEC => "ENOEXEC",
            libc::ENOTDIR => "ENOTDIR",
            libc::EPERM => "EPERM",
            libc::ETXTBSY => "ETXTBSY",
            libc::ELOOP => "ELOOP",
            libc::ENAMETOOLONG => "ENAMETOOLONG",
            libc::EIO => "EIO",
            libc::EISDIR => "EISDIR",
            #[cfg(target_os = "macos")]
            libc::EBADARCH => return Self { code: "Unknown system error -86".to_owned(), errno: -86 },
            _ => "EINVAL",
        };
        Self { code: code.to_owned(), errno: -i64::from(errno) }
    }
}

struct Process {
    pid: i32,
    /// Set in the same step that reaps the process; its number may belong to
    /// another process afterwards.
    reaped: Rc<Cell<bool>>,
}

impl Control for Process {
    fn kill(&self, signal: Signal) -> Res<bool> {
        if self.reaped.get() {
            return Ok(false);
        }
        // SAFETY: kill(2) takes two integers. The process was not reaped, so
        // the number still names it.
        if unsafe { libc::kill(self.pid, signal.number()) } == 0 {
            return Ok(true);
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Ok(false),
            Some(libc::EPERM) => Err(JsError::new("kill EPERM").with_code("EPERM").with("syscall", "kill")),
            _ => Err(JsError::new("kill EINVAL").with_code("EINVAL").with("syscall", "kill")),
        }
    }
}

fn exit_of(status: ExitStatus) -> Exit {
    match status.signal() {
        // A signal without a Node name still means "killed by a signal".
        Some(number) => Exit { code: None, signal: Some(Signal::from_number(number).unwrap_or(Signal::SIGKILL)) },
        None => Exit { code: status.code().map(i64::from), signal: None },
    }
}

/// `execvp`: names with a slash are used as they are, others are searched.
fn find(file: &str, env: Option<&Env>) -> io::Result<String> {
    if file.contains('/') {
        return Ok(file.to_owned());
    }
    let path = match env {
        Some(env) => env.get("PATH").map(str::to_owned),
        None => crate::env::var("PATH"),
    };
    let path = path.unwrap_or_else(|| DEFAULT_PATH.to_owned());
    let mut denied = false;
    for dir in path.split(':') {
        let candidate = if dir.is_empty() { format!("./{file}") } else { format!("{dir}/{file}") };
        let Ok(name) = CString::new(candidate.as_bytes()) else { continue };
        // SAFETY: `name` is a valid C string for the duration of the call.
        if unsafe { libc::access(name.as_ptr(), libc::X_OK) } == 0 {
            if std::fs::metadata(&candidate).is_ok_and(|info| info.is_file()) {
                return Ok(candidate);
            }
            denied = true;
        } else if io::Error::last_os_error().raw_os_error() == Some(libc::EACCES) {
            denied = true;
        }
    }
    Err(io::Error::from_raw_os_error(if denied { libc::EACCES } else { libc::ENOENT }))
}

fn duplicate_above(fd: RawFd, lowest: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: `fd` is open; the result is a new descriptor owned by the caller.
    unsafe {
        let copy = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, lowest);
        if copy < 0 { Err(io::Error::last_os_error()) } else { Ok(OwnedFd::from_raw_fd(copy)) }
    }
}

fn socket_pair() -> io::Result<(tokio::net::UnixStream, OwnedFd)> {
    let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
    ours.set_nonblocking(true)?;
    Ok((tokio::net::UnixStream::from_std(ours)?, theirs.into()))
}

pub(super) fn start(file: &str, args: &[String], options: &SpawnOptions, exit: Deferred<Exit>) -> Result<Started, StartError> {
    let mut command = Command::new(find(file, options.env.as_ref())?);
    command.arg0(file).args(args);
    if let Some(cwd) = &options.cwd {
        command.current_dir(cwd);
    }
    if let Some(env) = &options.env {
        command.env_clear().envs(env.iter());
    }

    let mut streams = Vec::with_capacity(options.stdio.len());
    let mut extras: Vec<(OwnedFd, RawFd)> = Vec::new();
    for (index, kind) in options.stdio.iter().enumerate() {
        let mut ours = None;
        let theirs = match kind {
            Stdio::Pipe => {
                let (parent, child) = socket_pair()?;
                ours = Some(parent);
                Some(child)
            }
            Stdio::Ignore | Stdio::Inherit => None,
        };
        let standard = |fd: Option<OwnedFd>| match (fd, kind) {
            (Some(fd), _) => std::process::Stdio::from(fd),
            (None, Stdio::Inherit) => std::process::Stdio::inherit(),
            (None, _) => std::process::Stdio::null(),
        };
        match index {
            0 => drop(command.stdin(standard(theirs))),
            1 => drop(command.stdout(standard(theirs))),
            2 => drop(command.stderr(standard(theirs))),
            _ => {
                let target = index as RawFd;
                let source = match theirs {
                    Some(fd) => Some(fd),
                    None if *kind == Stdio::Inherit => Some(duplicate_above(target, 0)?),
                    None => None,
                };
                if let Some(source) = source {
                    extras.push((source, target));
                }
            }
        }
        streams.push(ours);
    }

    // The new process may overwrite these numbers, so nothing it needs before
    // `exec` may sit there: neither a source nor the standard library's own
    // error pipe, which takes the lowest free descriptor.
    let first_free = options.stdio.len() as RawFd;
    let mut reserved = Vec::new();
    if !extras.is_empty() {
        for (source, _) in &mut extras {
            if source.as_raw_fd() < first_free {
                *source = duplicate_above(source.as_raw_fd(), first_free)?;
            }
        }
        loop {
            let probe = duplicate_above(extras[0].0.as_raw_fd(), 0)?;
            if probe.as_raw_fd() >= first_free {
                break;
            }
            reserved.push(probe);
        }
    }
    if options.detached || !extras.is_empty() {
        let moves: Vec<(RawFd, RawFd)> = extras.iter().map(|(source, target)| (source.as_raw_fd(), *target)).collect();
        let detached = options.detached;
        // SAFETY: only async-signal-safe calls (setsid, dup2) and no
        // allocation between fork and exec; the descriptors stay open in the
        // parent until `spawn` returned.
        unsafe {
            command.pre_exec(move || {
                if detached {
                    libc::setsid();
                }
                for (source, target) in &moves {
                    if libc::dup2(*source, *target) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }

    let mut command = tokio::process::Command::from(command);
    let spawned = command.spawn();
    // The command owns the child's ends; output ends only when they are gone.
    let program = command.as_std().get_program().to_string_lossy().into_owned();
    drop((command, extras, reserved));
    let mut child = match spawned {
        // `execvp`, which libuv uses, leaves a file without a `#!` line to the
        // shell; on Linux the standard library does not.
        Err(error) if error.raw_os_error() == Some(libc::ENOEXEC) && file != SHELL => {
            let args: Vec<String> = std::iter::once(program).chain(args.iter().cloned()).collect();
            return start(SHELL, &args, options, exit);
        }
        spawned => spawned?,
    };
    let pid = child.id().unwrap_or_default();
    let reaped = Rc::new(Cell::new(false));
    let control = Process { pid: pid as i32, reaped: reaped.clone() };
    later(async move {
        let status = child.wait().await;
        reaped.set(true);
        exit.resolve(status.map_or(Exit { code: Some(-1), signal: None }, exit_of));
    });
    let stdio = streams.into_iter().enumerate().map(|(index, stream)| stream.map(|stream| Pipe::new(Transport::Socket(stream), index > 0))).collect();
    Ok(Started { pid, control: Rc::new(control), stdio })
}

pub(super) fn raise_open_file_limit() {
    // SAFETY: plain system calls on a local structure.
    unsafe {
        let mut limit = std::mem::zeroed::<libc::rlimit>();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 || limit.rlim_cur == limit.rlim_max {
            return;
        }
        // The hard limit can be more than the kernel accepts: search for the
        // highest value it takes, like Node.
        let (mut low, mut high) = (limit.rlim_cur, 1 << 20);
        if limit.rlim_max != libc::RLIM_INFINITY {
            (low, high) = (limit.rlim_max, limit.rlim_max);
        }
        loop {
            // `high` starts below `low` when more than 2^20 files are allowed already.
            limit.rlim_cur = low + high.wrapping_sub(low) / 2;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                high = limit.rlim_cur;
            } else {
                low = limit.rlim_cur;
            }
            if low + 1 >= high {
                break;
            }
        }
    }
}
