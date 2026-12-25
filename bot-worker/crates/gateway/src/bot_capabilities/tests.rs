//! From `tests/bot-capabilities.test.ts` (the part about a Bot); every engine
//! and most file shapes by the results of the original (`vectors/rtparts.ts`).
//! Needs nothing of this crate, so it can move with the folder.
use tb_js::json::{self, ValueExt};

use super::*;

/// The files of one host with one Bot, removed when dropped.
struct Fixture(String);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    fn empty() -> Self {
        let folder = std::fs::canonicalize(std::env::temp_dir()).map(path::plain).unwrap().join(format!("bot-capabilities-{}", tb_js::hash::uuid()));
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder.to_string_lossy().into_owned())
    }
    fn new(engine: &str) -> Self {
        let fixture = Self::empty();
        fixture.save("bot/config.json", &json::stringify(&obj! { "engine": engine }));
        fixture
    }
    fn at(&self, name: &str) -> String {
        path::join(&[&self.0, name])
    }
    fn save(&self, name: &str, text: &str) {
        let file = self.at(name);
        std::fs::create_dir_all(std::path::Path::new(&file).parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    fn json(&self, name: &str, value: Value) {
        self.save(name, &json::stringify(&value));
    }
    #[cfg(unix)]
    fn link(&self, name: &str, target: &str) {
        let link = self.at(name);
        std::fs::create_dir_all(std::path::Path::new(&link).parent().unwrap()).unwrap();
        let _ = std::os::unix::fs::symlink(self.at(target), link);
    }

    fn read(&self) -> Value {
        self.read_with(&[], false)
    }
    fn read_with(&self, more: &[(&str, &str)], offline: bool) -> Value {
        let mut env = Env::default();
        env.set("HOME", self.at("home"));
        for (name, value) in more {
            env.set(*name, *value);
        }
        // `loadGatewayEnvironment`: the file of the Bot wins over that of the host.
        let files = [self.at("home/.tarobot/integrations.env"), self.at("bot/bot.env")];
        let load = |mut env: Env| async move {
            for file in files {
                for (name, value) in std::fs::read_to_string(file).unwrap_or_default().lines().filter_map(|line| line.split_once('=')) {
                    env.set(name, value);
                }
            }
            Ok(env)
        };
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(read_with(&self.at("bot"), CapabilityOptions { env, offline }, load, |_| true)).unwrap()
    }
}

fn skill(name: &str) -> String {
    format!("---\nname: {name}\ndescription: |\n  A useful workflow\n  token=fixture-secret\n---\nPRIVATE BODY NEVER RETURNED\n")
}
fn entries(page: &Value) -> &[Value] {
    page.arr_prop("entries").unwrap()
}
fn names(page: &Value) -> Vec<&str> {
    entries(page).iter().map(|entry| entry.str_prop("name").unwrap()).collect()
}
fn entry<'a>(page: &'a Value, name: &str) -> &'a Value {
    entries(page).iter().find(|entry| entry["name"] == name).unwrap_or_else(|| panic!("no {name}"))
}
fn warned(page: &Value, warning: &str) -> bool {
    page.arr_prop("warnings").unwrap().iter().any(|known| known == warning)
}
fn command() -> Value {
    obj! { "command": "node" }
}

#[test]
fn shows_what_the_original_shows() {
    let file = std::env::var("RTPARTS_CAPABILITIES_JSON")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../vectors/rtparts-capabilities.json").to_owned());
    let recorded = json::parse(&std::fs::read_to_string(file).unwrap()).unwrap();
    let cases = recorded.arr_prop("capabilities").unwrap();
    let mut wrong = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let fixture = Fixture::empty();
        for folder in case.arr_prop("dirs").into_iter().flatten() {
            std::fs::create_dir_all(fixture.at(folder.as_str().unwrap())).unwrap();
        }
        let placed = |text: &Value| text.as_str().unwrap().replace("<ROOT>", &fixture.0);
        for (name, text) in case.obj_prop("files").into_iter().flatten() {
            fixture.save(name, &placed(text));
        }
        #[cfg(unix)]
        for (name, target) in case.obj_prop("links").into_iter().flatten() {
            fixture.link(name, target.as_str().unwrap());
        }
        if cfg!(windows) && case.obj_prop("links").is_some_and(|links| !links.is_empty()) {
            continue;
        }
        let env: Vec<(&str, String)> = case.obj_prop("env").unwrap().iter().map(|(name, value)| (name.as_str(), placed(value))).collect();
        let env: Vec<(&str, &str)> = env.iter().map(|(name, value)| (*name, value.as_str())).collect();
        let mut page = fixture.read_with(&env, case["offline"] == true);
        page["generatedAt"] = "<now>".into();
        for entry in page["entries"].as_array_mut().unwrap().iter_mut().filter(|entry| entry["kind"] == "skill") {
            entry["id"] = "<skill>".into();
        }
        let (port, original) = (json::stringify(&page).replace(&fixture.0, "<ROOT>"), json::stringify(&case["page"]));
        if port != original {
            wrong.push(format!("case {index}\n  port     {port}\n  original {original}"));
        }
    }
    assert!(!cases.is_empty());
    assert!(wrong.is_empty(), "{} of {} differ\n{}", wrong.len(), cases.len(), wrong[..wrong.len().min(5)].join("\n"));
}

