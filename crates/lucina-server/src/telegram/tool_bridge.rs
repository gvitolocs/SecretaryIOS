//! The `telegram` tool's server side: the same [`BotApi`] the poller sends with,
//! seen through Lucina's tool. It reads the bot's public shape (never the token),
//! reads her recent Telegram messages off the timeline, sends a message (to the
//! owner's chat when no chat is named), deletes one and shows typing.
//!
//! The outbound text arrives already secret-redacted (the tool redacts before
//! calling). The bot token never crosses into a [`TelegramStatus`]: only the
//! public username and numeric id do.

use std::sync::Arc;

use lucina_store::timeline::{Meta, NewItem, TimelineStore};
use lucina_telegram::poller::SharedHealth;
use lucina_telegram::{BotApi, SendOptions};
use serde_json::Value;

use lucina_tools::tools::telegram::{
    TelegramBridge, TelegramRecentItem, TelegramSendRequest, TelegramSendResult, TelegramStatus,
};

/// How `recent` scans the timeline: the store caps one read at 200 items, so `recent` walks back over
/// [`RECENT_PAGES`] of them and stops as soon as it has what was asked for.
const RECENT_PAGE_SIZE: usize = 200;
const RECENT_PAGES: usize = 5;

pub struct ServerTelegramBridge {
    api: BotApi,
    owner_chat_id: Option<String>,
    allowed_chats: usize,
    health: SharedHealth,
    timeline: Arc<TimelineStore>,
    enabled: bool,
}

impl ServerTelegramBridge {
    pub fn new(
        api: BotApi,
        owner_chat_id: Option<String>,
        allowed_chats: usize,
        health: SharedHealth,
        timeline: Arc<TimelineStore>,
        enabled: bool,
    ) -> Self {
        Self {
            api,
            owner_chat_id,
            allowed_chats,
            health,
            timeline,
            enabled,
        }
    }

    /// The chat to act on: the given id, else the configured owner chat.
    fn resolve(&self, chat_id: Option<&str>) -> Result<String, String> {
        chat_id
            .map(str::to_owned)
            .or_else(|| self.owner_chat_id.clone())
            .filter(|c| !c.trim().is_empty())
            .ok_or_else(|| {
                "no chat_id was given and this server has no owner Telegram chat configured \
                 (LUCINA_OPERATOR_CHAT_ID / LUCINA_OWNER_CHAT_ID)"
                    .to_owned()
            })
    }
}

