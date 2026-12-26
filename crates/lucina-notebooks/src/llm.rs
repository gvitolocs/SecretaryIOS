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
    /// The deployment's primary model: the free chain today, the paid DeepSeek when the owner named it.
    /// The wire word stays `deepseek`, which is what the clients already send.
    #[default]
    Deepseek,
    Qwen,
}

impl Model {
    /// The words a request may name, and which of them this server is allowed to mean.
    ///
    /// `paid` is the owner's `LUCINA_MODEL_PROVIDER` putting DeepSeek in front of this Lucina. Without it the
    /// word `deepseek` is refused instead of answered by something else: a notebook's documents go where the
    /// owner's setting says, and a wire word that quietly means the free chain — or, since TC-C038's finding 1,
    /// the local gateway — is a route he never chose.
    pub fn parse(s: Option<&str>, paid: bool) -> Option<Self> {
        match s.map(str::trim).unwrap_or("") {
            "" | "default" => Some(Self::Deepseek),
            "deepseek" if paid => Some(Self::Deepseek),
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
    /// Whether a request may name the paid model, which is the owner's setting and not the request's
    /// (`Model::parse`, TC-C038 finding 1). A deployment that answers with something else refuses the word.
    fn paid_named(&self) -> bool {
        false
    }

    /// The answer text and the model's name. `on_delta` (when given) gets the text as it streams.
    async fn complete(&self, ask: Ask, on_delta: Option<Delta>)
        -> anyhow::Result<(String, String)>;
}

/// The deployment's primary model and, when configured, the local Qwen.
pub struct Clients {
    /// Where a notebook's documents go: the local gateway unless `LUCINA_NOTEBOOKS_MODEL` named a route off
    /// this machine (`crates/lucina-server/src/notebooks.rs`, TC-C038 finding 1). `Model::Deepseek` selects
    /// this slot, which is why the slot's wire word needs the check below.
    pub primary: Arc<dyn ChatModel>,
    pub qwen: Option<Arc<dyn ChatModel>>,
    /// Whether `LUCINA_MODEL_PROVIDER` named the paid provider: the only thing that makes the request word
    /// `deepseek` mean what it says (finding 1).
    pub paid_named: bool,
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
    fn paid_named(&self) -> bool {
        self.paid_named
    }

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
            let model = format!("{:?}", ask.model).to_lowercase();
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
        assert_eq!(Model::parse(Some("qwen"), false), Some(Model::Qwen));
        assert_eq!(Model::parse(None, false), Some(Model::Deepseek));
        assert_eq!(Model::parse(Some("gpt"), false), None);
        // The paid word is a route the owner chose, never one a request picks (TC-C038, finding 1).
        assert_eq!(Model::parse(Some("deepseek"), false), None);
        assert_eq!(Model::parse(Some("deepseek"), true), Some(Model::Deepseek));
    }
}
