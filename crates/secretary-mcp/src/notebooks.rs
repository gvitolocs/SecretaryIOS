//! `notebook_*`: Lucina Notebooks, the owner's NotebookLM-style workspace (secretary-server
//! `/v1/notebooks/*` → Lucina's `/api/secretary/notebooks/*`; the contract is
//! `docs/design/notebooks-api.md`).
//!
//! A notebook groups sources (PDFs, videos, web pages, audio, text, files), notes (the
//! owner's Keep notes, linked) and chats that answer only from those sources and cite
//! them as `[source:<source id>-<n>]`. All eight tools are scope `notebooks`, which only
//! the owner grants (consent page or `secretary-mcp token|oauth add-scope`): the sources
//! are his documents. The MCP names its client in `X-Secretary-Caller` (`mcp:claude`),
//! which Lucina keeps in her log. Nothing here deletes anything.
//!
//! Ids are checked here (`nb`, `s`, `c`, `p` + hex digits), so a citation id such as
//! `s0a9be3c112-14` passed as a source id gets a precise error instead of a 404.

use reqwest::Method;
use rmcp::model::JsonObject;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::backend::{seg, CHAT_TIMEOUT};
use crate::computer::caller_headers;
use crate::format;
use crate::tools::{read_message, ToolError, ToolResult, Tools};

/// Characters of a pasted text source (Lucina's own limit applies too).
const MAX_TEXT: usize = 1_000_000;
const MAX_QUESTION: usize = 12_000;
const MAX_BRIEFING: usize = 4_000;

/// Which notebooks `notebook_list` shows.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Archived {
    Exclude,
    Include,
    Only,
}

impl Archived {
    fn as_str(self) -> &'static str {
        match self {
            Archived::Exclude => "exclude",
            Archived::Include => "include",
            Archived::Only => "only",
        }
    }
}

/// The model that answers.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Model {
    /// DeepSeek with Lucina's own key (default).
    Deepseek,
    /// The local Qwen 3.8 27B on nezopt: slower, never leaves the machine.
    Qwen,
}

impl Model {
    fn as_str(self) -> &'static str {
        match self {
            Model::Deepseek => "deepseek",
            Model::Qwen => "qwen",
        }
    }
}

/// Arguments of `notebook_list`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListArgs {
    /// Archived notebooks: exclude (default), include or only.
    #[serde(default)]
    pub archived: Option<Archived>,
}

/// Arguments of `notebook_get`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetArgs {
    /// The notebook id (`nb` + hex digits) that notebook_list or notebook_create returned.
    pub notebook_id: String,
}

/// Arguments of `notebook_create`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateArgs {
    /// The notebook's name, up to 200 characters, e.g. "CNS".
    pub name: String,
    /// What it is for, up to 2000 characters.
    #[serde(default)]
    pub description: Option<String>,
}

/// Arguments of `notebook_add_source`: exactly one of `url`, `text`, `sandbox_path`, `note_slug`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddSourceArgs {
    /// The notebook id (`nb` + hex digits).
    pub notebook_id: String,
    /// A web page, YouTube video, PDF or audio file by its http(s) address.
    #[serde(default)]
    pub url: Option<String>,
    /// Text to add as a source (up to 1,000,000 characters), with `title`.
    #[serde(default)]
    pub text: Option<String>,
    /// The title of a `text` source (default: its first line).
    #[serde(default)]
    pub title: Option<String>,
    /// A file on Lucina's own Linux desktop sandbox, e.g. /home/cua/Downloads/paper.pdf (see computer_bash).
    #[serde(default)]
    pub sandbox_path: Option<String>,
    /// A Keep note by its slug (note_get shows it): linked, not copied.
    #[serde(default)]
    pub note_slug: Option<String>,
    /// Transformation ids to run on the new source besides the defaults (notebook_transform lists them).
    #[serde(default)]
    pub transformations: Option<Vec<String>>,
}

