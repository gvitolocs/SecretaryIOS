//! The hosts agentd may run Qoder work on besides nezopt (LA-C088): the table, the probe, and
//! the shell lines a remote run sends over ssh. The flow that uses them is in
//! [`crate::manager`] (`remote.rs`); the design note is `docs/design/agents-pipeline.md`.
//!
//! The table is `<state dir>/hosts.toml`, read once at start. No file is no remote hosts, and
//! agentd behaves exactly as it did before the table existed.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The file name in the state directory.
pub const FILE: &str = "hosts.toml";

/// One host a run may be placed on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub name: String,
    /// The ssh alias nezopt connects out with.
    pub ssh: String,
    /// `address:port` the TCP probe connects to.
    pub probe: String,
    /// What the command is run under on the host; empty runs it in the shell ssh gives.
    pub shell: String,
    /// Where the run directories go: absolute, or `~/…`.
    pub work_root: String,
    pub max_runs: u32,
    pub cargo_jobs: u32,
    /// The run's timeout when the start names none.
    pub timeout_secs: u64,
}

/// The whole table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostTable {
    pub hosts: Vec<Host>,
    /// The command line the verify of a remote run is run under on nezopt (the fenced path);
    /// empty: a remote run with a verify is refused.
    pub verify_runner: Vec<String>,
}

impl HostTable {
    pub fn parse(_text: &str) -> Result<HostTable, String> {
        Err("not yet".into())
    }

    pub fn load(_path: &Path) -> Result<HostTable, String> {
        Ok(HostTable::default())
    }

    pub fn get(&self, name: &str) -> Option<&Host> {
        self.hosts.iter().find(|h| h.name == name)
    }
}

/// Whether a TCP connection to `addr` opens within `limit`.
pub async fn probe(_addr: &str, _limit: Duration) -> bool {
    false
}

/// `s` as one shell word.
pub fn sq(s: &str) -> String {
    s.to_string()
}

/// The model Qoder is called with for a lane model.
pub fn qoder_model(_lane_model: Option<&str>) -> String {
    String::new()
}

/// The arguments of the Qoder call, after `qodercli`.
pub fn qoder_args(_model: &str) -> Vec<String> {
    Vec::new()
}

/// The arguments of `ssh` before the remote line.
pub fn ssh_args(_host: &Host) -> Vec<String> {
    Vec::new()
}

/// The line ssh runs on the host: the command under the host's shell prefix.
pub fn remote_line(_host: &Host, _cmd: &str) -> String {
    String::new()
}

/// The run directory of job `id` on the host, as a shell expression.
pub fn run_dir_expr(_host: &Host, _id: &str) -> String {
    String::new()
}

/// Takes the bundle on stdin and clones `branch` of it into `<run dir>/ws`.
pub fn receive_cmd(_host: &Host, _id: &str, _branch: &str) -> String {
    String::new()
}

/// Runs Qoder in `<run dir>/ws` with the spec on stdin; prints `LUCINA-RC <code>` at the end.
pub fn run_cmd(_host: &Host, _id: &str, _model: &str, _timeout: u64) -> String {
    String::new()
}

/// Prints what the run directory holds (see [`parse_info`]).
pub fn info_cmd(_host: &Host, _id: &str) -> String {
    String::new()
}

/// Writes a bundle of the commits after `base` to stdout.
pub fn bundle_cmd(_host: &Host, _id: &str, _base: &str) -> String {
    String::new()
}

/// Removes the run directory.
pub fn remove_cmd(_host: &Host, _id: &str) -> String {
    String::new()
}

/// What the run directory on the host holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteInfo {
    /// The clone is there.
    pub ws: bool,
    pub head: Option<String>,
    pub dirty: u64,
    pub exit: RemoteExit,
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

/// Reads what [`info_cmd`] printed; `None` when the end marker is missing.
pub fn parse_info(_text: &str) -> Option<RemoteInfo> {
    None
}

