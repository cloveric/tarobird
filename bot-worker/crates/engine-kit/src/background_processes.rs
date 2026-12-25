//! `src/runtime/background-processes.ts`: the processes of this worker's own
//! process group.
//!
//! Engines, their tool shells, and anything a turn left running in the
//! background share the worker's process group, also after their engine died
//! and they belong to pid 1. That makes the group a safe boundary for listing
//! and killing work this Bot started without ever touching foreign processes.
use std::collections::{HashMap, HashSet};

use tb_js::string::{head16, len16, trim};
use tb_js::{Res, re};

use crate::child::{ExecOptions, exec};
use crate::process_tree::{KillOptions, kill_process_tree};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessRole {
    /// A direct child of the worker: a live engine.
    Engine,
    /// Reachable from the worker through live parents: an engine's tools.
    Child,
    /// In the group without a living ancestor there: its engine died. This is
    /// what `/bg killall` removes.
    Orphan,
}

impl ProcessRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Engine => "engine",
            Self::Child => "child",
            Self::Orphan => "orphan",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceGroupProcess {
    pub pid: u32,
    pub ppid: u32,
    pub rss_mb: u64,
    pub etime: String,
    pub command: String,
    pub role: ProcessRole,
}

/// The arguments of all processes on a busy computer can be large (27 MB were
/// seen). `command=` is kept because the arguments are what makes the leaked
/// work of a turn recognisable in the list.
pub const PS_MAX_BUFFER_BYTES: usize = 64 * 1024 * 1024;

/// `[[DD-]HH:]MM:SS` of `ps` in seconds, `None` for anything else so that a
/// caller does not compare a guess.
pub fn parse_etime_seconds(etime: &str) -> Option<u64> {
    let found = re!(r"^(?:(\d+)-)?(?:(\d+):)?(\d+):(\d+)$").exec(trim(etime))?;
    let part = |group: usize| found.get(group).map_or(Some(0), |digits| digits.parse::<u64>().ok());
    Some(((part(1)? * 24 + part(2)?) * 60 + part(3)?) * 60 + part(4)?)
}

struct Row<'a> {
    pid: u32,
    pgid: u32,
    ppid: u32,
    rss_kb: u64,
    etime: &'a str,
    command: &'a str,
}

fn parse_row(line: &str) -> Option<Row<'_>> {
    let mut rest = line;
    let mut field = || {
        let start = rest.trim_ascii_start();
        let end = start.find(|ch: char| ch.is_ascii_whitespace())?;
        rest = &start[end..];
        Some(&start[..end])
    };
    let (pid, pgid, ppid, rss, etime) = (field()?, field()?, field()?, field()?, field()?);
    // The original's pattern does not match a command with such a line break.
    if rest.contains(['\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    Some(Row { pid: pid.parse().ok()?, pgid: pgid.parse().ok()?, ppid: ppid.parse().ok()?, rss_kb: rss.parse().ok()?, etime, command: trim(rest) })
}

/// The listing itself is a child of the worker while it runs.
const PS_COMMAND: &str = "ps -eo pid=,pgid=,ppid=,rss=,etime=,command=";

/// The group of `service_pid` in the output of `PS_COMMAND`, largest first.
pub fn parse_instance_process_group(ps_output: &str, service_pid: u32) -> Vec<InstanceGroupProcess> {
    let rows: Vec<Row> = ps_output.split('\n').filter_map(parse_row).collect();
    let Some(service) = rows.iter().find(|row| row.pid == service_pid) else { return Vec::new() };
    let by_pid: HashMap<u32, &Row> = rows.iter().map(|row| (row.pid, row)).collect();

    // The wrappers that started the worker. In a development launch they share
    // its group; without this they would count as orphans, and `/bg killall`
    // would take down the worker's own parent.
    let mut ancestors = HashSet::new();
    let mut cursor = by_pid.get(&service.ppid);
    while let Some(row) = cursor.filter(|row| ancestors.len() <= 64 && !ancestors.contains(&row.pid)) {
        ancestors.insert(row.pid);
        cursor = by_pid.get(&row.ppid);
    }
    // What has lived longer than the worker is not work the worker started.
    let service_age = parse_etime_seconds(service.etime);
    let in_group = |row: &Row| row.pgid == service.pgid && row.pid != service_pid && row.command != PS_COMMAND;
    let reaches_service = |row: &Row| {
        let mut ppid = row.ppid;
        for _ in 0..=33 {
            if ppid == service_pid {
                return true;
            }
            match by_pid.get(&ppid).filter(|parent| in_group(parent)) {
                Some(parent) => ppid = parent.ppid,
                None => return false,
            }
        }
        false
    };
    let role = |row: &Row| {
        if row.ppid == service_pid {
            return Some(ProcessRole::Engine);
        }
        if reaches_service(row) {
            return Some(ProcessRole::Child);
        }
        // Neither the worker's own ancestors nor a process older than it are
        // ever listed: `/bg kill <pid>` accepts every listed row.
        let older = service_age.zip(parse_etime_seconds(row.etime)).is_some_and(|(service, row)| row > service);
        (!ancestors.contains(&row.pid) && !older).then_some(ProcessRole::Orphan)
    };
    let mut group: Vec<_> = rows
        .iter()
        .filter(|row| in_group(row))
        .filter_map(|row| {
            Some(InstanceGroupProcess {
                pid: row.pid,
                ppid: row.ppid,
                rss_mb: (row.rss_kb + 512) / 1024,
                etime: row.etime.to_owned(),
                command: if len16(row.command) > 120 { format!("{}...", head16(row.command, 117)) } else { row.command.to_owned() },
                role: role(row)?,
            })
        })
        .collect();
    group.sort_by_key(|row| std::cmp::Reverse(row.rss_mb));
    group
}

/// `None` on Windows.
pub async fn list_instance_process_group() -> Res<Option<Vec<InstanceGroupProcess>>> {
    if cfg!(windows) {
        return Ok(None);
    }
    let options = ExecOptions { max_buffer: PS_MAX_BUFFER_BYTES, ..Default::default() };
    let output = exec("ps", &["-eo", "pid=,pgid=,ppid=,rss=,etime=,command="], options).await?;
    Ok(Some(parse_instance_process_group(&output.stdout, std::process::id())))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillOutcome {
    Killed,
    NotInGroup,
    IsService,
    Unsupported,
}

/// Kills one process of the group with its children. The id is checked against
/// a fresh list, so a stale or mistyped one never hits an unrelated process,
/// and the worker itself is never a target. Does not wait for the end.
pub async fn kill_instance_group_process(pid: u32) -> Res<KillOutcome> {
    if cfg!(windows) {
        return Ok(KillOutcome::Unsupported);
    }
    if pid == std::process::id() {
        return Ok(KillOutcome::IsService);
    }
    if !list_instance_process_group().await?.is_some_and(|group| group.iter().any(|row| row.pid == pid)) {
        return Ok(KillOutcome::NotInGroup);
    }
    drop(kill_process_tree(Some(pid), KillOptions::default()));
    Ok(KillOutcome::Killed)
}

/// Kills every orphan of the group and returns their ids, `None` on Windows.
pub async fn kill_instance_group_orphans() -> Res<Option<Vec<u32>>> {
    let Some(group) = list_instance_process_group().await? else { return Ok(None) };
    let orphans: Vec<u32> = group.iter().filter(|row| row.role == ProcessRole::Orphan).map(|row| row.pid).collect();
    for pid in &orphans {
        drop(kill_process_tree(Some(*pid), KillOptions::default()));
    }
    Ok(Some(orphans))
}