#[test]
#[cfg(unix)]
fn reads_toml_with_quoted_names_disables_skills_and_shows_a_linked_skill_once() {
    let f = Fixture::new("codex");
    let config = format!(
        "[[skills.config]]\npath = {}\nenabled = false\n[mcp_servers.\"server.with.dot\"]\ncommand = \"sh\"\nargs = [\"secret-argument\"]\nenabled = false\n[mcp_servers.remote]\nurl = \"https://user:password@example.test/secret?token=secret-query\"\nhttp_headers = {{ Authorization = \"Bearer fixture-secret\" }}",
        json::stringify(&f.at("home/.codex/skills/first/SKILL.md"))
    );
    f.save("home/.codex/config.toml", &config);
    f.save("home/.codex/skills/first/SKILL.md", &skill("analysis"));
    f.link("bot/workspace/.agents/skills", "home/.codex/skills");
    let page = f.read();
    assert_eq!(entries(&page).len(), 3);
    assert_eq!((&entry(&page, "analysis")["kind"], &entry(&page, "analysis")["status"]), (&"skill".into(), &"disabled".into()));
    let server = entry(&page, "server.with.dot");
    assert_eq!((&server["status"], &server["transport"]), (&"disabled".into(), &"stdio".into()));
    let text = json::stringify(&page);
    for secret in ["fixture-secret", "secret-argument", "secret-query", "password", "PRIVATE BODY"] {
        assert!(!text.contains(secret), "{secret}");
    }
    assert_eq!(std::fs::read_to_string(f.at("home/.codex/config.toml")).unwrap(), config);
    assert_eq!((&page["runtime"], &page["coverage"]), (&"unverified".into(), &"partial".into()));
}

#[test]
fn keeps_the_claude_sources_of_a_workspace_and_leaves_out_other_projects() {
    let f = Fixture::new("claude");
    let mut projects = Map::new();
    projects.insert(f.at("bot/workspace"), obj! { "mcpServers": obj! { "local": obj! { "type": "http", "url": "private" } } });
    projects.insert("/other-bot".to_owned(), obj! { "mcpServers": obj! { "forbidden": command() } });
    f.json(
        "home/.claude.json",
        obj! { "mcpServers": obj! { "shared": obj! { "command": "node", "env": obj! { "TOKEN": "fixture-secret" } } }, "projects": projects },
    );
    f.json("bot/workspace/.mcp.json", obj! { "mcpServers": obj! { "project": command() } });
    f.json("home/.claude/settings.json", obj! { "enabledPlugins": obj! { "sample@local": false }, "disabledMcpjsonServers": ["project"] });
    f.json("home/.claude/plugins/installed_plugins.json", obj! { "plugins": obj! { "sample@local": [obj! { "installPath": f.at("plugin") }] } });
    f.save("plugin/skills/report/SKILL.md", &skill("report"));
    f.json("plugin/.mcp.json", obj! { "pluginTool": command() });
    let page = f.read();
    assert_eq!(names(&page), ["local", "pluginTool", "project", "report", "shared"]);
    let disabled: Vec<&str> = entries(&page).iter().filter(|entry| entry["status"] == "disabled").filter_map(|entry| entry.str_prop("name")).collect();
    assert_eq!(disabled, ["pluginTool", "project", "report"]);
    assert!(!json::stringify(&page).contains("fixture-secret"));
}

#[test]
fn reads_the_files_of_its_own_engine_only() {
    for (engine, file) in [("kimi", ".kimi-code/mcp.json"), ("antigravity", ".agents/mcp_config.json")] {
        let f = Fixture::new(engine);
        f.json(
            &format!("bot/workspace/{file}"),
            obj! { "mcpServers": obj! { "workspaceTool": obj! { "serverUrl": "https://private/secret", "disabled": true } } },
        );
        f.save("bot/workspace/.agents/skills/task/SKILL.md", &skill("task"));
        f.json("home/.claude.json", obj! { "mcpServers": obj! { "wrongEngine": command() } });
        let page = f.read();
        let tool = entry(&page, "workspaceTool");
        assert_eq!((&tool["status"], &tool["scope"], &entry(&page, "task")["kind"]), (&"disabled".into(), &"workspace".into(), &"skill".into()));
        assert!(!names(&page).contains(&"wrongEngine") && !names(&page).contains(&"cctb_search"), "{engine}");
    }
}

