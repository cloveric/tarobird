//! Keep native command output displayable without dispatching Host directives.
use tb_js::re;

pub fn literal_command_output(text: &str, carries_directives: Option<&dyn Fn(&str) -> bool>, fallback: impl FnOnce() -> String) -> String {
    let Some(carries_directives) = carries_directives.filter(|carries| !text.is_empty() && carries(text)) else {
        return text.to_owned();
    };
    let longest = re!("`+", "g").find_iter(text).map(|run| run.at(0).len()).max().unwrap_or(0).max(2);
    let fence = "`".repeat(longest + 1);
    let literal = format!("{fence}\n{text}\n{fence}");
    if carries_directives(&literal) { fallback() } else { literal }
}
