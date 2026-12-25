//! Compares every helper with results recorded from Node and Zod by
//! `bot-worker/vectors/js.mjs`.
use tb_js::json::{Value, ValueExt, number_text, parse, stringify, stringify_pretty};
use tb_js::{Regex, json, path, string, time, z};

fn vectors() -> Value {
    parse(include_str!("../../../vectors/js.json")).expect("vectors")
}

fn texts(value: &Value) -> Vec<&str> {
    value.as_array().unwrap().iter().map(|part| part.as_str().unwrap()).collect()
}

/// Recorded by `bot-worker/vectors/board.ts`: the texts of V8 reach the chat.
#[test]
fn json_parse_matches_v8() {
    let all = parse(include_str!("../../../vectors/board.json")).expect("vectors");
    let mut wrong = Vec::new();
    for case in all.arr_prop("json").unwrap() {
        let text = case.str_prop("text").unwrap();
        let (kind, out) = match parse(text) {
            Ok(value) => ("ok", stringify(&value)),
            Err(error) => ("error", error.message().to_owned()),
        };
        if case.str_prop(kind) != Some(&out) {
            wrong.push(format!("{text:?}\n  expected {:?}{:?}\n  got {kind} {out:?}", case.str_prop("ok"), case.str_prop("error")));
        }
    }
    assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong[..wrong.len().min(12)].join("\n"));
}

#[test]
fn strings_match() {
    let all = vectors();
    for case in all.arr_prop("strings").unwrap() {
        let end = case["end"].as_i64().map(|end| end as isize);
        let out = string::slice16(case.str_prop("text").unwrap(), case["start"].as_i64().unwrap() as isize, end);
        assert_eq!(out, case.str_prop("out").unwrap(), "{case}");
    }
    for case in all.arr_prop("plain").unwrap() {
        let text = case.str_prop("text").unwrap();
        assert_eq!(string::len16(text) as u64, case["length"].as_u64().unwrap());
        assert_eq!(string::trim(text), case.str_prop("trim").unwrap());
        assert_eq!(string::encode_uri_component(text), case.str_prop("uriPart").unwrap());
        assert_eq!(string::encode_uri(text), case.str_prop("uri").unwrap());
        assert_eq!(string::decode_uri_component(case.str_prop("uriPart").unwrap()).as_deref(), Some(text));
        assert_eq!(string::nfc(text), case.str_prop("nfc").unwrap());
        assert_eq!(string::nfkc(text), case.str_prop("nfkc").unwrap());
        assert_eq!(string::graphemes(text).collect::<Vec<_>>(), texts(&case["graphemes"]));
        assert_eq!(stringify_pretty(&json!({ "text": text, "list": [], "none": {} })), case.str_prop("pretty").unwrap());
    }
}

#[test]
fn numbers_match() {
    for case in vectors().arr_prop("numbers").unwrap() {
        let value = case["value"].as_f64().unwrap();
        // JSON has no negative zero, so the recorded input lost its sign.
        assert_eq!(number_text(value), case.str_prop("text").unwrap());
        let value = if case.str_prop("grouped") == Some("-0") { -0.0 } else { value };
        assert_eq!(stringify(&json!({ "value": value })), case.str_prop("json").unwrap());
        for (digits, text) in texts(&case["fixed"]).into_iter().enumerate() {
            // `(1e21).toFixed` switches to exponent form; nothing here needs it.
            if value.abs() < 1e21 {
                assert_eq!(string::to_fixed(value, digits), text, "{value} {digits}");
            }
        }
        if value.abs() < 1e15 {
            assert_eq!(string::group_digits(value), case.str_prop("grouped").unwrap());
        }
    }
}

