//! `house_facts`: the house facts sheet — the owner's machines, the local model
//! runtimes and gateways, the GPU budget, and the standing boundaries.
//!
//! The single source is a small, reviewed file named `lucina-house.json`, which
//! lives in the server's data directory (never in the tree: it is host config).
//! `deploy/facts/lucina-house.example.json` is its shape with invented values, and
//! the installer seeds nothing: the example is copied nowhere and read by no shipped binary
//! (only the two crates' tests open it, as documentation), and it carries `"example": true`, so a
//! file still marked as the example is read exactly as if no facts file existed — and the one
//! plain sentence says which of the two it may be, so the owner is never told his facts were
//! never written when the file is in fact being ignored (N4). No invented machine is ever
//! shown as his.
//! This module owns the model, the load and the markdown render, so the tool here
//! (read-only) and the server's refresh (`crates/lucina-server/src/facts.rs`)
//! share one definition. It holds machine and runtime facts only: no secret, no
//! person, no address the owner has not put there himself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolResult};

/// The file name the house facts live under, inside the configured directory.
pub const FACTS_FILE: &str = "lucina-house.json";

/// The example template, relative to this crate. The tests read the file the tree keeps rather than
/// a copy of it, so a marker removed or a value changed there is caught here too (N5). Test-only:
/// no shipped path consults the tree for a sheet (N8), so a non-test build must not hold it.
#[cfg(test)]
const EXAMPLE_IN_TREE: &str = "../../deploy/facts/lucina-house.example.json";

/// The mode-env fragment an owner is told to append to, relative to this crate. Its comment is the
/// only promise the owner reads *before* he has the sheet, about what the tool says then, so the
/// sentence it quotes is checked against [`state_words`] here (N9, review 4 F6). Test-only, like
/// `EXAMPLE_IN_TREE`.
#[cfg(test)]
const SHARE_ENV_EXAMPLE: &str = "../../deploy/lucina-rs/share.env.example";

/// A gateway's model list answers a verdict for this long; past it the sheet says
/// how old the list is rather than letting a seed read as a live answer.
pub const LIST_MAX_AGE_SECS: i64 = 3600;

/// How many models of a gateway are named in the sheet.
const SHOWN_MODELS: usize = 20;

/// The whole sheet stays under this many characters so the agent loop's front clip
/// (`agent.rs:MAX_TOOL_OUTPUT_CHARS`) can never eat the boundaries that lead it.
const MAX_SHEET_CHARS: usize = 6000;

/// Every top-level key the sheet reads. A key outside this list is a section the
/// owner wrote that nobody reads, so [`House::load`] says so rather than letting a
/// whole sheet go missing silently (N8). Names only — never the value at the key.
const HOUSE_SECTIONS: &[&str] = &[
    "machines",
    "runtimes",
    "gateways",
    "limits",
    "boundaries",
    "example",
    "_note",
];

/// The machines, the card and the gateway `deploy/facts/lucina-house.example.json` invents. Deleting
/// the `"example": true` marker is the documented way to write the real sheet and it is one line at the
/// top of a long file, so the marker alone does not keep an invented house out of her answers: a sheet
/// that still carries the example's values says so instead of reading as the owner's hardware (N5).
/// A fingerprint is a false-positive machine by nature — `desktop-b` is exactly what an administrator
/// calls his second desktop — so one signal is not enough to disclaim a whole house (see
/// `example_values_carried`, review 4 F3).
const EXAMPLE_MACHINES: &[&str] = &["server-a", "desktop-b", "guest-c"];
const EXAMPLE_GPU_MODEL: &str = "Widget GPU 24";
const EXAMPLE_GATEWAY: &str = "example-gateway";

/// The owner's standing rules: name and wording, in that order. They are code, not
/// data — the file cannot add one, drop one, or answer for one. The `boundaries`
/// block holds only the parameters a decision card reads ([`Boundaries`]).
pub const BOUNDARY_RULES: &[(&str, &str)] = &[
    (
        "never_cost_money_without_owner",
        "Never spend the owner's money without his yes",
    ),
    (
        "no_host_install_without_owner",
        "No install or host change on his machines without his yes",
    ),
    (
        "nothing_public_without_owner",
        "Nothing public (no post, publish, upload or going live) without his yes",
    ),
];

#[derive(Deserialize, JsonSchema)]
struct Args {}

/// A graphics card. `vram_mib` is what the host reports; `stale` marks a figure
/// that is the last known one because the host could not be re-measured.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Gpu {
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub vram_mib: Option<u64>,
    #[serde(default)]
    pub stale: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Disk {
    pub tier: Option<String>,
    pub path: Option<String>,
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Machine {
    /// An entry without one reads as `machine-<n>` ([`House::load`]).
    #[serde(default)]
    pub id: String,
    /// True for the owner's own machines — the ones `device.rs:MACHINES` names.
    #[serde(default)]
    pub owner: bool,
    pub os: Option<String>,
    pub gpu: Option<Gpu>,
    pub cpus: Option<String>,
    pub ram_gib: Option<u64>,
    #[serde(default)]
    pub disks: Vec<Disk>,
    pub network: Option<String>,
    #[serde(default)]
    pub always_on: Vec<String>,
    /// True when this machine's own figures (OS, CPUs, RAM, the always-on list)
    /// are what the sheet last knew rather than a fresh read of the host. The GPU
    /// carries its own flag; a sheet that says nothing here reads as confirmed,
    /// and the next pieces decide from it.
    #[serde(default)]
    pub stale: bool,
}

/// A local inference runtime (llama.cpp over Vulkan, whisper.cpp, …).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Runtime {
    #[serde(default)]
    pub id: String,
    pub kind: Option<String>,
    /// `host`, or a machine name.
    pub location: Option<String>,
    pub container: Option<String>,
    pub models_alias: Option<String>,
    /// As on [`Machine`], for the runtime and its model naming.
    #[serde(default)]
    pub stale: bool,
}

/// A model gateway. `models` is the live list, and `refreshed_at` says when
/// [`crate::facts::refresh`] last took it; the refresh rewrites those two members
/// of this entry and no other byte of the file.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Gateway {
    #[serde(default)]
    pub id: String,
    /// Pinned loopback URL the refresh reads (`GET {base_url}/v1/models`).
    pub base_url: Option<String>,
    /// Name — never value — of a setting that could hold the base URL. The refresh
    /// does not read settings, so such a gateway is never refreshed; the sheet
    /// says so instead of implying a fetch that will not happen.
    pub base_url_env: Option<String>,
    pub from: Option<String>,
    /// RFC 3339, written by the refresh. Absent means the list was never fetched.
    pub refreshed_at: Option<String>,
    #[serde(default)]
    pub models: Vec<Value>,
}

impl Gateway {
    /// When this list was fetched, or `None` when the file never said so in a form
    /// that reads as a time.
    pub fn refreshed(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(self.refreshed_at.as_deref()?)
            .ok()
            .map(|t| t.with_timezone(&Utc))
    }

    /// The age of the list in the sheet's own words.
    fn age(&self) -> &'static str {
        match self.refreshed() {
            None => "never refreshed",
            Some(t) => {
                let secs = (Utc::now() - t).num_seconds().max(0);
                if secs <= LIST_MAX_AGE_SECS {
                    "fresh"
                } else if secs < 86400 * 2 {
                    "over an hour old"
                } else {
                    "days old"
                }
            }
        }
    }

    fn fresh(&self) -> bool {
        self.refreshed()
            .is_some_and(|t| (Utc::now() - t).num_seconds() <= LIST_MAX_AGE_SECS)
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Limits {
    pub gpu_budget_mib: Option<u64>,
    pub reserve_mib: Option<u64>,
    #[serde(default)]
    pub leases: BTreeMap<String, u64>,
}

/// What a decision card says about one standing rule (P8). A parameter, never a
/// switch: reading it cannot weaken the rule it describes.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct BoundaryParam {
    pub impact: Option<String>,
    pub reversible: Option<bool>,
}