#[async_trait::async_trait]
impl TelegramBridge for ServerTelegramBridge {
    async fn status(&self) -> Result<TelegramStatus, String> {
        // Offline is not an error: `getMe` is best-effort, and the poller health
        // still says what the bot's state is. The token is never read here.
        let me = self.api.get_me().await.ok();
        let bot_id = me
            .as_ref()
            .and_then(|v| v.get("id"))
            .and_then(Value::as_i64);
        let api_username = me
            .as_ref()
            .and_then(|v| v.get("username"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        // The guard never spans an await: the poller state is copied first.
        let health = self.health.lock().unwrap_or_else(|e| e.into_inner());
        Ok(TelegramStatus {
            enabled: self.enabled,
            bot_username: api_username.or_else(|| health.bot_username.clone()),
            bot_id,
            poller_state: health.state.clone(),
            owner_chat_id: self.owner_chat_id.clone(),
            allowed_chats: self.allowed_chats,
        })
    }

    async fn recent(&self, limit: usize) -> Result<Vec<TelegramRecentItem>, String> {
        let want = limit.clamp(1, 20);
        let mut out = Vec::new();
        let mut before: Option<String> = None;
        // Paged, not one head read: 200 messages of another channel on top must not hide her Telegram
        // ones, so the scan walks back with the `before` cursor until it has what was asked for.
        for _ in 0..RECENT_PAGES {
            let (items, next) = self
                .timeline
                .list(before.as_deref(), RECENT_PAGE_SIZE)
                .map_err(|e| e.to_string())?;
            for item in items {
                let Ok(v) = serde_json::from_str::<Value>(&item.raw) else {
                    continue;
                };
                if v.get("channel").and_then(Value::as_str) != Some("telegram") {
                    continue;
                }
                out.push(TelegramRecentItem {
                    id: v.get("id").and_then(Value::as_str).unwrap_or("").to_owned(),
                    at: v.get("ts").and_then(Value::as_str).unwrap_or("").to_owned(),
                    role: v
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    chat_id: v
                        .get("meta")
                        .and_then(|m| m.get("chatTitle"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    text: v
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                });
                if out.len() >= want {
                    break;
                }
            }
            if out.len() >= want {
                break;
            }
            match next {
                Some(cursor) => before = Some(cursor),
                None => break,
            }
        }
        Ok(out)
    }

    async fn send(&self, req: TelegramSendRequest) -> Result<TelegramSendResult, String> {
        let chat_id = self.resolve(req.chat_id.as_deref())?;
        let opts = SendOptions {
            reply_to_message_id: req.reply_to_message_id,
            disable_notification: req.silent,
            disable_web_page_preview: true,
            ..Default::default()
        };
        let sent = self
            .api
            .send_text(&chat_id, &req.text, &opts)
            .await
            .map_err(|e| e.to_string())?;
        let message_ids: Vec<i64> = sent
            .iter()
            .filter_map(|v| v.get("message_id").and_then(Value::as_i64))
            .collect();
        let chunks = sent.len();
        let _ = self.timeline.record(NewItem {
            channel: "telegram".into(),
            role: "lucina".into(),
            text: req.text.clone(),
            meta: Some(Meta {
                chat_title: Some(chat_id.clone()),
                ..Meta::kind("telegram")
            }),
            ..Default::default()
        });
        Ok(TelegramSendResult {
            chat_id,
            message_ids,
            chunks,
        })
    }

    async fn delete(&self, chat_id: Option<&str>, message_id: i64) -> Result<String, String> {
        let chat = self.resolve(chat_id)?;
        self.api
            .delete_message(&chat, message_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok(chat)
    }

    async fn typing(&self, chat_id: Option<&str>) -> Result<String, String> {
        let chat = self.resolve(chat_id)?;
        self.api
            .send_chat_action(&chat, "typing")
            .await
            .map_err(|e| e.to_string())?;
        Ok(chat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucina_telegram::poller::PollerHealth;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TOKEN: &str = "123:TEST_SECRET";

    fn ok(result: Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"ok": true, "result": result}))
    }

    fn health(state: &str, username: Option<&str>) -> SharedHealth {
        Arc::new(std::sync::Mutex::new(PollerHealth {
            enabled: true,
            state: state.into(),
            bot_username: username.map(str::to_owned),
            ..Default::default()
        }))
    }

    struct Fix {
        bridge: ServerTelegramBridge,
        timeline: Arc<TimelineStore>,
        _dir: tempfile::TempDir,
        _server: MockServer,
    }

    async fn fix(owner: Option<&str>) -> Fix {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let timeline = Arc::new(TimelineStore::new(
            dir.path().join("tl.jsonl"),
            1024 * 1024,
            true,
        ));
        let api = BotApi::with_base_url(TOKEN.into(), &server.uri());
        let bridge = ServerTelegramBridge::new(
            api,
            owner.map(str::to_owned),
            3,
            health("polling", Some("Lucina00_bot")),
            timeline.clone(),
            true,
        );
        Fix {
            bridge,
            timeline,
            _dir: dir,
            _server: server,
        }
    }

    #[tokio::test]
    async fn status_reads_getme_and_never_leaks_the_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(format!("/bot{TOKEN}/getMe")))
            .respond_with(ok(json!({"id": 999, "username": "RealBot"})))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let bridge = ServerTelegramBridge::new(
            BotApi::with_base_url(TOKEN.into(), &server.uri()),
            Some("42".into()),
            0,
            health("polling", None),
            Arc::new(TimelineStore::new(
                dir.path().join("tl.jsonl"),
                1024 * 1024,
                true,
            )),
            true,
        );
        let s = bridge.status().await.unwrap();
        assert_eq!(s.bot_id, Some(999));
        assert_eq!(s.bot_username.as_deref(), Some("RealBot"));
        assert_eq!(s.poller_state, "polling");
        assert!(s.enabled);
        // The serialized status never carries the token.
        let text = serde_json::to_string(&s).unwrap();
        assert!(!text.contains("TEST_SECRET"), "{text}");
    }

    #[tokio::test]
    async fn status_is_graceful_when_the_bot_is_offline() {
        let f = fix(Some("42")).await;
        // No getMe mock: the request fails, but the health still answers.
        let s = f.bridge.status().await.unwrap();
        assert_eq!(s.bot_id, None);
        assert_eq!(s.bot_username.as_deref(), Some("Lucina00_bot"));
        assert_eq!(s.poller_state, "polling");
    }

    #[tokio::test]
    async fn send_resolves_the_owner_chat_and_returns_message_ids() {
        let f = fix(Some("42")).await;
        Mock::given(method("POST"))
            .and(path(format!("/bot{TOKEN}/sendMessage")))
            .respond_with(ok(json!({"message_id": 7})))
            .mount(&f._server)
            .await;
        let r = f
            .bridge
            .send(TelegramSendRequest {
                chat_id: None,
                text: "hello".into(),
                reply_to_message_id: Some(9),
                silent: true,
            })
            .await
            .unwrap();
        assert_eq!(r.chat_id, "42");
        assert_eq!(r.message_ids, vec![7]);
        assert_eq!(r.chunks, 1);
        // The send is on the timeline as a telegram item.
        let recent = f.bridge.recent(10).await.unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].chat_id.as_deref(), Some("42"));
        assert_eq!(recent[0].text, "hello");
    }

