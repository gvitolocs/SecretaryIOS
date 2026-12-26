//! The hosts agentd may run work and interactive sessions on (LA-C088): the table, the probe,
//! and the shell lines a remote run sends over ssh. The flow that uses them is in
//! [`crate::manager`] (`work/remote.rs`); the design note is `docs/design/agents-pipeline.md`.
//!
//! The table is `<state dir>/hosts.toml`, read once at start. No file is no remote hosts, and
//! agentd behaves exactly as it did before the table existed: the coordinator is `nezopt` and
//! every spawn is local. A tetris coordinator names itself with `coordinator = "tetris"` and
//! lists `surya` and `nezopt` as remote workers.

use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The file name in the state directory.
pub const FILE: &str = "hosts.toml";

/// The coordinator's limits: at most two runs at once on a host, one cargo job.
const DEFAULT_MAX_RUNS: u32 = 2;
const DEFAULT_CARGO_JOBS: u32 = 1;
const DEFAULT_TIMEOUT_SECS: u64 = 3600;
/// The longest a run may take on a host: six hours.
pub const MAX_TIMEOUT_SECS: u64 = 6 * 3600;

/// The timeout of a run on `host`: the one asked for, or the host's; refused outside
/// `1..=MAX_TIMEOUT_SECS`.
pub fn check_timeout(asked: Option<u64>, host: &Host) -> Result<u64, String> {
    let secs = asked.unwrap_or(host.timeout_secs);
    if (1..=MAX_TIMEOUT_SECS).contains(&secs) {
        Ok(secs)
    } else {
        Err(format!(
            "the timeout of a run on {} must be 1 to {MAX_TIMEOUT_SECS} seconds, not {secs}",
            host.name
        ))
    }
}

/// The coordinator when the table names none: the host agentd has always run on.
pub const DEFAULT_COORDINATOR: &str = "nezopt";

/// Where a named host places a run or a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// This daemon's own machine: spawn locally.
    Local,
    /// Another machine, reached over ssh.
    Remote(Host),
}

/// One host a run may be placed on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub name: String,
    /// This host is the daemon's own machine: no ssh, no probe.
    pub local: bool,
    /// The ssh alias the coordinator connects out with. Empty on a local host.
    pub ssh: String,
    /// `address:port` the TCP probe connects to. Empty on a local host.
    pub probe: String,
    /// What the command is run under on the host; empty runs it in the shell ssh gives.
    pub shell: String,
    /// Where the run directories go. Absolute on a remote host; `~/…` is allowed only on the
    /// coordinator, whose own shell expands it.
    pub work_root: String,
    pub max_runs: u32,
    pub cargo_jobs: u32,
    /// The run's timeout when the start names none.
    pub timeout_secs: u64,
}

/// The whole table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTable {
    /// The machine this daemon runs on (`tetris`, `nezopt`, …).
    pub coordinator: String,
    pub hosts: Vec<Host>,
    /// The command line the verify of a remote run is run under on the coordinator (the
    /// fenced path); empty: a remote run with a verify is refused.
    pub verify_runner: Vec<String>,
    /// How long that verify may take, in seconds (`verify_timeout_secs`, 1 to 21600); `None`:
    /// an hour.
    pub verify_timeout_secs: Option<u64>,
}

impl Default for HostTable {
    fn default() -> Self {
        HostTable {
            coordinator: DEFAULT_COORDINATOR.into(),
            hosts: Vec::new(),
            verify_runner: Vec::new(),
            verify_timeout_secs: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TableFile {
    #[serde(default)]
    coordinator: Option<String>,
    #[serde(default)]
    hosts: BTreeMap<String, HostFile>,
    #[serde(default)]
    verify_runner: Vec<String>,
    #[serde(default)]
    verify_timeout_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostFile {
    #[serde(default)]
    local: bool,
    #[serde(default)]
    ssh: String,
    #[serde(default)]
    probe: String,
    #[serde(default)]
    shell: String,
    #[serde(default)]
    work_root: String,
    #[serde(default)]
    max_runs: Option<u32>,
    #[serde(default)]
    cargo_jobs: Option<u32>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !s.bytes().any(|b| b.is_ascii_uppercase())
}

impl HostTable {
    /// Reads and checks the table: every value that ends up on a command line is one the
    /// rules below allow, so nothing in the file can add an ssh option or leave the work root.
    pub fn parse(text: &str) -> Result<HostTable, String> {
        let file: TableFile = toml::from_str(text).map_err(|e| e.to_string())?;
        if file
            .verify_timeout_secs
            .is_some_and(|s| !(1..=MAX_TIMEOUT_SECS).contains(&s))
        {
            return Err("verify_timeout_secs must be 1 to 21600 (six hours)".into());
        }
        let coordinator = file
            .coordinator
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_COORDINATOR)
            .to_string();
        if !plain_name(&coordinator) {
            return Err("coordinator must be lower-case letters, digits, - _ .".into());
        }
        let mut hosts = Vec::new();
        for (name, h) in file.hosts {
            let bad = |what: &str| format!("host \"{name}\": {what}");
            let plain = |s: &str| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            };
            if !plain(&name) || name.bytes().any(|b| b.is_ascii_uppercase()) {
                return Err(bad("the name must be lower-case letters, digits, - _ ."));
            }
            let local = h.local || name == coordinator;
            if local {
                if !h.ssh.is_empty() {
                    return Err(bad("a local host takes no ssh alias"));
                }
                if !h.probe.is_empty() {
                    return Err(bad("a local host takes no probe"));
                }
            } else {
                if !plain(&h.ssh) || h.ssh.starts_with('-') {
                    return Err(bad("ssh must be a plain alias (letters, digits, - _ .)"));
                }
                let port_ok = h
                    .probe
                    .rsplit_once(':')
                    .is_some_and(|(addr, port)| !addr.is_empty() && port.parse::<u16>().is_ok());
                if !port_ok {
                    return Err(bad("probe must be address:port"));
                }
            }
            let work_root = if h.work_root.is_empty() && local {
                "~/lucina-work".to_string()
            } else {
                h.work_root.clone()
            };
            let rel = work_root.strip_prefix("~/").unwrap_or(&work_root);
            let root_ok = (work_root.starts_with('/') || work_root.starts_with("~/"))
                && !rel.trim_matches('/').is_empty()
                && Path::new(rel)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_) | Component::RootDir))
                && !work_root.contains(['\n', '\0']);
            if !root_ok {
                return Err(bad(
                    "work_root must be absolute or ~/..., not / or ~ itself, with no .. in it",
                ));
            }
            // Only a local host may spell its work root with `~` or `$`: the coordinator runs a
            // local path itself, where the shell expands it. On another machine the line agentd
            // sends runs under the shell ssh gives it, whose `$HOME` is whatever that login has
            // and nobody checked — a run directory agentd cannot find again, under a name the
            // table did not really say. A remote host must give the absolute path.
            if !local && (work_root.starts_with("~") || work_root.contains('$')) {
                return Err(bad(
                    "work_root of a remote host must be an absolute path: ~ and $ are not expanded on a machine agentd is not on",
                ));
            }
            let max_runs = h.max_runs.unwrap_or(DEFAULT_MAX_RUNS);
            if max_runs == 0 {
                return Err(bad("max_runs must be at least 1"));
            }
            let timeout_secs = h.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
            if !(1..=MAX_TIMEOUT_SECS).contains(&timeout_secs) {
                return Err(bad("timeout_secs must be 1 to 21600 (six hours)"));
            }
            let cargo_jobs = h.cargo_jobs.unwrap_or(DEFAULT_CARGO_JOBS);
            if cargo_jobs == 0 {
                return Err(bad("cargo_jobs must be at least 1"));
            }
            hosts.push(Host {
                name,
                local,
                ssh: h.ssh,
                probe: h.probe,
                shell: h.shell.trim().to_string(),
                work_root: work_root.trim_end_matches('/').to_string(),
                max_runs,
                cargo_jobs,
                timeout_secs,
            });
        }
        Ok(HostTable {
            coordinator,
            hosts,
            verify_runner: file.verify_runner,
            verify_timeout_secs: file.verify_timeout_secs,
        })
    }

    /// The table at `path`; a missing file is an empty table.
    pub fn load(path: &Path) -> Result<HostTable, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HostTable::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn get(&self, name: &str) -> Option<&Host> {
        self.hosts.iter().find(|h| h.name == name)
    }

    /// The coordinator's name: the table's, or [`DEFAULT_COORDINATOR`].
    pub fn coordinator(&self) -> &str {
        if self.coordinator.is_empty() {
            DEFAULT_COORDINATOR
        } else {
            &self.coordinator
        }
    }

    /// Whether `name` is this daemon's own machine.
    pub fn is_local(&self, name: &str) -> bool {
        name == self.coordinator() || self.get(name).is_some_and(|h| h.local)
    }

    /// The names a caller may target: the coordinator, then every host in the table.
    pub fn known_names(&self) -> Vec<String> {
        let mut names = vec![self.coordinator().to_string()];
        for h in &self.hosts {
            if !names.iter().any(|n| n == &h.name) {
                names.push(h.name.clone());
            }
        }
        names
    }

    /// Resolve a caller-supplied host. The coordinator (and any `local = true` entry) is
    /// [`Target::Local`]; a remote table entry is [`Target::Remote`]; anything else is an
    /// error that lists the names that would have worked.
    pub fn resolve(&self, name: &str) -> Result<Target, String> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(Target::Local);
        }
        if self.is_local(name) {
            return Ok(Target::Local);
        }
        if let Some(h) = self.get(name) {
            if h.local {
                return Ok(Target::Local);
            }
            return Ok(Target::Remote(h.clone()));
        }
        Err(format!(
            "no host \"{name}\": must be one of {}",
            self.known_names().join(", ")
        ))
    }
}

