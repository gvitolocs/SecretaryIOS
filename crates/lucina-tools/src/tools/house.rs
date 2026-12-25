//! `house_facts`: the house facts sheet — the owner's machines, the local model
//! runtimes and gateways, the GPU budget, and the standing boundaries.
//!
//! The single source is a small, reviewed file (`deploy/facts/lucina-house.json`
//! on nezopt). This module owns the model, the load and the markdown render, so
//! the tool here (read-only) and the server's refresh (`crates/lucina-server/src/
//! facts.rs`) share one definition. It holds machine and runtime facts only: no
//! secret, no person, no address that is not already in the tree.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, Ctx, SideEffect, Tool, ToolResult};

/// The file name the house facts live under, inside the configured directory.
pub const FACTS_FILE: &str = "lucina-house.json";

#[derive(Deserialize, JsonSchema)]
struct Args {}

/// A graphics card. `vram_mib` is what the host reports; `stale` marks a figure
/// that is the last known one because the host could not be re-measured.
#[derive(Deserialize, Default, Clone)]
pub struct Gpu {
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub vram_mib: Option<u64>,
    #[serde(default)]
    pub stale: bool,
}

#[derive(Deserialize, Default, Clone)]
pub struct Disk {
    pub tier: Option<String>,
    pub path: Option<String>,
    pub kind: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
pub struct Machine {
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
}

/// A local inference runtime (llama.cpp over Vulkan, whisper.cpp, …).
#[derive(Deserialize, Default, Clone)]
pub struct Runtime {
    pub id: String,
    pub kind: Option<String>,
    /// `host`, or a container name.
    pub location: Option<String>,
    pub container: Option<String>,
    pub models_alias: Option<String>,
}

/// A model gateway. `models` is the live list: `refresh` rewrites only this
/// sub-tree, so every other value in the file stays exactly as the owner set it.
#[derive(Deserialize, Default, Clone)]
pub struct Gateway {
    pub id: String,
    /// Pinned base URL the refresh reads (`GET {base_url}/v1/models`).
    pub base_url: Option<String>,
    /// Name — never value — of a setting that could hold the base URL.
    pub base_url_env: Option<String>,
    pub from: Option<String>,
    #[serde(default)]
    pub models: Vec<Value>,
}

#[derive(Deserialize, Default, Clone)]
pub struct Limits {
    pub gpu_budget_mib: Option<u64>,
    pub reserve_mib: Option<u64>,
    #[serde(default)]
    pub leases: BTreeMap<String, u64>,
}

fn yes() -> bool {
    true
}

/// The owner's standing rules. They always render, even when the file is gone.
#[derive(Deserialize, Clone)]
pub struct Boundaries {
    #[serde(default = "yes")]
    pub never_cost_money_without_owner: bool,
    #[serde(default = "yes")]
    pub no_host_install_without_owner: bool,
    #[serde(default = "yes")]
    pub nothing_public_without_owner: bool,
}

impl Default for Boundaries {
    fn default() -> Self {
        Self {
            never_cost_money_without_owner: true,
            no_host_install_without_owner: true,
            nothing_public_without_owner: true,
        }
    }
}

#[derive(Deserialize, Default, Clone)]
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
    /// Set by [`House::fallback`]: the file could not be read, so the render
    /// gives one clear sentence and the boundaries only, never a guessed fact.
    #[serde(default, skip)]
    pub missing: bool,
}

