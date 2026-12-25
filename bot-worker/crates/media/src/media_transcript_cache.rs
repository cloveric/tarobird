//! Transcripts of already authorised attachments, reused within one Host and
//! conversation for a day.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tb_js::abort::unless_aborted;
use tb_js::fs::{self, Flag};
use tb_js::hash::{Sha256Stream, sha256_hex, uuid};
use tb_js::json::{ValueExt, parse, stringify};
use tb_js::string::trim;
use tb_js::{AbortSignal, JsError, Res, Value, json, path, re, time, warn};

use crate::files_io::{open_no_follow, stat_file};
use tb_state::file_mutex::{FileMutexOptions, with_file_mutex};
use tb_state::os;

const MAX_BYTES: u64 = 1024 * 1024;
const TTL_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_ENTRIES: usize = 128;

thread_local! {
    static LAST_PRUNED: RefCell<HashMap<String, i64>> = RefCell::default();
    static UNAVAILABLE_WARNED: Cell<bool> = const { Cell::new(false) };
}

/// Belongs to this user, and nobody else can use it.
fn private(info: &fs::Stat) -> bool {
    !cfg!(unix) || Some(info.uid) == os::uid() && info.mode & 0o077 == 0
}

async fn private_directory(directory: &str) -> Res {
    fs::mkdir_all(directory, Some(0o700)).await?;
    let info = fs::lstat(directory).await?;
    if !info.is_dir || info.is_symlink || !private(&info) {
        return Err(JsError::new("media_transcript_cache_unavailable"));
    }
    Ok(())
}

/// Missing, damaged or unsafe cache entries never supply a transcript.
fn read(file: &str) -> Option<String> {
    let handle = open_no_follow(file).ok()?;
    let info = stat_file(&handle).ok()?;
    if !info.is_file || info.size > MAX_BYTES || !private(&info) {
        return None;
    }
    let mut bytes = Vec::new();
    handle.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let value = parse(&String::from_utf8_lossy(&bytes)).ok()?;
    let (at, now) = (value.f64_prop("at")?, time::now_ms());
    let fresh = value.f64_prop("version") == Some(1.0) && at <= now as f64 && at > (now - TTL_MS) as f64;
    value.str_prop("text").filter(|text| fresh && !trim(text).is_empty()).map(str::to_owned)
}

async fn prune(directory: &str) -> Res {
    let now = time::now_ms();
    let due = LAST_PRUNED.with_borrow_mut(|pruned| {
        let due = now - pruned.get(directory).copied().unwrap_or(0) >= 60_000;
        if due {
            if pruned.len() > 32 {
                pruned.clear();
            }
            pruned.insert(directory.to_owned(), now);
        }
        due
    });
    if !due {
        return Ok(());
    }
    let mut entries = Vec::new();
    for name in fs::names(directory).await? {
        if re!(r"^[a-f0-9]{64}\.json$").test(&name) {
            let file = path::join(&[directory, &name]);
            if let Ok(info) = fs::stat(&file).await {
                entries.push((file, info.mtime_ms));
            }
        }
    }
    entries.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (index, (file, mtime)) in entries.into_iter().enumerate() {
        if index >= MAX_ENTRIES - 1 || mtime < (now - TTL_MS) as f64 {
            fs::rm_all(file).await?;
        }
    }
    Ok(())
}

/// SHA-256 of a file, read away from the event loop.
async fn digest(file: &str, signal: Option<&AbortSignal>) -> Res<String> {
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let stop = Stop(Arc::default());
    let (stopped, path) = (stop.0.clone(), file.to_owned());
    let work = tb_js::blocking(move || {
        let mut handle = std::fs::File::open(path)?;
        let (mut hash, mut buffer) = (Sha256Stream::default(), vec![0; 64 * 1024]);
        loop {
            let count = handle.read(&mut buffer)?;
            if count == 0 || stopped.load(Ordering::Relaxed) {
                return Ok(hash.hex());
            }
            hash.update(&buffer[..count]);
        }
    });
    let work = async { work.await?.map_err(|error: std::io::Error| fs::io_error(&error, "open", Some(file.as_ref()))) };
    unless_aborted(signal, work).await
}

pub struct ReuseMediaTranscript {
    pub host_dir: String,
    pub conversation_id: String,
    pub attachment_id: String,
    pub file: String,
    /// Everything that decides how a recording is transcribed. Its JSON text
    /// is part of the key, so the order of its keys matters.
    pub policy: Value,
    pub signal: Option<AbortSignal>,
    /// 20 minutes when absent.
    pub wait_timeout_ms: Option<f64>,
}

