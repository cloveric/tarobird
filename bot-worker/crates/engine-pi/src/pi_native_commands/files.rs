//! /export and /import
use tb_js::string::{head16, nfc, trim_start};
use tb_js::{Res, path, re};

use super::select::{SingleAnswer, ask};
use super::{PiCommandChoice, PiCommandQuestion, Reply, Run, one_line};
use crate::pi_native_types::{PI_NATIVE_REJECTED, PiReplacedSession};
use crate::pi_rpc_protocol::pi_clip;

/// First argument as Pi reads it: a quoted string or the first word (interactive-mode.ts:6726-6753).
fn path_argument(args: &str) -> Option<&str> {
    let rest = trim_start(args);
    if let Some(quote) = rest.chars().next().filter(|first| matches!(first, '"' | '\'')) {
        return rest[1..].split_once(quote).map(|(inside, _)| inside);
    }
    rest.split(tb_js::string::is_space).next().filter(|word| !word.is_empty())
}

/// `value.replace(/\\/g, "/").split("/").filter(Boolean).pop()`
fn last_segment(value: &str) -> Option<&str> {
    value.rsplit(['/', '\\']).find(|part| !part.is_empty())
}

fn safe_export_name(candidate: Option<&str>, session_id: &str, extension: &str) -> String {
    // The same 80 units as before, but never half of a surrogate pair: that is not a file name.
    let clean = |value: &str| {
        let value = re!(r"[^\p{L}\p{N}._-]+", "gu").replace_all(&nfc(value), "-").to_string();
        let value = value.trim_start_matches(['.', '-']);
        let value = value.trim_end_matches(|ch: char| matches!(ch, '.' | '-') || tb_js::string::is_space(ch));
        pi_clip(value, 80).to_owned()
    };
    let candidate = candidate.unwrap_or_default();
    let ending = if extension == ".jsonl" { re!(r"\.jsonl$", "i") } else { re!(r"\.html?$", "i") };
    let mut stem = clean(&ending.replace(candidate, ""));
    if stem.is_empty() {
        let id = clean(session_id);
        let id = head16(&id, 12);
        stem = format!("pi-session-{}", if id.is_empty() { "export" } else { id });
    }
    format!("{stem}{extension}")
}

pub(super) async fn export_command(run: &Run, args: &str) -> Res<Reply> {
    let t = run.t;
    let requested = path_argument(args);
    // The terminal picks the format from the extension: `.jsonl` is the native session file, anything else HTML (interactive-mode.ts:6708-6724).
    let jsonl = requested.is_some_and(|requested| requested.to_lowercase().ends_with(".jsonl"));
    let Some(output_dir) = run.context.output_dir.as_deref().filter(|dir| !dir.is_empty()) else {
        if jsonl {
            return Ok(Reply::new(t.export_no_output));
        }
        // Without a delivery directory Pi chooses its default file; a caller-supplied path is never written.
        let written = run.call(run.controls().export_html(run.session_id(), None)).await?;
        let redirected = if requested.is_some_and(|requested| !requested.is_empty()) { t.export_redirected } else { "" };
        return Ok(Reply::new(run.sentences(&[&(t.export_done_workspace)(path::basename(&written)), redirected])));
    };
    let root = path::resolve(&[output_dir]);
    // Only a bare file name is honoured. Any path, relative or absolute, is reduced to its last segment and written here.
    let direct = |requested: &str| !requested.contains(['/', '\\']) && requested != "." && requested != "..";
    let leaf = requested.and_then(last_segment);
    let output_path = path::join(&[&root, &safe_export_name(leaf, run.session_id(), if jsonl { ".jsonl" } else { ".html" })]);
    let redirected = if requested.is_some_and(|requested| !direct(requested)) { t.export_redirected } else { "" };
    let (done, written) = if jsonl {
        let (written, entries) = run.call(run.controls().export_jsonl(run.session_id(), &output_path)).await?;
        ((t.export_jsonl_done)(path::basename(&written), entries as f64), written)
    } else {
        let written = run.call(run.controls().export_html(run.session_id(), Some(&output_path))).await?;
        ((t.export_done)(path::basename(&written)), written)
    };
    Ok(Reply { file: Some(written), ..Reply::new(run.sentences(&[&done, redirected])) })
}

/// Replies name a local file by its last segment only.
fn file_name(value: &str) -> String {
    let name = one_line(last_segment(value).unwrap_or_default(), 80);
    if name.is_empty() { "…".to_owned() } else { name }
}

/// The terminal asks "Replace current session with <path>?" and then copies the
/// file into the session directory and switches to it (interactive-mode.ts:6755-6800).
/// Here the switch always needs the confirmation card; there is no text form.
pub(super) async fn import_command(run: &Run, args: &str) -> Res<Reply> {
    let t = run.t;
    let Some(source) = path_argument(args).filter(|source| !source.is_empty()) else {
        return Ok(Reply::new(t.import_usage));
    };
    let file = file_name(source);
    match import_file(run, source, &file).await {
        Err(error) if error.is(PI_NATIVE_REJECTED) && error.get_str("reason").as_deref() == Some("not-found") => Ok(Reply::new((t.import_not_found)(&file))),
        result => result,
    }
}

async fn import_file(run: &Run, source: &str, file: &str) -> Res<Reply> {
    let t = run.t;
    let Some(found) = run.call(run.controls().inspect_import(run.session_id(), source)).await? else {
        return Ok(Reply::new((t.import_not_session)(file)));
    };
    if !found.same_workspace {
        return Ok(Reply::new((t.import_other_workspace)(file)));
    }
    if found.already_present {
        return Ok(Reply::new((t.import_already_present)(file)));
    }
    if run.context.ask.is_none() {
        return Ok(Reply::new(t.import_needs_card));
    }
    let name = found.name.map(|name| one_line(&name, 60)).unwrap_or_default();
    let question = PiCommandQuestion {
        title: t.import_title.to_owned(),
        message: Some((t.import_confirm)(file, &name)),
        options: vec![PiCommandChoice::new(t.import_yes, "yes"), PiCommandChoice::new(t.import_no, "no")],
        ..PiCommandQuestion::default()
    };
    if !matches!(ask(run, question).await?, SingleAnswer::Value(value) if value == "yes") {
        return Ok(Reply::new(t.cancelled));
    }
    let PiReplacedSession { session_id, cancelled, .. } = run.call(run.controls().import_session(run.session_id(), source)).await?;
    Ok(if cancelled { Reply::new(t.import_cancelled) } else { Reply::replaced((t.import_done)(file), session_id) })
}
