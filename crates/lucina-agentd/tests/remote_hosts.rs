//! `lagent work start --host` end to end (LA-C088): a real daemon, a host table, and stand-ins
//! for everything that would leave this machine. `ssh` runs the remote line here with `sh -c`
//! (and drops a Qoder call when `ssh-drop` exists; it answers the question about its free room
//! from `ssh-low-space` and `ssh-no-space`); `gitleaks` exits 1 when `gitleaks-find` exists, or
//! when `gitleaks-back` exists and it is the commits coming back that are being read; `diffgate`
//! refuses with two rules when the daemon is pointed at it; `qodercli` records its arguments,
//! stdin, home and `CARGO_BUILD_JOBS` and makes one commit (or a dirty file with `qoder-dirty`, or
//! waits for `qoder-go` with `qoder-slow`); `lane` records `run` and answers `status` with a
//! running status. The host is "online" while the test holds a listener on its probe port.

mod common;

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::{Daemon, Run};
use serde_json::Value;

const SSH: &str = r#"#!/bin/sh
D="${0%/*}"
printf '%s\n' "$@" > "$D/ssh.args"
env > "$D/ssh.env"
while [ $# -gt 0 ]; do
  case "$1" in
    -o) shift 2 ;;
    -*) shift ;;
    *) break ;;
  esac
done
alias="$1"
shift
printf '%s %s\n' "$alias" "$*" >> "$D/ssh.log"
if [ -f "$D/ssh-drop" ]; then
  case "$*" in *"command -v"*) ;; *qodercli*) cat > /dev/null; exit 255 ;; esac
fi
# A run call that floods stdout past what agentd keeps (16 MiB).
if [ -f "$D/ssh-flood-run" ]; then
  case "$*" in *"command -v"*) ;; *qodercli*) cat > /dev/null; head -c 17000000 /dev/zero; exit 0 ;; esac
fi
# A host whose shell hangs on the question about its tools.
case "$*" in *"command -v"*)
  n=0
  while [ -f "$D/ssh-slow-tools" ] && [ -d "$D" ] && [ "$n" -lt 300 ]; do sleep 0.1; n=$((n + 1)); done
  ;;
esac
# The question about the room its work root keeps: a full disk with ssh-low-space, and a host that
# says nothing at all with ssh-no-space.
case "$*" in *"df -Pk"*)
  if [ -f "$D/ssh-no-space" ]; then exit 0; fi
  printf 'Filesystem     1024-blocks      Used Available Capacity Mounted on\n'
  if [ -f "$D/ssh-low-space" ]; then
    printf '/dev/sda1     12247900  12246876      1024  100%% /\n'
  else
    printf '/dev/sda1     12247900  10005012   2242888   82%% /\n'
  fi
  exit 0
  ;;
esac
# A host that is slow to say what its run directory holds, until the test lets it go; with
# ssh-slow-info-once only for the first call that asks.
case "$*" in *symbolic-ref*)
  if mv "$D/ssh-slow-info-once" "$D/ssh-slow-info-taken" 2>/dev/null; then
    n=0
    while [ -f "$D/ssh-slow-info-taken" ] && [ -d "$D" ] && [ "$n" -lt 150 ]; do sleep 0.1; n=$((n + 1)); done
  fi
  n=0
  while [ -f "$D/ssh-slow-info" ] && [ "$n" -lt 150 ]; do sleep 0.1; n=$((n + 1)); done
  ;;
esac
# A login profile that talks on stdout, before whatever the command prints.
if [ -f "$D/ssh-motd" ]; then echo "Welcome to Termux"; fi
case "$*" in *LUCINA-BEGIN*)
  # A stream that breaks half way, or one that goes on past the bundle.
  if [ -f "$D/ssh-drop-stream" ]; then printf 'LUCINA-BEGIN\npartial'; exit 255; fi
  if [ -f "$D/ssh-fat-stream" ]; then sh -c "$*"; head -c 2200000 /dev/zero; exit 0; fi
  ;;
esac
# A host with only sh, timeout and wc: no sha256sum.
if [ -f "$D/ssh-no-sha256sum" ]; then exec env PATH="$D/nosha" /bin/sh -c "$*"; fi
exec sh -c "$*"
"#;

const GITLEAKS: &str = r#"#!/bin/sh
D="${0%/*}"
printf '%s\n' "$@" > "$D/gitleaks.$1.args"
if [ "$1" = dir ]; then
  for last in "$@"; do :; done
  cat "$last" > "$D/gitleaks.dir.content"
  if [ -f "$D/gitleaks-find-spec" ]; then echo "1 leak found" >&2; exit 1; fi
  exit 0
fi
# What comes back off a host is scanned into its own report: gitleaks-back refuses only that one.
case "$*" in
  *gitleaks-back.json*)
    if [ -f "$D/gitleaks-back" ]; then
      rep=""
      prev=""
      for a in "$@"; do
        if [ "$prev" = "--report-path" ]; then rep="$a"; fi
        prev="$a"
      done
      printf '[{"File":"src/came-back.rs","Secret":"hunter2"}]\n' > "$rep"
      echo "1 leak found" >&2
      exit 1
    fi
    ;;
esac
if [ -f "$D/gitleaks-find" ]; then echo "1 leak found" >&2; exit 1; fi
exit 0
"#;

const QODER: &str = r#"#!/bin/sh
D="${0%/*}"
printf '%s\n' "$@" > "$D/qoder.args"
cat > "$D/qoder.stdin"
printf 'CARGO_BUILD_JOBS=%s\n' "$CARGO_BUILD_JOBS" > "$D/qoder.env"
pwd > "$D/qoder.pwd"
printf '%s\n' "$HOME" > "$D/qoder.home"
ls -a "$HOME" > "$D/qoder.home.ls" 2>&1
if [ -f "$D/qoder-slow" ]; then
  n=0
  while [ ! -f "$D/qoder-go" ] && [ -d "$D" ] && [ "$n" -lt 300 ]; do sleep 0.1; n=$((n + 1)); done
  [ -d "$D" ] || exit 1
fi
if [ -f "$D/qoder-dirty" ]; then
  echo half > dirty.txt
  echo '{"is_error":false,"result":"half"}'
  exit 0
