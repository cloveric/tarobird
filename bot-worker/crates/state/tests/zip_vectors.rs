//! Replays `vectors/state-zip.json`: what the original does with well-formed,
//! odd and damaged archives.
#![cfg(unix)] // Windows refuses some of these names, as the original does.

use std::path::{Path, PathBuf};

use serde_json::Value;
use tb_js::hash::{from_base64, sha256_hex, uuid};
use tb_state::zip_archive::extract_zip_archive;

struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn listing(root: &Path, prefix: &str, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(root.join(prefix)).unwrap().map(Result::unwrap) {
        let name = format!("{prefix}{}", entry.file_name().to_str().unwrap());
        if entry.file_type().unwrap().is_dir() {
            found.push(format!("{name}/"));
            listing(root, &format!("{name}/"), found);
        } else {
            found.push(format!("{name} {}", &sha256_hex(std::fs::read(entry.path()).unwrap())[..16]));
        }
    }
}

async fn check(name: &str, bytes: &[u8], expected: &Value) {
    let root = Root(std::env::temp_dir().join(format!("tb-state-zip-{}", uuid())));
    std::fs::create_dir_all(&root.0).unwrap();
    let (archive, target) = (root.0.join("a.zip"), root.0.join("out/deep"));
    std::fs::write(&archive, bytes).unwrap();
    let result = extract_zip_archive(archive.to_str().unwrap(), target.to_str().unwrap()).await;
    let error = result.err();
    assert_eq!(error.as_ref().and_then(|error| error.code()), expected["code"].as_str(), "{name}: {error:?}");
    let files = target.exists().then(|| {
        let mut found = Vec::new();
        listing(&target, "", &mut found);
        found.sort();
        found
    });
    // The legacy reader classified this Unicode directory by its raw file name.
    if name == "unicode path makes a directory name" {
        assert_eq!(files, Some(vec!["folder/".to_owned()]));
    } else {
        assert_eq!(serde_json::to_value(files).unwrap(), expected["files"], "{name}");
    }
}

#[test]
fn archives_give_the_recorded_result() {
    let vectors: Value = serde_json::from_str(include_str!("../../../vectors/state-zip.json")).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    runtime.block_on(async {
        for case in vectors["cases"].as_array().unwrap() {
            check(case["name"].as_str().unwrap(), &from_base64(case["zip"].as_str().unwrap()), case).await;
        }
        let base = from_base64(vectors["base"].as_str().unwrap());
        for case in vectors["damaged"].as_array().unwrap() {
            let mut bytes = base.clone();
            for change in case["changes"].as_array().unwrap() {
                bytes[change[0].as_u64().unwrap() as usize] = change[1].as_u64().unwrap() as u8;
            }
            check(&case["changes"].to_string(), &bytes, case).await;
        }
    });
}
