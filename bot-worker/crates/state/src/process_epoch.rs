//! Which boot and which start of a process a pid belongs to. The strings are
//! written into lock files and compared by other processes, so they must come
//! out exactly as the TypeScript worker, the Hub and the CLI produce them.
use std::cell::RefCell;
use std::rc::Rc;

use tb_js::promise::LocalFuture;
use tb_js::string::{is_uuid, trim};
use tb_js::{Promise, Res, re};

use crate::os::{self, ExecOptions};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessEpoch {
    pub boot_id: Option<String>,
    pub machine_id: Option<String>,
    pub process_birth: Option<String>,
}

/// `readEpoch` as an option, so that tests can stand in for the system.
pub type EpochReader = Rc<dyn Fn(i64) -> LocalFuture<'static, Res<ProcessEpoch>>>;

pub fn default_reader() -> EpochReader {
    Rc::new(|pid| Box::pin(async move { Ok(read_process_epoch(pid).await) }))
}

/// What the platform is asked. Tests replace it to run the Windows and Linux
/// branches on any computer.
trait Source {
    fn platform(&self) -> &'static str;
    fn own_pid(&self) -> i64;
    fn exec(&self, file: &'static str, args: Vec<String>, timeout_ms: u64, env: &'static [(&'static str, &'static str)]) -> LocalFuture<'static, Res<String>>;
    fn read(&self, path: String) -> LocalFuture<'static, Res<String>>;
}

struct System;

impl Source for System {
    fn platform(&self) -> &'static str {
        os::PLATFORM
    }
    fn own_pid(&self) -> i64 {
        os::pid()
    }
    fn exec(&self, file: &'static str, args: Vec<String>, timeout_ms: u64, env: &'static [(&'static str, &'static str)]) -> LocalFuture<'static, Res<String>> {
        Box::pin(async move {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            os::exec(file, &args, ExecOptions { timeout_ms, max_buffer: 4096, env }).await
        })
    }
    fn read(&self, path: String) -> LocalFuture<'static, Res<String>> {
        Box::pin(tb_js::fs::read_text(path))
    }
}

type Cached = RefCell<Option<Promise<Option<String>>>>;

struct Reader {
    source: Rc<dyn Source>,
    boot: Cached,
    own_birth: Cached,
    machine: Cached,
}

fn is_count(text: &str) -> bool {
    re!(r"^\d{1,20}$").test(text)
}

/// `-EncodedCommand` takes base64 of UTF-16LE.
fn powershell(script: &str) -> Vec<String> {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    vec!["-NoProfile".into(), "-NonInteractive".into(), "-EncodedCommand".into(), tb_js::hash::base64(bytes)]
}

async fn windows_machine_identity(source: Rc<dyn Source>) -> Option<String> {
    // Registry64 is stable across a computer rename and independent of the
    // calling process architecture. Read only; missing access stays unknown.
    const SCRIPT: &str = r"$ErrorActionPreference='Stop';$base=[Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]::LocalMachine,[Microsoft.Win32.RegistryView]::Registry64);try{$key=$base.OpenSubKey('SOFTWARE\Microsoft\Cryptography');try{[Console]::Write($key.GetValue('MachineGuid'))}finally{if($key){$key.Dispose()}}}finally{$base.Dispose()}";
    let output = source.exec("powershell.exe", powershell(SCRIPT), 5000, &[]).await.ok()?;
    let id = trim(&output).to_lowercase();
    is_uuid(&id).then(|| format!("win32:{id}"))
}

async fn boot_identity(source: Rc<dyn Source>) -> Option<String> {
    let platform = source.platform();
    let value = match platform {
        "linux" => source.read("/proc/sys/kernel/random/boot_id".into()).await.ok()?,
        "darwin" => source.exec("/usr/sbin/sysctl", vec!["-n".into(), "kern.bootsessionuuid".into()], 3000, &[]).await.ok()?,
        _ => String::new(),
    };
    let id = trim(&value).to_lowercase();
    is_uuid(&id).then(|| format!("{platform}:{id}"))
}

/// Immutable FILETIME text of a live process.
async fn windows_process_birth(source: Rc<dyn Source>, pid: i64) -> Option<String> {
    let script = format!(
        "$ErrorActionPreference='Stop';[Console]::Write([System.Diagnostics.Process]::GetProcessById({pid}).StartTime.ToFileTimeUtc().ToString([System.Globalization.CultureInfo]::InvariantCulture))"
    );
    let output = source.exec("powershell.exe", powershell(&script), 5000, &[]).await.ok()?;
    let value = trim(&output);
    is_count(value).then(|| format!("win32:{value}"))
}

