//! Next times recorded from the npm package `croner` by vectors/media-cron.ts.
use tb_js::json::ValueExt;
use tb_js::{Value, time};
use tb_media::croner::next_run;

fn list(value: &Value, key: &str) -> Vec<Value> {
    value.arr_prop(key).unwrap().clone()
}

/// The first difference of one expression.
fn difference(case: &Value, zones: &[Value], references: &[i64]) -> Option<String> {
    let expression = case.str_prop("expression").unwrap();
    for (zone, runs) in zones.iter().zip(list(case, "runs")) {
        // Recorded with TZ=UTC; `None` would mean this computer's zone.
        let zone = zone.as_str().unwrap_or("UTC");
        for (index, reference) in references.iter().enumerate() {
            let expected = runs.as_array().map_or(&runs, |runs| &runs[index]);
            let found = match next_run(expression, Some(zone), *reference) {
                Ok(found) => found.map_or(Value::Null, Value::from),
                Err(error) => Value::from(format!("{}: {}", error.name(), error.message())),
            };
            if found != *expected {
                return Some(format!("{expression:?} {zone} after {}\n  {found}\n  {expected}", time::iso(*reference)));
            }
        }
    }
    None
}

#[test]
fn next_runs_match() {
    let vectors: Value = tb_js::json::parse(include_str!("../../../vectors/media-cron.json")).unwrap();
    let (zones, cases) = (list(&vectors, "zones"), list(&vectors, "cases"));
    let references: Vec<i64> = list(&vectors, "references").iter().map(|text| time::parse(text.as_str().unwrap()).unwrap()).collect();
    let workers = std::thread::available_parallelism().map_or(4, usize::from);
    let wrong: Vec<String> = std::thread::scope(|scope| {
        let shares: Vec<_> = cases
            .chunks(cases.len().div_ceil(workers))
            .map(|share| {
                let (zones, references) = (&zones, &references);
                scope.spawn(move || share.iter().filter_map(|case| difference(case, zones, references)).collect::<Vec<_>>())
            })
            .collect();
        shares.into_iter().flat_map(|share| share.join().unwrap()).collect()
    });
    assert!(wrong.is_empty(), "{} of {}\n{}", wrong.len(), cases.len(), wrong.iter().take(40).cloned().collect::<Vec<_>>().join("\n"));
}
