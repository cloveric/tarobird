use tb_js::json::{ValueExt, parse};
use tb_js::path::join;

/// Whether the installer's speech recognition in this folder can be used.
/// Diagnostics and the transcription fallback must agree during installation.
pub fn standard_asr_ready(root: &str) -> bool {
    let marker = join(&[root, "installation.json"]);
    if !std::path::Path::new(&join(&[root, "transcribe.py"])).exists() {
        return false;
    }
    if !std::path::Path::new(&marker).exists() {
        return true; // Installations from before this file existed.
    }
    std::fs::read_to_string(marker).ok().and_then(|text| parse(&text).ok()).is_some_and(|record| record.bool_prop("ready") == Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unfinished_installation_is_not_used() {
        let temp = crate::testing::Temp::new();
        assert!(!standard_asr_ready(&temp.0));
        temp.write("transcribe.py", "");
        assert!(standard_asr_ready(&temp.0));
        for (record, ready) in
            [("{\"ready\":true}", true), ("{\"ready\":false}", false), ("{\"ready\":1}", false), ("{}", false), ("{", false), ("null", false)]
        {
            temp.write("installation.json", record);
            assert_eq!(standard_asr_ready(&temp.0), ready, "{record}");
        }
    }
}
