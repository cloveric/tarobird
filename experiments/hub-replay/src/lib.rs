// Diagnostic extension for the existing SQLite connection. No second database
// handle, no file access, no trust in payload JSON and no user-level projection.
use rusqlite::{
    ffi,
    functions::{Context, FunctionFlags},
    Connection, Result,
};
use std::os::raw::{c_char, c_int};

/// # Safety
/// Only SQLite may call this with its extension API and an open database.
#[no_mangle]
pub unsafe extern "C" fn sqlite3_extension_init(
    db: *mut ffi::sqlite3,
    error: *mut *mut c_char,
    api: *mut ffi::sqlite3_api_routines,
) -> c_int {
    unsafe { Connection::extension_init2(db, error, api, register) }
}
fn register(db: Connection) -> Result<bool> {
    db.create_scalar_function(
        c"replay_window",
        3,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DIRECTONLY,
        window,
    )?;
    Ok(false)
}
fn window(ctx: &mut Context<'_>) -> Result<Vec<u8>> {
    let conversation: String = ctx.get(0)?;
    let after: i64 = ctx.get(1)?;
    let count = ctx.get::<i64>(2)?.clamp(1, 64);
    // SAFETY: synchronous SQLite callback, statement and borrowed connection
    // are dropped before this function returns. No handle escapes to a worker.
    let db = unsafe { ctx.get_connection()? };
    let mut stmt = db.prepare("SELECT seq,at,kind,CASE WHEN octet_length(payload_json)<=16384 THEN payload_json END FROM main.events WHERE conversation_id=? AND seq>? ORDER BY seq LIMIT ?")?;
    let mut rows = stmt.query((&conversation, after, count + 1))?;
    let mut out = vec![0u8];
    let mut used = 0;
    while let Some(row) = rows.next()? {
        if used == count {
            out[0] = 1;
            break;
        }
        let kind = row.get_ref(2)?.as_str()?.as_bytes();
        let payload = row.get_ref(3)?.as_str_or_null()?;
        let body = payload.unwrap_or_default().as_bytes();
        let n = 24 + kind.len() + body.len();
        if used > 0 && out.len() + n > 1024 * 1024 {
            out[0] = 1;
            break;
        }
        out.extend_from_slice(&row.get::<_, i64>(0)?.to_le_bytes());
        out.extend_from_slice(&row.get::<_, i64>(1)?.to_le_bytes());
        out.extend_from_slice(&(kind.len() as u32).to_le_bytes());
        out.extend_from_slice(
            &payload
                .map_or(u32::MAX, |_| body.len() as u32)
                .to_le_bytes(),
        );
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        used += 1;
        if out.len() > 1024 * 1024 {
            out[0] = u8::from(rows.next()?.is_some());
            break;
        }
    }
    Ok(out)
}
