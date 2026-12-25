//! The folder somebody chose for a Bot or a group, fixed at the moment of the
//! choice.
use std::io;
use std::path::{Path, PathBuf};

use tb_js::fs::{FailedCall, io_error, realpath_sync};
use tb_js::{JsError, Res};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinnedFolderProblem {
    NotFound,
    NotDirectory,
    NoAccess,
    Moved,
}

impl PinnedFolderProblem {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::NotDirectory => "not_directory",
            Self::NoAccess => "no_access",
            Self::Moved => "moved",
        }
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, FailedCall> + Send + 'static) -> Res<T> {
    tb_js::blocking(work).await?.map_err(|(call, path, error)| io_error(&error, call, Some(&path)))
}

/// The real location of a selected folder. Every link in the path is followed
/// once, now. It is compared as text later, so it must keep the spelling Node
/// gives it.
pub async fn canonical_folder(folder: &str) -> Res<String> {
    let folder = folder.to_owned();
    blocking(move || realpath_sync(&folder)).await
}

#[cfg(unix)]
fn check_access(folder: &str) -> io::Result<()> {
    let path = std::ffi::CString::new(folder)?;
    // SAFETY: the path is a valid C string for the whole call.
    match unsafe { libc::access(path.as_ptr(), libc::R_OK | libc::X_OK) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}
/// Node only looks at the write bit there, which nobody asks about.
#[cfg(not(unix))]
fn check_access(folder: &str) -> io::Result<()> {
    std::fs::symlink_metadata(folder).map(|_| ())
}

/// Check a stored `canonical_folder` before each use. If any part of the path
/// has since become a link to somewhere else, the folder is unusable: following
/// it would grant a folder nobody selected.
pub async fn pinned_folder_problem(folder: &str) -> Option<PinnedFolderProblem> {
    let folder = folder.to_owned();
    let check = blocking(move || {
        if realpath_sync(&folder)? != folder {
            return Ok(Some(PinnedFolderProblem::Moved));
        }
        if !std::fs::metadata(Path::new(&folder)).map_err(|error| ("stat", PathBuf::from(&folder), error))?.is_dir() {
            return Ok(Some(PinnedFolderProblem::NotDirectory));
        }
        check_access(&folder).map_err(|error| ("access", PathBuf::from(&folder), error))?;
        Ok(None)
    });
    match check.await {
        Ok(problem) => problem,
        Err(error) if matches!(error.code(), Some("ENOENT" | "ENOTDIR")) => Some(PinnedFolderProblem::NotFound),
        Err(_) => Some(PinnedFolderProblem::NoAccess),
    }
}

/// The main folder of a multi-folder group cannot be used, or could not be
/// determined (`None`, "unconfirmed"). Nothing may run instead in the Bot's
/// default folder or wherever a replaced link now points. Test for it with
/// `error.is("GroupWorkspaceUnavailableError")`; `reason` and `folder` are
/// properties.
/// The class of the next one.
pub const GROUP_WORKSPACE_UNAVAILABLE_ERROR: &str = "GroupWorkspaceUnavailableError";

pub fn group_workspace_unavailable_error(problem: Option<PinnedFolderProblem>, folder: Option<&str>) -> JsError {
    let reason = problem.map_or("unconfirmed", PinnedFolderProblem::as_str);
    let error = JsError::class(&[GROUP_WORKSPACE_UNAVAILABLE_ERROR], format!("group_workspace_unavailable:{reason}")).with("reason", reason);
    match folder {
        Some(folder) => error.with("folder", folder),
        None => error,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::{local, temp};
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn follows_links_once_and_notices_every_later_change() {
        local(async {
            let root = temp("pinned");
            for name in ["real/sub", "other/sub"] {
                std::fs::create_dir_all(root.join(name)).unwrap();
            }
            symlink("real", root.join("relative")).unwrap();
            symlink(root.join("relative/sub"), root.join("absolute")).unwrap();
            let folder = canonical_folder(&root.join("absolute/../absolute")).await.unwrap();
            assert_eq!(folder, root.join("real/sub"));
            assert_eq!(pinned_folder_problem(&folder).await, None);
            assert_eq!(pinned_folder_problem(&root.join("relative/sub")).await, Some(PinnedFolderProblem::Moved));
            assert_eq!(pinned_folder_problem(&root.join("none")).await, Some(PinnedFolderProblem::NotFound));
            std::fs::write(root.join("file"), "").unwrap();
            assert_eq!(pinned_folder_problem(&root.join("file")).await, Some(PinnedFolderProblem::NotDirectory));
            assert_eq!(pinned_folder_problem(&root.join("file/below")).await, Some(PinnedFolderProblem::NotFound));
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert_eq!(pinned_folder_problem(&folder).await, Some(PinnedFolderProblem::NoAccess));
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
            // The parent is replaced by a link to another folder.
            std::fs::rename(root.join("real"), root.join("moved")).unwrap();
            symlink("other", root.join("real")).unwrap();
            assert_eq!(pinned_folder_problem(&folder).await, Some(PinnedFolderProblem::Moved));
            symlink("loop", root.join("loop")).unwrap();
            canonical_folder(&root.join("loop")).await.unwrap_err();
        });
    }

    #[test]
    fn names_the_reason() {
        let error = group_workspace_unavailable_error(Some(PinnedFolderProblem::Moved), Some("/x"));
        assert_eq!(
            (error.message(), error.get_str("reason").as_deref(), error.get_str("folder").as_deref()),
            ("group_workspace_unavailable:moved", Some("moved"), Some("/x"))
        );
        assert_eq!(group_workspace_unavailable_error(None, None).message(), "group_workspace_unavailable:unconfirmed");
    }
}
