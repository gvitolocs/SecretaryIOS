//! The exact argv of every isolation kind, from a **pinned synthetic HOME**, plus
//! the one resource cap that can be proven without a namespace (TC-C043 findings 1,
//! 4, 11, 13).
//!
//! The unit tests in `sandbox.rs` compare against a transcription of what the
//! arguments were; this file pins them as a *literal*, which is what the first-round
//! rule needs: for the two kinds that existed before this change the arguments, the
//! mounts and the environment are this list, token for token, in this order. And for
//! the locked kind the list is what a stranger's run really gets — no agent state
//! directory, a cleared environment, no network — and the allowlists it is built from, plus
//! the paths of its helpers, are pinned here as literals too, so widening one has to be done
//! twice, in two files (findings 6, N1, N2).
//!
//! One test in this binary owns `HOME`, the way `tests/sandbox_parity.rs` does, so
//! nothing else reads it concurrently.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use lucina_delegate::config::PilotCaps;
use lucina_delegate::sandbox::{
    bwrap_args, pilot_bwrap_args, pilot_classic_dir_args, pilot_command, HostClassicDir, Mounts,
    PilotTools, PILOT_DEV_NODES, PILOT_DEV_NODES_TRY, PILOT_ETC_RO, PILOT_SYSTEM_RO,
    PILOT_SYSTEM_SYMLINKS,
};

/// The home directories a run never sees, in the order `bwrap_args` hides them.
const HIDDEN: [&str; 13] = [
    "Projects",
    "scratch",
    ".ssh",
    ".config",
    "secrets",
    ".local/share/keyrings",
    ".infisical",
    ".docker",
    ".kube",
    ".gnupg",
    ".password-store",
    ".aws",
    "mnt",
];

/// The credential files `/dev/null` stands in for, in order.
const CREDENTIALS: [&str; 4] = [".git-credentials", ".netrc", ".npmrc", ".pypirc"];

/// The docker-socket binds are the one host-dependent part (`/var/run` is usually a
/// symlink to `/run`); everything else here is fixed by the code.
fn socket_binds() -> Vec<String> {
    let mut sockets: Vec<PathBuf> = ["/run/docker.sock", "/var/run/docker.sock"]
        .iter()
        .filter_map(|s| std::fs::canonicalize(s).ok())
        .collect();
    sockets.sort();
    sockets.dedup();
    let mut a = Vec::new();
    for s in sockets {
        a.extend([
            "--ro-bind".to_owned(),
            "/dev/null".into(),
            s.display().to_string(),
        ]);
    }
    a
}

