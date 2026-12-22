//! The caches, the rollback pile, the `/tmp` guard and the pressure tiers — the parts of the sweep
//! that trade bytes against the risk of being wrong.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use common::{cargo_target, file_at, paths, set_age, Scratch, DAY, HOUR};
use lucina_garbage_collector::collectors::{
    agent_debris, build_caches, sccache_evictions, standalone_targets, tmpfs,
};
use lucina_garbage_collector::config::TierOverrides;
use lucina_garbage_collector::{
    clean, clean_with_shield_recheck, Action, Category, GcItem, PressureTier, ShieldDecision,
};

/// A sparse file: `sccache`'s budget is counted in apparent bytes, and so is the test.
fn blob(path: &Path, gib: u64, age_hours: u64, now: SystemTime) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    let file = fs::File::create(path).expect("create");
    file.set_len(gib * 1024 * 1024 * 1024).expect("set_len");
    drop(file);
    set_age(path, age_hours, now);
}

/// Install scripts keep the binary they replaced as `<name>.bak-<stamp>`. A deploy per day turns
/// that into a pile of old ELF files, and a rollback needs exactly the newest one or two.
#[test]
fn rollback_backups_keep_the_newest_per_base_name() {
    let mut s = Scratch::new();
    let now = s.now();
    let bin = s.home.join(".local/bin");
    let copies = [
        ("lucina-agentd.bak-20261201T000000Z-pre-aaa", 100 * HOUR),
        ("lucina-agentd.bak-20261205T000000Z-pre-bbb", 60 * HOUR),
        ("lucina-agentd.bak-20261210T000000Z-pre-ccc", 20 * HOUR),
        ("lagent.bak-20261201T000000Z-pre-aaa", 200 * HOUR),
    ];
    for (name, age) in copies {
        file_at(&bin.join(name), age, now, b"\x7fELF fake binary");
    }
    // The live binary, an unrelated file, and a directory that only looks like a backup.
    file_at(
        &bin.join("lucina-agentd"),
        20 * HOUR,
        now,
        b"\x7fELF current",
    );
    file_at(&bin.join("README.md"), 200 * HOUR, now, b"notes");
    fs::create_dir_all(bin.join("weird.bak-dir")).expect("mkdir");
    file_at(
        &bin.join("weird.bak-dir/inner.bak-20260101T000000Z"),
        300 * HOUR,
        now,
        b"x",
    );

    let shield = s.shield(&[]);
    let policy = s.policy(PressureTier::Normal, false);
    let items = agent_debris(&s.ctx(&shield, &policy, now));
    let found = paths(&items);
    assert_eq!(
        found,
        vec![
            bin.join("lucina-agentd.bak-20261201T000000Z-pre-aaa"),
            bin.join("lucina-agentd.bak-20261205T000000Z-pre-bbb"),
        ],
        "the newest copy of each base name is kept"
    );
    for item in &items {
        assert_eq!(item.action, Action::DeleteFile);
        assert!(
            item.reason
                .contains("superseded rollback copy of lucina-agentd"),
            "{}",
            item.reason
        );
    }

    let report = clean(&s.outcome(items), &s.cfg, true);
    assert_eq!(report.actions, 2, "{report:?}");
    assert!(
        bin.join("lucina-agentd.bak-20261210T000000Z-pre-ccc")
            .exists(),
        "the newest rollback survives: a deploy must still be able to go back"
    );
    assert!(
        bin.join("lagent.bak-20261201T000000Z-pre-aaa").exists(),
        "the only backup of the other binary survives"
    );
    assert!(
        bin.join("lucina-agentd").exists(),
        "the live binary is untouched"
    );
    assert!(
        bin.join("weird.bak-dir").is_dir(),
        "a directory is never a rollback copy"
    );
    assert!(
        bin.join("weird.bak-dir/inner.bak-20260101T000000Z")
            .exists(),
        "and nothing below it is reached"
    );

    // Two kept: only the oldest of the three goes. The apply above deleted them, so put the pile back
    // and ask the same question with a wider keep.
    for (name, age) in copies {
        file_at(&bin.join(name), age, now, b"\x7fELF fake binary");
    }
    s.cfg.keep_bin_backups = 2;
    let policy = s.policy(PressureTier::Normal, false);
    let items = agent_debris(&s.ctx(&shield, &policy, now));
    assert_eq!(
        paths(&items),
        vec![bin.join("lucina-agentd.bak-20261201T000000Z-pre-aaa")],
        "{items:?}"
    );
}