/// The ssh binary: `LUCINA_AGENTD_SSH`, else `ssh` on `PATH`.
pub fn ssh_bin() -> Option<std::path::PathBuf> {
    crate::process::resolve_program(
        &std::env::var("LUCINA_AGENTD_SSH").unwrap_or_else(|_| "ssh".into()),
    )
}

/// Rewrite a local provider [`crate::process::Spec`] so it runs on `host` over ssh, with
/// the same hardened ssh options a remote work run uses. The remote line `cd`s into the
/// session cwd and `exec`s the provider, so stdin/stdout stay the ACP/stream pipes.
pub fn wrap_session_spec(spec: &crate::process::Spec, host: &Host) -> crate::process::Spec {
    let mut assigns = Vec::new();
    for (k, v) in &spec.env {
        if k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && !k.is_empty() {
            assigns.push(format!("{k}={}", sq(v)));
        }
    }
    let mut argv = vec![spec.program.display().to_string()];
    argv.extend(spec.args.iter().cloned());
    let quoted: Vec<String> = argv.iter().map(|a| sq(a)).collect();
    let cd = if spec.cwd.is_empty() {
        String::new()
    } else {
        format!("cd {} && ", sq(&spec.cwd))
    };
    let env = if assigns.is_empty() {
        String::new()
    } else {
        format!("{} ", assigns.join(" "))
    };
    let cmd = format!("{cd}{env}exec {}", quoted.join(" "));
    let mut args = ssh_args(host);
    args.push(remote_line(host, &cmd));
    crate::process::Spec {
        program: ssh_bin().unwrap_or_else(|| std::path::PathBuf::from("ssh")),
        args,
        cwd: "/".into(),
        env: Vec::new(),
        env_remove: spec.env_remove.clone(),
        remote: None,
    }
}

/// Whether a TCP connection to `addr` opens within `limit`.
pub async fn probe(addr: &str, limit: Duration) -> bool {
    matches!(
        tokio::time::timeout(limit, tokio::net::TcpStream::connect(addr)).await,
        Ok(Ok(_))
    )
}

/// `s` as one shell word.
pub fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The model Qoder is called with for a lane model: the wrapper's `auto-free` is `efficient`
/// today, and so is no model at all.
///
/// A name outside the free list — a lane that costs credits, or one nobody has said is free — is refused
/// here rather than run: the daemon's work is not the place to find out what a lane costs. One warning
/// line says which name and where it came from, and the free lane runs instead (TC-C038 fix 3, N5).
pub fn qoder_model(lane_model: Option<&str>) -> String {
    qoder_model_on(lane_model, &lucina_llm::listed_free_models())
}

/// [`qoder_model`] for a given list of free lanes, so a test can say what the owner listed.
pub fn qoder_model_on(lane_model: Option<&str>, free: &[String]) -> String {
    let Some(m) = lane_model.map(str::trim).filter(|m| !m.is_empty()) else {
        return lucina_llm::QODER_DEFAULT_MODEL.into();
    };
    // `auto-free` is the wrapper's name for the free lane: the daemon says the lane itself.
    if m == "auto-free" {
        return lucina_llm::QODER_DEFAULT_MODEL.into();
    }
    if lucina_llm::free_qoder_model_on(m, free) {
        return m.to_string();
    }
    if lucina_llm::qoder_lane_refused(m, "the agents daemon's lane") {
        tracing::warn!(
            lane = %m,
            free_list = %free.join(","),
            "this Qoder lane is not on the free list: the free model answers instead"
        );
    }
    lucina_llm::QODER_DEFAULT_MODEL.into()
}

/// What a remote Qoder may touch: its own files, the searches over them, and `Bash` for the
/// build and the tests. Nothing else is in the list, so the worker has no browser, no subagents
/// and no MCP by construction ([`QODER_DENIED`], [`QODER_SETTINGS`]).
const QODER_TOOLS: &str = "Read,Grep,Glob,Edit,Write,Bash";

/// The tools a fenced worker is refused by name too, so a Qoder that ignores its tool list still
/// cannot leave the run directory: the network (`WebFetch`, `WebSearch`), other agents and the
/// skill/workflow/monitor runners, the MCP passthrough, the scheduler, worktrees, and the task
/// and checklist stores that would let it start work nobody asked for.
const QODER_DENIED: &[&str] = &[
    "WebFetch",
    "WebSearch",
    "Agent",
    "Skill",
    "Workflow",
    "Monitor",
    "NotebookEdit",
    "mcp_call",
    "mcp_get",
    "mcp_list",
    "CronCreate",
    "CronDelete",
    "CronList",
    "ScheduleWakeup",
    "EnterWorktree",
    "ExitWorktree",
    "TaskCreate",
    "TaskUpdate",
    "TaskList",
    "TaskGet",
    "TaskStop",
    "TodoWrite",
];

/// No memory of the owner's is written from another machine, no dreams, and no hooks of that
/// host's `~/.qoder` run against agentd's will.
const QODER_SETTINGS: &str = r#"{"autoMemoryEnabled":false,"autoMemoryUserScopeEnabled":false,"dream":{"enabled":false},"disableAllHooks":true}"#;

