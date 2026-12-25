//! The private home one Bot runs its Harness in.
use std::rc::Rc;

use tb_config::deepseek_config_source::{DeepSeekConfigSource, deep_seek_desktop_source_error};
use tb_engine_kit::Platform;
use tb_js::json::stringify;
use tb_js::promise::LocalFuture;
use tb_js::string::trim_end;
use tb_js::{JsError, Res, Value, fs, hash, path, re};

use super::connectors::{SyncInput, sync_shared_mcp_connector_connections};
use super::search_mcp::{DeepSeekHarnessSearchMcp, DeepSeekHarnessSearchMcpOwner, detect_search_mcp_owner, render_search_mcp_patch};
use crate::deepseek_harness_profile::{PrepareDeepSeekHarnessPrivateProfileOptions, prepare_deep_seek_harness_private_profile};
use crate::deepseek_office_fonts::{
    DEEPSEEK_OFFICE_TOOL_TIMEOUT_MS, create_deep_seek_office_font_patch, deep_seek_office_tool_timeout, mac_office_font_directories,
};
use crate::disk::{self, Disk, Done, Fault, LinkKind, RealDisk};

pub type ReadOfficeConfig = Rc<dyn Fn(String) -> LocalFuture<'static, Res<String>>>;

#[derive(Clone, Default)]
pub struct PrepareDeepSeekHarnessHomeOptions {
    pub shared_home: String,
    pub source: Option<DeepSeekConfigSource>,
    pub state_dir: String,
    pub instructions_path: Option<String>,
    pub search_mcp: Option<DeepSeekHarnessSearchMcp>,
    pub on_diagnostic: Option<Rc<dyn Fn(&str)>>,
    pub app_plugin_path: Option<String>,
    pub read_office_config: Option<ReadOfficeConfig>,
}

#[derive(Clone, Debug)]
pub struct PreparedDeepSeekHarnessHome {
    pub office_tool_timeout_ms: Option<u64>,
    pub home: String,
    pub patch_path: String,
    pub search_mcp_owner: DeepSeekHarnessSearchMcpOwner,
}

// `dsh web` supplies the loopback RPC transport, not the user's chat client.
// Its default system prompt otherwise claims every bridged chat uses the Web
// GUI, overriding even fresh App instructions. Keep this in the private home;
// the user's standalone DSH GUI and the actual channel's policy stay intact.
// Cordis replaces the whole config, so retain URL readiness output explicitly.
// Both current profiles configure trustedHosts on the separate connection row.
// Leave that row intact, including any request limits the owner configured.
const HEADLESS_SURFACE_PATCH: &str = "- id: web-runtime
  config:
    openBrowser: false
    printUrl: true
    surfaceContext: false
";

const PERMISSION_PATCH: &str = "# TaroCub keeps full-auto sandboxed while bypass remains explicitly unconfined.
- id: permission
  config:
    presets:
      read-only:
        sandbox: read-only
        approval: ask
      workspace-write:
        sandbox: workspace-write
        approval: ask
      full-auto:
        sandbox: workspace-write
        approval: never
      danger-full-access:
        sandbox: danger-full-access
        approval: never
";

const CREDENTIALS: &str = ".credentials.yaml";

pub async fn prepare_deep_seek_harness_home(options: PrepareDeepSeekHarnessHomeOptions) -> Res<PreparedDeepSeekHarnessHome> {
    prepare_on(Platform::current(), options).await
}

/// File work that runs as a whole on a blocking thread. What it has to say is
/// said when it is over, whether it succeeded or not.
async fn blocking<T: Send + 'static>(options: &PrepareDeepSeekHarnessHomeOptions, work: impl FnOnce(&mut Vec<String>) -> Done<T> + Send + 'static) -> Res<T> {
    let worked = tb_js::blocking(move || {
        let mut messages = Vec::new();
        let result = work(&mut messages);
        (result, messages)
    });
    let (result, messages) = worked.await?;
    if let Some(on_diagnostic) = &options.on_diagnostic {
        messages.iter().for_each(|message| on_diagnostic(message));
    }
    result.map_err(JsError::from)
}