/// The shared compile cache is trimmed twice: what nobody has read in a fortnight, then the oldest
/// entries until the directory fits its budget. Both are needed — age alone lets one busy week
/// inflate the cache forever.
#[test]
fn sccache_is_evicted_by_age_and_then_by_budget() {
    let mut s = Scratch::new();
    let now = s.now();
    let cache = s.home.join(".cache/sccache");
    blob(&cache.join("a"), 1, 30 * DAY, now);
    blob(&cache.join("b"), 1, 20 * DAY, now);
    blob(&cache.join("c"), 1, 10 * DAY, now);
    blob(&cache.join("d"), 1, DAY, now);

    let shield = s.shield(&[]);
    s.cfg.sccache_max_age_days = 14;
    s.cfg.sccache_max_gb = 2;
    let policy = s.policy(PressureTier::Normal, false);
    let ctx = s.ctx(&shield, &policy, now);
    let items = build_caches(&ctx);
    let found = paths(&items);
    assert_eq!(
        found,
        vec![cache.join("a"), cache.join("b")],
        "age alone: the two stale entries, newest-first by bytes"
    );
    for item in &items {
        assert!(item.reason.contains("max age"), "{}", item.reason);
        assert_eq!(item.action, Action::DeleteFile);
    }
    clean(&s.outcome(items), &s.cfg, true);
    assert!(
        cache.join("c").exists() && cache.join("d").exists(),
        "recent hits stay"
    );

    // Nothing over age, but twice the budget: the oldest entries go, in order.
    let fresh = s.home.join(".cache/sccache-budget");
    s.cfg.sccache_dir = fresh.clone();
    blob(&fresh.join("w"), 1, 4 * DAY, now);
    blob(&fresh.join("x"), 1, 3 * DAY, now);
    blob(&fresh.join("y"), 1, 2 * DAY, now);
    blob(&fresh.join("z"), 1, DAY, now);
    let ctx = s.ctx(&shield, &policy, now);
    let items = sccache_evictions(&ctx);
    let found = paths(&items);
    assert_eq!(
        found,
        vec![fresh.join("w"), fresh.join("x")],
        "LRU: the two oldest are the least likely to be hit again"
    );
    for item in &items {
        assert!(item.reason.contains("budget"), "{}", item.reason);
    }

    // Touching the oldest entry saves it, and the next two go in its place: the budget is what
    // makes the cache pay for itself, not the calendar.
    set_age(&fresh.join("w"), HOUR, now);
    let items = sccache_evictions(&s.ctx(&shield, &policy, now));
    assert_eq!(
        paths(&items),
        vec![fresh.join("x"), fresh.join("y")],
        "{items:?}"
    );

    // The budget pass, applied.
    let report = clean(&s.outcome(items), &s.cfg, true);
    assert_eq!(report.actions, 2);
    assert!(!fresh.join("y").exists());
    assert!(fresh.join("w").exists(), "a hit this hour is not garbage");
}

