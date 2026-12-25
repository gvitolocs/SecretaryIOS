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
    pub fn parse(s: Option<&str>) -> Option<Self> {
        match s.map(str::trim).unwrap_or("") {
            "" | "deepseek" | "default" => Some(Self::Deepseek),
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
        Self { role: Role::System, text: t.into() }
    }
    pub fn user(t: impl Into<String>) -> Self {
        Self { role: Role::User, text: t.into() }
    }
    pub fn assistant(t: impl Into<String>) -> Self {
        Self { role: Role::Assistant, text: t.into() }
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
    async fn complete(
        &self,
        ask: Ask,
        on_delta: Option<Delta>,
    ) -> anyhow::Result<(String, String)>;
}

/// The deployment's primary model and, when configured, the local Qwen.
pub struct Clients {
    /// Whatever answers Lucina's own turns: the free chain unless the owner named a paid provider
    /// (TC-C038, finding 1). `Model::Deepseek` selects this slot.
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
        assert_eq!(Model::parse(Some("qwen")), Some(Model::Qwen));
        assert_eq!(Model::parse(None), Some(Model::Deepseek));
        assert_eq!(Model::parse(Some("gpt")), None);
    }
}
