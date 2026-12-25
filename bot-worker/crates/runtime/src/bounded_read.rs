//! Reading files that another program may replace or extend at any time. For
//! blocking threads.
use std::io::{self, Read};
use std::path::Path;

use tb_js::fs::{io_error, open_no_follow};
use tb_js::{JsError, Res};

/// The text of a regular file of at most `max` bytes.
pub fn read_bounded(path: &str, max: u64) -> Res<String> {
    let failed = |call| move |error: io::Error| io_error(&error, call, Some(Path::new(path)));
    let file = open_no_follow(path).map_err(failed("open"))?;
    let info = file.metadata().map_err(failed("fstat"))?;
    if !info.is_file() || info.len() > max {
        return Err(JsError::new("invalid file"));
    }
    // Bound the read itself as well as the size, even if a writer grows the file.
    let mut data = Vec::with_capacity(info.len() as usize + 1);
    file.take(info.len() + 1).read_to_end(&mut data).map_err(failed("read"))?;
    if data.len() as u64 > info.len() {
        return Err(JsError::new("file changed"));
    }
    Ok(String::from_utf8(data).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
}