/// `/tmp` is tmpfs here, so a forgotten 3 GB file is RAM. The guard archives before it unlinks, and
/// refuses entirely when there is nowhere to archive to.
#[test]
fn tmpfs_archives_large_idle_files_and_manifests_them() {
    let s = Scratch::new();
    let now = s.now();
    let tmp = s.home.join("tmp");
    let payload = vec![7u8; 3 * 1024 * 1024];
    file_at(&tmp.join("model.safetensors"), 48 * HOUR, now, &payload);
    file_at(&tmp.join("small.txt"), 48 * HOUR, now, b"tiny");
    file_at(&tmp.join("fresh.bin"), HOUR, now, &payload);
    cargo_target(&tmp.join("checkout-build"), 30 * DAY, now);

    let shield = s.shield(&[]);
    let policy = s.policy(PressureTier::Normal, false);
    let items = tmpfs(&s.ctx(&shield, &policy, now));

    let archived = items
        .iter()
        .find(|i| i.action == Action::ArchiveFile)
        .unwrap_or_else(|| panic!("the large idle file should be archived: {items:?}"));
    assert_eq!(archived.path, tmp.join("model.safetensors"));
    assert!(archived.actionable(), "{archived:?}");
    let day = DateTime::<Utc>::from(now)
        .format("lucinagc-%Y%m%d")
        .to_string();
    assert_eq!(
        archived.dest,
        Some(
            s.home
                .join("mnt/mybook/archive")
                .join(&day)
                .join("tmp")
                .join("model.safetensors")
        ),
        "the dated archive path"
    );
    let dest = archived
        .dest
        .clone()
        .expect("the archive item names its destination");
    let removed = items
        .iter()
        .find(|i| i.action == Action::DeleteDir)
        .expect("an idle cargo target in tmp is removed outright");
    assert_eq!(removed.path, tmp.join("checkout-build"));
    assert!(
        !paths(&items).contains(&tmp.join("small.txt")),
        "a small file is not worth the risk"
    );
    assert!(
        !paths(&items).contains(&tmp.join("fresh.bin")),
        "a file written an hour ago is in use"
    );

    let outcome = s.outcome(items);
    let before = outcome.reclaimable_bytes();
    assert!(before >= payload.len() as u64, "{before}");
    let report = clean(&outcome, &s.cfg, true);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.bytes_reclaimed, before);

    assert!(dest.is_file(), "the copy landed");
    assert_eq!(fs::read(&dest).expect("read copy"), payload, "losslessly");
    assert!(
        !tmp.join("model.safetensors").exists(),
        "and the source went"
    );
    let manifest = s
        .home
        .join("mnt/mybook/archive")
        .join(&day)
        .join("MANIFEST.txt");
    let text = fs::read_to_string(&manifest).expect("manifest");
    assert!(text.contains("model.safetensors"), "{text}");
    assert!(text.contains(&tmp.display().to_string()), "{text}");
    assert!(text.contains(&payload.len().to_string()), "{text}");
    assert!(
        tmp.join("small.txt").exists(),
        "a small file is not touched"
    );
    assert!(
        !tmp.join("checkout-build").exists(),
        "the idle target is gone"
    );
}

/// No archive volume, or an archive on the same filesystem: the file is reported, never deleted.
#[test]
fn without_a_real_archive_volume_tmp_files_are_only_reported() {
    let mut s = Scratch::new();
    let now = s.now();
    let tmp = s.home.join("tmp");
    file_at(
        &tmp.join("big.bin"),
        48 * HOUR,
        now,
        &vec![9u8; 2 * 1024 * 1024],
    );
    let shield = s.shield(&[]);
    let policy = s.policy(PressureTier::Normal, false);

    s.cfg.archive_root = None;
    let items = tmpfs(&s.ctx(&shield, &policy, now));
    let item = &items[0];
    assert_eq!(item.action, Action::ManualReview);
    assert_eq!(
        item.protected_reason.as_deref(),
        Some("no usable archive root")
    );
    assert!(!item.actionable());
    assert_eq!(s.outcome(items.clone()).reclaimable_bytes(), 0);
    let report = clean(&s.outcome(items), &s.cfg, true);
    assert_eq!(report.actions, 0, "a report is not an action");
    assert!(tmp.join("big.bin").exists(), "nothing was deleted");

    // An archive on the same filesystem buys no space at all: same answer.
    s.cfg.archive_root = Some(s.home.join("mnt/mybook/archive"));
    s.cfg.allow_same_fs_archive = false;
    let items = tmpfs(&s.ctx(&shield, &policy, now));
    assert_eq!(items[0].action, Action::ManualReview, "{items:?}");
    assert!(tmp.join("big.bin").exists());
}

