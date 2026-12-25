//! What this crate does to files, in steps that a test can hold or make fail.
use std::fs::File;
use std::io;
use std::path::Path;

use tb_js::fs::{self, io_error};
use tb_js::{Res, blocking};

/// The step that is about to begin, or has just ended, on a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code, reason = "only a test looks at the step"))]
pub(crate) enum Step {
    Copied,
    Written,
    BeforeSync,
    Synced,
    BeforeRename,
}

#[cfg(test)]
pub(crate) mod hooks {
    use std::cell::RefCell;
    use std::rc::Rc;

    use tb_js::Res;
    use tb_js::promise::LocalFuture;

    use super::Step;

    type Hook = Rc<dyn Fn(Step, String) -> LocalFuture<'static, Res>>;
    thread_local!(static HOOK: RefCell<Option<Hook>> = RefCell::default());

    pub struct Installed;
    impl Drop for Installed {
        fn drop(&mut self) {
            HOOK.with_borrow_mut(|hook| hook.take());
        }
    }

    pub fn install(hook: impl Fn(Step, String) -> LocalFuture<'static, Res> + 'static) -> Installed {
        HOOK.with_borrow_mut(|slot| *slot = Some(Rc::new(hook)));
        Installed
    }

    pub async fn reach(step: Step, path: &str) -> Res {
        let hook = HOOK.with_borrow(Clone::clone);
        match hook {
            Some(hook) => hook(step, path.to_owned()).await,
            None => Ok(()),
        }
    }
}

#[cfg(not(test))]
mod hooks {
    #[inline(always)]
    pub async fn reach(_: super::Step, _: &str) -> tb_js::Res {
        Ok(())
    }
}

pub(crate) use hooks::reach;

fn at<T>(result: io::Result<T>, call: &str, path: &str) -> Res<T> {
    result.map_err(|error| io_error(&error, call, Some(Path::new(path))))
}

/// Opens a file only to read it. A pipe in its place must not hold the read
/// forever.
pub(crate) async fn open_to_read(path: &str) -> Res<(tokio::fs::File, std::fs::Metadata)> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let file = at(options.open(path).await, "open", path)?;
    let info = at(file.metadata().await, "fstat", path)?;
    Ok((file, info))
}

/// `open(path, "r+")`
pub(crate) async fn open_writable(path: &str) -> Res<File> {
    let owned = path.to_owned();
    at(blocking(move || std::fs::OpenOptions::new().read(true).write(true).open(owned)).await?, "open", path)
}

/// `handle.sync()` and `handle.close()`
pub(crate) async fn sync_and_close(file: File, path: &str) -> Res {
    reach(Step::BeforeSync, path).await?;
    at(blocking(move || fs::sync_handle(&file)).await?, "fsync", path)?;
    reach(Step::Synced, path).await
}

pub(crate) async fn sync_file(path: &str) -> Res {
    sync_and_close(open_writable(path).await?, path).await
}

/// Makes a new directory entry durable where a directory can be synced at all.
pub(crate) async fn sync_dir(path: &str) -> Res {
    if cfg!(windows) {
        // Opening a directory fails there with one of the codes below.
        return Ok(());
    }
    let owned = path.to_owned();
    let result = match at(blocking(move || File::open(owned)).await?, "open", path) {
        Ok(directory) => sync_and_close(directory, path).await,
        Err(error) => Err(error),
    };
    match result {
        Err(error) if matches!(error.code(), Some("EPERM" | "EINVAL" | "ENOTSUP" | "EISDIR")) => Ok(()),
        other => other,
    }
}

/// `writeFile(path, text, { mode, flag })`
pub(crate) async fn write(path: &str, text: String, mode: u32, flag: fs::Flag) -> Res {
    fs::write(path, text, Some(mode), flag).await?;
    reach(Step::Written, path).await
}

pub(crate) async fn rename(from: &str, to: &str) -> Res {
    reach(Step::BeforeRename, from).await?;
    fs::rename(from, to).await
}

/// `copyFile(from, to, COPYFILE_EXCL)`
pub(crate) async fn copy_new(from: &str, to: &str) -> Res {
    fs::copy(from, to, true).await?;
    reach(Step::Copied, to).await
}

/// `Date.now()`
#[cfg(not(test))]
pub(crate) fn now_ms() -> i64 {
    tb_js::time::now_ms()
}

#[cfg(test)]
thread_local!(pub(crate) static CLOCK: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) });
#[cfg(test)]
pub(crate) fn now_ms() -> i64 {
    CLOCK.get().unwrap_or_else(tb_js::time::now_ms)
}

/// `console.error(text)`
#[cfg(not(test))]
pub(crate) fn log(text: String) {
    tb_js::warn!("{text}");
}

#[cfg(test)]
thread_local!(pub(crate) static LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) });
#[cfg(test)]
pub(crate) fn log(text: String) {
    LOG.with_borrow_mut(|log| log.push(text));
}