fi
echo done > report.md
git add report.md
git -c user.name=q -c user.email=q@q commit -q -m "remote work"
echo '{"is_error":false,"result":"ok"}'
"#;

const LANE: &str = r#"#!/bin/sh
D="${0%/*}"
cmd="$1"
shift
case "$cmd" in
run)
  id=""
  prev=""
  for a in "$@"; do
    if [ "$prev" = "--id" ]; then id="$a"; fi
    prev="$a"
  done
  printf '%s\n' "$@" > "$D/$id.lane-args.tmp" && mv "$D/$id.lane-args.tmp" "$D/$id.lane-args"
  cat > "$D/$id.lane-stdin.tmp" && mv "$D/$id.lane-stdin.tmp" "$D/$id.lane-stdin"
  echo "$id"
  ;;
status)
  if [ -f "$D/$1.lane-args" ]; then
    printf '{"id":"%s","state":"running","owner":"LA","queue_position":null,"workspace":"/w","final_lane":"qoder","model":null,"attempts":[],"verify":null,"dirty_files":[],"note":null,"updated":"2026-12-02T10:00:00Z"}\n' "$1"
  else
    exit 2
  fi
  ;;
ls) ;;
*) exit 64 ;;
esac
"#;

const LANES: &str = r#"
[lanes.qoder]
kind = "command"
model = "auto-free"
[lanes.zen]
kind = "command"
[categories]
deep = ["qoder"]
"#;

/// The owner's gate, as the daemon's inbound half calls it: it records its arguments and refuses,
/// naming the rules and a line of the diff it looked at (which is what must not reach the note).
const DIFFGATE: &str = r#"#!/bin/sh
D="${0%/*}"
printf '%s\n' "$@" > "$D/diffgate.args"
echo '{"refusals":[{"rule":"no-secrets","file":"src/came-back.rs","line":"let key = \"hunter2\";"},{"rule":"no-toml-secrets","file":"Cargo.toml"}]}'
exit 1
"#;

/// The daemon, stopped through its own child handle on drop: inside a lane the `kill` tool the
/// shared guard uses is refused (HOST-08), and the guard would then wait for a daemon that
/// never ends. Only this test's own daemon process is signalled.
struct Agentd {
    d: Daemon,
    env: Vec<(&'static str, String)>,
}

impl std::ops::Deref for Agentd {
    type Target = Daemon;

