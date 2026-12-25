//! `src/client-protocol/run-steer-marks.ts`
use tb_js::{schema, z};

use crate::index::id_schema;

pub const MAX_RUN_STEER_MARKS: usize = 64;

schema! {
    pub fn run_steer_marks_schema() = z::array(
        z::object([
            ("requestId", id_schema()),
            ("userId", id_schema().optional()),
            ("targetId", id_schema().optional()),
            ("beforeText", z::number().int().nonnegative()),
        ])
        .strict(),
    )
    .max(MAX_RUN_STEER_MARKS as f64);
}
