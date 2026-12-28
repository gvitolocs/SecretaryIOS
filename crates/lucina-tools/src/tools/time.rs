//! `time`: the current date and time in a time zone.

use chrono_tz::Tz;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};

#[derive(Deserialize, JsonSchema)]
struct Args {
    /// IANA time zone, e.g. "Europe/Copenhagen". Default: the owner's.
    timezone: Option<String>,
}

pub struct TimeTool;

#[async_trait::async_trait]
impl Tool for TimeTool {
    fn name(&self) -> &'static str {
        "time"
    }
    fn description(&self) -> &'static str {
        "Current date, time and weekday in a time zone (default: the owner's)."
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
        let a: Args = super::args_for("time", args)?;
        let tz: Tz = match a
            .timezone
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(name) => name.parse().map_err(|_| {
                ToolError::diag(
                    "INVALID_ARG_VALUE",
                    format!("unknown time zone {name:?}"),
                )
                .with_context(json!({"tool": "time", "argument": "timezone"}))
                .with_received(json!({"timezone": name}))
                .with_expected("an IANA zone name, e.g. \"Europe/Copenhagen\", \"Europe/Rome\", \"America/New_York\", \"UTC\"")
                .with_hint("Use the owner's zone (leave `timezone` out), or pass an IANA name like \"Europe/Copenhagen\".")
            })?,
            None => ctx.env.time_zone,
        };
        let local = ctx.now.with_timezone(&tz);
        Ok(json!({
            "timezone": tz.name(),
            "local": local.format("%Y-%m-%d %H:%M:%S").to_string(),
            "weekday": local.format("%A").to_string(),
            "utcOffset": local.format("%:z").to_string(),
            "iso": local.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn ctx() -> Ctx {
        let env = crate::ToolEnv::new(std::env::temp_dir(), chrono_tz::Europe::Copenhagen);
        Ctx::new(Arc::new(env), "web", "s1")
    }

    #[tokio::test]
    async fn a_zone_that_does_not_exist_is_the_argument_and_says_what_fits() {
        let c = ctx();
        let e = TimeTool
            .call(json!({"timezone": "Mars/Olympus_Mons"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_VALUE", "{e}");
        assert!(e.0.contains("unknown time zone"), "{e}");
        assert!(
            e.0.contains("expected: an IANA zone name"),
            "the expected line gives the shape: {e}"
        );
        assert!(e.0.contains("hint: Use the owner's zone"), "{e}");
        assert_eq!(e.to_json()["received"]["timezone"], "Mars/Olympus_Mons");
        assert_eq!(e.to_json()["context"]["argument"], "timezone");

        // The owner's own zone still works with no argument at all.
        let ok = TimeTool.call(json!({}), &c).await.unwrap();
        assert_eq!(ok["timezone"], "Europe/Copenhagen");
    }
}
