//! `src/codex/deepseek-harness-profile.ts`
//!
//! The whole mirror runs on one blocking thread (`mirror`), with a few helpers
//! for the files, instead of one thread hop per file call.
mod manifest;
mod mirror;
#[cfg(test)]
mod tests;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use mirror::{Reports, Stop};
use tb_config::deepseek_config_source::{DeepSeekConfigSource, deep_seek_desktop_source_error};
use tb_js::{JsError, Promise, Res, blocking, path};

use crate::disk::{Disk, Fault, RealDisk};

/// The private RPC transport profile. Native Desktop reserves its own profile name.
pub const DEEPSEEK_HARNESS_PROFILE: &str = "web";

#[derive(Clone)]
pub struct PrepareDeepSeekHarnessPrivateProfileOptions {
    pub shared_home: String,
    pub source: Option<DeepSeekConfigSource>,
    pub private_home: String,
    pub on_diagnostic: Option<Rc<dyn Fn(&str)>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreparedDeepSeekHarnessPrivateProfile {
    pub profile_dir: String,
    pub patch_path: String,
}

/// Give one Bot a private copy of the shared DSH profile.
///
/// dsh saves every model and reasoning choice (`session/selectModel` stores the
/// default for new sessions in the background) and every settings edit into
/// `$DSH_HOME/profiles/<profile>/cordis.patch.yml`. A linked `profiles`
/// directory let one Bot rewrite the default of every other Bot and of the
/// user's own `dsh web`, even when the value equalled a home-patch pin.
///
/// The private profile is a real copy, refreshed one-way from the shared one on
/// every Host start: files are copied and directories recreated, so every
/// plugin module really lies below the Bot's active profile. dsh routes a
/// module by its real path. A plugin reached through a link into the shared
/// home is outside the active profile and only receives the runtime packages it
/// declares as peers; a copied one resolves exactly as it does for the user's
/// own dsh, declared or not. A link inside the shared profile is recreated
/// inside the private one, and a link that leaves it (a plugin the user linked
/// from a development directory) stays a link, as it is for the user's dsh.
///
/// dsh-owned boot, lock and temp files stay private. Nothing under the shared
/// home is written. The manifest records what this function created; later
/// starts remove only those entries and bare links, never recursively, and keep
/// anything else they find. Every path is reached through real private
/// directories checked one by one: where a link has taken the place of one,
/// only that link is removed and nothing beyond it is read, written or
/// deleted. A file is replaced by renaming a complete copy over it. An old
/// `profiles` link or junction is migrated by removing only the link itself.
pub async fn prepare_deep_seek_harness_private_profile(options: PrepareDeepSeekHarnessPrivateProfileOptions) -> Res<PreparedDeepSeekHarnessPrivateProfile> {
    prepare_with(Arc::new(RealDisk), options).await
}

async fn prepare_with(disk: Arc<dyn Disk + Send>, options: PrepareDeepSeekHarnessPrivateProfileOptions) -> Res<PreparedDeepSeekHarnessPrivateProfile> {
    let key = path::resolve(&[&options.private_home]);
    let private_home = key.clone();
    let shared_home = path::resolve(&[&options.shared_home]);
    in_turn(key, async move {
        let source = options.source;
        let worked = blocking(move || {
            let reports = Reports::default();
            let result = mirror::mirror_shared_profile(&*disk, &shared_home, source, &private_home, &reports);
            (result, reports.into_messages())
        });
        let (result, messages) = worked.await?;
        if let Some(on_diagnostic) = &options.on_diagnostic {
            messages.iter().for_each(|message| on_diagnostic(message));
        }
        result.map_err(|stop| match stop {
            Stop::DesktopSource => deep_seek_desktop_source_error(),
            Stop::Fault(fault) => fault.into(),
        })
    })
    .await
}

/// Refresh only the root files of a private profile that a complete
/// preparation already mirrored, comparing contents as that preparation does.
/// A catalog read whose shared packages are known to be unchanged uses this
/// instead of walking every package file again. Runs in the same per-home
/// queue as a full preparation.
pub async fn sync_deep_seek_harness_profile_root_files(shared_home: &str, private_home: &str, source: Option<DeepSeekConfigSource>) -> Res {
    let key = path::resolve(&[private_home]);
    let private_home = key.clone();
    let shared_home = path::resolve(&[shared_home]);
    in_turn(key, async move {
        let work = move || mirror::sync_root_files(&RealDisk, &shared_home, source, &private_home);
        let done: Result<_, Fault> = blocking(work).await?;
        done.map_err(JsError::from)
    })
    .await
    .map(|_| ())
}

thread_local! {
    /// Preparations in progress, by private home.
    static PREPARING: RefCell<HashMap<String, Promise<PreparedDeepSeekHarnessPrivateProfile>>> = RefCell::default();
}

/// A Host that is closed and reconnected at once can start a second
/// preparation while the first still runs; they take turns.
async fn in_turn(key: String, work: impl Future<Output = Res<PreparedDeepSeekHarnessPrivateProfile>> + 'static) -> Res<PreparedDeepSeekHarnessPrivateProfile> {
    let earlier = PREPARING.with(|all| all.borrow().get(&key).cloned());
    let current = Promise::start(async move {
        if let Some(earlier) = earlier {
            let _ = earlier.await;
        }
        work.await
    });
    PREPARING.with(|all| all.borrow_mut().insert(key.clone(), current.clone()));
    let result = current.clone().await;
    PREPARING.with(|all| {
        let mut all = all.borrow_mut();
        if all.get(&key).is_some_and(|latest| latest.same(&current)) {
            all.remove(&key);
        }
    });
    result
}