/// The `boundaries` block of the file. The three rules themselves are
/// [`BOUNDARY_RULES`]; what is left is what a card needs and what the sheet
/// reports when the file disagrees with the code.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Boundaries {
    #[serde(default)]
    pub never_cost_money_without_owner: Option<bool>,
    #[serde(default)]
    pub no_host_install_without_owner: Option<bool>,
    #[serde(default)]
    pub nothing_public_without_owner: Option<bool>,
    /// Using one of the owner's credentials is his call (P4's `Needs`).
    #[serde(default)]
    pub credentials: Option<bool>,
    /// A post that goes out publicly is his call.
    #[serde(default)]
    pub public_post: Option<bool>,
    /// Per rule, keyed by the names in [`BOUNDARY_RULES`].
    #[serde(default)]
    pub params: BTreeMap<String, BoundaryParam>,
}

impl Boundaries {
    /// The rules the file tried to switch off, by name (F2): the sheet reports the
    /// attempt and renders the rule anyway. On a block that came from [`House::load`] this is
    /// empty, because the load reads every attempted `false` back as `None` (N3); it names them
    /// on a block taken straight from the file.
    pub fn refusals(&self) -> Vec<&'static str> {
        let said = [
            (
                "never_cost_money_without_owner",
                self.never_cost_money_without_owner,
            ),
            (
                "no_host_install_without_owner",
                self.no_host_install_without_owner,
            ),
            (
                "nothing_public_without_owner",
                self.nothing_public_without_owner,
            ),
        ];
        said.into_iter()
            .filter(|(name, v)| {
                if *v == Some(false) {
                    tracing::warn!(rule = *name, "house facts: the file tries to switch off a standing rule; the rule is fixed in code and still renders");
                    return true;
                }
                false
            })
            .map(|(name, _)| name)
            .collect()
    }
}

/// How the last [`House::load`] went. The sheet names which one it was: a house
/// with no installed file is not a house nobody knows about (F8).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub enum LoadState {
    #[default]
    Loaded,
    /// Nothing is at `dir/lucina-house.json`.
    Missing,
    /// Something is there but this process cannot read it.
    Unreadable,
    /// It was read and is not house facts.
    Malformed,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct House {
    #[serde(default)]
    pub machines: Vec<Machine>,
    #[serde(default)]
    pub runtimes: Vec<Runtime>,
    #[serde(default)]
    pub gateways: Vec<Gateway>,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub boundaries: Boundaries,
    /// Marks the file as the example template, not this house's facts. A file whose
    /// `example` is `true` is read exactly as if no facts file were installed
    /// ([`House::load`]), so an invented machine never reaches her as the owner's.
    #[serde(default)]
    pub example: bool,
    /// What the load met, never what the file says.
    #[serde(default, skip_deserializing)]
    pub state: LoadState,
    /// One line per thing wrong with the file: an entry that could not be read, an
    /// id that was missing, a rule the file tried to switch off. Positions and
    /// kinds only — never the file's text.
    #[serde(default, skip_deserializing)]
    pub problems: Vec<String>,
}

/// What a read error says about the file, without quoting it (F8). The server's
/// refresh uses the same words for the same kinds of trouble.
pub fn read_fault(e: &serde_json::Error) -> String {
    let class = match e.classify() {
        // A file that stops mid-value is not valid JSON either, and that is the
        // words the owner needs for a truncated one.
        serde_json::error::Category::Syntax | serde_json::error::Category::Eof => "not valid JSON",
        serde_json::error::Category::Data => "a value has the wrong type or shape",
        _ => "it could not be read",
    };
    match (e.line(), e.column()) {
        (0, 0) => class.to_owned(),
        (l, c) => format!("{class} near line {l}, column {c}"),
    }
}

