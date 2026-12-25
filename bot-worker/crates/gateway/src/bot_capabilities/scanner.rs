//! Bounded, redacting readers shared by every scan. Each page gets its own
//! read and entry budget and its own deduplication. For blocking threads.
use std::collections::HashSet;
use std::fs::DirEntry;

use tb_engine_kit::toml_text::parse_toml;
use tb_js::hash::sha256_hex;
use tb_js::json::{self, Map, Value};
use tb_js::string::{head16, is_space, locale_compare, trim};
use tb_js::{Res, bail, fs, obj, path, re};
use tb_state::secret_redaction::redact_secrets;

use super::front_matter;
use tb_runtime::bounded_read::read_bounded;

pub(super) const TEXT_LIMIT: usize = 500;
const MAX_READS: usize = 1600;
const MAX_ENTRIES: usize = 1000;
const MAX_SOURCES: usize = 200;
const MAX_FOLDER_ENTRIES: usize = 1000;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Without secrets, addresses and control characters.
pub(super) fn clean(value: &str, max: usize) -> String {
    let text = re!(r"https?:\/\/\S+").replace_all(&redact_secrets(value), "[URL]");
    let text = text.replace(|char| matches!(char, '\0'..='\x1f' | '\x7f'..='\u{9f}'), " ");
    head16(&text, max).to_owned()
}

/// `realpath(file).catch(() => file)`
pub(super) fn real_path(file: &str) -> String {
    canonical(file).unwrap_or_else(|_| file.to_owned())
}

pub(super) fn canonical(file: &str) -> Res<String> {
    let real = std::fs::canonicalize(file).map_err(|error| fs::io_error(&error, "realpath", Some(file.as_ref())))?;
    Ok(path::plain(real).to_string_lossy().into_owned())
}

/// The own keys of an object; everything else has none.
pub(super) fn fields(value: Option<&Value>) -> impl Iterator<Item = (&String, &Value)> {
    value.and_then(Value::as_object).into_iter().flatten()
}

pub(super) fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(|item| item.as_str().map(str::to_owned)).collect()
}

fn read_status<T>(read: &Res<T>) -> &'static str {
    match read {
        Ok(_) => "read",
        Err(error) if fs::is_missing(error) => "missing",
        Err(_) => "unreadable",
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Format {
    Json,
    Jsonc,
    Toml,
}

struct Source {
    source: String,
    kind: &'static str,
    status: &'static str,
}

/// `Omit<BotCapability, "id">`
pub(super) struct Row<'a> {
    pub kind: &'static str,
    pub name: &'a str,
    pub description: &'a str,
    pub scope: &'static str,
    pub source: &'a str,
    pub status: &'static str,
    pub transport: Option<&'static str>,
}

struct Entry {
    name: String,
    source: String,
    row: Value,
}

/// What decides about the servers of one configuration.
#[derive(Clone, Copy, Default)]
pub(super) struct Disabled<'a> {
    pub names: &'a [String],
    pub all: bool,
}

#[derive(Default)]
pub(super) struct Scanner {
    warnings: Vec<&'static str>,
    sources: Vec<Source>,
    entries: Vec<Entry>,
    reads: usize,
    seen_entries: HashSet<String>,
    seen_skills: HashSet<String>,
    seen_pi_directories: HashSet<String>,
    pub disabled_skills: HashSet<String>,
}

