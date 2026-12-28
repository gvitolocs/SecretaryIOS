//! `places`: OpenStreetMap Nominatim search, with a polite User-Agent and
//! at most one request per second (Nominatim usage policy).

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};

#[derive(Deserialize, JsonSchema)]
struct Args {
    /// What to find: an address, a place or a kind of place ("pharmacy", "Tivoli").
    query: String,
    /// Optional area to search in ("Copenhagen", "Nørrebro, København").
    near: Option<String>,
    /// Results, 1-10 (default 5).
    #[schemars(range(min = 1, max = 10))]
    limit: Option<u8>,
}

pub struct PlacesTool;

/// A failure talking to Nominatim: the code says whether the service, the
/// request or the host is at fault.
fn nominatim_err(code: &'static str, msg: String, hint: &str) -> ToolError {
    ToolError::diag(code, msg)
        .with_context(json!({"tool": "places", "service": "nominatim"}))
        .with_hint(hint)
}

#[async_trait::async_trait]
impl Tool for PlacesTool {
    fn name(&self) -> &'static str {
        "places"
    }
    fn description(&self) -> &'static str {
        "Find places and addresses with OpenStreetMap (Nominatim): name, address, coordinates and type."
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
    async fn call(&self, args: Value, ctx: &Ctx) -> ToolResult {
        let a: Args = super::args_for("places", args)?;
        let q = match a.near.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(near) => format!("{}, {near}", a.query.trim()),
            None => a.query.trim().to_owned(),
        };
        if q.is_empty() {
            return Err(ToolError::diag(
                "MISSING_REQUIRED_ARG",
                "`query` is empty, so there is nothing to search for",
            )
            .with_context(json!({"tool": "places"}))
            .with_expected("a place, address or kind of place, e.g. \"Tivoli\", \"pharmacy\", \"Roma, Italia\"")
            .with_hint("Call places again with `query` set; add `near` to limit the search to an area."));
        }
        let limit = a.limit.unwrap_or(5).clamp(1, 10).to_string();
        let mut query: Vec<(&str, String)> = vec![
            ("q", q.clone()),
            ("format", "jsonv2".into()),
            ("limit", limit),
            ("accept-language", "it,en".into()),
        ];
        if let Some(email) = &ctx.env.nominatim_email {
            query.push(("email", email.clone()));
        }
        ctx.env.nominatim_gate.wait().await;
        let url = format!(
            "{}/search",
            ctx.env.endpoints.nominatim.trim_end_matches('/')
        );
        let resp = ctx
            .env
            .http
            .get(url)
            .header(reqwest::header::USER_AGENT, &ctx.env.user_agent)
            .query(&query)
            .send()
            .await
            .map_err(|e| {
                nominatim_err(
                    "UPSTREAM_UNAVAILABLE",
                    format!("nominatim unreachable: {}", e.without_url()),
                    "OpenStreetMap is not reachable from this host: tell the owner, and answer from what you already know instead of retrying.",
                )
            })?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            return Err(nominatim_err(
                super::http_status_code(status),
                format!("nominatim HTTP {status}"),
                if status == 429 {
                    "Nominatim rate-limits more than one request per second: wait and reuse the results you already have."
                } else {
                    "OpenStreetMap refused the search: report it as unavailable rather than retrying the same query."
                },
            ));
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|e| {
                nominatim_err(
                    "UPSTREAM_ERROR",
                    format!("nominatim response: {e}"),
                    "OpenStreetMap returned something that is not JSON: treat the search as failed for now.",
                )
            })?;
        let results: Vec<Value> = v
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                json!({
                    "name": r["name"],
                    "address": r["display_name"],
                    "latitude": r["lat"].as_str().and_then(|s| s.parse::<f64>().ok()),
                    "longitude": r["lon"].as_str().and_then(|s| s.parse::<f64>().ok()),
                    "category": r["category"],
                    "type": r["type"],
                })
            })
            .collect();
        Ok(
            json!({"query": q, "results": results, "source": "OpenStreetMap Nominatim (© OpenStreetMap contributors)"}),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::ToolEnv;

    #[tokio::test]
    async fn an_empty_query_names_the_missing_argument_and_the_repair() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(
            Arc::new(ToolEnv::new(dir.path(), chrono_tz::Europe::Rome)),
            "web",
            "s1",
        );
        let e = PlacesTool
            .call(json!({"query": "   "}), &ctx)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "MISSING_REQUIRED_ARG");
        let j = e.to_json();
        assert_eq!(j["context"]["tool"], "places");
        assert!(
            j["expected"]
                .as_str()
                .unwrap_or_default()
                .contains("pharmacy"),
            "{j}"
        );
        assert!(
            j["hint"]
                .as_str()
                .unwrap_or_default()
                .contains("places again"),
            "{j}"
        );
    }
}
