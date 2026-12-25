//! `node:fs/promises` calls whose exact behaviour matters to other processes
//! working in the same directory. The rest comes from `tb_js::fs`. Everything
//! this crate changes on disk goes through here so that tests can make a call
//! fail the way a full disk or a Windows sharing violation does.
use std::io;
use std::path::Path;

use tb_js::Res;
use tb_js::fs::{self, Flag, io_error};
use tokio::io::AsyncWriteExt;

/// The system call a test wants to intercept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Read,
    Mkdir,
    Remove,
    Write,
    Rename,
    Open,
    Sync,
}

#[cfg(test)]
pub mod faults {
    use std::cell::RefCell;
    use std::rc::Rc;

    use tb_js::promise::LocalFuture;
    use tb_js::{JsError, Res};

    use super::Op;

    type Hook = Rc<dyn Fn(Op, &str) -> Option<LocalFuture<'static, Option<JsError>>>>;
    thread_local!(static HOOK: RefCell<Option<Hook>> = RefCell::default());

    pub struct Installed;
    impl Drop for Installed {
        fn drop(&mut self) {
            HOOK.with(|hook| hook.borrow_mut().take());
        }
    }

    /// `hook` sees every call made on this thread. `None` lets it proceed.
    pub fn install(hook: impl Fn(Op, &str) -> Option<LocalFuture<'static, Option<JsError>>> + 'static) -> Installed {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Rc::new(hook)));
        Installed
    }

    pub fn fail(error: JsError) -> Option<LocalFuture<'static, Option<JsError>>> {
        Some(Box::pin(async move { Some(error) }))
    }

    pub async fn check(op: Op, path: &str) -> Res {
        let hook = HOOK.with(|hook| hook.borrow().clone());
        match hook.and_then(|hook| hook(op, path)) {
            Some(wait) => wait.await.map_or(Ok(()), Err),
            None => Ok(()),
        }
    }
}

#[cfg(not(test))]
mod faults {
    #[inline(always)]
    pub async fn check(_: super::Op, _: &str) -> tb_js::Res {
        Ok(())
    }
}

fn at<T>(result: io::Result<T>, call: &str, path: &str) -> Res<T> {
    result.map_err(|error| io_error(&error, call, Some(Path::new(path))))
}

/// `readFile(path, "utf8")`
pub async fn read_text(path: &str) -> Res<String> {
    faults::check(Op::Read, path).await?;
    fs::read_text(path).await
}

/// `mkdir(path, { mode })`
pub async fn mkdir(path: &str, mode: u32) -> Res {
    faults::check(Op::Mkdir, path).await?;
    fs::mkdir(path, Some(mode)).await
}

/// `mkdir(path, { recursive: true, mode })`
pub async fn mkdirp(path: &str, mode: u32) -> Res {
    faults::check(Op::Mkdir, path).await?;
    fs::mkdir_all(path, Some(mode)).await
}

/// `rm(path, { recursive: true, force: true, maxRetries, retryDelay })`
pub async fn rm_all(path: &str, retries: u32, delay_ms: u64) -> Res {
    faults::check(Op::Remove, path).await?;
    fs::rm_all_retry(path, retries, delay_ms).await
}

/// `rm(path, { force: true })` for a file.
pub async fn rm_file(path: &str) -> Res {
    match unlink(path).await {
        Err(error) if fs::is_missing(&error) => Ok(()),
        other => other,
    }
}

pub async fn unlink(path: &str) -> Res {
    faults::check(Op::Remove, path).await?;
    fs::unlink(path).await
}

/// `writeFile(path, data, { mode, flag })`. A test hook on `Op::Write` runs
/// between opening the file and writing to it.
pub async fn write(path: &str, data: impl AsRef<[u8]>, mode: u32, flag: Flag) -> Res {
    faults::check(Op::Open, path).await?;
    let mut options = tokio::fs::OpenOptions::new();
    match flag {
        Flag::Replace => options.write(true).create(true).truncate(true),
        Flag::CreateNew => options.write(true).create_new(true),
        Flag::Append => options.append(true).create(true),
    };
    #[cfg(unix)]
    options.mode(mode);
    let _ = mode;
    let mut file = at(options.open(path).await, "open", path)?;
    faults::check(Op::Write, path).await?;
    at(file.write_all(data.as_ref()).await, "write", path)?;
    at(file.flush().await, "write", path)
}

pub async fn rename(from: &str, to: &str) -> Res {
    faults::check(Op::Rename, from).await?;
    fs::rename(from, to).await
}

/// `open(path, "r+")`, `sync()`, `close()`. Windows needs a writable handle.
pub async fn sync_file(path: &str) -> Res {
    faults::check(Op::Sync, path).await?;
    fs::sync_file(path).await
}

/// Makes a rename durable where a directory can be synced at all.
pub async fn sync_dir(path: &str) -> Res {
    match faults::check(Op::Sync, path).await {
        // `fs::sync_dir` lets the same codes from the system pass.
        Err(error) if matches!(error.code(), Some("EPERM" | "EINVAL" | "ENOTSUP" | "EISDIR")) => Ok(()),
        Err(error) => Err(error),
        Ok(()) => fs::sync_dir(path).await,
    }
}

/// `path.join(directory, name)`
pub fn join(directory: &str, name: &str) -> String {
    tb_js::path::join(&[directory, name])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{local, temp};

    #[test]
    fn creates_parents_and_reports_the_same_codes_as_node() {
        local(async {
            let root = temp("mkdirp");
            let deep = join(root.path(), "a/b/c");
            mkdirp(&deep, 0o700).await.unwrap();
            mkdirp(&deep, 0o700).await.unwrap();
            let file = join(root.path(), "file");
            write(&file, "x", 0o600, Flag::Replace).await.unwrap();
            assert_eq!(mkdirp(&file, 0o700).await.unwrap_err().code(), Some("EEXIST"));
            let below = join(&file, "child");
            let error = mkdirp(&below, 0o700).await.unwrap_err();
            assert_eq!(error.code(), Some("ENOTDIR"));
            assert_eq!(error.message(), format!("ENOTDIR: not a directory, mkdir '{below}'"));
        });
    }

    #[cfg(unix)]
    #[test]
    fn syncs_files_and_directories() {
        local(async {
            let root = temp("sync");
            let file = join(root.path(), "file");
            write(&file, "x", 0o600, Flag::Replace).await.unwrap();
            sync_file(&file).await.unwrap();
            sync_dir(root.path()).await.unwrap();
            assert_eq!(sync_dir(&join(root.path(), "none")).await.unwrap_err().code(), Some("ENOENT"));
        });
    }
}
