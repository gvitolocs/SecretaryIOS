//! The caches, the rollback pile, the `/tmp` guard and the pressure tiers — the parts of the sweep
//! that trade bytes against the risk of being wrong.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use common::{cargo_target, file_at, paths, set_age, Scratch, DAY, HOUR};
use lucina_garbage_collector::collectors::{agent_debris, build_caches, sccache_evictions, tmpfs};
use lucina_garbage_collector::config::TierOverrides;
use lucina_garbage_collector::{clean, Action, PressureTier};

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

fn standalone(
    s: &Scratch,
    shield: &lucina_garbage_collector::shield::ActiveShield,
    tier: PressureTier,
) -> Vec<lucina_garbage_collector::GcItem> {
    let policy = s.policy(tier, false);
    lucina_garbage_collector::collectors::standalone_targets(&s.ctx(shield, &policy, s.now()))
}