/// The arguments of the Qoder call after `qodercli`: the same call the lane wrapper makes, fenced.
/// Nothing here skips a permission check (`--dangerously-skip-permissions` gave a worker on
/// somebody else's machine every tool at once): `dont_ask` never waits for a human who is not
/// there, and the two lists are what it answers with.
pub fn qoder_args(model: &str) -> Vec<String> {
    let mut a: Vec<String> = [
        "-p",
        "-m",
        model,
        "--output-format",
        "json",
        "--permission-mode",
        "dont_ask",
        "--tools",
        QODER_TOOLS,
    ]
    .map(String::from)
    .to_vec();
    for &tool in QODER_DENIED {
        a.push("--disallowed-tools".into());
        a.push(tool.into());
    }
    a.extend(
        [
            "--settings",
            QODER_SETTINGS,
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
        ]
        .map(String::from),
    );
    a
}

/// The arguments of `ssh` before the remote line: never a prompt, a short connect, a host
/// that stops answering ends the call within a minute, and nothing is forwarded.
pub fn ssh_args(host: &Host) -> Vec<String> {
    // No agent, no X11, no forwarding of any kind, no shared master connection, no local
    // command, and a host key that must already be known: nothing of nezopt reaches the host
    // but the bytes on stdin, whatever the ssh config says.
    let mut a = vec!["-a".to_string(), "-x".to_string()];
    for o in [
        "BatchMode=yes",
        "ConnectTimeout=5",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=4",
        "ForwardAgent=no",
        "ForwardX11=no",
        "ClearAllForwardings=yes",
        "PermitLocalCommand=no",
        "ControlMaster=no",
        "ControlPath=none",
        "StrictHostKeyChecking=yes",
        // No variable of nezopt's goes with the connection, whatever the ssh config sends,
        // and no tunnel device is opened.
        "SendEnv=-*",
        "Tunnel=no",
    ] {
        a.push("-o".to_string());
        a.push(o.to_string());
    }
    a.push(host.ssh.clone());
    a
}

/// The line ssh runs on the host: the command under the host's shell prefix, quoted as one
/// word after it; with no prefix, under `sh -c`, so a login shell that is not POSIX (fish,
/// csh) never reads it.
pub fn remote_line(host: &Host, cmd: &str) -> String {
    if host.shell.is_empty() {
        format!("sh -c {}", sq(cmd))
    } else {
        format!("{} {}", host.shell, sq(cmd))
    }
}

/// The work root as a shell expression: a `~/` root (a local host's) is spelled with `"$HOME"` so
/// the shell expands it; every name is quoted.
fn root_expr(host: &Host) -> String {
    match host.work_root.strip_prefix("~/") {
        Some(rest) => format!("\"$HOME\"/{}", sq(rest)),
        None => sq(&host.work_root),
    }
}

/// The run directory of job `id` on the host, as a shell expression.
pub fn run_dir_expr(host: &Host, id: &str) -> String {
    format!("{}/{}", root_expr(host), sq(id))
}

/// The line that asks the host what is free in its work root: `df -Pk` is POSIX (`-P` one line
/// per file system, 1024-byte blocks, no wrapped device names), and the directory is made first
/// because a host that never ran anything has none. See [`parse_space`].
pub fn space_cmd(host: &Host) -> String {
    let d = root_expr(host);
    format!("mkdir -p {d} 2>/dev/null; df -Pk {d} 2>/dev/null")
}

/// The 1024-byte blocks [`space_cmd`] says are free in the work root: the fourth column of its
/// last line. `None` is no answer, which is never taken as room enough.
pub fn parse_space(text: &str) -> Option<u64> {
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("Filesystem"))?;
    let avail: u64 = line.split_whitespace().nth(3)?.parse().ok()?;
    Some(avail)
}

/// The line that removes the run directories of the host's work root that no live job holds and
/// that nothing wrote to for `idle_mins` minutes. `keep` is the names it must never touch (the
/// runs that are out there now). Prints `LUCINA-GC <dir>` for each directory it removed. See
/// [`parse_gc`].
pub fn gc_cmd(host: &Host, idle_mins: u64, keep: &[String]) -> String {
    let d = root_expr(host);
    let kept = keep.iter().map(|id| sq(id)).collect::<Vec<_>>().join(" ");
    format!(
        "set -f; d={d}; if [ -d \"$d\" ]; then set -- {kept}; \
         find \"$d\" -mindepth 1 -maxdepth 1 -type d -mmin +{mins} 2>/dev/null | while read -r p; do \
         [ -n \"$p\" ] || continue; id=\"${{p##*/}}\"; hit=0; \
         for k in \"$@\"; do if [ \"$k\" = \"$id\" ]; then hit=1; fi; done; \
         if [ \"$hit\" -eq 0 ]; then rm -rf \"$p\"; printf 'LUCINA-GC %s\\n' \"$p\"; fi; \
         done; fi; echo LUCINA-OK",
        mins = idle_mins
    )
}

/// What [`gc_cmd`] removed; `None` when the host did not finish (its end marker is not there).
pub fn parse_gc(text: &str) -> Option<Vec<String>> {
    text.lines().any(|l| l.trim() == "LUCINA-OK").then(|| {
        text.lines()
            .filter_map(|l| l.trim().strip_prefix("LUCINA-GC "))
            .map(str::to_string)
            .collect()
    })
}

/// Takes the bundle on stdin and clones `branch` of it into `<run dir>/ws`, in a directory
/// that must not be there yet; prints `LUCINA-OK` when the clone is in place.
pub fn receive_cmd(host: &Host, id: &str, branch: &str) -> String {
    let d = run_dir_expr(host, id);
    format!(
        "set -e; d={d}; rm -rf \"$d\"; mkdir -p \"$d\"; cat > \"$d/in.bundle\"; \
         git clone -q --branch {b} \"$d/in.bundle\" \"$d/ws\"; rm -f \"$d/in.bundle\"; echo LUCINA-OK",
        b = sq(branch)
    )
}

/// Runs Qoder in `<run dir>/ws` with the spec on stdin; keeps its pid while it runs and its
/// code after (non-zero also when the answer says `"is_error": true`), and prints
/// `LUCINA-RC <code>` at the end.
///
/// The spec goes to a file first and Qoder is started in the background reading it, so its pid
/// is the one [`info_cmd`] can ask about: a POSIX shell gives a background command its stdin from
/// `/dev/null` (job control is off in `sh -c`), so a run that was made watchable this way would
/// otherwise lose its brief.
///
/// The worker's home is the run directory's own `.home`, which holds a link to nothing but that
/// host's Qoder sign-in and lane config: `~/.ssh`, `~/.config/gh` and `~/.cargo/credentials` of
/// the account ssh logged into are not on any path it is given.
pub fn run_cmd(host: &Host, id: &str, model: &str, timeout: u64) -> String {
    let d = run_dir_expr(host, id);
    // The flags as they are (they are plain words), every value quoted.
    let args: Vec<String> = qoder_args(model)
        .iter()
        .map(|a| {
            let flag =
                a.starts_with('-') && a.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
            if flag {
                a.clone()
            } else {
                sq(a)
            }
        })
        .collect();
    // GNU timeout (not --foreground) puts itself and the command in a process group of their
    // own and signals that whole group: Qoder and every child it started get TERM at the
    // timeout, and KILL 30 s later (-k 30) whatever is still there. The pid kept while the run
    // goes on is timeout's own, and it lives as long as the run does.
    format!(
        "d={d}; cd \"$d/ws\" || exit 97; rm -f \"$d/exit\"; \
         h=\"$d/.home\"; rm -rf \"$h\"; mkdir -p \"$h/.config\"; \
         for p in .qoder .config/qoder-lane; do if [ -e \"$HOME/$p\" ]; then ln -s \"$HOME/$p\" \"$h/$p\" 2>/dev/null || true; fi; done; \
         cat > \"$d/spec.in\"; \
         HOME=\"$h\" CARGO_BUILD_JOBS={jobs} nice -n 10 timeout -k 30 {timeout} qodercli {args} < \"$d/spec.in\" > \"$d/qoder.json\" 2> \"$d/qoder.err\" & \
         pid=$!; echo \"$pid\" > \"$d/pid\"; wait \"$pid\"; rc=$?; \
         if [ \"$rc\" -eq 0 ] && grep -Eq '\"is_error\"[[:space:]]*:[[:space:]]*true' \"$d/qoder.json\"; then rc=1; fi; \
         echo \"$rc\" > \"$d/exit\"; rm -f \"$d/pid\" \"$d/spec.in\"; echo \"LUCINA-RC $rc\"",
        jobs = host.cargo_jobs,
        args = args.join(" ")
    )
}

