//! `src/runtime/bot-instructions.ts`: the Bot's own `AGENTS.md`, with the
//! persona its owner writes between two markers.
use std::future::Future;

use tb_engine_kit::paths::HOST;
use tb_js::fs::{self, Flag, is_missing};
use tb_js::hash::{sha256_hex, uuid};
use tb_js::json::stringify;
use tb_js::string::len16;
use tb_js::{JsError, Res};
use tb_protocol::persona::{PERSONA_MAX_LENGTH, persona_error_schema};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};

use crate::files::{self, log};

const START: &str = "<!-- TaroBot persona: start -->";
const END: &str = "<!-- TaroBot persona: end -->";
const MAX_DOCUMENT_BYTES: u64 = 1_048_576;

const UNREADABLE: &str = "persona_unreadable";
const TOO_LARGE: &str = "persona_too_large";
const UNWRITABLE: &str = "persona_unwritable";

/// Always Bot-owned, including when a conversation uses a shared project.
pub fn bot_instructions_path(state_dir: &str) -> String {
    HOST.resolve(&[state_dir, "workspace", "AGENTS.md"])
}

pub fn bot_instructions_guidance(file: &str) -> String {
    let file = stringify(file);
    format!(
        "This Bot's own instructions and persona are in {file}. If the task permits file access and this file has not been read in this conversation, read it. When the user asks to reload the Bot's instructions or persona, read this exact file again from disk and use the latest contents. An empty persona section removes the earlier persona preferences. Continue following the current project's working rules."
    )
}

/// `None` when there is no such file.
async fn read_document(file: &str, max_bytes: u64) -> Res<Option<String>> {
    let read = async {
        let info = fs::lstat(file).await?;
        if !info.is_file || info.is_symlink {
            return Err(JsError::new(UNREADABLE));
        }
        if info.size > max_bytes {
            return Err(JsError::new(TOO_LARGE));
        }
        fs::read(file).await
    };
    match read.await {
        // Damaged text must not be written back with replacement characters.
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| JsError::new(UNREADABLE)),
        Err(error) if is_missing(&error) => Ok(None),
        Err(error) if error.message() == TOO_LARGE => Err(error),
        Err(_) => Err(JsError::new(UNREADABLE)),
    }
}

pub async fn write_bot_instructions(file: &str, content: String) -> Res {
    if content.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(JsError::new(TOO_LARGE));
    }
    let temporary = format!("{file}.{}.tmp", uuid());
    let written = async {
        files::write(&temporary, content, 0o600, Flag::CreateNew).await?;
        files::sync_file(&temporary).await?;
        files::rename(&temporary, file).await
    };
    let result = written.await.map_err(|_: JsError| JsError::new(UNWRITABLE));
    let _ = fs::unlink(&temporary).await;
    result
}

struct Section<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

fn persona_section(document: &str) -> Res<Option<Section<'_>>> {
    let unreadable = || JsError::new(UNREADABLE);
    let (start, end) = match (document.find(START), document.find(END)) {
        (None, None) => return Ok(None),
        (Some(start), Some(end)) if end > start => (start, end),
        _ => return Err(unreadable()),
    };
    if document.rfind(START) != Some(start) || document.rfind(END) != Some(end) {
        return Err(unreadable());
    }
    let text = &document[start + START.len()..end];
    let newline = if text.starts_with("\r\n") { "\r\n" } else { "\n" };
    // Hand-clearing the content can leave the two markers on adjacent lines.
    let text = if text == newline { "" } else { text.strip_prefix(newline).and_then(|text| text.strip_suffix(newline)).ok_or_else(unreadable)? };
    if len16(text) > PERSONA_MAX_LENGTH {
        return Err(JsError::new(TOO_LARGE));
    }
    Ok(Some(Section { start, end: end + END.len(), text }))
}

pub fn read_bot_persona(document: &str) -> Res<&str> {
    Ok(persona_section(document)?.map_or("", |section| section.text))
}

pub fn bot_instructions_revision(document: &str) -> String {
    sha256_hex(document)
}