pub(super) async fn prepare_on(platform: Platform, options: PrepareDeepSeekHarnessHomeOptions) -> Res<PreparedDeepSeekHarnessHome> {
    let source = options.source.unwrap_or_default();
    let place = Place { platform, configured_home: options.shared_home.clone(), state_dir: options.state_dir.clone(), source };
    let homes = blocking(&options, move |messages| place.open(messages)).await?;
    // dsh saves model/effort choices into the profile patch; keep this Bot's
    // writes in a private copy that each start refreshes from the shared profile.
    prepare_deep_seek_harness_private_profile(PrepareDeepSeekHarnessPrivateProfileOptions {
        shared_home: homes.shared_home.clone(),
        source: Some(source),
        private_home: homes.home.clone(),
        on_diagnostic: options.on_diagnostic.clone(),
    })
    .await?;
    if source == DeepSeekConfigSource::Desktop {
        // A profile removed between source resolution and preparation cannot boot as Web.
        let manifest = fs::lstat(path::join(&[&homes.home, "profiles", "web", "package.json"])).await;
        if !manifest.is_ok_and(|manifest| manifest.is_file) {
            return Err(deep_seek_desktop_source_error());
        }
    }
    let Homes { home, search_mcp_owner, .. } = homes.clone();
    let patch_path = path::join(&[&home, "cordis.patch.yml"]);
    let furnishing = Furnishing {
        platform,
        configured_home: options.shared_home.clone(),
        source,
        homes,
        instructions_path: options.instructions_path.clone(),
        app_plugin_path: options.app_plugin_path.clone(),
        search_mcp: options.search_mcp.clone(),
        patch_path: patch_path.clone(),
    };
    let patch = blocking(&options, move |_| furnishing.furnish()).await?;

    let mut office_tool_timeout_ms = None;
    if platform == Platform::Darwin {
        office_tool_timeout_ms = Some(DEEPSEEK_OFFICE_TOOL_TIMEOUT_MS);
        if let Some(read_office_config) = options.read_office_config.clone() {
            let inspected = async {
                let composed = read_office_config(home.clone()).await?;
                office_tool_timeout_ms = deep_seek_office_tool_timeout(&composed)?;
                let office_patch = create_deep_seek_office_font_patch(&composed, &mac_office_font_directories().await?)?;
                if !office_patch.is_empty() {
                    let patch = format!("{patch}\n# Local Office font defaults; preserve composed profile settings.\n{office_patch}");
                    let patch_path = patch_path.clone();
                    blocking(&options, move |_| disk::write_private_file_atomically(&patch_path, patch.as_bytes())).await?;
                }
                Res::Ok(())
            };
            // Never expose the dump, parser snippets, profile paths or exec stderr.
            // An older/custom CLI without dump support must still start normally.
            if inspected.await.is_err()
                && let Some(on_diagnostic) = &options.on_diagnostic
            {
                on_diagnostic("DeepSeek Office font defaults could not be inspected; existing Office settings were retained.");
            }
        }
    }
    Ok(PreparedDeepSeekHarnessHome { home, patch_path, search_mcp_owner, office_tool_timeout_ms })
}

#[derive(Clone)]
struct Homes {
    /// The real path of the configured shared home.
    shared_home: String,
    state_dir: String,
    home: String,
    search_mcp_owner: DeepSeekHarnessSearchMcpOwner,
}

struct Place {
    platform: Platform,
    configured_home: String,
    state_dir: String,
    source: DeepSeekConfigSource,
}

impl Place {
    fn open(self, messages: &mut Vec<String>) -> Done<Homes> {
        let source = self.source;
        let shared_home = disk::realpath(&self.configured_home).map_err(|error| match error.is(&["ENOENT"]) {
            true => Fault::new(format!("DeepSeek Harness {} configuration is missing on this Host", source.as_str())),
            false => error,
        })?;
        let search_mcp_owner = detect_search_mcp_owner(&shared_home, source, messages);
        disk::mkdir_all(&self.state_dir, 0o700)?;
        let state_dir = disk::realpath(&self.state_dir)?;
        let web_home = path::join(&[&state_dir, "dsh-home"]);
        let mut homes = vec![web_home.clone()];
        if source == DeepSeekConfigSource::Desktop {
            homes.push(path::join(&[&state_dir, &format!("dsh-desktop-home-{}", &hash::sha256_hex(&shared_home)[..16])]));
        }
        for directory in &homes {
            if paths_overlap(self.platform, directory, &shared_home) {
                return Err(Fault::new("DeepSeek Harness private home must be separate from the shared DSH_HOME"));
            }
            ensure_real_private_directory(directory)?;
        }
        let home = homes.pop().unwrap_or_default();
        if source == DeepSeekConfigSource::Desktop {
            link_bot_data_directory(&web_home, &home, "sessions")?;
            link_bot_data_directory(&web_home, &home, "attachments")?;
        }
        Ok(Homes { shared_home, state_dir, home, search_mcp_owner })
    }
}