impl House {
    /// Read `dir/lucina-house.json`. It never fails and never guesses: an absent,
    /// unreadable or broken file gives an empty sheet whose [`House::state`] says
    /// which, one bad entry is dropped with a line in [`House::problems`] rather
    /// than taking the sheet down with it, and every one of those cases is logged
    /// once, with the path and no file content. The boundaries render in all of
    /// them.
    pub fn load(dir: &Path) -> House {
        let path = dir.join(FACTS_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                let state = if e.kind() == std::io::ErrorKind::NotFound {
                    LoadState::Missing
                } else {
                    LoadState::Unreadable
                };
                tracing::warn!(path = %path.display(), error = %e.kind(), "house facts: the file could not be read");
                let problem = match state {
                    LoadState::Missing => format!(
                        "Nothing is at {} in the directory this server reads.",
                        FACTS_FILE
                    ),
                    _ => format!("`{FACTS_FILE}` could not be read: {}.", e.kind()),
                };
                return House {
                    state,
                    problems: vec![problem],
                    ..Default::default()
                };
            }
        };
        let doc: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %read_fault(&e), "house facts: the file is not house facts");
                return House {
                    state: LoadState::Malformed,
                    problems: vec![format!("The file is {}.", read_fault(&e))],
                    ..Default::default()
                };
            }
        };
        let Some(obj) = doc.as_object().cloned() else {
            tracing::warn!(path = %path.display(), "house facts: the file is not a JSON object");
            return House {
                state: LoadState::Malformed,
                problems: vec!["The file is not one JSON object.".to_owned()],
                ..Default::default()
            };
        };
        // The installer seeds nothing, but if a file still carrying the example
        // marker somehow sits where the sheet is read, it is treated exactly like no
        // facts file: no invented machine, card or budget is ever shown as his (N1).
        if obj.get("example").and_then(Value::as_bool).unwrap_or(false) {
            tracing::warn!(path = %path.display(), "house facts: the file is the example template, read as no facts file");
            return House {
                state: LoadState::Missing,
                example: true,
                problems: vec![format!(
                    "`{FACTS_FILE}` here is the example template, not this house's facts; it is read as if no facts file were installed."
                )],
                ..Default::default()
            };
        }
        let mut problems = Vec::new();
        // A top-level key nobody reads is a whole section that silently vanished
        // from the sheet; name it (key only, never its value) so the owner can see
        // a misnamed `machines`/`gateways` rather than an empty house (N8).
        for key in obj.keys() {
            if !HOUSE_SECTIONS.contains(&key.as_str()) {
                // The name is the owner's text and unbounded: 48 characters is what the log field
                // and the sheet get, so one long key cannot stretch either (N10).
                let short: String = key.chars().take(48).collect();
                tracing::warn!(section = %short, "house facts: the file has a section this sheet does not read");
                problems.push(format!(
                    "`{short}` is not a section this sheet reads; it was ignored."
                ));
            }
        }
        let mut house = House {
            state: LoadState::Loaded,
            problems: Vec::new(),
            ..Default::default()
        };
        for (i, v) in list(&obj, "machines", &mut problems)
            .into_iter()
            .enumerate()
        {
            match serde_json::from_value::<Machine>(v.clone()) {
                Ok(mut m) => {
                    fill_id(&mut m.id, "machine", i, &mut problems, "machines");
                    house.machines.push(m);
                }
                Err(e) => skipped(&mut problems, "machines", i, &e),
            }
        }
        for (i, v) in list(&obj, "runtimes", &mut problems)
            .into_iter()
            .enumerate()
        {
            match serde_json::from_value::<Runtime>(v.clone()) {
                Ok(mut r) => {
                    fill_id(&mut r.id, "runtime", i, &mut problems, "runtimes");
                    house.runtimes.push(r);
                }
                Err(e) => skipped(&mut problems, "runtimes", i, &e),
            }
        }
        for (i, v) in list(&obj, "gateways", &mut problems)
            .into_iter()
            .enumerate()
        {
            match serde_json::from_value::<Gateway>(v.clone()) {
                Ok(mut g) => {
                    fill_id(&mut g.id, "gateway", i, &mut problems, "gateways");
                    if g.refreshed_at.is_some() && g.refreshed().is_none() {
                        problems.push(format!(
                            "gateways[{i}] has a refreshed_at that does not read as a time; the list is treated as never refreshed"
                        ));
                    }
                    house.gateways.push(g);
                }
                Err(e) => skipped(&mut problems, "gateways", i, &e),
            }
        }
        for key in ["limits", "boundaries"] {
            if let Some(v) = obj.get(key) {
                if !v.is_object() {
                    problems.push(format!("`{key}` is not an object; the defaults stand"));
                }
            }
        }
        if let Some(v) = obj.get("limits").filter(|v| v.is_object()) {
            match serde_json::from_value::<Limits>(v.clone()) {
                Ok(l) => house.limits = l,
                Err(e) => skipped(&mut problems, "limits", 0, &e),
            }
        }
        if let Some(v) = obj.get("boundaries").filter(|v| v.is_object()) {
            match serde_json::from_value::<Boundaries>(v.clone()) {
                Ok(b) => house.boundaries = b,
                Err(e) => skipped(&mut problems, "boundaries", 0, &e),
            }
        }
        // Every boundary is a constant, in the struct as well as in the sheet: none of the
        // five — not a standing rule, not a card parameter — is a value this file may set. A
        // `false` is warned and named, and read back as "not the owner's call to make" (`None`),
        // so a later piece that takes this `House` with it finds no switch to implement (N3).
        for (field, off) in [
            (
                "never_cost_money_without_owner",
                &mut house.boundaries.never_cost_money_without_owner,
            ),
            (
                "no_host_install_without_owner",
                &mut house.boundaries.no_host_install_without_owner,
            ),
            (
                "nothing_public_without_owner",
                &mut house.boundaries.nothing_public_without_owner,
            ),
            ("credentials", &mut house.boundaries.credentials),
            ("public_post", &mut house.boundaries.public_post),
        ] {
            if *off == Some(false) {
                tracing::warn!(boundary = field, "house facts: the file turns a standing boundary off; it is fixed in code and this file cannot");
                problems.push(format!(
                    "boundaries.{field} says the boundary is off; it is fixed in code and the sheet ignores it."
                ));
                *off = None;
            }
        }
        // The marker was the only guard, and deleting it is the documented way to write the sheet:
        // a copy whose machines and card were never changed is still the example's house, so the
        // sheet names that itself rather than rendering invented hardware as the owner's (N5). The
        // values that fired are named in the line, because the owner cannot act on a disclaimer he
        // cannot trace (review 4 F3). The line reaches the render through `uncertainty()`, where a
        // trim cannot remove it (N6).
        let carried = example_values_carried(&house);
        if !carried.is_empty() {
            tracing::warn!(path = %path.display(), "house facts: the sheet still carries the example's values");
            problems.push(format!(
                "this sheet still carries the example's values ({}); no feasibility answer stands \
                 on them. If a name here is really your machine or your gateway, rename it in the \
                 sheet.",
                carried.join(", ")
            ));
        }
        house.problems = problems;
        house
    }

    /// Values the sheet carries but has not confirmed, and gateway lists that were
    /// never fetched or have aged out (F5). The render puts these under
    /// `## Uncertainty`, so a verdict built on them cannot read as fact.
    pub fn uncertainty(&self) -> Vec<String> {
        let mut out = Vec::new();
        for m in &self.machines {
            if let Some(g) = &m.gpu {
                if g.stale {
                    out.push(format!(
                        "{} on {}: the GPU figure is stale (the host was not re-measured)",
                        gpu_name(g),
                        m.id
                    ));
                }
            }
            if m.stale {
                out.push(format!(
                    "{}: its OS, CPU, RAM and always-on list are the last the sheet knew, not a read of the host",
                    m.id
                ));
            }
        }
        for r in &self.runtimes {
            if r.stale {
                out.push(format!(
                    "runtime {}: the sheet has not confirmed this runtime on its host",
                    r.id
                ));
            }
        }
        for g in &self.gateways {
            if g.models.is_empty() {
                out.push(format!(
                    "gateway {}: no model list yet (never refreshed, or unreachable)",
                    g.id
                ));
            } else if !g.fresh() {
                out.push(format!(
                    "gateway {}: its {} models are {} ({}); a model that came or went since is not in the sheet",
                    g.id,
                    g.models.len(),
                    g.age(),
                    match g.refreshed() {
                        Some(t) => format!("last read {}", t.to_rfc3339()),
                        None => "never read from the gateway".to_owned(),
                    }
                ));
            }
        }
        if self.gateways.is_empty() {
            out.push(
                "no gateway is listed, so nothing here says what the local models are".to_owned(),
            );
        }
        out.extend(self.problems.iter().cloned());
        out
    }

    /// The sheet as markdown. The boundaries lead every output — the agent loop
    /// clips tool output from the front at 8000 chars, so the rules go first and the
    /// whole answer is bounded (`MAX_SHEET_CHARS`) that no clip can remove them (N2).
    /// Then the warnings — `## Uncertainty`, which carries every line in [`House::problems`] —
    /// because a trim cuts the tail and must cut machine detail, never a diagnosis (N6). Then the
    /// facts, in the fixed order machine → GPU → runtime → gateway → model, then limits. A sheet
    /// that could not be read says *which* kind of failure it was (F8), and a sheet the server may
    /// not read is one plain sentence naming both reasons, with no invented facts behind it (N1, N4).
    pub fn render_markdown(&self) -> String {
        let mut s = String::from("# House facts\n\n## Boundaries\n\n");
        s.push_str(&render_boundaries());
        s.push('\n');
        if self.state != LoadState::Loaded {
            s.push_str(state_words(self.state));
            s.push('\n');
            // A missing file (or one read as missing) is the plain sentence plus the
            // rules — its one problem line would only restate it. Broken and unreadable
            // sheets still show what went wrong, so the three kinds stay told apart (F8).
            if self.state != LoadState::Missing {
                for p in &self.problems {
                    s.push_str(&format!("- {p}\n"));
                }
            }
            return bound(s);
        }
        // N6: the warnings come straight after the rules and ahead of the bulk of the sheet, so the
        // trim at [`MAX_SHEET_CHARS`] costs model entries and never a "the file is wrong here".
        let unc = self.uncertainty();
        if !unc.is_empty() {
            s.push_str("## Uncertainty\n\n");
            for u in &unc {
                s.push_str(&format!("- {u}\n"));
            }
            s.push('\n');
        }
        let has_limits = !self.limits.leases.is_empty()
            || self.limits.gpu_budget_mib.is_some()
            || self.limits.reserve_mib.is_some();
        if self.machines.is_empty()
            && self.runtimes.is_empty()
            && self.gateways.is_empty()
            && !has_limits
        {
            s.push_str(
                "The sheet is installed and holds no fact: no machine, runtime, gateway or limit \
                 is listed. Treat every hardware question it would answer as unasked.\n\n",
            );
        }
        if !self.machines.is_empty() {
            s.push_str("## Machines\n\n");
            for m in &self.machines {
                let os =
                    m.os.as_deref()
                        .map(|o| format!(" — {o}"))
                        .unwrap_or_default();
                let tag = if m.owner {
                    ""
                } else {
                    " (not the owner's machine)"
                };
                s.push_str(&format!("- **{}**{}{}\n", m.id, os, tag));
                if let Some(g) = &m.gpu {
                    match g.vram_mib {
                        Some(v) => s.push_str(&format!(
                            "  - GPU: {}, {v} MiB{}\n",
                            gpu_name(g),
                            if g.stale { " (stale)" } else { "" }
                        )),
                        None => s.push_str(&format!("  - GPU: {}\n", gpu_name(g))),
                    }
                }
                if let Some(c) = &m.cpus {
                    s.push_str(&format!("  - CPUs: {c}\n"));
                }
                if let Some(r) = m.ram_gib {
                    s.push_str(&format!("  - RAM: {r} GiB\n"));
                }
                if !m.disks.is_empty() {
                    let disks = m
                        .disks
                        .iter()
                        .map(|d| {
                            let tier = d.tier.as_deref().unwrap_or("disk");
                            let path = d.path.as_deref().unwrap_or("-");
                            let kind = d
                                .kind
                                .as_deref()
                                .map(|k| format!(" ({k})"))
                                .unwrap_or_default();
                            // docs/local-models.md §1: the cold store holds weights, it is not a
                            // place a server may load from. A tier without that said is a lie by
                            // omission in a feasibility sheet (F4).
                            let note = if tier.eq_ignore_ascii_case("cold") {
                                ", never a live load path"
                            } else {
                                ""
                            };
                            format!("{tier} {path}{kind}{note}")
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    s.push_str(&format!("  - Disks: {disks}\n"));
                }
                if let Some(n) = &m.network {
                    s.push_str(&format!("  - Network: {n}\n"));
                }
                if !m.always_on.is_empty() {
                    s.push_str(&format!("  - Always on: {}\n", m.always_on.join(", ")));
                }
                if m.stale {
                    s.push_str("  - These figures are the last known, not a fresh read\n");
                }
            }
            s.push('\n');
        }
        if !self.runtimes.is_empty() {
            s.push_str("## Runtimes\n\n");
            for r in &self.runtimes {
                let at = r.location.as_deref().unwrap_or("host");
                let kind = r.kind.as_deref().unwrap_or("runtime");
                let where_ = match r.container.as_deref() {
                    Some(c) => format!("{at}, in container {c}"),
                    None => at.to_owned(),
                };
                let alias = r
                    .models_alias
                    .as_deref()
                    .map(|a| format!(" — {a}"))
                    .unwrap_or_default();
                s.push_str(&format!("- **{}** ({kind} on {where_}){alias}\n", r.id));
            }
            s.push('\n');
        }
        if !self.gateways.is_empty() {
            s.push_str("## Gateways\n\n");
            for g in &self.gateways {
                let url = match g.base_url.as_deref() {
                    Some(b) => b.to_owned(),
                    None => match g.base_url_env.as_deref() {
                        Some(name) => format!("no pinned URL, named only in {name}"),
                        None => "no base URL".to_owned(),
                    },
                };
                let from = g.from.as_deref().unwrap_or("model list");
                s.push_str(&format!(
                    "- **{}** ({url}, {from}): {} {}, list {}\n",
                    g.id,
                    g.models.len(),
                    if g.models.len() == 1 {
                        "model"
                    } else {
                        "models"
                    },
                    g.age()
                ));
                for m in g.models.iter().take(SHOWN_MODELS) {
                    s.push_str(&format!("  - {}\n", model_line(m)));
                }
                if g.models.len() > SHOWN_MODELS {
                    s.push_str(&format!(
                        "  - … and {} more not shown\n",
                        g.models.len() - SHOWN_MODELS
                    ));
                }
            }
            s.push('\n');
        }
        if has_limits {
            s.push_str("## Limits\n\n");
            if let Some(b) = self.limits.gpu_budget_mib {
                let reserve = self
                    .limits
                    .reserve_mib
                    .map(|r| format!(" (reserve {r} MiB)"))
                    .unwrap_or_default();
                s.push_str(&format!("- GPU budget: {b} MiB{reserve}\n"));
            } else if let Some(r) = self.limits.reserve_mib {
                s.push_str(&format!("- Reserve: {r} MiB\n"));
            }
            if !self.limits.leases.is_empty() {
                let leases = self
                    .limits
                    .leases
                    .iter()
                    .map(|(k, v)| format!("{k} {v} MiB"))
                    .collect::<Vec<_>>()
                    .join(", ");
                s.push_str(&format!("- Leases: {leases}\n"));
            }
            s.push('\n');
        }
        // The boundaries lead this output and the warnings follow them; nothing that a reader
        // needs to know about the file may land at the tail where the agent's front clip would
        // take it off (N2, N6).
        bound(s)
    }
}

/// Keep the whole sheet inside [`MAX_SHEET_CHARS`] so that the agent loop's front clip
/// (which keeps the head and drops the tail) can never reach the boundaries that lead
/// it. If a sheet still overflows, the tail is trimmed with a note, not the rules.
fn bound(s: String) -> String {
    if s.chars().count() <= MAX_SHEET_CHARS {
        return s;
    }
    let note = "\n… the rest of this sheet was trimmed to fit; the rules above always stand.\n";
    let head: String = s
        .chars()
        .take(MAX_SHEET_CHARS - note.chars().count())
        .collect();
    head + note
}

/// How the sheet opens when the file gave nothing at all: the three failures are
/// three different sentences, so a reader knows what to fix (F8). The missing answer
/// names both ways a server comes to have no sheet it may read — nothing installed, or
/// a file that still marks itself as the example — so an owner whose copy is being
/// ignored is never told his work does not exist (N4).
fn state_words(state: LoadState) -> &'static str {
    match state {
        LoadState::Loaded => "",
        LoadState::Missing => {
            "This server has no house facts sheet it may read (none installed, or one that \
             still marks itself as the example), so no feasibility claim can be made from it.\n"
        }
        LoadState::Unreadable => {
            "A house facts file is installed but this server **cannot read it**, so the sheet is \
             empty. That is a permission or path problem, not a missing file and not an unknown \
             house; no machine or model fact is assumed.\n"
        }
        LoadState::Malformed => {
            "A house facts file is installed but it **does not read as house facts**, so nothing \
             in it could be used. That is a broken file, not a missing one and not an unknown \
             house; no machine or model fact is assumed.\n"
        }
    }
}