    #[tokio::test]
    async fn send_without_a_chat_or_owner_is_a_clear_error() {
        let f = fix(None).await;
        let e = f
            .bridge
            .send(TelegramSendRequest {
                chat_id: None,
                text: "hi".into(),
                reply_to_message_id: None,
                silent: false,
            })
            .await
            .unwrap_err();
        assert!(e.contains("no chat_id"), "{e}");
    }

    #[tokio::test]
    async fn delete_and_typing_reach_the_bot() {
        let f = fix(Some("42")).await;
        Mock::given(method("POST"))
            .and(path(format!("/bot{TOKEN}/deleteMessage")))
            .respond_with(ok(json!(true)))
            .mount(&f._server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/bot{TOKEN}/sendChatAction")))
            .respond_with(ok(json!(true)))
            .mount(&f._server)
            .await;
        assert_eq!(f.bridge.delete(Some("77"), 5).await.unwrap(), "77");
        // No chat named: the owner's chat is resolved and reported back, not `null`.
        assert_eq!(f.bridge.typing(None).await.unwrap(), "42");
    }

    #[tokio::test]
    async fn delete_without_a_chat_or_owner_errors() {
        let f = fix(None).await;
        assert!(f.bridge.delete(Some(""), 5).await.is_err());
    }

    #[tokio::test]
    async fn recent_pages_past_another_channels_traffic() {
        let f = fix(Some("42")).await;
        // Oldest first: the telegram item is buried under 450 newer ones, which no single
        // 200-item head read would ever reach.
        let _ = f.timeline.record(NewItem {
            channel: "telegram".into(),
            role: "user".into(),
            text: "buried".into(),
            ..Default::default()
        });
        for i in 0..450 {
            let channel = if i % 2 == 0 { "whatsapp" } else { "discord" };
            let _ = f.timeline.record(NewItem {
                channel: channel.to_owned(),
                role: "user".into(),
                text: format!("noise {i}"),
                ..Default::default()
            });
        }
        let items = f.bridge.recent(10).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "buried");
    }

    #[tokio::test]
    async fn recent_stops_at_the_limit_it_was_asked_for() {
        let f = fix(Some("42")).await;
        for i in 0..5 {
            let _ = f.timeline.record(NewItem {
                channel: "telegram".into(),
                role: "user".into(),
                text: format!("tg {i}"),
                ..Default::default()
            });
        }
        let items = f.bridge.recent(2).await.unwrap();
        assert_eq!(items.len(), 2);
        // Newest first.
        assert_eq!(items[0].text, "tg 4");
    }

    #[tokio::test]
    async fn recent_filters_to_the_telegram_channel() {
        let f = fix(Some("42")).await;
        let _ = f.timeline.record(NewItem {
            channel: "whatsapp".into(),
            role: "user".into(),
            text: "wa".into(),
            ..Default::default()
        });
        let _ = f.timeline.record(NewItem {
            channel: "telegram".into(),
            role: "user".into(),
            text: "tg".into(),
            ..Default::default()
        });
        let items = f.bridge.recent(10).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "tg");
    }
}
