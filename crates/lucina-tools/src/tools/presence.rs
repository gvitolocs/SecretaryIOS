//! `presence`: is the owner online on Discord, what is he doing, and how long
//! has he been on today. Reads the presence watcher's files
//! (`<data>/presence/discord.json{,l}`); never contacts Discord.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolResult};
use lucina_discord::store::{today_events, PresenceReport};

#[derive(Deserialize, JsonSchema)]
struct Args {
    /// Also return today's transitions (status changes, activities started
    /// and stopped), newest last.
    #[serde(default)]
    history: bool,
}

pub struct PresenceTool;

#[async_trait::async_trait]
impl Tool for PresenceTool {
    fn name(&self) -> &'static str {
        "presence"
    }
    fn description(&self) -> &'static str {
        "Giuseppe's Discord presence: online/idle/dnd/offline, on desktop/mobile/web, what he is doing \
         (game, Spotify song and artist, custom status, with start times) and his online minutes today. \
         Use for 'is Giuseppe online', 'what is he doing / listening to', 'how long has he been on Discord today'. \
         Invisible looks exactly like offline; never claim to detect it. fresh=false means the watcher is down \
         and the state is unknown."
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
        let a: Args = super::args_for("presence", args)?;
        let env = &ctx.env;
        let report = PresenceReport::build(
            &env.presence_dir,
            env.time_zone,
            ctx.now,
            env.presence_max_age,
        );
        let mut out = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
        out["timeZone"] = json!(env.time_zone.name());
        if a.history {
            let events = today_events(&env.presence_dir, env.time_zone, ctx.now, 50);
            out["todayHistory"] = serde_json::to_value(events).unwrap_or_default();
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn ctx() -> (tempfile::TempDir, Ctx) {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_path_buf();
        (
            dir,
            Ctx::new(
                Arc::new(crate::ToolEnv::new(data_dir, chrono_tz::Europe::Rome)),
                "web",
                "s1",
            ),
        )
    }

    #[tokio::test]
    async fn a_value_of_the_wrong_type_names_the_field_and_the_shape() {
        let (_d, c) = ctx();
        let e = PresenceTool
            .call(json!({"history": "yes"}), &c)
            .await
            .unwrap_err();
        assert_eq!(e.code(), "INVALID_ARG_TYPE", "{e}");
        assert!(e.0.contains("invalid arguments for `presence`"), "{e}");
        assert!(
            e.0.contains("expected: a boolean"),
            "the type is the thing to fix: {e}"
        );
        assert!(
            e.0.contains("hint: Reissue the call with the value typed the way `expected` says for `presence`"),
            "{e}"
        );
        assert_eq!(e.to_json()["context"]["tool"], "presence");
    }

    #[tokio::test]
    async fn a_host_that_never_saw_the_watcher_answers_rather_than_fails() {
        let (_d, c) = ctx();
        // Nothing was ever watched: the answer says so, because "offline" and
        // "unknown" are different things for the owner.
        let out = PresenceTool
            .call(json!({"history": true}), &c)
            .await
            .unwrap();
        assert_eq!(
            (out["available"].as_bool(), out["fresh"].as_bool()),
            (Some(false), Some(false))
        );
        assert_eq!(out["timeZone"], "Europe/Rome");
    }
}
