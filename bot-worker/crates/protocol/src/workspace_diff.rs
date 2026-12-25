//! `src/client-protocol/workspace-diff.ts`
use tb_js::{schema, z};

pub const WORKSPACE_DIFF_MAX_LINES: usize = 1000;
pub const WORKSPACE_DIFF_LINE_CHARS: usize = 4096;

schema! {
    pub fn workspace_diff_line_schema() = z::object([
        ("kind", z::choice(["context", "add", "delete", "meta"])),
        ("text", z::string().max(WORKSPACE_DIFF_LINE_CHARS as f64)),
        ("oldLine", z::number().int().positive().nullable()),
        ("newLine", z::number().int().positive().nullable()),
        ("clipped", z::boolean()),
    ])
    .strict();
    pub fn workspace_diff_hunk_schema() = z::object([
        ("header", z::string().max(WORKSPACE_DIFF_LINE_CHARS as f64)),
        ("oldStart", z::number().int().nonnegative()),
        ("oldLines", z::number().int().nonnegative()),
        ("newStart", z::number().int().nonnegative()),
        ("newLines", z::number().int().nonnegative()),
        ("lines", z::array(workspace_diff_line_schema()).max(WORKSPACE_DIFF_MAX_LINES as f64)),
    ])
    .strict();
}