/// The tiers are the whole point of measuring pressure: the same tree is left alone on a disk with
/// room and swept hard on one that is nearly full.
#[test]
fn a_fuller_disk_sweeps_harder() {
    let mut s = Scratch::new();
    let now = s.now();
    s.cfg.stale_target_hours = 7 * DAY;
    s.cfg.high = TierOverrides {
        stale_target_hours: Some(48),
        ..TierOverrides::default()
    };
    s.cfg.critical = TierOverrides {
        stale_target_hours: Some(12),
        keep_bin_backups: Some(1),
        ..TierOverrides::default()
    };

    let week = s.home.join("scratch/week/target");
    cargo_target(&week, 60 * HOUR, now);
    let today = s.home.join("scratch/today/target");
    cargo_target(&today, 20 * HOUR, now);

    let shield = s.shield(&[]);
    let collected = |tier: PressureTier| paths(&standalone(&s, &shield, tier));

    assert_eq!(
        collected(PressureTier::Normal),
        Vec::<PathBuf>::new(),
        "a week-old directory on a disk with room is still somebody's work"
    );
    assert_eq!(collected(PressureTier::High), vec![week.clone()]);
    let mut both = vec![week.clone(), today.clone()];
    both.sort();
    assert_eq!(collected(PressureTier::Critical), both);

    // The critical tier is aggressive by itself; the flag makes normal so.
    assert!(
        s.policy(PressureTier::Critical, false).aggressive,
        "critical implies aggressive"
    );
    assert!(!s.policy(PressureTier::High, false).aggressive);
    assert!(s.policy(PressureTier::Normal, true).aggressive);
}

/// The scan is a snapshot; the delete is not. An item that was idle and free when the sweep planned it
/// but has been touched (a build restarted) or opened by a live process before `--apply` reaches it must
/// survive the run.
#[test]
fn an_item_that_turns_dirty_after_the_scan_survives_a_plain_clean() {
    let s = Scratch::new();
    let now = s.now();
    cargo_target(&s.home.join("scratch/old/target"), 30 * DAY, now);
    cargo_target(&s.home.join("scratch/keep/target"), 30 * DAY, now);

    let shield = s.shield(&[]);
    let policy = s.policy(PressureTier::Normal, false);
    let items = standalone_targets(&s.ctx(&shield, &policy, now));
    assert_eq!(items.len(), 2, "{items:?}");
    let dirty = items
        .iter()
        .find(|i| i.path.ends_with("old/target"))
        .expect("old target collected")
        .path
        .clone();
    let idle = items
        .iter()
        .find(|i| i.path.ends_with("keep/target"))
        .expect("keep target collected")
        .path
        .clone();

    // A build restarts in `dirty`: its tree now trails the scan instant the outcome was stamped at.
    set_age(&dirty, 0, now + Duration::from_secs(60));

    let report = clean(&s.outcome_scanned_at(items, now), &s.cfg, true);
    assert!(
        dirty.is_dir(),
        "an item written after the scan must not be deleted by clean --apply"
    );
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.contains("modified after the scan") && e.contains("old/target")),
        "{:?}",
        report.errors
    );
    // Freshness revalidation is a guard, not a blanket refusal: the genuinely idle target still goes.
    assert!(!idle.exists(), "an untouched target is still reclaimed");
    assert_eq!(report.actions, 1, "{report:?}");
}

/// The other half of the apply-time window: a process opens the item after the scan. Only a fresh shield
/// re-check (`clean --apply` reads `/proc` again per item) can catch this, so it goes through
/// `clean_with_shield_recheck`.
#[test]
fn an_item_shielded_after_the_scan_survives_the_apply() {
    let s = Scratch::new();
    let now = s.now();
    cargo_target(&s.home.join("scratch/old/target"), 30 * DAY, now);
    let shield = s.shield(&[]);
    let policy = s.policy(PressureTier::Normal, false);
    let items = standalone_targets(&s.ctx(&shield, &policy, now));
    let held = items[0].path.clone();

    // Nothing changed on disk; the re-check just reports a compiler opened it before the wipe.
    let recheck = |path: &Path| -> ShieldDecision {
        if path == held.as_path() {
            ShieldDecision::Protected("a rustc has it open".to_string())
        } else {
            ShieldDecision::Allowed
        }
    };
    let report = clean_with_shield_recheck(
        &s.outcome_scanned_at(items, now),
        &s.cfg,
        true,
        Some(&recheck),
    );
    assert!(held.is_dir(), "a path that turned busy must not be deleted");
    assert_eq!(report.actions, 0, "nothing applied: {report:?}");
    assert_eq!(report.bytes_reclaimed, 0, "{report:?}");
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.contains("live process") && e.contains("rustc")),
        "{:?}",
        report.errors
    );
}