/// Which of the example's values a sheet still carries, in the words the owner reads. Nothing here is
/// fired on one signal: a machine id the template happens to share with a real fleet is a name an
/// administrator writes himself, so a house is disclaimed only when a listed id comes with an invented
/// value beside it — the card or the gateway the template names. Every string it returns is built from
/// the constants, so the line it causes is bounded by construction (N5, review 4 F3).
fn example_values_carried(house: &House) -> Vec<String> {
    let ids: Vec<&str> = EXAMPLE_MACHINES
        .iter()
        .filter(|name| house.machines.iter().any(|m| m.id == **name))
        .copied()
        .collect();
    let card = house
        .machines
        .iter()
        .filter_map(|m| m.gpu.as_ref())
        .filter_map(|g| g.model.as_deref())
        .find(|model| *model == EXAMPLE_GPU_MODEL);
    let gateway = house
        .gateways
        .iter()
        .map(|g| g.id.as_str())
        .find(|id| *id == EXAMPLE_GATEWAY);
    if ids.is_empty() || (card.is_none() && gateway.is_none()) {
        return Vec::new();
    }
    let mut out: Vec<String> = ids.iter().map(|id| format!("its machine `{id}`")).collect();
    if let Some(model) = card {
        out.push(format!("its card `{model}`"));
    }
    if let Some(g) = gateway {
        out.push(format!("its gateway `{g}`"));
    }
    out
}

/// A top-level list, or a line about the value that is not one.
fn list<'a>(doc: &'a Map<String, Value>, key: &str, problems: &mut Vec<String>) -> Vec<&'a Value> {
    match doc.get(key) {
        None => Vec::new(),
        Some(Value::Array(a)) => a.iter().collect(),
        Some(_) => {
            problems.push(format!("`{key}` is not a list; it was skipped"));
            Vec::new()
        }
    }
}

/// An entry with no id reads as `<kind>-<index>` rather than taking the sheet down
/// with it (F8); the substitution is reported.
fn fill_id(id: &mut String, kind: &str, i: usize, problems: &mut Vec<String>, key: &str) {
    if id.trim().is_empty() {
        *id = format!("{kind}-{i}");
        problems.push(format!("{key}[{i}] has no id; the sheet calls it {id}"));
        tracing::warn!(entry = format!("{key}[{i}]"), as_id = %id, "house facts: an entry has no id");
    }
}

fn skipped(problems: &mut Vec<String>, key: &str, i: usize, e: &serde_json::Error) {
    problems.push(format!("{key}[{i}] was skipped: {}", read_fault(e)));
    tracing::warn!(entry = format!("{key}[{i}]"), error = %read_fault(e), "house facts: an entry could not be read");
}

