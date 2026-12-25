//! Starting processes on Windows the way libuv does: named pipes, one job
//! object that ends engines together with the worker, extra pipes announced to
//! the C runtime of the child through `lpReserved2`.
use std::cell::Cell;
use std::ffi::c_void;
use std::io;
use std::mem;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::rc::Rc;
use std::sync::OnceLock;

use futures_util::FutureExt;
use tb_js::{Deferred, JsError, Res};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::oneshot;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_PATH_NOT_FOUND, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    SetHandleInformation, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS, GetExitCodeProcess, INFINITE, OpenProcess,
    PROCESS_INFORMATION, PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, RegisterWaitForSingleObject, STARTF_USESHOWWINDOW,
    STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess, UnregisterWaitEx, WT_EXECUTEINWAITTHREAD, WT_EXECUTEONLYONCE, WaitForSingleObject,
};

use super::command_line;
use super::pipe::{Pipe, Transport, later};
use super::windows_program::{environment, find_program, is_batch_file};
use super::{Control, Exit, Signal, SpawnOptions, StartError, Started, Stdio};
use crate::env::{Env, Platform};
use crate::executable_scan::Disk;
use crate::paths;

const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
const SW_HIDE: u16 = 0;
const SW_SHOWDEFAULT: u16 = 10;
/// Marks of the C runtime for an inherited descriptor.
const CRT_OPEN: u8 = 0x01;
const CRT_PIPE: u8 = 0x08;
const CRT_DEVICE: u8 = 0x40;

impl StartError {
    fn named(code: &str, errno: i64) -> Self {
        Self { code: code.to_owned(), errno }
    }
}

/// Numbers as libuv defines them on Windows.
impl From<io::Error> for StartError {
    fn from(error: io::Error) -> Self {
        match error.raw_os_error().map(|raw| raw as u32) {
            // ERROR_DIRECTORY is what a missing working directory gives.
            Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | 267) => Self::named("ENOENT", -4058),
            Some(ERROR_ACCESS_DENIED) => Self::named("EPERM", -4048),
            // ERROR_ELEVATION_REQUIRED, ERROR_CANT_ACCESS_FILE
            Some(740 | 1920) => Self::named("EACCES", -4092),
            // ERROR_TOO_MANY_OPEN_FILES
            Some(4) => Self::named("EMFILE", -4066),
            // ERROR_NOT_ENOUGH_MEMORY, ERROR_OUTOFMEMORY
            Some(8 | 14) => Self::named("ENOMEM", -4057),
            // ERROR_FILENAME_EXCED_RANGE
            Some(206) => Self::named("ENAMETOOLONG", -4064),
            Some(ERROR_INVALID_PARAMETER) => Self::named("EINVAL", -4071),
            _ => Self::named("UNKNOWN", -4094),
        }
    }
}

struct Process {
    handle: Rc<OwnedHandle>,
    signal: Rc<Cell<Option<Signal>>>,
}

fn deadly(signal: Signal) -> bool {
    [Signal::SIGTERM, Signal::SIGKILL, Signal::SIGINT, Signal::SIGQUIT].contains(&signal)
}

fn kill_error(code: &'static str) -> JsError {
    JsError::new(format!("kill {code}")).with_code(code).with("syscall", "kill")
}

/// `uv__kill`: ends the process with code 1.
fn terminate(handle: &OwnedHandle, signal: Option<Signal>) -> Res {
    let raw = handle.as_raw_handle() as HANDLE;
    // SAFETY: the handle is open for the duration of these calls.
    unsafe {
        let gone = || WaitForSingleObject(raw, 0) == WAIT_OBJECT_0;
        match signal {
            None if gone() => Err(kill_error("ESRCH")),
            None => Ok(()),
            Some(signal) if !deadly(signal) => Err(kill_error("ENOSYS")),
            Some(_) if TerminateProcess(raw, 1) != 0 => Ok(()),
            Some(_) if gone() => Err(kill_error("ESRCH")),
            Some(_) => Err(kill_error("EPERM")),
        }
    }
}

impl Control for Process {
    fn kill(&self, signal: Signal) -> Res<bool> {
        match terminate(&self.handle, Some(signal)) {
            Ok(()) => {
                self.signal.set(Some(signal));
                Ok(true)
            }
            Err(error) if error.has_code("ESRCH") => Ok(false),
            Err(error) => Err(error),
        }
    }
}

pub(super) fn kill_pid(pid: u32, signal: Option<Signal>) -> Res {
    // SAFETY: a plain call; a non-null result is a handle this function owns.
    let handle = unsafe {
        let raw = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid);
        if raw.is_null() {
            let missing = io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
            return Err(kill_error(if missing { "ESRCH" } else { "EPERM" }));
        }
        OwnedHandle::from_raw_handle(raw.cast())
    };
    terminate(&handle, signal)
}

