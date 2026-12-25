//! Every case is recorded from the `yaml` package (`vectors/rtparts-yaml.ts`).
use tb_js::json;
use tb_js::json::Value;

use super::*;

/// Where the parsers disagree. In 80,000 other generated cases about one of
/// 1,000 differed, all with quotes, tabs, `?` or `:` in odd places.
const DIFFERENT: [&str; 5] = [
    "name: !!binary YQ==",
    "%FOO\n---\nname: a",
    "name: a\0b",
    "name: a/b\\c\r\nallowed-tools: x; y\r\ndescription: What? This!\r\nlicense: \n  - say \"hi\"\n  - ? &a ? *a <<",
    "name: Does X (Y) & Z\n\ndescription: [say \"hi\", x:{m: n}]",
];

#[test]
fn reads_what_the_original_reads() {
    let recorded = json::parse(include_str!("../../../../vectors/rtparts-yaml.json")).unwrap();
    let cases = recorded.as_array().unwrap();
    let mut wrong = Vec::new();
    for case in cases {
        let yaml = case[0].as_str().unwrap();
        let expected = case[1].as_array().map(|fields| {
            let text = |index: usize| fields.get(index).and_then(Value::as_str).map(str::to_owned);
            Fields { name: text(0), description: text(1) }
        });
        let read = read_fields(yaml);
        if DIFFERENT.contains(&yaml) {
            assert_ne!(read, expected);
        } else if read != expected {
            wrong.push(format!("{yaml:?}\n  original {expected:?}\n  port     {read:?}"));
        }
    }
    assert!(cases.len() > 1000);
    assert!(wrong.is_empty(), "{} of {} differ\n{}", wrong.len(), cases.len(), wrong[..wrong.len().min(60)].join("\n"));
}

#[test]
fn deep_nesting_and_many_aliases_are_refused_without_a_crash() {
    assert_eq!(read_fields(&format!("name: x\na: {}{}", "[".repeat(200), "]".repeat(200))).unwrap().name.as_deref(), Some("x"));
    assert_eq!(read_fields(&format!("name: x\na: {}{}", "[".repeat(100_000), "]".repeat(100_000))), None);
    let bomb: String = (1..40).map(|level| format!("a{level}: &a{level} [*a{0}, *a{0}]\n", level - 1)).collect();
    assert_eq!(read_fields(&format!("a0: &a0 x\n{bomb}name: x")), None);
}