#[test]
fn the_argv_of_every_isolation_kind_is_exact() {
    let t = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(t.path()).unwrap();
    std::env::set_var("HOME", &home);
    let h = |p: &str| home.join(p).display().to_string();
    let s = |p: &Path| p.display().to_string();
    for d in HIDDEN {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    for f in CREDENTIALS {
        std::fs::write(home.join(f), "marker").unwrap();
    }
    // The agent's own state: the ordinary run binds it, the locked run must not.
    let agent = home.join(".claude");
    let conf = agent.join("settings.json");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::write(&conf, "{}").unwrap();
    std::fs::write(home.join(".claude.json"), "{}").unwrap();
    let job = home.join("jobs/job-1");
    let workdir = job.join("repo");
    std::fs::create_dir_all(&workdir).unwrap();

    let head = |net: bool| -> Vec<String> {
        let mut a = vec![
            "--die-with-parent".into(),
            "--new-session".into(),
            "--unshare-pid".into(),
            "--unshare-ipc".into(),
        ];
        if net {
            a.push("--unshare-net".into());
        }
        a.extend([
            "--ro-bind".into(),
            "/".into(),
            "/".into(),
            "--dev".into(),
            "/dev".into(),
            "--proc".into(),
            "/proc".into(),
        ]);
        a
    };
    let scratch = |size: Option<u64>| -> Vec<String> {
        let mut a = Vec::new();
        for dest in ["/tmp", "/run/user"] {
            if let Some(n) = size {
                a.extend(["--size".into(), n.to_string()]);
            }
            a.extend(["--tmpfs".into(), dest.into()]);
        }
        a
    };
    let hidden = || -> Vec<String> {
        HIDDEN
            .iter()
            .flat_map(|d| ["--tmpfs".to_owned(), h(d)])
            .collect()
    };
    let credentials = || -> Vec<String> {
        CREDENTIALS
            .iter()
            .flat_map(|f| ["--ro-bind".to_owned(), "/dev/null".into(), h(f)])
            .collect()
    };

    // ---- Isolation::Bwrap: unchanged, network open, agent state mounted in ----
    let mounts = Mounts {
        rw: vec![agent.clone()],
        ro: vec![conf.clone()],
    };
    let mut want = head(false);
    want.extend(scratch(None));
    want.extend(socket_binds());
    want.extend(hidden());
    want.extend(credentials());
    want.extend([
        "--bind".into(),
        s(&job),
        s(&job),
        "--bind".into(),
        s(&agent),
        s(&agent),
        "--ro-bind".into(),
        s(&conf),
        s(&conf),
        "--setenv".into(),
        "LUCINA_DELEGATION_DEPTH".into(),
        "1".into(),
        "--chdir".into(),
        s(&workdir),
    ]);
    assert_eq!(bwrap_args(&workdir, &job, &mounts), want);
    // Without the agent's own state the same list simply has no agent binds; the
    // read-only system, the hidden paths and the environment are still identical.
    let mut plain = want.clone();
    let i = plain.iter().position(|x| x == &s(&agent)).unwrap();
    assert_eq!(plain[i - 1], "--bind", "the agent bind pair");
    plain.drain((i - 1)..(i + 5));
    assert_eq!(bwrap_args(&workdir, &job, &Mounts::default()), plain);

    // ---- Isolation::Locked: a filesystem **built for the run**, not the host's with
    // pieces hidden. There is no `--ro-bind / /`: only the system tree (if present) is
    // bound read-only, the merged-`/usr` symlinks are recreated, the configuration
    // allowlist is bound one file at a time (only those that exist), the run gets a fresh
    // sized `/tmp` and `/dev/shm`, its job directory is the only writable place, and its own
    // root is remounted read-only so nothing else is (finding 4).
    let caps = PilotCaps {
        mem_mib: 256,
        disk_mib: 64,
        max_pids: 32,
        tmpfs_mib: 16,
        scratch_total_mib: 48,
        cpu_percent: 150,
    };
    // The same existence filters the builder uses: a system directory bound only if it is
    // a real directory, an allowlist file bound only if it resolves at all.
    let real_dir = |p: &str| std::fs::canonicalize(p).is_ok_and(|x| x.is_dir());
    let real_any = |p: &str| std::fs::canonicalize(p).is_ok();
    let size = (16u64 * 1024 * 1024).to_string();
    let mut fence: Vec<String> = vec![
        "--die-with-parent".into(),
        "--new-session".into(),
        "--unshare-user".into(),
        "--disable-userns".into(),
        "--unshare-ipc".into(),
        "--unshare-pid".into(),
        "--unshare-uts".into(),
        "--unshare-cgroup".into(),
        "--unshare-net".into(),
        "--cap-drop".into(),
        "ALL".into(),
    ];
    // Finding 6: the three allowlists are **literal** in this file, not taken from the crate's
    // constants. Building the expectation from the same lists the builder reads makes the
    // comparison a tautology: add a token to `PILOT_ETC_RO` — a file a run should never be handed —
    // and the argv test above still passes, because both sides grew. So the lists are pinned here,
    // and the builder is required to hand out exactly these names in this order.
    const SYSTEM_RO: [&str; 1] = ["/usr"];
    const SYSTEM_SYMLINKS: [(&str, &str); 4] = [
        ("usr/lib", "/lib"),
        ("usr/lib64", "/lib64"),
        ("usr/bin", "/bin"),
        ("usr/sbin", "/sbin"),
    ];
    const ETC_RO: [&str; 10] = [
        "/etc/ld.so.cache",
        "/etc/ld.so.conf",
        "/etc/ld.so.conf.d",
        "/etc/alternatives",
        "/etc/ssl/certs",
        "/etc/os-release",
        "/etc/passwd",
        "/etc/group",
        "/etc/mime.types",
        "/etc/localtime",
    ];
    // Finding N1, pinned the same way: the run's `/dev` goes read-only and only these nodes come
    // back as writable binds. Adding a name here widens what a stranger may open for write.
    // Finding 1 (round 7): `ptmx` is **not** one of them. `--dev` already gives the run a
    // multiplexer wired to its own `devpts` instance; binding the host's node over it hands the run a
    // host object instead, so the list is pinned here as the whole set of devices a run may open.
    const DEV_NODES: [&str; 6] = ["null", "zero", "full", "random", "urandom", "tty"];
    const DEV_NODES_TRY: [&str; 1] = ["console"];
    assert_eq!(
        PILOT_DEV_NODES,
        DEV_NODES.as_slice(),
        "the device nodes a locked run may open are no longer this list"
    );
    assert_eq!(
        PILOT_DEV_NODES_TRY,
        DEV_NODES_TRY.as_slice(),
        "the optional device nodes a locked run may open are no longer this list"
    );
    assert_eq!(
        PILOT_SYSTEM_RO,
        SYSTEM_RO.as_slice(),
        "the system tree the run is given is no longer this list"
    );
    assert_eq!(
        PILOT_SYSTEM_SYMLINKS,
        SYSTEM_SYMLINKS.as_slice(),
        "the symlinks recreated in the run's root are no longer this list"
    );
    assert_eq!(
        PILOT_ETC_RO,
        ETC_RO.as_slice(),
        "the configuration the run is handed is no longer this list"
    );
    // The same existence filters the builder uses: a system directory bound only if it is
    // a real directory, an allowlist file bound only if it resolves at all.
    for d in SYSTEM_RO {
        if real_dir(d) {
            fence.extend(["--ro-bind".into(), d.to_string(), d.to_string()]);
        }
    }
    for (target, link) in SYSTEM_SYMLINKS {
        // Finding N2: what the fence does with a classic name depends on what this host has there.
        // The host is read here, not asked of the crate, and the treatment is the literal one pinned
        // by `the_classic_directory_answers_are_literals` below: the merged-`/usr` link is recreated,
        // a real directory of the host's own is bound, a name the host lacks is not made.
        let host = match std::fs::symlink_metadata(link) {
            Ok(m) if m.file_type().is_symlink() => match std::fs::read_link(link) {
                // Only the link into the tree the run is built from counts: a link elsewhere is a
                // path the run cannot follow inside a fence that binds no `/`.
                Ok(t) if t == Path::new(target) => HostClassicDir::Symlink,
                _ => HostClassicDir::Absent,
            },
            Ok(m) if m.is_dir() => HostClassicDir::Dir,
            _ => HostClassicDir::Absent,
        };
        fence.extend(pilot_classic_dir_args(target, link, &host));
    }
    fence.extend([
        "--proc".into(),
        "/proc".into(),
        "--dev".into(),
        "/dev".into(),
    ]);
    fence.extend([
        "--size".into(),
        size.clone(),
        "--tmpfs".into(),
        "/dev/shm".into(),
    ]);
    // Finding N1: the device directory is not a place to leave files, so it goes read-only, and the
    // nodes a program needs are handed back one at a time **before** it — see the order rule pinned
    // below, which is the whole reason for that position.
    for n in DEV_NODES {
        let p = format!("/dev/{n}");
        fence.extend(["--dev-bind".into(), p.clone(), p]);
    }
    for n in DEV_NODES_TRY {
        let p = format!("/dev/{n}");
        fence.extend(["--dev-bind-try".into(), p.clone(), p]);
    }
    fence.extend(["--remount-ro".into(), "/dev".into()]);
    for f in ETC_RO {
        if real_any(f) {
            fence.extend(["--ro-bind".into(), (*f).into(), (*f).into()]);
        }
    }
    fence.extend(["--size".into(), size, "--tmpfs".into(), "/tmp".into()]);
    fence.extend([
        "--bind".into(),
        s(&job),
        s(&job),
        // Finding 4: last of the mounts, and not recursive — the run's own root becomes
        // read-only, so the bind just above and the two sized tmpfses are the only places a
        // write can land at all.
        "--remount-ro".into(),
        "/".into(),
        // Finding 11: an empty environment plus a fixed minimal set.
        "--clearenv".into(),
        "--setenv".into(),
        "PATH".into(),
        "/usr/local/bin:/usr/bin:/bin".into(),
        "--setenv".into(),
        "LANG".into(),
        "C.UTF-8".into(),
        // A HOME that is the job directory, so `~` cannot name the owner's home.
        "--setenv".into(),
        "HOME".into(),
        s(&job),
        "--setenv".into(),
        "LUCINA_DELEGATION_DEPTH".into(),
        "1".into(),
        "--chdir".into(),
        s(&workdir),
    ]);
    assert_eq!(pilot_bwrap_args(&workdir, &job, &mounts, &caps), fence);
    // Finding 5: the list is *counted*, not only compared: exactly one path is bound writable,
    // and it is the run's job directory. Everything else the fence hands out arrives read-only,
    // as a sized tmpfs, as the run's own `/proc` and `/dev`, or as a symlink it creates.
    let writable: Vec<&str> = fence
        .windows(3)
        .filter(|w| w[0] == "--bind")
        .map(|w| w[1].as_str())
        .collect();
    assert_eq!(
        writable,
        [s(&job).as_str()],
        "a locked run binds something writable besides its job directory"
    );
    // Finding N1: the run's filesystem is made read-only **twice** — the device directory and
    // then the root — and both are last within their own scope: `/dev` after every node has been
    // handed back, `/` after every mount. `--remount-ro` is not recursive, so nothing between them is
    // swept up.
    let remounts: Vec<&str> = fence
        .windows(2)
        .filter(|w| w[0] == "--remount-ro")
        .map(|w| w[1].as_str())
        .collect();
    assert_eq!(
        remounts,
        ["/dev", "/"],
        "the read-only mounts of a locked run are no longer its /dev and its root, in that order"
    );
    // The order the host decides, pinned (finding N1). bwrap creates the target of a bind, and a
    // tmpfs it has just remounted read-only refuses to hold the new name: on nezopt, with bubblewrap
    // 0.11.1, `--dev /dev --remount-ro /dev --dev-bind /dev/console /dev/console` exits 1 with
    // "Can't create file at /dev/console: Read-only file system", because `--dev` makes no console,
    // while the same options with the remount **last** exit 0 and still refuse `dd of=/dev/blob`. So
    // no option that creates something under the device directory may follow its read-only remount —
    // an argv that puts it there is one no locked run ever starts.
    let dev_ro = fence
        .windows(2)
        .rposition(|w| w == ["--remount-ro", "/dev"])
        .unwrap();
    let mut creates_under_dev = Vec::new();
    for i in 0..fence.len() {
        // Every option that makes a path inside the namespace, with the index of the destination it
        // takes: the binds and the symlink name a source and a destination, the mounts of their own
        // take the destination alone.
        let dest = match fence[i].as_str() {
            "--bind" | "--ro-bind" | "--dev-bind" | "--dev-bind-try" | "--symlink" => i + 2,
            "--tmpfs" | "--proc" | "--dev" => i + 1,
            _ => continue,
        };
        if let Some(path) = fence.get(dest) {
            if path == "/dev" || path.starts_with("/dev/") {
                creates_under_dev.push((i, fence[i].as_str(), path.as_str()));
            }
        }
    }
    assert!(
        !creates_under_dev.is_empty(),
        "the fence creates nothing under /dev, so the rule below reads nothing: {fence:?}"
    );
    for (i, op, path) in creates_under_dev {
        assert!(
            i < dev_ro,
            "{op} of {path} comes after /dev is remounted read-only, so its target cannot be \
             created: {fence:?}"
        );
    }
    let root_ro = fence
        .windows(2)
        .rposition(|w| w == ["--remount-ro", "/"])
        .unwrap();
    assert_eq!(
        fence[root_ro + 2..]
            .iter()
            .filter(|t| {
                [
                    "--bind",
                    "--ro-bind",
                    "--dev-bind",
                    "--dev-bind-try",
                    "--tmpfs",
                    "--dev",
                    "--proc",
                    "--symlink",
                ]
                .contains(&t.as_str())
            })
            .count(),
        0,
        "a mount follows the run's read-only root: {fence:?}"
    );
    // The rule above every other: a bind of the root appears nowhere in it.
    let fence_joined = fence.join(" ");
    assert!(!fence_joined.contains("--ro-bind / /"), "{fence_joined}");
    assert!(
        fence_joined.contains("/dev/shm"),
        "sized shm: {fence_joined}"
    );

    // ---- The whole locked command: scope, fence, per-file cap, program ----
    //
    // Finding N2: the three helpers are **paths**, the ones the delegate resolved, not names for a
    // search path the cleared launcher never consults. They are synthetic here so this file pins the
    // shape of the argv rather than the state of one machine, and so the list below cannot quietly
    // return to a bare `bwrap`: on nezopt that was a hand-built bubblewrap in `/usr/local/bin`,
    // found by the check, unfindable by the exec, and an exit 1 with empty stdout filed as a
    // verdict on the repository.
    let tools = PilotTools {
        systemd_run: PathBuf::from("/usr/bin/systemd-run"),
        bwrap: PathBuf::from("/usr/bin/bwrap"),
        prlimit: PathBuf::from("/usr/bin/prlimit"),
        systemctl: PathBuf::from("/usr/bin/systemctl"),
    };
    let mut full = vec![
        "/usr/bin/systemd-run".to_owned(),
        "--user".into(),
        "--scope".into(),
        // The launcher says nothing of its own — the rule, and why, are pinned below.
        "--quiet".into(),
        // A unique unit so a stop reaches exactly this run, and its own wall clock so the
        // scope, not the delegate, ends the run (finding 3) — the caller's 120 s deadline
        // **plus the 30 s margin**, so the delegate always wins the race it is watching
        // (finding 2).
        "--unit=lucina-pilot-1-0.scope".into(),
        "-p".into(),
        "MemoryMax=268435456".into(),
        "-p".into(),
        "TasksMax=32".into(),
        "-p".into(),
        "CPUQuota=150%".into(),
        "-p".into(),
        "RuntimeMaxSec=150".into(),
        // Round 5's finding 3: the clock triggers a stop, and a run that hid a child from `SIGTERM`
        // with `setsid` would be retired only at the manager's default 90 s — after the delegate has
        // reported the run stopped and deleted its directory. The scope carries its own stop bound, so
        // the rule below can read it out of the argv instead of trusting this transcription.
        "-p".into(),
        "TimeoutStopSec=10".into(),
        "--".into(),
        "/usr/bin/bwrap".into(),
    ];
    full.extend(fence);
    full.extend([
        "--".into(),
        "/usr/bin/prlimit".into(),
        "--fsize=67108864".into(),
        "--".into(),
        "/bin/sh".into(),
        "-c".into(),
        "make test".into(),
    ]);
    let argv = pilot_command(
        Path::new("/bin/sh"),
        &["-c".into(), "make test".into()],
        &workdir,
        &job,
        &mounts,
        "lucina-pilot-1-0.scope",
        Duration::from_secs(120),
        &caps,
        &tools,
    );
    assert_eq!(argv, full);
    // The agent's own state appears nowhere in it, and the network is off.
    let joined = argv.join(" ");
    for p in [agent, conf, home.join(".claude.json")] {
        assert!(
            !joined.contains(&s(&p)),
            "a locked run binds {}",
            p.display()
        );
    }
    assert!(joined.contains("--unshare-net"), "{joined}");
    // Finding N2, counted rather than compared: no helper is handed over as a bare name, and the
    // program the run execs is the path the caller gave.
    assert_eq!(
        argv[0], "/usr/bin/systemd-run",
        "argv[0] is not the launcher's path: {argv:?}"
    );
    for bare in ["systemd-run", "bwrap", "prlimit", "systemctl"] {
        assert!(
            !argv.iter().any(|a| a == bare),
            "the locked argv runs the bare name {bare}: {argv:?}"
        );
    }
    // The launcher is silenced, in **both** places the scope's argument list appears here: the literal
    // above and the list the product builds. Without `--quiet` the launcher prints its own "Running as
    // unit: …" line on the error stream (measured on nezopt, systemd 259), and the live start-up check
    // counts an empty error stream and exit 0 as a clean start and refuses anything else — so on a host
    // where the fence works, the launcher's sentence alone fails it. The rule is read out of the built
    // list as well as the literal, so a change that moves both copies together is still caught. And
    // `--quiet` must be an option **of the launcher**, before the `--` that ends the scope: past that
    // separator it is an argument of the stranger's program, silencing the run instead.
    for (where_, list) in [
        ("the pinned literal", full.as_slice()),
        ("the argv the product builds", argv.as_slice()),
    ] {
        let sep = list
            .iter()
            .position(|t| t == "--")
            .expect("the scope names its separator");
        assert_eq!(
            list[..sep].iter().filter(|t| *t == "--quiet").count(),
            1,
            "the launcher is started without its own --quiet option in {where_}: {list:?}"
        );
        assert!(
            !list[sep..].iter().any(|t| t == "--quiet"),
            "`--quiet` sits past the scope's separator in {where_}, where it is the run's argument \
             and not the launcher's: {list:?}"
        );
    }
    // Round 5's finding 3: the scope bounds **its own stop**. `RuntimeMaxSec` (or the delegate's stop of
    // the unit) reaches the run with `SIGTERM`, and a descendant the run `setsid`ed away from its group
    // can ignore that signal: the manager then waits its default 90 s before `SIGKILL`, so the run kept
    // memory and a pinned core after the delegate had reported it stopped, deleted its job directory and
    // returned. The property has to be pinned as a rule read out of both lists — the literal and the
    // built argv move together (both are transcriptions of `pilot_scope_args`), and the live clock test
    // waits on exactly these two numbers, so what it proves is the product's promise only if the product
    // carries them.
    for (where_, list) in [
        ("the pinned literal", full.as_slice()),
        ("the argv the product builds", argv.as_slice()),
    ] {
        let sep = list
            .iter()
            .position(|t| t == "--")
            .expect("the scope names its separator");
        let property = |name: &str| -> u64 {
            let held: Vec<usize> = list[..sep]
                .iter()
                .enumerate()
                .filter(|(_, t)| t.starts_with(name))
                .map(|(i, _)| i)
                .collect();
            assert_eq!(
                held.len(),
                1,
                "the scope's properties hold {} copies of {name} in {where_}: exactly one is the \
                 bound, and no run is bounded twice: {list:?}",
                held.len()
            );
            let at = held[0];
            assert!(
                at > 0 && list[at - 1] == "-p",
                "{name} is not handed to the launcher as a property in {where_}, where the manager \
                 reads it as an argument and the run is unclocked: {list:?}"
            );
            let value = list[at].strip_prefix(name).unwrap_or_default();
            value.parse::<u64>().unwrap_or_else(|e| {
                panic!(
                    "{name} is not a whole number of seconds in {where_}: {} ({e})",
                    list[at]
                )
            })
        };
        let stop = property("TimeoutStopSec=");
        assert!(
            stop >= 1,
            "the bound on the scope's stop is not a positive number of seconds in {where_}: {list:?}"
        );
        assert!(
            stop < property("RuntimeMaxSec="),
            "the scope is allowed longer to die than to live in {where_}: a stop bound above the \
             clock stops bounding the run that triggers it: {list:?}"
        );
    }
    // Finding 1 (round 7): the multiplexer a run opens must be the one `--dev` wired to **its own**
    // `devpts` instance. Re-binding the host's `/dev/ptmx` over it is not the no-op that re-binding
    // `null` or `zero` is: the kernel routes an open of a ptmx inode to the `devpts` instance that
    // inode belongs to, not to the caller's mount, so the host's node gives the run a master whose
    // slave lands in the **host's** `/dev/pts` — host state no `PilotCaps` field counts — while the
    // run's own `openpty()` dies on `/dev/pts/<N>`, which is the wrong-reason breakage finding 8 is
    // about. Read out of both lists, so a builder and a literal that move together cannot bring it
    // back. The rule is a function below, with its own guards against reading nothing, and the input
    // that shows it reads **every** option that can carry a node is the test after this one.
    for (where_, list) in [
        ("the pinned literal", full.as_slice()),
        ("the argv the product builds", argv.as_slice()),
    ] {
        let found = ptmx_rule_finds(where_, list);
        assert!(
            found.is_empty(),
            "the pinned fence fails its own ptmx rule:\n  {}",
            found.join("\n  ")
        );
    }
}

/// Review 6's finding 3, written as a rule the file can point at an input. The host's multiplexer
/// reaches a run through **any** option that hands it a path, not only through the two the first
/// version of this rule read: `--bind /dev/ptmx /dev/ptmx` is the same node bound the same way, the
/// order rule above enumerates every destination-taking option, and the writable-count rule counts
/// only `--bind` sources — of which there are none under `/dev` — so a `--dev-bind` renamed to a
/// plain bind was checked by nothing but the transcription assert. This reads `--bind`, `--ro-bind`,
/// `--dev-bind` and `--dev-bind-try`, and it answers with its findings instead of panicking so a test
/// can show it rejecting an argv the pinned lists do not hold.
///
/// Two guards keep a green answer from being an unread one, the way the rules beside it do: the argv
/// has to give the run a device view of its own, and it has to name at least one bind, because an
/// option renamed out of the list would leave this reading nothing and reporting a clean fence.
fn ptmx_rule_finds(where_: &str, list: &[String]) -> Vec<String> {
    if !list.windows(2).any(|w| w == ["--dev", "/dev"]) {
        return vec![format!(
            "{where_} hands the run no device view of its own, so the rule below reads nothing"
        )];
    }
    let mut found = Vec::new();
    let mut binds = 0;
    for i in 0..list.len() {
        if !matches!(
            list[i].as_str(),
            "--bind" | "--ro-bind" | "--dev-bind" | "--dev-bind-try"
        ) {
            continue;
        }
        binds += 1;
        for side in [i + 1, i + 2] {
            if list.get(side).map(String::as_str) == Some("/dev/ptmx") {
                found.push(format!(
                    "the fence binds the host's /dev/ptmx into the run in {where_} with {}, so a \
                     stranger allocates ptys on the host and gets no pty of its own",
                    list[i]
                ));
            }
        }
    }
    if binds == 0 {
        found.push(format!(
            "{where_} names no bind option at all, so the ptmx rule reads nothing and its silence \
             is not a pass"
        ));
    }
    found
}

/// The input of review 6's finding 3: the node handed back as one of the two bind options the rule
/// did not read, in both of the positions a bind takes. Every option that can carry a host path into
/// the run answers here, so a builder edit and a literal refresh that move together cannot choose the
/// spelling this rule happens not to look at.
#[test]
fn the_ptmx_rule_reads_every_option_that_can_carry_a_node() {
    let list = |ops: &[&str]| -> Vec<String> { ops.iter().map(|t| t.to_string()).collect() };
    for op in ["--bind", "--ro-bind", "--dev-bind", "--dev-bind-try"] {
        let found = ptmx_rule_finds(
            "a fence that binds the node back",
            &list(&[
                "--dev",
                "/dev",
                op,
                "/dev/pts",
                "/dev/pts",
                op,
                "/dev/ptmx",
                "/dev/ptmx",
            ]),
        );
        assert!(
            found.iter().any(|f| f.contains("/dev/ptmx into the run")),
            "the rule read {op} past the host's multiplexer and answered clean: {found:?}"
        );
    }
    // The two guards, each on the argv that would otherwise make the rule read nothing.
    let no_device_view = ptmx_rule_finds(
        "a fence with no device view of its own",
        &list(&["--bind", "/dev/ptmx", "/dev/ptmx"]),
    );
    assert!(
        no_device_view.iter().any(|f| f.contains("no device view")),
        "a fence that never gets a /dev answers as a pass: {no_device_view:?}"
    );
    let renamed = ptmx_rule_finds(
        "a fence whose binds were renamed",
        &list(&[
            "--dev",
            "/dev",
            "--symlink",
            "usr/bin",
            "/bin",
            "--tmpfs",
            "/dev/shm",
        ]),
    );
    assert!(
        renamed.iter().any(|f| f.contains("no bind option")),
        "every bind option renamed out of the rule's list leaves it reading nothing, and it \
         reported a clean fence: {renamed:?}"
    );
}

/// Finding N2, written out rather than derived: the three answers the fence can give for a classic
/// top-level directory. The test above builds its expectation from what this host has, so all three
/// answers are stated here as literals — a change to any of them has to be made in two places.
#[test]
fn the_classic_directory_answers_are_literals() {
    assert_eq!(
        pilot_classic_dir_args("usr/bin", "/bin", &HostClassicDir::Symlink),
        ["--symlink", "usr/bin", "/bin"],
        "a merged-`/usr` host's classic name is no longer recreated as a link"
    );
    assert_eq!(
        pilot_classic_dir_args("usr/bin", "/bin", &HostClassicDir::Dir),
        ["--ro-bind", "/bin", "/bin"],
        "a host whose classic name is a real directory no longer binds it read-only"
    );
    assert_eq!(
        pilot_classic_dir_args("usr/bin", "/bin", &HostClassicDir::Absent),
        Vec::<String>::new(),
        "a name this host does not have is still being made"
    );
}

/// The per-file cap is real, not argv text: `prlimit --fsize` sets `RLIMIT_FSIZE`
/// (in 512-byte blocks) for the program it execs. No namespace is needed for this,
/// so it runs wherever `prlimit` is installed — which is exactly what the
/// `--filesize` spelling would not have done.
#[test]
fn the_per_file_cap_is_applied_by_prlimit() {
    let out = Command::new("prlimit")
        .args([
            "--fsize=1048576",
            "--",
            "/bin/sh",
            "-c",
            "echo $(ulimit -Sf) $(ulimit -Hf)",
        ])
        .stdin(std::process::Stdio::null())
        .output();
    let out = match out {
        Ok(o) => o,
        Err(e) => {
            // Finding 8: on a host told to prove the fence, a missing `prlimit` is a gap in the
            // fence, not a pass — and it is the same absence that makes a locked run refuse to
            // start, so this oracle must not be greener than the thing it measures.
            assert!(
                std::env::var("LUCINA_REQUIRE_FENCE").as_deref() != Ok("1"),
                "LUCINA_REQUIRE_FENCE=1 but prlimit is not installed: {e}"
            );
            eprintln!("prlimit not installed: skipped ({e})");
            return;
        }
    };
    assert!(
        out.status.success(),
        "prlimit failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // 1 MiB in 512-byte blocks, soft and hard both set.
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "2048 2048");
}