/// `uv_global_job_handle_`: Windows ends every process in it when the worker
/// ends. What an engine starts itself is not part of it.
fn global_job() -> Option<HANDLE> {
    static JOB: OnceLock<Option<OwnedHandle>> = OnceLock::new();
    let job = JOB.get_or_init(|| {
        // SAFETY: the structure is plain data of the size passed along.
        unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() {
                return None;
            }
            let job = OwnedHandle::from_raw_handle(raw.cast());
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK
                | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
                | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
            let set = SetInformationJobObject(raw, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size);
            (set != 0).then_some(job)
        }
    });
    job.as_ref().map(|job| job.as_raw_handle() as HANDLE)
}

/// Our end (asynchronous) and the child's end (ordinary) of a new pipe.
fn pipe_pair() -> io::Result<(NamedPipeServer, OwnedHandle)> {
    let name = format!(r"\\.\pipe\tarobot-{}-{}", std::process::id(), tb_js::hash::uuid());
    let server = ServerOptions::new()
        .first_pipe_instance(true)
        .max_instances(1)
        .reject_remote_clients(true)
        .in_buffer_size(PIPE_BUFFER_BYTES)
        .out_buffer_size(PIPE_BUFFER_BYTES)
        .create(&name)?;
    let client = std::fs::OpenOptions::new().read(true).write(true).open(&name)?;
    // Completes at once: the other end is already connected.
    if let Some(Err(error)) = server.connect().now_or_never() {
        return Err(error);
    }
    Ok((server, client.into()))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

unsafe extern "system" fn on_exit(context: *mut c_void, _timed_out: bool) {
    // SAFETY: `context` is the box leaked by `watch`; this runs exactly once.
    let sender = unsafe { Box::from_raw(context.cast::<oneshot::Sender<()>>()) };
    // Nobody waits any more when the worker is ending.
    let _ = sender.send(());
}

/// Settles `exit` when the process ends.
fn watch(handle: &Rc<OwnedHandle>, signal: Rc<Cell<Option<Signal>>>, exit: Deferred<Exit>) -> io::Result<()> {
    let (sender, receiver) = oneshot::channel::<()>();
    let context = Box::into_raw(Box::new(sender));
    let mut wait: HANDLE = std::ptr::null_mut();
    // SAFETY: the process handle outlives the wait, the task below owns it.
    let registered = unsafe {
        RegisterWaitForSingleObject(
            &mut wait,
            handle.as_raw_handle() as HANDLE,
            Some(on_exit),
            context.cast(),
            INFINITE,
            WT_EXECUTEINWAITTHREAD | WT_EXECUTEONLYONCE,
        )
    };
    if registered == 0 {
        let error = io::Error::last_os_error();
        // SAFETY: the callback was not registered, so the box is still ours.
        drop(unsafe { Box::from_raw(context) });
        return Err(error);
    }
    let handle = handle.clone();
    let wait = wait as usize;
    later(async move {
        let _ = receiver.await;
        let mut code = 0u32;
        // SAFETY: both handles are open; the callback has already run.
        let known = unsafe {
            UnregisterWaitEx(wait as HANDLE, INVALID_HANDLE_VALUE);
            GetExitCodeProcess(handle.as_raw_handle() as HANDLE, &mut code)
        };
        let code = if known != 0 { i64::from(code) } else { 1 };
        exit.resolve(match signal.get() {
            Some(signal) => Exit { code: None, signal: Some(signal) },
            None => Exit { code: Some(code), signal: None },
        });
    });
    Ok(())
}

struct Plan {
    program: String,
    cwd: Option<String>,
    env: Option<Vec<(String, String)>>,
    flags: u32,
    hide: bool,
}

/// Up to three streams: the standard library knows how to start this.
fn start_plain(plan: &Plan, args: &[String], options: &SpawnOptions, handles: Vec<Option<OwnedHandle>>) -> io::Result<(OwnedHandle, u32)> {
    let mut command = Command::new(&plan.program);
    command.raw_arg(command_line::arguments(args, options.windows_verbatim)).creation_flags(plan.flags);
    if let Some(cwd) = &plan.cwd {
        command.current_dir(cwd);
    }
    if let Some(env) = &plan.env {
        command.env_clear().envs(env.iter().map(|(name, value)| (name, value)));
    }
    for (index, handle) in handles.into_iter().enumerate() {
        let stdio = match (handle, options.stdio[index]) {
            (Some(handle), _) => std::process::Stdio::from(handle),
            (None, Stdio::Inherit) => std::process::Stdio::inherit(),
            (None, _) => std::process::Stdio::null(),
        };
        match index {
            0 => command.stdin(stdio),
            1 => command.stdout(stdio),
            _ => command.stderr(stdio),
        };
    }
    let child = command.spawn()?;
    let pid = child.id();
    Ok((child.into(), pid))
}

/// More than three streams: only the C runtime's private channel carries them.
fn start_with_extra_streams(
    plan: &Plan,
    file: &str,
    args: &[String],
    options: &SpawnOptions,
    mut handles: Vec<Option<OwnedHandle>>,
) -> io::Result<(OwnedHandle, u32)> {
    let count = handles.len();
    for (index, handle) in handles.iter_mut().enumerate().take(3) {
        if handle.is_none() {
            *handle = Some(std::fs::OpenOptions::new().read(index == 0).write(index > 0).open("NUL")?.into());
        }
    }
    // int count; unsigned char flags[count]; HANDLE handles[count]
    let mut block = (count as u32).to_ne_bytes().to_vec();
    block.extend(handles.iter().enumerate().map(|(index, handle)| match (handle, options.stdio[index]) {
        (Some(_), Stdio::Pipe) => CRT_OPEN | CRT_PIPE,
        (Some(_), _) => CRT_OPEN | CRT_DEVICE,
        (None, _) => 0,
    }));
    let raw = |handle: &Option<OwnedHandle>| match handle {
        Some(handle) => handle.as_raw_handle() as HANDLE,
        None => INVALID_HANDLE_VALUE,
    };
    for handle in &handles {
        block.extend((raw(handle) as usize).to_ne_bytes());
    }
    let program = wide(&plan.program);
    let mut line = wide(&command_line::complete(file, args, options.windows_verbatim));
    let cwd = plan.cwd.as_deref().map(wide);
    let env = plan.env.as_ref().map(|env| {
        let mut sorted: Vec<_> = env.iter().collect();
        sorted.sort_by_key(|(name, _)| name.to_uppercase());
        let mut block: Vec<u16> = sorted.iter().flat_map(|(name, value)| wide(&format!("{name}={value}"))).collect();
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        block
    });
    // SAFETY: every pointer refers to a local that lives until the call
    // returns; the handles become inheritable only for this one call, and no
    // other thread of the worker starts processes.
    unsafe {
        for handle in handles.iter().flatten() {
            if SetHandleInformation(handle.as_raw_handle() as HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        let mut startup: STARTUPINFOW = mem::zeroed();
        startup.cb = mem::size_of::<STARTUPINFOW>() as u32;
        startup.dwFlags = STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW;
        startup.wShowWindow = if plan.hide { SW_HIDE } else { SW_SHOWDEFAULT };
        startup.cbReserved2 = block.len() as u16;
        startup.lpReserved2 = block.as_mut_ptr();
        startup.hStdInput = raw(&handles[0]);
        startup.hStdOutput = raw(&handles[1]);
        startup.hStdError = raw(&handles[2]);
        let mut info: PROCESS_INFORMATION = mem::zeroed();
        let created = CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            plan.flags | CREATE_UNICODE_ENVIRONMENT,
            env.as_ref().map_or(std::ptr::null(), |env| env.as_ptr().cast()),
            cwd.as_ref().map_or(std::ptr::null(), |cwd| cwd.as_ptr()),
            &startup,
            &mut info,
        );
        if created == 0 {
            return Err(io::Error::last_os_error());
        }
        drop(OwnedHandle::from_raw_handle(info.hThread.cast()));
        Ok((OwnedHandle::from_raw_handle(info.hProcess.cast()), info.dwProcessId))
    }
}

pub(super) fn start(file: &str, args: &[String], options: &SpawnOptions, exit: Deferred<Exit>) -> Result<Started, StartError> {
    if is_batch_file(file) {
        return Err(StartError::named("EINVAL", -4071));
    }
    let own = Env::current();
    let env = options.env.as_ref().unwrap_or(&own);
    let here = paths::cwd();
    let cwd = options.cwd.as_ref().map(|cwd| paths::HOST.resolve(&[&here, cwd]));
    let path = env.lookup("PATH", Platform::Win32).or_else(|| own.lookup("PATH", Platform::Win32)).unwrap_or("");
    let program = find_program(&Disk, file, cwd.as_deref().unwrap_or(&here), path).ok_or_else(|| StartError::named("ENOENT", -4058))?;
    let mut flags = 0;
    if options.windows_hide && !options.stdio.contains(&Stdio::Inherit) {
        flags |= CREATE_NO_WINDOW;
    }
    if options.detached {
        flags |= DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    }
    let env = options.env.as_ref().map(|env| environment(env, &own));
    let plan = Plan { program, cwd, env, flags, hide: options.windows_hide };

    let (mut servers, mut handles) = (Vec::new(), Vec::new());
    for kind in &options.stdio {
        let (server, client) = if *kind == Stdio::Pipe { Some(pipe_pair()?).unzip() } else { (None, None) };
        servers.push(server);
        handles.push(client);
    }
    let (handle, pid) =
        if handles.len() <= 3 { start_plain(&plan, args, options, handles)? } else { start_with_extra_streams(&plan, file, args, options, handles)? };
    if let Some(job) = global_job().filter(|_| !options.detached) {
        // Fails when the process already ended or cannot leave another job;
        // libuv accepts both.
        // SAFETY: both handles are open.
        unsafe { AssignProcessToJobObject(job, handle.as_raw_handle() as HANDLE) };
    }
    let handle = Rc::new(handle);
    let signal = Rc::new(Cell::new(None));
    watch(&handle, signal.clone(), exit)?;
    let stdio = servers.into_iter().enumerate().map(|(index, server)| server.map(|server| Pipe::new(Transport::Named(server), index > 0))).collect();
    Ok(Started { pid, control: Rc::new(Process { handle, signal }), stdio })
}
