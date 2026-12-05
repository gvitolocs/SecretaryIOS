//! A repo's pipeline rules: `.lucina/pipeline.toml`, read from the trunk (so a branch can't
//! loosen the gates it is checked with), and which gates a change needs.
//!
//! ```toml
//! trunk = "main"                 # default: origin's HEAD, else main
//!
//! [merge]
//! diffgate = true                # diffgate over the merged range (default true)
//! cargo = "check"                # compile only: the session ran the tests in its workspace
//!                                # "touched" (the default) also tests each touched crate;
//!                                # "none" runs no cargo gate (`--full` still tests touched crates)
//! timeout_min = 45               # per gate
//! skip = ["firmware/lucinavoice"] # crate dirs the cargo gates leave alone (other toolchains)
//! test_skip = ["crates/big"]     # crate dirs left out of the test gate only (still checked, unless cargo = "none")
//! gate_files = ["tools/gates/"]  # extra files the gates call (plain path, or `dir/` / `dir/**` prefix); changing one,
//!                                # or anything in `.lucina/` or a script a `[[gate]]` run command names, needs
//!                                # `lagent merge --allow gate-change="why"`
//!
//! [[gate]]                       # extra gates, run when a changed path starts with one of `paths`
//! name = "web build"
//! paths = ["web/", "packages/lucina-stage/"]
//! run = "cd web && npm ci --prefer-offline && npm run build"
//!
//! [deploy.lucina-agentd]         # what `lagent deploy lucina-agentd` runs from main's tip
//! build = "cargo build --release -p lucina-agentd"
//! install = "deploy/lucina-agentd/install.sh"
//! env = ["DEPLOY_HOST"]          # extra names from agentd's own environment, passed to this
//!                                # recipe's deploy job only (and through the denylist)
//! ```

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

pub const FILE: &str = ".lucina/pipeline.toml";

fn yes() -> bool {
    true
}

fn touched() -> String {
    "touched".into()
}

fn forty_five() -> u64 {
    45
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct MergeRules {
    #[serde(default = "yes")]
    pub diffgate: bool,
    #[serde(default = "touched")]
    pub cargo: String,
    #[serde(default = "forty_five")]
    pub timeout_min: u64,
    #[serde(default)]
    pub skip: Vec<String>,
    #[serde(default)]
    pub test_skip: Vec<String>,
    /// Extra files the gates call (helper scripts, tools): a plain path, or a prefix ending in
    /// `/` or `/**`. Together with `.lucina/` and the scripts named by `[[gate]]` `run` commands
    /// they are the "gate files" of [`gate_files_changed`].
    #[serde(default)]
    pub gate_files: Vec<String>,
}

impl Default for MergeRules {
    fn default() -> Self {
        MergeRules {
            diffgate: true,
            cargo: touched(),
            timeout_min: 45,
            skip: Vec::new(),
            test_skip: Vec::new(),
            gate_files: Vec::new(),
        }
    }
}

/// What `[merge] cargo` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CargoMode {
    /// Compile only.
    Check,
    /// Compile, and test each touched crate.
    Touched,
    /// No cargo gate (`--full` still tests the touched crates).
    None,
}

/// The accepted `cargo` values, for error messages.
pub const CARGO_VALUES: &str = "check, touched, none";

/// `"off"` is the older spelling of `"none"` and is still read as such.
pub fn cargo_mode(value: &str) -> Option<CargoMode> {
    match value {
        "check" => Some(CargoMode::Check),
        "touched" => Some(CargoMode::Touched),
        "none" | "off" => Some(CargoMode::None),
        _ => None,
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct GateRule {
    pub name: String,
    #[serde(default)]
    pub paths: Vec<String>,
    pub run: String,
    #[serde(default)]
    pub timeout_min: Option<u64>,
    /// `queue = "long" | "none"`: opt the gate in or out of the bq slot it waits for before its
    /// clock starts. Absent: derived from the command ([`takes_slot`]).
    #[serde(default)]
    pub queue: Option<GateQueue>,
}

/// `queue = "long" | "none"` of a `[[gate]]`: whether the gate command waits for a bq `long` slot
/// before its clock starts (LA-C038, WORK-26).
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
pub enum GateQueue {
    #[serde(rename = "long")]
    Long,
    #[serde(rename = "none")]
    Off,
}

/// Does a gate command take a bq slot before its clock starts? An explicit `queue` decides. Without
/// one, a command that runs `scripts/check-fast` (any path ending in `check-fast`) or `cargo`, as the
/// command of any step of a `;`, `&&`, `||`, `|` or multi-line command, is a build or a check and
/// does; everything else (the GitHub poll, `diffgate`, `sleep`, a shell test) does not.
pub fn takes_slot(run: &str, queue: Option<GateQueue>) -> bool {
    match queue {
        Some(GateQueue::Long) => return true,
        Some(GateQueue::Off) => return false,
        None => {}
    }
    run.split([';', '&', '|', '\n', '(', ')', '{', '}'])
        .any(|step| {
            let mut words = step.split_whitespace().peekable();
            // Leading `NAME=value` words and the wrappers that only start another command.
            while let Some(w) = words.peek() {
                let assignment = w.split_once('=').is_some_and(|(n, _)| {
                    !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                });
                if !(assignment || matches!(*w, "env" | "exec" | "command" | "time" | "nice")) {
                    break;
                }
                words.next();
            }
            let mut first = words.next().unwrap_or("");
            if matches!(first, "bash" | "sh") {
                first = words.find(|w| !w.starts_with('-')).unwrap_or("");
            }
            let name = first.trim_matches(|c| c == '"' || c == '\'');
            let base = name.rsplit('/').next().unwrap_or(name);
            base == "cargo" || base == "check-fast"
        })
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct DeployRule {
    #[serde(default)]
    pub build: Option<String>,
    pub install: String,
    #[serde(default)]
    pub health: Option<String>,
    #[serde(default)]
    pub timeout_min: Option<u64>,
    /// `env = ["NAME", …]`: names taken from agentd's own environment that this recipe's
    /// deploy job passes to its commands, on top of the built allowlist. They pass the
    /// denylist — that is the point of declaring them.
    #[serde(default)]
    pub env: Vec<String>,
}

/// `[attribution]`: which model ids the commit ledger knows ([`crate::ledger`]).
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Attribution {
    /// `[attribution.models]`: model id to the name its `Co-Authored-By` trailer carries. When the
    /// trunk's file has no such table the ledger uses its built-in default.
    #[serde(default)]
    pub models: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Rules {
    #[serde(default)]
    pub trunk: Option<String>,
    #[serde(default)]
    pub merge: MergeRules,
    #[serde(default, rename = "gate")]
    pub gates: Vec<GateRule>,
    #[serde(default)]
    pub deploy: BTreeMap<String, DeployRule>,
    #[serde(default)]
    pub attribution: Attribution,
}

impl Rules {
    pub fn parse(text: &str) -> Result<Rules, String> {
        let rules: Rules = toml::from_str(text).map_err(|e| format!("{FILE}: {e}"))?;
        if cargo_mode(&rules.merge.cargo).is_none() {
            return Err(format!(
                "{FILE}: [merge] cargo = {:?} is not a known value; accepted values: {CARGO_VALUES}",
                rules.merge.cargo
            ));
        }
        Ok(rules)
    }
}

/// One crate of the repo: its directory (relative, no trailing slash; `""` = root), its
/// package name, and whether it is outside the root workspace (not one of its members:
/// tested with `--manifest-path`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crate {
    pub dir: String,
    pub name: String,
    pub standalone: bool,
}

/// A crate from its `Cargo.toml`, if it is a package.
pub fn crate_of(dir: &str, manifest: &str) -> Option<Crate> {
    let v: toml::Value = toml::from_str(manifest).ok()?;
    let name = v.get("package")?.get("name")?.as_str()?.to_string();
    let standalone = !dir.is_empty() && v.get("workspace").is_some();
    Some(Crate {
        dir: dir.to_string(),
        name,
        standalone,
    })
}

/// The crate a path belongs to: the deepest crate directory that contains it.
pub fn owner<'a>(path: &str, crates: &'a [Crate]) -> Option<&'a Crate> {
    crates
        .iter()
        .filter(|c| c.dir.is_empty() || path.starts_with(&format!("{}/", c.dir)))
        .max_by_key(|c| c.dir.len())
}

/// A gate to run: its name, the shell command and its time limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    pub name: String,
    pub run: String,
    pub timeout_min: u64,
    /// Waits for a bq slot before its clock starts (see takes_slot, LA-C038).
    pub slot: bool,
}

/// The gates a change needs, cheapest first, so a refusal costs seconds, not a test run:
/// diffgate over `range`, the workspace check, then (`cargo = "touched"`) the tests of the
/// touched workspace crates, each touched standalone crate (checked, or tested), and the
/// declared gates whose paths it touches. A repo with crates but no root `Cargo.toml` is
/// planned by [`plan_in`] over its candidate tree (CRCI-08).
pub fn plan(
    rules: &Rules,
    changed: &[String],
    crates: &[Crate],
    has_workspace: bool,
    range: &str,
    allow: &[String],
) -> Vec<Gate> {
    plan_with(rules, changed, crates, has_workspace, range, allow, false).0
}

