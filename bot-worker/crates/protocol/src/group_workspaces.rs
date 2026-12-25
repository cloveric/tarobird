//! `src/client-protocol/group-workspaces.ts`
use tb_js::{schema, z};

/// A Host with this capability keeps every folder selected for a new group. An older
/// Host drops the unknown field, so clients must not send more than one folder to it.
/// A Bot worker advertises the same value once it passes the folders to its engine.
pub const GROUP_WORKSPACES_CAPABILITY: &str = "groups.workspaces.v1";
/// Main folder included.
pub const GROUP_WORKSPACES_LIMIT: usize = 8;

schema! {
    /// Folders used beside `workspacePath`, which stays the working directory.
    pub fn extra_workspace_paths_schema() = z::array(z::string().trim().min(1).max(4096)).min(1).max((GROUP_WORKSPACES_LIMIT - 1) as f64);
}

const GROUP_WORKSPACE_ENGINES: [&str; 7] = ["claude", "codex", "antigravity", "kimi", "opencode", "omp", "pi"];

pub fn supports_group_workspaces(engine: Option<&str>) -> bool {
    engine.is_some_and(|engine| GROUP_WORKSPACE_ENGINES.contains(&engine))
}

/// Shortest distinct folder names: `web`, or `shop/api` and `admin/api` when names repeat.
pub fn workspace_labels(paths: &[String]) -> Vec<String> {
    let parts: Vec<Vec<&str>> = paths.iter().map(|path| path.split(['\\', '/']).filter(|part| !part.is_empty()).collect()).collect();
    let label = |index: usize, depth: usize| match &parts[index] {
        names if names.is_empty() => paths[index].clone(),
        names => names[names.len().saturating_sub(depth)..].join("/"),
    };
    let short = |index: usize| {
        (1..parts[index].len()).map(|depth| (depth, label(index, depth))).find(|(depth, candidate)| {
            let folded = candidate.to_lowercase();
            (0..paths.len()).all(|other| other == index || label(other, *depth).to_lowercase() != folded)
        })
    };
    (0..paths.len()).map(|index| short(index).map_or_else(|| paths[index].clone(), |(_, candidate)| candidate)).collect()
}
