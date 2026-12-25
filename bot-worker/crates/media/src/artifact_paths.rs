//! Working folders for received and produced files. App desktop and headless
//! hosts share these paths for every engine.
use tb_js::path::join;

use crate::channel_profile::{ChannelProfile, channel_profile};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactKind {
    Input,
    Output,
}

pub fn workspace_artifact_root(state_dir: &str, kind: ArtifactKind) -> String {
    workspace_artifact_root_for(state_dir, kind, channel_profile())
}

pub fn workspace_artifact_root_for(state_dir: &str, kind: ArtifactKind, profile: ChannelProfile) -> String {
    let prefix = if profile == ChannelProfile::Gateway { "tarobot" } else { "lark" };
    join(&[state_dir, "workspace", &format!(".{prefix}-{}", if kind == ArtifactKind::Input { "files" } else { "out" })])
}

/// Keeps the existing retention policy for pre-rename App working copies too.
pub fn inbound_artifact_roots(state_dir: &str) -> Vec<String> {
    vec![workspace_artifact_root(state_dir, ArtifactKind::Input), workspace_artifact_root_for(state_dir, ArtifactKind::Input, ChannelProfile::Feishu)]
}
