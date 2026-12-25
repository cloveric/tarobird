//! `src/state/crew-run-store.ts`
use std::collections::HashSet;

use tb_js::json::{Value, parse};
use tb_js::string::locale_compare;
use tb_js::{Res, bail, fs, path, time};
use tb_state::json_store::JsonStore;

pub use crate::crew_run_schema::{CrewRunRecord, crew_run_record_schema};

pub const CREW_RUN_TERMINAL_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
pub const CREW_RUN_MAX_TERMINAL_RECORDS: usize = 500;

pub fn resolve_crew_runs_dir(state_dir: &str) -> String {
    path::join(&[state_dir, "crew-runs"])
}

pub fn resolve_crew_run_path(state_dir: &str, run_id: &str) -> String {
    path::join(&[&resolve_crew_runs_dir(state_dir), &format!("{run_id}.json")])
}

fn parse_crew_run_record(value: Value) -> Res<CrewRunRecord> {
    match crew_run_record_schema().ok(&value) {
        Some(Value::Object(record)) => Ok(CrewRunRecord(record)),
        _ => bail!("invalid crew run state"),
    }
}

async fn read_crew_run_record(file: &str) -> Res<CrewRunRecord> {
    parse_crew_run_record(parse(&fs::read_text(file).await?)?)
}

#[derive(Clone)]
pub struct CrewRunStore {
    state_dir: String,
}

impl CrewRunStore {
    pub fn new(state_dir: &str) -> Self {
        Self { state_dir: state_dir.to_owned() }
    }

    async fn write(&self, run_id: &str, record: &CrewRunRecord) -> Res {
        JsonStore::new(resolve_crew_run_path(&self.state_dir, run_id), parse_crew_run_record).write(record).await
    }

    pub async fn create(&self, record: &CrewRunRecord) -> Res {
        self.write(record.run_id(), record).await
    }

    pub async fn load(&self, run_id: &str) -> Res<Option<CrewRunRecord>> {
        fs::optional(read_crew_run_record(&resolve_crew_run_path(&self.state_dir, run_id)).await)
    }

    /// Reads, changes and writes a run; `None` if there is no such run. An
    /// error from `mutate` (the original's callbacks throw when the turn is
    /// stopped) leaves the file as it was.
    pub async fn update(&self, run_id: &str, mutate: impl FnOnce(&mut CrewRunRecord) -> Res) -> Res<Option<CrewRunRecord>> {
        let Some(mut record) = self.load(run_id).await? else { return Ok(None) };
        mutate(&mut record)?;
        record.set("updatedAt", time::now_iso());
        self.write(run_id, &record).await?;
        if record.status() != "running" {
            self.prune_terminal_runs(time::now_ms()).await?;
        }
        Ok(Some(record))
    }

    pub async fn prune_terminal_runs(&self, now: i64) -> Res<usize> {
        let dir = resolve_crew_runs_dir(&self.state_dir);
        fs::mkdir_all(&dir, Some(0o700)).await?;
        let mut terminal: Vec<(String, String)> = Vec::new();
        for entry in fs::read_dir(&dir).await? {
            if !entry.is_file || !entry.name.ends_with(".json") {
                continue;
            }
            let file = path::join(&[&dir, &entry.name]);
            // Unreadable records stay for an operator to look at.
            if let Ok(record) = read_crew_run_record(&file).await
                && record.status() != "running"
            {
                terminal.push((file, record.updated_at().to_owned()));
            }
        }

        let cutoff = now - CREW_RUN_TERMINAL_RETENTION_MS;
        let mut recent: Vec<&(String, String)> = terminal.iter().filter(|(_, updated)| time::parse(updated).is_some_and(|updated| updated >= cutoff)).collect();
        recent.sort_by(|(_, a), (_, b)| locale_compare(b, a));
        let retained: HashSet<&str> = recent.iter().take(CREW_RUN_MAX_TERMINAL_RECORDS).map(|(file, _)| file.as_str()).collect();

        let stale: Vec<&str> = terminal.iter().map(|(file, _)| file.as_str()).filter(|file| !retained.contains(file)).collect();
        let mut result = Ok(stale.len());
        for file in stale {
            // Every file gets its turn; the first failure is the answer.
            if let Err(error) = fs::optional(fs::unlink(file).await)
                && result.is_ok()
            {
                result = Err(error);
            }
        }
        result
    }
}
