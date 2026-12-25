//! `node:os` and `node:process` calls that take part in lock ownership.
pub use tb_js::fs::uid;
use tb_js::{JsError, Res};

/// `os.hostname()`
#[cfg(unix)]
pub fn hostname() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is writable for its whole length and one byte is
    // kept back so that the text always ends with a zero.
    if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len() - 1) } != 0 {
        return String::new();
    }
    let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

/// `os.hostname()`: libuv asks Winsock, not the NetBIOS name.
#[cfg(windows)]
pub fn hostname() -> String {
    use windows_sys::Win32::Networking::WinSock::{GetHostNameW, WSADATA, WSAStartup};
    let mut buffer = [0u16; 256];
    // SAFETY: plain calls with buffers that outlive them. Winsock counts its
    // users, so starting it once more than the standard library is harmless.
    let failed = unsafe {
        let mut data: WSADATA = std::mem::zeroed();
        WSAStartup(0x0202, &mut data) != 0 || GetHostNameW(buffer.as_mut_ptr(), buffer.len() as i32) != 0
    };
    if failed {
        return String::new();
    }
    let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

/// `process.kill(pid, 0)`: `ESRCH` when no such process exists, `EPERM` when
/// it exists but belongs to someone else.
pub fn probe(pid: i64) -> Res {
    let Ok(pid) = i32::try_from(pid) else {
        return Err(JsError::type_error("The \"pid\" argument must be of type number.").with_code("ERR_INVALID_ARG_TYPE"));
    };
    let code = probe_code(pid);
    match code {
        "" => Ok(()),
        code => Err(JsError::new(format!("kill {code}")).with_code(code)),
    }
}

#[cfg(unix)]
fn probe_code(pid: i32) -> &'static str {
    // SAFETY: signal 0 only checks that the process exists.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return "";
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => "ESRCH",
        Some(libc::EPERM) => "EPERM",
        _ => "EINVAL",
    }
}

#[cfg(windows)]
fn probe_code(pid: i32) -> &'static str {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, GetLastError, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, WaitForSingleObject,
    };
    // SAFETY: the handle is checked before use and closed exactly once.
    unsafe {
        if pid == 0 {
            // libuv: pid 0 is this process.
            return if WaitForSingleObject(GetCurrentProcess(), 0) == WAIT_TIMEOUT { "" } else { "ESRCH" };
        }
        let handle = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid as u32);
        if handle.is_null() {
            return match GetLastError() {
                ERROR_INVALID_PARAMETER => "ESRCH",
                ERROR_ACCESS_DENIED => "EPERM",
                _ => "EIO",
            };
        }
        let state = WaitForSingleObject(handle, 0);
        CloseHandle(handle);
        if state == WAIT_TIMEOUT { "" } else { "ESRCH" }
    }
}

/// `process.platform`
pub const PLATFORM: &str = if cfg!(target_os = "macos") {
    "darwin"
} else if cfg!(windows) {
    "win32"
} else if cfg!(target_os = "android") {
    "android"
} else {
    "linux"
};

/// `process.pid`
pub fn pid() -> i64 {
    i64::from(std::process::id())
}

/// `process.ppid`
#[cfg(unix)]
pub fn parent_pid() -> i64 {
    // SAFETY: takes no arguments and cannot fail.
    i64::from(unsafe { libc::getppid() })
}

/// `process.ppid`; Windows only tells it through a list of all processes.
#[cfg(windows)]
pub fn parent_pid() -> i64 {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    // SAFETY: the entry declares its own size and the handle is closed once.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if list == INVALID_HANDLE_VALUE {
            return -1;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut found = -1;
        let mut more = Process32FirstW(list, &mut entry) != 0;
        while more {
            if entry.th32ProcessID == std::process::id() {
                found = i64::from(entry.th32ParentProcessID);
                break;
            }
            more = Process32NextW(list, &mut entry) != 0;
        }
        CloseHandle(list);
        found
    }
}

/// Where `execFile` differs from the platform default.
#[derive(Clone, Copy)]
pub struct ExecOptions<'a> {
    pub timeout_ms: u64,
    /// `maxBuffer`, for each stream.
    pub max_buffer: usize,
    pub env: &'a [(&'a str, &'a str)],
}

/// `execFile(file, args, options)` with `windowsHide`; the standard output of
/// a program that ended with code 0, or an error for any other outcome.
pub async fn exec(file: &str, args: &[&str], options: ExecOptions<'_>) -> Res<String> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    let mut command = tokio::process::Command::new(file);
    command.args(args).envs(options.env.iter().copied()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let mut child = command.spawn().map_err(|error| tb_js::fs::io_error(&error, &format!("spawn {file}"), None))?;
    // Node leaves the input pipe open until the program ends.
    let _input = child.stdin.take();
    async fn collect(stream: Option<impl tokio::io::AsyncRead + Unpin>, limit: usize) -> Res<Vec<u8>> {
        let mut out = Vec::new();
        if let Some(stream) = stream {
            stream.take(limit as u64 + 1).read_to_end(&mut out).await?;
        }
        if out.len() > limit { Err(JsError::new("maxBuffer length exceeded").with_code("ERR_CHILD_PROCESS_STDIO_MAXBUFFER")) } else { Ok(out) }
    }
    let (output, errors) = (child.stdout.take(), child.stderr.take());
    let work = async {
        let (output, _) = tokio::try_join!(collect(output, options.max_buffer), collect(errors, options.max_buffer))?;
        let status = child.wait().await?;
        if status.success() { Ok(output) } else { Err(JsError::new(format!("Command failed: {file}"))) }
    };
    let output = tokio::time::timeout(std::time::Duration::from_millis(options.timeout_ms), work)
        .await
        .map_err(|_| JsError::new(format!("Command failed: {file}")))??;
    Ok(String::from_utf8_lossy(&output).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::dead_pid;

    #[test]
    fn tells_live_and_ended_processes_apart() {
        assert!(probe(pid()).is_ok());
        assert_eq!(probe(dead_pid()).unwrap_err().code(), Some("ESRCH"));
        assert_eq!(probe(1 << 40).unwrap_err().code(), Some("ERR_INVALID_ARG_TYPE"));
        assert!(!hostname().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn exec_reports_failure_timeout_and_too_much_output() {
        crate::testing::local(async {
            let options = ExecOptions { timeout_ms: 2_000, max_buffer: 16, env: &[("TB_VALUE", "set")] };
            assert_eq!(exec("/bin/sh", &["-c", "echo $TB_VALUE"], options).await.unwrap(), "set\n");
            assert!(exec("/bin/sh", &["-c", "exit 3"], options).await.is_err());
            assert!(exec("/bin/sh", &["-c", "echo 123456789012345678901234567890"], options).await.is_err());
            assert!(exec("/none/such", &[], options).await.unwrap_err().has_code("ENOENT"));
            let started = tb_js::time::monotonic_ms();
            assert!(exec("/bin/sleep", &["5"], ExecOptions { timeout_ms: 50, ..options }).await.is_err());
            assert!(tb_js::time::monotonic_ms() - started < 2_000.0);
        });
    }
}