/// The idle probe is fail-closed: a tree too large to survey inside the stat budget is treated as busy,
/// so a target the collector could not finish reading is never collected — and never deleted.
#[test]
fn an_unfinishable_idle_probe_fails_closed() {
    let mut s = Scratch::new();
    let now = s.now();
    let target = s.home.join("scratch/old/target");
    cargo_target(&target, 30 * DAY, now);
    let shield = s.shield(&[]);
    let policy = s.policy(PressureTier::Normal, false);

    // Two stats cannot even get past the first level of this target: the probe must answer "busy".
    s.cfg.touch_probe_max_stats = 2;
    let items = standalone_targets(&s.ctx(&shield, &policy, now));
    assert!(
        items.is_empty(),
        "with no stat budget the target reads busy and is not collected: {items:?}"
    );
    assert!(target.is_dir(), "and it is certainly not deleted");

    // The same tree with the shipped budget: idle enough to be a candidate after all.
    s.cfg.touch_probe_max_stats = 50_000;
    let items = standalone_targets(&s.ctx(&shield, &policy, now));
    assert_eq!(paths(&items), vec![target.clone()], "{items:?}");
}

/// A pre-existing destination, or a symlink planted where the archive copy would go, is refused by the
/// atomic `create_new` open: the source stays put, nothing is reclaimed, and no foreign file is touched.
#[test]
fn an_archive_never_clobbers_or_follows_the_destination() {
    let s = Scratch::new();
    let now = s.now();
    let tmp = s.home.join("tmp");
    let payload = vec![7u8; 4096];
    file_at(&tmp.join("a.bin"), 48 * HOUR, now, &payload);
    file_at(&tmp.join("b.bin"), 48 * HOUR, now, &payload);

    let day = s
        .home
        .join("mnt/mybook/archive")
        .join("lucinagc-20260101")
        .join("tmp");
    fs::create_dir_all(&day).expect("mkdir day");

    // dest A is already a real file; dest B is a symlink to a bystander we must not overwrite or follow.
    let bystander = s.home.join("bystander.bin");
    fs::write(&bystander, b"do not touch").expect("bystander");
    let dest_a = day.join("a.bin");
    fs::write(&dest_a, b"existing").expect("pre-existing dest");
    let dest_b = day.join("b.bin");
    std::os::unix::fs::symlink(&bystander, &dest_b).expect("symlink dest");

    let archive_item = |src: &Path, dest: PathBuf| GcItem {
        category: Category::Tmpfs,
        path: src.to_path_buf(),
        bytes: payload.len() as u64,
        action: Action::ArchiveFile,
        reason: "large idle tmp file".to_string(),
        protected_reason: None,
        command: None,
        dest: Some(dest),
    };
    let items = vec![
        archive_item(&tmp.join("a.bin"), dest_a.clone()),
        archive_item(&tmp.join("b.bin"), dest_b.clone()),
    ];
    let report = clean_with_shield_recheck(&s.outcome_scanned_at(items, now), &s.cfg, true, None);

    assert_eq!(report.bytes_reclaimed, 0, "{report:?}");
    assert!(
        tmp.join("a.bin").exists() && tmp.join("b.bin").exists(),
        "a refused archive keeps both sources"
    );
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.contains("archive destination") && e.contains("a.bin")),
        "{:?}",
        report.errors
    );
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.contains("archive destination") && e.contains("b.bin")),
        "{:?}",
        report.errors
    );
    assert_eq!(
        fs::read(&dest_a).expect("read dest"),
        b"existing",
        "the pre-existing destination is untouched"
    );
    assert_eq!(
        fs::read(&bystander).expect("read bystander"),
        b"do not touch",
        "the symlinked destination is neither followed nor overwritten"
    );
}

