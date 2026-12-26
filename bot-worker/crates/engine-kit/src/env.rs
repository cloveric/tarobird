//! `process.env` and the environment objects passed to child processes.
use std::fmt;
use std::sync::OnceLock;

// One Bot per native worker. The loaded settings are shared by engine, ASR and
// scheduler threads, without modifying libc's environment after startup.
static WORKER_ENV: OnceLock<Env> = OnceLock::new();

pub fn install_worker_environment(env: Env) -> Result<(), Env> {
    WORKER_ENV.set(env)
}

/// Variables in insertion order, like a JavaScript object. Names are compared
/// exactly; `process.env` itself ignores case on Windows, a copy of it does not.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Env(Vec<(String, String)>);

impl Env {
    pub fn new() -> Self {
        Self::default()
    }

    /// `{ ...process.env }`
    pub fn current() -> Self {
        if let Some(env) = WORKER_ENV.get() {
            return env.clone();
        }
        Self(std::env::vars_os().map(|(name, value)| (name.to_string_lossy().into_owned(), value.to_string_lossy().into_owned())).collect())
    }

    /// What an engine inherits unless its adapter was given something else: the
    /// environment of this process without the token of another program, and the
    /// variable that names the engine's own folder when the Bot has one.
    pub fn for_engine(home: Option<(&str, &str)>) -> Self {
        let mut env = Self::current();
        env.remove("TELEGRAM_BOT_TOKEN");
        if let Some((variable, home)) = home.filter(|(_, home)| !home.is_empty()) {
            env.set(variable, home);
        }
        env
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// `env[name] = value`: an existing variable keeps its place.
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let (name, value) = (name.into(), value.into());
        match self.0.iter_mut().find(|(key, _)| *key == name) {
            Some(entry) => entry.1 = value,
            None => self.0.push((name, value)),
        }
    }

    /// `delete env[name]`
    pub fn remove(&mut self, name: &str) -> Option<String> {
        let index = self.0.iter().position(|(key, _)| key == name)?;
        Some(self.0.remove(index).1)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.0.retain(|(name, _)| keep(name));
    }

    /// `Object.assign(env, other)`
    pub fn assign(&mut self, other: &Env) {
        for (name, value) in other.iter() {
            self.set(name, value);
        }
    }

    /// The variable as Windows programs see it: exact name first, then
    /// ignoring case.
    pub fn lookup(&self, name: &str, platform: Platform) -> Option<&str> {
        self.get(name).or_else(|| {
            if platform != Platform::Win32 {
                return None;
            }
            self.0.iter().find(|(key, _)| key.to_uppercase() == name).map(|(_, value)| value.as_str())
        })
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<N: Into<String>, V: Into<String>> FromIterator<(N, V)> for Env {
    fn from_iter<I: IntoIterator<Item = (N, V)>>(entries: I) -> Self {
        let mut env = Self::new();
        for (name, value) in entries {
            env.set(name, value);
        }
        env
    }
}

/// Names only: values may be credentials.
impl fmt::Debug for Env {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.0.iter().map(|(name, _)| name)).finish()
    }
}

/// `process.env[name]`, with an empty value kept.
pub fn var(name: &str) -> Option<String> {
    if let Some(env) = WORKER_ENV.get() {
        return env.lookup(name, Platform::current()).map(str::to_owned);
    }
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
}

/// `process.platform`, as far as the ported code tells platforms apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Platform {
    Darwin,
    Linux,
    Win32,
    Other,
}

impl Platform {
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Darwin
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(windows) {
            Self::Win32
        } else {
            Self::Other
        }
    }

    pub const fn is_windows(self) -> bool {
        matches!(self, Self::Win32)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Darwin => "darwin",
            Self::Linux => "linux",
            Self::Win32 => "win32",
            Self::Other => "other",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name {
            "darwin" => Self::Darwin,
            "linux" => Self::Linux,
            "win32" => Self::Win32,
            _ => Self::Other,
        }
    }
}