/// Arguments of `notebook_ask`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AskArgs {
    /// The notebook id (`nb` + hex digits).
    pub notebook_id: String,
    /// The question, up to 12000 characters. It is answered only from the notebook's sources.
    pub question: String,
    /// Continue this chat (`c` + hex digits, from an earlier notebook_ask or notebook_get). Without it a new chat starts.
    #[serde(default)]
    pub chat_id: Option<String>,
    /// deepseek (default) or qwen (local, slower).
    #[serde(default)]
    pub model: Option<Model>,
}

/// Arguments of `notebook_search`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchArgs {
    /// Words or a question to look for in the sources and linked notes (up to 500 characters).
    pub query: String,
    /// Only this notebook (`nb` + hex digits). Without it every notebook is searched.
    #[serde(default)]
    pub notebook_id: Option<String>,
    /// How many hits, 1-50 (default: Lucina's).
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Arguments of `notebook_transform`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TransformArgs {
    /// The source id (`s` + hex digits, from notebook_get; not a citation id with a -<n> suffix).
    pub source_id: String,
    /// The transformation to run (`t-` + a name, e.g. t-dense-summary). Without it nothing is started: the available transformations and this source's insights are listed.
    #[serde(default)]
    pub transformation_id: Option<String>,
}

/// Arguments of `notebook_podcast`: `notebook_id` starts one, `podcast_id` reads one.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PodcastArgs {
    /// Start a podcast from this notebook's sources (`nb` + hex digits).
    #[serde(default)]
    pub notebook_id: Option<String>,
    /// Get the status of this podcast instead (`p` + hex digits, from the start answer or notebook_get).
    #[serde(default)]
    pub podcast_id: Option<String>,
    /// What the episode should focus on, up to 4000 characters.
    #[serde(default)]
    pub briefing: Option<String>,
    /// Episode profile (default: Lucina's two-hosts).
    #[serde(default)]
    pub episode_profile: Option<String>,
    /// Speaker profile (default: Lucina's).
    #[serde(default)]
    pub speaker_profile: Option<String>,
    /// Target length in minutes, 2-60.
    #[serde(default)]
    pub minutes: Option<u32>,
}

fn bad(msg: impl Into<String>) -> ToolError {
    ToolError(read_message(msg.into()))
}

fn parse<T: serde::de::DeserializeOwned>(args: &JsonObject) -> Result<T, ToolError> {
    serde_json::from_value(Value::Object(args.clone()))
        .map_err(|e| bad(format!("Invalid arguments: {e}")))
}