fn gpu_name(g: &Gpu) -> String {
    match (g.vendor.as_deref(), g.model.as_deref()) {
        (Some(v), Some(m)) => format!("{v} {m}"),
        (Some(v), None) => v.to_owned(),
        (None, Some(m)) => m.to_owned(),
        (None, None) => "GPU".to_owned(),
    }
}

/// One model of a gateway: its id and the numbers a feasibility verdict is made
/// of, so a turn can compare a weight against a card (F4).
fn model_line(m: &Value) -> String {
    let id = m.get("id").and_then(Value::as_str).unwrap_or("(no id)");
    let mut bits: Vec<String> = Vec::new();
    if let Some(s) = m.get("size_gib").and_then(Value::as_f64) {
        bits.push(format!("{} GiB", trim_num(s)));
    }
    if let Some(c) = m.get("context_window").and_then(Value::as_f64) {
        bits.push(format!("{} context", trim_num(c)));
    }
    if let Some(t) = m.get("storage_tier").and_then(Value::as_str) {
        bits.push(format!("{t} tier"));
    }
    if m.get("default").and_then(Value::as_bool) == Some(true) {
        bits.push("the default".to_owned());
    }
    if bits.is_empty() {
        format!("**{id}**")
    } else {
        format!("**{id}** — {}", bits.join(", "))
    }
}

fn trim_num(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn render_boundaries() -> String {
    let mut s = String::from(
        "These are rules, not settings: the facts file cannot add one or answer for one.\n",
    );
    for (_, text) in BOUNDARY_RULES {
        s.push_str(&format!("- {text}.\n"));
    }
    s
}

/// The `house_facts` tool: read-only, renders the sheet for a turn. The name is in
/// `OWNER_ONLY_TOOLS` and `NO_MCP_TOOLS`: the sheet is the owner's own house, so no
/// MCP caller of Lucina's is offered it.
pub struct HouseFactsTool {
    /// The resolved directory holding [`FACTS_FILE`] — private, because a half-resolved
    /// data directory in this field is exactly the bug (N8). Build one with
    /// [`HouseFactsTool::for_data_dir`].
    dir: PathBuf,
}

/// Where the sheet is: `LUCINA_HOUSE_FACTS_DIR` when the getter names a non-empty directory, else
/// the data directory the caller holds (F1). This is the one answer in the tree, and the server's
/// facts module delegates to it, so the tool that reads and the refresh that writes cannot be
/// pointed at different directories (N6, N8). Like every other lookup it is taken as a getter: the
/// binary passes the environment, a test passes what it means.
pub fn facts_dir_from(get: impl Fn(&str) -> Option<String>, data_dir: &Path) -> PathBuf {
    match get("LUCINA_HOUSE_FACTS_DIR").map(|v| v.trim().to_owned()) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => data_dir.to_path_buf(),
    }
}

impl HouseFactsTool {
    /// The tool for a server's data directory. The override is applied here, once, at the
    /// constructor: a caller cannot hand this struct a directory it decided for itself (N8).
    pub fn for_data_dir(data_dir: impl AsRef<Path>) -> Self {
        Self::for_data_dir_from(|k| std::env::var(k).ok(), data_dir)
    }

    /// [`Self::for_data_dir`] with the environment handed in as a getter, so a test reads the
    /// directory it means whatever the shell exports (N1).
    pub fn for_data_dir_from(
        get: impl Fn(&str) -> Option<String>,
        data_dir: impl AsRef<Path>,
    ) -> Self {
        Self {
            dir: facts_dir_from(get, data_dir.as_ref()),
        }
    }