/// Prints what the run directory holds (see [`parse_info`]).
/// The head is the pinned branch's, never whatever the clone has checked out: only that
/// branch is ever brought back.
///
/// The report is framed: a login profile on the far side prints a banner before the first
/// command runs, and s20 really does. Reading only between the markers is what lets
/// [`parse_info`] tell the run directory from whatever else the connection carried.
pub fn info_cmd(host: &Host, id: &str, branch: &str) -> String {
    let d = run_dir_expr(host, id);
    let r = sq(&format!("refs/heads/{branch}"));
    format!(
        "d={d}; echo LUCINA-INFO-BEGIN; \
         if [ -d \"$d/ws/.git\" ]; then echo 'ws yes'; \
         echo \"branch $(git -C \"$d/ws\" symbolic-ref -q --short HEAD)\"; \
         echo \"head $(git -C \"$d/ws\" rev-parse -q --verify {r} 2>/dev/null)\"; \
         echo \"dirty $(git -C \"$d/ws\" status --porcelain | wc -l)\"; \
         else echo 'ws no'; echo 'head '; echo 'dirty 0'; fi; \
         if [ -f \"$d/exit\" ]; then echo \"exit $(cat \"$d/exit\")\"; \
         elif [ -f \"$d/pid\" ] && kill -0 \"$(cat \"$d/pid\")\" 2>/dev/null; then echo 'exit running'; \
         else echo 'exit none'; fi; echo LUCINA-OK; echo LUCINA-INFO-END"
    )
}

/// Writes a bundle of the pinned branch's commits after `base` to `<run dir>/back.bundle` on
/// the host, and prints `LUCINA-BUNDLE <size> <sha256>` for it. Nothing that a login profile
/// prints can get into a file, so the bundle comes back with [`stream_cmd`] and is checked
/// against these two values.
pub fn bundle_cmd(host: &Host, id: &str, base: &str, branch: &str) -> String {
    let d = run_dir_expr(host, id);
    format!(
        "d={d}; b=\"$d/back.bundle\"; rm -f \"$b\"; cd \"$d/ws\" && git bundle create -q \"$b\" {r} {not} && \
         printf 'LUCINA-BUNDLE %s %s\\n' \"$(wc -c < \"$b\" | tr -d ' ')\" \"$(sha256sum \"$b\" | cut -d ' ' -f 1)\"",
        r = sq(&format!("refs/heads/{branch}")),
        not = sq(&format!("^{base}"))
    )
}

/// The largest bundle a host may send back: 2 GiB.
pub const MAX_BUNDLE_BYTES: u64 = 2 << 30;
/// The most any other ssh call may print: 16 MiB.
pub const MAX_OUTPUT_BYTES: u64 = 16 << 20;

/// How much the stream of a bundle of `size` bytes may print: the bundle, its opening line,
/// and 1 MiB for whatever a login profile prints around it.
pub fn stream_cap(size: u64) -> u64 {
    size.saturating_add(BEGIN.len() as u64)
        .saturating_add(1 << 20)
}

/// The tools every remote line needs. `git` and `qodercli` are among them: the receive, run and
/// bundle lines call them by name, and a host without them cannot take a job at all — better to
/// say so when the host is probed than to have the first run die in a `127` after the bundle is
/// already on the far disk. `timeout` (with `-k`), `sha256sum` and `wc` carry the framing and the
/// caps. Prints `missing <tool>` for each one the host lacks, then `LUCINA-OK`.
pub fn tools_cmd() -> String {
    "for t in timeout sha256sum wc git qodercli; do command -v \"$t\" >/dev/null 2>&1 || echo \"missing $t\"; done; \
     if command -v timeout >/dev/null 2>&1; then timeout -k 1 5 sh -c : >/dev/null 2>&1 || echo 'missing timeout -k'; fi; \
     echo LUCINA-OK"
        .to_string()
}

/// What [`tools_cmd`] printed: the missing tools, or `None` when the end marker is not there.
pub fn parse_tools(text: &str) -> Option<Vec<String>> {
    text.lines().any(|l| l.trim() == "LUCINA-OK").then(|| {
        text.lines()
            .filter_map(|l| l.trim().strip_prefix("missing "))
            .map(str::to_string)
            .collect()
    })
}

/// Streams the bundle [`bundle_cmd`] wrote, after a `LUCINA-BEGIN` line.
pub fn stream_cmd(host: &Host, id: &str) -> String {
    let d = run_dir_expr(host, id);
    format!("d={d}; printf 'LUCINA-BEGIN\\n'; cat \"$d/back.bundle\"")
}

/// The line that opens the bundle in what [`stream_cmd`] prints.
const BEGIN: &[u8] = b"LUCINA-BEGIN\n";
/// How far into the stream the opening line may come: what a login profile prints before it.
const MAX_PREAMBLE: usize = 1 << 20;

/// The size and sha256 [`bundle_cmd`] printed; `None` without the line, or for a bundle over
/// [`MAX_BUNDLE_BYTES`].
pub fn parse_bundle_header(text: &str) -> Option<(u64, String)> {
    let line = text
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("LUCINA-BUNDLE "))?;
    let (size, sha) = line.split_once(' ')?;
    let size: u64 = size.trim().parse().ok()?;
    let sha = sha.trim();
    (size <= MAX_BUNDLE_BYTES && !sha.is_empty() && !sha.contains(' '))
        .then(|| (size, sha.to_string()))
}

/// Takes the bundle out of what [`stream_cmd`] printed (`raw`), whatever a login profile
/// printed around it: the `size` bytes after the first `LUCINA-BEGIN` line, which must have the
/// sha256 `sha`. They are written to `out`; a stream that is cut, a wrong sum or no opening line
/// is an error and leaves no `out`.
pub fn unframe(raw: &Path, out: &Path, size: u64, sha: &str) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut f = std::fs::File::open(raw).map_err(|e| format!("{}: {e}", raw.display()))?;
    let mut head = Vec::new();
    (&mut f)
        .take((MAX_PREAMBLE + BEGIN.len()) as u64)
        .read_to_end(&mut head)
        .map_err(|e| e.to_string())?;
    let at = head
        .windows(BEGIN.len())
        .position(|w| w == BEGIN)
        .ok_or("the stream has no LUCINA-BEGIN line")?;
    f.seek(SeekFrom::Start((at + BEGIN.len()) as u64))
        .map_err(|e| e.to_string())?;
    let mut w = std::fs::File::create(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut hasher = Sha256::new();
    let mut left = size;
    let mut buf = vec![0u8; 1 << 16];
    let res = (|| {
        while left > 0 {
            let want = buf.len().min(left as usize);
            let n = f.read(&mut buf[..want]).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err(format!(
                    "the stream was cut: {} of {size} bytes",
                    size - left
                ));
            }
            hasher.update(&buf[..n]);
            w.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            left -= n as u64;
        }
        let got: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if got != sha {
            return Err(format!("the bundle's sha256 is {got}, the host said {sha}"));
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(out);
    }
    res
}

/// Removes the run directory.
pub fn remove_cmd(host: &Host, id: &str) -> String {
    format!("rm -rf {}", run_dir_expr(host, id))
}

/// What the run directory on the host holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteInfo {
    /// The clone is there.
    pub ws: bool,
    pub head: Option<String>,
    pub dirty: u64,
    pub exit: RemoteExit,
    /// The branch checked out in the clone; `None` on a detached head.
    pub branch: Option<String>,
}

