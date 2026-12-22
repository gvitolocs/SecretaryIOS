//! The sweeps against real directories: what a collector names, what it refuses to name, and what
//! `--apply` actually does.

mod common;

use std::fs;
use std::path::Path;

use common::{cargo_target, file_at, only, paths, project, Scratch, DAY, HOUR};
use lucina_garbage_collector::collectors::{standalone_targets, worktree_artifacts};
use lucina_garbage_collector::{clean, scan, Action, Category, PressureTier};

/// Standalone roots are where throwaway builds live. The collector may only name a directory cargo
/// itself made, and only when nothing has touched it for a week — the notes and scripts next to it
/// are the reason the age and signature tests exist.
#[test]
fn a_stale_cargo_target_goes_and_its_siblings_stay() {
    let mut s = Scratch::new();
    let now = s.now();
    s.cfg.stale_target_hours = DAY;

    let old = s.home.join("scratch/old");
    cargo_target(&old.join("target"), 30 * DAY, now);
    file_at(
        &old.join("NOTES.md"),
        30 * DAY,
        now,
        b"why this build matters\n",
    );
    file_at(
        &old.join("build.sh"),
        30 * DAY,
        now,
        b"#!/bin/sh\ncargo build --release\n",
    );
    file_at(&old.join("run.log"), 30 * DAY, now, b"compiling\n");
    // Idle but not a build directory.
    file_at(&old.join("plain/data.bin"), 30 * DAY, now, b"x");
    // Recently built: rebuildable, but the owner is still working here.
    cargo_target(&s.home.join("scratch/fresh/target"), HOUR, now);

    let shield = s.shield(&[]);
    let policy = s.policy(PressureTier::Normal, false);
    let ctx = s.ctx(&shield, &policy, now);
    let items = standalone_targets(&ctx);

    assert_eq!(
        paths(&items),
        vec![old.join("target")],
        "only the idle cargo target is a candidate"
    );
    assert_eq!(items[0].action, Action::DeleteDir);
    assert!(items[0].actionable(), "{:?}", items[0].protected_reason);
    assert!(
        items[0].bytes >= 4096 + 2048,
        "the target's bytes are counted: {}",
        items[0].bytes
    );
    assert!(items[0].reason.contains("untouched"), "{}", items[0].reason);

    // The sweep removes the target and nothing else.
    let report = clean(&s.outcome(items), &s.cfg, true);
    assert!(report.applied, "{report:?}");
    assert_eq!(report.actions, 1);
    assert!(!old.join("target").exists(), "the target is gone");
    for sibling in ["NOTES.md", "build.sh", "run.log"] {
        assert!(old.join(sibling).is_file(), "{sibling} survived the sweep");
    }
    assert!(old.join("plain/data.bin").is_file(), "plain data survived");
    assert!(
        s.home.join("scratch/fresh/target").is_dir(),
        "a fresh target is nobody's business"
    );
}

/// A symlink standing where a target used to be is not a target: removing it follows it.
#[test]
fn a_symlinked_target_is_never_a_candidate() {
    let s = Scratch::new();
    let now = s.now();
    let real = s.home.join("scratch/real/target");
    cargo_target(&real, 30 * DAY, now);
    std::os::unix::fs::symlink(&real, s.home.join("scratch/linked")).expect("symlink");

    let shield = s.shield(&[]);
    let policy = s.policy(PressureTier::Normal, false);
    let items = standalone_targets(&s.ctx(&shield, &policy, now));
    assert_eq!(
        paths(&items),
        vec![real],
        "the real directory, never the link"
    );

    // And the shield's own answer for a link, whatever the collector decides to walk.
    assert_eq!(
        shield.check_path(&s.home.join("scratch/linked")).reason(),
        Some("candidate is a symlink")
    );
}

