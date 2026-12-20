//! Typed launch body for lucina-agentd `POST /agents`.
//!
//! agentd reads every label as a string. A boolean or null in `labels` is a
//! 422 (`invalid type: boolean, expected a string`). This builder is the only
//! shape Lucina's chat tools and jobs send.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;
use serde_json::{json, Value};

/// Wire contract of agentd's `CreateRequest.labels`.
pub type AgentLabels = BTreeMap<String, String>;

/// One create request, camelCase on the wire.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLaunch {
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub cwd: String,
    pub prompt: String,
    pub title: String,
    pub labels: AgentLabels,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_option_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub queue: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub browser: bool,
}

impl AgentLaunch {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Labels Lucina puts on every run she starts.
pub fn lucina_labels(reach: Option<&str>, act: bool) -> AgentLabels {
    let mut labels = AgentLabels::from([
        ("from".into(), "lucina".into()),
        ("lucina.system".into(), "true".into()),
        ("lucina.browser".into(), "true".into()),
    ]);
    if act {
        labels.insert("act".into(), "true".into());
    }
    if let Some(id) = reach.filter(|s| !s.is_empty()) {
        labels.insert("reach".into(), id.to_string());
    }
    labels
}

/// Whether `cwd` is a main git checkout (`.git` is a directory). Linked
/// worktrees have a `.git` file and already isolate writes.
pub fn is_main_checkout(cwd: &Path) -> bool {
    cwd.join(".git").is_dir()
}

/// Body for `POST /workspaces` when a service cannot edit a main checkout.
pub fn worktree_request(path: &str, title: &str, provider: &str) -> Value {
    json!({
        "isolation": "worktree",
        "path": path,
        "title": title,
        "provider": provider,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_strings_never_booleans() {
        let launch = AgentLaunch {
            provider: "opencode".into(),
            model: Some("opencode/deepseek-v4.1-flash-free".into()),
            cwd: "/tmp/work".into(),
            prompt: "audit".into(),
            title: "Audit".into(),
            labels: lucina_labels(Some("rt-abc"), true),
            mode_id: Some("build".into()),
            thinking_option_id: None,
            workspace_id: None,
            queue: true,
            browser: true,
        };
        let v = launch.to_value();
        assert_eq!(v["labels"]["from"], "lucina");
        assert_eq!(v["labels"]["act"], "true");
        assert_eq!(v["labels"]["lucina.system"], "true");
        assert!(v["labels"]["act"].is_string());
        assert!(v["labels"]
            .as_object()
            .unwrap()
            .values()
            .all(|x| x.is_string()));
        assert_eq!(v["queue"], true);
        assert_eq!(v["browser"], true);
        assert_eq!(v["modeId"], "build");
        // A boolean label is exactly the 422 agentd returns.
        let bad = json!({"provider":"mock","cwd":"/tmp","labels":{"act": true}});
        assert!(bad["labels"]["act"].is_boolean());
    }
}
