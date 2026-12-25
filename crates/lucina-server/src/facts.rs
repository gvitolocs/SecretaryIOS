//! The house facts sheet: the server's reader and the one refresh.
//!
//! The single source is `deploy/facts/lucina-house.json` (§3-e): a small,
//! reviewed file of machine and runtime facts. The [`House`] model, its load and
//! its markdown render live in `lucina_tools::tools::house` so the read-only
//! `house_facts` tool there and this refresh share one definition. Here the
//! server adds the only thing that touches the network: `refresh` re-reads each
//! gateway's live model list with a loopback `GET {base_url}/v1/models` and
//! rewrites **only** the `gateways[].models[]` sub-tree, atomically. Every other
//! value in the file stays exactly as the owner wrote it.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

pub use lucina_tools::tools::house::{House, FACTS_FILE};

/// Read the sheet from `dir`. Kept here so callers depend on the server's facts
/// module, not on the tool crate directly.
pub fn load(dir: &Path) -> std::io::Result<House> {
    House::load(dir)
}

/// What one [`refresh`] did: which gateways came back and which did not.
#[derive(Debug, Default)]
pub struct RefreshReport {
    /// Gateway ids whose `models` list was rewritten from a live answer.
    pub updated: Vec<String>,
    /// Gateway ids left untouched (no base URL, an error, or a bad shape), each
    /// with the reason. The old list is kept, never deleted.
    pub failed: Vec<String>,
}

