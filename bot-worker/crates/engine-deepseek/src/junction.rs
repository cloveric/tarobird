//! A Windows directory junction, as `fs.symlink(target, path, "junction")`
//! makes it. Unlike a symbolic link it needs no privilege. The standard
//! library has no stable call for it.
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

/// `target` may be relative to the directory of `path`.
pub fn create(target: impl AsRef<Path>, path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();
    let target = tb_js::path::resolve(&[&tb_js::path::dirname(&path.to_string_lossy()), &target.as_ref().to_string_lossy()]).replace('/', "\\");
    let target = target.trim_end_matches('\\');
    let wide = |text: String| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let substitute = wide(format!("\\??\\{target}\\"));
    let print = wide(format!("{target}\\"));

    let mut names: Vec<u16> = Vec::with_capacity(4 + substitute.len() + print.len());
    // Offsets and lengths in bytes; the lengths leave out the final NUL.
    names.extend([0, (substitute.len() as u16 - 1) * 2, substitute.len() as u16 * 2, (print.len() as u16 - 1) * 2]);
    names.extend(&substitute);
    names.extend(&print);
    let length = names.len() * 2;
    if length > 16 * 1024 - 8 {
        return Err(io::ErrorKind::InvalidFilename.into());
    }
    let mut buffer = Vec::with_capacity(8 + length);
    buffer.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buffer.extend((length as u16).to_le_bytes());
    buffer.extend([0, 0]);
    names.iter().for_each(|unit| buffer.extend(unit.to_le_bytes()));

    std::fs::create_dir(path)?;
    let linked =
        std::fs::OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(path).and_then(|directory| {
            let mut returned = 0;
            // SAFETY: the handle is open for the whole call and the buffer is a
            // complete REPARSE_DATA_BUFFER of the given length.
            let done = unsafe {
                DeviceIoControl(
                    directory.as_raw_handle(),
                    FSCTL_SET_REPARSE_POINT,
                    buffer.as_ptr().cast(),
                    buffer.len() as u32,
                    std::ptr::null_mut(),
                    0,
                    &mut returned,
                    std::ptr::null_mut(),
                )
            };
            if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
        });
    if linked.is_err() {
        let _ = std::fs::remove_dir(path);
    }
    linked
}
