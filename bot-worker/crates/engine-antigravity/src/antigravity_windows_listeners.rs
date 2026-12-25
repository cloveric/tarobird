//! `src/codex/antigravity-windows-listeners.ts`: the loopback ports a Bot's own
//! `agy` listens on, on Windows.
use std::collections::HashSet;

use indexmap::IndexMap;
use serde::Deserialize;
use tb_engine_kit::{Env, paths};
use tb_js::string::trim;
use tb_js::{AbortSignal, Res, json, z};

use crate::antigravity_local_server::{ListeningEndpoint, LocalExecFn, LoopbackHost};

const WRAPPERS: [&str; 3] = ["cmd.exe", "powershell.exe", "pwsh.exe"];
const ENGINES: [&str; 3] = ["agy.exe", "antigravity-cli.exe", "antigravity_cli.exe"];
const MAX_PROCESSES: usize = 32;
const MAX_LINEAGE: usize = 5;
const MAX_LISTENERS: usize = 64;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProcessRow {
    pid: u32,
    parent_pid: u32,
    name: String,
    started: String,
}

#[derive(Deserialize)]
struct Owner {
    lineage: Vec<ProcessRow>,
}

#[derive(Deserialize)]
struct Listener {
    pid: u32,
    address: String,
    port: u16,
}

#[derive(Deserialize)]
struct Report {
    owners: Vec<Owner>,
    current: Vec<ProcessRow>,
    listeners: Vec<Listener>,
}

tb_js::schema! {
    fn pid_schema() = z::number().int().positive().max(f64::from(u32::MAX));
    fn process_schema() = z::object([
        ("pid", pid_schema()), ("parentPid", pid_schema()), ("name", z::string().min(1)), ("started", z::string().regex(r"^[1-9]\d{0,18}$", "")),
    ]);
    fn report_schema() = z::object([
        ("owners", z::array(z::object([("lineage", z::array(process_schema()).min(1).max(MAX_LINEAGE as f64))])).max(MAX_PROCESSES as f64)),
        ("current", z::array(process_schema()).max(MAX_PROCESSES as f64)),
        ("listeners", z::array(z::object([
            ("pid", pid_schema()), ("address", z::string()), ("port", z::number().int().min(1).max(65535)),
        ])).max(MAX_LISTENERS as f64)),
    ]);
}

pub(crate) fn inspection_command(root_pid: u32) -> String {
    let wrapper_list = WRAPPERS.map(|name| format!("'{name}'")).join(", ");
    // Filter at the operating system boundary. Never collect command lines or
    // open the complete process or socket table. Stop walking at the engine.
    let names = WRAPPERS.iter().chain(&ENGINES).map(|name| format!("Name = '{name}'")).collect::<Vec<_>>().join(" OR ");
    let worker_pid = std::process::id();
    format!(
        r#"
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$ErrorActionPreference = 'Stop'
$wrappers = @({wrapper_list})
$seen = [Collections.Generic.HashSet[uint32]]::new()
$owners = [Collections.Generic.List[object]]::new()
function Read-ProcessMetadata($filter) {{
  Get-CimInstance -ClassName Win32_Process -Filter $filter -Property ProcessId, ParentProcessId, Name, CreationDate
}}
function Format-ProcessMetadata($process) {{
  [pscustomobject]@{{ pid = $process.ProcessId; parentPid = $process.ParentProcessId; name = $process.Name; started = [string]($process.CreationDate.ToFileTimeUtc()) }}
}}
function Find-Owner($process, $parents) {{
  if (!$process.CreationDate -or $seen.Count -ge {MAX_PROCESSES} -or !$seen.Add($process.ProcessId)) {{ return }}
  $lineage = @($parents) + @(Format-ProcessMetadata $process)
  if ($wrappers -notcontains $process.Name) {{
    $owners.Add([pscustomobject]@{{ lineage = $lineage }})
  }} elseif ($lineage.Count -lt {MAX_LINEAGE}) {{
    foreach ($child in (Read-ProcessMetadata "ParentProcessId = $($process.ProcessId) AND ({names})")) {{
      if ($seen.Count -ge {MAX_PROCESSES}) {{ break }}
      if ($child.CreationDate -gt $process.CreationDate) {{ Find-Owner $child $lineage }}
    }}
  }}
}}
$root = @(Read-ProcessMetadata 'ProcessId = {root_pid} AND ParentProcessId = {worker_pid}')
if ($root.Count -ne 1) {{ return }}
Find-Owner $root[0] @()
if (!$owners.Count) {{ return }}
$pids = @($owners | ForEach-Object {{ $_.lineage[-1].pid }})
$listeners = @(Get-NetTCPConnection -OwningProcess $pids -State Listen -LocalAddress @('127.0.0.1', '0.0.0.0', '::1', '::') -ErrorAction SilentlyContinue |
  Select-Object -First {MAX_LISTENERS} | ForEach-Object {{ [pscustomobject]@{{ pid = $_.OwningProcess; address = $_.LocalAddress; port = $_.LocalPort }} }})
if (!$listeners.Count) {{ return }}
$filter = ($seen | ForEach-Object {{ "ProcessId = $_" }}) -join " OR "
$current = @(Read-ProcessMetadata $filter | Where-Object {{ $_.CreationDate }} | ForEach-Object {{ Format-ProcessMetadata $_ }})
[pscustomobject]@{{ owners = $owners.ToArray(); current = $current; listeners = $listeners }} | ConvertTo-Json -Compress -Depth 6
"#
    )
}