/// Refresh every gateway's model list in the file, in place and atomically.
///
/// For each `gateways[]` entry with a `base_url`, GET `{base_url}/v1/models` and
/// replace that entry's `models` with the returned `data` array. Nothing else in
/// the file is modified: `refresh` reads the whole document as JSON, mutates only
/// the `models` sub-tree of the gateways it reached, and writes it back with
/// [`lucina_store::write_atomic`] (0600, temp + fsync + rename). A gateway that
/// cannot be reached keeps its previous list; the old fact is kept, not deleted.
pub async fn refresh(dir: &Path) -> Result<RefreshReport, String> {
    let path = dir.join(FACTS_FILE);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut doc: Value =
        serde_json::from_str(&text).map_err(|e| format!("cannot parse {}: {e}", path.display()))?;

    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("refresh client: {e}"))?;

    let mut report = RefreshReport::default();
    if let Some(gateways) = doc.get_mut("gateways").and_then(Value::as_array_mut) {
        for gw in gateways.iter_mut() {
            let id = gw
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("gateway")
                .to_owned();
            let base = match gw.get("base_url").and_then(Value::as_str) {
                Some(b) if !b.trim().is_empty() => b.trim_end_matches('/').to_owned(),
                _ => continue, // no pinned base URL: nothing to fetch for it
            };
            match http
                .get(format!("{base}/v1/models"))
                .send()
                .await
                .and_then(|r| r.error_for_status())
            {
                Ok(resp) => match resp.json::<Value>().await {
                    Ok(v) => match v.get("data") {
                        Some(data) if data.is_array() => {
                            gw["models"] = data.clone();
                            report.updated.push(id);
                        }
                        _ => report
                            .failed
                            .push(format!("{id}: response has no `data` array")),
                    },
                    Err(e) => report.failed.push(format!("{id}: bad JSON: {e}")),
                },
                Err(e) => report.failed.push(format!("{id}: {}", e.without_url())),
            }
        }
    }

    // Rewrite the file only when at least one gateway actually changed, so an
    // all-failed refresh never rewrites the owner's file or its permissions.
    if !report.updated.is_empty() {
        let bytes = serde_json::to_vec_pretty(&doc).map_err(|e| format!("serialize: {e}"))?;
        lucina_store::write_atomic(&path, &bytes)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn facts_dir() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/facts")
            .canonicalize()
            .expect("the deploy facts file is in the tree")
    }

    /// §3-e: `device.rs:MACHINES` is the summary of the same owner machines the
    /// file lists. This keeps them from drifting apart silently: the owner
    /// machines in the file all appear in the summary, and a machine the file
    /// marks not-the-owner's never appears in it.
    #[test]
    fn device_summary_agrees_with_the_facts_file() {
        let house = load(&facts_dir()).expect("the deploy facts file parses");
        let owner: Vec<&str> = house
            .machines
            .iter()
            .filter(|m| m.owner)
            .map(|m| m.id.as_str())
            .collect();
        let others: Vec<&str> = house
            .machines
            .iter()
            .filter(|m| !m.owner)
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(owner.len(), 2, "the owner has two machines in the sheet");
        for id in &owner {
            assert!(
                crate::device::MACHINES.contains(id),
                "MACHINES must name the owner's machine {id}"
            );
        }
        for id in &others {
            assert!(
                !crate::device::MACHINES.contains(id),
                "{id} is not one of the owner's machines; keep it out of MACHINES"
            );
        }
    }

    /// §3-e (iv): a wiremock gateway proves `refresh` rewrites only the
    /// `gateways[].models[]` sub-tree, and that it writes the file atomically.
    #[tokio::test]
    async fn refresh_changes_only_the_models_subtree() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"id": "new-a"}, {"id": "new-b"}]})),
            )
            .mount(&srv)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let doc = serde_json::json!({
            "machines": [{"id": "nezopt", "owner": true, "gpu": {"vendor": "AMD", "model": "RX 7900 XTX", "vram_mib": 24576, "stale": true}}],
            "runtimes": [{"id": "llama-cpp-vulkan", "kind": "llama.cpp-vulkan", "location": "host"}],
            "gateways": [{"id": "qwen", "base_url": srv.uri(), "from": "GET /v1/models", "models": [{"id": "old"}]}],
            "limits": {"gpu_budget_mib": 24560, "reserve_mib": 1024, "leases": {"lucina-vision": 11000}},
            "boundaries": {"never_cost_money_without_owner": true, "no_host_install_without_owner": true, "nothing_public_without_owner": true}
        });
        std::fs::write(
            dir.path().join(FACTS_FILE),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();

        let report = refresh(dir.path()).await.unwrap();
        assert_eq!(report.updated, vec!["qwen".to_owned()], "{report:?}");
        assert!(report.failed.is_empty(), "{report:?}");

        let after: Value =
            serde_json::from_slice(&std::fs::read(dir.path().join(FACTS_FILE)).unwrap()).unwrap();

        // The full expectation: the input with only its models sub-tree swapped.
        let mut expected = doc;
        expected["gateways"][0]["models"] = serde_json::json!([{"id": "new-a"}, {"id": "new-b"}]);
        assert_eq!(after, expected, "only gateways[].models[] may change");
        assert_eq!(after["gateways"][0]["base_url"], srv.uri());
        assert_eq!(after["gateways"][0]["from"], "GET /v1/models");
        assert_eq!(after["machines"][0]["gpu"]["vram_mib"], 24576);
        assert_eq!(after["limits"]["gpu_budget_mib"], 24560);

        // Atomic write: the facts file lands 0600 with no temp file left behind.
        let mode = std::fs::metadata(dir.path().join(FACTS_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "written through write_atomic");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n != FACTS_FILE)
            .collect();
        assert!(leftovers.is_empty(), "no temp file left: {leftovers:?}");
    }

    /// §3-e (iii): an unreachable gateway keeps its previous list — the old fact
    /// is marked stale by staying, never deleted — and the file is untouched.
    #[tokio::test]
    async fn refresh_keeps_the_old_list_when_the_gateway_is_down() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&srv)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let doc = serde_json::json!({
            "gateways": [{"id": "qwen", "base_url": srv.uri(), "from": "GET /v1/models", "models": [{"id": "still-here"}]}]
        });
        let raw = serde_json::to_vec(&doc).unwrap();
        std::fs::write(dir.path().join(FACTS_FILE), &raw).unwrap();

        let report = refresh(dir.path()).await.unwrap();
        assert!(report.updated.is_empty(), "{report:?}");
        assert_eq!(report.failed.len(), 1, "{report:?}");
        // Nothing was rewritten: the file is byte-for-byte what it was.
        assert_eq!(std::fs::read(dir.path().join(FACTS_FILE)).unwrap(), raw);
    }
}
