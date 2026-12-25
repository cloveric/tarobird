//! Command lines the way libuv builds them for `CreateProcessW`.

/// `quote_cmd_arg`: quotes one argument for the Microsoft C runtime.
fn quote(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_owned();
    }
    if !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    if !arg.contains(['"', '\\']) {
        return format!("\"{arg}\"");
    }
    // Backslashes matter only before a quote, the closing one included.
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                quoted.push_str(&"\\".repeat(backslashes * 2 + 1));
                backslashes = 0;
            }
            _ => {
                quoted.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
            }
        }
        if ch != '\\' {
            quoted.push(ch);
        }
    }
    quoted.push_str(&"\\".repeat(backslashes * 2));
    quoted.push('"');
    quoted
}

/// The arguments of a command line, without the program.
pub(super) fn arguments(args: &[String], verbatim: bool) -> String {
    args.iter().map(|arg| if verbatim { arg.clone() } else { quote(arg) }).collect::<Vec<_>>().join(" ")
}

/// The whole command line for a program.
#[cfg_attr(not(windows), allow(dead_code, reason = "tested everywhere, needed on Windows"))]
pub(super) fn complete(program: &str, args: &[String], verbatim: bool) -> String {
    let program = if verbatim { program.to_owned() } else { quote(program) };
    if args.is_empty() { program } else { format!("{program} {}", arguments(args, verbatim)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The examples in the comment of libuv's `quote_cmd_arg`.
    #[test]
    fn quotes_like_libuv() {
        for (input, expected) in [
            (r#"hello"world"#, r#""hello\"world""#),
            (r#"hello""world"#, r#""hello\"\"world""#),
            (r"hello\world", r"hello\world"),
            (r"hello\\world", r"hello\\world"),
            (r#"hello\"world"#, r#""hello\\\"world""#),
            (r#"hello\\"world"#, r#""hello\\\\\"world""#),
            (r"hello world\", r#""hello world\\""#),
            ("", r#""""#),
            ("two words", r#""two words""#),
            ("tab\there", "\"tab\there\""),
        ] {
            assert_eq!(quote(input), expected, "{input}");
        }
        let args = ["/d".to_owned(), "\"a b\"".to_owned()];
        assert_eq!(complete("cmd.exe", &args, true), "cmd.exe /d \"a b\"");
        assert_eq!(complete("C:\\a b\\x.exe", &args, false), r#""C:\a b\x.exe" /d "\"a b\"""#);
    }
}