fn is_one_of(names: &[&str], name: &str) -> bool {
    names.contains(&name.to_lowercase().as_str())
}

/// The start as a number; the schema allows at most 19 digits.
fn started(row: &ProcessRow) -> u64 {
    row.started.parse().unwrap_or_default()
}

fn verified_owner(lineage: &[ProcessRow], current: &IndexMap<u32, &ProcessRow>, root_pid: u32) -> Option<u32> {
    let (root, owner) = (lineage.first()?, lineage.last()?);
    if root.pid != root_pid || root.parent_pid != std::process::id() || is_one_of(&WRAPPERS, &owner.name) {
        return None;
    }
    if lineage.len() > 1 && !is_one_of(&ENGINES, &owner.name) {
        return None;
    }
    let mut parent: Option<&ProcessRow> = None;
    for row in lineage {
        let live = current.get(&row.pid)?;
        if live.started != row.started || live.parent_pid != row.parent_pid || live.name != row.name {
            return None;
        }
        if parent.is_some_and(|parent| row.parent_pid != parent.pid || !is_one_of(&WRAPPERS, &parent.name) || started(row) <= started(parent)) {
            return None;
        }
        parent = Some(row);
    }
    Some(owner.pid)
}

/// `SystemRoot` of this process, like `process.env`.
fn powershell() -> String {
    // Not `std::env::vars()`: that panics when any variable is not valid Unicode.
    let env = Env::current();
    let root = env.iter().find(|(name, _)| *name == "SystemRoot" || (cfg!(windows) && name.eq_ignore_ascii_case("SystemRoot")));
    let root = root.map_or("C:\\Windows", |(_, value)| value);
    paths::WIN32.join(&[root, "System32", "WindowsPowerShell", "v1.0", "powershell.exe"])
}

pub async fn list_owned_windows_agy_listeners(root_pid: u32, exec_file: &LocalExecFn, signal: Option<&AbortSignal>) -> Res<Vec<ListeningEndpoint>> {
    let aborted = || signal.is_some_and(AbortSignal::is_aborted);
    if root_pid == 0 || aborted() {
        return Ok(Vec::new());
    }
    let args = ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"].map(str::to_owned).into_iter().chain([inspection_command(root_pid)]).collect();
    let stdout = exec_file(&powershell(), args, signal.cloned()).await?;
    if trim(&stdout).is_empty() || aborted() {
        return Ok(Vec::new());
    }
    let Some(report) = report_schema().ok(&json::parse(&stdout)?).and_then(|report| serde_json::from_value::<Report>(report).ok()) else {
        return Ok(Vec::new());
    };
    let live: IndexMap<u32, &ProcessRow> = report.current.iter().map(|row| (row.pid, row)).collect();
    if live.len() != report.current.len() {
        return Ok(Vec::new());
    }
    let eligible: HashSet<u32> = report.owners.iter().filter_map(|owner| verified_owner(&owner.lineage, &live, root_pid)).collect();
    let mut endpoints: Vec<ListeningEndpoint> = Vec::new();
    for Listener { pid, address, port } in &report.listeners {
        if !eligible.contains(pid) {
            continue;
        }
        let host = match address.as_str() {
            "::1" | "::" => LoopbackHost::V6,
            "127.0.0.1" | "0.0.0.0" => LoopbackHost::V4,
            _ => continue,
        };
        let endpoint = ListeningEndpoint { host, port: *port };
        if !endpoints.contains(&endpoint) {
            endpoints.push(endpoint);
        }
    }
    Ok(endpoints)
}
