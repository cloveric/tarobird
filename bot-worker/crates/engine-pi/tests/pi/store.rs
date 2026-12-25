//! `tests/pi-session-store.test.ts` on real files, and the original's own answers and files
//! (`vectors/pi-session-store.json`) for sequences of operations on the bookkeeping.
use std::cell::Cell;
use std::path::Path;
use std::time::{Duration, SystemTime};

use tb_engine_kit::Env;
use tb_engine_pi::pi_session_store::*;
use tb_js::json::{ValueExt, stringify};
use tb_js::{Map, Value, json};

use crate::calls::vectors;
use crate::common::*;

struct Scratch {
    root: TempDir,
    cwd: String,
    agent: String,
}

impl Scratch {
    fn new() -> Self {
        let root = TempDir::new("pi-store");
        Self { cwd: root.dir("workspace"), agent: root.path("agent"), root }
    }

    fn with(&self, env: &[(&str, &str)]) -> PiSessionStore {
        let mut child_env = Env::new();
        env.iter().for_each(|(key, value)| child_env.set(*key, *value));
        PiSessionStore::new(PiSessionStoreOptions { state_dir: self.root.path("state"), child_env, home_dir: Some(self.root.path("account")) })
    }

    fn store(&self) -> PiSessionStore {
        self.with(&[("PI_CODING_AGENT_DIR", &self.agent)])
    }

    fn native(&self) -> String {
        pi_native_session_dir(&self.cwd, &self.agent)
    }

    fn state_file(&self) -> String {
        self.root.path("state/pi/state.json")
    }
}

fn header(id: &str, cwd: &str) -> String {
    stringify(&json!({ "type": "session", "version": 3, "id": id, "timestamp": "2026-01-02T03:04:05.000Z", "cwd": cwd }))
}

fn user(text: &str) -> String {
    stringify(
        &json!({ "type": "message", "id": "m1", "parentId": null, "timestamp": "2026-01-02T03:04:06.000Z", "message": { "role": "user", "content": text } }),
    )
}

fn name(name: Option<&str>) -> String {
    let mut entry = json!({ "type": "session_info", "id": "s1", "parentId": null, "timestamp": "2026-01-02T03:04:07.000Z" });
    if let Some(name) = name {
        entry["name"] = name.into();
    }
    stringify(&entry)
}

fn touch(file: &str, seconds: u64) {
    std::fs::File::options().write(true).open(file).unwrap().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)).unwrap();
}

/// Writes `<time>_<file id>.jsonl` with these lines after the header.
fn session_as(dir: &str, file_id: &str, id: &str, cwd: &str, lines: &[String]) -> String {
    let file = format!("{dir}/2026-01-02T03-04-05-000Z_{file_id}.jsonl");
    write(&file, &format!("{}\n", [&[header(id, cwd)], lines].concat().join("\n")));
    file
}

fn session(dir: &str, id: &str, cwd: &str, seconds: u64, lines: &[String]) -> String {
    let file = session_as(dir, id, id, cwd, lines);
    touch(&file, seconds);
    file
}

fn ids(sessions: &[PiSessionFile]) -> Vec<&str> {
    sessions.iter().map(|session| session.session_id.as_str()).collect()
}

async fn path_of(store: &PiSessionStore, id: &str, cwd: Option<&str>) -> Option<String> {
    store.find(id, cwd).await.unwrap().map(|found| found.path)
}

// The recorded sequences