/// Returns the known transcript of the same recording, or that of `work`.
///
/// The file mutex works across Bot processes and never steals a live owner.
/// Cancelling a waiter cannot stop the owner; cancelling the owner frees the
/// slot so that another Bot may try. Failed, partial and empty results are
/// never kept.
pub async fn reuse_media_transcript<Fut>(input: ReuseMediaTranscript, work: impl FnOnce() -> Fut + 'static) -> Res<String>
where
    Fut: Future<Output = Res<String>> + 'static,
{
    let signal = input.signal;
    tb_js::abort::check(signal.as_ref())?;
    let content = digest(&input.file, signal.as_ref()).await?;
    let key = sha256_hex(stringify(&json!([1, input.conversation_id, input.attachment_id, content, input.policy])));
    let directory = path::join(&[&input.host_dir, "media-transcripts"]);
    let file = path::join(&[&directory, &format!("{key}.json")]);
    if private_directory(&directory).await.is_err() {
        // The cache adds no authority: this recording was already authorised
        // and downloaded. Refuse the unsafe cache, but still transcribe. Lock
        // timeouts and failed transcriptions do not come here.
        tb_js::abort::check(signal.as_ref())?;
        if !UNAVAILABLE_WARNED.replace(true) {
            warn!("ASR reuse unavailable; transcribing without cache");
        }
        return work().await;
    }
    let _ = prune(&directory).await;
    let options =
        FileMutexOptions { signal: signal.clone(), wait_timeout_ms: Some(input.wait_timeout_ms.unwrap_or(20.0 * 60_000.0)), ..FileMutexOptions::default() };
    let target = file.clone();
    let transcribe = move || async move {
        tb_js::abort::check(signal.as_ref())?;
        if let Some(previous) = read(&file) {
            return Ok(previous);
        }
        let text = work().await?;
        tb_js::abort::check(signal.as_ref())?;
        let bytes = stringify(&json!({ "version": 1, "at": time::now_ms(), "text": text }));
        if !trim(&text).is_empty() && bytes.len() as u64 <= MAX_BYTES {
            let temporary = format!("{file}.{}.tmp", uuid());
            // Keeping the result cannot turn a finished transcription into a failure.
            if fs::write(&temporary, bytes, Some(0o600), Flag::CreateNew).await.is_ok() {
                let _ = fs::rename(&temporary, &file).await;
            }
            let _ = fs::rm_all(&temporary).await;
        }
        Ok(text)
    };
    with_file_mutex(&target, transcribe, options).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Temp, local, until};
    use std::rc::Rc;
    use tb_js::{AbortController, Deferred, Promise};

    struct Lab {
        temp: Temp,
        calls: Rc<Cell<usize>>,
    }

    impl Lab {
        fn new() -> Self {
            let temp = Temp::new();
            temp.write("recording.m4a", "recorded voice");
            Self { temp, calls: Rc::default() }
        }
        fn input(&self) -> ReuseMediaTranscript {
            ReuseMediaTranscript {
                host_dir: self.temp.0.clone(),
                conversation_id: "group".into(),
                attachment_id: "recording".into(),
                file: self.temp.path("recording.m4a"),
                policy: json!({ "route": "cloud" }),
                signal: None,
                wait_timeout_ms: None,
            }
        }
        async fn ask(&self, input: ReuseMediaTranscript, answer: Res<&'static str>) -> Res<String> {
            let calls = self.calls.clone();
            reuse_media_transcript(input, move || async move {
                calls.set(calls.get() + 1);
                answer.map(str::to_owned)
            })
            .await
        }
        async fn text(&self, answer: &'static str) -> String {
            self.ask(self.input(), Ok(answer)).await.unwrap()
        }
        fn entry(&self) -> String {
            let folder = self.temp.path("media-transcripts");
            let names = std::fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned());
            let names: Vec<String> = names.filter(|name| !name.ends_with(".mutex.lock")).collect();
            assert!(names.len() == 1 && names[0].ends_with(".json"), "{names:?}");
            path::join(&[&folder, &names[0]])
        }
    }

    #[test]
    fn a_result_is_kept_for_the_same_recording_and_policy_only() {
        local(async {
            let lab = Lab::new();
            assert_eq!(lab.text("one").await, "one");
            assert_eq!(lab.text("two").await, "one");
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                assert_eq!(std::fs::metadata(lab.entry()).unwrap().mode() & 0o777, 0o600);
                assert_eq!(std::fs::metadata(lab.temp.path("media-transcripts")).unwrap().mode() & 0o777, 0o700);
            }
            for input in [
                ReuseMediaTranscript { conversation_id: "another".into(), ..lab.input() },
                ReuseMediaTranscript { attachment_id: "another".into(), ..lab.input() },
                ReuseMediaTranscript { policy: json!({ "route": "local" }), ..lab.input() },
            ] {
                assert_eq!(lab.ask(input, Ok("fresh")).await.unwrap(), "fresh");
            }
            lab.temp.write("recording.m4a", "replacement bytes");
            assert_eq!(lab.text("replaced").await, "replaced");
            assert_eq!(lab.calls.get(), 5);
            let missing = ReuseMediaTranscript { file: lab.temp.path("none"), ..lab.input() };
            assert!(lab.ask(missing, Ok("x")).await.unwrap_err().has_code("ENOENT"));
        });
    }

    #[test]
    fn the_key_is_that_of_the_original() {
        // JSON.stringify([1, "group", "recording", sha256("recorded voice"), { route: "cloud" }]), hashed with Node.
        local(async {
            let lab = Lab::new();
            lab.text("x").await;
            assert_eq!(path::basename(&lab.entry()), "80c95c5178352de32c1386bbebc181886aaf25621c86c2c922612714357924d9.json");
        });
    }

    #[test]
    fn failed_empty_and_cancelled_results_are_not_kept() {
        local(async {
            let lab = Lab::new();
            assert_eq!(lab.ask(lab.input(), Err(JsError::new("partial"))).await.unwrap_err().message(), "partial");
            let controller = AbortController::new();
            let stop = controller.clone();
            let cancelled = reuse_media_transcript(ReuseMediaTranscript { signal: Some(controller.signal()), ..lab.input() }, move || async move {
                stop.abort();
                Ok("late".to_owned())
            });
            assert!(cancelled.await.unwrap_err().is("AbortError"));
            for (answer, expected) in [("", ""), (" \n", " \n"), ("complete", "complete"), ("again", "complete")] {
                assert_eq!(lab.text(answer).await, expected);
            }
            assert_eq!(lab.calls.get(), 4);
        });
    }

    #[test]
    fn a_waiter_can_leave_while_the_owner_goes_on() {
        local(async {
            let (lab, gate) = (Lab::new(), Deferred::<()>::new());
            let (hold, calls) = (gate.promise(), lab.calls.clone());
            let owner = Promise::start(reuse_media_transcript(lab.input(), move || async move {
                calls.set(1);
                hold.await?;
                Ok("shared".to_owned())
            }));
            until(|| lab.calls.get() == 1).await;
            let controller = AbortController::new();
            let input = ReuseMediaTranscript { signal: Some(controller.signal()), ..lab.input() };
            let calls = lab.calls.clone();
            let waiting = Promise::start(reuse_media_transcript(input, move || async move {
                calls.set(100);
                Ok("wrong".to_owned())
            }));
            tb_js::time::sleep(20).await;
            controller.abort();
            assert!(waiting.await.unwrap_err().is("AbortError"));
            gate.resolve(());
            assert_eq!(owner.await.unwrap(), "shared");
            assert_eq!(lab.text("wrong").await, "shared");
            assert_eq!(lab.calls.get(), 1);
        });
    }

    #[test]
    fn unusable_entries_are_replaced_and_old_ones_removed() {
        local(async {
            let lab = Lab::new();
            lab.text("old").await;
            let entry = |shift: i64| stringify(&json!({ "version": 1, "at": time::now_ms() + shift, "text": "old" }));
            let good = std::fs::read_to_string(lab.entry()).unwrap();
            for bytes in [
                entry(60_000),
                entry(-TTL_MS - 1),
                "{".into(),
                "x".repeat(MAX_BYTES as usize + 1),
                good.replace("\"version\":1", "\"version\":2"),
                good.replace("old", " "),
            ] {
                std::fs::write(lab.entry(), bytes).unwrap();
                assert_eq!(lab.text("fresh").await, "fresh");
            }
            let folder = lab.temp.path("media-transcripts");
            let stale = lab.temp.write(&format!("media-transcripts/{}.json", "a".repeat(64)), "{}");
            let other = lab.temp.write("media-transcripts/notes.json", "{}");
            let long_ago = std::time::SystemTime::now() - std::time::Duration::from_millis(TTL_MS as u64 + 1000);
            for file in [&stale, &other] {
                std::fs::File::options().write(true).open(file).unwrap().set_modified(long_ago).unwrap();
            }
            let exists = |file: &str| std::path::Path::new(file).exists();
            // Looked at once a minute.
            prune(&folder).await.unwrap();
            assert!(exists(&stale));
            LAST_PRUNED.with_borrow_mut(HashMap::clear);
            prune(&folder).await.unwrap();
            assert!(!exists(&stale) && exists(&other));
            for index in 0..MAX_ENTRIES + 5 {
                lab.temp.write(&format!("media-transcripts/{index:064x}.json"), "{}");
            }
            LAST_PRUNED.with_borrow_mut(HashMap::clear);
            prune(&folder).await.unwrap();
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), MAX_ENTRIES);
        });
    }

    #[cfg(unix)]
    #[test]
    fn links_and_open_folders_never_supply_a_transcript() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        local(async {
            let lab = Lab::new();
            lab.text("safe").await;
            let contents = stringify(&json!({ "version": 1, "at": time::now_ms(), "text": "untrusted" }));
            let (entry, outside) = (lab.entry(), lab.temp.write("outside.json", &contents));
            std::fs::remove_file(&entry).unwrap();
            symlink(&outside, &entry).unwrap();
            assert_eq!(lab.text("fresh").await, "fresh");
            std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(lab.text("private again").await, "private again");
            let folder = lab.temp.path("media-transcripts");
            std::fs::remove_dir_all(&folder).unwrap();
            symlink(&lab.temp.0, &folder).unwrap();
            assert_eq!(lab.text("not kept").await, "not kept");
            assert_eq!(lab.text("not kept either").await, "not kept either");
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), contents);
        });
    }
}