impl Scanner {
    pub fn warn(&mut self, warning: &'static str) {
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    fn is_spent(&self) -> bool {
        self.reads > MAX_READS || self.entries.len() >= MAX_ENTRIES
    }

    fn report(&mut self, source: &str, kind: &'static str, status: &'static str) {
        if self.sources.len() < MAX_SOURCES {
            self.sources.push(Source { source: clean(source, TEXT_LIMIT), kind, status });
        }
    }

    pub fn first_source_was_read(&self) -> bool {
        self.sources.first().is_some_and(|source| source.status == "read")
    }

    /// The text of a file, and what became of it.
    fn raw(&mut self, file: &str, max_bytes: u64) -> (Option<String>, &'static str) {
        self.reads += 1;
        if self.reads > MAX_READS {
            self.warn("scan_limited");
            return (None, "limited");
        }
        // Resolve intentional skill/config symlinks, then refuse FIFO/devices and a
        // last-component substitution. The bounded read also handles growing files.
        let read = canonical(file).and_then(|resolved| read_bounded(&resolved, max_bytes));
        let status = read_status(&read);
        (read.ok(), status)
    }

    pub fn document(&mut self, file: &str, source: &str, format: Format) -> Map<String, Value> {
        self.large_document(file, source, format, MAX_FILE_BYTES)
    }

    pub fn large_document(&mut self, file: &str, source: &str, format: Format, max_bytes: u64) -> Map<String, Value> {
        let (text, status) = self.raw(file, max_bytes);
        self.report(source, "config", status);
        let Some(text) = text else { return Map::new() };
        let parsed = match format {
            Format::Toml => parse_toml(&text),
            Format::Json => json_object(&text),
            Format::Jsonc => json_object(&strip_jsonc(&text)),
        };
        parsed.unwrap_or_else(|_| {
            if let Some(last) = self.sources.last_mut().filter(|last| last.source == clean(source, TEXT_LIMIT)) {
                last.status = "unreadable";
            }
            Map::new()
        })
    }

    pub fn add(&mut self, row: &Row) {
        self.add_as(row, &format!("{}\0{}", row.source, row.name));
    }

    /// Rows with the same identity are one capability.
    fn add_as(&mut self, row: &Row, identity: &str) {
        if self.entries.len() >= MAX_ENTRIES {
            self.warn("scan_limited");
            return;
        }
        let id = sha256_hex(format!("{}\0{identity}", row.kind));
        if !self.seen_entries.insert(id.clone()) {
            return;
        }
        let (name, source) = (clean(row.name, 200), clean(row.source, 1000));
        let value = obj! {
            "id": id,
            "kind": row.kind,
            "name": name.as_str(),
            "description": clean(row.description, TEXT_LIMIT),
            "scope": row.scope,
            "source": source.as_str(),
            "status": row.status,
            "transport" ?: row.transport,
        };
        self.entries.push(Entry { name, source, row: value });
    }

    /// Whether the file could be read.
    fn skill_file(&mut self, file: &str, label: &str, scope: &'static str, disabled: bool) -> bool {
        let (Some(text), _) = self.raw(file, MAX_FILE_BYTES) else { return false };
        let real = real_path(file);
        if self.seen_skills.contains(&real) {
            return true;
        }
        let Some(fields) = front_matter_block(&text).and_then(front_matter::read_fields) else { return true };
        let Some(name) = fields.name.filter(|name| !trim(name).is_empty()) else { return true };
        self.seen_skills.insert(real.clone());
        let disabled = disabled || self.disabled_skills.contains(&real) || self.disabled_skills.contains(&path::resolve(&[file]));
        let row = Row {
            kind: "skill",
            name: &name,
            description: &clean(fields.description.as_deref().unwrap_or(""), TEXT_LIMIT),
            scope,
            source: label,
            status: if disabled { "disabled" } else { "discovered" },
            transport: None,
        };
        self.add_as(&row, &real);
        true
    }

    /// The entries of a folder, up to the budget. Reports the folder.
    fn folder(&mut self, root: &str, source: &str, mut visit: impl FnMut(&mut Self, &str, &DirEntry)) {
        let failed = |error: std::io::Error| fs::io_error(&error, "scandir", Some(root.as_ref()));
        let listed = std::fs::read_dir(root).map_err(failed).and_then(|directory| {
            self.report(source, "skill", "read");
            for (index, entry) in directory.enumerate() {
                let entry = entry.map_err(failed)?;
                if index >= MAX_FOLDER_ENTRIES || self.is_spent() {
                    self.warn("scan_limited");
                    break;
                }
                visit(self, &entry.file_name().to_string_lossy(), &entry);
            }
            Ok(())
        });
        if listed.is_err() {
            self.report(source, "skill", read_status(&listed));
        }
    }

    pub fn skills(&mut self, root: &str, source: &str, scope: &'static str, disabled: bool) {
        self.skills_at(root, source, scope, disabled, 0);
    }

    fn skills_at(&mut self, root: &str, source: &str, scope: &'static str, disabled: bool, depth: usize) {
        if depth > 3 || self.is_spent() {
            self.warn("scan_limited");
            return;
        }
        self.folder(root, source, |scan, name, entry| {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir() || kind.is_symlink()) {
                return;
            }
            let (folder, label) = (path::join(&[root, name]), format!("{source}/{name}"));
            if !scan.skill_file(&path::join(&[&folder, "SKILL.md"]), &format!("{label}/SKILL.md"), scope, disabled) && name == ".system" {
                scan.skills_at(&folder, &label, "system", disabled, depth + 1);
            }
        });
    }

    /// Pi root Markdown files and nested SKILL.md, bounded like the existing metadata reader.
    pub fn pi_skills(&mut self, root: &str, source: &str, scope: &'static str) {
        self.pi_skills_at(root, source, scope, 0);
    }

    fn pi_skills_at(&mut self, root: &str, source: &str, scope: &'static str, depth: usize) {
        if depth > 3 || self.is_spent() {
            self.warn("scan_limited");
            return;
        }
        let real = canonical(root);
        let Ok(real) = real else {
            self.report(source, "skill", read_status(&real));
            return;
        };
        if !self.seen_pi_directories.insert(real) {
            return;
        }
        // A SKILL.md makes this directory a skill root; Pi does not descend below it.
        if self.skill_file(&path::join(&[root, "SKILL.md"]), &format!("{source}/SKILL.md"), scope, false) {
            return;
        }
        self.folder(root, source, |scan, name, entry| {
            if name.starts_with('.') || name == "node_modules" {
                return;
            }
            let (file, label) = (path::join(&[root, name]), format!("{source}/{name}"));
            let kind = entry.file_type().ok();
            let kind = if kind.is_some_and(|kind| kind.is_symlink()) { std::fs::metadata(&file).ok().map(|info| info.file_type()) } else { kind };
            if kind.is_some_and(|kind| kind.is_dir()) {
                scan.pi_skills_at(&file, &label, scope, depth + 1);
            } else if depth == 0 && kind.is_some_and(|kind| kind.is_file()) && name.ends_with(".md") {
                scan.skill_file(&file, &label, scope, false);
            }
        });
    }