/// A file of the candidate tree, by its repo-relative path: its text, or `None` when it is not there.
pub type Tree<'a> = &'a dyn Fn(&str) -> Option<String>;

/// [`plan`] with `--full` (`full`: run the tests of touched crates whatever `cargo` says), and
/// the log lines saying which cargo gate runs or is skipped and which setting decided it.
pub fn plan_with(
    rules: &Rules,
    changed: &[String],
    crates: &[Crate],
    has_workspace: bool,
    range: &str,
    allow: &[String],
    full: bool,
) -> (Vec<Gate>, Vec<String>) {
    plan_in(
        rules,
        changed,
        crates,
        has_workspace,
        range,
        allow,
        full,
        None,
    )
}

/// Where a changed path of a repo without a root `Cargo.toml` is built (CRCI-08).
#[derive(Debug)]
struct Home {
    /// The directory of the manifest the cargo call names with `--manifest-path`.
    manifest: String,
    /// The crate's directory (the workspace root, for the workspace's own files): what
    /// `test_skip` matches.
    dir: String,
    /// The member to name with `-p`; `None`: the whole manifest.
    package: Option<String>,
    /// `manifest` is a workspace root.
    workspace: bool,
}

/// What the cargo calls of one manifest name: some members, or the whole of it.
#[derive(Debug, Default)]
struct Target {
    workspace: bool,
    whole: bool,
    packages: BTreeSet<String>,
}

fn join(dir: &str, file: &str) -> String {
    if dir.is_empty() {
        file.to_string()
    } else {
        format!("{dir}/{file}")
    }
}

fn parent(dir: &str) -> &str {
    dir.rsplit_once('/').map_or("", |(d, _)| d)
}

/// `a/./b/../c` as `a/c`; `None` when it climbs out of the repo.
fn normalize(path: &str) -> Option<String> {
    let mut out: Vec<&str> = Vec::new();
    for s in path.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                out.pop()?;
            }
            s => out.push(s),
        }
    }
    Some(out.join("/"))
}

