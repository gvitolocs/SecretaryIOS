//! Shared local draft review. This tool has no mailbox capability.
use crate::{schema_for, CallOutcome, Ctx, SideEffect, Tool, ToolError, ToolResult};
use serde_json::Value;

pub use lucina_readability::DRAFT_GUIDE;

pub struct ReadabilityTool;

#[async_trait::async_trait]
impl Tool for ReadabilityTool {
    fn name(&self) -> &'static str {
        "readability"
    }
    fn description(&self) -> &'static str {
        lucina_readability::DESCRIPTION
    }
    fn parameters(&self) -> Value {
        schema_for::<lucina_readability::Args>()
    }
    fn side_effect(&self) -> SideEffect {
        SideEffect::None
    }
    fn outcome(&self, _: &Value, _: &Value) -> CallOutcome {
        CallOutcome::Nothing
    }
    fn summarize(&self, _: &Value) -> String {
        // The default summary includes the draft and sample in the chat timeline.
        "Review draft readability".into()
    }
    async fn call(&self, args: Value, _ctx: &Ctx) -> ToolResult {
        lucina_readability::review(super::args(args)?).map_err(ToolError::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timeline_omits_draft_and_sample() {
        let input = serde_json::json!({"text":"Private message", "sample":"Personal example"});
        assert_eq!(
            ReadabilityTool.summarize(&input),
            "Review draft readability"
        );
    }
}