    fn deref(&self) -> &Daemon {
        &self.d
    }
}

impl Agentd {
    fn stop(&mut self) {
        if let Some(mut child) = self.d.guard.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// The daemon goes away without a word (SIGKILL) and comes back on the same state.
    fn restart(&mut self) {
        self.stop();
        let _ = std::fs::remove_file(self.d.socket());
        self.d.guard = common::spawn_daemon_env(self.d.dir.path(), &self.env);
        self.wait_hosts_known();
    }

    /// Waits until agentd knows, for every host, whether it has the tools a run needs, or that
    /// it is offline: a start only reads that answer, it never asks the host itself.
    fn wait_hosts_known(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let list = json(self, &["work", "ls"]);
            let hosts = list["hosts"].as_array().cloned().unwrap_or_default();
            if hosts
                .iter()
                .all(|h| h["online"] == false || !h["tools"].is_null())
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the hosts never got known: {list}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Agentd {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Fixture {
    root: tempfile::TempDir,
    /// Held while the host is online.
    listener: Option<TcpListener>,
    port: u16,
}

impl Fixture {
    fn new(max_runs: u32) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        common::write_exec(&bin.join("ssh"), SSH);
        common::write_exec(&bin.join("gitleaks"), GITLEAKS);
        common::write_exec(&bin.join("qodercli"), QODER);
        common::write_exec(&bin.join("lane"), LANE);
        common::write_exec(&bin.join("diffgate"), DIFFGATE);
        // What a host without sha256sum has on its PATH. `git` and `qodercli` are there: the point
        // of this fixture is the one tool it lacks, so the answer must name only sha256sum.
        let nosha = bin.join("nosha");
        std::fs::create_dir_all(&nosha).unwrap();
        for tool in ["sh", "timeout", "wc", "git"] {
            let real = ["/usr/bin", "/bin"]
                .iter()
                .map(|d| Path::new(d).join(tool))
                .find(|p| p.is_file())
                .unwrap_or_else(|| panic!("no {tool} on this host"));
            std::os::unix::fs::symlink(real, nosha.join(tool)).unwrap();
        }
        std::os::unix::fs::symlink(bin.join("qodercli"), nosha.join("qodercli")).unwrap();
        std::fs::write(root.path().join("chains.toml"), LANES).unwrap();
        std::fs::write(root.path().join("spec.md"), "Write the report.\n").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hosts = format!(
            "[hosts.s20]\nssh = \"s20\"\nprobe = \"127.0.0.1:{port}\"\nshell = \"\"\nwork_root = \"{}\"\nmax_runs = {max_runs}\n",
            root.path().join("s20").display()
        );
        std::fs::write(root.path().join("hosts.toml"), hosts).unwrap();
        Fixture {
            root,
            listener: Some(listener),
            port,
        }
    }

    fn bin(&self) -> PathBuf {
        self.root.path().join("bin")
    }

    fn touch(&self, name: &str) {
        std::fs::write(self.bin().join(name), "").unwrap();
    }

    fn offline(&mut self) {
        self.listener = None;
    }

    /// Top-level keys of the host table, ahead of the host's own table.
    fn with_top(&self, top: &str) {
        let p = self.root.path().join("hosts.toml");
        let rest = read(&p);
        std::fs::write(p, format!("{top}\n{rest}")).unwrap();
    }

    fn daemon(&self) -> Agentd {
        self.daemon_with(&[])
    }

    /// A daemon a test talks to before it knows its hosts' tools.
    fn daemon_unwaited_with(&self, extra: &[(&'static str, String)]) -> Agentd {
        let bin = self.bin();
        let p = |name: &str| bin.join(name).display().to_string();
        let mut env = vec![
            // The owner's agent socket: it must never reach ssh.
            ("SSH_AUTH_SOCK", "/nonexistent/agent.sock".to_string()),
            ("LUCINA_AGENTD_LANE", p("lane")),
            ("LUCINA_AGENTD_SSH", p("ssh")),
            ("LUCINA_AGENTD_GITLEAKS", p("gitleaks")),
            (
                "LUCINA_AGENTD_HOSTS",
                self.root.path().join("hosts.toml").display().to_string(),
            ),
            ("LUCINA_AGENTD_WORK_POLL_SECS", "1".to_string()),
            ("LUCINA_AGENTD_WORK_SCOPE", "off".to_string()),
            // Both of the two questions agentd asks of its own accord are off by default here: a
            // test about the room a host has turns the disk check back on, and one about the gate
            // points LUCINA_AGENTD_DIFFGATE at a stand-in.
            ("LUCINA_AGENTD_WORK_MIN_FREE_KIB", "0".to_string()),
            ("LUCINA_AGENTD_DIFFGATE", "off".to_string()),
            (
                "LANE_CONFIG",
                self.root.path().join("chains.toml").display().to_string(),
            ),
            ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
        ];
        env.extend(extra.iter().cloned());
        Agentd {
            d: Daemon::start_with_env(&env),
            env,
        }
    }

    fn daemon_with(&self, extra: &[(&'static str, String)]) -> Agentd {
        let d = self.daemon_unwaited_with(extra);
        d.wait_hosts_known();
        d
    }

    /// A git repository on branch `work`, with one commit.
    fn repo(&self) -> String {
        let dir = self.root.path().join("ws");
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "work"]);
        std::fs::write(dir.join("README"), "repo\n").unwrap();
        git(&dir, &["add", "."]);
        git(
            &dir,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        dir.display().to_string()
    }

    fn remote_dir(&self, id: &str) -> PathBuf {
        self.root.path().join("s20").join(id)
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn lagent(d: &Daemon, args: &[&str]) -> Run {
    common::run(
        Command::new(common::LAGENT)
            .args(args)
            .env("LUCINA_AGENTD_SOCKET", d.socket())
            .env_remove("LAGENT_SESSION")
            .env_remove("CLAUDE_CODE_HOST_SESSION_ID")
            .env_remove("CLAUDE_CODE_SESSION_ID"),
    )
}

fn json(d: &Daemon, args: &[&str]) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    let r = lagent(d, &a);
    assert_eq!(r.code, 0, "lagent {args:?}: {} {}", r.stdout, r.stderr);
    serde_json::from_str(&r.stdout).unwrap_or_else(|e| panic!("lagent {args:?}: {e}: {}", r.stdout))
}

fn change(d: &Daemon) -> String {
    let _ = lagent(d, &["id", "lead", "add", "LA", "a test lead"]);
    json(
        d,
        &["id", "new", "change", "--lead", "LA", "--title", "a change"],
    )["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn start_args<'a>(f: &'a Fixture, ws: &'a str, change: &'a str, spec: &'a str) -> Vec<&'a str> {
    let _ = f;
    vec![
        "work",
        "start",
        "--lead",
        "LA",
        "--change",
        change,
        "--workspace",
        ws,
        "--spec",
        spec,
        "--cost",
        "build",
    ]
}

fn start(d: &Daemon, f: &Fixture, ws: &str, extra: &[&str]) -> Value {
    let c = change(d);
    let spec = f.root.path().join("spec.md").display().to_string();
    let mut a = start_args(f, ws, &c, &spec);
    a.extend_from_slice(extra);
    json(d, &a)
}

fn show(d: &Daemon, id: &str) -> Value {
    json(d, &["work", "show", id])
}

fn wait_state(d: &Daemon, id: &str, state: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let job = show(d, id);
        if job["state"] == state {
            return job;
        }
        assert!(Instant::now() < deadline, "waiting for {state}: {job}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Nothing of the run went to the host. The ssh calls agentd makes on its own accord are allowed:
/// which tools the host has (`command -v`), how much room its work root keeps (`df -Pk`) and the
/// sweep of what a day of runs left behind (`LUCINA-GC`). The bundle, the spec and the Qoder call
/// are not: none of them contain these words.
fn assert_nothing_sent(f: &Fixture) {
    let log = std::fs::read_to_string(f.bin().join("ssh.log")).unwrap_or_default();
    assert!(
        log.lines()
            .all(|l| l.contains("command -v") || l.contains("df -Pk") || l.contains("LUCINA-GC")),
        "{log}"
    );
}

/// Waits for a file a stand-in writes while it starts: a resume with `--here` answers as soon as
/// the run is moved, so what its start leaves behind arrives a moment later.
fn wait_file(p: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !p.exists() {
        assert!(Instant::now() < deadline, "{} never appeared", p.display());
        std::thread::sleep(Duration::from_millis(50));
    }
    read(p)
}

/// Waits until the stand-in `lane` recorded the run's arguments.
fn wait_lane_args(f: &Fixture, id: &str) -> String {
    wait_file(&f.bin().join(format!("{id}.lane-args")))
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

#[test]
fn a_run_on_an_online_host_comes_back_as_commits_on_nezopt() {
    let f = Fixture::new(2);
    let d = f.daemon();
    let ws = f.repo();
    let base = git(Path::new(&ws), &["rev-parse", "HEAD"]);
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap().to_string();
    assert_eq!(job["host"], "s20", "{job}");
    let done = wait_state(&d, &id, "done");
    assert_eq!(done["empty"], false, "{done}");
    // The commit came back into the nezopt worktree, on its branch.
    let head = git(Path::new(&ws), &["rev-parse", "HEAD"]);
    assert_ne!(head, base);
    assert_eq!(done["afterHead"], head.as_str(), "{done}");
    assert_eq!(read(&Path::new(&ws).join("report.md")), "done\n");
    assert_eq!(
        git(Path::new(&ws), &["rev-parse", "--abbrev-ref", "HEAD"]),
        "work"
    );
    // The Qoder call is the wrapper's, with the lane's model resolved, the jobs cap and the spec.
    let args = read(&f.bin().join("qoder.args"));
    assert!(
        args.starts_with("-p\n-m\nefficient\n--output-format\njson\n"),
        "{args}"
    );
    assert_eq!(read(&f.bin().join("qoder.env")), "CARGO_BUILD_JOBS=1\n");
    assert!(read(&f.bin().join("qoder.stdin")).ends_with("Write the report.\n"));
    // It ran in a fresh clone under the host's work root, which is gone after the fetch.
    let pwd = read(&f.bin().join("qoder.pwd"));
    assert!(pwd.trim().ends_with(&format!("s20/{id}/ws")), "{pwd}");
    assert!(!f.remote_dir(&id).exists(), "the remote directory stays");
    // What went was read whole (a bundle of it is a history with no base to cut at), and what came
    // back was read over the range the host added: the git scan standing here is that second one.
    let args = read(&f.bin().join("gitleaks.git.args"));
    assert!(args.contains(&format!("--log-opts={base}..")), "{args}");
    // The spec was scanned as the exact bytes Qoder got, before anything went.
    assert_eq!(
        read(&f.bin().join("gitleaks.dir.content")),
        read(&f.bin().join("qoder.stdin"))
    );
    // ssh forwards nothing and never sees the agent socket.
    let ssh_args = read(&f.bin().join("ssh.args"));
    assert!(ssh_args.starts_with("-a\n-x\n"), "{ssh_args}");
    assert!(ssh_args.contains("ForwardAgent=no\n"), "{ssh_args}");
    assert!(
        ssh_args.contains("-o\nSendEnv=-*\n-o\nTunnel=no\n"),
        "{ssh_args}"
    );
    let ssh_env = read(&f.bin().join("ssh.env"));
    assert!(!ssh_env.contains("SSH_AUTH_SOCK"), "{ssh_env}");
    // The branch the run was started on is pinned on the job.
    assert_eq!(done["branch"], "work", "{done}");
    // The run's ids row says where it ran.
    let run = job["runId"].as_str().unwrap();
    let row = json(&d, &["id", "show", run]);
    assert_eq!(row["view"]["where"], "s20", "{row}");
    // TC-C038, finding 9: and its row of the start names the lane the run was given, which is the word the
    // argv above carries, and not the word the lane file held. `auto-free` is the wrapper's name for the
    // free lane and no `qodercli` has a model by that name: a row saying it is a ledger that reports a
    // lane which never answered, in the place the owner looks to see whether a paid lane ran.
    let started = &row["rows"].as_array().unwrap()[0];
    assert_eq!(started["state"], "started", "{row}");
    assert_eq!(started["model"], "efficient", "{row}");
    assert_eq!(started["by"], "qoder efficient", "{row}");
    // ls prints the host of the run and the host's own line.
    let ls = lagent(&d, &["work", "ls"]);
    assert_eq!(ls.code, 0, "{}", ls.stderr);
    assert!(ls.stdout.contains("WHERE"), "{}", ls.stdout);
    assert!(ls.stdout.contains("host s20: online"), "{}", ls.stdout);
    let list = json(&d, &["work", "ls"]);
    assert_eq!(list["hosts"][0]["name"], "s20", "{list}");
    assert_eq!(list["hosts"][0]["online"], true, "{list}");
    assert!(list["hosts"][0]["probedAt"].is_string(), "{list}");
}

#[test]
fn an_offline_host_runs_the_work_on_nezopt_through_lane() {
    let mut f = Fixture::new(2);
    f.offline();
    let d = f.daemon();
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap();
    assert!(job["host"].is_null(), "{job}");
    assert_eq!(job["note"], "s20 offline: ran on nezopt", "{job}");
    assert!(f.bin().join(format!("{id}.lane-args")).exists());
    assert!(!f.bin().join("ssh.log").exists(), "nothing was sent");
    let list = json(&d, &["work", "ls"]);
    assert_eq!(list["hosts"][0]["online"], false, "{list}");
    let _ = f.port;
}

#[test]
fn a_full_host_runs_the_next_work_on_nezopt() {
    let f = Fixture::new(1);
    f.touch("qoder-slow");
    let d = f.daemon();
    let ws = f.repo();
    let first = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let first_id = first["id"].as_str().unwrap().to_string();
    wait_state(&d, &first_id, "running");
    let second = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    assert!(second["host"].is_null(), "{second}");
    assert_eq!(
        second["note"], "s20 busy (1 of 1 runs): ran on nezopt",
        "{second}"
    );
    let ls = lagent(&d, &["work", "ls"]);
    assert!(ls.stdout.contains("1/1 runs"), "{}", ls.stdout);
    f.touch("qoder-go");
    wait_state(&d, &first_id, "done");
}

#[test]
fn only_qoder_goes_to_a_known_host() {
    let f = Fixture::new(2);
    let d = f.daemon();
    let ws = f.repo();
    let c = change(&d);
    let spec = f.root.path().join("spec.md").display().to_string();
    for (extra, want) in [
        (
            vec!["--lane", "zen", "--host", "s20"],
            "only the qoder lane",
        ),
        (
            vec!["--chain", "deep", "--host", "s20"],
            "only the qoder lane",
        ),
        (
            vec!["--lane", "qoder", "--host", "mars"],
            "no host \"mars\"",
        ),
        (
            vec!["--lane", "qoder", "--host", "s20", "--verify", "true"],
            "verify",
        ),
    ] {
        let mut a = start_args(&f, &ws, &c, &spec);
        a.extend_from_slice(&extra);
        let r = lagent(&d, &a);
        assert_ne!(r.code, 0, "{extra:?}: {}", r.stdout);
        assert!(r.stderr.contains(want), "{extra:?}: {}", r.stderr);
    }
}

#[test]
fn a_finding_in_the_bundle_stops_the_send() {
    let f = Fixture::new(2);
    f.touch("gitleaks-find");
    let d = f.daemon();
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap();
    let failed = wait_state(&d, id, "failed");
    let note = failed["note"].as_str().unwrap_or_default();
    assert!(note.contains("gitleaks"), "{failed}");
    assert_nothing_sent(&f);
}

#[test]
fn a_dirty_end_is_ended_dirty_and_the_remote_directory_stays() {
    let f = Fixture::new(2);
    f.touch("qoder-dirty");
    let d = f.daemon();
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap();
    let end = wait_state(&d, id, "ended_dirty");
    assert_eq!(end["dirtyFiles"], 1, "{end}");
    // The note names the directory that stays, not an empty path.
    let note = end["note"].as_str().unwrap_or_default();
    assert!(
        note.contains(&format!("stays: {}", f.remote_dir(id).display())),
        "{end}"
    );
    assert!(f.remote_dir(id).join("ws/dirty.txt").exists());
}

#[test]
fn a_host_that_drops_mid_run_suspends_the_run_and_resume_finishes_it() {
    let f = Fixture::new(2);
    f.touch("ssh-drop");
    let d = f.daemon();
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap().to_string();
    let sus = wait_state(&d, &id, "suspended");
    assert_eq!(sus["host"], "s20", "{sus}");
    assert!(
        sus["remoteDir"].as_str().unwrap_or_default().ends_with(&id),
        "{sus}"
    );
    // Resumable, not failed: wait ends with its own code.
    let w = lagent(&d, &["work", "wait", &id, "--timeout", "1"]);
    assert_eq!(w.code, 11, "{}", w.stdout);
    std::fs::remove_file(f.bin().join("ssh-drop")).unwrap();
    let r = lagent(&d, &["work", "resume", &id]);
    assert_eq!(r.code, 0, "{} {}", r.stdout, r.stderr);
    let done = wait_state(&d, &id, "done");
    assert_eq!(done["host"], "s20", "{done}");
    assert!(Path::new(&ws).join("report.md").exists());
}

#[test]
fn resume_here_reruns_the_brief_on_nezopt_through_lane() {
    let mut f = Fixture::new(2);
    f.touch("ssh-drop");
    let d = f.daemon();
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap().to_string();
    wait_state(&d, &id, "suspended");
    // The host is gone too: a plain resume is refused, --here is not.
    f.offline();
    let r = lagent(&d, &["work", "resume", &id]);
    assert_ne!(r.code, 0);
    assert!(r.stderr.contains("s20 offline"), "{}", r.stderr);
    let r = lagent(&d, &["work", "resume", &id, "--here"]);
    assert_eq!(r.code, 0, "{} {}", r.stdout, r.stderr);
    let args = wait_lane_args(&f, &id);
    assert!(args.contains("--lane\nqoder\n"), "{args}");
    assert!(wait_file(&f.bin().join(format!("{id}.lane-stdin"))).contains("Write the report."));
    let job = show(&d, &id);
    assert!(job["host"].is_null(), "{job}");
    assert!(
        job["state"] == "starting" || job["state"] == "running",
        "{job}"
    );
}

#[test]
fn a_secret_in_the_spec_stops_the_send() {
    let f = Fixture::new(2);
    f.touch("gitleaks-find-spec");
    let d = f.daemon();
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap();
    let failed = wait_state(&d, id, "failed");
    let note = failed["note"].as_str().unwrap_or_default();
    assert!(
        note.contains("gitleaks") && note.contains("spec"),
        "{failed}"
    );
    // Neither the bundle nor the spec went anywhere.
    assert_nothing_sent(&f);
}

#[test]
fn a_timeout_outside_one_second_to_six_hours_is_refused() {
    let f = Fixture::new(2);
    let d = f.daemon();
    let ws = f.repo();
    let c = change(&d);
    let spec = f.root.path().join("spec.md").display().to_string();
    for t in ["0", "21601", "18446744073709551615"] {
        let mut a = start_args(&f, &ws, &c, &spec);
        a.extend_from_slice(&["--lane", "qoder", "--host", "s20", "--timeout", t]);
        let r = lagent(&d, &a);
        assert_ne!(r.code, 0, "{t}: {}", r.stdout);
        assert!(r.stderr.contains("timeout"), "{t}: {}", r.stderr);
    }
    assert_nothing_sent(&f);
}

/// A run that drops mid-run: suspended, with its clone on the host.
fn suspended_run(d: &Agentd, f: &Fixture, ws: &str) -> String {
    f.touch("ssh-drop");
    let job = start(d, f, ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap().to_string();
    wait_state(d, &id, "suspended");
    std::fs::remove_file(f.bin().join("ssh-drop")).unwrap();
    id
}

#[test]
fn two_resumes_at_once_take_the_run_up_once() {
    let f = Fixture::new(2);
    let d = f.daemon();
    let ws = f.repo();
    let id = suspended_run(&d, &f, &ws);
    f.touch("qoder-slow");
    let runs: Vec<Run> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..2)
            .map(|_| s.spawn(|| lagent(&d, &["work", "resume", &id])))
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let ok = runs.iter().filter(|r| r.code == 0).count();
    assert_eq!(
        ok,
        1,
        "{:?}",
        runs.iter().map(|r| &r.stderr).collect::<Vec<_>>()
    );
    let refused = runs.iter().find(|r| r.code != 0).unwrap();
    assert!(refused.stderr.contains("suspended"), "{}", refused.stderr);
    f.touch("qoder-go");
    wait_state(&d, &id, "done");
}

#[test]
fn resume_here_waits_for_a_qoder_that_still_runs_unless_forced() {
    let f = Fixture::new(2);
    let d = f.daemon();
    let ws = f.repo();
    let id = suspended_run(&d, &f, &ws);
    // The host says Qoder is still there: a live pid in the run directory.
    std::fs::write(
        f.remote_dir(&id).join("pid"),
        std::process::id().to_string(),
    )
    .unwrap();
    let r = lagent(&d, &["work", "resume", &id, "--here"]);
    assert_ne!(r.code, 0, "{}", r.stdout);
    assert!(r.stderr.contains("still running"), "{}", r.stderr);
    assert_eq!(show(&d, &id)["state"], "suspended");
    let r = lagent(&d, &["work", "resume", &id, "--here", "--force"]);
    assert_eq!(r.code, 0, "{} {}", r.stdout, r.stderr);
    wait_lane_args(&f, &id);
}

#[test]
fn a_suspended_run_still_holds_its_place_on_the_host() {
    let f = Fixture::new(1);
    let d = f.daemon();
    let ws = f.repo();
    suspended_run(&d, &f, &ws);
    let second = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    assert!(second["host"].is_null(), "{second}");
    assert_eq!(
        second["note"], "s20 busy (1 of 1 runs): ran on nezopt",
        "{second}"
    );
}

#[test]
fn a_run_underway_at_a_restart_still_holds_its_place_on_the_host() {
    let f = Fixture::new(1);
    f.touch("qoder-slow");
    let mut d = f.daemon();
    let ws = f.repo();
    let first = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = first["id"].as_str().unwrap().to_string();
    wait_state(&d, &id, "running");
    d.restart();
    assert_eq!(show(&d, &id)["state"], "suspended");
    let second = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    assert!(second["host"].is_null(), "{second}");
    assert_eq!(
        second["note"], "s20 busy (1 of 1 runs): ran on nezopt",
        "{second}"
    );
    // The first run's Qoder outlived the daemon: let it end before the test does.
    f.touch("qoder-go");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !f.remote_dir(&id).join("exit").exists() {
        assert!(Instant::now() < deadline, "the stand-in Qoder did not end");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn commits_that_cannot_land_on_the_pinned_branch_fail_the_run() {
    let f = Fixture::new(2);
    f.touch("qoder-slow");
    let d = f.daemon();
    let ws = f.repo();
    let base = git(Path::new(&ws), &["rev-parse", "HEAD"]);
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap().to_string();
    wait_state(&d, &id, "running");
    // The worktree moves to another branch while the run is out.
    git(Path::new(&ws), &["checkout", "-q", "-b", "other"]);
    f.touch("qoder-go");
    let end = wait_state(&d, &id, "failed");
    let note = end["note"].as_str().unwrap_or_default();
    assert!(note.contains("work"), "{end}");
    assert!(end["verifyExit"].is_null(), "{end}");
    // Nothing landed, so the run has no head of its own to show.
    assert!(end["afterHead"].is_null(), "{end}");
    // Neither branch moved; the commits wait at their own ref.
    assert_eq!(git(Path::new(&ws), &["rev-parse", "other"]), base);
    assert_eq!(git(Path::new(&ws), &["rev-parse", "work"]), base);
    let kept = git(
        Path::new(&ws),
        &["rev-parse", &format!("refs/lucina/remote/{id}")],
    );
    assert_ne!(kept, base);
}

#[test]
fn a_login_profile_that_talks_does_not_corrupt_the_bundle() {
    let f = Fixture::new(2);
    f.touch("ssh-motd");
    let d = f.daemon();
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap();
    let done = wait_state(&d, id, "done");
    let head = git(Path::new(&ws), &["rev-parse", "HEAD"]);
    assert_eq!(done["afterHead"], head.as_str(), "{done}");
    assert_eq!(read(&Path::new(&ws).join("report.md")), "done\n");
}

#[test]
fn a_slow_resume_here_does_not_hold_up_a_start_on_the_host() {
    let f = Fixture::new(2);
    let d = f.daemon();
    let ws = f.repo();
    let id = suspended_run(&d, &f, &ws);
    f.touch("ssh-slow-info");
    let (started, took) = std::thread::scope(|s| {
        let resume = s.spawn(|| lagent(&d, &["work", "resume", &id, "--here"]));
        // The resume is asking the host what the run left.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !read(&f.bin().join("ssh.log"))
            .lines()
            .any(|l| l.contains("symbolic-ref"))
        {
            assert!(Instant::now() < deadline, "the resume never asked the host");
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(500));
        let t = Instant::now();
        let started = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
        let took = t.elapsed();
        std::fs::remove_file(f.bin().join("ssh-slow-info")).unwrap();
        let r = resume.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.stdout, r.stderr);
        (started, took)
    });
    assert!(took < Duration::from_secs(5), "the start waited {took:?}");
    let second = started["id"].as_str().unwrap().to_string();
    wait_state(&d, &second, "done");
}

#[test]
fn resume_here_needs_no_host_table_entry() {
    let f = Fixture::new(2);
    let mut d = f.daemon();
    let ws = f.repo();
    let id = suspended_run(&d, &f, &ws);
    // The host leaves the table, and agentd starts again without it.
    std::fs::write(f.root.path().join("hosts.toml"), "").unwrap();
    d.restart();
    let r = lagent(&d, &["work", "resume", &id, "--here"]);
    assert_eq!(r.code, 0, "{} {}", r.stdout, r.stderr);
    // A15: --here answers as soon as the run is moved, so the start on nezopt is waited for.
    wait_lane_args(&f, &id);
    let job = show(&d, &id);
    assert!(job["host"].is_null(), "{job}");
    let note = job["note"].as_str().unwrap_or_default();
    assert!(note.contains("unreachable"), "{job}");
}

#[test]
fn many_resumes_at_once_never_lose_the_winner_or_overfill_the_host() {
    let f = Fixture::new(2);
    // A run that answers no `lane status` is lost after three polls a second apart.
    let d = f.daemon_with(&[("LUCINA_AGENTD_WORK_LOST_AFTER_SECS", "1".to_string())]);
    let ws = f.repo();
    let id = suspended_run(&d, &f, &ws);
    f.touch("qoder-slow");
    let runs: Vec<Run> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..8)
            .map(|_| s.spawn(|| lagent(&d, &["work", "resume", &id])))
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(runs.iter().filter(|r| r.code == 0).count(), 1);
    // Long enough to be called lost twice over: the winner's run never is, and the host
    // never holds more than its two runs.
    let deadline = Instant::now() + Duration::from_secs(7);
    while Instant::now() < deadline {
        let job = show(&d, &id);
        assert_ne!(job["state"], "lost", "{job}");
        let list = json(&d, &["work", "ls"]);
        let held = list["hosts"][0]["runs"].as_u64().unwrap_or(0);
        assert!(held <= 2, "{list}");
        std::thread::sleep(Duration::from_millis(200));
    }
    f.touch("qoder-go");
    wait_state(&d, &id, "done");
}

#[test]
fn resume_here_refuses_a_run_that_changed_while_it_asked_the_host() {
    let f = Fixture::new(2);
    let d = f.daemon();
    let ws = f.repo();
    let id = suspended_run(&d, &f, &ws);
    f.touch("ssh-slow-info-once");
    std::thread::scope(|s| {
        let here = s.spawn(|| lagent(&d, &["work", "resume", &id, "--here"]));
        let taken = f.bin().join("ssh-slow-info-taken");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !taken.exists() {
            assert!(Instant::now() < deadline, "--here never asked the host");
            std::thread::sleep(Duration::from_millis(50));
        }
        // While --here waits for its answer, a plain resume takes the run up and it loses the
        // host again: suspended once more, but not the run --here read.
        f.touch("ssh-drop");
        let r = lagent(&d, &["work", "resume", &id]);
        assert_eq!(r.code, 0, "{} {}", r.stdout, r.stderr);
        wait_state(&d, &id, "suspended");
        std::fs::remove_file(&taken).unwrap();
        let r = here.join().unwrap();
        assert_ne!(r.code, 0, "{}", r.stdout);
        assert!(
            r.stderr.contains("the run changed meanwhile; try again"),
            "{}",
            r.stderr
        );
    });
    assert!(!f.bin().join(format!("{id}.lane-args")).exists());
}

#[test]
fn a_stream_that_runs_past_the_bundle_is_refused_and_leaves_nothing() {
    let f = Fixture::new(2);
    f.touch("ssh-fat-stream");
    let d = f.daemon();
    let ws = f.repo();
    let base = git(Path::new(&ws), &["rev-parse", "HEAD"]);
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap().to_string();
    let end = wait_state(&d, &id, "failed");
    let note = end["note"].as_str().unwrap_or_default();
    assert!(note.contains("too big"), "{end}");
    assert_eq!(git(Path::new(&ws), &["rev-parse", "HEAD"]), base);
    let run_dir = d.state().join("work").join(&id);
    assert!(!run_dir.join("back.stream").exists());
    assert!(!run_dir.join("back.bundle").exists());
}

#[test]
fn a_stream_cut_off_leaves_no_partial_bundle_behind() {
    let f = Fixture::new(2);
    f.touch("ssh-drop-stream");
    let d = f.daemon();
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap().to_string();
    wait_state(&d, &id, "suspended");
    assert!(!d
        .state()
        .join("work")
        .join(&id)
        .join("back.stream")
        .exists());
}

#[test]
fn a_host_without_sha256sum_does_not_get_the_run() {
    let f = Fixture::new(2);
    f.touch("ssh-no-sha256sum");
    let d = f.daemon();
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap();
    assert!(job["host"].is_null(), "{job}");
    assert_eq!(job["note"], "s20 lacks sha256sum: ran on nezopt", "{job}");
    assert!(f.bin().join(format!("{id}.lane-args")).exists());
}

#[test]
fn a_verify_that_times_out_takes_its_whole_process_group_with_it() {
    let f = Fixture::new(2);
    f.with_top("verify_runner = [\"env\"]\nverify_timeout_secs = 2");
    let d = f.daemon();
    let ws = f.repo();
    let pidfile = f.root.path().join("verify.pid");
    let cmd = format!("sleep 20 & echo $! > {}; wait", pidfile.display());
    let job = start(
        &d,
        &f,
        &ws,
        &["--lane", "qoder", "--host", "s20", "--verify", &cmd],
    );
    let id = job["id"].as_str().unwrap().to_string();
    let end = wait_state(&d, &id, "verify_failed");
    assert_ne!(end["verifyExit"], 0, "{end}");
    // The command's own child went with it.
    let pid = read(&pidfile).trim().to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Path::new(&format!("/proc/{pid}")).exists() {
        assert!(
            Instant::now() < deadline,
            "the verify's sleep {pid} outlived it"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_host_that_hangs_on_the_tool_check_does_not_hold_up_a_start() {
    let f = Fixture::new(2);
    f.touch("ssh-slow-tools");
    let d = f.daemon_unwaited_with(&[]);
    let ws = f.repo();
    let t = Instant::now();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let took = t.elapsed();
    assert!(took < Duration::from_secs(5), "the start waited {took:?}");
    assert!(job["host"].is_null(), "{job}");
    let note = job["note"].as_str().unwrap_or_default();
    assert!(
        note.starts_with("s20 ") && note.ends_with(": ran on nezopt"),
        "{job}"
    );
    std::fs::remove_file(f.bin().join("ssh-slow-tools")).unwrap();
}

#[test]
fn a_host_that_loses_a_tool_is_noticed_when_its_answer_expires() {
    let f = Fixture::new(2);
    let d = f.daemon_with(&[("LUCINA_AGENTD_TOOLS_OK_SECS", "2".to_string())]);
    let ws = f.repo();
    let host_tools = || json(&d, &["work", "ls"])["hosts"][0]["tools"].clone();
    assert_eq!(host_tools(), "ok");
    // The host loses sha256sum; once the answer is old, the poller asks again.
    f.touch("ssh-no-sha256sum");
    let deadline = Instant::now() + Duration::from_secs(15);
    while host_tools() != "lacks sha256sum" {
        assert!(Instant::now() < deadline, "never noticed: {}", host_tools());
        std::thread::sleep(Duration::from_millis(200));
    }
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    assert_eq!(job["note"], "s20 lacks sha256sum: ran on nezopt", "{job}");
}

#[test]
fn a_host_that_floods_the_run_call_suspends_the_run() {
    let f = Fixture::new(2);
    f.touch("ssh-flood-run");
    let d = f.daemon();
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap();
    // Its Qoder may still be running there: resumable, not failed.
    let sus = wait_state(&d, id, "suspended");
    let note = sus["note"].as_str().unwrap_or_default();
    assert!(note.contains("too much"), "{sus}");
}

#[test]
fn the_worker_on_a_host_is_fenced_and_never_sees_the_login_home() {
    let f = Fixture::new(2);
    let d = f.daemon();
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap().to_string();
    wait_state(&d, &id, "done");
    let args = read(&f.bin().join("qoder.args"));
    // Nothing that answers for the owner, and no tool outside the run's own files.
    assert!(
        !args.contains("dangerously-skip-permissions"),
        "a remote worker may not skip permissions: {args}"
    );
    assert!(args.contains("--permission-mode\ndont_ask\n"), "{args}");
    assert!(
        args.contains("--tools\nRead,Grep,Glob,Edit,Write,Bash\n"),
        "{args}"
    );
    for tool in ["WebFetch", "WebSearch", "Agent", "mcp_call", "TodoWrite"] {
        assert!(
            args.contains(&format!("--disallowed-tools\n{tool}\n")),
            "{tool}: {args}"
        );
    }
    assert_eq!(args.matches("--disallowed-tools").count(), 22, "{args}");
    // No hook of that machine's ~/.qoder runs against agentd's will.
    assert!(args.contains("--settings\n"), "{args}");
    assert!(args.contains("disableAllHooks"), "{args}");
    assert!(args.contains("--strict-mcp-config\n"), "{args}");

    // Its home is the run directory's own, and it holds nothing of the account ssh logged into.
    let home = read(&f.bin().join("qoder.home")).trim().to_string();
    assert!(home.ends_with("/.home"), "{home}");
    assert!(
        home.starts_with(&f.root.path().display().to_string()),
        "{home}"
    );
    assert_ne!(home, std::env::var("HOME").unwrap_or_default());
    let seen = read(&f.bin().join("qoder.home.ls"));
    for private in [".ssh", "gh", "credentials", ".netrc"] {
        assert!(
            !seen.contains(private),
            "the worker's home has {private}: {seen}"
        );
    }
}

#[test]
fn a_host_without_room_for_a_run_does_not_get_it() {
    let f = Fixture::new(2);
    f.touch("ssh-low-space");
    let d = f.daemon_with(&[("LUCINA_AGENTD_WORK_MIN_FREE_KIB", "2097152".to_string())]);
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap();
    assert!(job["host"].is_null(), "{job}");
    let root = f.root.path().join("s20").display().to_string();
    assert_eq!(
        job["note"],
        format!(
            "s20 has 1024 KiB free in {root}, less than the 2097152 KiB a run needs: ran on nezopt"
        ),
        "{job}"
    );
    // The run went on here instead, so it is under way through `lane`.
    wait_file(&f.bin().join(format!("{id}.lane-args")));
}

#[test]
fn a_host_that_will_not_say_its_room_is_not_given_the_run() {
    let f = Fixture::new(2);
    f.touch("ssh-no-space");
    let d = f.daemon_with(&[("LUCINA_AGENTD_WORK_MIN_FREE_KIB", "2097152".to_string())]);
    let ws = f.repo();
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    assert!(job["host"].is_null(), "{job}");
    let note = job["note"].as_str().unwrap_or_default();
    assert!(
        note.starts_with("s20 did not say what is free in its work root ")
            && note.ends_with(": ran on nezopt"),
        "{job}"
    );
}

#[test]
fn a_secret_coming_back_off_a_host_is_kept_and_never_merged() {
    let f = Fixture::new(2);
    f.touch("gitleaks-back");
    let d = f.daemon();
    let ws = f.repo();
    let base = git(Path::new(&ws), &["rev-parse", "HEAD"]);
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap().to_string();
    let end = wait_state(&d, &id, "failed");
    let note = end["note"].as_str().unwrap_or_default();
    assert!(
        note.contains("gitleaks refused the commits the host sent back"),
        "{end}"
    );
    // How many, in which files, where the report is — and never the value it found.
    assert!(note.contains("1 finding(s)"), "{note}");
    assert!(note.contains("src/came-back.rs"), "{note}");
    assert!(!note.contains("hunter2"), "{note}");
    assert!(!note.contains("let key"), "{note}");
    // The work is kept for the owner to look at; the branch is where the owner left it.
    let kept = git(
        Path::new(&ws),
        &["rev-parse", &format!("refs/lucina/remote/{id}")],
    );
    assert_ne!(kept, base, "{end}");
    assert_eq!(git(Path::new(&ws), &["rev-parse", "HEAD"]), base);
    assert!(!Path::new(&ws).join("report.md").exists());
    assert!(end["afterHead"].is_null(), "{end}");
    // It was the new commits that were looked at, not the whole history again.
    let args = read(&f.bin().join("gitleaks.git.args"));
    assert!(args.contains(&format!("--log-opts={base}..")), "{args}");
    assert!(args.contains("--redact"), "{args}");
}

#[test]
fn the_gate_refuses_what_came_back_before_the_branch_moves() {
    let f = Fixture::new(2);
    let gate = f.bin().join("diffgate").display().to_string();
    let d = f.daemon_with(&[("LUCINA_AGENTD_DIFFGATE", gate)]);
    let ws = f.repo();
    let base = git(Path::new(&ws), &["rev-parse", "HEAD"]);
    let job = start(&d, &f, &ws, &["--lane", "qoder", "--host", "s20"]);
    let id = job["id"].as_str().unwrap().to_string();
    let end = wait_state(&d, &id, "failed");
    let note = end["note"].as_str().unwrap_or_default();
    assert!(
        note.contains("diffgate refused the commits from s20"),
        "{end}"
    );
    // Which rules said no, and none of what it read.
    assert!(
        note.contains("2 refusal(s) (no-secrets, no-toml-secrets)"),
        "{note}"
    );
    assert!(!note.contains("hunter2"), "{note}");
    let kept = git(
        Path::new(&ws),
        &["rev-parse", &format!("refs/lucina/remote/{id}")],
    );
    assert_ne!(kept, base, "{end}");
    assert_eq!(git(Path::new(&ws), &["rev-parse", "HEAD"]), base);
    assert!(!Path::new(&ws).join("report.md").exists());
    assert!(end["verifyExit"].is_null(), "{end}");
    // The gate was given the range the host worked on, in the owner's worktree.
    let args = read(&f.bin().join("diffgate.args"));
    assert!(args.contains(&format!("--repo\n{ws}\n")), "{args}");
    assert!(args.contains(&format!("--range\n{base}..")), "{args}");
    assert!(args.contains("--json"), "{args}");
}

#[test]
fn a_day_of_leftovers_is_swept_off_the_host_and_a_young_directory_is_not() {
    let f = Fixture::new(2);
    let root = f.root.path().join("s20");
    let old = root.join("la-stale");
    let young = root.join("la-young");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&young).unwrap();
    std::fs::write(old.join("ws"), "what a run of yesterday left\n").unwrap();
    let backdated = Command::new("touch")
        .arg("-d")
        .arg("@0")
        .arg(&old)
        .status()
        .unwrap();
    assert!(backdated.success(), "cannot backdate {}", old.display());
    let d = f.daemon();
    let deadline = Instant::now() + Duration::from_secs(25);
    while old.exists() {
        assert!(
            Instant::now() < deadline,
            "the host was never swept: {old:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(young.exists(), "a directory a day short of old was swept");
    // It was asked by name to keep what a live run holds; with no runs at all, that is nothing.
    let log = read(&f.bin().join("ssh.log"));
    assert!(log.contains("LUCINA-GC"), "{log}");
    assert!(log.contains("set -- ;"), "{log}");
    // Sweeping is the host's own tidying: it says nothing about whether the host is there.
    assert_eq!(json(&d, &["work", "ls"])["hosts"][0]["online"], true);
}