/// A `[workspace]` `members` glob against a relative directory: `*` and `?` within one path
/// segment, `**` for any number of segments (character classes are not read).
fn glob(pattern: &str, path: &str) -> bool {
    fn segments(p: &[&str], s: &[&str]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(&"**"), _) => segments(&p[1..], s) || (!s.is_empty() && segments(p, &s[1..])),
            (Some(a), Some(b)) => chars(a.as_bytes(), b.as_bytes()) && segments(&p[1..], &s[1..]),
            _ => false,
        }
    }
    fn chars(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => chars(&p[1..], s) || (!s.is_empty() && chars(p, &s[1..])),
            (Some(b'?'), Some(_)) => chars(&p[1..], &s[1..]),
            (Some(a), Some(b)) => a == b && chars(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let p: Vec<&str> = pattern.split('/').collect();
    let s: Vec<&str> = path.split('/').collect();
    segments(&p, &s)
}

/// Is `rel` (relative to the workspace root) a member of `[workspace]` `ws`? Listed by name, or
/// matched by a glob and not excluded.
fn member_of(ws: &toml::Value, rel: &str) -> bool {
    let entries = |key: &str| -> Vec<String> {
        ws.get(key)
            .and_then(|m| m.as_array())
            .into_iter()
            .flatten()
            .filter_map(|m| m.as_str())
            .map(|m| m.trim_start_matches("./").trim_end_matches('/').to_string())
            .collect()
    };
    let members = entries("members");
    members.iter().any(|m| m == rel)
        || (members.iter().any(|m| glob(m, rel))
            && !entries("exclude")
                .iter()
                .any(|e| rel == e || rel.starts_with(&format!("{e}/"))))
}

/// The workspace root above the package in `dir`, as cargo finds it: the nearest manifest above
/// with a `[workspace]`, if it lists the package as a member.
fn workspace_above(dir: &str, tree: Tree) -> Option<String> {
    let mut up = dir;
    while !up.is_empty() {
        up = parent(up);
        let Some(text) = tree(&join(up, "Cargo.toml")) else {
            continue;
        };
        let Ok(v) = toml::from_str::<toml::Value>(&text) else {
            continue;
        };
        if let Some(ws) = v.get("workspace") {
            let rel = if up.is_empty() {
                dir
            } else {
                &dir[up.len() + 1..]
            };
            return member_of(ws, rel).then(|| up.to_string());
        }
    }
    None
}

/// The home of `path` in the candidate `tree`: the nearest `Cargo.toml` above it (manifests with
/// no `[package]` included). A package's path is built through the workspace it is a member of
/// (`-p`), else by the package's own manifest; a workspace root's own `Cargo.toml` or
/// `Cargo.lock` is the whole workspace. `None`: in no package (a path of a virtual workspace's
/// directory outside its members, or nothing above it).
fn home(path: &str, tree: Tree) -> Option<Home> {
    let mut dir = parent(path);
    loop {
        if let Some(text) = tree(&join(dir, "Cargo.toml")) {
            let v: toml::Value = toml::from_str(&text).ok()?;
            let own = path == join(dir, "Cargo.toml") || path == join(dir, "Cargo.lock");
            let ws = v.get("workspace").is_some();
            let package = v.get("package");
            let Some(name) = package.and_then(|p| p.get("name")).and_then(|n| n.as_str()) else {
                return (ws && own).then(|| Home {
                    manifest: dir.to_string(),
                    dir: dir.to_string(),
                    package: None,
                    workspace: true,
                });
            };
            if ws {
                return Some(Home {
                    manifest: dir.to_string(),
                    dir: dir.to_string(),
                    package: (!own).then(|| name.to_string()),
                    workspace: true,
                });
            }
            let root = match package
                .and_then(|p| p.get("workspace"))
                .and_then(|w| w.as_str())
            {
                Some(w) => normalize(&join(dir, w)),
                None => workspace_above(dir, tree),
            };
            return Some(match root {
                Some(root) => Home {
                    manifest: root,
                    dir: dir.to_string(),
                    package: Some(name.to_string()),
                    workspace: true,
                },
                None => Home {
                    manifest: dir.to_string(),
                    dir: dir.to_string(),
                    package: None,
                    workspace: false,
                },
            });
        }
        if dir.is_empty() {
            return None;
        }
        dir = parent(dir);
    }
}

/// One cargo call over `dir`'s manifest.
fn cargo_at(verb: &str, dir: &str, t: &Target) -> String {
    let mut run = format!(
        "cargo {verb} --quiet --manifest-path {}",
        shell_word(&join(dir, "Cargo.toml"))
    );
    if t.workspace && t.whole {
        run.push_str(" --workspace");
    } else if t.workspace {
        for p in &t.packages {
            run.push_str(&format!(" -p {}", shell_word(p)));
        }
    }
    run
}

/// [`plan_with`] over the candidate `tree`, which a repo without a root `Cargo.toml` needs
/// (CRCI-08): each changed path is built from its [`home`], one cargo call per manifest; a
/// changed `.rs`, `Cargo.toml` or `Cargo.lock` that is still in the candidate and in no package
/// is refused; a deleted one is gone with its crate (a deleted file of a crate that stays is
/// still that crate's). In such a repo `skip` drops every path under a skipped directory, crate
/// or not; with a root manifest it drops the crates whose directory it names. Without a `tree`
/// the plan is the root-manifest one.
#[allow(clippy::too_many_arguments)]
pub fn plan_in(
    rules: &Rules,
    changed: &[String],
    crates: &[Crate],
    has_workspace: bool,
    range: &str,
    allow: &[String],
    full: bool,
    tree: Option<Tree>,
) -> (Vec<Gate>, Vec<String>) {
    let t = rules.merge.timeout_min;
    let mode = cargo_mode(&rules.merge.cargo).unwrap_or(CargoMode::Touched);
    let mut gates = Vec::new();
    let mut notes = Vec::new();
    if rules.merge.diffgate {
        let mut run = format!("diffgate --repo . --range {range}");
        for a in allow.iter().filter(|a| !is_gate_change(a)) {
            run.push_str(&format!(" --allow {}", shell_quote(a)));
        }
        gates.push(Gate {
            name: "diffgate".into(),
            run,
            timeout_min: 10,
            slot: false,
        });
    }
    let run_check = mode != CargoMode::None;
    let tests = mode == CargoMode::Touched || full;
    let under = |list: &[String], dir: &str| list.iter().any(|s| dir == s.trim_end_matches('/'));
    let mut members = BTreeSet::new();
    let mut standalone = BTreeSet::new();
    let mut test_members = BTreeSet::new();
    let mut test_standalone = BTreeSet::new();
    let mut root_manifest = false;
    // CRCI-08: crates but no root Cargo.toml, so nothing to run `-p` from: see plan_in.
    let no_root = !has_workspace && !crates.is_empty() && !crates.iter().any(|c| c.dir.is_empty());
    let mut refused = Vec::new();
    let mut test_homes: BTreeMap<String, Target> = BTreeMap::new();
    let mut check_homes: BTreeMap<String, Target> = BTreeMap::new();
    let mut homes_touched = false;
    for p in changed {
        if p == "Cargo.toml" || p == "Cargo.lock" {
            root_manifest = true;
        }
        if let (true, Some(tree)) = (no_root, tree) {
            if rules
                .merge
                .skip
                .iter()
                .any(|s| p.starts_with(&format!("{}/", s.trim_end_matches('/'))))
            {
                continue;
            }
            let Some(h) = home(p, tree) else {
                let rust = p.ends_with(".rs")
                    || matches!(p.rsplit('/').next(), Some("Cargo.toml" | "Cargo.lock"));
                if (run_check || tests) && rust && tree(p).is_some() {
                    refused.push(format!(
                        "REFUSED: {p} is in no crate (no package's Cargo.toml above it, and the repo has no root Cargo.toml)"
                    ));
                }
                continue;
            };
            homes_touched = true;
            let homes = if tests && !under(&rules.merge.test_skip, &h.dir) {
                &mut test_homes
            } else if run_check {
                &mut check_homes
            } else {
                continue;
            };
            let target = homes.entry(h.manifest).or_default();
            target.workspace = h.workspace;
            match h.package {
                Some(name) => {
                    target.packages.insert(name);
                }
                None => target.whole = true,
            }
            continue;
        }
        if let Some(c) = owner(p, crates) {
            if under(&rules.merge.skip, &c.dir) {
                continue;
            }
            let tested = !under(&rules.merge.test_skip, &c.dir);
            if c.standalone {
                standalone.insert(c.dir.clone());
                if tested {
                    test_standalone.insert(c.dir.clone());
                }
            } else if !c.dir.is_empty() || !has_workspace {
                members.insert(c.name.clone());
                if tested {
                    test_members.insert(c.name.clone());
                }
            }
        }
    }
    if !refused.is_empty() {
        let echoes: Vec<String> = refused
            .iter()
            .map(|l| format!("echo {} >&2", shell_quote(l)))
            .collect();
        gates.push(Gate {
            name: "cargo (file in no crate)".into(),
            run: format!("{}; exit 1", echoes.join("; ")),
            timeout_min: 1,
            slot: false,
        });
        notes.extend(refused);
    }
    let cargo_setting = format!("cargo = {:?}", rules.merge.cargo);
    // Checks.
    if run_check {
        if has_workspace && (root_manifest || !members.is_empty()) {
            gates.push(Gate {
                name: "cargo check (workspace)".into(),
                run: "cargo check --quiet --workspace".into(),
                timeout_min: t,
                slot: true,
            });
        }
        // Crates the tests cover need no separate check; a crate left out of the tests (test_skip) is still checked.
        let check_members: Vec<&String> = members
            .iter()
            .filter(|m| !tests || !test_members.contains(*m))
            .collect();
        if !has_workspace && !check_members.is_empty() {
            let ps: Vec<String> = check_members.iter().map(|m| format!("-p {m}")).collect();
            gates.push(Gate {
                name: "cargo check (touched crates)".into(),
                run: format!("cargo check --quiet {}", ps.join(" ")),
                timeout_min: t,
                slot: true,
            });
        }
        for dir in standalone
            .iter()
            .filter(|d| !tests || !test_standalone.contains(*d))
        {
            gates.push(Gate {
                name: format!("cargo check ({dir})"),
                run: format!(
                    "cargo check --quiet --manifest-path {}",
                    shell_word(&format!("{dir}/Cargo.toml"))
                ),
                timeout_min: t,
                slot: true,
            });
        }
        for (dir, target) in &check_homes {
            gates.push(Gate {
                name: format!("cargo check ({dir})"),
                run: cargo_at("check", dir, target),
                timeout_min: t,
                slot: true,
            });
        }
    }
    // Tests.
    if tests {
        if !test_members.is_empty() {
            let ps: Vec<String> = test_members.iter().map(|m| format!("-p {m}")).collect();
            gates.push(Gate {
                name: "cargo test (touched crates)".into(),
                run: format!("cargo test --quiet {}", ps.join(" ")),
                timeout_min: t,
                slot: true,
            });
        }
        for dir in &test_standalone {
            gates.push(Gate {
                name: format!("cargo test ({dir})"),
                run: format!(
                    "cargo test --quiet --manifest-path {}",
                    shell_word(&format!("{dir}/Cargo.toml"))
                ),
                timeout_min: t,
                slot: true,
            });
        }
        for (dir, target) in &test_homes {
            gates.push(Gate {
                name: format!("cargo test ({dir})"),
                run: cargo_at("test", dir, target),
                timeout_min: t,
                slot: true,
            });
        }
    }
    let ran = |prefix: &str| gates.iter().any(|g| g.name.starts_with(prefix));
    notes.push(if !run_check {
        format!("cargo check: skipped ({cargo_setting})")
    } else if ran("cargo check") {
        format!("cargo check: runs ({cargo_setting})")
    } else {
        format!("cargo check: nothing to check ({cargo_setting}; no touched crate)")
    });
    notes.push(if ran("cargo test") {
        if mode == CargoMode::Touched {
            format!("cargo test: runs ({cargo_setting})")
        } else {
            format!("cargo test: runs (--full overrides {cargo_setting})")
        }
    } else if !tests {
        format!("cargo test: skipped ({cargo_setting}; --full runs the tests of touched crates)")
    } else if !members.is_empty() || !standalone.is_empty() || homes_touched {
        "cargo test: skipped (every touched crate is in test_skip)".to_string()
    } else {
        format!("cargo test: nothing to test ({cargo_setting}; no touched crate)")
    });
    for g in &rules.gates {
        if g.paths.is_empty()
            || changed
                .iter()
                .any(|p| g.paths.iter().any(|pre| p.starts_with(pre.as_str())))
        {
            gates.push(Gate {
                name: g.name.clone(),
                run: g.run.clone(),
                timeout_min: g.timeout_min.unwrap_or(t),
                slot: takes_slot(&g.run, g.queue),
            });
        }
    }
    (gates, notes)
}

/// The `--allow` rule that waives the gate-change refusal (it is ours, not a diffgate rule).
pub const GATE_CHANGE: &str = "gate-change";

/// The `--allow` rule a gate command reads from its environment (`LAGENT_ALLOW_SPEC_CHANGE`):
/// lagent does not decide what a specification is, it only carries the allow and logs it.
pub const SPEC_CHANGE: &str = "spec-change";

/// Is this `--allow` entry one of ours (gate-change, spec-change; with or without a reason),
/// not a diffgate rule?
fn is_gate_change(entry: &str) -> bool {
    [GATE_CHANGE, SPEC_CHANGE]
        .iter()
        .any(|r| entry == *r || entry.strip_prefix(r).is_some_and(|t| t.starts_with('=')))
}

/// The reason of a `<rule>=<reason>` entry; `None` when there is none or it is empty.
fn allow_reason(allow: &[String], rule: &str) -> Option<String> {
    allow
        .iter()
        .filter_map(|a| a.strip_prefix(rule).and_then(|t| t.strip_prefix('=')))
        .map(str::trim)
        .find(|r| !r.is_empty())
        .map(str::to_string)
}

/// The reason of a `gate-change=<reason>` entry; `None` when there is none or it is empty.
pub fn gate_change_reason(allow: &[String]) -> Option<String> {
    allow_reason(allow, GATE_CHANGE)
}

/// The reason of a `spec-change=<reason>` entry; `None` when there is none or it is empty.
pub fn spec_change_reason(allow: &[String]) -> Option<String> {
    allow_reason(allow, SPEC_CHANGE)
}

/// The environment of every gate command but diffgate: `LAGENT_ALLOW` (all entries, one per line,
/// as given) and `LAGENT_ALLOW_GATE_CHANGE` / `LAGENT_ALLOW_SPEC_CHANGE` when that rule has a reason.
pub fn allow_env(allow: &[String]) -> Vec<(String, String)> {
    let mut env = vec![("LAGENT_ALLOW".to_string(), allow.join("\n"))];
    if let Some(r) = gate_change_reason(allow) {
        env.push(("LAGENT_ALLOW_GATE_CHANGE".into(), r));
    }
    if let Some(r) = spec_change_reason(allow) {
        env.push(("LAGENT_ALLOW_SPEC_CHANGE".into(), r));
    }
    env
}

/// The file of a merge job's waivers (in the job directory) and the variable that names it for gate commands.
pub const WAIVERS_FILE: &str = "waivers.jsonl";
pub const WAIVERS_ENV: &str = "LAGENT_WAIVERS_FILE";

#[derive(serde::Serialize)]
struct Waiver<'a> {
    rule: &'a str,
    reason: &'a str,
    by: &'a str,
    job: &'a str,
}

/// One JSON line per `rule=reason` allow that has a reason, in the order given (every rule).
/// Split at the first `=`; the rule is trimmed, the reason kept as given. An entry without `=`,
/// with a blank reason or with a blank rule is not a waiver and gets no line.
pub fn waiver_lines(allow: &[String], by: &str, job: &str) -> Vec<String> {
    allow
        .iter()
        .filter_map(|a| {
            let (rule, reason) = a.split_once('=')?;
            let rule = rule.trim();
            if rule.is_empty() || reason.trim().is_empty() {
                return None;
            }
            serde_json::to_string(&Waiver {
                rule,
                reason,
                by,
                job,
            })
            .ok()
        })
        .collect()
}

