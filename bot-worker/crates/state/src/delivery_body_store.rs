//! `delivery-bodies/`: long replies that are owed to the App, one checksummed
//! file each.
use std::collections::HashSet;
use std::io::{self, Read};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tb_js::fs::{self, Flag, io_error};
use tb_js::hash::{sha256_hex, uuid};
use tb_js::json::Value;
use tb_js::{JsError, Res, bail, blocking, re, schema, z};

use crate::files::{self, join};
use crate::json_store::typed;
use crate::state_permissions::{STATE_DIR_MODE, STATE_FILE_MODE};

schema! {
    pub fn delivery_body_ref_schema() = z::strict([
        ("sha256", z::string().regex("^[a-f0-9]{64}$", "")),
        ("bytes", z::number().int().positive().int()),
    ]);
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryBodyRef {
    pub sha256: String,
    pub bytes: u64,
}

impl DeliveryBodyRef {
    pub fn parse(value: Option<&Value>) -> Option<Self> {
        delivery_body_ref_schema().ok(value?).and_then(typed)
    }
}

const DIRECTORY: &str = "delivery-bodies";

async fn directory(state_dir: &str, create: bool) -> Res<String> {
    let root = join(state_dir, DIRECTORY);
    if create {
        files::mkdirp(&root, STATE_DIR_MODE).await?;
    }
    if !fs::lstat(&root).await?.is_dir {
        bail!("delivery_body_directory_invalid");
    }
    if create {
        fs::chmod(&root, STATE_DIR_MODE).await?;
    }
    Ok(root)
}

/// The caller holds the obligation ledger mutex until the reference is committed.
pub async fn write_delivery_body(state_dir: &str, content: &str) -> Res<DeliveryBodyRef> {
    let root = directory(state_dir, true).await?;
    // The digest and size describe the stored bytes, not the text.
    let data = tb_js::json::stringify(content);
    let reference = DeliveryBodyRef { sha256: sha256_hex(&data), bytes: data.len() as u64 };
    let target = join(&root, &format!("{}.json", reference.sha256));
    let temporary = join(&root, &format!("{}.{}.tmp", reference.sha256, uuid()));
    let written = async {
        files::write(&temporary, data, STATE_FILE_MODE, Flag::CreateNew).await?;
        files::sync_file(&temporary).await?;
        files::rename(&temporary, &target).await
    };
    let written = written.await;
    if written.is_ok() {
        // A process crash after the ledger commit must not leave a partial body.
        // Not every platform can sync a directory; rename is still atomic.
        let _ = files::sync_dir(&root).await;
    }
    let _ = files::unlink(&temporary).await;
    written.map(|()| reference)
}

enum Body {
    Text(Vec<u8>),
    WrongSize,
}

fn read_exact_body(path: &str, size: u64) -> Result<Body, (&'static str, io::Error)> {
    let file = tb_js::fs::open_no_follow(path).map_err(|error| ("open", error))?;
    let info = file.metadata().map_err(|error| ("fstat", error))?;
    if !info.is_file() || info.len() != size {
        return Ok(Body::WrongSize);
    }
    let mut data = Vec::new();
    file.take(size + 1).read_to_end(&mut data).map_err(|error| ("read", error))?;
    Ok(if data.len() as u64 > size { Body::WrongSize } else { Body::Text(data) })
}

pub async fn read_delivery_body(state_dir: &str, reference: Option<&Value>) -> Res<String> {
    let Some(reference) = DeliveryBodyRef::parse(reference) else { bail!("delivery_body_reference_invalid") };
    let path = join(&directory(state_dir, false).await?, &format!("{}.json", reference.sha256));
    let (target, size) = (path.clone(), reference.bytes);
    let body = blocking(move || read_exact_body(&target, size)).await?.map_err(|(call, error)| io_error(&error, call, Some(&PathBuf::from(&path))))?;
    let Body::Text(data) = body else { bail!("delivery_body_size_mismatch") };
    if data.len() as u64 != reference.bytes || sha256_hex(&data) != reference.sha256 {
        bail!("delivery_body_checksum_mismatch");
    }
    let Ok(text) = String::from_utf8(data) else {
        return Err(JsError::type_error("The encoded data was not valid for encoding utf-8").with_code("ERR_ENCODING_INVALID_ENCODED_DATA"));
    };
    match tb_js::json::parse(&text)? {
        Value::String(content) => Ok(content),
        _ => bail!("delivery_body_content_invalid"),
    }
}

/// Called under the ledger mutex only after its new index has been saved.
/// Young orphans survive a grace period so an interrupted write is recoverable
/// for inspection. Never follows links or touches files outside this owned
/// directory. A cleanup failure never changes the recorded send obligation.
pub async fn prune_delivery_bodies(state_dir: &str, referenced: &HashSet<String>, cutoff_ms: f64) {
    let prune = async {
        let root = directory(state_dir, false).await?;
        for entry in fs::read_dir(&root).await? {
            if !entry.is_file || !re!(r"^[a-f0-9]{64}(?:\.json|\.[a-f0-9-]{36}\.tmp)$").test(&entry.name) || referenced.contains(&entry.name[..64]) {
                continue;
            }
            let file = join(&root, &entry.name);
            let stat = fs::lstat(&file).await?;
            if stat.is_file && stat.mtime_ms < cutoff_ms {
                files::unlink(&file).await?;
            }
        }
        Res::Ok(())
    };
    let _ = prune.await;
}