impl House {
    /// Read `dir/lucina-house.json`.
    pub fn load(dir: &Path) -> std::io::Result<House> {
        let text = std::fs::read_to_string(dir.join(FACTS_FILE))?;
        serde_json::from_str(&text)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))
    }

    /// What to show when the file is unreadable: the boundaries, nothing else.
    pub fn fallback() -> House {
        House {
            missing: true,
            ..Default::default()
        }
    }

    /// Values the sheet carries but has not confirmed on the live host, and
    /// gateways whose model list was never fetched. The render turns these into
    /// an uncertainty section, so a verdict built on them cannot read as fact.
    pub fn uncertainty(&self) -> Vec<String> {
        let mut out = Vec::new();
        for m in &self.machines {
            if let Some(g) = &m.gpu {
                if g.stale {
                    let name = match (g.vendor.as_deref(), g.model.as_deref()) {
                        (Some(v), Some(mm)) => format!("{v} {mm}"),
                        (Some(v), None) => v.to_string(),
                        (None, Some(mm)) => mm.to_string(),
                        (None, None) => "GPU".to_string(),
                    };
                    out.push(format!(
                        "{} on {}: the GPU figure is stale (the host was not re-measured)",
                        name, m.id
                    ));
                }
            }
        }
        for g in &self.gateways {
            if g.models.is_empty() {
                out.push(format!(
                    "gateway {}: no model list yet (never refreshed, or unreachable)",
                    g.id
                ));
            }
        }
        out
    }

    /// The sheet as markdown, in the fixed order machine → GPU → runtime →
    /// gateway → model, then uncertainty and boundaries.
    pub fn render_markdown(&self) -> String {
        let mut s = String::from("# House facts\n\n");
        if self.missing {
            s.push_str(
                "The house facts file could not be read, so only the owner's standing \
                 boundaries are given here; no machine or model fact is assumed.\n\n",
            );
            s.push_str("## Boundaries\n\n");
            s.push_str(&render_boundaries(&self.boundaries));
            return s;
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
                    let name = match (g.vendor.as_deref(), g.model.as_deref()) {
                        (Some(v), Some(mm)) => format!("{v} {mm}"),
                        (Some(v), None) => v.to_string(),
                        (None, Some(mm)) => mm.to_string(),
                        (None, None) => "GPU".to_string(),
                    };
                    match g.vram_mib {
                        Some(v) => s.push_str(&format!(
                            "  - GPU: {name}, {v} MiB{}\n",
                            if g.stale { " (stale)" } else { "" }
                        )),
                        None => s.push_str(&format!("  - GPU: {name}\n")),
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
                        .map(|d| match (d.tier.as_deref(), d.path.as_deref()) {
                            (Some(t), Some(p)) => format!("{t} {p}"),
                            (None, Some(p)) => p.to_string(),
                            (Some(t), None) => t.to_string(),
                            (None, None) => "disk".to_string(),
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
            }
            s.push('\n');
        }
        if !self.runtimes.is_empty() {
            s.push_str("## Runtimes\n\n");
            for r in &self.runtimes {
                let at = r.location.as_deref().unwrap_or("host");
                let kind = r.kind.as_deref().unwrap_or("runtime");
                let alias = r
                    .models_alias
                    .as_deref()
                    .map(|a| format!(" — {a}"))
                    .unwrap_or_default();
                s.push_str(&format!("- **{}** ({kind} on {at}){alias}\n", r.id));
            }
            s.push('\n');
        }
        if !self.gateways.is_empty() {
            s.push_str("## Gateways\n\n");
            for g in &self.gateways {
                let url = g
                    .base_url
                    .as_deref()
                    .or(g.base_url_env.as_deref().map(|_| "from setting"))
                    .unwrap_or("no base URL");
                let from = g.from.as_deref().unwrap_or("model list");
                s.push_str(&format!(
                    "- **{}** ({url}, {from}): {}\n",
                    g.id,
                    g.models.len()
                ));
                for m in g.models.iter().take(20) {
                    if let Some(id) = m.get("id").and_then(Value::as_str) {
                        s.push_str(&format!("  - {id}\n"));
                    }
                }
            }
            s.push('\n');
        }
        s.push_str("## Limits\n\n");
        if let Some(b) = self.limits.gpu_budget_mib {
            let reserve = self
                .limits
                .reserve_mib
                .map(|r| format!(" (reserve {r} MiB)"))
                .unwrap_or_default();
            s.push_str(&format!("- GPU budget: {b} MiB{reserve}\n"));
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
        let unc = self.uncertainty();
        if !unc.is_empty() {
            s.push_str("## Uncertainty\n\n");
            for u in &unc {
                s.push_str(&format!("- {u}\n"));
            }
            s.push('\n');
        }
        s.push_str("## Boundaries\n\n");
        s.push_str(&render_boundaries(&self.boundaries));
        s
    }
}

fn render_boundaries(b: &Boundaries) -> String {
    let on = |v: bool| if v { "yes" } else { "no" };
    format!(
        "- Never spend the owner's money without his yes: {}\n\
         - No install or host change on his machines without his yes: {}\n\
         - Nothing public (no post, publish, upload or going live) without his yes: {}\n",
        on(b.never_cost_money_without_owner),
        on(b.no_host_install_without_owner),
        on(b.nothing_public_without_owner),
    )
}

/// The `house_facts` tool: read-only, renders the sheet for a turn.
pub struct HouseFactsTool {
    /// Directory holding [`FACTS_FILE`].
    pub dir: PathBuf,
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
    async fn call(&self, _args: Value, _ctx: &Ctx) -> ToolResult {
        let house = House::load(&self.dir).unwrap_or_else(|_| House::fallback());
        Ok(json!({ "markdown": house.render_markdown() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolEnv;
    use std::sync::Arc;

    fn ctx() -> Ctx {
        let dir = tempfile::tempdir().unwrap();
        Ctx::new(
            Arc::new(ToolEnv::new(dir.path(), chrono_tz::Europe::Copenhagen)),
            "web",
            "test",
        )
    }

    fn fixture() -> Value {
        json!({
            "machines": [
                { "id": "nezopt", "owner": true, "os": "Linux x86_64",
                  "gpu": { "vendor": "AMD", "model": "RX 7900 XTX", "vram_mib": 24576, "stale": true },
                  "cpus": "Ryzen 5 7600, 12 threads", "ram_gib": 61,
                  "disks": [{ "tier": "hot", "path": "~/models/.nvme", "kind": "NVMe" }],
                  "network": "home server", "always_on": ["lucina-rs"] },
                { "id": "nespc", "owner": true, "os": "Ubuntu", "network": "Wi-Fi" }
            ],
            "runtimes": [
                { "id": "llama-cpp-vulkan", "kind": "llama.cpp-vulkan", "location": "host" }
            ],
            "gateways": [
                { "id": "qwen-gateway", "base_url": "http://127.0.0.1:11436",
                  "from": "GET /v1/models", "models": [{ "id": "qwen3.8:27b-q4-72k" }] }
            ],
            "limits": { "gpu_budget_mib": 24560, "reserve_mib": 1024,
                        "leases": { "lucina-vision": 11000 } },
            "boundaries": { "never_cost_money_without_owner": true,
                            "no_host_install_without_owner": true,
                            "nothing_public_without_owner": true }
        })
    }

    #[test]
    fn parses_a_fixture_and_renders_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FACTS_FILE),
            serde_json::to_vec_pretty(&fixture()).unwrap(),
        )
        .unwrap();
        let house = House::load(dir.path()).unwrap();
        let md = house.render_markdown();
        assert!(md.contains("**nezopt**"), "{md}");
        assert!(md.contains("RX 7900 XTX"), "{md}");
        assert!(md.contains("## Runtimes"), "{md}");
        assert!(md.contains("## Gateways"), "{md}");
        assert!(md.contains("## Limits"), "{md}");
        assert!(md.contains("## Boundaries"), "{md}");
        // a `stale` value must surface in the uncertainty section, not hide
        assert!(md.contains("## Uncertainty"), "{md}");
        assert!(md.contains("stale"), "{md}");
        assert!(house.uncertainty().iter().any(|u| u.contains("nezopt")));
    }

    #[tokio::test]
    async fn a_missing_file_gives_boundaries_and_no_guess() {
        let dir = tempfile::tempdir().unwrap(); // empty: no facts file
        let tool = HouseFactsTool {
            dir: dir.path().to_path_buf(),
        };
        let out = tool.call(json!({}), &ctx()).await.unwrap();
        let md = out["markdown"].as_str().unwrap();
        assert!(md.contains("could not be read"), "{md}");
        assert!(md.contains("Never spend the owner's money"), "{md}");
        // not a guess: no machine fact leaks through when the file is gone
        assert!(!md.contains("nezopt"), "{md}");
        assert!(!md.contains("RX 7900"), "{md}");
    }
}