/// The commit ledger's path for every gate command but diffgate (`LAGENT_COMMIT_LEDGER`).
pub const LEDGER_ENV: &str = "LAGENT_COMMIT_LEDGER";

/// Whose rules judge a merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulesSource {
    /// The trunk's `.lucina/pipeline.toml` (or the defaults when the trunk has none): always, but for the case below.
    Trunk,
    /// Bootstrap: the trunk has no pipeline file, the merge adds one and the job carries `gate-change=<reason>`.
    Candidate,
}

/// Which rules apply: the candidate's added file only when the trunk has none, the merge adds one and
/// there is a non-empty `gate-change` reason. A trunk that has a file is never overruled by the merge.
pub fn rules_source(trunk_has_file: bool, merge_adds_file: bool, allow: &[String]) -> RulesSource {
    if !trunk_has_file && merge_adds_file && gate_change_reason(allow).is_some() {
        RulesSource::Candidate
    } else {
        RulesSource::Trunk
    }
}

/// Does `path` match a `[merge] gate_files` entry: the same path, or under a `dir/` or `dir/**` prefix?
fn gate_file_matches(entry: &str, path: &str) -> bool {
    let prefix = entry.strip_suffix("**").unwrap_or(entry);
    if prefix.ends_with('/') {
        path.starts_with(prefix)
    } else {
        path == entry
    }
}

/// A script-like name: no extension (`scripts/check-fast`) or a script extension. Data files a gate
/// only reads (`test -f b.txt`, `Cargo.lock`) are not gate files; name those in `gate_files` if they matter.
fn is_script_name(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => {
            matches!(
                ext,
                "sh" | "bash" | "zsh" | "py" | "pl" | "rb" | "js" | "mjs" | "cjs" | "ts"
            )
        }
        _ => true,
    }
}

/// The files a gate `run` command names: whitespace-separated tokens (quotes, parentheses and `;`
/// trimmed, a leading `./` dropped) for which `exists` is true. Interpreters (`bash`), flags and
/// arguments are not files of the repo and fall away.
pub fn run_command_files(run: &str, exists: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut out = Vec::new();
    for tok in run.split_whitespace() {
        let tok = tok.trim_matches(|c| matches!(c, '"' | '\'' | '(' | ')' | ';'));
        let tok = tok.strip_prefix("./").unwrap_or(tok);
        if tok.is_empty() || tok.starts_with('-') || tok.starts_with('/') || tok.contains("..") {
            continue;
        }
        if is_script_name(tok) && exists(tok) && !out.iter().any(|o| o == tok) {
            out.push(tok.to_string());
        }
    }
    out
}

/// The changed files that are gate files: anything under `.lucina/`, a script a `[[gate]]` `run`
/// command names (`exists` says whether a token is a file of the candidate or the base), and the
/// paths of `[merge] gate_files`. Pure: the caller supplies `exists`.
pub fn gate_files_changed(
    rules: &Rules,
    changed: &[String],
    exists: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut scripts: BTreeSet<String> = BTreeSet::new();
    for g in &rules.gates {
        scripts.extend(run_command_files(&g.run, exists));
    }
    changed
        .iter()
        .filter(|f| {
            f.starts_with(".lucina/")
                || scripts.contains(f.as_str())
                || rules
                    .merge
                    .gate_files
                    .iter()
                    .any(|e| gate_file_matches(e, f))
        })
        .cloned()
        .collect()
}