/// Kondo's rule: build output is only disposable where a manifest says which tool made it. Each
/// ecosystem's marker opens a fixed list of artifact names, and no source, manifest or `.git` is on
/// that list.
#[test]
fn worktree_artifacts_follow_their_project_markers() {
    let s = Scratch::new();
    let now = s.now();
    let root = s.home.join("Projects/.worktrees/Repo/branch");

    project(
        &root.join("rust"),
        Path::new("Cargo.toml"),
        Path::new("target"),
        10 * DAY,
        now,
    );
    // A workspace member builds next to its own manifest.
    project(
        &root.join("rust/crates/m1"),
        Path::new("Cargo.toml"),
        Path::new("target"),
        10 * DAY,
        now,
    );
    project(
        &root.join("web"),
        Path::new("package.json"),
        Path::new("node_modules"),
        10 * DAY,
        now,
    );
    file_at(&root.join("web/dist/app.js"), 10 * DAY, now, b"bundle\n");
    file_at(&root.join("web/.next/BUILD_ID"), 10 * DAY, now, b"id\n");
    project(
        &root.join("droid"),
        Path::new("build.gradle"),
        Path::new("app/build"),
        10 * DAY,
        now,
    );
    file_at(
        &root.join("droid/.gradle/file.lock"),
        10 * DAY,
        now,
        b"lock\n",
    );
    project(
        &root.join("py"),
        Path::new("pyproject.toml"),
        Path::new(".pytest_cache/v/cache"),
        10 * DAY,
        now,
    );
    // Built this morning: still in use by the work that built it.
    project(
        &root.join("hot"),
        Path::new("Cargo.toml"),
        Path::new("target"),
        HOUR,
        now,
    );
    // A directory named target with no manifest above it is not proof of anything.
    cargo_target(&root.join("orphan/target"), 10 * DAY, now);

    let shield = s.shield(&[]);
    let policy = s.policy(PressureTier::Normal, false);
    let items = worktree_artifacts(&s.ctx(&shield, &policy, now));
    let found = paths(&items);
    let expect = |path: std::path::PathBuf| {
        assert!(
            found.contains(&path),
            "missing {}: {found:?}",
            path.display()
        )
    };
    expect(root.join("rust/target"));
    expect(root.join("rust/crates/m1/target"));
    expect(root.join("web/node_modules"));
    expect(root.join("web/dist"));
    expect(root.join("web/.next"));
    expect(root.join("droid/app/build"));
    expect(root.join("droid/.gradle"));
    expect(root.join("py/.pytest_cache"));
    assert!(
        !found.contains(&root.join("hot/target")),
        "a target built an hour ago is not stale: {found:?}"
    );
    assert!(
        !found.contains(&root.join("orphan/target")),
        "no marker, no claim: {found:?}"
    );
    for item in &items {
        assert_eq!(item.action, Action::DeleteDir);
        assert!(item.actionable(), "{item:?}");
        assert_eq!(item.category, Category::WorktreeArtifacts);
    }

    // Dry run first: the plan is a report, not an action.
    let dry = clean(&s.outcome(items.clone()), &s.cfg, false);
    assert!(!dry.applied);
    assert!(dry.actions >= items.len());
    assert!(dry.bytes_reclaimed > 0, "{dry:?}");
    for item in &items {
        assert!(
            item.path.exists(),
            "{} survived a dry run",
            item.path.display()
        );
    }

    // Applied: artifacts gone, sources and history intact.
    let wet = clean(&s.outcome(items), &s.cfg, true);
    assert!(wet.applied);
    assert!(
        wet.errors.is_empty(),
        "errors on a clean tree: {:?}",
        wet.errors
    );
    assert!(!root.join("rust/target").exists());
    assert!(!root.join("web/node_modules").exists());
    assert!(!root.join("droid/app/build").exists());
    for kept in [
        "rust/Cargo.toml",
        "rust/src/main.rs",
        "rust/.git/objects/pack",
        "web/package.json",
        "web/src/main.rs",
        "droid/build.gradle",
        "py/pyproject.toml",
        "hot/target",
        "orphan/target",
    ] {
        assert!(root.join(kept).exists(), "{kept} must survive");
    }
}