/// `"touchedAt":1798…` as `"touchedAt":"T"`
fn timeless(text: &str) -> String {
    tb_js::re!(r#"("(?:touched|decided)At": ?)1[0-9]{12}\b"#).replace_all(text, "$1\"T\"")
}

fn patch(value: &Value) -> PiRecordPatch {
    const KEYS: [&str; 6] = ["appliedBotDefault", "appliedBotModelDefault", "appliedBotThinkingDefault", "modelSource", "botDefaultModel", "externalPath"];
    let fields = value.as_object().unwrap().iter();
    fields
        .map(|(key, value)| (*KEYS.iter().find(|known| *known == key).unwrap(), Some(value.clone()).filter(|value| value.prop("$undefined").is_none())))
        .collect()
}

fn inode(s: &Scratch) -> Option<u64> {
    std::fs::metadata(s.state_file()).ok().map(|file| std::os::unix::fs::MetadataExt::ino(&file))
}

#[test]
fn answers_and_writes_what_the_original_does() {
    run(async {
        let mut steps_run = 0;
        for sequence in vectors("pi-session-store.json") {
            let s = Scratch::new();
            let mut store = s.store();
            let mut last: Option<String> = None;
            for (step, expected) in sequence["steps"].as_array().unwrap().iter().zip(sequence["results"].as_array().unwrap()) {
                let mut before = inode(&s);
                let text = |at: usize| step[at].as_str().unwrap().to_owned();
                let record = |record: PiSessionRecord| Some(Value::Object(record.0));
                let answer = match step[0].as_str().unwrap() {
                    "reopen" => {
                        store = s.store();
                        None
                    }
                    "file" => {
                        write(&s.state_file(), &text(1));
                        last = Some(text(1));
                        before = inode(&s);
                        None
                    }
                    "record" => record(store.record(&text(1)).await.unwrap()),
                    "updateRecord" => record(store.update_record(&text(1), patch(&step[2])).await.unwrap()),
                    "updateRecordIf" => Some(store.update_record_if(&text(1), patch(&step[2]), || step[3] == true).await.unwrap().into()),
                    "inheritRecord" => {
                        store.inherit_record(&text(1), &text(2)).await.unwrap();
                        None
                    }
                    "trustDecision" => store.trust_decision(&text(1)).await.unwrap().map(Value::from),
                    "setTrustDecision" => {
                        store.set_trust_decision(&text(1), &text(2)).await.unwrap();
                        None
                    }
                    "scopedModels" => Some(json!(store.scoped_models().await.unwrap())),
                    "setScopedModels" => {
                        let references: Vec<String> = step[1].as_array().unwrap().iter().map(|item| item.as_str().unwrap().to_owned()).collect();
                        store.set_scoped_models(&references).await.unwrap();
                        None
                    }
                    other => panic!("{other}"),
                };
                let answer = answer.map(|answer| timeless(&stringify(&answer)));
                assert_eq!(answer, expected.prop("answer").map(|answer| timeless(&stringify(answer))), "{step} of {}", sequence["steps"][0]);
                let now = std::fs::read_to_string(s.state_file()).ok();
                // Two writes of one millisecond have the same text, but never the same file.
                let changed = now.clone().filter(|_| now != last || inode(&s) != before).map(|now| timeless(&now));
                assert_eq!(changed, expected.str_prop("file").map(timeless), "{step} of {}", sequence["steps"][0]);
                last = now;
                steps_run += 1;
            }
        }
        assert!(steps_run > 300, "{steps_run}");
    });
}

// Places

#[test]
fn makes_the_bots_directories_privately() {
    run(async {
        let s = Scratch::new();
        let store = s.store();
        assert_eq!((store.root_dir(), store.session_dir()), (s.root.path("state/pi").as_str(), s.root.path("state/pi/sessions").as_str()));
        store.ensure_dirs().await.unwrap();
        store.ensure_dirs().await.unwrap();
        let mode = |file: &str| std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(file).unwrap().permissions()) & 0o777;
        assert_eq!(mode(store.session_dir()), 0o700);
        store.update_record("s1", vec![("appliedBotDefault", Some("abc".into()))]).await.unwrap();
        assert_eq!(mode(&s.state_file()), 0o600);
    });
}