#[test]
fn runs_no_harness_patch_and_does_not_claim_a_complete_catalog() {
    let f = Fixture::new("deepseek");
    f.save("bot/dsh-home/cordis.patch.yml", "- insert: !!js throw new Error('must not run')");
    f.save("bot/workspace/.dsh/skills/local/SKILL.md", &skill("local"));
    let page = f.read();
    assert!(warned(&page, "deepseek_dynamic_config"));
    assert_eq!(names(&page), ["local"]);
}

#[test]
fn stays_within_the_bot_when_offline_and_survives_corrupt_and_huge_files() {
    let f = Fixture::new("codex");
    f.save("home/.codex/config.toml", "[mcp_servers.private]\ncommand=\"node\"");
    f.save("bot/workspace/.agents/skills/local/SKILL.md", &skill("local"));
    let offline = f.read_with(&[], true);
    assert_eq!(names(&offline), ["local"]);
    assert!(warned(&offline, "offline_workspace_only"));
    f.save("bot/workspace/.codex/config.toml", &"x".repeat(2 * 1024 * 1024 + 1));
    let page = f.read();
    let source = page.arr_prop("sources").unwrap().iter().find(|source| source["source"] == "workspace/.codex/config.toml").unwrap();
    assert_eq!(source["status"], "unreadable");
    f.save("bot/config.json", "{bad");
    let broken = f.read();
    assert!(broken["engine"].is_null() && warned(&broken, "config_unreadable"));
    assert_eq!(std::fs::read_to_string(f.at("bot/config.json")).unwrap(), "{bad");
}

#[test]
fn infers_no_engine_from_settings_that_are_no_object() {
    for config in ["null", "[]", "true", "42", "\"codex\""] {
        let f = Fixture::new("codex");
        f.save("home/.codex/config.toml", "[mcp_servers.unrelated]\ncommand=\"node\"");
        f.save("bot/config.json", config);
        let page = f.read();
        assert!(page["engine"].is_null() && page["workspace"].is_null() && entries(&page).is_empty(), "{config}");
        assert!(warned(&page, "config_unreadable") && page["sources"][0]["status"] == "unreadable", "{config}");
    }
}

#[test]
#[cfg(unix)]
fn finds_the_claude_project_behind_a_link_and_shows_a_shared_plugin_once() {
    let f = Fixture::new("claude");
    std::fs::create_dir_all(f.at("physical")).unwrap();
    f.link("linked", "physical");
    f.json("bot/config.json", obj! { "engine": "claude", "workspacePath": f.at("linked") });
    let mut projects = Map::new();
    projects.insert(f.at("physical"), obj! { "disabledMcpServers": ["shared"], "mcpServers": obj! { "local": command() } });
    f.json("home/.claude.json", obj! { "mcpServers": obj! { "shared": command() }, "projects": projects });
    let installed =
        [obj! { "installPath": f.at("plugin"), "scope": "user" }, obj! { "installPath": f.at("plugin"), "scope": "project", "projectPath": f.at("physical") }];
    f.json("home/.claude/plugins/installed_plugins.json", obj! { "plugins": obj! { "fixture@local": installed } });
    f.json("plugin/.mcp.json", obj! { "mcpServers": obj! { "pluginServer": command() } });
    let page = f.read();
    assert_eq!(names(&page).iter().filter(|name| **name == "pluginServer").count(), 1);
    assert_eq!(entry(&page, "shared")["status"], "disabled");
    assert!(names(&page).contains(&"local"));
}

#[test]
fn reads_large_claude_metadata_and_names_private_harness_skills() {
    let f = Fixture::new("claude");
    f.json("home/.claude.json", obj! { "unrelated": "x".repeat(3 * 1024 * 1024), "mcpServers": obj! { "tool": command() } });
    let page = f.read();
    assert_eq!(names(&page), ["tool"]);
    assert!(json::stringify(&page).len() < 8000);
    f.save("bot/config.json", "{\"engine\":\"deepseek\"}");
    f.save("bot/dsh-home/skills/private/SKILL.md", &skill("private"));
    let page = f.read_with(&[], true);
    assert_eq!((&entries(&page)[0]["name"], &entries(&page)[0]["scope"]), (&"private".into(), &"bot".into()));
}