/// How far Qoder got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteExit {
    /// It ended with this code (non-zero also when its answer said `"is_error": true`).
    Code(i32),
    /// Its process is still there.
    Running,
    /// It never ran, or it went away without a word.
    Never,
}

/// Reads what [`info_cmd`] printed; `None` when the framed block is missing or malformed.
///
/// Only what stands between the last `LUCINA-INFO-BEGIN` and the `LUCINA-INFO-END` that follows
/// it is read. A login profile on a machine agentd only reaches over ssh prints a banner, a
/// queue notice, sometimes a line that reads like `exit 0`; trusting the whole stream would let
/// anything that machine echoes answer for the run directory, and that answer decides whether
/// code lands. The last block wins, so a banner carrying the markers cannot hide the truth.
pub fn parse_info(text: &str) -> Option<RemoteInfo> {
    let inner = info_block(text)?;
    let field = |key: &str| {
        inner
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(' ').map(str::trim))
    };
    let head = field("head").filter(|h| !h.is_empty()).map(str::to_string);
    let exit = match field("exit")? {
        "running" => RemoteExit::Running,
        "none" | "" => RemoteExit::Never,
        n => n.parse().map(RemoteExit::Code).ok()?,
    };
    Some(RemoteInfo {
        ws: field("ws")? == "yes",
        head,
        dirty: field("dirty")?.parse().ok()?,
        exit,
        branch: field("branch")
            .filter(|b| !b.is_empty())
            .map(str::to_string),
    })
}

/// What the last pair of [`info_cmd`] markers holds; `None` when a pair is not complete or the
/// block did not print its own end marker.
pub fn info_block(text: &str) -> Option<&str> {
    let after = text.rsplit_once(INFO_BEGIN)?.1;
    let block = after.split_once(INFO_END)?.0;
    block
        .lines()
        .any(|l| l.trim() == "LUCINA-OK")
        .then_some(block)
}

/// The markers [`info_cmd`] frames its report with; the end must be a line of its own.
const INFO_BEGIN: &str = "LUCINA-INFO-BEGIN\n";
const INFO_END: &str = "\nLUCINA-INFO-END";

