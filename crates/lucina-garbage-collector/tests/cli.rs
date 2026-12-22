//! The CLI end to end: `init-config`, `scan`, `clean`, `clean --apply`, `status`, each with
//! `--json`, against a scratch `$HOME` whose config points at nothing but that scratch tree.
//!
//! The binary under test builds its shield from the real `/proc`, which is the point: a sweep that
//! works in a unit test but freezes on a live host guards nothing. The fixtures sit under a random
//! tempdir, so no real process can be inside them.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::{age_tree, cargo_target, file_at, Scratch, DAY, HOUR};
use lucina_garbage_collector::history;
use lucina_garbage_collector::Config;

const BIN: &str = env!("CARGO_BIN_EXE_lucinagarbagecollector");

fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .env("HOME", home)
        .args(args)
        .output()
        .expect("the collector binary runs")
}

fn json(out: &Output) -> serde_json::Value {
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&text).unwrap_or_else(|e| {
        panic!(
            "not JSON ({e}):\n{text}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

/// `init-config` on a home that has never seen the tool: the file lands, and a second run leaves it.
#[test]
fn init_config_writes_the_default_and_does_not_clobber() {
    let fresh = tempfile::tempdir().expect("tempdir");
    let path = Config::default_path(fresh.path());
    assert!(!path.exists());

    let out = run(fresh.path(), &["init-config"]);
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(path.is_file(), "init-config wrote nothing");
    let cfg = Config::load(&path)
        .expect("parses")
        .expect("the file exists");
    // The defaults are the host's layout, so an owner edits a file that already names the roots.
    assert!(cfg
        .standalone_target_roots
        .iter()
        .any(|p| p.ends_with("scratch")));
    assert!(cfg
        .protected_paths
        .iter()
        .any(|p| p.to_string_lossy().ends_with(".ssh")));

    let again = run(fresh.path(), &["init-config"]);
    assert!(again.status.success());
    let text = String::from_utf8_lossy(&again.stdout);
    assert!(text.contains("already exists"), "{text}");

    // An owner's edit survives a re-run, and only --force replaces it.
    let edited = "sccache_max_gb = 1\n";
    std::fs::write(&path, edited).expect("edit the config");
    assert!(run(fresh.path(), &["init-config"]).status.success());
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        edited,
        "init-config must not overwrite an owner's file"
    );
    let forced = run(fresh.path(), &["init-config", "--force"]);
    assert!(forced.status.success(), "{forced:?}");
    assert_ne!(
        std::fs::read_to_string(&path).expect("read"),
        edited,
        "--force replaces it"
    );
    Config::load(&path)
        .expect("parses")
        .expect("the forced file reads back");
}

/// The whole command surface, in the order an owner would use it.
#[test]
fn scan_clean_and_status_agree_on_one_scratch_home() {
    let s = Scratch::new();
    let now = s.now();

    // Garbage: an idle target, an idle node_modules, an old agent log, a superseded rollback, a
    // large idle /tmp file.
    let target = s.home.join("scratch/old/target");
    cargo_target(&target, 30 * DAY, now);
    let node = s.home.join("Projects/.worktrees/R/b/web/node_modules");
    file_at(&node.join("pkg/index.js"), 20 * DAY, now, b"module\n");
    age_tree(&node, 20 * DAY, now);
    file_at(
        &s.home.join("Projects/.worktrees/R/b/web/package.json"),
        20 * DAY,
        now,
        b"{}\n",
    );
    // The same tree, built an hour ago: not stale by any tier.
    file_at(
        &s.home.join("Projects/.worktrees/R/b/rust/Cargo.toml"),
        20 * DAY,
        now,
        b"[package]\nname = \"b\"\n",
    );
    cargo_target(
        &s.home.join("Projects/.worktrees/R/b/rust/target"),
        HOUR,
        now,
    );
    file_at(
        &s.home.join(".qoder/logs/session-deep.jsonl"),
        40 * DAY,
        now,
        b"{}\n{}\n",
    );
    file_at(
        &s.home
            .join(".local/bin/lagent.bak-20261201T000000Z-pre-aaa"),
        10 * DAY,
        now,
        b"\x7fELF",
    );
    file_at(
        &s.home
            .join(".local/bin/lagent.bak-20261215T000000Z-pre-bbb"),
        HOUR,
        now,
        b"\x7fELF",
    );
    let payload = vec![3u8; 2 * 1024 * 1024];
    file_at(&s.home.join("tmp/weights.bin"), 48 * HOUR, now, &payload);
    // Untouchable: a secret directory that happens to look like build output.
    let secret_target = s.home.join("secrets/target");
    cargo_target(&secret_target, 90 * DAY, now);

    let config = Config::default_path(&s.home);
    s.cfg.write_to(&config, true).expect("write the config");

    // --help is what install.sh probes before it swaps a binary: no config, no /proc needed.
    let help = run(&s.home, &["--help"]);
    assert!(help.status.success(), "clap's help must always work");
    assert!(String::from_utf8_lossy(&help.stdout).contains("scan"));

    let scan = json(&run(
        &s.home,
        &["scan", "--json", "--config", config.to_str().expect("utf8")],
    ));
    assert_eq!(scan["mode"], "scan");
    assert!(scan["applied"].is_null(), "a scan is not a clean");
    assert!(
        ["normal", "high", "critical"].contains(&scan["tier"].as_str().expect("tier")),
        "{scan}"
    );
    let reported: Vec<String> = scan["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|i| i["path"].as_str().expect("path").to_string())
        .collect();
    for expected in [
        target.to_string_lossy().to_string(),
        node.to_string_lossy().to_string(),
        s.home.join("tmp/weights.bin").to_string_lossy().to_string(),
        s.home
            .join(".local/bin/lagent.bak-20261201T000000Z-pre-aaa")
            .to_string_lossy()
            .to_string(),
    ] {
        assert!(
            reported.iter().any(|p| p == &expected),
            "{expected} should be reported: {reported:?}"
        );
    }
    assert!(
        !reported.iter().any(|p| p.contains("/secrets/")),
        "a protected root is never listed: {reported:?}"
    );
    assert!(
        !reported.iter().any(|p| p.ends_with("/rust/target")),
        "a target built an hour ago is not reported: {reported:?}"
    );
    assert!(
        !reported
            .iter()
            .any(|p| p.ends_with("/lagent") || p.ends_with("bbb")),
        "the newest rollback and the live binary stay off the list"
    );
    let reclaimable = scan["reclaimable_bytes"].as_u64().expect("number");
    assert!(reclaimable > payload.len() as u64, "{reclaimable}");

    // Dry run: a plan, not an action.
    let dry = json(&run(
        &s.home,
        &[
            "clean",
            "--json",
            "--config",
            config.to_str().expect("utf8"),
        ],
    ));
    assert_eq!(dry["applied"], false);
    assert!(dry["actions"].as_u64().expect("actions") > 0);
    assert!(target.exists() && node.exists() && s.home.join("tmp/weights.bin").exists());
    let dry_record = history::last_record(&s.cfg.state_dir)
        .expect("readable")
        .expect("a dry run is audited too");
    assert!(!dry_record.applied, "{dry_record:?}");
    assert!(dry_record.bytes_reclaimed > 0, "{dry_record:?}");

    // Applied: gone from the scratch, and the archive holds what came out of tmp.
    let wet = json(&run(
        &s.home,
        &[
            "clean",
            "--apply",
            "--json",
            "--config",
            config.to_str().expect("utf8"),
        ],
    ));
    assert_eq!(wet["applied"], true);
    assert!(
        wet["errors"].as_array().expect("errors").is_empty(),
        "{wet}"
    );
    let freed = wet["bytes_reclaimed"].as_u64().expect("bytes");
    assert!(freed > 0, "{wet}");
    assert!(!target.exists(), "the stale target was reclaimed");
    assert!(!node.exists(), "node_modules was reclaimed");
    assert!(
        !s.home.join("tmp/weights.bin").exists(),
        "the large idle file left tmp"
    );
    let day = chrono::DateTime::<chrono::Utc>::from(now)
        .format("lucinagc-%Y%m%d")
        .to_string();
    let archived = s
        .home
        .join("mnt/mybook/archive")
        .join(&day)
        .join("tmp/weights.bin");
    assert!(archived.is_file(), "and landed in the archive");
    assert_eq!(
        std::fs::metadata(&archived).expect("stat").len(),
        payload.len() as u64
    );
    assert!(s
        .home
        .join("mnt/mybook/archive")
        .join(&day)
        .join("MANIFEST.txt")
        .is_file());
    assert!(
        secret_target.exists(),
        "the protected tree was never touched"
    );
    assert!(
        s.home
            .join(".local/bin/lagent.bak-20261215T000000Z-pre-bbb")
            .exists(),
        "the newest rollback is still there to go back to"
    );

    // Both runs are in the audit log, newest last.
    let records = std::fs::read_to_string(history::history_path(&s.cfg.state_dir))
        .expect("history was written");
    let lines: Vec<&str> = records.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(lines.len() >= 2, "one line per run: {lines:?}");
    let last = history::last_record(&s.cfg.state_dir)
        .expect("read")
        .expect("a record");
    assert!(last.applied, "the last run was the applied one");
    assert_eq!(last.bytes_reclaimed, freed);

    let status = json(&run(
        &s.home,
        &[
            "status",
            "--json",
            "--config",
            config.to_str().expect("utf8"),
        ],
    ));
    assert!(
        !status["filesystem"]
            .as_str()
            .expect("filesystem")
            .is_empty(),
        "{status}"
    );
    assert!(status["use_pct"].as_u64().expect("pct") <= 100);
    assert_eq!(status["last_run"]["applied"], true, "{status}");
    assert!(status["config_path"]
        .as_str()
        .unwrap()
        .ends_with("config.toml"));

    // `--only` narrows the sweep, and a bad name says what the names are.
    let one = json(&run(
        &s.home,
        &[
            "clean",
            "--json",
            "--only",
            "agent-debris",
            "--config",
            config.to_str().expect("utf8"),
        ],
    ));
    for item in one["items"].as_array().expect("items") {
        assert_eq!(item["category"], "agent-debris", "{one}");
    }
    let bad = run(&s.home, &["scan", "--only", "nope"]);
    assert!(!bad.status.success(), "an unknown area is an error");
    let err = String::from_utf8_lossy(&bad.stderr);
    assert!(err.contains("standalone-targets"), "{err}");
}