/// The guard the whole tool rests on: a path a live process is using is not deleted, at any depth,
/// and a protected root is not touched even when every other test says it is garbage.
#[test]
fn the_shield_holds_back_what_a_live_process_or_a_protected_root_owns() {
    let mut s = Scratch::new();
    let now = s.now();
    let root = s.home.join("scratch/old");
    cargo_target(&root.join("target"), 30 * DAY, now);
    let lane = s.home.join("scratch/offload/lane/target");
    cargo_target(&lane, 30 * DAY, now);
    let other = root.join("plain/target");
    cargo_target(&other, 30 * DAY, now);
    s.cfg
        .protected_paths
        .push(s.home.join("scratch/offload/lane"));

    // A compiler holding one artifact file, and an agent whose cwd is another target.
    let held = root.join("target/debug/deps/libthing-1.rlib");
    let agent = other.join("debug/deps");
    let shield = s.shield(&[&held, &agent]);
    let policy = s.policy(PressureTier::Normal, false);
    let items = standalone_targets(&s.ctx(&shield, &policy, now));
    assert_eq!(items.len(), 3, "{:?}", paths(&items));

    let blocked = |path: &Path| -> String {
        items
            .iter()
            .find(|i| i.path == path)
            .unwrap_or_else(|| panic!("{path:?} was not reported"))
            .protected_reason
            .clone()
            .unwrap_or_else(|| panic!("{path:?} was left actionable"))
    };
    // An ancestor of a file cargo has open: deleting it takes the object the process is writing.
    let held_reason = blocked(&root.join("target"));
    assert!(
        held_reason.contains("live process"),
        "unexpected reason: {held_reason}"
    );
    // A directory the agent is inside (candidate == the active path's ancestor).
    assert!(!blocked(&other).is_empty());
    // Inside a protected root.
    assert!(
        blocked(&lane).contains("protected root"),
        "{}",
        blocked(&lane)
    );

    let outcome = s.outcome(items);
    assert_eq!(outcome.reclaimable_bytes(), 0, "nothing held is counted");
    assert_eq!(outcome.protected_count(), 3);
    let report = clean(&outcome, &s.cfg, true);
    assert_eq!(report.actions, 0, "{report:?}");
    assert!(root.join("target").is_dir(), "an in-use target survives");
    assert!(other.is_dir(), "an agent's target survives");
    assert!(lane.is_dir(), "a protected lane checkout survives");
}

/// The redundant direct-child manifest probe that used to live in `artifacts_in` made a workspace
/// member's `target` a candidate twice. `scan` dedups by path, so the member target is planned once and a
/// single `--apply` pass removes it without tripping over a second, already-gone copy.
#[test]
fn a_nested_member_target_is_scanned_once_and_applies_clean() {
    let s = Scratch::new();
    let now = s.now();
    let wt = s.home.join("Projects/.worktrees/Repo/branch/wt");
    file_at(&wt.join("Cargo.toml"), 10 * DAY, now, b"[workspace]\n");
    let sub = wt.join("sub");
    file_at(&sub.join("Cargo.toml"), 10 * DAY, now, b"[package]\n");
    file_at(&sub.join("src/main.rs"), 10 * DAY, now, b"fn main() {}\n");
    cargo_target(&sub.join("target"), 10 * DAY, now);

    let shield = s.shield(&[]);
    let outcome = scan(
        &s.cfg,
        &shield,
        false,
        Some(Category::WorktreeArtifacts),
        now,
    )
    .expect("scan");
    let sub_target = sub.join("target");
    let hits = outcome
        .items
        .iter()
        .filter(|i| i.path == sub_target)
        .count();
    assert_eq!(
        hits,
        1,
        "sub/target must be planned exactly once: {:?}",
        paths(&outcome.items)
    );

    let report = clean(&outcome, &s.cfg, true);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(!sub_target.exists(), "and the apply pass removed it");
}
#[test]
fn scan_can_narrow_to_one_area() {
    let s = Scratch::new();
    let now = s.now();
    cargo_target(&s.home.join("scratch/old/target"), 30 * DAY, now);
    file_at(
        &s.home.join(".qoder/logs/session-1.jsonl"),
        30 * DAY,
        now,
        b"{}\n",
    );
    fs::write(
        s.home
            .join(".local/bin/lucina-agentd.bak-20261201T000000Z-pre-aaa"),
        b"elf",
    )
    .unwrap();
    let shield = s.shield(&[]);

    let outcome = scan(&s.cfg, &shield, false, Some(Category::AgentDebris), now).expect("scan");
    assert!(!outcome.items.is_empty(), "{outcome:?}");
    for item in only(&outcome.items, Category::AgentDebris) {
        assert_eq!(item.category, Category::AgentDebris);
    }
    assert_eq!(
        outcome.items.len(),
        outcome
            .items
            .iter()
            .filter(|i| i.category == Category::AgentDebris)
            .count()
    );
    assert_eq!(outcome.tier, PressureTier::from_pct(outcome.use_pct));
    assert_eq!(
        outcome.policy.tier, outcome.tier,
        "the policy the report carries is the one the disk selected"
    );
    assert_eq!(
        outcome
            .items
            .iter()
            .filter(|i| i.action == Action::DeleteFile)
            .count(),
        outcome.items.len(),
        "agent debris is file-sized: logs and rollback copies"
    );
}
