//! Arguments of the App's file tools.
use tb_js::json::ValueExt;
use tb_js::{Value, json, z};
use tb_protocol::index::MAX_TEXT_BYTES;

tb_js::schema! {
    pub fn artifact_args() = z::strict([
        ("path", z::string().min(1).max(4096).refine(|path| path.as_str().is_some_and(tb_js::path::is_absolute))),
        ("kind", z::choice(["file", "image", "audio", "video"])), ("caption", z::string().max(12_000).optional()),
    ]);
    pub fn batch_args() = z::strict([
        ("artifacts", z::array(artifact_args().clone()).min(1).max(50)), ("caption", z::string().max(12_000).optional()),
    ]).refine_with(&[], "Combined encoded captions exceed 200 KiB", |batch| {
        let caption = |value: &Value| value.str_prop("caption").unwrap_or_default().to_owned();
        let files = batch.arr_prop("artifacts").map(Vec::as_slice).unwrap_or_default();
        let captions: Vec<_> = std::iter::once(caption(batch)).chain(files.iter().map(caption)).collect();
        json::stringify(&captions).len() <= MAX_TEXT_BYTES
    });
}

#[derive(Clone, Debug, PartialEq)]
pub enum BackgroundArtifactCall {
    /// `app_send_file` with checked `artifact_args`
    File { arguments: Value, call_id: String },
    /// `app_send_batch` with checked `batch_args`
    Batch { arguments: Value, call_id: String },
}

impl BackgroundArtifactCall {
    pub fn name(&self) -> &'static str {
        match self {
            Self::File { .. } => "app_send_file",
            Self::Batch { .. } => "app_send_batch",
        }
    }
}

pub fn parse_background_artifact_call(name: &str, args: &Value, call_id: &str) -> Option<BackgroundArtifactCall> {
    let call_id = call_id.to_owned();
    match name {
        "app_send_file" => artifact_args().ok(args).map(|arguments| BackgroundArtifactCall::File { arguments, call_id }),
        "app_send_batch" => batch_args().ok(args).map(|arguments| BackgroundArtifactCall::Batch { arguments, call_id }),
        _ => None,
    }
}

pub fn background_artifact_paths(calls: &[BackgroundArtifactCall]) -> Vec<String> {
    let path = |value: &Value| value.str_prop("path").unwrap_or_default().to_owned();
    let mut paths = Vec::new();
    for call in calls {
        match call {
            BackgroundArtifactCall::File { arguments, .. } => paths.push(path(arguments)),
            BackgroundArtifactCall::Batch { arguments, .. } => {
                paths.extend(arguments.arr_prop("artifacts").into_iter().flatten().map(path));
            }
        }
    }
    paths
}