/// `'…'` for a POSIX shell.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// `s` as one shell word: as it is when it needs no quoting (so the commands of ordinary paths
/// stay as they were), else [`shell_quote`]d.
fn shell_word(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./+@%:,=".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.to_string()
    } else {
        shell_quote(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crates() -> Vec<Crate> {
        vec![
            Crate {
                dir: "".into(),
                name: "root".into(),
                standalone: false,
            },
            Crate {
                dir: "crates/lucina-agentd".into(),
                name: "lucina-agentd".into(),
                standalone: false,
            },
            Crate {
                dir: "crates/lucina-agents".into(),
                name: "lucina-agents".into(),
                standalone: false,
            },
            Crate {
                dir: "crates/secretary-pixiv".into(),
                name: "secretary-pixiv".into(),
                standalone: true,
            },
        ]
    }

    fn gate_rules() -> Rules {
        let mut r = Rules::default();
        r.gates.push(GateRule {
            name: "proofs".into(),
            paths: vec![],
            run: "bash scripts/gate-github-checks.sh".into(),
            timeout_min: None,
            queue: None,
        });
        r.gates.push(GateRule {
            name: "fast".into(),
            paths: vec![],
            run: "scripts/check-fast --base HEAD^1 --merge-gate".into(),
            timeout_min: None,
            queue: None,
        });
        r.gates.push(GateRule {
            name: "apply".into(),
            paths: vec![],
            run: "(cd tools && bash scripts/x.sh apply)".into(),
            timeout_min: None,
            queue: None,
        });
        r
    }

    fn files(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    fn exists(p: &str) -> bool {
        matches!(
            p,
            "scripts/gate-github-checks.sh" | "scripts/check-fast" | "scripts/x.sh" | "tools/h.sh"
        )
    }

    #[test]
    fn no_gate_file_changed() {
        let r = gate_rules();
        let c = files(&["src/main.rs", "docs/a.md", "scripts/other.sh"]);
        assert!(gate_files_changed(&r, &c, &exists).is_empty());
    }

    #[test]
    fn pipeline_toml_and_lucina_dir_are_gate_files() {
        let r = gate_rules();
        let c = files(&["a.rs", ".lucina/pipeline.toml", ".lucina/other"]);
        assert_eq!(
            gate_files_changed(&r, &c, &exists),
            files(&[".lucina/pipeline.toml", ".lucina/other"])
        );
    }

    #[test]
    fn scripts_named_by_run_commands_are_gate_files() {
        let r = gate_rules();
        let c = files(&[
            "scripts/gate-github-checks.sh",
            "scripts/check-fast",
            "scripts/x.sh",
            "scripts/y.sh",
        ]);
        assert_eq!(
            gate_files_changed(&r, &c, &exists),
            files(&[
                "scripts/gate-github-checks.sh",
                "scripts/check-fast",
                "scripts/x.sh"
            ])
        );
        // Data files a gate only reads are not gate files.
        assert!(run_command_files("test -f b.txt", &|p| p == "b.txt").is_empty());
        // Interpreters, flags and arguments are not files.
        assert_eq!(
            run_command_files("bash scripts/x.sh apply", &exists),
            files(&["scripts/x.sh"])
        );
        assert_eq!(
            run_command_files("scripts/check-fast --base HEAD^1 --merge-gate", &exists),
            files(&["scripts/check-fast"])
        );
        assert_eq!(
            run_command_files("bash ./scripts/x.sh", &exists),
            files(&["scripts/x.sh"])
        );
    }

    #[test]
    fn gate_files_key_matches_paths_and_prefixes() {
        let mut r = gate_rules();
        r.merge.gate_files = files(&["tools/h.sh", "helpers/", "lib/**"]);
        let c = files(&[
            "tools/h.sh",
            "tools/h.sh.bak",
            "helpers/a/b.sh",
            "helpers",
            "lib/x/y",
            "libx/y",
        ]);
        assert_eq!(
            gate_files_changed(&r, &c, &exists),
            files(&["tools/h.sh", "helpers/a/b.sh", "lib/x/y"])
        );
        let t = Rules::parse("[merge]\ngate_files = [\"a/\"]\n").unwrap();
        assert_eq!(t.merge.gate_files, files(&["a/"]));
    }

    #[test]
    fn gate_change_allow_needs_a_reason_and_is_not_given_to_diffgate() {
        assert_eq!(
            gate_change_reason(&files(&["gate-change=second look"])),
            Some("second look".into())
        );
        assert_eq!(gate_change_reason(&files(&["gate-change="])), None);
        assert_eq!(gate_change_reason(&files(&["gate-change=  "])), None);
        assert_eq!(gate_change_reason(&files(&["gate-change"])), None);
        assert_eq!(gate_change_reason(&files(&["todo=docs"])), None);
        let g = plan(
            &Rules::default(),
            &files(&["a.md"]),
            &[],
            false,
            "A..B",
            &files(&["gate-change=why", "todo=docs"]),
        );
        assert_eq!(
            g[0].run,
            "diffgate --repo . --range A..B --allow 'todo=docs'"
        );
        let g = plan(
            &Rules::default(),
            &files(&["a.md"]),
            &[],
            false,
            "A..B",
            &files(&["gate-change=why"]),
        );
        assert_eq!(g[0].run, "diffgate --repo . --range A..B");
    }

    #[test]
    fn spec_change_is_ours_and_carried_to_gates_by_environment() {
        let a = files(&["spec-change=why", "gate-change=", "todo=docs"]);
        assert_eq!(spec_change_reason(&a), Some("why".into()));
        assert_eq!(spec_change_reason(&files(&["spec-change="])), None);
        assert_eq!(spec_change_reason(&files(&["spec-changed=x"])), None);
        let g = plan(&Rules::default(), &files(&["a.md"]), &[], false, "A..B", &a);
        assert_eq!(
            g[0].run,
            "diffgate --repo . --range A..B --allow 'todo=docs'"
        );
        assert_eq!(
            allow_env(&a),
            vec![
                (
                    "LAGENT_ALLOW".to_string(),
                    "spec-change=why\ngate-change=\ntodo=docs".to_string()
                ),
                ("LAGENT_ALLOW_SPEC_CHANGE".to_string(), "why".to_string())
            ]
        );
        assert_eq!(
            allow_env(&[]),
            vec![("LAGENT_ALLOW".to_string(), String::new())]
        );
    }

    #[test]
    fn rules_source_bootstraps_only_a_missing_trunk_file_with_an_allow() {
        let ok = files(&["gate-change=first pipeline file"]);
        let none = files(&[]);
        let empty = files(&["gate-change="]);
        assert_eq!(rules_source(false, true, &ok), RulesSource::Candidate);
        assert_eq!(rules_source(false, true, &none), RulesSource::Trunk);
        assert_eq!(rules_source(false, true, &empty), RulesSource::Trunk);
        assert_eq!(rules_source(false, false, &ok), RulesSource::Trunk);
        assert_eq!(rules_source(true, true, &ok), RulesSource::Trunk);
        assert_eq!(rules_source(true, false, &ok), RulesSource::Trunk);
    }

    #[test]
    fn rules_parse_with_defaults() {
        let r = Rules::parse("").unwrap();
        assert_eq!(r.merge, MergeRules::default());
        let r = Rules::parse(
            "trunk = \"main\"\n[merge]\ncargo = \"off\"\n[[gate]]\nname = \"web\"\npaths = [\"web/\"]\nrun = \"make web\"\n[deploy.lucina-agentd]\ninstall = \"deploy/x.sh\"\n",
        )
        .unwrap();
        assert_eq!(r.trunk.as_deref(), Some("main"));
        assert!(r.merge.diffgate);
        assert_eq!(r.gates[0].paths, vec!["web/".to_string()]);
        assert_eq!(r.deploy["lucina-agentd"].install, "deploy/x.sh");
        assert!(Rules::parse("[merge]\ncargo = 3").is_err());
    }

    #[test]
    fn a_deploy_recipe_declares_its_env_names() {
        let r = Rules::parse(
            "trunk = \"main\"\n[deploy.ios]\ninstall = \"deploy/x.sh\"\nenv = [\"FAKE_DEPLOY_CERT\", \"DEPLOY_HOST\"]\n",
        )
        .unwrap();
        assert_eq!(
            r.deploy["ios"].env,
            vec!["FAKE_DEPLOY_CERT".to_string(), "DEPLOY_HOST".to_string()]
        );
        let r =
            Rules::parse("trunk = \"main\"\n[deploy.ios]\ninstall = \"deploy/x.sh\"\n").unwrap();
        assert!(r.deploy["ios"].env.is_empty());
    }

    #[test]
    fn crate_manifests() {
        assert_eq!(
            crate_of("crates/a", "[package]\nname = \"a\"\n").unwrap(),
            Crate {
                dir: "crates/a".into(),
                name: "a".into(),
                standalone: false
            }
        );
        assert!(
            crate_of("crates/b", "[package]\nname = \"b\"\n[workspace]\n")
                .unwrap()
                .standalone
        );
        assert!(crate_of("", "[workspace]\nmembers = []\n").is_none());
    }

    #[test]
    fn the_deepest_crate_owns_a_path() {
        let c = crates();
        assert_eq!(
            owner("crates/lucina-agentd/src/lib.rs", &c).unwrap().name,
            "lucina-agentd"
        );
        assert_eq!(
            owner("crates/lucina-agents-x/src/lib.rs", &c).unwrap().name,
            "root"
        );
        assert_eq!(owner("README.md", &c).unwrap().name, "root");
    }

    #[test]
    fn gates_follow_the_change() {
        let mut r = Rules::default();
        r.gates.push(GateRule {
            name: "web".into(),
            paths: vec!["web/".into()],
            run: "make web".into(),
            timeout_min: None,
            queue: None,
        });
        let changed = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Rust crates: tests of the touched ones, then the workspace check, then diffgate.
        let g = plan(
            &r,
            &changed(&[
                "crates/lucina-agentd/src/a.rs",
                "crates/lucina-agents/src/b.rs",
            ]),
            &crates(),
            true,
            "A..B",
            &[],
        );
        let names: Vec<&str> = g.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "diffgate",
                "cargo check (workspace)",
                "cargo test (touched crates)"
            ]
        );
        assert_eq!(
            g[2].run,
            "cargo test --quiet -p lucina-agentd -p lucina-agents"
        );
        assert_eq!(g[0].run, "diffgate --repo . --range A..B");
        // Docs only: the root crate of a workspace isn't a package to test; diffgate still runs.
        let g = plan(
            &r,
            &changed(&["docs/x.md"]),
            &crates(),
            true,
            "A..B",
            &["todo=docs".into()],
        );
        assert_eq!(g.len(), 1);
        assert_eq!(
            g[0].run,
            "diffgate --repo . --range A..B --allow 'todo=docs'"
        );
        // A standalone crate and a declared gate.
        let g = plan(
            &r,
            &changed(&["crates/secretary-pixiv/src/x.rs", "web/src/a.ts"]),
            &crates(),
            true,
            "A..B",
            &[],
        );
        let names: Vec<&str> = g.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(
            names,
            ["diffgate", "cargo test (crates/secretary-pixiv)", "web"]
        );
        // The lock file alone: the workspace check.
        let g = plan(&r, &changed(&["Cargo.lock"]), &crates(), true, "A..B", &[]);
        assert_eq!(g[1].name, "cargo check (workspace)");
        // cargo = "check": compile only, whatever it touches.
        let mut fast = r.clone();
        fast.merge.cargo = "check".into();
        let g = plan(
            &fast,
            &changed(&[
                "crates/lucina-agentd/src/a.rs",
                "crates/secretary-pixiv/src/x.rs",
            ]),
            &crates(),
            true,
            "A..B",
            &[],
        );
        assert_eq!(
            g.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
            [
                "diffgate",
                "cargo check (workspace)",
                "cargo check (crates/secretary-pixiv)"
            ]
        );
        assert!(g.iter().all(|g| !g.run.contains("cargo test")));
        // A skipped crate (another toolchain) gets no cargo gate.
        r.merge.skip = vec!["crates/secretary-pixiv/".into()];
        let g = plan(
            &r,
            &changed(&["crates/secretary-pixiv/src/x.rs"]),
            &crates(),
            true,
            "A..B",
            &[],
        );
        assert_eq!(
            g.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
            ["diffgate"]
        );
        // cargo off, diffgate off: nothing.
        r.merge.cargo = "off".into();
        r.merge.diffgate = false;
        assert!(plan(
            &r,
            &changed(&["crates/lucina-agentd/src/a.rs"]),
            &crates(),
            true,
            "A..B",
            &[]
        )
        .is_empty());
    }

    #[test]
    fn cargo_values_are_validated() {
        assert_eq!(cargo_mode("check"), Some(CargoMode::Check));
        assert_eq!(cargo_mode("touched"), Some(CargoMode::Touched));
        assert_eq!(cargo_mode("none"), Some(CargoMode::None));
        assert_eq!(cargo_mode("off"), Some(CargoMode::None));
        assert_eq!(cargo_mode("nonee"), None);
        // Missing key: today's default, "touched".
        assert_eq!(
            Rules::parse("[merge]\ndiffgate = true\n")
                .unwrap()
                .merge
                .cargo,
            "touched"
        );
        for v in ["check", "touched", "none"] {
            assert_eq!(
                Rules::parse(&format!("[merge]\ncargo = \"{v}\"\n"))
                    .unwrap()
                    .merge
                    .cargo,
                v
            );
        }
        let e = Rules::parse("[merge]\ncargo = \"nope\"\n").unwrap_err();
        assert!(
            e.contains(".lucina/pipeline.toml")
                && e.contains("\"nope\"")
                && e.contains("check, touched, none"),
            "{e}"
        );
        let r = Rules::parse("[merge]\ntest_skip = [\"crates/lucina-agents\"]\n").unwrap();
        assert_eq!(r.merge.test_skip, vec!["crates/lucina-agents".to_string()]);
    }

    fn names(g: &[Gate]) -> Vec<&str> {
        g.iter().map(|g| g.name.as_str()).collect()
    }

    fn with(cargo: &str, test_skip: &[&str]) -> Rules {
        let mut r = Rules::default();
        r.merge.cargo = cargo.into();
        r.merge.test_skip = test_skip.iter().map(|s| s.to_string()).collect();
        r
    }

    fn two() -> Vec<String> {
        vec![
            "crates/lucina-agentd/src/a.rs".into(),
            "crates/lucina-agents/src/b.rs".into(),
        ]
    }

    #[test]
    fn cargo_none_runs_no_cargo_gate_but_diffgate_and_declared_gates() {
        let mut r = with("none", &[]);
        r.gates.push(GateRule {
            name: "web".into(),
            paths: vec!["web/".into()],
            run: "make web".into(),
            timeout_min: None,
            queue: None,
        });
        let mut ch = two();
        ch.push("crates/secretary-pixiv/src/x.rs".into());
        ch.push("web/a.ts".into());
        let (g, notes) = plan_with(&r, &ch, &crates(), true, "A..B", &[], false);
        assert_eq!(names(&g), ["diffgate", "web"]);
        assert_eq!(notes[0], "cargo check: skipped (cargo = \"none\")");
        assert!(
            notes[1].starts_with("cargo test: skipped (cargo = \"none\""),
            "{notes:?}"
        );
    }

    #[test]
    fn cargo_none_with_full_still_tests_touched_crates() {
        let mut ch = two();
        ch.push("crates/secretary-pixiv/src/x.rs".into());
        let (g, notes) = plan_with(
            &with("none", &["crates/lucina-agents"]),
            &ch,
            &crates(),
            true,
            "A..B",
            &[],
            true,
        );
        assert_eq!(
            names(&g),
            [
                "diffgate",
                "cargo test (touched crates)",
                "cargo test (crates/secretary-pixiv)"
            ]
        );
        assert_eq!(g[1].run, "cargo test --quiet -p lucina-agentd");
        assert_eq!(notes[0], "cargo check: skipped (cargo = \"none\")");
        assert_eq!(
            notes[1],
            "cargo test: runs (--full overrides cargo = \"none\")"
        );
    }

    #[test]
    fn check_and_touched_are_unchanged() {
        let (g, n) = plan_with(
            &with("check", &[]),
            &two(),
            &crates(),
            true,
            "A..B",
            &[],
            false,
        );
        assert_eq!(names(&g), ["diffgate", "cargo check (workspace)"]);
        assert_eq!(n[0], "cargo check: runs (cargo = \"check\")");
        assert!(n[1].starts_with("cargo test: skipped (cargo = \"check\""));
        let (g, n) = plan_with(
            &with("check", &[]),
            &two(),
            &crates(),
            true,
            "A..B",
            &[],
            true,
        );
        assert_eq!(
            names(&g),
            [
                "diffgate",
                "cargo check (workspace)",
                "cargo test (touched crates)"
            ]
        );
        assert_eq!(
            n[1],
            "cargo test: runs (--full overrides cargo = \"check\")"
        );
        let (g, n) = plan_with(
            &with("touched", &[]),
            &two(),
            &crates(),
            true,
            "A..B",
            &[],
            false,
        );
        assert_eq!(
            names(&g),
            [
                "diffgate",
                "cargo check (workspace)",
                "cargo test (touched crates)"
            ]
        );
        assert_eq!(
            g[2].run,
            "cargo test --quiet -p lucina-agentd -p lucina-agents"
        );
        assert_eq!(n[1], "cargo test: runs (cargo = \"touched\")");
    }

    #[test]
    fn test_skip_leaves_a_crate_out_of_the_test_gate_only() {
        let (g, _) = plan_with(
            &with("touched", &["crates/lucina-agents/"]),
            &two(),
            &crates(),
            true,
            "A..B",
            &[],
            false,
        );
        assert_eq!(
            names(&g),
            [
                "diffgate",
                "cargo check (workspace)",
                "cargo test (touched crates)"
            ]
        );
        assert_eq!(g[2].run, "cargo test --quiet -p lucina-agentd");
        // `skip` keeps its meaning: out of both.
        let mut r = with("touched", &[]);
        r.merge.skip = vec!["crates/lucina-agents".into()];
        let ch = vec!["crates/lucina-agents/src/b.rs".to_string()];
        assert_eq!(
            names(&plan_with(&r, &ch, &crates(), true, "A..B", &[], false).0),
            ["diffgate"]
        );
    }

    #[test]
    fn all_touched_crates_in_test_skip_skips_the_test_gate_with_a_reason() {
        let r = with(
            "touched",
            &["crates/lucina-agentd", "crates/secretary-pixiv"],
        );
        let ch = vec![
            "crates/lucina-agentd/src/a.rs".to_string(),
            "crates/secretary-pixiv/src/x.rs".to_string(),
        ];
        let (g, n) = plan_with(&r, &ch, &crates(), true, "A..B", &[], false);
        assert_eq!(
            names(&g),
            [
                "diffgate",
                "cargo check (workspace)",
                "cargo check (crates/secretary-pixiv)"
            ]
        );
        assert_eq!(
            n[1],
            "cargo test: skipped (every touched crate is in test_skip)"
        );
        // The whole workspace is never run instead.
        assert!(g
            .iter()
            .all(|g| !g.run.contains("--workspace") || g.run.starts_with("cargo check")));
    }

    #[test]
    fn a_test_skip_crate_is_still_checked_where_the_mode_checks() {
        let px = vec!["crates/secretary-pixiv/src/x.rs".to_string()];
        let skip = ["crates/secretary-pixiv"];
        // touched: standalone crate in test_skip gets a check gate and no test gate.
        let (g, n) = plan_with(
            &with("touched", &skip),
            &px,
            &crates(),
            true,
            "A..B",
            &[],
            false,
        );
        assert_eq!(
            names(&g),
            ["diffgate", "cargo check (crates/secretary-pixiv)"]
        );
        assert_eq!(n[0], "cargo check: runs (cargo = \"touched\")");
        assert_eq!(
            n[1],
            "cargo test: skipped (every touched crate is in test_skip)"
        );
        // check + --full: the same.
        let (g, n) = plan_with(
            &with("check", &skip),
            &px,
            &crates(),
            true,
            "A..B",
            &[],
            true,
        );
        assert_eq!(
            names(&g),
            ["diffgate", "cargo check (crates/secretary-pixiv)"]
        );
        assert_eq!(
            n[1],
            "cargo test: skipped (every touched crate is in test_skip)"
        );
        // none + --full: no check, no test.
        let (g, _) = plan_with(
            &with("none", &skip),
            &px,
            &crates(),
            true,
            "A..B",
            &[],
            true,
        );
        assert_eq!(names(&g), ["diffgate"]);
        // A workspace member in test_skip: the workspace check covers it, nothing else.
        let m = vec!["crates/lucina-agents/src/b.rs".to_string()];
        let (g, _) = plan_with(
            &with("touched", &["crates/lucina-agents"]),
            &m,
            &crates(),
            true,
            "A..B",
            &[],
            false,
        );
        assert_eq!(names(&g), ["diffgate", "cargo check (workspace)"]);
        // Without a workspace: a tested member needs no check, a test_skip member gets `cargo check -p`.
        let both = two();
        let (g, _) = plan_with(
            &with("touched", &["crates/lucina-agents"]),
            &both,
            &crates(),
            false,
            "A..B",
            &[],
            false,
        );
        assert_eq!(
            names(&g),
            [
                "diffgate",
                "cargo check (touched crates)",
                "cargo test (touched crates)"
            ]
        );
        assert_eq!(g[1].run, "cargo check --quiet -p lucina-agents");
        assert_eq!(g[2].run, "cargo test --quiet -p lucina-agentd");
    }

    fn fields(line: &str) -> Vec<(String, String)> {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        v.as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect()
    }

    /// LA-C076 (PIPE-11): the installed deploy-guard (not the one built from the branch) must parse the merged deploy/targets.tsv.
    #[test]
    fn the_real_pipeline_has_the_installed_deploy_guard_gate() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../.lucina/pipeline.toml"
        ))
        .unwrap();
        let rules = Rules::parse(&text).unwrap();
        let g = rules
            .gates
            .iter()
            .find(|g| g.run.contains("$HOME/.local/bin/deploy-guard"))
            .expect("a gate runs the installed deploy-guard");
        assert!(g.paths.iter().any(|p| p == "deploy/targets.tsv"));
        assert!(g.run.contains("plan --runtime lucina-rs --repo ."));
        // A missing binary fails too: the command must not be guarded by an existence test that passes without it.
        assert!(!g.run.contains("-x ") && !g.run.contains("command -v"));
        assert!(
            !takes_slot(&g.run, g.queue),
            "plan only reads; no build slot"
        );
        assert!(g.run.contains("installed deploy-guard"));
        assert!(g.run.contains("coordinator"));
    }
    #[test]
    fn the_real_waiver_of_a_merge_job_round_trips() {
        let log = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/merge/job_4ee819df2427.log"
        ))
        .unwrap();
        let line9 = log.lines().nth(8).unwrap();
        let rest = line9.split_once("--allow '").unwrap().1;
        let allow = &rest[..rest.find('\'').unwrap()];
        let reason = allow.split_once('=').unwrap().1;
        let lines = waiver_lines(&[allow.to_string()], "local_x", "job_4ee819df2427");
        assert_eq!(lines.len(), 1);
        let f = fields(&lines[0]);
        assert_eq!(f.len(), 4);
        let get = |k: &str| f.iter().find(|(n, _)| n == k).unwrap().1.clone();
        assert_eq!(get("rule"), "skipped-test");
        assert_eq!(get("reason"), reason);
        assert_eq!(get("by"), "local_x");
        assert_eq!(get("job"), "job_4ee819df2427");
        assert!(lines[0].starts_with("{\"rule\":\"skipped-test\",\"reason\":"));
    }

    #[test]
    fn waiver_lines_keep_order_and_every_rule() {
        let allow = [
            "skipped-test=a".to_string(),
            "gate-change=why".to_string(),
            "spec-change=why2".to_string(),
        ];
        let lines = waiver_lines(&allow, "b", "j");
        let rules: Vec<String> = lines
            .iter()
            .map(|l| fields(l).into_iter().find(|(k, _)| k == "rule").unwrap().1)
            .collect();
        assert_eq!(rules, ["skipped-test", "gate-change", "spec-change"]);
    }

    #[test]
    fn waiver_lines_drop_entries_without_a_reason() {
        for a in ["skipped-test=", "skipped-test=   ", "skipped-test", "=why"] {
            assert!(waiver_lines(&[a.to_string()], "b", "j").is_empty(), "{a:?}");
        }
    }

    #[test]
    fn a_hard_reason_round_trips_byte_for_byte() {
        let reason = " a=b \"quoted\" \\ line\nnext\ttab \u{e5}\u{e6}\u{f8} \u{1f600} ";
        let lines = waiver_lines(&[format!(" rule ={reason}")], "b", "j");
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].contains('\n'));
        let f = fields(&lines[0]);
        let get = |k: &str| f.iter().find(|(n, _)| n == k).unwrap().1.clone();
        assert_eq!(get("rule"), "rule");
        assert_eq!(get("reason"), reason);
    }

    #[test]
    fn a_gate_takes_a_bq_slot_when_it_builds_or_checks() {
        for run in [
            "bash scripts/check-fast --base HEAD^1 --merge-gate",
            "scripts/check-fast --base HEAD^1 --merge-gate",
            "./scripts/check-fast",
            "cargo check --quiet --workspace",
            "cargo test --quiet -p a -p b",
            "CARGO_INCREMENTAL=0 cargo build",
            "env FOO=1 cargo clippy",
            "cd web && cargo check",
            "(cd tools && bash scripts/x.sh apply); cargo test",
            "git status | cargo run",
        ] {
            assert!(takes_slot(run, None), "{run}");
        }
        for run in [
            "bash scripts/gate-github-checks.sh",
            "sh scripts/check-deploy-sh.sh",
            "diffgate --repo . --range a..b",
            "sleep 3",
            "exit 3",
            "test -f b.txt",
            "echo cargo is not run here",
            "(cd tools && bash scripts/x.sh apply)",
            "",
        ] {
            assert!(!takes_slot(run, None), "{run}");
        }
    }

    #[test]
    fn an_explicit_queue_decides_whether_a_gate_takes_a_slot() {
        assert!(takes_slot("sleep 3", Some(GateQueue::Long)));
        assert!(!takes_slot("cargo check", Some(GateQueue::Off)));
        assert!(!takes_slot("bash scripts/check-fast", Some(GateQueue::Off)));
    }

    #[test]
    fn the_queue_field_is_optional_and_checked() {
        // A file written before the field existed parses and decides by its commands.
        let old = Rules::parse(
            "[merge]\ndiffgate = false\n[[gate]]\nname = \"fast\"\nrun = \"bash scripts/check-fast\"\ntimeout_min = 70\n[[gate]]\nname = \"poll\"\nrun = \"bash scripts/gate-github-checks.sh\"\n",
        )
        .unwrap();
        assert!(old.gates.iter().all(|g| g.queue.is_none()));
        let (gates, _) = plan_with(&old, &[], &[], false, "a..b", &[], false);
        let slots: Vec<(&str, bool)> = gates.iter().map(|g| (g.name.as_str(), g.slot)).collect();
        assert_eq!(slots, vec![("fast", true), ("poll", false)]);
        // The override opts a gate in or out; anything else is refused at parse time.
        let r = Rules::parse(
            "[merge]\ndiffgate = false\n[[gate]]\nname = \"a\"\nrun = \"sleep 1\"\nqueue = \"long\"\n[[gate]]\nname = \"b\"\nrun = \"cargo check\"\nqueue = \"none\"\n",
        )
        .unwrap();
        let (gates, _) = plan_with(&r, &[], &[], false, "a..b", &[], false);
        let slots: Vec<(&str, bool)> = gates.iter().map(|g| (g.name.as_str(), g.slot)).collect();
        assert_eq!(slots, vec![("a", true), ("b", false)]);
        assert!(Rules::parse("[[gate]]\nname = \"a\"\nrun = \"x\"\nqueue = \"short\"\n").is_err());
    }

    #[test]
    fn the_built_in_gates_say_which_take_a_slot() {
        let rules = Rules::default();
        let crates = vec![Crate {
            dir: "crates/a".into(),
            name: "a".into(),
            standalone: false,
        }];
        let changed = vec!["crates/a/src/lib.rs".to_string()];
        let (gates, _) = plan_with(&rules, &changed, &crates, true, "x..y", &[], false);
        let by_name: Vec<(&str, bool)> = gates.iter().map(|g| (g.name.as_str(), g.slot)).collect();
        assert_eq!(by_name[0], ("diffgate", false));
        assert!(by_name[1..].iter().all(|(_, s)| *s), "{by_name:?}");
        assert!(by_name.len() > 1);
    }

    /// The scanner's layout (CRCI-08): no root `Cargo.toml`, a standalone crate, and a virtual
    /// workspace `training/` with one member.
    const SCANNER: &[(&str, &str)] = &[
        (
            "native/mobile_core/Cargo.toml",
            "[package]\nname = \"pokoin-mobile-core\"\n",
        ),
        ("native/mobile_core/src/lib.rs", ""),
        (
            "training/Cargo.toml",
            "[workspace]\nmembers = [\"pairs\"]\n",
        ),
        ("training/Cargo.lock", "version = 3\n"),
        (
            "training/pairs/Cargo.toml",
            "[package]\nname = \"stamp-pairs\"\n",
        ),
        ("training/pairs/src/lib.rs", ""),
    ];

    /// A candidate tree on disk holding `files`, with its crates read the way the merge job reads
    /// them (each `Cargo.toml` through [`crate_of`]). The scratch is next to the test binary,
    /// never `/tmp`.
    fn disk(files: &[(&str, &str)]) -> (tempfile::TempDir, Vec<Crate>, bool) {
        let scratch = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let dir = tempfile::Builder::new()
            .prefix("crci08-")
            .tempdir_in(scratch)
            .unwrap();
        let (mut crates, mut has_workspace) = (Vec::new(), false);
        for (f, text) in files {
            let path = dir.path().join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            let Some(d) = f.strip_suffix("Cargo.toml") else {
                continue;
            };
            let d = d.trim_end_matches('/');
            if d.is_empty() && text.contains("[workspace]") {
                has_workspace = true;
            }
            crates.extend(crate_of(d, text));
        }
        (dir, crates, has_workspace)
    }

    /// [`plan_in`] over the tree of [`disk`].
    fn plan_on(
        rules: &Rules,
        tree: &(tempfile::TempDir, Vec<Crate>, bool),
        changed: &[&str],
    ) -> (Vec<Gate>, Vec<String>) {
        let root = tree.0.path().to_path_buf();
        let read = move |p: &str| std::fs::read_to_string(root.join(p)).ok();
        plan_in(
            rules,
            &files(changed),
            &tree.1,
            tree.2,
            "A..B",
            &[],
            false,
            Some(&read),
        )
    }

    fn runs(g: &[Gate]) -> Vec<&str> {
        g.iter().map(|g| g.run.as_str()).collect()
    }

    #[test]
    fn without_a_root_manifest_each_touched_crate_runs_by_its_manifest_path() {
        let t = disk(SCANNER);
        let (g, notes) = plan_on(&Rules::default(), &t, &["native/mobile_core/src/lib.rs"]);
        assert_eq!(names(&g), ["diffgate", "cargo test (native/mobile_core)"]);
        assert_eq!(
            g[1].run,
            "cargo test --quiet --manifest-path native/mobile_core/Cargo.toml"
        );
        assert_eq!(notes[1], "cargo test: runs (cargo = \"touched\")");
        // cargo = "check": one check per crate, by its manifest.
        let (g, _) = plan_on(&with("check", &[]), &t, &["native/mobile_core/src/lib.rs"]);
        assert_eq!(
            runs(&g)[1..],
            ["cargo check --quiet --manifest-path native/mobile_core/Cargo.toml"]
        );
    }

    #[test]
    fn without_a_root_manifest_a_change_in_both_crates_runs_both() {
        let t = disk(SCANNER);
        let (g, _) = plan_on(
            &Rules::default(),
            &t,
            &["native/mobile_core/src/lib.rs", "training/pairs/src/lib.rs"],
        );
        assert_eq!(
            runs(&g)[1..],
            [
                "cargo test --quiet --manifest-path native/mobile_core/Cargo.toml",
                "cargo test --quiet --manifest-path training/Cargo.toml -p stamp-pairs",
            ]
        );
        assert_eq!(names(&g)[2], "cargo test (training)");
    }

    #[test]
    fn without_a_root_manifest_a_rust_file_in_no_crate_is_refused() {
        let mut layout = SCANNER.to_vec();
        layout.extend([
            ("tools/stray.rs", ""),
            ("training/build.rs", ""),
            ("Cargo.lock", ""),
        ]);
        let t = disk(&layout);
        let (g, notes) = plan_on(
            &Rules::default(),
            &t,
            &[
                "native/mobile_core/src/lib.rs",
                "tools/stray.rs",
                "training/build.rs",
                "docs/x.md",
            ],
        );
        let line = |f: &str| {
            format!("REFUSED: {f} is in no crate (no package's Cargo.toml above it, and the repo has no root Cargo.toml)")
        };
        assert_eq!(
            names(&g),
            [
                "diffgate",
                "cargo (file in no crate)",
                "cargo test (native/mobile_core)"
            ]
        );
        assert_eq!(
            g[1].run,
            format!(
                "echo {} >&2; echo {} >&2; exit 1",
                shell_quote(&line("tools/stray.rs")),
                shell_quote(&line("training/build.rs"))
            )
        );
        assert!(!g[1].slot);
        assert!(notes.contains(&line("tools/stray.rs")), "{notes:?}");
        assert!(notes.contains(&line("training/build.rs")), "{notes:?}");
        // A lock file at the root of such a repo is refused the same way.
        let (g, _) = plan_on(&Rules::default(), &t, &["Cargo.lock"]);
        assert_eq!(names(&g), ["diffgate", "cargo (file in no crate)"]);
        // The refusing gate fails, and says the line.
        let out = std::process::Command::new("sh")
            .args(["-c", &g[1].run])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            format!("{}\n", line("Cargo.lock"))
        );
    }

    #[test]
    fn without_a_root_manifest_deleted_paths_are_not_refused() {
        let t = disk(SCANNER);
        // A whole crate deleted: its paths are gone from the candidate, and so is its manifest.
        let (g, notes) = plan_on(
            &Rules::default(),
            &t,
            &["b/Cargo.toml", "b/Cargo.lock", "b/src/lib.rs"],
        );
        assert_eq!(names(&g), ["diffgate"], "{notes:?}");
        assert!(notes.iter().all(|n| !n.contains("REFUSED")), "{notes:?}");
        // A stale root lock deleted.
        let (g, _) = plan_on(&Rules::default(), &t, &["Cargo.lock"]);
        assert_eq!(names(&g), ["diffgate"]);
        // A member deleted from a workspace: its paths need no gate; the workspace manifest
        // that drops it plans the workspace.
        let (g, _) = plan_on(
            &Rules::default(),
            &t,
            &["training/old/Cargo.toml", "training/old/src/lib.rs"],
        );
        assert_eq!(names(&g), ["diffgate"]);
        // One file deleted in a crate that stays: the crate still runs.
        let (g, _) = plan_on(&Rules::default(), &t, &["native/mobile_core/src/old.rs"]);
        assert_eq!(
            runs(&g)[1..],
            ["cargo test --quiet --manifest-path native/mobile_core/Cargo.toml"]
        );
    }

    #[test]
    fn without_a_root_manifest_a_nested_workspace_runs_through_its_root() {
        let t = disk(SCANNER);
        // `cargo update` in training/: the whole workspace.
        let (g, _) = plan_on(&Rules::default(), &t, &["training/Cargo.lock"]);
        assert_eq!(
            runs(&g)[1..],
            ["cargo test --quiet --manifest-path training/Cargo.toml --workspace"]
        );
        // A member's own manifest: that member.
        let (g, _) = plan_on(&Rules::default(), &t, &["training/pairs/Cargo.toml"]);
        assert_eq!(
            runs(&g)[1..],
            ["cargo test --quiet --manifest-path training/Cargo.toml -p stamp-pairs"]
        );
        // Adding a member: one call, the whole workspace.
        let mut layout = SCANNER.to_vec();
        layout[2] = (
            "training/Cargo.toml",
            "[workspace]\nmembers = [\"pairs\", \"hooks\"]\n",
        );
        layout.extend([
            ("training/hooks/Cargo.toml", "[package]\nname = \"hooks\"\n"),
            ("training/hooks/src/lib.rs", ""),
        ]);
        let t = disk(&layout);
        let (g, _) = plan_on(
            &Rules::default(),
            &t,
            &[
                "training/Cargo.toml",
                "training/hooks/Cargo.toml",
                "training/hooks/src/lib.rs",
            ],
        );
        assert_eq!(
            runs(&g)[1..],
            ["cargo test --quiet --manifest-path training/Cargo.toml --workspace"]
        );
        // Two members touched: one call naming both.
        let (g, _) = plan_on(
            &Rules::default(),
            &t,
            &["training/hooks/src/lib.rs", "training/pairs/src/lib.rs"],
        );
        assert_eq!(
            runs(&g)[1..],
            ["cargo test --quiet --manifest-path training/Cargo.toml -p hooks -p stamp-pairs"]
        );
    }

    #[test]
    fn without_a_root_manifest_a_package_workspace_root_names_its_members() {
        let mut layout = SCANNER.to_vec();
        layout.extend([
            (
                "tools/Cargo.toml",
                "[package]\nname = \"tool\"\n[workspace]\nmembers = [\"sub/*\"]\nexclude = [\"sub/x\"]\n",
            ),
            ("tools/src/main.rs", ""),
            ("tools/sub/a/Cargo.toml", "[package]\nname = \"tool-a\"\n"),
            ("tools/sub/a/src/lib.rs", ""),
            ("tools/sub/x/Cargo.toml", "[package]\nname = \"tool-x\"\n"),
            ("tools/sub/x/src/lib.rs", ""),
        ]);
        let t = disk(&layout);
        let (g, _) = plan_on(
            &Rules::default(),
            &t,
            &[
                "tools/src/main.rs",
                "tools/sub/a/src/lib.rs",
                "tools/sub/x/src/lib.rs",
            ],
        );
        assert_eq!(
            runs(&g)[1..],
            [
                "cargo test --quiet --manifest-path tools/Cargo.toml -p tool -p tool-a",
                "cargo test --quiet --manifest-path tools/sub/x/Cargo.toml",
            ]
        );
    }

    #[test]
    fn without_a_root_manifest_skip_covers_crates_and_refusals_alike() {
        let mut layout = SCANNER.to_vec();
        layout.push(("native/stray.rs", ""));
        let t = disk(&layout);
        let mut r = Rules::default();
        r.merge.skip = vec!["native/".into()];
        let (g, notes) = plan_on(
            &r,
            &t,
            &["native/mobile_core/src/lib.rs", "native/stray.rs"],
        );
        assert_eq!(names(&g), ["diffgate"], "{notes:?}");
    }

    #[test]
    fn a_manifest_path_with_a_space_is_quoted() {
        let mut layout = SCANNER.to_vec();
        layout.extend([
            ("my crate/Cargo.toml", "[package]\nname = \"spaced\"\n"),
            ("my crate/src/lib.rs", ""),
        ]);
        let t = disk(&layout);
        let (g, _) = plan_on(&Rules::default(), &t, &["my crate/src/lib.rs"]);
        assert_eq!(
            runs(&g)[1..],
            ["cargo test --quiet --manifest-path 'my crate/Cargo.toml'"]
        );
        // The standalone crates of a repo with a root workspace too.
        let crates = vec![
            Crate {
                dir: "".into(),
                name: "root".into(),
                standalone: false,
            },
            Crate {
                dir: "a b".into(),
                name: "ab".into(),
                standalone: true,
            },
        ];
        let (g, _) = plan_with(
            &with("check", &[]),
            &files(&["a b/src/lib.rs"]),
            &crates,
            true,
            "A..B",
            &[],
            false,
        );
        assert_eq!(
            runs(&g)[1..],
            ["cargo check --quiet --manifest-path 'a b/Cargo.toml'"]
        );
        let (g, _) = plan_with(
            &Rules::default(),
            &files(&["a b/src/lib.rs"]),
            &crates,
            true,
            "A..B",
            &[],
            false,
        );
        assert_eq!(
            runs(&g)[1..],
            ["cargo test --quiet --manifest-path 'a b/Cargo.toml'"]
        );
    }

    #[test]
    fn a_root_workspace_keeps_the_p_command_byte_for_byte() {
        let mut layout = SCANNER.to_vec();
        layout.push((
            "Cargo.toml",
            "[workspace]\nmembers = [\"native/mobile_core\", \"training/pairs\"]\n",
        ));
        layout.push(("tools/stray.rs", ""));
        let t = disk(&layout);
        assert!(t.2);
        let (g, _) = plan_on(
            &Rules::default(),
            &t,
            &[
                "native/mobile_core/src/lib.rs",
                "training/pairs/src/lib.rs",
                "tools/stray.rs",
            ],
        );
        assert_eq!(
            runs(&g),
            [
                "diffgate --repo . --range A..B",
                "cargo check --quiet --workspace",
                "cargo test --quiet -p pokoin-mobile-core -p stamp-pairs",
            ]
        );
    }
}