/// `<prefix>` + 6-32 lowercase hex digits.
fn hex_id(field: &str, s: &str, prefix: &str, example: &str, from: &str) -> Result<(), ToolError> {
    let ok = s.strip_prefix(prefix).is_some_and(|h| {
        (6..=32).contains(&h.len())
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    if ok {
        Ok(())
    } else {
        Err(ToolError::diag(
            "INVALID_ARG_VALUE",
            format!(
                "`{field}` is `{prefix}` + hex digits, e.g. {example}, as {from} returned it"
            ),
        )
        .with_context(format!("arguments.{field}"))
        .with_expected(format!("`{prefix}` followed by 6-32 lowercase hexadecimal digits"))
        .with_hint(format!(
            "Call {from} and pass the id it lists; a citation marker like [source:<source id>-<n>] is not an id."
        )))
    }
}

fn notebook_id(s: &str) -> Result<(), ToolError> {
    hex_id("notebook_id", s, "nb", "nb4f1c09a2e7", "notebook_list")
}

/// `t-` + lowercase letters, digits and '-'.
fn transformation_id(s: &str) -> Result<(), ToolError> {
    let ok = s.strip_prefix("t-").is_some_and(|n| {
        (1..=64).contains(&n.len())
            && n.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    });
    if ok {
        Ok(())
    } else {
        Err(ToolError::diag(
            "INVALID_ARG_VALUE",
            "`transformation_id` is `t-` + a name, e.g. t-dense-summary (call notebook_transform without it to list them)",
        )
        .with_context("arguments.transformation_id")
        .with_expected("`t-` followed by 1-64 lowercase letters, digits or '-'")
        .with_hint(
            "Call notebook_transform without `transformation_id` to list the saved ones, then pass the `t-…` id.",
        ))
    }
}

/// A slug (`[a-z0-9-]`, at most 64).
fn slug_ok(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A non-empty text of at most `max` characters, without control characters other than newlines and tabs.
fn text(field: &str, s: &str, max: usize) -> Result<String, ToolError> {
    let t = s.trim();
    if t.is_empty() {
        return Err(ToolError::diag(
            "MISSING_REQUIRED_ARG",
            format!("`{field}` must not be empty"),
        )
        .with_context(format!("arguments.{field}"))
        .with_expected(format!("text of 1-{max} characters"))
        .with_hint(format!(
            "Send `{field}` with what the call needs; an empty value is refused."
        )));
    }
    if t.chars().count() > max {
        return Err(ToolError::diag(
            "INVALID_ARG_VALUE",
            format!("`{field}` is longer than {max} characters"),
        )
        .with_context(format!("arguments.{field}"))
        .with_expected(format!("at most {max} characters"))
        .with_hint(format!(
            "Shorten `{field}` to {max} characters, or split the work into several calls."
        )));
    }
    if t.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
    {
        return Err(ToolError::diag(
            "INVALID_ARG_VALUE",
            format!("`{field}` contains control characters"),
        )
        .with_context(format!("arguments.{field}"))
        .with_expected("printable text (newlines and tabs are fine)")
        .with_hint("Take the control characters out of the value and send it again."));
    }
    Ok(t.to_owned())
}

/// The first `max` characters of a question, cut at a word, as the new chat's title.
fn chat_title(q: &str) -> String {
    let one_line = q.split_whitespace().collect::<Vec<_>>().join(" ");
    let t: String = one_line.chars().take(60).collect();
    if t.len() < one_line.len() {
        format!("{}…", t.trim_end())
    } else {
        t
    }
}

/// A refusal the model can act on.
fn refusal(e: crate::backend::BackendError) -> ToolError {
    match (e.status, e.code.as_str()) {
        (404, "not_found") => ToolError::diag("NOT_FOUND", format!("Not found: {}", e.message))
            .with_context("Lucina Notebooks (/v1/notebooks)")
            .with_expected("an id notebook_list, notebook_get or notebook_add_source returned")
            .with_hint(
                "Call notebook_list again and pass one of the ids it lists; a stale id is not retried.",
            ),
        (_, "unavailable") => ToolError::diag(
            "NOTEBOOKS_UNAVAILABLE",
            "Lucina's notebooks are not available right now (the model or the embedder is busy or off). Try again later.",
        )
        .with_context("Lucina Notebooks (/v1/notebooks)")
        .with_expected("the model or the embedder to answer")
        .with_hint(
            "Nothing was read or written: wait, or ask the question in chat with ask_lucina instead.",
        ),
        (_, "conflict") => ToolError::diag("CONFLICT", format!("Conflict: {}", e.message))
            .with_context("Lucina Notebooks (/v1/notebooks)")
            .with_expected("the notebook to be in the state this call needs")
            .with_hint(
                "Read it again with notebook_get; a source is still being read right after notebook_add_source.",
            ),
        (_, "bad_request") => ToolError::diag(
            "NOTEBOOK_BAD_REQUEST",
            format!("Lucina's notebooks refused the request: {}", e.message),
        )
        .with_context("Lucina Notebooks (/v1/notebooks)")
        .with_expected("what a notebook call carries, as the tool's schema says")
        .with_hint(
            "Lucina read the arguments and refused them: fix what her message names instead of sending it again.",
        ),
        _ => e.into(),
    }
}

impl Tools<'_> {
    async fn nb(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Value, ToolError> {
        self.app
            .backend
            .send_device_query(
                method,
                &format!("/v1/notebooks{path}"),
                query,
                body,
                caller_headers(&self.caller.name),
            )
            .await
            .map_err(refusal)
    }

    /// `notebook_list`, `notebook_get`, `notebook_create`, `notebook_add_source`, `notebook_search`,
    /// `notebook_transform`, `notebook_podcast`. (`notebook_ask` is [`Self::notebook_ask`].)
    pub async fn notebooks(&self, name: &str, args: &JsonObject) -> ToolResult {
        let tz = self.app.cfg.timezone;
        match name {
            "notebook_list" => {
                let a: ListArgs = parse(args)?;
                let q: Vec<(&str, String)> = a
                    .archived
                    .map(|x| ("archived", x.as_str().to_owned()))
                    .into_iter()
                    .collect();
                Ok(format::notebooks(
                    &self.nb(Method::GET, "", &q, None).await?,
                ))
            }
            "notebook_get" => {
                let a: GetArgs = parse(args)?;
                notebook_id(&a.notebook_id)?;
                Ok(format::notebook(
                    &self
                        .nb(Method::GET, &format!("/{}", seg(&a.notebook_id)), &[], None)
                        .await?,
                    tz,
                ))
            }
            "notebook_create" => {
                let a: CreateArgs = parse(args)?;
                let mut body = json!({"name": text("name", &a.name, 200)?});
                if let Some(d) = a
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                {
                    body["description"] = json!(text("description", d, 2000)?);
                }
                let v = self.nb(Method::POST, "", &[], Some(&body)).await?;
                Ok(format!(
                    "Created notebook {} ({}). Add sources with notebook_add_source.",
                    v["id"].as_str().unwrap_or("?"),
                    v["name"].as_str().unwrap_or("?")
                ))
            }
            "notebook_add_source" => self.add_source(parse(args)?).await,
            "notebook_search" => {
                let a: SearchArgs = parse(args)?;
                let q = text("query", &a.query, 500)?;
                let mut query = vec![("q", q.clone())];
                if let Some(n) = a.limit {
                    if !(1..=50).contains(&n) {
                        return Err(ToolError::diag("INVALID_ARG_VALUE", "`limit` must be 1-50")
                            .with_context("arguments.limit")
                            .with_expected("how many passages to list, 1-50")
                            .with_hint(
                                "Send no limit for the default, or narrow `query` instead.",
                            ));
                    }
                    query.push(("limit", n.to_string()));
                }
                let path = match a.notebook_id.as_deref() {
                    Some(nb) => {
                        notebook_id(nb)?;
                        format!("/{}/search", seg(nb))
                    }
                    None => "/search".to_owned(),
                };
                Ok(format::notebook_hits(
                    &self.nb(Method::GET, &path, &query, None).await?,
                    &q,
                ))
            }
            "notebook_transform" => self.transform(parse(args)?).await,
            "notebook_podcast" => self.podcast(parse(args)?).await,
            _ => Err(crate::tools::unknown_tool(name)),
        }
    }

    async fn add_source(&self, a: AddSourceArgs) -> ToolResult {
        notebook_id(&a.notebook_id)?;
        let given = [
            a.url.is_some(),
            a.text.is_some(),
            a.sandbox_path.is_some(),
            a.note_slug.is_some(),
        ];
        if given.iter().filter(|g| **g).count() != 1 {
            return Err(ToolError::diag(
                "INVALID_ARGUMENTS",
                "Give exactly one of `url`, `text`, `sandbox_path` or `note_slug`",
            )
            .with_context(
                "arguments.url, arguments.text, arguments.sandbox_path, arguments.note_slug",
            )
            .with_expected("one of the four fields, and no other")
            .with_hint(
                "A source has one origin: send the link, the text, the path on Lucina's desktop or the note's slug.",
            ));
        }
        if a.title.is_some() && a.text.is_none() {
            return Err(
                ToolError::diag("INVALID_ARGUMENTS", "`title` goes with `text`")
                    .with_context("arguments.title")
                    .with_expected("`text` alongside it")
                    .with_hint(
                        "A title names a pasted text; a link, a path or a note carries its own.",
                    ),
            );
        }
        let mut body = if let Some(u) = &a.url {
            let u = u.trim();
            if !(u.starts_with("http://") || u.starts_with("https://"))
                || u.len() > 2048
                || u.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(ToolError::diag(
                    "INVALID_ARG_VALUE",
                    "`url` must be an http(s) address without spaces, up to 2048 characters",
                )
                .with_context("arguments.url")
                .with_expected("an http:// or https:// address of at most 2048 characters")
                .with_hint(
                    "Send the page's own address; anything else (ftp, javascript, a space) is not a source.",
                ));
            }
            json!({"kind": "url", "url": u})
        } else if let Some(t) = &a.text {
            let mut b = json!({"kind": "text", "text": text("text", t, MAX_TEXT)?});
            if let Some(title) = a.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                b["title"] = json!(text("title", title, 200)?);
            }
            b
        } else if let Some(p) = &a.sandbox_path {
            let p = p.trim();
            if !p.starts_with('/')
                || p.len() > 1024
                || p.split('/').any(|s| s == "..")
                || p.chars().any(char::is_control)
            {
                return Err(ToolError::diag(
                    "INVALID_ARG_VALUE",
                    "`sandbox_path` is an absolute path on Lucina's desktop sandbox, without `..`",
                )
                .with_context("arguments.sandbox_path")
                .with_expected("an absolute path inside the sandbox, e.g. /home/cua/report.pdf")
                .with_hint(
                    "Lucina reads the file from her own sandbox; a path outside it, or one that climbs out with `..`, is refused.",
                ));
            }
            json!({"kind": "sandbox", "path": p})
        } else {
            let slug = a.note_slug.as_deref().unwrap_or("").trim();
            if !slug_ok(slug) {
                return Err(ToolError::diag(
                    "INVALID_ARG_VALUE",
                    "`note_slug` is a note's slug (lowercase letters, digits and '-'), as notes_search returned it",
                )
                .with_context("arguments.note_slug")
                .with_expected("a note's slug: lowercase letters, digits and '-', at most 64")
                .with_hint(
                    "Call notes_search to find the note and pass the `slug` it lists; note_save returns it too.",
                ));
            }
            json!({"kind": "note", "slug": slug})
        };
        if let Some(ts) = &a.transformations {
            if ts.len() > 10 {
                return Err(ToolError::diag(
                    "INVALID_ARG_VALUE",
                    "`transformations` takes at most 10 ids",
                )
                .with_context("arguments.transformations")
                .with_expected("at most 10 `t-…` transformation ids")
                .with_hint(
                    "Keep the transformations that matter; the rest can be run on the source afterwards.",
                ));
            }
            ts.iter().try_for_each(|t| transformation_id(t))?;
            body["transformations"] = json!(ts);
        }
        let v = self
            .nb(
                Method::POST,
                &format!("/{}/sources", seg(&a.notebook_id)),
                &[],
                Some(&body),
            )
            .await?;
        Ok(format::notebook_source_added(&v))
    }

    /// `notebook_ask`: a chat is made when none is given, the question posted, and the
    /// answer returned with its numbered citations. Takes up to two minutes.
    pub async fn notebook_ask(&self, args: &JsonObject) -> ToolResult {
        let a: AskArgs = parse(args)?;
        notebook_id(&a.notebook_id)?;
        let question = text("question", &a.question, MAX_QUESTION)?;
        if let Some(c) = &a.chat_id {
            hex_id(
                "chat_id",
                c,
                "c",
                "c4f1c09a2e",
                "notebook_ask or notebook_get",
            )?;
        }
        let chat = match &a.chat_id {
            Some(c) => c.clone(),
            None => {
                let body = json!({"title": chat_title(&question)});
                let v = self
                    .nb(
                        Method::POST,
                        &format!("/{}/chats", seg(&a.notebook_id)),
                        &[],
                        Some(&body),
                    )
                    .await?;
                v["id"].as_str().map(str::to_owned).ok_or_else(|| {
                    ToolError::diag(
                        "BAD_RESPONSE",
                        "Lucina's notebooks made a chat but sent no id; nothing was asked.",
                    )
                    .with_context("POST /v1/notebooks/{notebook_id}/chats")
                    .with_expected("a chat id (`c…`) in the answer")
                    .with_hint(
                        "The chat exists but its id did not arrive: call notebook_get to find it instead of asking again.",
                    )
                })?
            }
        };
        let mut body = json!({"text": question});
        if let Some(m) = a.model {
            body["model"] = json!(m.as_str());
        }
        let v = self
            .app
            .backend
            .send_device(Method::POST, &format!("/v1/notebooks/chats/{}/messages", seg(&chat)), Some(&body), CHAT_TIMEOUT, caller_headers(&self.caller.name))
            .await
            .map_err(|e| match e.code.as_str() {
                "backend_timeout" => ToolError::diag(
                    "NOTEBOOK_TIMEOUT",
                    format!(
                        "The answer did not arrive in time. Chat {chat} may still receive it; ask again with chat_id={chat}, or try model=deepseek."
                    ),
                )
                .with_context(format!("POST /v1/notebooks/chats/{chat}/messages"))
                .with_expected("the model to answer inside the call's deadline")
                .with_hint(
                    "The question may still be answered: read the chat with notebook_get before asking again.",
                ),
                _ => refusal(e),
            })?;
        Ok(format::notebook_answer(&chat, &v["reply"]))
    }

    async fn transform(&self, a: TransformArgs) -> ToolResult {
        hex_id(
            "source_id",
            &a.source_id,
            "s",
            "s0a9be3c112",
            "notebook_get",
        )?;
        let src = seg(&a.source_id);
        match a.transformation_id.as_deref() {
            Some(t) => {
                transformation_id(t)?;
                let v = self
                    .nb(
                        Method::POST,
                        &format!("/sources/{src}/insights"),
                        &[],
                        Some(&json!({"transformation_id": t})),
                    )
                    .await?;
                Ok(format::notebook_insight(&v))
            }
            None => {
                let ts = self.nb(Method::GET, "/transformations", &[], None).await?;
                let ins = self
                    .nb(Method::GET, &format!("/sources/{src}/insights"), &[], None)
                    .await?;
                Ok(format!(
                    "{}\n\nInsights on {}:\n{}",
                    format::notebook_transformations(&ts),
                    a.source_id,
                    format::notebook_insights(&ins)
                ))
            }
        }
    }

    async fn podcast(&self, a: PodcastArgs) -> ToolResult {
        match (&a.notebook_id, &a.podcast_id) {
            (None, Some(p)) => {
                hex_id(
                    "podcast_id",
                    p,
                    "p",
                    "p4f1c09a2e7",
                    "notebook_get or the start answer",
                )?;
                Ok(format::notebook_podcast(
                    &self
                        .nb(Method::GET, &format!("/podcasts/{}", seg(p)), &[], None)
                        .await?,
                ))
            }
            (Some(nb), None) => {
                notebook_id(nb)?;
                let mut body = json!({});
                if let Some(b) = a
                    .briefing
                    .as_deref()
                    .map(str::trim)
                    .filter(|b| !b.is_empty())
                {
                    body["briefing"] = json!(text("briefing", b, MAX_BRIEFING)?);
                }
                for (field, v) in [
                    ("episode_profile", &a.episode_profile),
                    ("speaker_profile", &a.speaker_profile),
                ] {
                    if let Some(p) = v.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                        if p.len() > 64
                            || !p
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                        {
                            return Err(ToolError::diag(
                                "INVALID_ARG_VALUE",
                                format!("`{field}` is a profile name (letters, digits, '-' and '_')"),
                            )
                            .with_context(format!("arguments.{field}"))
                            .with_expected("a name of at most 64 letters, digits, '-' or '_'")
                            .with_hint(
                                "Send the profile's name, not a path or a sentence; Lucina matches it against the saved profiles.",
                            ));
                        }
                        body[field] = json!(p);
                    }
                }
                if let Some(m) = a.minutes {
                    if !(2..=60).contains(&m) {
                        return Err(ToolError::diag("INVALID_ARG_VALUE", "`minutes` must be 2-60")
                            .with_context("arguments.minutes")
                            .with_expected("the episode's length in whole minutes, 2-60")
                            .with_hint("Send no minutes for the default length of an episode."));
                    }
                    body["minutes"] = json!(m);
                }
                let v = self
                    .nb(
                        Method::POST,
                        &format!("/{}/podcasts", seg(nb)),
                        &[],
                        Some(&body),
                    )
                    .await?;
                Ok(format!(
                    "Started. {}\nIt takes a few minutes (outline, script, voices, mix).",
                    format::notebook_podcast(&v)
                ))
            }
            _ => Err(ToolError::diag(
                "INVALID_ARGUMENTS",
                "Give `notebook_id` to start a podcast, or `podcast_id` to read one's status (not both)",
            )
            .with_context("arguments.notebook_id, arguments.podcast_id")
            .with_expected("`notebook_id` alone, or `podcast_id` alone")
            .with_hint(
                "One call either starts an episode or reads one: notebook_podcast answers with the `p…` id to follow.",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_checked() {
        assert!(notebook_id("nb4f1c09a2e7").is_ok());
        for bad in [
            "",
            "4f1c09a2e7",
            "nb",
            "nbZZZZZZZZ",
            "nb4F1C09A2E7",
            "s0a9be3c112",
            "nb4f1c09a2e7/x",
            "nb4f1c09a2e7-14",
        ] {
            assert!(notebook_id(bad).is_err(), "{bad}");
        }
        assert!(hex_id("source_id", "s0a9be3c112", "s", "s0a9be3c112", "x").is_ok());
        let e = hex_id(
            "source_id",
            "s0a9be3c112-14",
            "s",
            "s0a9be3c112",
            "notebook_get",
        )
        .unwrap_err();
        assert!(
            e.0.message.contains("source_id") && e.0.message.contains("notebook_get"),
            "{}",
            e.0
        );
        assert!(transformation_id("t-dense-summary").is_ok());
        for bad in ["dense-summary", "t-", "t-Dense", "t-a b", "t-../x"] {
            assert!(transformation_id(bad).is_err(), "{bad}");
        }
        assert!(slug_ok("rm-class-2-summary") && !slug_ok("Rm") && !slug_ok("") && !slug_ok("a/b"));
    }

    #[test]
    fn chat_titles_are_short() {
        assert_eq!(chat_title("What is\na ring?"), "What is a ring?");
        let long = "word ".repeat(40);
        let t = chat_title(&long);
        assert!(t.chars().count() <= 61 && t.ends_with('…'), "{t}");
    }

    #[test]
    fn texts_are_checked() {
        assert_eq!(text("q", "  hi \n", 10).unwrap(), "hi");
        assert!(text("q", "   ", 10).is_err());
        assert!(text("q", &"x".repeat(11), 10).is_err());
        assert!(text("q", "a\u{0}b", 10).is_err());
        assert!(text("q", "line\nnext\tcol", 20).is_ok());
    }
}