/// The code of a finished run call: `LUCINA-RC <n>` in its output, `None` without it (the
/// connection went before the end).
pub fn parse_rc(text: &str) -> Option<i32> {
    text.lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("LUCINA-RC ")?.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/hosts/hosts.toml");

    fn s20() -> Host {
        HostTable::parse(FIXTURE)
            .unwrap()
            .get("s20")
            .unwrap()
            .clone()
    }

    const TETRIS: &str = include_str!("../tests/fixtures/hosts/hosts-tetris.toml");

    #[test]
    fn the_two_real_hosts_read_with_their_defaults() {
        let t = HostTable::parse(FIXTURE).unwrap();
        assert_eq!(t.coordinator(), "nezopt");
        assert_eq!(t.hosts.len(), 2);
        assert_eq!(
            t.get("s20"),
            Some(&Host {
                name: "s20".into(),
                local: false,
                ssh: "s20".into(),
                probe: "100.89.7.91:8022".into(),
                shell: "proot-distro login debian -- bash -lc".into(),
                work_root: "/root/lucina-work".into(),
                max_runs: 2,
                cargo_jobs: 1,
                timeout_secs: 3600,
            })
        );
        let surya = t.get("surya").unwrap();
        assert_eq!(surya.ssh, "surya");
        assert_eq!(surya.shell, "");
        // What the file leaves out is the coordinator's default.
        assert_eq!((surya.max_runs, surya.cargo_jobs), (2, 1));
        assert!(t.verify_runner.is_empty());
        assert_eq!(t.get("mac"), None);
    }

    #[test]
    fn no_file_is_no_hosts_and_a_bad_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            HostTable::load(&dir.path().join(FILE)).unwrap(),
            HostTable::default()
        );
        std::fs::write(dir.path().join(FILE), "[hosts.x\n").unwrap();
        assert!(HostTable::load(&dir.path().join(FILE)).is_err());
        std::fs::write(dir.path().join(FILE), FIXTURE).unwrap();
        assert_eq!(
            HostTable::load(&dir.path().join(FILE)).unwrap().hosts.len(),
            2
        );
    }

    #[test]
    fn tetris_is_the_local_coordinator_with_surya_and_nezopt_remote() {
        let t = HostTable::parse(TETRIS).unwrap();
        assert_eq!(t.coordinator(), "tetris");
        assert!(t.is_local("tetris"));
        assert!(!t.is_local("surya"));
        assert!(!t.is_local("nezopt"));
        assert_eq!(t.resolve("tetris").unwrap(), Target::Local);
        assert_eq!(t.resolve("").unwrap(), Target::Local);
        match t.resolve("surya").unwrap() {
            Target::Remote(h) => {
                assert_eq!(h.ssh, "surya");
                assert!(!h.local);
            }
            Target::Local => panic!("surya must be remote"),
        }
        match t.resolve("nezopt").unwrap() {
            Target::Remote(h) => assert_eq!(h.ssh, "nezopt"),
            Target::Local => panic!("nezopt must be remote when tetris is the coordinator"),
        }
        let e = t.resolve("mars").unwrap_err();
        assert!(
            e.contains("tetris") && e.contains("surya") && e.contains("nezopt"),
            "{e}"
        );
        let local = t.get("tetris").unwrap();
        assert!(local.local);
        assert!(local.ssh.is_empty());
    }

    #[test]
    fn a_remote_session_spec_is_an_ssh_call() {
        let t = HostTable::parse(TETRIS).unwrap();
        let host = t.get("surya").unwrap();
        let spec = crate::process::Spec {
            program: "/usr/bin/opencode".into(),
            args: vec!["acp".into()],
            cwd: "/home/tetris/Projects/Lucina".into(),
            env: vec![("LUCINA_AGENT_ID".into(), "a1".into())],
            env_remove: Vec::new(),
            remote: None,
        };
        let wrapped = wrap_session_spec(&spec, host);
        assert!(wrapped.program.ends_with("ssh") || wrapped.program.as_os_str() == "ssh");
        assert!(wrapped
            .args
            .last()
            .map(String::as_str)
            .unwrap()
            .contains("opencode"));
        let line = wrapped.args.last().unwrap();
        assert!(line.contains("cd "), "{line}");
        assert!(line.contains("LUCINA_AGENT_ID="), "{line}");
        assert!(line.contains("exec "), "{line}");
        assert!(wrapped.remote.is_none());
    }

    #[test]
    fn a_host_that_cannot_be_used_safely_is_refused() {
        let base = |extra: &str| {
            format!("[hosts.h]\nssh = \"h\"\nprobe = \"h:22\"\nwork_root = \"/w\"\n{extra}")
        };
        assert!(HostTable::parse(&base("")).is_ok());
        for (text, why) in [
            (base("max_runs = 0"), "max_runs"),
            (base("cargo_jobs = 0"), "cargo_jobs"),
            (base("timeout_secs = 0"), "timeout_secs"),
            (base("timeout_secs = 21601"), "timeout_secs"),
            (base("color = 1"), "unknown field"),
            (
                "[hosts.h]\nssh = \"-oProxyCommand=x\"\nprobe = \"h:22\"\nwork_root = \"/w\"\n"
                    .to_string(),
                "ssh",
            ),
            (
                "[hosts.h]\nssh = \"h\"\nprobe = \"h\"\nwork_root = \"/w\"\n".to_string(),
                "probe",
            ),
            (
                "[hosts.h]\nssh = \"h\"\nprobe = \"h:22\"\nwork_root = \"w\"\n".to_string(),
                "work_root",
            ),
            (
                "[hosts.h]\nssh = \"h\"\nprobe = \"h:22\"\nwork_root = \"/w/../etc\"\n".to_string(),
                "work_root",
            ),
            (
                "[hosts.h]\nssh = \"h\"\nprobe = \"h:22\"\nwork_root = \"~/lucina-work\"\n"
                    .to_string(),
                "work_root",
            ),
            (
                "[hosts.h]\nssh = \"h\"\nprobe = \"h:22\"\nwork_root = \"/w/$HOME\"\n".to_string(),
                "work_root",
            ),
            (
                "[hosts.\"S 20\"]\nssh = \"h\"\nprobe = \"h:22\"\nwork_root = \"/w\"\n".to_string(),
                "name",
            ),
        ] {
            let e = HostTable::parse(&text).unwrap_err();
            assert!(e.contains(why), "{why}: {e}");
        }
        // Only the coordinator's own paths are spelled with ~: it runs them itself, where its
        // shell expands them.
        assert!(
            HostTable::parse("[hosts.h]\nlocal = true\nwork_root = \"~/lucina-work\"\n").is_ok()
        );
    }

    #[test]
    fn words_are_quoted_for_the_shell() {
        assert_eq!(sq("abc"), "'abc'");
        assert_eq!(sq("it's"), "'it'\\''s'");
        assert_eq!(sq(""), "''");
    }

    #[test]
    fn the_qoder_call_is_the_wrapper_s() {
        assert_eq!(qoder_model(Some("auto-free")), "efficient");
        // Spelled any other way it is not the wrapper's word, and the daemon's map is what the crate's
        // free check defers to, so the name is refused here rather than carried out on `-m`
        // (TC-C038 finding 3: one rule, one answer, whoever reads the file).
        assert_eq!(qoder_model_on(Some("AUTO-FREE"), &[]), "efficient");
        assert_eq!(qoder_model(None), "efficient");
        assert_eq!(qoder_model(Some("")), "efficient");
        // A lane that costs credits, and one nobody has said is free, are both refused: the daemon runs
        // the free lane and says so (TC-C038 fix 3, N5 — this test used to assert `ultimate` came out).
        for paid in ["ultimate", "performance", "auto"] {
            assert_eq!(
                qoder_model_on(Some(paid), &[]),
                "efficient",
                "a paid lane reached the CLI: {paid}"
            );
        }
        assert_eq!(
            qoder_model_on(Some("quantum-9000"), &[]),
            "efficient",
            "an unknown lane reached the CLI"
        );
        // The owner's list is what changes that answer, and a free lane is kept as it is written.
        assert_eq!(
            qoder_model_on(Some("quantum-9000"), &["quantum-9000".to_owned()]),
            "quantum-9000"
        );
        assert_eq!(qoder_model_on(Some("efficient"), &[]), "efficient");
        // The command the remote host really runs carries the refused name and nothing else.
        let cmd = run_cmd(
            &s20(),
            "la-r001-x",
            &qoder_model_on(Some("ultimate"), &[]),
            600,
        );
        assert!(cmd.contains("-m 'efficient'"), "{cmd}");
        assert!(
            !cmd.contains("ultimate"),
            "a paid lane reached the run: {cmd}"
        );
        let a = qoder_args("efficient");
        let head: Vec<String> = [
            "-p",
            "-m",
            "efficient",
            "--output-format",
            "json",
            // Nothing is skipped over any more: the worker asks instead, and asks of a list it
            // may use, on a machine whose owner is not the one who reads the answer.
            "--permission-mode",
            "dont_ask",
            "--tools",
            "Read,Grep,Glob,Edit,Write,Bash",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(a[..head.len()], head[..], "{a:?}");
        let denied: Vec<&str> = a
            .windows(2)
            .filter(|w| w[0] == "--disallowed-tools")
            .map(|w| w[1].as_str())
            .collect();
        for t in [
            "WebFetch",
            "WebSearch",
            "Agent",
            "Skill",
            "Workflow",
            "Monitor",
            "NotebookEdit",
            "mcp_call",
            "mcp_get",
            "mcp_list",
            "CronCreate",
            "CronDelete",
            "CronList",
            "ScheduleWakeup",
            "EnterWorktree",
            "ExitWorktree",
            "TaskCreate",
            "TaskUpdate",
            "TaskList",
            "TaskGet",
            "TaskStop",
            "TodoWrite",
        ] {
            assert!(denied.contains(&t), "{t}: {denied:?}");
        }
        assert_eq!(denied.len(), 22, "{denied:?}");
        assert!(
            !a.iter().any(|s| s.contains("dangerously-skip-permissions")),
            "{a:?}"
        );
        assert!(
            a.windows(2).any(|w| w[0] == "--settings"
                && w[1].contains(r#""disableAllHooks":true"#)
                && w[1].contains(r#""autoMemoryEnabled":false"#)),
            "{a:?}"
        );
        assert!(a.windows(2).any(|w| w[0] == "--strict-mcp-config"), "{a:?}");
        assert_eq!(
            a.last().map(String::as_str),
            Some(r#"{"mcpServers":{}}"#),
            "{a:?}"
        );
    }

    #[test]
    fn the_run_line_has_the_jobs_the_nice_and_the_timeout() {
        let h = s20();
        let cmd = run_cmd(&h, "la-r001-x", "efficient", 900);
        assert!(
            cmd.contains(
                "CARGO_BUILD_JOBS=1 nice -n 10 timeout -k 30 900 qodercli -p -m 'efficient'"
            ),
            "{cmd}"
        );
        assert!(cmd.contains("'TodoWrite'"), "{cmd}");
        assert!(cmd.contains("LUCINA-RC"), "{cmd}");
        assert!(cmd.contains("is_error"), "{cmd}");
        // The work root is spelled the way the table gave it: absolute, so the run directory is
        // the same one agentd asks about afterwards.
        assert!(!cmd.contains("'//root/lucina-work'"), "{cmd}");
        assert!(cmd.contains(r#"'/root/lucina-work'/'la-r001-x'"#), "{cmd}");
        // A ~ root is the coordinator's own, and there the shell expands it.
        let mut tilde = h.clone();
        tilde.work_root = "~/lucina-work".into();
        assert!(
            run_cmd(&tilde, "la-r001-x", "efficient", 900)
                .contains(r#""$HOME"/'lucina-work'/'la-r001-x'"#),
            "{tilde:?}"
        );
        let line = remote_line(&h, &cmd);
        assert!(
            line.starts_with("proot-distro login debian -- bash -lc '"),
            "{line}"
        );
        // An empty prefix sends the command as it is.
        let mut surya = h.clone();
        surya.shell = String::new();
        // With no prefix the line still runs under a POSIX shell, whatever the login shell is.
        assert_eq!(remote_line(&surya, "echo hi"), "sh -c 'echo hi'");
        let mut abs = h.clone();
        abs.work_root = "/srv/work".into();
        assert_eq!(run_dir_expr(&abs, "x"), "'/srv/work'/'x'");
    }

    #[test]
    fn the_worker_is_fenced_and_its_home_is_not_the_login_one() {
        let cmd = run_cmd(&s20(), "la-r001-x", "efficient", 900);
        // The answer of a run that was never fenced is a claim about the owner's branch from a
        // machine that has no business making it, so the fence is part of the line itself.
        assert!(cmd.contains("--permission-mode 'dont_ask'"), "{cmd}");
        assert!(
            cmd.contains("--tools 'Read,Grep,Glob,Edit,Write,Bash'"),
            "{cmd}"
        );
        assert!(!cmd.contains("dangerously-skip-permissions"), "{cmd}");
        // Qoder sees a home of its own: the login home holds ~/.ssh, ~/.config/gh and
        // ~/.cargo/credentials, and Bash can read whatever HOME points at.
        assert!(cmd.contains(r#"h="$d/.home""#), "{cmd}");
        assert!(cmd.contains(r#"HOME="$h""#), "{cmd}");
        // What the worker does need goes in by name, and nothing else.
        assert!(cmd.contains(".qoder"), "{cmd}");
        assert!(cmd.contains("qoder-lane"), "{cmd}");
        for private in [".ssh", "config/gh", "credentials"] {
            assert!(!cmd.contains(private), "{private}: {cmd}");
        }
        // The brief goes to a file, because a background command of a POSIX shell with no job
        // control reads /dev/null instead.
        assert!(cmd.contains(r#"cat > "$d/spec.in""#), "{cmd}");
        assert!(cmd.contains(r#"< "$d/spec.in""#), "{cmd}");
        // The pid is written while the run goes on, and the line waits for it.
        assert!(cmd.contains(r#"pid=$!; echo "$pid" > "$d/pid""#), "{cmd}");
        assert!(cmd.contains(r#"wait "$pid""#), "{cmd}");
    }

    #[test]
    fn the_info_report_is_framed_and_only_the_frame_is_believed() {
        let info = info_cmd(&s20(), "la-r1-x", "work");
        assert!(info.contains("echo LUCINA-INFO-BEGIN;"), "{info}");
        assert!(info.contains("; echo LUCINA-INFO-END"), "{info}");
        let report = "ws yes\nhead abc\ndirty 0\nexit 3\nLUCINA-OK";
        let framed = format!("LUCINA-INFO-BEGIN\n{report}\nLUCINA-INFO-END\n");
        assert_eq!(
            parse_info(&framed).unwrap(),
            RemoteInfo {
                ws: true,
                head: Some("abc".into()),
                dirty: 0,
                exit: RemoteExit::Code(3),
                branch: None,
            }
        );
        // A login banner that claims the run is alive is read as what it is: noise around the
        // frame. The last frame wins, which is the one the command printed.
        let noise = "Welcome to Termux\nbranch main\nhead deadbeef\nexit 0\nLUCINA-OK\n";
        let lied = format!("{noise}motd says hi\n{framed}");
        let i = parse_info(&lied).unwrap();
        assert_eq!(i.exit, RemoteExit::Code(3));
        assert_eq!(i.branch, None);
        assert_eq!(i.head.as_deref(), Some("abc"));
        // Nothing framed, or framed and cut before its end: nothing is believed.
        assert_eq!(
            parse_info("ws yes\nhead abc\ndirty 0\nexit 0\nLUCINA-OK\n"),
            None
        );
        assert_eq!(parse_info("LUCINA-INFO-BEGIN\nws yes\nhead abc\n"), None);
        assert_eq!(parse_info("LUCINA-INFO-BEGIN\nLUCINA-INFO-END\n"), None);
    }

    #[test]
    fn what_a_host_says_about_its_disk_and_what_it_threw_away() {
        let h = s20();
        let c = space_cmd(&h);
        assert!(c.contains("mkdir -p '/root/lucina-work'"), "{c}");
        assert!(c.contains("df -Pk '/root/lucina-work'"), "{c}");
        // df prints a header, and the numbers are 1024-byte blocks.
        let df = "Filesystem     1024-blocks      Used Available Capacity Mounted on\n\
                  /dev/sda1   12247900 10005012 1577436  87% /\n";
        assert_eq!(parse_space(df), Some(1_577_436));
        assert_eq!(parse_space(""), None);
        assert_eq!(parse_space("Filesystem     1024-blocks\n"), None);
        assert_eq!(
            parse_space("df: /root/x: No such file or directory\n"),
            None
        );
        assert_eq!(parse_space("/dev/sda1 1 2 notanumber 4% /\n"), None);

        let g = gc_cmd(&h, 1440, &["la-r1-x".to_string(), "la-r2-y".to_string()]);
        assert!(g.contains("set -f"), "{g}");
        assert!(g.contains("d='/root/lucina-work'"), "{g}");
        assert!(
            g.contains(r#"find "$d" -mindepth 1 -maxdepth 1 -type d -mmin +1440"#),
            "{g}"
        );
        // A live run is never removed, however old its directory looks.
        assert!(g.contains("set -- 'la-r1-x' 'la-r2-y'"), "{g}");
        assert!(g.contains("hit=1"), "{g}");
        assert!(g.contains("if [ \"$hit\" -eq 0 ]"), "{g}");
        assert!(g.contains("LUCINA-GC"), "{g}");
        // Nothing to keep is still a well-formed line.
        assert!(gc_cmd(&h, 60, &[]).contains("set -- ;"), "empty keep");
        assert_eq!(
            parse_gc("LUCINA-GC /root/lucina-work/la-r9-z\nLUCINA-OK\n"),
            Some(vec!["/root/lucina-work/la-r9-z".to_string()])
        );
        assert_eq!(parse_gc("LUCINA-OK\n"), Some(vec![]));
        // A host that did not finish is not reported as having cleaned anything.
        assert_eq!(parse_gc("LUCINA-GC /root/lucina-work/la-r9-z\n"), None);
    }

    #[test]
    fn ssh_never_asks_forwards_nothing_and_notices_a_silent_host() {
        let a = ssh_args(&s20());
        let mut want: Vec<String> = vec!["-a".into(), "-x".into()];
        for o in [
            "BatchMode=yes",
            "ConnectTimeout=5",
            "ServerAliveInterval=15",
            "ServerAliveCountMax=4",
            "ForwardAgent=no",
            "ForwardX11=no",
            "ClearAllForwardings=yes",
            "PermitLocalCommand=no",
            "ControlMaster=no",
            "ControlPath=none",
            "StrictHostKeyChecking=yes",
            "SendEnv=-*",
            "Tunnel=no",
        ] {
            want.push("-o".into());
            want.push(o.into());
        }
        want.push("s20".into());
        assert_eq!(a, want);
    }

    #[test]
    fn a_timeout_is_one_second_to_six_hours() {
        let h = s20();
        assert_eq!(check_timeout(None, &h), Ok(3600));
        assert_eq!(check_timeout(Some(1), &h), Ok(1));
        assert_eq!(check_timeout(Some(MAX_TIMEOUT_SECS), &h), Ok(21_600));
        for bad in [0, MAX_TIMEOUT_SECS + 1, u64::MAX] {
            let e = check_timeout(Some(bad), &h).unwrap_err();
            assert!(e.contains("timeout"), "{bad}: {e}");
        }
    }

    #[test]
    fn the_lines_that_read_and_bundle_the_run_name_the_pinned_branch() {
        let h = s20();
        let info = info_cmd(&h, "x", "work");
        assert!(info.contains("'refs/heads/work'"), "{info}");
        assert!(info.contains("symbolic-ref"), "{info}");
        let b = bundle_cmd(&h, "x", "abc", "work");
        assert!(b.contains("'refs/heads/work' '^abc'"), "{b}");
        assert!(!b.contains(" HEAD "), "{b}");
    }

    #[test]
    fn what_the_host_says_is_read() {
        let text =
            "LUCINA-INFO-BEGIN\nws yes\nhead abc123\ndirty 2\nexit 0\nLUCINA-OK\nLUCINA-INFO-END\n";
        assert_eq!(
            parse_info(text),
            Some(RemoteInfo {
                ws: true,
                head: Some("abc123".into()),
                dirty: 2,
                exit: RemoteExit::Code(0),
                branch: None,
            })
        );
        let on = "LUCINA-INFO-BEGIN\nws yes\nbranch work\nhead abc\ndirty 0\nexit 0\nLUCINA-OK\nLUCINA-INFO-END\n";
        assert_eq!(parse_info(on).unwrap().branch.as_deref(), Some("work"));
        let detached = "LUCINA-INFO-BEGIN\nws yes\nbranch \nhead abc\ndirty 0\nexit 0\nLUCINA-OK\nLUCINA-INFO-END\n";
        assert_eq!(parse_info(detached).unwrap().branch, None);
        let running = "LUCINA-INFO-BEGIN\nws yes\nhead abc\ndirty 0\nexit running\nLUCINA-OK\nLUCINA-INFO-END\n";
        assert_eq!(parse_info(running).unwrap().exit, RemoteExit::Running);
        let none =
            "LUCINA-INFO-BEGIN\nws no\nhead \ndirty 0\nexit none\nLUCINA-OK\nLUCINA-INFO-END\n";
        let i = parse_info(none).unwrap();
        assert!(!i.ws);
        assert_eq!(i.head, None);
        assert_eq!(i.exit, RemoteExit::Never);
        // Cut off before the marker: nothing is believed.
        assert_eq!(parse_info("LUCINA-INFO-BEGIN\nws yes\nhead abc\n"), None);
        assert_eq!(parse_rc("noise\nLUCINA-RC 3\n"), Some(3));
        assert_eq!(parse_rc("LUCINA-RC 0"), Some(0));
        assert_eq!(parse_rc("half a line"), None);
    }

    #[tokio::test]
    async fn the_probe_is_a_tcp_connect() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        assert!(probe(&addr, Duration::from_secs(2)).await);
        // The answer for a port nothing is listening on, taken on an address nobody can move a
        // listener onto. `drop(l)` and probing `addr` was the flake here: closing an ephemeral
        // listener returns that number to the pool, and `bind(0)` starts its search at a random
        // offset, so it hands the very same port straight back out (measured on this host: the
        // freed port came back among the next few binds). Another test of this binary holds or
        // rebinds ephemeral ports the same way (`providers::control::stub`, the port probes of
        // `terminals::scripts`), and so does the rest of the machine, so `probe` could find a live
        // listener at `addr` and answer true. Port 1 cannot be bound by an unprivileged process
        // (`ip_unprivileged_port_start` is 1024), so the connect is refused here the way it is
        // refused on a port whose listener just closed — and refused in microseconds, not on the
        // timeout, so this still says the probe is a TCP connect and not a request or a ping.
        assert!(!probe("127.0.0.1:1", Duration::from_secs(2)).await);
        assert!(!probe("not an address", Duration::from_secs(2)).await);
    }

    #[test]
    fn the_bundle_is_written_on_the_host_then_streamed_in_a_frame() {
        let h = s20();
        let b = bundle_cmd(&h, "x", "abc", "work");
        assert!(b.contains("back.bundle") && b.contains("sha256sum"), "{b}");
        assert!(b.contains("LUCINA-BUNDLE"), "{b}");
        let s = stream_cmd(&h, "x");
        assert!(
            s.contains("LUCINA-BEGIN") && s.contains("back.bundle"),
            "{s}"
        );
        assert_eq!(
            parse_bundle_header("motd\nLUCINA-BUNDLE 12 abc\n"),
            Some((12, "abc".to_string()))
        );
        assert_eq!(parse_bundle_header("LUCINA-BUNDLE x abc\n"), None);
        let over = format!("LUCINA-BUNDLE {} abc\n", MAX_BUNDLE_BYTES + 1);
        assert_eq!(parse_bundle_header(&over), None);
    }

    #[test]
    fn stray_output_around_the_bundle_does_not_get_into_it() {
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let payload = b"# v2 git bundle\nLUCINA-BEGIN\n\x00\x01binary".to_vec();
        let sha: String = Sha256::digest(&payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut raw = b"Welcome to Termux\nLUCINA-BEGIN\n".to_vec();
        raw.extend_from_slice(&payload);
        raw.extend_from_slice(b"logout\n");
        let (rawf, out) = (dir.path().join("raw"), dir.path().join("out"));
        std::fs::write(&rawf, &raw).unwrap();
        let n = payload.len() as u64;
        unframe(&rawf, &out, n, &sha).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), payload);
        // A wrong sum, a cut stream, or no marker at all: refused.
        assert!(unframe(&rawf, &out, n, &"0".repeat(64)).is_err());
        assert!(unframe(&rawf, &out, n + 100, &sha).is_err());
        std::fs::write(&rawf, &payload[..5]).unwrap();
        assert!(unframe(&rawf, &out, n, &sha).is_err());
    }

    #[test]
    fn the_stream_may_run_only_a_little_past_the_announced_size() {
        let cap = stream_cap(1000);
        assert_eq!(cap, 1000 + BEGIN.len() as u64 + (1 << 20));
        assert!(stream_cap(0) < 2 << 20);
    }

    #[test]
    fn a_host_says_which_needed_tools_it_lacks() {
        let c = tools_cmd();
        for t in ["timeout -k", "sha256sum", "wc"] {
            assert!(c.contains(t), "{t}: {c}");
        }
        // git builds the clone and the bundle; qodercli is the worker. A host without either
        // cannot take a job, and that has to be said before one is sent.
        assert!(c.contains("timeout sha256sum wc git qodercli"), "{c}");
        assert_eq!(parse_tools("LUCINA-OK\n"), Some(vec![]));
        assert_eq!(
            parse_tools("motd\nmissing sha256sum\nLUCINA-OK\n"),
            Some(vec!["sha256sum".to_string()])
        );
        assert_eq!(
            parse_tools("missing git\nmissing qodercli\nLUCINA-OK\n"),
            Some(vec!["git".to_string(), "qodercli".to_string()])
        );
        assert_eq!(parse_tools("missing wc\n"), None);
    }

    #[test]
    fn a_verify_timeout_is_one_second_to_six_hours() {
        let t = HostTable::parse("verify_timeout_secs = 30\n").unwrap();
        assert_eq!(t.verify_timeout_secs, Some(30));
        for bad in ["verify_timeout_secs = 0\n", "verify_timeout_secs = 21601\n"] {
            let e = HostTable::parse(bad).unwrap_err();
            assert!(e.contains("verify_timeout_secs"), "{bad}: {e}");
        }
    }
}