struct Furnishing {
    platform: Platform,
    configured_home: String,
    source: DeepSeekConfigSource,
    homes: Homes,
    instructions_path: Option<String>,
    app_plugin_path: Option<String>,
    search_mcp: Option<DeepSeekHarnessSearchMcp>,
    patch_path: String,
}

impl Furnishing {
    /// Everything besides the profile. Answers the home patch it wrote.
    fn furnish(self) -> Done<String> {
        let Homes { shared_home, state_dir, home, search_mcp_owner } = &self.homes;
        // Current dsh no longer writes settings.yaml: it imports a leftover one at
        // startup and renames it to settings.yaml.imported. A fresh install, or a
        // shared home the desktop dsh has migrated, has none.
        for name in ["settings.yaml", ".env"] {
            copy_optional_file(&path::join(&[shared_home, name]), &path::join(&[home, name]))?;
        }
        let credentials = path::join(&[home, CREDENTIALS]);
        if self.source == DeepSeekConfigSource::Web {
            // POSIX follows changes to the configured shared path. Windows refreshes its copy at startup.
            link_required_file(self.platform, &path::resolve(&[&self.configured_home, CREDENTIALS]), &credentials)?;
        } else {
            copy_optional_file(&path::join(&[shared_home, CREDENTIALS]), &credentials)?;
        }
        // Carry only MCP connector definitions (never other storages/ caches) one-way
        // into the Bot's private home, preserving Bot-created connections across
        // restarts and web/desktop source switches. Failures stay silent so connector
        // secrets or headers can never leak into logs or diagnostics.
        let _ = sync_shared_mcp_connector_connections(&SyncInput { shared_home, home, state_dir });

        let agents_path = path::join(&[home, "AGENTS.md"]);
        match self.instructions_path.as_deref().filter(|path| !path.is_empty()) {
            Some(instructions) => link_required_file(self.platform, &path::resolve(&[instructions]), &agents_path)?,
            None => remove_if_exists(&agents_path)?,
        }

        let shared_patch = read_optional_file(&path::join(&[shared_home, "cordis.patch.yml"]))?.unwrap_or_default();
        let prefix = if is_empty_patch_document(&shared_patch) { "" } else { trim_end(&shared_patch) };
        let mut patch = String::new();
        if !prefix.is_empty() {
            patch = format!("{prefix}\n");
        }
        patch += PERMISSION_PATCH;
        patch += "\n";
        patch += HEADLESS_SURFACE_PATCH;
        if let Some(plugin) = self.app_plugin_path.as_deref().filter(|path| !path.is_empty()) {
            let name = stringify(&Value::from(plugin_reference(plugin)));
            patch += &format!("\n- insert:\n    - id: tarocub-native-app-tools\n      name: {name}\n");
        }
        if let Some(search_mcp) = self.search_mcp.as_ref().filter(|_| *search_mcp_owner == DeepSeekHarnessSearchMcpOwner::Bridge) {
            patch += "\n";
            patch += &render_search_mcp_patch(search_mcp);
        }
        disk::write_private_file_atomically(&self.patch_path, patch.as_bytes())?;
        Ok(patch)
    }
}

/// A Windows path is not a module name; its file URL is.
fn plugin_reference(plugin: &str) -> String {
    #[cfg(windows)]
    if let Ok(url) = url::Url::from_file_path(plugin) {
        return url.into();
    }
    plugin.to_owned()
}

