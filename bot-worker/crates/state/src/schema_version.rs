//! The one schema version shared by all state files of an instance.
use tb_js::json::number_text;
use tb_js::{Map, Value};

/// Bump this when a breaking change is made to any state file format.
/// v2 adds native-history transaction fences to session.json. A v1 writer
/// strips those fields, so accepting a downgrade could resume uncertain work.
/// The payload change is additive; v1 and unversioned inputs remain readable.
pub const CURRENT_SCHEMA_VERSION: i64 = 2;

/// `Err` with the reason when the state was written by a newer version.
pub fn check_schema_compatibility(schema_version: Option<f64>) -> Result<(), String> {
    match schema_version {
        Some(version) if version > CURRENT_SCHEMA_VERSION as f64 => {
            Err(format!("State file schema version {} is newer than supported version {CURRENT_SCHEMA_VERSION}. Upgrade the bridge.", number_text(version)))
        }
        _ => Ok(()),
    }
}

/// Attaches the current schema version before writing. An existing key keeps
/// its place in the text; a new one goes last.
pub fn with_schema_version(mut state: Map<String, Value>) -> Map<String, Value> {
    state.insert("schemaVersion".to_owned(), CURRENT_SCHEMA_VERSION.into());
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_only_newer_versions() {
        assert!(check_schema_compatibility(None).is_ok());
        assert!(check_schema_compatibility(Some(2.0)).is_ok());
        assert!(check_schema_compatibility(Some(1.0)).is_ok());
        assert_eq!(check_schema_compatibility(Some(3.0)).unwrap_err(), "State file schema version 3 is newer than supported version 2. Upgrade the bridge.");
    }
}
