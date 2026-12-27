//! Built-in tools.

pub mod about_me;
pub mod au;
pub mod avatar;
pub mod browser;
pub mod calculator;
pub mod calendar;
pub mod callers;
pub mod computer;
pub mod delegate;
pub mod diagnostics;
pub mod drive;
pub mod flaw;
pub mod house;
pub mod juno;
pub mod mail;
pub mod media;
pub mod memos;
pub mod meshy;
pub mod notes;
pub mod notify;
pub mod ops;
pub mod parcels;
pub mod places;
pub mod plugins;
pub mod presence;
pub mod reach;
pub mod readability;
pub mod reminders;
pub mod root_exec;
pub mod secret_keep;
pub mod secret_request;
pub mod secret_tile;
pub mod secrets;
pub mod shopping;
pub mod sources;
pub mod tasks;
pub mod telegram;
pub mod time;
pub mod units;
pub mod weather;
pub mod web;
pub mod whatsapp;

use std::sync::Arc;

use crate::Tool;

/// Every built-in tool, in prompt order.
pub fn builtin() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(time::TimeTool),
        Arc::new(weather::WeatherTool),
        Arc::new(calculator::CalculatorTool),
        Arc::new(units::UnitConvertTool),
        Arc::new(places::PlacesTool),
        Arc::new(au::AuPeopleSearchTool),
        Arc::new(au::AuBuildingTool),
        Arc::new(au::AuCampusMapTool),
        Arc::new(callers::CallerScreenTool),
        Arc::new(notes::NotesTool),
        Arc::new(mail::MailTool),
        Arc::new(readability::ReadabilityTool),
        Arc::new(reminders::RemindersTool),
        Arc::new(calendar::CalendarTool),
        Arc::new(tasks::TasksTool),
        Arc::new(memos::MemosTool),
        Arc::new(diagnostics::DiagnosticsTool),
        Arc::new(media::MediaTool::new()),
        Arc::new(shopping::ShoppingTool),
        Arc::new(presence::PresenceTool),
        Arc::new(avatar::AvatarOutfitTool),
        Arc::new(notify::NotifyTool),
        Arc::new(secrets::SecretsStatusTool),
        Arc::new(secrets::SecretsAuditTool),
        Arc::new(delegate::AskClaudeTool),
        Arc::new(delegate::AskGrokTool),
        Arc::new(delegate::AskChatgptTool),
        Arc::new(delegate::DelegateTool),
        Arc::new(delegate::DelegationJobsTool),
        Arc::new(delegate::DelegationCancelTool),
        Arc::new(plugins::InstagramProfileTool),
        Arc::new(plugins::InstagramStoriesTool),
        Arc::new(plugins::InstagramWatchlistTool),
        Arc::new(plugins::InstagramWatchTool),
        Arc::new(plugins::InstagramUnwatchTool),
        Arc::new(plugins::InstagramNewTool),
        Arc::new(plugins::InstagramSaveLatestTool),
        Arc::new(plugins::PixivSearchTool),
        Arc::new(plugins::PixivRankingTool),
        Arc::new(plugins::SaveToGalleryTool),
        Arc::new(reach::MessageClaudeTool),
        Arc::new(reach::MessageGrokTool),
        Arc::new(reach::MessageMistralTool),
        Arc::new(reach::LucinaAgentsTool),
        Arc::new(reach::ReachThreadsTool),
    ]
}

/// The most likely diagnostic code behind an HTTP status from one of Lucina's
/// own services.
pub(crate) fn http_status_code(status: u16) -> &'static str {
    match status {
        400 => "INVALID_ARG_VALUE",
        401 => "AUTH_REQUIRED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        409 => "PRECONDITION_FAILED",
        429 => "RATE_LIMITED",
        s if s >= 500 => "UPSTREAM_UNAVAILABLE",
        _ => "UPSTREAM_ERROR",
    }
}

/// Parse validated arguments into the tool's typed struct.
pub(crate) fn args<T: serde::de::DeserializeOwned>(
    v: serde_json::Value,
) -> Result<T, crate::ToolError> {
    args_for("", v)
}

/// [`args`] with the tool's name: the diagnostic then carries `context.tool`
/// and a hint naming the exact tool to reissue.
pub(crate) fn args_for<T: serde::de::DeserializeOwned>(
    tool: &str,
    v: serde_json::Value,
) -> Result<T, crate::ToolError> {
    serde_json::from_value(v).map_err(|e| arg_error(tool, &e))
}

/// A serde deserialization failure as an AI-first diagnostic: the exact field,
/// the expected variants/type, and the concrete repair call.
fn arg_error(tool: &str, e: &serde_json::Error) -> crate::ToolError {
    let msg = e.to_string();
    let lower = msg.to_ascii_lowercase();
    // Serde's own words from `needle` on. Its leading "expected" is dropped:
    // the rendered diagnostic line already begins with `expected:`.
    let tail = |needle: &str| {
        msg.find(needle)
            .map(|i| msg[i..].trim_end().replacen("expected ", "", 1))
    };
    let field = msg.split('`').nth(1).map(str::to_owned);
    let what = if tool.is_empty() {
        "the arguments".to_owned()
    } else {
        format!("`{tool}`")
    };
    let (code, expected, hint) = if lower.starts_with("unknown variant") {
        (
            "UNKNOWN_ACTION",
            tail("expected"),
            format!("Reissue the call with a variant listed in `expected` for {what}."),
        )
    } else if lower.starts_with("missing field") {
        (
            "MISSING_REQUIRED_ARG",
            field
                .as_deref()
                .map(|f| format!("field `{f}` must be present")),
            match &field {
                Some(f) => {
                    format!("Reissue the call with `{f}` set; it is a required field of {what}.")
                }
                None => format!("Reissue the call with every required field of {what}."),
            },
        )
    } else if lower.starts_with("unknown field") {
        (
            "INVALID_ARG_VALUE",
            tail("expected"),
            format!(
                "Reissue the call without `{}`; only documented fields of {what} are accepted.",
                field.as_deref().unwrap_or("the unknown field")
            ),
        )
    } else if lower.starts_with("invalid type") {
        (
            "INVALID_ARG_TYPE",
            tail("expected"),
            format!("Reissue the call with the value typed the way `expected` says for {what}."),
        )
    } else if lower.starts_with("invalid value") {
        (
            "INVALID_ARG_VALUE",
            tail("expected"),
            format!("Reissue the call with a value `expected` allows for {what}."),
        )
    } else {
        (
            "INVALID_ARG_VALUE",
            None,
            format!("Reissue the call with arguments matching the schema of {what}."),
        )
    };
    let mut err = crate::ToolError::diag(code, format!("invalid arguments for {what}: {msg}"))
        .with_hint(hint);
    if let Some(e) = expected {
        err = err.with_expected(e);
    }
    if !tool.is_empty() {
        err = err.with_context(serde_json::json!({"tool": tool}));
    }
    err
}
