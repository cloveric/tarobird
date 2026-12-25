//! Signal names and signals to processes by PID.
use std::fmt;

#[cfg(unix)]
use tb_js::JsError;
use tb_js::Res;

/// A signal by its Node name.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Signal(&'static str);

macro_rules! signals {
    ($($name:ident = $text:literal),* $(,)?) => {
        impl Signal {
            $(pub const $name: Signal = Signal($text);)*
            const ALL: &'static [Signal] = &[$(Signal::$name),*];
        }
        #[cfg(unix)]
        impl Signal {
            /// The number of this signal on this machine.
            pub fn number(self) -> i32 {
                match self.0 { $($text => libc::$name,)* _ => 0 }
            }
        }
    };
}

signals! {
    SIGTERM = "SIGTERM", SIGKILL = "SIGKILL", SIGINT = "SIGINT", SIGHUP = "SIGHUP", SIGQUIT = "SIGQUIT",
    SIGABRT = "SIGABRT", SIGSEGV = "SIGSEGV", SIGBUS = "SIGBUS", SIGILL = "SIGILL", SIGFPE = "SIGFPE",
    SIGTRAP = "SIGTRAP", SIGPIPE = "SIGPIPE", SIGALRM = "SIGALRM", SIGUSR1 = "SIGUSR1", SIGUSR2 = "SIGUSR2",
    SIGCHLD = "SIGCHLD", SIGCONT = "SIGCONT", SIGSTOP = "SIGSTOP", SIGTSTP = "SIGTSTP", SIGTTIN = "SIGTTIN",
    SIGTTOU = "SIGTTOU", SIGURG = "SIGURG", SIGXCPU = "SIGXCPU", SIGXFSZ = "SIGXFSZ", SIGVTALRM = "SIGVTALRM",
    SIGPROF = "SIGPROF", SIGWINCH = "SIGWINCH", SIGIO = "SIGIO", SIGSYS = "SIGSYS",
}

impl Signal {
    pub const fn name(self) -> &'static str {
        self.0
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|signal| signal.0 == name)
    }

    #[cfg(unix)]
    pub(crate) fn from_number(number: i32) -> Option<Self> {
        Self::ALL.iter().copied().find(|signal| signal.number() == number)
    }
}

impl fmt::Display for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl fmt::Debug for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

#[cfg(unix)]
fn kill_error(error: &std::io::Error) -> JsError {
    let code = match error.raw_os_error() {
        Some(libc::ESRCH) => "ESRCH",
        Some(libc::EPERM) => "EPERM",
        _ => "EINVAL",
    };
    JsError::new(format!("kill {code}")).with_code(code).with("syscall", "kill")
}

/// `process.kill(pid, signal)`; `None` is signal 0, which only asks whether
/// the process exists.
#[cfg(unix)]
pub fn kill_pid(pid: u32, signal: Option<Signal>) -> Res {
    // PID 0 and negative numbers address process groups, never one process.
    let Some(target) = i32::try_from(pid).ok().filter(|pid| *pid > 0) else {
        return Err(kill_error(&std::io::Error::from_raw_os_error(libc::ESRCH)));
    };
    // SAFETY: kill(2) takes two integers and touches no memory of this process.
    if unsafe { libc::kill(target, signal.map_or(0, Signal::number)) } == 0 { Ok(()) } else { Err(kill_error(&std::io::Error::last_os_error())) }
}

/// `process.kill(pid, signal)` on Windows: every deadly signal ends the process
/// at once, other signals are not available, and `None` asks whether it runs.
#[cfg(windows)]
pub fn kill_pid(pid: u32, signal: Option<Signal>) -> Res {
    super::windows::kill_pid(pid, signal)
}