    /// The directory this tool reads — resolved, never waiting to be.
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

#[async_trait::async_trait]
impl Tool for HouseFactsTool {
    fn name(&self) -> &'static str {
        "house_facts"
    }
    fn description(&self) -> &'static str {
        "The house facts sheet: the owner's machines and their GPUs, the local model runtimes and gateways, the GPU budget and leases, and the standing boundaries. Read it before judging whether a local-model change is feasible or which machine it touches."
    }
    fn parameters(&self) -> Value {
        schema_for::<Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::None
    }
    fn outcome(&self, _: &Value, _: &Value) -> CallOutcome {
        CallOutcome::Nothing
    }
    async fn call(&self, _args: Value, _ctx: &Ctx) -> ToolResult {
        let house = House::load(&self.dir);
        Ok(json!({ "markdown": house.render_markdown() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Registry, ToolEnv, ToolSelection};
    use std::sync::Arc;

    fn ctx() -> Ctx {
        let dir = tempfile::tempdir().unwrap();
        Ctx::new(
            Arc::new(ToolEnv::new(dir.path(), chrono_tz::Europe::Copenhagen)),
            "web",
            "test",
        )
    }

    /// A sheet of this house's own naming: not one of the example's machine ids or its card,
    /// which is what the sheet checks for (N5), so the fixture's problems stay its own.
    fn fixture() -> Value {
        json!({
            "machines": [
                { "id": "kestrel", "owner": true, "os": "Linux x86_64",
                  "gpu": { "vendor": "Nimbus", "model": "Compute Card 12", "vram_mib": 24576, "stale": true },
                  "cpus": "Example 6-Core, 12 threads", "ram_gib": 32,
                  "disks": [{ "tier": "hot", "path": "~/models/hot", "kind": "NVMe" },
                            { "tier": "cold", "path": "/elsewhere/weights", "kind": "HDD" }],
                  "network": "home server", "always_on": ["example-agent"] },
                { "id": "wren", "owner": true, "os": "Linux", "network": "on the LAN", "stale": true }
            ],
            "runtimes": [
                { "id": "speech", "kind": "whisper", "location": "kestrel", "container": "speech-cpp",
                  "models_alias": "large-v3", "stale": true }
            ],
            "gateways": [
                { "id": "qwen-gateway", "base_url": "http://127.0.0.1:11436",
                  "from": "GET /v1/models", "refreshed_at": "2026-01-01T00:00:00Z",
                  "models": [{ "id": "example-model-7b", "size_gib": 4.2, "context_window": 32768,
                               "storage_tier": "hot", "default": true }] },
                { "id": "env-gateway", "base_url_env": "LUCINA_EXAMPLE_URL", "models": [] }
            ],
            "limits": { "gpu_budget_mib": 8000, "reserve_mib": 512,
                        "leases": { "example-vision": 4000 } },
            "boundaries": { "never_cost_money_without_owner": true,
                            "no_host_install_without_owner": true,
                            "nothing_public_without_owner": true }
        })
    }

    fn written(dir: &Path, doc: &Value) {
        std::fs::write(
            dir.join(FACTS_FILE),
            serde_json::to_vec_pretty(doc).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn parses_a_fixture_and_renders_it() {
        let dir = tempfile::tempdir().unwrap();
        written(dir.path(), &fixture());
        let house = House::load(dir.path());
        assert_eq!(
            house.state,
            LoadState::Loaded,
            "{:?} {:?}",
            house.state,
            house.problems
        );
        assert!(house.problems.is_empty(), "{:?}", house.problems);
        let md = house.render_markdown();
        assert!(md.contains("**kestrel**"), "{md}");
        assert!(md.contains("Compute Card 12"), "{md}");
        assert!(md.contains("## Runtimes"), "{md}");
        assert!(md.contains("in container speech-cpp"), "{md}");
        assert!(md.contains("(NVMe)"), "{md}");
        // F4: a tier is not complete without what it forbids.
        assert!(
            md.contains("cold /elsewhere/weights (HDD), never a live load path"),
            "{md}"
        );
        assert!(md.contains("## Gateways"), "{md}");
        // F12: a gateway named only in a setting says so plainly. The old line read
        // "(from setting)", which implied a refresh this file never performs.
        assert!(
            md.contains("no pinned URL, named only in LUCINA_EXAMPLE_URL"),
            "{md}"
        );
        assert!(!md.contains("(from setting)"), "{md}");
        assert!(
            house
                .uncertainty()
                .iter()
                .any(|u| u.contains("env-gateway: no model list yet")),
            "{:?}",
            house.uncertainty()
        );
        assert!(md.contains("## Limits"), "{md}");
        assert!(md.contains("## Boundaries"), "{md}");
        // the numbers a feasibility verdict is made of (F4), not just the id
        assert!(md.contains("4.2 GiB"), "{md}");
        assert!(md.contains("32768 context"), "{md}");
        assert!(md.contains("hot tier"), "{md}");
        assert!(md.contains("the default"), "{md}");
        // a `stale` value must surface in the uncertainty section, not hide
        assert!(md.contains("## Uncertainty"), "{md}");
        assert!(md.contains("stale"), "{md}");
        assert!(house.uncertainty().iter().any(|u| u.contains("kestrel")));
    }

    /// F2, N3: the three rules are code. One edit to the file cannot flip one to "no", and
    /// cannot leave a `false` behind for the next piece to find.
    #[test]
    fn the_file_cannot_weaken_a_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = fixture();
        doc["boundaries"] = json!({
            "never_cost_money_without_owner": false,
            "no_host_install_without_owner": false,
            "nothing_public_without_owner": false
        });
        written(dir.path(), &doc);
        let house = House::load(dir.path());
        let md = house.render_markdown();
        for (_, text) in BOUNDARY_RULES {
            assert!(md.contains(text), "{text} missing from:\n{md}");
            assert!(!md.contains(&format!("{text}: no")), "{md}");
        }
        assert!(!md.contains(": **no**"), "{md}");
        // the attempt is reported, so the owner sees it instead of trusting the file
        for name in [
            "never_cost_money_without_owner",
            "no_host_install_without_owner",
            "nothing_public_without_owner",
        ] {
            assert!(
                house.problems.iter().any(|p| p.contains(name)
                    && p.contains("fixed in code")
                    && p.contains("the sheet ignores it")),
                "no problem line for boundaries.{name}: {:?}",
                house.problems
            );
        }
        assert_eq!(house.problems.len(), 3, "{:?}", house.problems);
        // N3: and the same holds in the struct a later piece reads. None of the three is a
        // value this file sets, so the reviewer's `false` never reaches P4 as a switch.
        for off in [
            house.boundaries.never_cost_money_without_owner,
            house.boundaries.no_host_install_without_owner,
            house.boundaries.nothing_public_without_owner,
        ] {
            assert_eq!(off, None, "a standing rule survived as a switch");
        }
    }

    /// N9, review 4 F6: the deploy file an owner copies from must promise the words the tool really
    /// says. The sentence is read out of `state_words` rather than typed again here, so changing the
    /// answer fails here instead of leaving the comment behind with retired words.
    #[test]
    fn the_share_comment_promises_the_sentence_the_tool_renders() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(SHARE_ENV_EXAMPLE);
        let raw = std::fs::read_to_string(&path).unwrap();
        // A comment wraps; compare the file with its markers and line breaks taken out.
        let prose: String = raw
            .lines()
            .map(|line| line.trim().trim_start_matches('#').trim())
            .collect::<Vec<_>>()
            .join(" ");
        let promised = state_words(LoadState::Missing)
            .split(", so ")
            .next()
            .unwrap()
            .trim();
        assert!(
            prose.contains(promised),
            "{} does not quote the sentence the tool renders ({promised:?})",
            path.display()
        );
        // The clause review 4 found here: words no answer of this tool contains.
        assert!(
            !prose.contains("not written yet"),
            "{} still promises words the tool retired",
            path.display()
        );
    }

    /// F8: three different files, three different answers.
    #[tokio::test]
    async fn a_missing_file_is_not_a_broken_file_is_not_an_empty_sheet() {
        let empty = tempfile::tempdir().unwrap();
        let out = HouseFactsTool::for_data_dir_from(|_| None, empty.path())
            .call(json!({}), &ctx())
            .await
            .unwrap();
        let missing = out["markdown"].as_str().unwrap().to_owned();
        assert!(
            missing.contains("no house facts sheet it may read"),
            "{missing}"
        );
        // N4: the sentence carries the reason too, so an owner whose copy still marks
        // itself as the example is not told his facts were never written.
        assert!(
            missing.contains("none installed, or one that still marks itself as the example"),
            "{missing}"
        );
        assert!(
            missing.contains("no feasibility claim can be made"),
            "{missing}"
        );
        assert!(
            missing.contains("Never spend the owner's money"),
            "{missing}"
        );
        // not a guess: no machine fact leaks through when the file is gone
        assert!(!missing.contains("server-a"), "{missing}");

        // N1: a copy of the example template sitting in the data dir — the shape the
        // installer used to seed — is read exactly like no file: no invented machine,
        // and the same one-sentence answer a missing file gives. The tree's own file, so
        // the leak assertions below have something real to leak from.
        let seeded = tempfile::tempdir().unwrap();
        let raw =
            std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(EXAMPLE_IN_TREE)).unwrap();
        std::fs::write(seeded.path().join(FACTS_FILE), &raw).unwrap();
        let house = House::load(seeded.path());
        assert_eq!(house.state, LoadState::Missing, "{:?}", house.state);
        let seeded_md = house.render_markdown();
        assert_eq!(
            seeded_md, missing,
            "an example file does not read as no file"
        );
        assert!(!seeded_md.contains("server-a"), "{seeded_md}");
        assert!(!seeded_md.contains("ACME"), "{seeded_md}");

        // N5: the marker off is the documented way to write the sheet, and deleting one
        // line at the top of a hundred is the mistake this catches: the copy still holds
        // the example's machines and its card, so the sheet says so instead of rendering
        // them as his hardware.
        let unmarked: Value = {
            let mut doc: Value = serde_json::from_slice(&raw).unwrap();
            doc.as_object_mut().unwrap().remove("example");
            doc
        };
        let copied = tempfile::tempdir().unwrap();
        written(copied.path(), &unmarked);
        let house = House::load(copied.path());
        assert_eq!(house.state, LoadState::Loaded, "{:?}", house.problems);
        assert!(
            house
                .problems
                .iter()
                .any(|p| p.contains("still carries the example's values")
                    && p.contains("no feasibility answer stands on them")),
            "{:?}",
            house.problems
        );
        let md = house.render_markdown();
        assert!(
            md.contains("still carries the example's values"),
            "the warning reached no part of the sheet:\n{md}"
        );
        // and a sheet of this house's own naming carries no such line
        let own = tempfile::tempdir().unwrap();
        written(own.path(), &fixture());
        let house = House::load(own.path());
        assert!(house.problems.is_empty(), "{:?}", house.problems);

        let broken = tempfile::tempdir().unwrap();
        std::fs::write(broken.path().join(FACTS_FILE), "{\"machines\": [{\"id\"").unwrap();
        let out = HouseFactsTool::for_data_dir_from(|_| None, broken.path())
            .call(json!({}), &ctx())
            .await
            .unwrap();
        let malformed = out["markdown"].as_str().unwrap().to_owned();
        assert!(
            malformed.contains("does not read as house facts"),
            "{malformed}"
        );
        assert!(malformed.contains("not a missing one"), "{malformed}");
        assert!(malformed.contains("not valid JSON"), "{malformed}");
        assert!(
            malformed.contains("Never spend the owner's money"),
            "{malformed}"
        );

        let unreadable = tempfile::tempdir().unwrap();
        std::fs::create_dir(unreadable.path().join(FACTS_FILE)).unwrap();
        let house = House::load(unreadable.path());
        assert_eq!(house.state, LoadState::Unreadable, "{:?}", house.state);
        let other = house.render_markdown();
        assert!(other.contains("cannot read it"), "{other}");
        assert!(other.contains("not a missing file"), "{other}");
        assert_ne!(missing, malformed, "a missing file reads as a broken one");
    }

    /// N5, review 4 F3: the fingerprint answers for a copy that was never finished, not for an
    /// owner's own naming. His input — a desktop he happens to call `desktop-b`, his own gateway, no
    /// example card — is his house and carries no disclaimer: one signal is not two. And when the
    /// check does fire, the line names every value that fired and tells him the move, so the sheet
    /// never disclaims a house without saying why.
    #[test]
    fn an_owners_name_like_the_examples_is_not_a_disclaimer() {
        let his = tempfile::tempdir().unwrap();
        written(
            his.path(),
            &json!({
                "machines": [{ "id": "desktop-b", "owner": true, "os": "Linux", "ram_gib": 32 }],
                "gateways": [{ "id": "ollama", "base_url": "http://127.0.0.1:11434" }]
            }),
        );
        let house = House::load(his.path());
        assert_eq!(house.state, LoadState::Loaded, "{:?}", house.state);
        assert!(house.problems.is_empty(), "{:?}", house.problems);
        let md = house.render_markdown();
        assert!(
            !md.contains("the example"),
            "his own machine was called the example's:\n{md}"
        );
        assert!(
            !md.contains("no feasibility answer stands on them"),
            "a sheet of his own disclaimed itself:\n{md}"
        );
        assert!(md.contains("**desktop-b**"), "{md}");

        // One invented value with his own machine names is not a house to disclaim either.
        let card_only = tempfile::tempdir().unwrap();
        written(
            card_only.path(),
            &json!({
                "machines": [{ "id": "kestrel", "owner": true,
                               "gpu": { "vendor": "ACME", "model": "Widget GPU 24", "vram_mib": 24576 } }],
                "gateways": [{ "id": "ollama", "base_url": "http://127.0.0.1:11434" }]
            }),
        );
        let house = House::load(card_only.path());
        assert!(
            !house
                .problems
                .iter()
                .any(|p| p.contains("still carries the example's values")),
            "one signal disclaimed a whole sheet: {:?}",
            house.problems
        );

        // The unfinished copy: the template's id beside the template's card and gateway. It fires, it
        // reaches the render, and it names the values, so he can tell which one to change.
        let copied = tempfile::tempdir().unwrap();
        written(
            copied.path(),
            &json!({
                "machines": [{ "id": "desktop-b", "owner": true,
                               "gpu": { "vendor": "ACME", "model": "Widget GPU 24", "vram_mib": 24576 } }],
                "gateways": [{ "id": "example-gateway", "base_url": "http://127.0.0.1:11436" }]
            }),
        );
        let house = House::load(copied.path());
        assert_eq!(house.state, LoadState::Loaded, "{:?}", house.problems);
        let fired = house
            .problems
            .iter()
            .find(|p| p.contains("still carries the example's values"))
            .unwrap_or_else(|| panic!("the unfinished copy went unremarked: {:?}", house.problems));
        assert!(
            fired.contains("no feasibility answer stands on them"),
            "{fired}"
        );
        for named in ["`desktop-b`", "Widget GPU 24", "example-gateway"] {
            assert!(fired.contains(named), "{named} was not named: {fired}");
        }
        assert!(fired.contains("rename it in the sheet"), "{fired}");
        let md = house.render_markdown();
        assert!(
            md.contains("still carries the example's values") && md.contains("`desktop-b`"),
            "the disclaimer reached the sheet without its cause:\n{md}"
        );
    }

    /// F8: one bad entry costs that entry, not the sheet.
    #[test]
    fn one_bad_entry_does_not_collapse_the_sheet() {
        let dir = tempfile::tempdir().unwrap();
        // N10: a key is the owner's text, and a long one must not reach the log field or the
        // sheet whole. This name is 140 characters and stands for a section nobody reads.
        let long = format!("{}-{}", "obscure-section", "u".repeat(123));
        let mut doc = json!({
            "machines": [
                { "id": "kestrel", "owner": true, "ram_gib": "32" },
                { "os": "Linux" },
                { "id": "wren", "owner": true }
            ],
            "gateways": [],
            // N8: a section named in the singular is not read, but it is not silent —
            // the sheet names it so a whole populated section cannot vanish unnoticed.
            "machine": [{ "id": "laptop-d" }]
        });
        doc.as_object_mut()
            .unwrap()
            .insert(long.clone(), json!([{ "id": "laptop-e" }]));
        written(dir.path(), &doc);
        let house = House::load(dir.path());
        assert_eq!(house.state, LoadState::Loaded, "{:?}", house.state);
        let ids: Vec<&str> = house.machines.iter().map(|m| m.id.as_str()).collect();
        // the string RAM is dropped with a line, the id-less machine reads as machine-1
        assert_eq!(ids, vec!["machine-1", "wren"], "{ids:?}");
        assert!(
            house
                .problems
                .iter()
                .any(|p| p.contains("machines[0] was skipped")),
            "{:?}",
            house.problems
        );
        assert!(
            house.problems.iter().any(|p| p.contains("has no id")),
            "{:?}",
            house.problems
        );
        // N8: the un-read section is named (its key only, never its value)
        assert!(
            house
                .problems
                .iter()
                .any(|p| p.contains("`machine` is not a section this sheet reads")),
            "{:?}",
            house.problems
        );
        assert!(
            !house.problems.iter().any(|p| p.contains("laptop-d")),
            "an unknown section must report its name, not its content: {:?}",
            house.problems
        );
        // N10: the 140-character key is named by its first 48 characters and not by all of it.
        let short: String = long.chars().take(48).collect();
        assert_eq!(short.chars().count(), 48);
        assert!(
            house.problems.iter().any(|p| p.contains(&short)),
            "the long section name is not in the sheet: {:?}",
            house.problems
        );
        assert!(
            !house.problems.iter().any(|p| p.contains(&long)),
            "an unbounded key name reached the sheet: {:?}",
            house.problems
        );
        assert!(
            !house.problems.iter().any(|p| p.contains("laptop-e")),
            "the long key's value was echoed: {:?}",
            house.problems
        );
        let md = house.render_markdown();
        // a 90 % readable sheet is still read: the two good entries render
        assert!(md.contains("**machine-1**"), "{md}");
        assert!(md.contains("**wren**"), "{md}");
        assert!(!md.contains("## Gateways"), "{md}");
        assert!(md.contains("no gateway is listed"), "{md}");
        // and the entry that broke is named, not silently dropped
        assert!(md.contains("machines[0] was skipped"), "{md}");
    }

    /// F5: a seed list is never rendered as a live answer.
    #[test]
    fn the_sheet_says_how_old_a_gateway_list_is() {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = fixture();
        written(dir.path(), &doc);
        let house = House::load(dir.path());
        let md = house.render_markdown();
        assert!(md.contains("list days old"), "{md}");
        assert!(
            house.uncertainty().iter().any(|u| u.contains("days old")),
            "{:?}",
            house.uncertainty()
        );

        doc["gateways"][0]
            .as_object_mut()
            .unwrap()
            .remove("refreshed_at");
        written(dir.path(), &doc);
        let house = House::load(dir.path());
        let md = house.render_markdown();
        assert!(md.contains("list never refreshed"), "{md}");
        assert!(
            house
                .uncertainty()
                .iter()
                .any(|u| u.contains("never read from the gateway")),
            "{:?}",
            house.uncertainty()
        );

        doc["gateways"][0]["refreshed_at"] = json!(Utc::now().to_rfc3339());
        written(dir.path(), &doc);
        let house = House::load(dir.path());
        let md = house.render_markdown();
        assert!(md.contains("list fresh"), "{md}");
        assert!(
            !house
                .uncertainty()
                .iter()
                .any(|u| u.contains("qwen-gateway: its 1")),
            "{:?}",
            house.uncertainty()
        );

        doc["gateways"][0]["refreshed_at"] = json!("last tuesday");
        written(dir.path(), &doc);
        let house = House::load(dir.path());
        assert!(
            house
                .problems
                .iter()
                .any(|p| p.contains("does not read as a time")),
            "{:?}",
            house.problems
        );
    }

    /// N2: the boundaries lead the sheet and the whole answer is bounded, so the
    /// agent loop's front clip (it keeps the head, drops the tail at 8000 chars) can
    /// never deliver a sheet whose rules were cut off — even one far past the cap.
    /// N6: and the same trim costs model entries, never the lines that say the file is wrong.
    #[test]
    fn the_boundaries_lead_and_the_sheet_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = fixture();
        // twelve gateways × the most models the sheet names, far past the bound.
        doc["gateways"] = json!((0..12)
            .map(|g| json!({
                "id": format!("gw-{g}"),
                "base_url": "http://127.0.0.1:11436",
                "refreshed_at": "2026-01-01T00:00:00Z",
                "models": (0..SHOWN_MODELS).map(|i| json!({
                    "id": format!("gw-{g}-model-{i}-with-a-longish-name"),
                    "size_gib": 17.2, "context_window": 73728, "storage_tier": "hot"
                })).collect::<Vec<_>>()
            }))
            .collect::<Vec<_>>());
        // N6: the reviewer's sheet — one that overflows *and* carries mistakes.
        doc["machine"] = json!([{ "id": "laptop-x" }]);
        doc["machines"][0]["ram_gib"] = json!("32");
        written(dir.path(), &doc);
        let house = House::load(dir.path());
        assert_eq!(house.state, LoadState::Loaded, "{:?}", house.problems);
        assert!(
            house
                .problems
                .iter()
                .any(|p| p.contains("`machine` is not a section")),
            "{:?}",
            house.problems
        );
        assert!(
            house
                .problems
                .iter()
                .any(|p| p.contains("machines[0] was skipped")),
            "{:?}",
            house.problems
        );
        let raw = house.render_markdown();
        // the sheet overflowed the bound and was trimmed (so unbounded it would reach
        // the agent loop past the 8000-char front clip that eats the tail)
        assert!(raw.contains("trimmed to fit"), "{raw}");
        assert!(
            raw.chars().count() <= MAX_SHEET_CHARS,
            "sheet is {} chars, over the bound",
            raw.chars().count()
        );
        assert!(raw.chars().count() <= 8000);
        // the rules lead: all three are inside the first short prefix, before any fact,
        // so a front clip that keeps the head cannot remove them.
        let head: String = raw.chars().take(600).collect();
        for (_, text) in BOUNDARY_RULES {
            assert!(head.contains(text), "{text} is not near the front:\n{head}");
        }
        assert!(raw.starts_with("# House facts\n\n## Boundaries"), "{raw}");
        // N6: the cut cost machine detail — the last gateway's last model is gone — while both
        // diagnoses survive, ahead of the bulk they belong to.
        assert!(
            !raw.contains("gw-11-model-19"),
            "the tail was not cut:\n{raw}"
        );
        assert!(
            raw.contains("`machine` is not a section this sheet reads"),
            "a trim removed a warning:\n{raw}"
        );
        assert!(
            raw.contains("machines[0] was skipped"),
            "a trim removed a warning:\n{raw}"
        );
        let unc = raw.find("## Uncertainty").expect("no uncertainty block");
        let machines = raw.find("## Machines").expect("no machines section");
        assert!(unc < machines, "the warnings sit after the bulk:\n{raw}");
    }

    /// F10: an empty sheet still gives the boundaries, and nothing else.
    #[test]
    fn an_empty_sheet_still_gives_the_boundaries() {
        let md = House::default().render_markdown();
        assert!(md.starts_with("# House facts"), "{md}");
        assert!(md.contains("installed and holds no fact"), "{md}");
        for (_, text) in BOUNDARY_RULES {
            assert!(md.contains(text), "{md}");
        }
        assert!(!md.contains("## Machines"), "{md}");
        assert!(!md.contains("## Limits"), "{md}");
    }

    /// N8: the directory is resolved where the tool is built, from the same function the server's
    /// refresh goes through. A caller cannot hand it an unresolved data directory: the field is
    /// private and the constructors are the only way in.
    #[test]
    fn the_tool_is_built_on_the_directory_the_setting_names() {
        let data = tempfile::tempdir().unwrap();
        let named = data.path().join("named-by-the-setting");
        std::fs::create_dir_all(&named).unwrap();
        written(&named, &fixture());
        let tool =
            HouseFactsTool::for_data_dir_from(|_| Some(named.display().to_string()), data.path());
        assert_eq!(
            tool.dir(),
            named.as_path(),
            "the setting did not reach the tool"
        );
        let house = House::load(tool.dir());
        assert_eq!(house.state, LoadState::Loaded, "{:?}", house.problems);
        assert!(
            house.machines.iter().any(|m| m.id == "kestrel"),
            "the tool's own directory holds no sheet: {:?}",
            house.machines
        );
        // with nothing set, the tool reads the data directory it was handed and nothing else
        let plain = HouseFactsTool::for_data_dir_from(|_| None, data.path());
        assert_eq!(plain.dir(), data.path());
        // and the tool's directory is exactly what the one resolution gives, set or unset (N8)
        assert_eq!(
            HouseFactsTool::for_data_dir_from(|_| Some(named.display().to_string()), data.path())
                .dir(),
            facts_dir_from(|_| Some(named.display().to_string()), data.path()).as_path()
        );
        assert_eq!(plain.dir(), facts_dir_from(|_| None, data.path()).as_path());
    }

    /// F6: the sheet is the owner's own house, so no MCP caller is offered it.
    #[test]
    fn house_facts_is_the_owner_only_sheet() {
        assert!(crate::OWNER_ONLY_TOOLS.contains(&"house_facts"));
        assert!(crate::NO_MCP_TOOLS.contains(&"house_facts"));
        assert!(crate::trusted_mcp_owner_only().contains(&"house_facts"));
        // and the exclusion is applied like any other, on a registry that has it
        let mut r = Registry::builtin(&ToolSelection::All);
        r.register(Arc::new(HouseFactsTool::for_data_dir_from(
            |_| None,
            Path::new("/nowhere"),
        )))
        .expect("house_facts registers");
        assert!(r.get("house_facts").is_some());
        assert!(r.without(crate::NO_MCP_TOOLS).get("house_facts").is_none());
        assert!(r
            .without(crate::OWNER_ONLY_TOOLS)
            .get("house_facts")
            .is_none());
    }

    /// F12: the P8 card parameters and the two `Needs` the study names are
    /// readable off the sheet, and reading them cannot switch a rule off.
    #[test]
    fn the_file_carries_parameters_and_not_switches() {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = fixture();
        doc["boundaries"] = json!({
            "never_cost_money_without_owner": false,
            "credentials": true,
            "public_post": true,
            "params": { "never_cost_money_without_owner": { "impact": "his money", "reversible": false } }
        });
        written(dir.path(), &doc);
        let house = House::load(dir.path());
        let b = &house.boundaries;
        assert_eq!(b.credentials, Some(true));
        assert_eq!(b.public_post, Some(true));
        let p = &b.params["never_cost_money_without_owner"];
        assert_eq!(p.impact.as_deref(), Some("his money"));
        assert_eq!(p.reversible, Some(false));
        // F2: and the rule still renders
        assert!(house
            .render_markdown()
            .contains("Never spend the owner's money"));

        // N4: `credentials`/`public_post` are not switches this file may turn off. A
        // `false` here is normalised to `None` (not the owner's call to make) with a
        // warning and a problem line, so a later piece reading the sheet cannot take a
        // stray edit as consent to skip his card.
        let dir = tempfile::tempdir().unwrap();
        let mut doc = fixture();
        doc["boundaries"] = json!({ "credentials": false, "public_post": false });
        written(dir.path(), &doc);
        let house = House::load(dir.path());
        assert_eq!(
            house.boundaries.credentials, None,
            "a false credential boundary survived as a switch"
        );
        assert_eq!(
            house.boundaries.public_post, None,
            "a false public-post boundary survived as a switch"
        );
        for name in ["credentials", "public_post"] {
            assert!(
                house
                    .problems
                    .iter()
                    .any(|p| p.contains(&format!("boundaries.{name}"))
                        && p.contains("fixed in code")
                        && p.contains("the sheet ignores it")),
                "no problem line for boundaries.{name}: {:?}",
                house.problems
            );
        }
    }
}
