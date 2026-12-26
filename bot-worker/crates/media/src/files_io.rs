//! File handles where the original opens with special flags.
use std::fs::File;
use std::io::Read;
use std::path::Path;

use tb_js::fs::{self, Stat, describe_file, io_error};
use tb_js::{JsError, Res};

/// Why a file could not be opened without following links.
pub enum OpenError {
    /// `ELOOP`: the path itself is a symbolic link.
    SymbolicLink(JsError),
    Other(JsError),
}

impl From<OpenError> for JsError {
    fn from(error: OpenError) -> Self {
        match error {
            OpenError::SymbolicLink(error) | OpenError::Other(error) => error,
        }
    }
}

/// Classify known links before opening on Windows. The handle check in
/// `fs::open_no_follow` also refuses replacements made after this check.
pub fn open_no_follow(path: &str) -> Result<File, OpenError> {
    let looped = || OpenError::SymbolicLink(JsError::new(format!("ELOOP: too many symbolic links encountered, open '{path}'")).with_code("ELOOP"));
    #[cfg(not(unix))]
    if std::fs::symlink_metadata(path).is_ok_and(|info| info.file_type().is_symlink()) {
        return Err(looped());
    }
    fs::open_no_follow(path).map_err(|error| {
        #[cfg(unix)]
        if error.raw_os_error() == Some(libc::ELOOP) {
            return looped();
        }
        #[cfg(windows)]
        if error.raw_os_error() == Some(1921) {
            return looped();
        }
        OpenError::Other(io_error(&error, "open", Some(Path::new(path))))
    })
}

pub fn stat_file(file: &File) -> Res<Stat> {
    describe_file(file).map_err(|error| io_error(&error, "fstat", None))
}

/// `handle.readFile()`
pub fn read_file(file: &mut File) -> Res<Vec<u8>> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|error| io_error(&error, "read", None))?;
    Ok(bytes)
}