#[cfg(unix)]
#[test]
fn paths_match() {
    for case in vectors().arr_prop("paths").unwrap() {
        let text = case.str_prop("text").unwrap();
        assert_eq!(path::normalize(text), case.str_prop("normalize").unwrap(), "{text}");
        assert_eq!(path::dirname(text), case.str_prop("dirname").unwrap(), "{text}");
        assert_eq!(path::basename(text), case.str_prop("basename").unwrap(), "{text}");
        assert_eq!(path::extname(text), case.str_prop("extname").unwrap(), "{text}");
        assert_eq!(path::is_absolute(text), case["absolute"].as_bool().unwrap(), "{text}");
        assert_eq!(path::join(&["/root", text, "end"]), case.str_prop("joined").unwrap(), "{text}");
        assert_eq!(path::relative("/a/q", &path::resolve(&["/z", text])), case.str_prop("relative").unwrap(), "{text}");
    }
}

#[test]
fn regular_expressions_match() {
    for case in vectors().arr_prop("regex").unwrap() {
        let (text, template) = (case.str_prop("text").unwrap(), case.str_prop("template").unwrap());
        let flags = case.str_prop("flags").unwrap();
        let regex = Regex::new(case.str_prop("source").unwrap(), flags);
        let out = if flags.contains('g') { regex.replace_all(text, template) } else { regex.replace(text, template) };
        assert_eq!(out, case.str_prop("out").unwrap(), "{case}");
        assert_eq!(regex.split(text), texts(&case["split"]), "{case}");
    }
}

#[test]
fn ordering_and_dates_match() {
    let all = vectors();
    let mut names = texts(&all["compare"]["input"]);
    names.sort_by(|a, b| string::locale_compare(a, b));
    assert_eq!(names, texts(&all["compare"]["out"]));
    for case in all.arr_prop("dates").unwrap() {
        assert_eq!(time::parse_in(case.str_prop("text").unwrap(), case.str_prop("zone").unwrap()), case["out"].as_i64(), "{case}");
    }
    // On this computer: UTC for a date alone in ISO form, else local time.
    assert_eq!(time::parse("2026-12-25"), time::parse("2026-12-25T00:00:00.000Z"));
    let local = time::parts_local(time::parse("2026-12-25 09:30").unwrap()).unwrap();
    assert_eq!((local.year, local.month, local.day, local.hour, local.minute), (2026, 12, 25, 9, 30));
    for case in all.arr_prop("isos").unwrap() {
        assert_eq!(time::iso(case["ms"].as_i64().unwrap()), case.str_prop("out").unwrap());
    }
}

/// Dates as engines write them, recorded in this zone by `vectors/cards-tools.ts`.
#[cfg(unix)]
#[test]
fn dates_without_a_zone_are_local() {
    const ZONE: &str = "America/New_York";
    if std::env::var("TZ").is_ok_and(|zone| zone == ZONE) {
        let recorded = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../vectors/cards-tools.json")).unwrap();
        for pair in json::parse(&recorded).unwrap().arr_prop("dates").unwrap() {
            assert_eq!(time::parse(pair[0].as_str().unwrap()), pair[1].as_i64(), "{pair}");
        }
        return;
    }
    let mut program = std::process::Command::new(std::env::current_exe().unwrap());
    assert!(program.args(["dates_without_a_zone_are_local", "--exact", "--nocapture"]).env("TZ", ZONE).status().unwrap().success());
}