/// An archive volume that cannot be written to must not cost the file: the copy cannot be made, so the
/// source is left in place and the failure is reported rather than silently reclaiming nothing.
#[test]
fn an_unwritable_archive_volume_keeps_the_source() {
    use std::os::unix::fs::PermissionsExt;

    let s = Scratch::new();
    let now = s.now();
    let tmp = s.home.join("tmp");
    file_at(&tmp.join("big.bin"), 48 * HOUR, now, &vec![7u8; 4096]);

    let archive = s.home.join("mnt/mybook/archive");
    fs::set_permissions(&archive, fs::Permissions::from_mode(0o500)).expect("chmod read-only");

    let dest = archive
        .join("lucinagc-20260101")
        .join("tmp")
        .join("big.bin");
    let items = vec![GcItem {
        category: Category::Tmpfs,
        path: tmp.join("big.bin"),
        bytes: 4096,
        action: Action::ArchiveFile,
        reason: "large idle tmp file".to_string(),
        protected_reason: None,
        command: None,
        dest: Some(dest),
    }];
    let report = clean_with_shield_recheck(&s.outcome_scanned_at(items, now), &s.cfg, true, None);

    fs::set_permissions(&archive, fs::Permissions::from_mode(0o755)).expect("restore perms");

    assert_eq!(report.bytes_reclaimed, 0, "{report:?}");
    assert!(
        !report.errors.is_empty(),
        "an unwritable archive must be reported: {report:?}"
    );
    assert!(
        tmp.join("big.bin").exists(),
        "the source survives an archive it could not make"
    );
}

/// A worktree whose root and a nested member both carry a `Cargo.toml` used to have the member's target
/// counted twice (once by the direct-child probe, once by the walk). It is a single item now, and the
/// dedup in `scan` means one apply pass finishes without tripping over a path it already removed.
#[test]
fn a_nested_manifest_member_target_is_counted_once() {
    let s = Scratch::new();
    let now = s.now();
    let wt = s.home.join("Projects/.worktrees/Repo/branch/wt");
    file_at(&wt.join("Cargo.toml"), 10 * DAY, now, b"[workspace]\n");
    let sub = wt.join("sub");
    file_at(&sub.join("Cargo.toml"), 10 * DAY, now, b"[package]\n");
    file_at(&sub.join("src/main.rs"), 10 * DAY, now, b"fn main() {}\n");
    cargo_target(&sub.join("target"), 10 * DAY, now);

    let shield = s.shield(&[]);
    let policy = s.policy(PressureTier::Normal, false);
    let items =
        lucina_garbage_collector::collectors::worktree_artifacts(&s.ctx(&shield, &policy, now));
    let sub_target = sub.join("target");
    let hits = items.iter().filter(|i| i.path == sub_target).count();
    assert_eq!(
        hits, 1,
        "the member target is planned exactly once: {items:?}"
    );

    let report = clean(&s.outcome(items), &s.cfg, true);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(!sub_target.exists(), "and the single apply pass removed it");
}

/// An external-command item with no argv must fail as a report, not as a panic: there is nothing to run,
/// and the sweep survives the whole run to say so.
#[test]
fn a_command_with_no_argv_is_reported_not_run() {
    let s = Scratch::new();
    let now = s.now();
    let items = vec![GcItem {
        category: Category::Docker,
        path: s.home.join("var-lib-docker"),
        bytes: 0,
        action: Action::ExternalCommand,
        reason: "would prune images".to_string(),
        protected_reason: None,
        command: Some(vec![]),
        dest: None,
    }];
    let report = clean(&s.outcome_scanned_at(items, now), &s.cfg, true);
    assert_eq!(report.bytes_reclaimed, 0, "{report:?}");
    assert!(
        report.errors.iter().any(|e| e.contains("empty argv")),
        "an empty argv is a reported skip, not a crash: {:?}",
        report.errors
    );
}

fn standalone(
    s: &Scratch,
    shield: &lucina_garbage_collector::shield::ActiveShield,
    tier: PressureTier,
) -> Vec<lucina_garbage_collector::GcItem> {
    let policy = s.policy(tier, false);
    lucina_garbage_collector::collectors::standalone_targets(&s.ctx(shield, &policy, s.now()))
}
