//! The language models notebooks use: the model Lucina's own turns run on, and the local Qwen 3.8 27B
//! behind the llama.cpp gateway. Which model that is is the server's (`crates/lucina-server/src/notebooks.rs`
//! hands this crate the model it answers with): with the default provider it is the free chain, so a
//! notebook costs nothing, and the paid DeepSeek only comes back when `LUCINA_MODEL_PROVIDER` names it
//! (TC-C038, finding 1).

use std::sync::Arc;

use async_trait::async_trait;
use lucina_llm::{ChatModel, ChatRequest, Message as LlmMessage};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Model {
    /// The notebook's own route: this machine's gateway, unless `LUCINA_NOTEBOOKS_MODEL` named a route off it.
    /// The wire word stays `deepseek`, which is what the clients already send.
    #[default]
    Deepseek,
    Qwen,
}

impl Model {
    /// The words a request may name.
    ///
    /// `deepseek` is what the apps already installed on a phone send as their default, and the answer to it is
    /// the notebook's own route: the word never selects the paid provider, and never a cloud route — that is
    /// the owner's `LUCINA_MODEL_PROVIDER` and `LUCINA_NOTEBOOKS_MODEL` alone, and this crate holds no client
    /// for the paid provider unless his setting built one (`crates/lucina-server/src/notebooks.rs`, TC-C038
    /// round 6, finding 1). A word that names no route of this server is refused.
    pub fn parse(s: Option<&str>) -> Option<Self> {
        match s.map(str::trim).unwrap_or("") {
            "" | "default" | "deepseek" => Some(Self::Deepseek),
            "qwen" | "local" => Some(Self::Qwen),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub role: Role,
    pub text: String,
}

impl Turn {
    pub fn system(t: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            text: t.into(),
        }
    }
    pub fn user(t: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            text: t.into(),
        }
    }
    pub fn assistant(t: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            text: t.into(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Ask {
    pub model: Model,
    pub turns: Vec<Turn>,
    pub json: bool,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub purpose: &'static str,
}

/// Gets the answer text as it streams.
pub type Delta = Box<dyn FnMut(&str) + Send + 'static>;

#[async_trait]
pub trait Llm: Send + Sync {
    /// The answer text and the model's name. `on_delta` (when given) gets the text as it streams.
    ///
    /// The name is the one the answering route reports for itself, never the word the request carried: an
    /// answer this machine gave is never badged with a paid provider's name (TC-C038, round 6, finding 5).
    async fn complete(&self, ask: Ask, on_delta: Option<Delta>)
        -> anyhow::Result<(String, String)>;
}

/// The deployment's primary model and, when configured, the local Qwen.
pub struct Clients {
    /// Where a notebook's documents go: the local gateway unless `LUCINA_NOTEBOOKS_MODEL` named a route off
    /// this machine (`crates/lucina-server/src/notebooks.rs`, TC-C038 finding 1). `Model::Deepseek` selects
    /// this slot, which is the route the shipped apps' default word means.
    pub primary: Arc<dyn ChatModel>,
    pub qwen: Option<Arc<dyn ChatModel>>,
}

/// Reasoning models may answer `<think>…</think>` first; that never reaches a user.
pub fn strip_think(s: &str) -> String {
    let mut out = s.to_owned();
    while let (Some(a), Some(b)) = (out.find("<think>"), out.find("</think>")) {
        if b < a {
            break;
        }
        out.replace_range(a..b + "</think>".len(), "");
    }
    out.trim().to_owned()
}

#[async_trait]
impl Llm for Clients {
    async fn complete(
        &self,
        ask: Ask,
        on_delta: Option<Delta>,
    ) -> anyhow::Result<(String, String)> {
        let client: &dyn ChatModel = match ask.model {
            Model::Deepseek => &*self.primary,
            Model::Qwen => self
                .qwen
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("the local model is not configured"))?,
        };
        let req = ChatRequest {
            messages: ask
                .turns
                .into_iter()
                .map(|t| match t.role {
                    Role::System => LlmMessage::system(t.text),
                    Role::User => LlmMessage::user(t.text),
                    Role::Assistant => LlmMessage::assistant(t.text),
                })
                .collect(),
            max_tokens: ask.max_tokens,
            temperature: ask.temperature,
            json_object: ask.json,
            purpose: ask.purpose,
            // Answers from sources don't need DeepSeek's thinking tokens.
            thinking: (ask.model == Model::Deepseek).then_some(false),
            ..Default::default()
        };
        let resp = match on_delta {
            Some(mut f) => client.complete_streaming(req, &mut |d| f(d)).await?,
            None => client.complete(req).await?,
        };
        // The name the answering route gives itself, which is what a reply is labelled with: the word the
        // request carried says nothing about who answered it (finding 5).
        Ok((strip_think(resp.message.text()), resp.model))
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::Mutex;

    /// Answers with the queued replies in order; records what it was asked.
    #[derive(Default)]
    pub struct Scripted {
        pub replies: Mutex<Vec<String>>,
        pub asked: Mutex<Vec<Ask>>,
    }

    impl Scripted {
        pub fn new(replies: &[&str]) -> Self {
            Self {
                replies: Mutex::new(replies.iter().rev().map(|s| s.to_string()).collect()),
                asked: Mutex::default(),
            }
        }
    }

    #[async_trait]
    impl Llm for Scripted {
        async fn complete(
            &self,
            ask: Ask,
            on_delta: Option<Delta>,
        ) -> anyhow::Result<(String, String)> {
            // The slot that answers, named as the slot: the word `deepseek` reaching this one is the
            // notebook's own route, and a reply never carries a route that did not answer it (finding 5).
            let model = match ask.model {
                Model::Deepseek => "primary",
                Model::Qwen => "qwen",
            }
            .to_owned();
            self.asked.lock().unwrap().push(ask);
            let r = self.replies.lock().unwrap().pop().unwrap_or_default();
            if let Some(mut f) = on_delta {
                for w in r.split_inclusive(' ') {
                    f(w);
                }
            }
            Ok((r, model))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn think_blocks_are_dropped() {
        assert_eq!(strip_think("<think>hmm</think>\nAnswer"), "Answer");
        assert_eq!(strip_think("No think"), "No think");
        assert_eq!(Model::parse(Some("qwen")), Some(Model::Qwen));
        assert_eq!(Model::parse(None), Some(Model::Deepseek));
        assert_eq!(Model::parse(Some("gpt")), None);
        // The word the apps on a phone send as their default is taken as the default, on every server and not
        // only on one whose provider setting names the paid provider: it is a word for the notebook's own
        // route, never a selector of a paid client (TC-C038, round 6, finding 1).
        assert_eq!(Model::parse(Some("deepseek")), Some(Model::Deepseek));
        assert_eq!(Model::parse(Some(" deepseek ")), Some(Model::Deepseek));
        assert_eq!(Model::parse(Some("deepseek")), Model::parse(None));
    }
}