/// `/proc/<pid>/stat`: the command name may contain spaces and parentheses.
/// Fields after its last closing parenthesis start at field 3; the start time
/// is field 22.
fn linux_birth(stat: &str) -> Option<String> {
    // `stat.slice(stat.lastIndexOf(")") + 2)`; without a parenthesis, from 1.
    let from = stat.rfind(')').map_or(1, |index| index + 2);
    let rest = trim(stat.get(from..).unwrap_or(""));
    let start = re!(r"\s+").split(rest).get(19).copied()?;
    is_count(start).then(|| format!("linux:{start}"))
}

/// `ps -o lstart=` in the C locale and UTC: `Mon Oct 19 08:00:00 2026`.
fn darwin_birth(output: &str) -> Option<String> {
    let value = trim(output);
    let caps = re!(r"^[A-Za-z]{3} ([A-Za-z]{3}) +(\d{1,2}) (\d{2}):(\d{2}):(\d{2}) (\d{4})$").exec(value)?;
    let month =
        ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|name| caps.at(1).eq_ignore_ascii_case(name))?;
    let started = tb_js::time::parse(&format!("{}-{:02}-{:0>2}T{}:{}:{}Z", caps.at(6), month + 1, caps.at(2), caps.at(3), caps.at(4), caps.at(5)))?;
    (started > 0).then(|| format!("darwin:{started}"))
}

/// Native process start identity, paired with the boot id when persisted.
async fn posix_process_birth(source: Rc<dyn Source>, pid: i64) -> Option<String> {
    match source.platform() {
        "linux" => linux_birth(&source.read(format!("/proc/{pid}/stat")).await.ok()?),
        "darwin" => {
            let args = vec!["-p".into(), pid.to_string(), "-o".into(), "lstart=".into()];
            darwin_birth(&source.exec("/bin/ps", args, 3000, &[("LC_ALL", "C"), ("TZ", "UTC")]).await.ok()?)
        }
        _ => None,
    }
}

impl Reader {
    fn new(source: Rc<dyn Source>) -> Self {
        Self { source, boot: Cached::default(), own_birth: Cached::default(), machine: Cached::default() }
    }

    /// `cache ??= work()`: asked once per process, also when it failed.
    fn once(cache: &Cached, work: impl Future<Output = Option<String>> + 'static) -> Promise<Option<String>> {
        if let Some(found) = cache.borrow().clone() {
            return found;
        }
        let started = Promise::start(async move { Ok(work.await) });
        *cache.borrow_mut() = Some(started.clone());
        started
    }

    fn read(&self, pid: i64) -> LocalFuture<'static, ProcessEpoch> {
        if !(1..=9_007_199_254_740_991).contains(&pid) {
            return Box::pin(async { ProcessEpoch::default() });
        }
        let (source, own) = (self.source.clone(), pid == self.source.own_pid());
        if source.platform() == "win32" {
            let machine = Self::once(&self.machine, windows_machine_identity(source.clone()));
            let birth = if own {
                Self::once(&self.own_birth, windows_process_birth(source, pid))
            } else {
                Promise::start(async move { Ok(windows_process_birth(source, pid).await) })
            };
            return Box::pin(async move {
                let (machine_id, process_birth) = tokio::join!(machine, birth);
                ProcessEpoch { boot_id: None, machine_id: machine_id.ok().flatten(), process_birth: process_birth.ok().flatten() }
            });
        }
        let boot = Self::once(&self.boot, boot_identity(source.clone()));
        let birth = if own {
            Self::once(&self.own_birth, posix_process_birth(source, pid))
        } else {
            Promise::start(async move { Ok(posix_process_birth(source, pid).await) })
        };
        Box::pin(async move {
            let (boot_id, process_birth) = tokio::join!(boot, birth);
            ProcessEpoch { boot_id: boot_id.ok().flatten(), machine_id: None, process_birth: process_birth.ok().flatten() }
        })
    }
}