    pub fn mcp(&mut self, servers: Option<&Value>, source: &str, scope: &'static str, disabled: Disabled) {
        for (name, value) in fields(servers) {
            let Some(server) = value.as_object().filter(|server| !server.is_empty()) else { continue };
            let off = disabled.all
                || server.get("enabled") == Some(&Value::Bool(false))
                || server.get("disabled") == Some(&Value::Bool(true))
                || disabled.names.contains(name);
            let status = if off { "disabled" } else { "configured" };
            self.add(&Row { kind: "mcp", name, description: "", scope, source, status, transport: Some(transport(server)) });
        }
    }

    pub fn json_mcp(&mut self, file: &str, source: &str, scope: &'static str, disabled: &[String]) {
        let data = self.document(file, source, Format::Json);
        self.mcp(data.get("mcpServers"), source, scope, Disabled { names: disabled, all: false });
    }

    /// `BotCapabilities["entries"]`, `["sources"]` and `["warnings"]`.
    pub fn finish(mut self) -> (Vec<Value>, Vec<Value>, Vec<&'static str>) {
        self.entries.sort_by(|a, b| locale_compare(&a.name, &b.name).then_with(|| locale_compare(&a.source, &b.source)));
        let sources = self.sources.into_iter().map(|row| obj! { "source": row.source, "kind": row.kind, "status": row.status });
        (self.entries.into_iter().map(|entry| entry.row).collect(), sources.collect(), self.warnings)
    }
}

fn json_object(text: &str) -> Res<Map<String, Value>> {
    match json::parse(text)? {
        Value::Object(object) => Ok(object),
        _ => bail!("config_requires_object"),
    }
}

fn transport(server: &Map<String, Value>) -> &'static str {
    const KNOWN: [&str; 5] = ["stdio", "http", "sse", "ws", "sdk"];
    let kind = ["type", "transport"].iter().find_map(|key| server.get(*key).filter(|value| !value.is_null())).and_then(Value::as_str);
    if let Some(known) = kind.and_then(|kind| KNOWN.into_iter().find(|known| *known == kind)) {
        return known;
    }
    let is_set = |key: &str| server.get(key).is_some_and(json::ValueExt::truthy);
    match kind {
        Some("streamable-http" | "remote") => "http",
        Some("local") => "stdio",
        _ if server.get("command").is_some_and(|command| command.is_string() || command.is_array()) => "stdio",
        _ if is_set("url") || is_set("serverUrl") || is_set("httpUrl") => "http",
        _ => "unknown",
    }
}

/// `text.match(/^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/)?.[1]`, unless empty.
fn front_matter_block(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("---")?;
    let rest = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n'))?;
    let is_end = |after: &str| after.strip_prefix("---").is_some_and(|after| after.is_empty() || after.starts_with('\n') || after.starts_with("\r\n"));
    let end = rest.match_indices('\n').map(|(index, _)| index).find(|index| is_end(&rest[index + 1..]))?;
    let block = &rest[..end];
    Some(block.strip_suffix('\r').unwrap_or(block)).filter(|block| !block.is_empty())
}

/// Removes comments, then commas before a closing bracket. A string stays as it
/// is. Everything looked for is ASCII, so the text can be cut at bytes.
fn strip_jsonc(text: &str) -> String {
    let is_line_comment = |rest: &str| rest.starts_with("//");
    let without_comments = outside_strings(text, |rest| {
        if is_line_comment(rest) {
            // The end of the line stays.
            return Some(rest.find('\n').unwrap_or(rest.len()));
        }
        let body = rest.strip_prefix("/*")?;
        Some(body.find("*/").map_or(rest.len(), |end| end + 4))
    });
    outside_strings(&without_comments, |rest| {
        let after = rest.strip_prefix(',')?.trim_start_matches(is_space);
        after.starts_with(['}', ']']).then_some(1)
    })
}

/// Copies `text` without the parts `skip` measures. `skip` sees the rest of the
/// text at every character outside strings.
fn outside_strings(text: &str, skip: impl Fn(&str) -> Option<usize>) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut at, mut copied, mut in_string) = (0, 0, false);
    let bytes = text.as_bytes();
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if in_string => at += 2,
            b'"' => {
                in_string = !in_string;
                at += 1;
            }
            b'/' | b',' if !in_string => match skip(&text[at..]) {
                Some(length) => {
                    out.push_str(&text[copied..at]);
                    at += length;
                    copied = at;
                }
                None => at += 1,
            },
            _ => at += 1,
        }
    }
    out.push_str(&text[copied..]);
    out
}