#[test]
fn shows_managed_search_only_with_configured_private_credentials() {
    for (engine, name) in
        [("kimi", "cctb_search"), ("deepseek", "cctb_search"), ("claude", "tarobot_search"), ("codex", "tarobot_search"), ("pi", "tarobot_search")]
    {
        let f = Fixture::new(engine);
        f.save("home/.tarobot/integrations.env", "BRAVE_API_KEY=PRIVATE_SEARCH_FIXTURE\n");
        let page = f.read();
        assert_eq!(entry(&page, name)["status"], "configured", "{engine}");
        assert!(!json::stringify(&page).contains("PRIVATE_SEARCH_FIXTURE"));
        f.save("bot/bot.env", "BRAVE_API_KEY=\n");
        assert!(!names(&f.read_with(&[], true)).contains(&name) && !names(&f.read()).contains(&name), "{engine}");
    }
}

#[test]
fn shows_no_managed_search_next_to_a_native_registration() {
    for engine in ["claude", "codex"] {
        let f = Fixture::new(engine);
        f.save("bot/bot.env", "BRAVE_API_KEY=PRIVATE_CATALOG_FIXTURE\n");
        for disabled in [false, true] {
            if engine == "claude" {
                f.json("bot/workspace/.mcp.json", obj! { "mcpServers": obj! { "web_search": obj! { "command": "search-cli", "disabled": disabled } } });
            } else {
                f.save("bot/workspace/.codex/config.toml", &format!("[mcp_servers.web_search]\ncommand = \"search-cli\"\nenabled = {}\n", !disabled));
            }
            let page = f.read();
            assert!(names(&page).contains(&"web_search") && !names(&page).contains(&"tarobot_search"), "{engine} {disabled}");
            assert!(!json::stringify(&page).contains("PRIVATE_CATALOG_FIXTURE"));
        }
    }
}

#[test]
#[cfg(unix)]
fn reads_root_and_nested_pi_skills_of_the_native_agent_folder() {
    for (chosen, agent) in [("~/custom-pi", "home/custom-pi"), (".native-pi", "bot/workspace/.native-pi")] {
        let f = Fixture::new("pi");
        for (file, name) in [
            ("direct.md", "direct"),
            ("group/nested/SKILL.md", "nested"),
            ("group/not-a-root-file.md", "ignored-file"),
            ("root/SKILL.md", "root"),
            ("root/child/SKILL.md", "hidden-by-root"),
            (".hidden/SKILL.md", "hidden-directory"),
            ("node_modules/package/SKILL.md", "dependency-skill"),
        ] {
            f.save(&format!("{agent}/skills/{file}"), &skill(name));
        }
        f.link(&format!("{agent}/skills/cycle"), &format!("{agent}/skills"));
        let page = f.read_with(&[("PI_CODING_AGENT_DIR", chosen)], false);
        let skills: Vec<&str> = entries(&page).iter().filter(|entry| entry["kind"] == "skill").filter_map(|entry| entry.str_prop("name")).collect();
        assert_eq!(skills, ["direct", "nested", "root"], "{chosen}");
        assert!(!json::stringify(&page).contains("PRIVATE BODY"));
        assert!(entries(&f.read_with(&[("PI_CODING_AGENT_DIR", chosen)], true)).is_empty(), "{chosen}");
    }
}

#[test]
fn shows_no_managed_pi_search_over_a_disabled_or_unreadable_registration() {
    let f = Fixture::new("pi");
    f.save("bot/bot.env", "BRAVE_API_KEY=PRIVATE_CATALOG_FIXTURE\n");
    f.json("home/custom-pi/mcp.json", obj! { "mcpServers": obj! { "web_search": obj! { "command": "search-cli", "enabled": false } } });
    let read = || f.read_with(&[("PI_CODING_AGENT_DIR", "~/custom-pi")], false);
    assert!(!names(&read()).contains(&"tarobot_search"));
    f.save("home/custom-pi/mcp.json", "{}");
    assert!(names(&read()).contains(&"tarobot_search"));
    f.save("bot/workspace/.pi/mcp.json", "{broken");
    assert!(!names(&read()).contains(&"tarobot_search"));
}

/// Written by the original with `localeCompare`.
#[test]
fn sorts_ascii_names_like_the_collation() {
    let mut names = ["z10", "beta_tool", "Alpha", "z.9", "beta-tool", "alpha", "beta tool", "a+b", "a", "1", "a$b"];
    names.sort_by(|a, b| tb_js::string::locale_compare(a, b));
    assert_eq!(names, ["1", "a", "a+b", "a$b", "alpha", "Alpha", "beta tool", "beta_tool", "beta-tool", "z.9", "z10"]);
}