fn paths_overlap(platform: Platform, first: &str, second: &str) -> bool {
    let plain = |path: &str| if platform.is_windows() { path.to_lowercase() } else { path.to_owned() };
    let (first, second) = (plain(first), plain(second));
    let within = |base: &str, candidate: &str| {
        candidate.strip_prefix(base).is_some_and(|rest| rest.is_empty() || base.ends_with(path::SEP) || rest.starts_with(path::SEP))
    };
    within(&first, &second) || within(&second, &first)
}

pub(super) fn ensure_real_private_directory(directory: &str) -> Done {
    disk::mkdir_all(directory, 0o700)?;
    if !disk::lstat(directory)?.is_dir {
        return Err(Fault::new("DeepSeek Harness private directory is invalid"));
    }
    let _ = disk::chmod(directory, 0o700);
    Ok(())
}

fn link_bot_data_directory(web_home: &str, desktop_home: &str, name: &str) -> Done {
    // Keep the established Bot session store, including attachments and writer locks.
    // Everything else in the Desktop runtime home is local to that source.
    let (data, target) = (path::join(&[web_home, name]), path::join(&[desktop_home, name]));
    ensure_real_private_directory(&data)?;
    let kind = if cfg!(windows) { LinkKind::Junction } else { LinkKind::Dir };
    let Err(error) = RealDisk.symlink(&data, &target, kind) else { return Ok(()) };
    if !error.is(&["EEXIST"]) || !disk::lstat(&target)?.is_link || disk::realpath(&target)? != disk::realpath(&data)? {
        return Err(error);
    }
    Ok(())
}

fn is_empty_patch_document(contents: &str) -> bool {
    let lines = contents.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line));
    let meaningful: Vec<&str> = lines.filter(|line| !re!(r"^\s*(?:#.*)?$").test(line)).collect();
    matches!(meaningful[..], [only] if re!(r"^\s*\[\]\s*(?:#.*)?$").test(only))
}

fn copy_required_file(source: &str, target: &str) -> Done {
    let contents = read_optional_file(source)?.ok_or_else(|| Fault::new(format!("DeepSeek Harness shared file is missing: {source}")))?;
    // Remove the private target first so an old link is never written through
    // to the shared original.
    remove_if_exists(target)?;
    disk::write_private_file_atomically(target, contents.as_bytes())
}

/// Mirror an optional shared file into the private home; when the shared file
/// is absent, drop any stale private copy so each generation starts from it.
fn copy_optional_file(source: &str, target: &str) -> Done {
    let contents = read_optional_file(source)?;
    remove_if_exists(target)?;
    contents.map_or(Ok(()), |contents| disk::write_private_file_atomically(target, contents.as_bytes()))
}

fn link_required_file(platform: Platform, source: &str, target: &str) -> Done {
    if let Err(error) = disk::lstat(source) {
        return Err(if error.is(&["ENOENT"]) { Fault::new(format!("DeepSeek Harness shared file is missing: {source}")) } else { error });
    }
    if platform.is_windows() {
        // File symlinks require elevation/Developer Mode on Windows. Refresh the
        // private startup copy on every generation (including edited persona and
        // freshly logged-in credentials), without modifying the user's originals.
        return copy_required_file(source, target);
    }
    if disk::lstat(target).is_ok_and(|info| info.is_link)
        && disk::readlink(target).is_ok_and(|linked| path::resolve(&[&path::dirname(target), &linked]) == source)
    {
        return Ok(());
    }
    remove_if_exists(target)?;
    RealDisk.symlink(source, target, LinkKind::File)
}

pub(super) fn remove_if_exists(target: &str) -> Done {
    let removed = disk::lstat(target).and_then(|info| if info.is_dir { disk::remove_tree(target) } else { RealDisk.unlink(target) });
    match removed {
        Err(error) if !error.is(&["ENOENT"]) => Err(error),
        _ => Ok(()),
    }
}

fn read_optional_file(file: &str) -> Done<Option<String>> {
    match disk::read(file) {
        Ok(contents) => Ok(Some(String::from_utf8_lossy(&contents).into_owned())),
        Err(error) if error.is(&["ENOENT"]) => Ok(None),
        Err(error) => Err(error),
    }
}