pub fn replace_bot_persona(document: &str, text: &str) -> Res<String> {
    // Marker text is not a valid persona: it would make later section edits ambiguous.
    if text.contains(START) || text.contains(END) {
        return Err(JsError::new(UNREADABLE));
    }
    let block = format!("{START}\n{text}\n{END}");
    if let Some(section) = persona_section(document)? {
        return Ok(format!("{}{block}{}", &document[..section.start], &document[section.end..]));
    }
    let gap = match document {
        "" => "",
        document if document.ends_with("\n\n") => "",
        document if document.ends_with('\n') => "\n",
        _ => "\n\n",
    };
    Ok(format!("{document}{gap}## Bot persona\n\n{block}\n"))
}

/// A single transaction for migration, owner edits and engine startup. The old
/// lock also serializes with released Hosts still saving agent.md during upgrade.
/// The archived file is never an input, so clearing/deleting cannot revive it.
pub async fn with_bot_instructions<T, Fut>(state_dir: &str, operation: impl FnOnce(String, String) -> Fut + 'static) -> Res<T>
where
    T: 'static,
    Fut: Future<Output = Res<T>> + 'static,
{
    let file = bot_instructions_path(state_dir);
    let workspace = HOST.dirname(&file);
    let legacy = HOST.resolve(&[state_dir, "agent.md"]);
    let owned = async {
        fs::mkdir_all(&workspace, None).await?;
        fs::lstat(&workspace).await
    };
    if !owned.await.is_ok_and(|info| info.is_dir && !info.is_symlink) {
        return Err(JsError::new(UNREADABLE));
    }
    let target = legacy.clone();
    let locked = move || async move {
        let target = file.clone();
        let work = move || async move {
            let document = migrate(&file, &legacy).await?;
            operation(file, document).await
        };
        with_file_mutex(&target, work, FileMutexOptions::default()).await
    };
    with_file_mutex(&target, locked, FileMutexOptions::default()).await
}

/// Moves a persona of `agent.md` into the document, and returns the document.
async fn migrate(file: &str, legacy: &str) -> Res<String> {
    let previous = read_document(file, MAX_DOCUMENT_BYTES).await?;
    let mut document = previous.clone().unwrap_or_default();
    let has_section = persona_section(&document)?.is_some();
    let legacy_bytes = PERSONA_MAX_LENGTH as u64 * 4;
    let old_persona = read_document(legacy, legacy_bytes).await?;
    if let Some(old_persona) = &old_persona {
        if len16(old_persona) > PERSONA_MAX_LENGTH {
            return Err(JsError::new(TOO_LARGE));
        }
        let mut archive = format!("{legacy}.migrated");
        let mut archived = read_document(&archive, legacy_bytes).await?;
        // A supported rollback can recreate agent.md (DeepSeek even creates an
        // empty one). Preserve that version too without replacing the first backup.
        if archived.as_ref().is_some_and(|archived| archived != old_persona) {
            archive = format!("{archive}.{}", sha256_hex(old_persona));
            archived = read_document(&archive, legacy_bytes).await?;
        }
        match archived {
            Some(archived) if archived != *old_persona => return Err(JsError::new(UNWRITABLE)),
            Some(_) => {}
            None => write_bot_instructions(&archive, old_persona.clone()).await?,
        }
        if !has_section {
            document = replace_bot_persona(&document, old_persona)?;
        }
    }
    if previous.as_ref() != Some(&document) {
        if let Some(previous) = previous {
            write_bot_instructions(&format!("{file}.previous"), previous).await?;
        }
        write_bot_instructions(file, document.clone()).await?;
    }
    if old_persona.is_some() {
        fs::unlink(legacy).await.map_err(|_| JsError::new(UNWRITABLE))?;
    }
    Ok(document)
}

pub async fn prepare_bot_instructions(state_dir: &str) -> Res<String> {
    let result = with_bot_instructions(state_dir, |file, _| async move { Ok(file) }).await;
    match result {
        Err(error) if persona_error_schema().accepts(&error.message().into()) => {
            // Optional user instructions must not become a service-start dependency.
            // The editor still reports the error; do not rewrite ambiguous contents or
            // silently inject the archived/legacy persona as a fallback.
            let file = bot_instructions_path(state_dir);
            log(format!("Bot instructions need manual repair ({}): {file}", error.message()));
            Ok(file)
        }
        result => result,
    }
}