/// The code of a finished run call: `LUCINA-RC <n>` in its output, `None` without it (the
/// connection went before the end).
pub fn parse_rc(_text: &str) -> Option<i32> {
    None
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

    #[test]
    fn the_two_real_hosts_read_with_their_defaults() {
        let t = HostTable::parse(FIXTURE).unwrap();
        assert_eq!(t.hosts.len(), 2);
        assert_eq!(
            t.get("s20"),
            Some(&Host {
                name: "s20".into(),
                ssh: "s20".into(),
                probe: "100.89.7.91:8022".into(),
                shell: "proot-distro login debian -- bash -lc".into(),
                work_root: "~/lucina-work".into(),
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
    fn a_host_that_cannot_be_used_safely_is_refused() {
        let base = |extra: &str| {
            format!("[hosts.h]\nssh = \"h\"\nprobe = \"h:22\"\nwork_root = \"/w\"\n{extra}")
        };
        assert!(HostTable::parse(&base("")).is_ok());
        for (text, why) in [
            (base("max_runs = 0"), "max_runs"),
            (base("cargo_jobs = 0"), "cargo_jobs"),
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
                "[hosts.\"S 20\"]\nssh = \"h\"\nprobe = \"h:22\"\nwork_root = \"/w\"\n".to_string(),
                "name",
            ),
        ] {
            let e = HostTable::parse(&text).unwrap_err();
            assert!(e.contains(why), "{why}: {e}");
        }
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
        assert_eq!(qoder_model(None), "efficient");
        assert_eq!(qoder_model(Some("")), "efficient");
        assert_eq!(qoder_model(Some("ultimate")), "ultimate");
        let a = qoder_args("efficient");
        let want: Vec<String> = [
            "-p",
            "-m",
            "efficient",
            "--output-format",
            "json",
            "--dangerously-skip-permissions",
            "--disallowed-tools",
            "TaskCreate",
            "--disallowed-tools",
            "TaskUpdate",
            "--disallowed-tools",
            "TaskList",
            "--disallowed-tools",
            "TaskGet",
            "--disallowed-tools",
            "TodoWrite",
            "--settings",
            r#"{"autoMemoryEnabled":false,"autoMemoryUserScopeEnabled":false,"dream":{"enabled":false}}"#,
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(a, want);
    }

    #[test]
    fn the_run_line_has_the_jobs_the_nice_and_the_timeout() {
        let h = s20();
        let cmd = run_cmd(&h, "la-r001-x", "efficient", 900);
        assert!(
            cmd.contains("CARGO_BUILD_JOBS=1 nice -n 10 timeout 900 qodercli -p -m 'efficient'"),
            "{cmd}"
        );
        assert!(cmd.contains("'TodoWrite'"), "{cmd}");
        assert!(cmd.contains("LUCINA-RC"), "{cmd}");
        assert!(cmd.contains("is_error"), "{cmd}");
        // The run directory is under the work root, the home spelled so the shell expands it.
        assert!(
            cmd.contains(r#""$HOME"/'lucina-work'/'la-r001-x'"#),
            "{cmd}"
        );
        let line = remote_line(&h, &cmd);
        assert!(
            line.starts_with("proot-distro login debian -- bash -lc '"),
            "{line}"
        );
        // An empty prefix sends the command as it is.
        let mut surya = h.clone();
        surya.shell = String::new();
        assert_eq!(remote_line(&surya, "echo hi"), "echo hi");
        let mut abs = h.clone();
        abs.work_root = "/srv/work".into();
        assert_eq!(run_dir_expr(&abs, "x"), "'/srv/work'/'x'");
    }

    #[test]
    fn ssh_never_asks_and_notices_a_silent_host() {
        let a = ssh_args(&s20());
        assert!(a.contains(&"BatchMode=yes".to_string()), "{a:?}");
        assert!(
            a.iter().any(|x| x.starts_with("ServerAliveInterval=")),
            "{a:?}"
        );
        assert!(a.iter().any(|x| x.starts_with("ConnectTimeout=")), "{a:?}");
        assert_eq!(a.last().map(String::as_str), Some("s20"));
    }

    #[test]
    fn what_the_host_says_is_read() {
        let text = "ws yes\nhead abc123\ndirty 2\nexit 0\nLUCINA-OK\n";
        assert_eq!(
            parse_info(text),
            Some(RemoteInfo {
                ws: true,
                head: Some("abc123".into()),
                dirty: 2,
                exit: RemoteExit::Code(0),
            })
        );
        let running = "ws yes\nhead abc\ndirty 0\nexit running\nLUCINA-OK\n";
        assert_eq!(parse_info(running).unwrap().exit, RemoteExit::Running);
        let none = "ws no\nhead \ndirty 0\nexit none\nLUCINA-OK\n";
        let i = parse_info(none).unwrap();
        assert!(!i.ws);
        assert_eq!(i.head, None);
        assert_eq!(i.exit, RemoteExit::Never);
        // Cut off before the marker: nothing is believed.
        assert_eq!(parse_info("ws yes\nhead abc\n"), None);
        assert_eq!(parse_rc("noise\nLUCINA-RC 3\n"), Some(3));
        assert_eq!(parse_rc("LUCINA-RC 0"), Some(0));
        assert_eq!(parse_rc("half a line"), None);
    }

    #[tokio::test]
    async fn the_probe_is_a_tcp_connect() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        assert!(probe(&addr, Duration::from_secs(2)).await);
        drop(l);
        assert!(!probe(&addr, Duration::from_secs(2)).await);
        assert!(!probe("not an address", Duration::from_secs(2)).await);
    }
}