/// Metadata is advisory when unavailable, but a proven epoch mismatch means
/// the pid belongs to another boot or process.
pub fn read_process_epoch(pid: i64) -> LocalFuture<'static, ProcessEpoch> {
    thread_local!(static READER: Reader = Reader::new(Rc::new(System)));
    READER.with(|reader| reader.read(pid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::local;
    use std::cell::RefCell;
    use tb_js::JsError;

    const GUID: &str = "AABBCCDD-1111-2222-3333-444444444444";
    type Answer = Box<dyn Fn(&str, &str) -> Res<String>>;

    struct Fake {
        platform: &'static str,
        calls: RefCell<Vec<(String, String, u64)>>,
        answer: RefCell<Answer>,
    }
    impl Fake {
        fn reader(platform: &'static str, answer: impl Fn(&str, &str) -> Res<String> + 'static) -> (Rc<Fake>, Reader) {
            let fake = Rc::new(Fake { platform, calls: RefCell::default(), answer: RefCell::new(Box::new(answer)) });
            (fake.clone(), Reader::new(Rc::new(Shared(fake))))
        }
    }
    struct Shared(Rc<Fake>);
    impl Source for Shared {
        fn platform(&self) -> &'static str {
            self.0.platform
        }
        fn own_pid(&self) -> i64 {
            77
        }
        fn exec(
            &self,
            file: &'static str,
            args: Vec<String>,
            timeout_ms: u64,
            env: &'static [(&'static str, &'static str)],
        ) -> LocalFuture<'static, Res<String>> {
            let text = match args.iter().position(|arg| arg == "-EncodedCommand") {
                Some(index) => {
                    let bytes = tb_js::hash::from_base64(&args[index + 1]);
                    String::from_utf16(&bytes.chunks(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect::<Vec<_>>()).unwrap()
                }
                None => format!("{} {env:?}", args.join(" ")),
            };
            let result = (self.0.answer.borrow())(file, &text);
            self.0.calls.borrow_mut().push((file.to_owned(), text, timeout_ms));
            Box::pin(async move { result })
        }
        fn read(&self, path: String) -> LocalFuture<'static, Res<String>> {
            let result = (self.0.answer.borrow())("read", &path);
            Box::pin(async move { result })
        }
    }

    fn epoch(boot: Option<&str>, machine: Option<&str>, birth: Option<&str>) -> ProcessEpoch {
        ProcessEpoch { boot_id: boot.map(Into::into), machine_id: machine.map(Into::into), process_birth: birth.map(Into::into) }
    }

    #[test]
    fn reads_a_stable_windows_machine_identity_once_and_retains_independent_pid_creation_times() {
        local(async {
            let (fake, reader) = Fake::reader("win32", |_, script| Ok(if script.contains("Cryptography") { GUID.into() } else { "123456789012345678".into() }));
            let expected = epoch(None, Some("win32:aabbccdd-1111-2222-3333-444444444444"), Some("win32:123456789012345678"));
            assert_eq!(reader.read(77).await, expected);
            assert_eq!(reader.read(77).await, expected);
            assert_eq!(reader.read(78).await, expected);
            let calls = fake.calls.borrow();
            assert_eq!(calls.len(), 3);
            assert_eq!(calls.iter().filter(|(_, script, _)| script.contains("Cryptography")).count(), 1);
            assert!(calls.iter().all(|(file, _, timeout)| file == "powershell.exe" && *timeout == 5000));
        });
    }

    #[test]
    fn keeps_unknown_parts_unknown() {
        local(async {
            let (_, reader) =
                Fake::reader("win32", |_, script| if script.contains("Cryptography") { Ok(GUID.into()) } else { Err(JsError::new("process not found")) });
            assert_eq!(reader.read(123).await, epoch(None, Some("win32:aabbccdd-1111-2222-3333-444444444444"), None));
            for answer in [Some("not-a-guid"), None] {
                let (_, reader) = Fake::reader("win32", move |_, script| match script.contains("Cryptography") {
                    true => answer.map(Into::into).ok_or_else(|| JsError::new("access denied")),
                    false => Ok("123".into()),
                });
                assert_eq!(reader.read(123).await, epoch(None, None, Some("win32:123")));
            }
            assert_eq!(reader.read(0).await, ProcessEpoch::default());
        });
    }

    #[test]
    fn captures_darwin_process_birth_with_a_stable_locale() {
        local(async {
            let (fake, reader) =
                Fake::reader("darwin", |file, _| Ok(if file == "/usr/sbin/sysctl" { GUID.into() } else { "Mon Oct 19 08:00:00 2026\n".into() }));
            assert_eq!(reader.read(123).await, epoch(Some("darwin:aabbccdd-1111-2222-3333-444444444444"), None, Some("darwin:1792396800000")));
            *fake.answer.borrow_mut() = Box::new(|_, _| Ok("Mon Oct  9 08:00:01 2026".into()));
            assert_eq!(reader.read(123).await.process_birth.as_deref(), Some("darwin:1791532801000"));
            let calls = fake.calls.borrow();
            assert!(calls.iter().any(|(file, args, _)| file == "/bin/ps" && args == r#"-p 123 -o lstart= [("LC_ALL", "C"), ("TZ", "UTC")]"#));
        });
    }

    #[test]
    fn reads_linux_proc_files() {
        local(async {
            let (_, reader) = Fake::reader("linux", |_, path| match path {
                "/proc/sys/kernel/random/boot_id" => Ok(format!("{GUID}\n")),
                "/proc/77/stat" => Ok("77 (a b) c) S 1 77 77 0 -1 4194560 1 2 3 4 5 6 7 8 20 0 1 0 987654 1 2\n".into()),
                _ => Err(JsError::new("missing").with_code("ENOENT")),
            });
            assert_eq!(reader.read(77).await, epoch(Some("linux:aabbccdd-1111-2222-3333-444444444444"), None, Some("linux:987654")));
            assert_eq!(reader.read(78).await, epoch(Some("linux:aabbccdd-1111-2222-3333-444444444444"), None, None));
        });
    }
}