#[test]
fn finds_pis_own_directory_as_pi_does() {
    run(async {
        let s = Scratch::new();
        assert_eq!(s.store().native_session_dir(&s.cwd).await, s.native());
        let flat = s.root.path("flat-sessions");
        let env = |dir: &str| s.with(&[("PI_CODING_AGENT_DIR", &s.agent), ("PI_CODING_AGENT_SESSION_DIR", dir)]);
        assert_eq!(env(&format!(" {flat} ")).native_session_dir(&s.cwd).await, flat);
        assert_eq!(env("~/flat").native_session_dir(&s.cwd).await, s.root.path("account/flat"));
        // Pi runs in the workspace, so a relative variable is read from there, not from the Host's own directory.
        assert_eq!(env("rel/flat").native_session_dir(&s.cwd).await, format!("{}/rel/flat", s.cwd));
        write(&format!("{}/.native-agent/settings.json", s.cwd), r#"{"sessionDir":"native-sessions"}"#);
        assert_eq!(s.with(&[("PI_CODING_AGENT_DIR", ".native-agent")]).native_session_dir(&s.cwd).await, format!("{}/native-sessions", s.cwd));

        // `sessionDir` of Pi's settings: the project file over the global one, as Pi merges them.
        let (global, project) = (format!("{}/settings.json", s.agent), format!("{}/.pi/settings.json", s.cwd));
        write(&global, r#"{"sessionDir":"~/global-sessions","defaultModel":"x"}"#);
        let fallback = s.root.path("account/global-sessions");
        assert_eq!(s.store().native_session_dir(&s.cwd).await, fallback);
        let local = format!("{}/local-sessions", s.cwd);
        // Any project value replaces the global one; an empty or null value means Pi's default directory.
        // A project file Pi cannot parse counts as empty, so the global value applies again; a BOM is tolerated.
        for (text, expected) in [
            (r#"{"sessionDir":"local-sessions"}"#, local.clone()),
            (r#"{"sessionDir":null}"#, s.native()),
            (r#"{"sessionDir":""}"#, s.native()),
            ("{ not json", fallback),
            ("\u{feff}{\"sessionDir\":\"/synthetic/abs-sessions\"}", "/synthetic/abs-sessions".into()),
            (r#"{"sessionDir":42}"#, s.native()),
        ] {
            write(&project, text);
            assert_eq!(s.store().native_session_dir(&s.cwd).await, expected, "{text}");
        }
        // The variable still wins over both files.
        assert_eq!(env("/synthetic/env").native_session_dir(&s.cwd).await, "/synthetic/env");
    });
}

#[test]
fn finds_sessions_through_a_linked_workspace_and_a_configured_directory() {
    run(async {
        let s = Scratch::new();
        let (store, link) = (s.store(), s.root.path("linked"));
        std::os::unix::fs::symlink(&s.cwd, &link).unwrap();
        session(&s.native(), "native-real", &s.cwd, 2_000, &[]);
        session(store.session_dir(), "bot-real", &s.cwd, 1_000, &[]);
        session(store.session_dir(), "other-project", &s.root.path("other"), 3_000, &[]);
        assert_eq!(store.native_session_dir(&link).await, s.native());
        assert_eq!(ids(&store.list(&link, None).await), ["native-real", "bot-real"]);
        assert_eq!(store.find("native-real", Some(&link)).await.unwrap().unwrap().cwd, s.cwd);

        let shared = s.root.path("shared-sessions");
        write(&format!("{}/settings.json", s.agent), &stringify(&json!({ "sessionDir": shared })));
        let store = s.store();
        let mine = session(&shared, "terminal-here", &s.cwd, 2_000, &[name(Some("Here"))]);
        session(&shared, "terminal-other", &s.root.path("other"), 3_000, &[]);
        let listed = store.list(&s.cwd, None).await;
        assert_eq!(ids(&listed), ["terminal-here", "bot-real"]);
        assert_eq!((listed[0].is_native(), listed[1].is_native()), (true, false));
        assert_eq!(path_of(&store, "terminal-here", Some(&s.cwd)).await, Some(mine));
        // Found by id, it still carries its own workspace, which the adapter compares before binding.
        assert_eq!(store.find("terminal-other", Some(&s.cwd)).await.unwrap().unwrap().cwd, s.root.path("other"));
    });
}

// Headers

#[test]
fn reads_only_a_valid_header_within_its_bounds() {
    run(async {
        let s = Scratch::new();
        let store = s.store();
        let file = s.root.path("candidate.jsonl");
        let header = async |text: &str| {
            write(&file, text);
            store.read_header(&file).await.map(|header| (header.id, header.cwd, header.version, header.timestamp, header.parent_session))
        };
        let full = r#"{"type":"session","version":3,"id":"abc","timestamp":"2026-01-02T03:04:05.000Z","cwd":"/synthetic/ws","parentSession":"/synthetic/parent.jsonl","surprise":{}}"#;
        let expected = ("abc".into(), "/synthetic/ws".into(), Some(3.0), Some("2026-01-02T03:04:05.000Z".into()), Some("/synthetic/parent.jsonl".into()));
        assert_eq!(header(&format!("{full}\n{}\n", user("hello"))).await, Some(expected));
        // No newline, and the first version of the format.
        assert_eq!(header(r#"{"type":"session","id":"v1","cwd":"/synthetic/ws"}"#).await, Some(("v1".into(), "/synthetic/ws".into(), None, None, None)));
        let endless = format!("{{\"type\":\"session\",\"id\":\"big\",\"cwd\":\"/synthetic/ws\",\"pad\":\"{}\"}}\n", "x".repeat(200_000));
        for text in [
            "",
            "hello world\n",
            "[1,2,3]\n",
            &user("x"),
            "{\"type\":\"session\",\"cwd\":\"/synthetic/ws\"}\n",
            "{\"type\":\"session\",\"id\":\"a\",\"cwd\":\"\"}\n",
            "{\"type\":\"session\",\"id\":7,\"cwd\":\"/synthetic/ws\"}\n",
            &endless,
        ] {
            assert_eq!(header(text).await, None, "{:?}", text.get(..60));
        }
        assert!(store.read_header(&s.root.0).await.is_none() && store.read_header("/synthetic/missing").await.is_none());
    });
}

// Finding one

#[test]
fn finds_a_session_by_its_name_and_confirms_it_in_the_header() {
    run(async {
        let s = Scratch::new();
        let store = s.store();
        let dir = store.session_dir().to_owned();
        let file = session_as(&dir, "sess-1", "sess-1", &s.cwd, &[user("hi"), name(Some("My session"))]);
        let found = store.find("sess-1", Some(&s.cwd)).await.unwrap().unwrap();
        assert_eq!(
            (&found.path, found.name.as_deref(), found.created_at.as_deref(), found.is_native()),
            (&file, Some("My session"), Some("2026-01-02T03:04:05.000Z"), false)
        );
        assert!(tb_js::re!(r"^20\d\d-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$").test(&found.updated_at));

        // Never by the file name alone.
        session_as(&dir, "wanted", "someone-else", &s.cwd, &[]);
        session_as(&dir, "prefix_wanted2", "prefix_wanted2", &s.cwd, &[]);
        write(&format!("{dir}/2026-01-02T03-04-05-000Z_notes.jsonl"), "not a session\n");
        write(&format!("{dir}/2026-01-02T03-04-05-000Z_other.txt"), &format!("{}\n", header("other", &s.cwd)));
        std::fs::create_dir(format!("{dir}/2026-01-02T03-04-05-000Z_dir.jsonl")).unwrap();
        for id in ["wanted", "wanted2", "notes", "other", "dir", "../escape", "", "missing"] {
            assert_eq!(path_of(&store, id, Some(&s.cwd)).await, None, "{id}");
        }
        assert!(path_of(&store, "prefix_wanted2", Some(&s.cwd)).await.is_some());

        // Pi's own directory counts only with a workspace, and the Bot's copy goes first.
        let native = session_as(&s.native(), "native-1", "native-1", &s.cwd, &[]);
        assert_eq!(path_of(&store, "native-1", None).await, None);
        assert_eq!(path_of(&store, "native-1", Some(&s.cwd)).await, Some(native));
        session_as(&s.native(), "both", "both", &s.cwd, &[]);
        let bot = session_as(&dir, "both", "both", &s.cwd, &[]);
        assert_eq!(path_of(&store, "both", Some(&s.cwd)).await, Some(bot));
    });
}

#[test]
fn opens_a_remembered_session_in_place() {
    run(async {
        let s = Scratch::new();
        let store = s.store();
        let elsewhere = session_as(&s.root.path("elsewhere"), "ext-1", "ext-1", &s.cwd, &[name(Some("External"))]);
        assert_eq!(path_of(&store, "ext-1", Some(&s.cwd)).await, None);
        store.update_record("ext-1", vec![("externalPath", Some(elsewhere.as_str().into()))]).await.unwrap();
        let found = store.find("ext-1", None).await.unwrap().unwrap();
        assert_eq!((&found.path, found.is_native(), found.name.as_deref()), (&elsewhere, true, Some("External")));
        store.update_record("claimed-id", vec![("externalPath", Some(elsewhere.as_str().into()))]).await.unwrap();
        assert_eq!(path_of(&store, "claimed-id", Some(&s.cwd)).await, None);
        // Nothing is forgotten when the file is gone.
        std::fs::remove_file(&elsewhere).unwrap();
        assert_eq!(path_of(&store, "ext-1", Some(&s.cwd)).await, None);
        assert_eq!(store.record("ext-1").await.unwrap().text("externalPath"), Some(elsewhere.as_str()));
    });
}

// Listing

#[test]
fn lists_the_sessions_of_a_workspace_newest_first() {
    run(async {
        let s = Scratch::new();
        let store = s.store();
        assert!(store.list(&s.cwd, None).await.is_empty());
        let dir = store.session_dir().to_owned();
        session(&dir, "old-bot", &s.cwd, 1_000, &[]);
        session(&s.native(), "mid-native", &s.cwd, 2_000, &[name(Some("Terminal work"))]);
        session(&dir, "new-bot", &s.cwd, 3_000, &[]);
        session(&dir, "theirs", &s.root.path("other"), 6_000, &[]);
        write(&format!("{dir}/garbage.jsonl"), "{\n");
        write(&format!("{dir}/readme.txt"), "x");
        // The same id in Pi's own directory, older: the newer file wins and it is listed once.
        session(&s.native(), "new-bot", &s.cwd, 2_500, &[]);
        let sessions = store.list(&s.cwd, None).await;
        assert_eq!(ids(&sessions), ["new-bot", "mid-native", "old-bot"]);
        assert_eq!(sessions.iter().map(PiSessionFile::is_native).collect::<Vec<_>>(), [false, true, false]);
        assert_eq!((sessions[1].name.as_deref(), sessions[0].updated_at.as_str()), (Some("Terminal work"), "1970-01-01T00:50:00.000Z"));
        assert_eq!(ids(&store.list(&s.root.path("other"), None).await), ["theirs"]);
        assert_eq!(ids(&store.list(&s.cwd, Some(2)).await), ["new-bot", "mid-native"]);
        assert_eq!(ids(&store.list(&s.cwd, Some(0)).await), ["new-bot"]);
        // The session a side question got when there was none.
        session(&dir, "tarobot-btw-1", &s.cwd, 9_000, &[]);
        assert_eq!(ids(&store.list(&s.cwd, Some(1)).await), ["new-bot"]);
        // Both paths are resolved before they are compared.
        session(&dir, "dotted", &format!("{}/.", s.cwd), 9_000, &[]);
        assert_eq!(ids(&store.list(&format!("{}/", s.cwd), Some(1)).await), ["dotted"]);
    });
}

#[test]
fn takes_the_name_from_the_last_session_info() {
    run(async {
        let s = Scratch::new();
        let store = s.store();
        let dir = store.session_dir().to_owned();
        let quoted = user(r#"please explain {"type":"session_info","name":"injected"} to me"#);
        let long = "n".repeat(500);
        let cases: [(&str, Vec<String>, Option<&str>); 6] = [
            ("renamed", vec![name(Some("first")), user("x"), name(Some("  second  "))], Some("second")),
            ("cleared", vec![name(Some("had a name")), name(None)], None),
            ("blank", vec![name(Some("   "))], None),
            ("unnamed", vec![user("x")], None),
            ("quoted", vec![name(Some("real name")), quoted, r#"{"type":"custom","data":"session_info"}"#.into()], Some("real name")),
            ("long", vec![name(Some(&long))], Some(&long[..200])),
        ];
        for (id, lines, expected) in &cases {
            // Without a newline at the end.
            let file = session_as(&dir, id, id, &s.cwd, lines);
            write(&file, read(&file).trim_end());
            assert_eq!(store.find(id, None).await.unwrap().unwrap().name.as_deref(), *expected, "{id}");
        }
        assert_eq!(store.list(&s.cwd, None).await.iter().filter(|session| session.name.is_some()).count(), 3);
    });
}

// The bookkeeping

#[test]
fn a_condition_is_asked_again_once_the_file_has_been_read() {
    run(async {
        let s = Scratch::new();
        s.store().update_record("s1", vec![("appliedBotDefault", Some("abc".into()))]).await.unwrap();
        // A fresh instance has to read the file first; the condition turns false during that wait.
        let (fresh, holds) = (s.store(), Cell::new(true));
        let change = fresh.update_record_if("s1", vec![("modelSource", Some("session".into()))], || holds.get());
        let ((), changed) = tokio::join!(async { holds.set(false) }, change);
        assert!(!changed.unwrap());
        assert_eq!(s.store().record("s1").await.unwrap().text("modelSource"), None);
    });
}

#[test]
fn concurrent_changes_all_reach_the_file_and_leave_no_temporary_one() {
    run(async {
        let s = Scratch::new();
        let store = s.store();
        let changes = (0..25).map(|index| {
            let store = store.clone();
            go(async move { store.update_record(&format!("s{index}"), vec![("appliedBotDefault", Some(format!("f{index}").into()))]).await.map(drop) })
        });
        for change in changes.collect::<Vec<_>>() {
            change.await.unwrap();
        }
        store.set_trust_decision("/synthetic/confidential-client-name", "yes").await.unwrap();
        let files: Vec<_> = std::fs::read_dir(s.root.path("state/pi")).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(files, ["state.json"]);
        for index in 0..25 {
            assert_eq!(s.store().record(&format!("s{index}")).await.unwrap().text("appliedBotDefault"), Some(format!("f{index}").as_str()));
        }
        // The workspace itself is not in the trust table.
        lacks(&read(&s.state_file()), "confidential-client-name");
    });
}

#[test]
fn an_unreadable_state_file_is_never_replaced_and_is_read_again_later() {
    run(async {
        let s = Scratch::new();
        let store = s.store();
        store.update_record("kept", vec![("appliedBotDefault", Some("original".into()))]).await.unwrap();
        store.set_scoped_models(&["provider/model".into()]).await.unwrap();
        let before = read(&s.state_file());
        let allow = |mode: u32| std::fs::set_permissions(s.state_file(), std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
        allow(0);
        let fresh = s.store();
        let change = fresh.update_record("new", vec![("appliedBotDefault", Some("must-not-write".into()))]);
        let (first, second, third) = tokio::join!(change, fresh.set_trust_decision("/synthetic/new", "yes"), fresh.set_scoped_models(&[]));
        assert!(first.is_err() && second.is_err() && third.is_err());
        allow(0o600);
        assert_eq!(read(&s.state_file()), before);
        // The failed load must not remain cached, and failed mutations must not be replayed.
        fresh.update_record("recovered", vec![("appliedBotDefault", Some("new".into()))]).await.unwrap();
        let reloaded = s.store();
        assert_eq!(reloaded.record("kept").await.unwrap().text("appliedBotDefault"), Some("original"));
        assert_eq!(reloaded.record("new").await.unwrap().0, Map::new());
        assert_eq!(reloaded.trust_decision("/synthetic/new").await.unwrap(), None);
        assert_eq!(reloaded.scoped_models().await.unwrap(), ["provider/model"]);

        // A directory in its place fails, and stays.
        std::fs::remove_file(s.state_file()).unwrap();
        std::fs::create_dir(s.state_file()).unwrap();
        let store = s.store();
        assert!(store.record("kept").await.is_err());
        assert!(Path::new(&s.state_file()).is_dir());
        std::fs::remove_dir(s.state_file()).unwrap();
        write(&s.state_file(), &before);
        assert_eq!(store.record("kept").await.unwrap().text("appliedBotDefault"), Some("original"));
    });
}

// Imported copies

#[test]
fn names_an_imported_copy_so_that_its_id_finds_it() {
    run(async {
        let s = Scratch::new();
        let store = s.store();
        store.ensure_dirs().await.unwrap();
        for (source, id, target) in [
            ("backup.jsonl", "abc-1", "backup_abc-1.jsonl"),
            ("notes.txt", "abc-2", "notes_abc-2.jsonl"),
            ("2026-01-02T03-04-05-000Z_abc-3.jsonl", "abc-3", "2026-01-02T03-04-05-000Z_abc-3.jsonl"),
            ("under_score.and.dots.jsonl", "abc-4", "under_score.and.dots_abc-4.jsonl"),
        ] {
            let from = s.root.path(source);
            write(&from, &format!("{}\n", header(id, &s.cwd)));
            let destination = store.import_destination(&from, id).await.unwrap();
            assert_eq!(destination, format!("{}/{target}", store.session_dir()));
            std::fs::copy(&from, &destination).unwrap();
            assert_eq!(path_of(&store, id, None).await, Some(destination));
        }
        // The name is taken by something else.
        let from = s.root.path("backup.jsonl");
        write(&format!("{}/backup_abc-1.jsonl", store.session_dir()), &format!("{}\n", header("someone-else", &s.cwd)));
        let second = store.import_destination(&from, "abc-1").await.unwrap();
        assert_eq!(second, format!("{}/backup-1_abc-1.jsonl", store.session_dir()));
        std::fs::copy(&from, &second).unwrap();
        assert_eq!(path_of(&store, "abc-1", None).await, Some(second));

        let long = store.import_destination(&s.root.path(&format!("{}.jsonl", "长".repeat(120))), &"a".repeat(128)).await.unwrap();
        let file = long.rsplit('/').next().unwrap();
        assert!(file.len() <= 255 && file.ends_with(&format!("_{}.jsonl", "a".repeat(128))));
        contains(&refused(store.import_destination(&from, "../escape").await).message().to_lowercase(), "session id");
    });
}

#[test]
fn finds_copies_from_before_they_were_named_by_id() {
    run(async {
        let s = Scratch::new();
        let store = s.store();
        store.ensure_dirs().await.unwrap();
        let place = |file: &str, id: &str, seconds: u64| {
            let file = format!("{}/{file}", store.session_dir());
            write(&file, &format!("{}\n{}\n", header(id, &s.cwd), name(Some("Old import"))));
            touch(&file, seconds);
            file
        };
        let own = "2026-01-02T03-04-05-000Z_5f0c3a52-8b0e-4c59-9f43-0d6f1a2b3c4d";
        let first = place("backup.jsonl", "legacy-1", 2_000);
        place("notes.txt", "legacy-2", 2_000);
        place(&format!("{own}-1.jsonl"), "legacy-3", 2_000);
        // A file Pi named itself carries its id in the name: it is never opened to look for another id,
        // so a Bot with thousands of ordinary sessions pays nothing for this.
        place(&format!("{own}.jsonl"), "renamed-by-hand", 2_000);
        assert_eq!(store.find("legacy-1", None).await.unwrap().unwrap().name.as_deref(), Some("Old import"));
        assert!(path_of(&store, "legacy-3", None).await.is_some());
        for id in ["legacy-2", "legacy-9", "renamed-by-hand", "5f0c3a52-8b0e-4c59-9f43-0d6f1a2b3c4d"] {
            assert_eq!(path_of(&store, id, None).await, None, "{id}");
        }
        // The copy written last wins, and a copy under the current naming wins over leftovers.
        let second = place("backup-1.jsonl", "legacy-1", 1_900);
        assert_eq!(path_of(&store, "legacy-1", None).await, Some(first));
        touch(&second, 2_100);
        assert_eq!(path_of(&store, "legacy-1", None).await, Some(second));
        let named = place("backup_legacy-1.jsonl", "legacy-1", 1_800);
        assert_eq!(path_of(&store, "legacy-1", None).await, Some(named));
    });
}

#[test]
fn looks_at_a_bounded_number_of_such_copies_except_those_it_has_listed() {
    run(async {
        let s = Scratch::new();
        let store = s.store();
        store.ensure_dirs().await.unwrap();
        let dir = store.session_dir().to_owned();
        for index in 0..260 {
            write(&format!("{dir}/copy-{index:03}.jsonl"), &format!("{}\n", header(&format!("bulk-{index}"), &s.cwd)));
        }
        assert!(path_of(&store, "bulk-0", None).await.is_some() && path_of(&store, "bulk-199", None).await.is_some());
        assert_eq!(path_of(&store, "bulk-259", None).await, None);

        let old = format!("{dir}/zz-last.jsonl");
        write(&old, &format!("{}\n{}\n", header("legacy-last", &s.cwd), name(Some("Last copy"))));
        touch(&old, 2_100_000_000);
        assert_eq!(ids(&store.list(&s.cwd, Some(1)).await), ["legacy-last"]);
        // After a restart, and after the owner renamed it.
        let restarted = s.store();
        let found = restarted.find("legacy-last", Some(&s.cwd)).await.unwrap().unwrap();
        assert_eq!((&found.path, found.name.as_deref()), (&old, Some("Last copy")));
        let renamed = format!("{dir}/zz-moved.jsonl");
        std::fs::rename(&old, &renamed).unwrap();
        write(&old, &format!("{}\n", header("replaced-with-another-session", &s.cwd)));
        assert_eq!(path_of(&restarted, "legacy-last", Some(&s.cwd)).await, Some(renamed.clone()));
        write(&renamed, &format!("{}\n", header("legacy-last", &format!("{}/other-workspace", s.cwd))));
        assert_eq!(path_of(&restarted, "legacy-last", Some(&s.cwd)).await, None);
    });
}

// Files that need the owner's trust

#[test]
fn knows_the_project_files_pi_asks_about() {
    run(async {
        let s = Scratch::new();
        s.root.dir("workspace/.pi/notes");
        s.root.dir("workspace/.agents/other");
        write(&format!("{}/AGENTS.md", s.cwd), "context files are not trust-gated");
        assert!(!has_pi_trust_gated_files(&s.cwd).await && !has_pi_trust_gated_files("/synthetic/missing").await);
        for relative in PI_TRUST_GATED_PATHS {
            let s = Scratch::new();
            let target = format!("{}/{relative}", s.cwd);
            if relative.ends_with(".json") || relative.ends_with(".md") {
                write(&target, "{}")
            } else {
                std::fs::create_dir_all(target).unwrap()
            }
            assert!(has_pi_trust_gated_files(&s.cwd).await, "{relative}");
        }
        let mut paths = PI_TRUST_GATED_PATHS;
        paths.sort_unstable();
        let expected = [
            ".agents/skills",
            ".pi/APPEND_SYSTEM.md",
            ".pi/SYSTEM.md",
            ".pi/extensions",
            ".pi/mcp.json",
            ".pi/prompts",
            ".pi/settings.json",
            ".pi/skills",
            ".pi/themes",
        ];
        assert_eq!(paths, expected);
    });
}