fn schema(name: &str) -> z::Schema {
    let id = || z::string().min(1).max(8).regex("^[A-Za-z0-9_-]+$", "");
    match name {
        "absent" => z::object([("a", z::unknown())]),
        "absentOptional" => z::object([("a", z::unknown().optional()), ("b", z::unknown().nullable())]),
        "absentUnion" => z::object([("a", z::union([z::string(), z::unknown()]))]).strict(),
        "absentCaught" => z::object([("a", z::unknown().catch(json!(1))), ("b", z::unknown().transform(|_| json!(1)))]),
        "id" => id(),
        "trimmed" => z::string().trim().min(1).max(5),
        "int" => z::number().int().positive().int(),
        "range" => z::number().min(0).max(10),
        "literal" => z::literal("x"),
        "literals" => z::literals([json!(1), json!("a")]),
        "choice" => z::choice(["a", "b"]),
        "one" => z::choice(["only"]),
        "object" => z::object([("b", id()), ("a", z::number().optional()), ("c", z::boolean().default(true))]),
        "strict" => z::object([("a", z::string())]).strict(),
        "loose" => z::object([("z", z::string().optional())]).passthrough(),
        "array" => z::array(id()).min(1).max(2),
        "record" => z::record(z::string().min(2), z::number()),
        "union" => z::union([z::string(), z::number().int()]),
        "unionObjects" => z::union([z::strict([("a", z::string())]), z::strict([("b", z::number())])]),
        "tagged" => {
            z::tagged("type", [z::object([("type", z::literal("a")), ("n", z::number())]), z::strict([("type", z::choice(["b", "c"])), ("s", z::string())])])
        }
        "nullable" => z::string().nullable(),
        "nullish" => z::string().nullish(),
        "caught" => z::number().catch(7),
        "json" => z::json(),
        "uuid" => z::uuid(),
        "url" => z::string().url(),
        "datetime" => z::iso_datetime(),
        "datetimeOffset" => z::string().datetime(true),
        "length" => z::string().length(3),
        "coerce" => z::coerce_number().int(),
        "refined" => z::object([("a", z::number()), ("b", z::number())]).refine_with(&["b"], "order", |value| value["a"].as_f64() < value["b"].as_f64()),
        "checked" => z::array(z::string()).super_refine(|list, ctx| {
            let list = list.as_array().unwrap();
            if list.iter().enumerate().any(|(index, item)| list[..index].contains(item)) {
                ctx.add(&[z::Key::Index(1)], "duplicate");
            }
        }),
        "transform" => z::string().transform(|text| string::len16(text.as_str().unwrap()).into()).pipe(z::number().min(2)),
        "minThenRefine" => z::string().min(3).refine_with(&[], "must be a", |text| text.as_str().unwrap().starts_with('a')),
        "extended" => z::object([("a", z::string()), ("b", z::string())]).extend([("a", z::number()), ("c", z::string())]),
        "partial" => z::object([("a", z::string()), ("b", z::number())]).partial(),
        other => panic!("no schema {other}"),
    }
}

#[test]
fn validation_matches_zod() {
    let (mut wrong, mut wording, mut count) = (Vec::new(), Vec::new(), 0);
    for case in vectors().arr_prop("validation").unwrap() {
        count += 1;
        let name = case.str_prop("schema").unwrap();
        let input = (!case["missing"].as_bool().unwrap()).then(|| &case["input"]);
        let got = schema(name).safe_parse(input);
        let ok = case["ok"].as_bool().unwrap();
        let label = format!("{name} <- {}", input.map_or("undefined".into(), stringify));
        match got {
            Ok(value) if ok => {
                let text = value.as_ref().map(stringify);
                if text.as_deref() != case.str_prop("out") {
                    wrong.push(format!("{label}: {text:?} not {}", case["out"]));
                }
            }
            Err(issues) if !ok => {
                let (ours, theirs) = (z::zod_error(&issues).message().to_owned(), case.str_prop("error").unwrap());
                if parse(&ours).unwrap() != parse(theirs).unwrap() {
                    wording.push(format!("{label}:\n{ours}\nnot\n{theirs}"));
                }
            }
            other => wrong.push(format!("{label}: {other:?}, expected ok={ok} {}", case["error"])),
        }
    }
    assert!(count > 1000);
    assert!(wrong.is_empty(), "{} results differ:\n{}", wrong.len(), wrong.join("\n"));
    assert!(wording.is_empty(), "{} messages differ:\n{}", wording.len(), wording[..wording.len().min(200)].join("\n\n"));
}

#[test]
fn deep_json_is_read_up_to_a_limit() {
    let nested = |levels: usize| format!("{}\"]\\\"[\"{}", "[".repeat(levels), "]".repeat(levels));
    for levels in [1, 127, 128, 200, 512] {
        let text = nested(levels);
        assert_eq!(tb_js::json::stringify(&tb_js::json::parse(&text).unwrap()), text, "{levels}");
    }
    assert!(tb_js::json::parse(&nested(100_000)).is_err());
    assert!(tb_js::json::parse(&format!("{} 1", nested(200))).is_err());
}
