//! The whole flow with fakes: a fake broker socket that returns a canary value, a fake receiver (or the real ssh client
//! over a fake `ssh` script), a fake tailnet, the approvals mock.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lucina_approvals::testing::{Fixture, GrantSpec};
use lucina_secrets::SecretValue;
use lucina_store::timeline::TimelineStore;
use serde_json::{json, Value};

use super::config::{self, Ssh};
use super::decide::Console;
use super::receiver::fake_ssh::{self, scratch};
use super::receiver::{Hello, Receiver, RecvError, SshReceiver};
use super::tailnet::{Peer, Tailnet};
use super::*;

pub(super) const CANARY: &str = "canary-psk-Zq7v3Lk9wRt2-not-real";
/// Never given to the flow, so no redactor masks it: for planting.
const PLANT: &str = "plant-canary-Xk2m9Qw4Rt7-not-real";
const TOKEN: &str = "canary-broker-token-Hh5n8Pq1-not-real";
pub(super) const MAC_IP: &str = "100.64.0.7";
pub(super) const IPHONE_IP: &str = "100.64.0.8";
pub(super) const JUNO_IP: &str = "100.64.0.9";
pub(super) const MAC_ID: &str = "nMpNyhesGB21CNTRL";
pub(super) const IPHONE_ID: &str = "n2Jo8XKcGa11CNTRL";
pub(super) const JUNO_ID: &str = "nVnaJjNDrh11CNTRL";

pub(super) struct FakeTailnet {
    pub(super) peers: Mutex<Vec<Peer>>,
    pub(super) pongs: Mutex<HashSet<String>>,
    pings: Mutex<Vec<String>>,
}

impl FakeTailnet {
    fn all_online() -> Self {
        let p = |id: &str, ip: &str| Peer {
            id: id.into(),
            online: true,
            ip: Some(ip.into()),
        };
        Self {
            peers: Mutex::new(vec![
                p(MAC_ID, MAC_IP),
                p(IPHONE_ID, IPHONE_IP),
                p(JUNO_ID, JUNO_IP),
            ]),
            pongs: Mutex::new([IPHONE_IP, JUNO_IP].map(String::from).into()),
            pings: Mutex::default(),
        }
    }
    pub(super) fn set_online(&self, id: &str, online: bool) {
        for p in self.peers.lock().unwrap().iter_mut().filter(|p| p.id == id) {
            p.online = online;
        }
    }
    fn no_pong(&self) {
        self.pongs.lock().unwrap().clear();
    }
}

#[async_trait::async_trait]
impl Tailnet for FakeTailnet {
    async fn peers(&self) -> Result<Vec<Peer>, String> {
        Ok(self.peers.lock().unwrap().clone())
    }
    async fn ping(&self, ip: &str) -> bool {
        self.pings.lock().unwrap().push(ip.to_owned());
        self.pongs.lock().unwrap().contains(ip)
    }
}

pub(super) struct FakeReceiver {
    pub(super) console: Mutex<Console>,
    pub(super) hello_error: Mutex<Option<RecvError>>,
    pub(super) deliver_result: Mutex<Result<bool, RecvError>>,
    pub(super) present: Mutex<bool>,
    pub(super) delivered: Mutex<Vec<(String, String, String)>>,
    hellos: AtomicUsize,
    /// A Mac that is slow to answer: each hello, or each deliver, takes this long.
    pub(super) hello_delay: Mutex<Duration>,
    pub(super) deliver_delay: Mutex<Duration>,
}

impl FakeReceiver {
    fn new() -> Self {
        Self {
            console: Mutex::new(Console::Unlocked),
            hello_error: Mutex::default(),
            deliver_result: Mutex::new(Ok(true)),
            present: Mutex::new(true),
            delivered: Mutex::default(),
            hellos: AtomicUsize::new(0),
            hello_delay: Mutex::default(),
            deliver_delay: Mutex::default(),
        }
    }
}

#[async_trait::async_trait]
impl Receiver for FakeReceiver {
    async fn hello(&self, _ip: &str) -> Result<Hello, RecvError> {
        self.hellos.fetch_add(1, Ordering::SeqCst);
        let delay = *self.hello_delay.lock().unwrap();
        tokio::time::sleep(delay).await;
        if let Some(e) = self.hello_error.lock().unwrap().clone() {
            return Err(e);
        }
        Ok(Hello {
            receiver: "mac-test".into(),
            console: *self.console.lock().unwrap(),
        })
    }
    async fn deliver(
        &self,
        ip: &str,
        target: &str,
        value: &SecretValue,
    ) -> Result<bool, RecvError> {
        self.delivered.lock().unwrap().push((
            ip.into(),
            target.into(),
            value.expose_secret().into(),
        ));
        let delay = *self.deliver_delay.lock().unwrap();
        tokio::time::sleep(delay).await;
        self.deliver_result.lock().unwrap().clone()
    }
    async fn check(&self, _ip: &str, _target: &str) -> Result<bool, RecvError> {
        Ok(*self.present.lock().unwrap())
    }
}

#[derive(Clone)]
pub(super) enum BrokerMode {
    Value(String),
    Error {
        code: &'static str,
        message: String,
    },
    /// A reply with this exact `result`, whatever its shape.
    Raw(Value),
}

pub(super) struct Broker {
    pub(super) calls: Arc<AtomicUsize>,
    well_formed: Arc<AtomicUsize>,
    pub(super) mode: Arc<Mutex<BrokerMode>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn broker(socket: &Path) -> Broker {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let calls = Arc::new(AtomicUsize::new(0));
    let well_formed = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(Mutex::new(BrokerMode::Value(CANARY.into())));
    let listener = tokio::net::UnixListener::bind(socket).unwrap();
    let (c, w, m) = (calls.clone(), well_formed.clone(), mode.clone());
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            c.fetch_add(1, Ordering::SeqCst);
            let (rd, mut wr) = stream.into_split();
            let mut line = String::new();
            let _ = BufReader::new(rd).read_line(&mut line).await;
            let req: Value = serde_json::from_str(&line).unwrap_or_default();
            if req["token"] == TOKEN
                && req["op"] == "exec"
                && req["env"]["V"]
                    .as_str()
                    .is_some_and(|r| r.starts_with("secret://"))
            {
                w.fetch_add(1, Ordering::SeqCst);
            }
            let reply = match m.lock().unwrap().clone() {
                BrokerMode::Value(v) => json!({"ok": true, "result": {"env": {"V": v}}}),
                BrokerMode::Raw(result) => json!({"ok": true, "result": result}),
                BrokerMode::Error { code, message } => {
                    json!({"ok": false, "error": {"code": code, "message": message}})
                }
            };
            let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
        }
    });
    Broker {
        calls,
        well_formed,
        mode,
        task,
    }
}

pub(super) struct Rig {
    pub(super) dir: tempfile::TempDir,
    pub(super) fx: Fixture,
    pub(super) tailnet: Arc<FakeTailnet>,
    pub(super) receiver: Arc<FakeReceiver>,
    pub(super) broker: Broker,
    pub(super) timeline: Arc<TimelineStore>,
    pub(super) deliverer: Deliverer,
}

pub(super) fn mcp_secrets() -> Caller {
    Caller {
        kind: "mcp".into(),
        name: "grok-bot".into(),
        id: "sess-1".into(),
        capabilities: vec!["secrets".into()],
    }
}
pub(super) fn mcp_notes() -> Caller {
    Caller {
        capabilities: vec!["notes".into()],
        ..mcp_secrets()
    }
}
pub(super) fn chat() -> Caller {
    Caller {
        kind: "chat".into(),
        name: "lucina".into(),
        id: "web-1".into(),
        capabilities: vec![],
    }
}

pub(super) fn request(caller: Caller) -> Request {
    Request {
        name: "CANARY_PSK".into(),
        project: None,
        environment: None,
        path: None,
        target: "canary-vpn".into(),
        caller,
    }
}

impl Rig {
    pub(super) async fn new() -> Self {
        Self::with(|_| {}, None).await
    }

    async fn with(
        edit: impl FnOnce(&mut DeliverConfig),
        receiver: Option<Arc<dyn Receiver>>,
    ) -> Self {
        let dir = scratch();
        let fx = Fixture::new().await;
        let mut cfg = config::parse(config::EXAMPLE).unwrap();
        edit(&mut cfg);
        let tailnet = Arc::new(FakeTailnet::all_online());
        let fake = Arc::new(FakeReceiver::new());
        let socket = dir.path().join("broker.sock");
        let broker = broker(&socket);
        std::fs::write(dir.path().join("token"), format!("{TOKEN}\n")).unwrap();
        let timeline = Arc::new(TimelineStore::new(
            dir.path().join("timeline.jsonl"),
            1 << 20,
            true,
        ));
        let deliverer = Deliverer::new(Deps {
            cfg,
            tailnet: tailnet.clone(),
            receiver: receiver.unwrap_or_else(|| fake.clone()),
            approvals: Some(Arc::new(fx.approvals())),
            timeline: timeline.clone(),
            broker_socket: socket,
            token_file: Some(dir.path().join("token")),
            card_wait: Duration::from_millis(150),
        });
        Self {
            dir,
            fx,
            tailnet,
            receiver: fake,
            broker,
            timeline,
            deliverer,
        }
    }

    fn timeline_text(&self) -> String {
        self.timeline
            .read_all()
            .unwrap()
            .iter()
            .map(|i| i.raw.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn entries(&self) -> usize {
        self.timeline.read_all().unwrap().len()
    }
    fn fetched(&self) -> usize {
        self.broker.calls.load(Ordering::SeqCst)
    }
    fn delivered(&self) -> Vec<(String, String, String)> {
        self.receiver.delivered.lock().unwrap().clone()
    }
}

fn reason(r: &Reply) -> String {
    r.reason.clone().unwrap_or_default()
}

// --- approval -------------------------------------------------------------------------------------------------

#[tokio::test]
async fn mcp_with_secrets_needs_no_card() {
    let rig = Rig::new().await;
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Done, "{r:?}");
    assert_eq!(
        (r.secret_name.as_str(), r.target.as_str(), r.verified),
        ("CANARY_PSK", "canary-vpn", Some(true))
    );
    assert_eq!(
        rig.delivered(),
        vec![(
            MAC_IP.to_owned(),
            "canary-vpn".to_owned(),
            CANARY.to_owned()
        )]
    );
    assert!(rig.fx.mock.created().is_empty(), "no card was made");
    assert_eq!(
        rig.broker.well_formed.load(Ordering::SeqCst),
        1,
        "the broker got the dedicated token and an exec of the ref"
    );
    let t = rig.timeline_text();
    assert_eq!(rig.entries(), 1);
    for want in [
        "CANARY_PSK",
        "canary-vpn",
        "mcp",
        "grok-bot",
        "mcp, no card",
        "mac",
        "done",
    ] {
        assert!(t.contains(want), "{want} missing from {t}");
    }
}

#[tokio::test]
async fn mcp_without_secrets_gets_a_card_and_delivers_after_the_owner_approves() {
    let rig = Rig::new().await;
    let r = rig.deliverer.deliver(&request(mcp_notes())).await;
    assert_eq!(r.status, Status::PendingCard, "{r:?}");
    let id = r.card_id.clone().expect("the card id");
    assert_eq!(
        rig.fetched(),
        0,
        "nothing is read before the owner says yes"
    );
    assert!(rig.delivered().is_empty());
    let card = &rig.fx.mock.created()[0];
    let text = card.to_string();
    for want in [
        "CANARY_PSK",
        "canary-vpn",
        "grok-bot",
        "mcp",
        "secret.deliver",
    ] {
        assert!(text.contains(want), "the card must name {want}: {text}");
    }
    assert_eq!(card["ttlSecs"], 600);
    rig.fx.mock.approve(&id);
    let r = rig.deliverer.deliver(&request(mcp_notes())).await;
    assert_eq!(r.status, Status::Done, "{r:?}");
    assert_eq!(
        rig.fx.mock.created().len(),
        1,
        "the same card, not a second one"
    );
    assert!(
        rig.timeline_text().contains(&id),
        "the card id is in the timeline"
    );
}

#[tokio::test]
async fn chat_always_needs_a_card_even_with_secrets() {
    let rig = Rig::new().await;
    let r = rig
        .deliverer
        .deliver(&request(Caller {
            capabilities: vec!["secrets".into()],
            ..chat()
        }))
        .await;
    assert_eq!(r.status, Status::PendingCard);
    assert_eq!(rig.fetched(), 0);
}

#[tokio::test]
async fn a_card_for_another_request_cannot_approve_this_one() {
    let rig = Rig::new().await;
    let r = rig.deliverer.deliver(&request(chat())).await;
    let id = r.card_id.unwrap();
    rig.fx.mock.approve_with(
        &id,
        &GrantSpec {
            payload_hash: Some("sha256:00ff".into()),
            ..Default::default()
        },
    );
    let r = rig.deliverer.deliver(&request(chat())).await;
    assert_eq!(r.status, Status::Refused, "{r:?}");
    assert!(reason(&r).contains("another request"), "{}", reason(&r));
    assert_eq!(rig.fetched(), 0);
    assert!(rig.delivered().is_empty());
}

#[tokio::test]
async fn a_card_for_request_x_does_not_approve_request_y() {
    // Two requests (two targets), one approved card: the other stays pending.
    let rig = Rig::with(
        |c| {
            let mut t = c.targets[1].clone();
            t.id = "canary-two".into();
            c.targets.push(t);
        },
        None,
    )
    .await;
    let a = rig.deliverer.deliver(&request(chat())).await;
    let b = rig
        .deliverer
        .deliver(&Request {
            target: "canary-two".into(),
            ..request(chat())
        })
        .await;
    assert_ne!(a.card_id, b.card_id);
    rig.fx.mock.approve(&a.card_id.unwrap());
    let b = rig
        .deliverer
        .deliver(&Request {
            target: "canary-two".into(),
            ..request(chat())
        })
        .await;
    assert_eq!(b.status, Status::PendingCard, "{b:?}");
    assert!(rig.delivered().is_empty());
}

#[tokio::test]
async fn an_expired_or_denied_card_is_refused() {
    let rig = Rig::new().await;
    let id = rig
        .deliverer
        .deliver(&request(chat()))
        .await
        .card_id
        .unwrap();
    rig.fx.mock.expire(&id);
    let r = rig.deliverer.deliver(&request(chat())).await;
    assert_eq!(r.status, Status::Refused, "{r:?}");
    assert!(reason(&r).contains("expired"), "{}", reason(&r));

    let id = rig
        .deliverer
        .deliver(&request(chat()))
        .await
        .card_id
        .unwrap();
    rig.fx.mock.deny(&id);
    let r = rig.deliverer.deliver(&request(chat())).await;
    assert_eq!(r.status, Status::Refused);
    assert!(reason(&r).contains("said no"), "{}", reason(&r));

    let id = rig
        .deliverer
        .deliver(&request(chat()))
        .await
        .card_id
        .unwrap();
    rig.fx.mock.approve_with(
        &id,
        &GrantSpec {
            exp_in: -30,
            ..Default::default()
        },
    );
    let r = rig.deliverer.deliver(&request(chat())).await;
    assert_eq!(r.status, Status::Refused, "{r:?}");
    assert_eq!(rig.fetched(), 0);
}

#[tokio::test]
async fn a_used_card_cannot_be_used_again() {
    let rig = Rig::new().await;
    let id = rig
        .deliverer
        .deliver(&request(chat()))
        .await
        .card_id
        .unwrap();
    rig.fx.mock.approve(&id);
    assert_eq!(
        rig.deliverer.deliver(&request(chat())).await.status,
        Status::Done
    );
    // The same request again: a new card, the old grant does not carry over.
    let r = rig.deliverer.deliver(&request(chat())).await;
    assert_eq!(r.status, Status::PendingCard, "{r:?}");
    assert_ne!(r.card_id.unwrap(), id);
    assert_eq!(rig.delivered().len(), 1);
}

#[tokio::test]
async fn without_owner_approvals_a_card_caller_is_refused() {
    let rig = Rig::new().await;
    let d = Deliverer::new(Deps {
        cfg: config::parse(config::EXAMPLE).unwrap(),
        tailnet: rig.tailnet.clone(),
        receiver: rig.receiver.clone(),
        approvals: None,
        timeline: rig.timeline.clone(),
        broker_socket: rig.dir.path().join("broker.sock"),
        token_file: Some(rig.dir.path().join("token")),
        card_wait: Duration::from_millis(50),
    });
    let r = d.deliver(&request(chat())).await;
    assert_eq!(r.status, Status::Refused);
    assert!(reason(&r).contains("approvals"), "{}", reason(&r));
    // ...but the MCP caller with secrets does not need them.
    assert_eq!(
        d.deliver(&request(mcp_secrets())).await.status,
        Status::Done
    );
}

// --- presence ---------------------------------------------------------------------------------------------------

#[tokio::test]
async fn all_three_devices_offline_refuses_before_anything_is_read() {
    let rig = Rig::new().await;
    for id in [MAC_ID, IPHONE_ID, JUNO_ID] {
        rig.tailnet.set_online(id, false);
    }
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Refused);
    assert!(
        reason(&r).contains("none of your devices"),
        "{}",
        reason(&r)
    );
    assert_eq!((rig.fetched(), rig.delivered().len()), (0, 0));
    assert!(
        rig.timeline_text().contains("refused"),
        "a refusal is recorded too"
    );
}

#[tokio::test]
async fn the_mac_offline_but_the_iphone_online_and_ponging_passes_the_gate_but_the_mac_target_needs_the_mac(
) {
    let rig = Rig::new().await;
    rig.tailnet.set_online(MAC_ID, false);
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    // The gate passes (device iphone); the target's own precondition does not: the Mac is not reachable.
    assert_eq!(r.status, Status::Refused, "{r:?}");
    assert!(reason(&r).contains("Mac"), "{}", reason(&r));
    assert!(
        rig.timeline_text().contains("iphone"),
        "the device that passed is recorded: {}",
        rig.timeline_text()
    );
    assert_eq!(rig.fetched(), 0);
}

#[tokio::test]
async fn the_iphone_passes_when_the_mac_is_online_but_not_proven() {
    let rig = Rig::new().await;
    *rig.receiver.hello_error.lock().unwrap() = Some(RecvError::Identity);
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    // The Mac does not prove itself, so the iPhone is the device, and the Mac target cannot be reached.
    assert_eq!(r.status, Status::Refused);
    assert!(rig.timeline_text().contains("iphone"));
    assert!(reason(&r).contains("identity"), "{}", reason(&r));
    assert!(rig.delivered().is_empty());
}

#[tokio::test]
async fn online_but_the_ping_fails_is_not_counted() {
    let rig = Rig::new().await;
    rig.tailnet.set_online(MAC_ID, false);
    rig.tailnet.no_pong();
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Refused);
    assert!(
        reason(&r).contains("none of your devices"),
        "{}",
        reason(&r)
    );
    assert_eq!(
        rig.tailnet.pings.lock().unwrap().len(),
        2,
        "both online phones were pinged"
    );
    assert_eq!(rig.fetched(), 0);
}

#[tokio::test]
async fn the_device_ids_are_matched_not_names_or_addresses() {
    let rig = Rig::new().await;
    // An imposter peer named like the Mac, with another ID, online and pinging: not one of the pinned IDs.
    *rig.tailnet.peers.lock().unwrap() = vec![Peer {
        id: "nEvilEvilEv11CNTRL".into(),
        online: true,
        ip: Some(MAC_IP.into()),
    }];
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Refused);
    assert!(reason(&r).contains("none of your devices"));
}

#[tokio::test]
async fn a_mac_with_the_wrong_host_key_is_not_proven_over_the_real_ssh_client() {
    let ssh_dir = scratch();
    let ssh = fake_ssh::install(ssh_dir.path());
    std::fs::write(ssh_dir.path().join("exit"), "255").unwrap();
    let cfg = Ssh {
        binary: ssh,
        user: "giuseppe".into(),
        deliver_key: "/k".into(),
        known_hosts: "/h".into(),
        receiver_id: "mac-test".into(),
        connect_timeout_secs: 8,
    };
    let rig = Rig::with(|_| {}, Some(Arc::new(SshReceiver { cfg }))).await;
    rig.tailnet.set_online(IPHONE_ID, false);
    rig.tailnet.set_online(JUNO_ID, false);
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Refused);
    assert!(
        reason(&r).contains("none of your devices"),
        "{}",
        reason(&r)
    );
    assert_eq!(rig.fetched(), 0);
}

// --- the target's precondition ---------------------------------------------------------------------------------

#[tokio::test]
async fn a_locked_mac_refuses_before_the_value_is_read() {
    let rig = Rig::new().await;
    *rig.receiver.console.lock().unwrap() = Console::Locked;
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Refused);
    assert_eq!(reason(&r), "your Mac is locked");
    assert_eq!((rig.fetched(), rig.delivered().len()), (0, 0));
    *rig.receiver.console.lock().unwrap() = Console::NoUser;
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(reason(&r), "nobody is logged in on your Mac");
    assert_eq!(rig.entries(), 2);
}

// --- resolve ----------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_name_outside_the_targets_refs_is_refused_and_not_echoed() {
    let rig = Rig::new().await;
    let r = rig
        .deliverer
        .deliver(&Request {
            name: "GITHUB_TOKEN".into(),
            ..request(mcp_secrets())
        })
        .await;
    assert_eq!(r.status, Status::Refused);
    assert!(
        reason(&r).contains("not one of the secrets"),
        "{}",
        reason(&r)
    );
    assert_eq!(
        r.secret_name, "",
        "a name that is not on the list is not repeated"
    );
    assert!(!rig.timeline_text().contains("GITHUB_TOKEN"));
    assert_eq!(rig.fetched(), 0);
}

#[tokio::test]
async fn two_refs_with_one_name_ask_for_the_project() {
    let rig = Rig::with(
        |c| {
            let t = &mut c.targets[1];
            t.allowed
                .push(lucina_secrets::SecretRef::parse("secret://work/prod#CANARY_PSK").unwrap());
        },
        None,
    )
    .await;
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Refused);
    assert!(reason(&r).contains("name the project"), "{}", reason(&r));
    assert_eq!(rig.fetched(), 0);
    let r = rig
        .deliverer
        .deliver(&Request {
            project: Some("work".into()),
            ..request(mcp_secrets())
        })
        .await;
    assert_eq!(r.status, Status::Done, "{r:?}");
}

#[tokio::test]
async fn an_unknown_target_is_refused_and_a_bad_name_is_not_repeated() {
    let rig = Rig::new().await;
    let r = rig
        .deliverer
        .deliver(&Request {
            target: "clipboard".into(),
            ..request(mcp_secrets())
        })
        .await;
    assert_eq!(r.status, Status::Refused);
    assert!(reason(&r).contains("target"), "{}", reason(&r));
    let pasted = "pasted-by-mistake sk-live-0123456789abcdef";
    let r = rig
        .deliverer
        .deliver(&Request {
            name: pasted.into(),
            ..request(mcp_secrets())
        })
        .await;
    assert_eq!(r.status, Status::Refused);
    assert!(
        !r.to_json().to_string().contains("sk-live") && !rig.timeline_text().contains("sk-live")
    );
}

// --- fetch and deliver ------------------------------------------------------------------------------------------

#[tokio::test]
async fn broker_refusals_become_plain_reasons_and_never_echo_the_broker() {
    let rig = Rig::new().await;
    for (code, want) in [
        ("not_allowed", "Lucina has no access to that secret"),
        ("grant_denied", "Lucina has no access to that secret"),
        ("upstream_unavailable", "the secret store is unreachable"),
        ("something_else", "the secret store refused"),
    ] {
        *rig.broker.mode.lock().unwrap() = BrokerMode::Error {
            code,
            message: format!("details {CANARY}"),
        };
        let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
        assert_eq!(r.status, Status::Refused);
        assert_eq!(reason(&r), want);
        assert!(!r.to_json().to_string().contains(CANARY));
    }
    assert!(rig.delivered().is_empty());
    assert!(!rig.timeline_text().contains(CANARY));
}

#[tokio::test]
async fn a_missing_broker_socket_or_token_is_a_plain_refusal() {
    let rig = Rig::new().await;
    let d = Deliverer::new(Deps {
        cfg: config::parse(config::EXAMPLE).unwrap(),
        tailnet: rig.tailnet.clone(),
        receiver: rig.receiver.clone(),
        approvals: None,
        timeline: rig.timeline.clone(),
        broker_socket: rig.dir.path().join("nowhere.sock"),
        token_file: Some(rig.dir.path().join("token")),
        card_wait: Duration::from_millis(50),
    });
    assert_eq!(
        reason(&d.deliver(&request(mcp_secrets())).await),
        "the secret store is unreachable"
    );
    let d = Deliverer::new(Deps {
        cfg: config::parse(config::EXAMPLE).unwrap(),
        tailnet: rig.tailnet.clone(),
        receiver: rig.receiver.clone(),
        approvals: None,
        timeline: rig.timeline.clone(),
        broker_socket: rig.dir.path().join("broker.sock"),
        token_file: None,
        card_wait: Duration::from_millis(50),
    });
    assert!(reason(&d.deliver(&request(mcp_secrets())).await).contains("not set up"));
}

#[tokio::test]
async fn a_receiver_failure_or_an_unverified_write_is_not_done() {
    let rig = Rig::new().await;
    *rig.receiver.deliver_result.lock().unwrap() = Err(RecvError::Refused("verify_failed".into()));
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(
        (r.status, reason(&r).as_str()),
        (Status::Refused, "the Mac could not verify what it wrote")
    );
    *rig.receiver.deliver_result.lock().unwrap() = Ok(false);
    assert_eq!(
        rig.deliverer.deliver(&request(mcp_secrets())).await.status,
        Status::Refused
    );
    *rig.receiver.deliver_result.lock().unwrap() = Ok(true);
    *rig.receiver.present.lock().unwrap() = false;
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Refused);
    assert!(
        reason(&r).contains("could not be checked"),
        "{}",
        reason(&r)
    );
}

#[tokio::test]
async fn the_targets_list_names_ids_and_labels_only() {
    let rig = Rig::new().await;
    let t = rig.deliverer.targets();
    let text = t.to_string();
    assert!(text.contains("canary-vpn") && text.contains("Canary item"));
    assert!(
        !text.contains("secret://") && !text.contains("CANARY_PSK") && !text.contains("nMpNyhes"),
        "{text}"
    );
}

#[test]
fn a_request_body_parses_and_a_bad_one_does_not() {
    let body = json!({"name": "A_B", "project": "p", "target": "t", "caller": {"kind": "mcp", "name": "x", "id": "1", "capabilities": ["secrets"]}});
    let r = Request::from_json(&body).unwrap();
    assert_eq!(
        (
            r.name.as_str(),
            r.project.as_deref(),
            r.caller.kind.as_str()
        ),
        ("A_B", Some("p"), "mcp")
    );
    assert_eq!(r.caller.capabilities, vec!["secrets".to_owned()]);
    assert!(
        Request::from_json(&json!({"name": "A", "target": "t"})).is_err(),
        "a caller is required"
    );
    assert!(Request::from_json(&json!({"target": "t", "caller": {"kind": "mcp", "name": "x", "id": "1", "capabilities": []}})).is_err());
    assert!(Request::from_json(&json!({"name": "A", "target": "t", "value": "x", "caller": {"kind": "mcp", "name": "x", "id": "1", "capabilities": []}})).is_err(), "a value field is refused outright");
    let ok = Reply {
        status: Status::Done,
        secret_name: "A".into(),
        target: "t".into(),
        reason: None,
        card_id: None,
        verified: Some(true),
    };
    assert_eq!(
        ok.to_json(),
        json!({"status": "done", "secret_name": "A", "target": "t", "verified": true})
    );
}

// --- the canary self-test ---------------------------------------------------------------------------------------
//
// The whole flow with a canary value behind the fake broker, the real ssh client over a fake `ssh` script, a fake
// tailnet and the approvals mock. After each scenario the canary (raw and base64) must be in none of the sinks: the
// replies, the timeline, the captured log lines, the ssh argv and the ssh child's environment. (The one place it
// MUST be is the ssh child's stdin, as base64 inside the deliver line, and the fake receiver's record.)

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

struct Harness {
    rig: Rig,
    ssh_dir: tempfile::TempDir,
    logs: LogBuf,
    replies: Vec<Reply>,
    _guard: tracing::subscriber::DefaultGuard,
}

async fn harness() -> Harness {
    let logs = LogBuf::default();
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .finish(),
    );
    let ssh_dir = scratch();
    let ssh = fake_ssh::install(ssh_dir.path());
    let cfg = Ssh {
        binary: ssh,
        user: "giuseppe".into(),
        deliver_key: "/k".into(),
        known_hosts: "/h".into(),
        receiver_id: "mac-test".into(),
        connect_timeout_secs: 8,
    };
    let rig = Rig::with(|_| {}, Some(Arc::new(SshReceiver { cfg }))).await;
    Harness {
        rig,
        ssh_dir,
        logs,
        replies: Vec::new(),
        _guard: guard,
    }
}

fn b64(s: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(s)
}

/// Where the canary shows, by sink name. Empty: clean.
fn leaks(canary: &str, sinks: &[(&'static str, String)]) -> Vec<&'static str> {
    let enc = b64(canary);
    sinks
        .iter()
        .filter(|(_, text)| text.contains(canary) || text.contains(&enc))
        .map(|(name, _)| *name)
        .collect()
}

impl Harness {
    async fn ask(&mut self, req: &Request) -> Reply {
        let r = self.rig.deliverer.deliver(req).await;
        self.replies.push(r.clone());
        r
    }

    fn sinks(&self) -> Vec<(&'static str, String)> {
        let read =
            |f: &str| std::fs::read_to_string(self.ssh_dir.path().join(f)).unwrap_or_default();
        vec![
            (
                "replies",
                self.replies
                    .iter()
                    .map(|r| r.to_json().to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            (
                "errors",
                self.replies
                    .iter()
                    .filter_map(|r| r.reason.clone())
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            ("timeline", self.rig.timeline_text()),
            (
                "logs",
                String::from_utf8_lossy(&self.logs.0.lock().unwrap()).into_owned(),
            ),
            ("ssh argv", read("argv")),
            ("ssh env", read("env")),
            (
                "approval cards",
                serde_json::to_string(&self.rig.fx.mock.created()).unwrap(),
            ),
        ]
    }

    fn assert_clean(&self) {
        let found = leaks(CANARY, &self.sinks());
        assert!(found.is_empty(), "the canary reached: {found:?}");
    }
}

#[tokio::test]
async fn canary_success_leaves_the_value_only_on_the_ssh_stdin() {
    let mut h = harness().await;
    let r = h.ask(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Done, "{r:?}");
    h.assert_clean();
    let stdin = std::fs::read_to_string(h.ssh_dir.path().join("stdin")).unwrap();
    assert!(
        stdin.contains(&b64(CANARY)),
        "the deliver line carried the value as base64"
    );
    assert!(!stdin.contains(CANARY));
    assert!(
        !h.sinks()
            .iter()
            .any(|(n, t)| t.is_empty() && *n != "errors"),
        "every sink was actually read: {:?}",
        h.sinks()
            .iter()
            .map(|(n, t)| (*n, t.len()))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn canary_refusals_card_expiry_and_broker_failure_leave_nothing() {
    let mut h = harness().await;
    // presence refusal
    for id in [MAC_ID, IPHONE_ID, JUNO_ID] {
        h.rig.tailnet.set_online(id, false);
    }
    assert_eq!(h.ask(&request(mcp_secrets())).await.status, Status::Refused);
    for id in [MAC_ID, IPHONE_ID, JUNO_ID] {
        h.rig.tailnet.set_online(id, true);
    }
    // card expiry
    let id = h.ask(&request(chat())).await.card_id.unwrap();
    h.rig.fx.mock.expire(&id);
    assert_eq!(h.ask(&request(chat())).await.status, Status::Refused);
    // broker failure whose message holds the canary
    *h.rig.broker.mode.lock().unwrap() = BrokerMode::Error {
        code: "not_allowed",
        message: format!("no access to {CANARY}"),
    };
    assert_eq!(h.ask(&request(mcp_secrets())).await.status, Status::Refused);
    *h.rig.broker.mode.lock().unwrap() = BrokerMode::Error {
        code: "upstream_unavailable",
        message: format!("{CANARY} {}", b64(CANARY)),
    };
    assert_eq!(h.ask(&request(mcp_secrets())).await.status, Status::Refused);
    // the receiver refuses the write
    *h.rig.broker.mode.lock().unwrap() = BrokerMode::Value(CANARY.into());
    std::fs::write(h.ssh_dir.path().join("deliver_reason"), "verify_failed").unwrap();
    assert_eq!(
        h.ask(&request(mcp_secrets())).await.reason.as_deref(),
        Some("the Mac could not verify what it wrote")
    );
    // the Mac is locked
    std::fs::remove_file(h.ssh_dir.path().join("deliver_reason")).unwrap();
    std::fs::write(h.ssh_dir.path().join("console"), "locked").unwrap();
    assert_eq!(
        h.ask(&request(mcp_secrets())).await.reason.as_deref(),
        Some("your Mac is locked")
    );
    h.assert_clean();
    assert_eq!(h.rig.entries(), 7, "one timeline entry per attempt");
}

#[tokio::test]
async fn the_self_test_fails_when_the_canary_is_planted_in_any_sink() {
    use tracing::info;
    let mut h = harness().await;
    assert_eq!(h.ask(&request(mcp_secrets())).await.status, Status::Done);
    assert!(leaks(PLANT, &h.sinks()).is_empty());

    // Plant it, for real, in each sink in turn; the scan must name that sink.
    type Plant = Box<dyn Fn(&mut Harness)>;
    let plant: Vec<(&str, Plant)> = vec![
        (
            "replies",
            Box::new(|h| h.replies.push(Reply::refused("canary-vpn", PLANT, "x"))),
        ),
        (
            "errors",
            Box::new(|h| {
                h.replies.push(Reply::refused(
                    "canary-vpn",
                    "N",
                    format!("failed for {PLANT}"),
                ))
            }),
        ),
        (
            "timeline",
            Box::new(|h| {
                let _ = crate::owner_secrets::lucina_item(
                    &h.rig.timeline,
                    &format!("planted {PLANT}"),
                    "secret_deliver",
                    None,
                );
            }),
        ),
        ("logs", Box::new(|_| info!("planted {}", PLANT))),
        (
            "ssh argv",
            Box::new(|h| std::fs::write(h.ssh_dir.path().join("argv"), PLANT).unwrap()),
        ),
        (
            "ssh env",
            Box::new(|h| {
                std::fs::write(h.ssh_dir.path().join("env"), format!("V={}", b64(PLANT))).unwrap()
            }),
        ),
    ];
    for (sink, plant) in plant {
        let mut h2 = harness().await;
        assert_eq!(h2.ask(&request(mcp_secrets())).await.status, Status::Done);
        plant(&mut h2);
        let found = leaks(PLANT, &h2.sinks());
        assert!(
            found.contains(&sink),
            "planting in {sink} was not seen: {found:?}"
        );
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert!(leaks(PLANT, &h2.sinks()).is_empty())
        }));
        assert!(
            failed.is_err(),
            "assert_clean must fail with the canary in {sink}"
        );
    }
    let _ = &mut h;
}

// --- the delivery assertion (SDV-02) ----------------------------------------------------------------------------
//
// `/api/secretary/*` has one shared bearer token that several of Lucina's own services hold, so a body saying
// `{kind: "mcp", capabilities: ["secrets"]}` proves nothing. The no-card path needs secretary-server's signature.

use lucina_assertion::ring::signature::{Ed25519KeyPair, KeyPair};
use lucina_assertion::Assertion;

pub(super) fn assertion_key() -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[7u8; 32]).unwrap()
}

pub(super) fn now() -> i64 {
    lucina_approvals::now_unix()
}

fn nonce() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).unwrap();
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(super) fn assertion(edit: impl FnOnce(&mut Assertion)) -> Assertion {
    let mut a = Assertion {
        caller_name: "grok-bot".into(),
        caller_id: "sess-1".into(),
        capabilities: vec!["secrets".into()],
        name: "CANARY_PSK".into(),
        target: "canary-vpn".into(),
        project: None,
        environment: None,
        path: None,
        nonce: nonce(),
        iat: now(),
        exp: now() + 120,
    };
    edit(&mut a);
    a
}

fn body(kind: &str, caps: &[&str], assertion: Option<Value>) -> Value {
    let mut b = json!({"name": "CANARY_PSK", "target": "canary-vpn",
        "caller": {"kind": kind, "name": "grok-bot", "id": "sess-1", "capabilities": caps}});
    if let Some(a) = assertion {
        b["assertion"] = a;
    }
    b
}

async fn keyed() -> Rig {
    Rig::with(
        |c| c.assertion_key = Some(assertion_key().public_key().as_ref().try_into().unwrap()),
        None,
    )
    .await
}

async fn handled(rig: &Rig, b: &Value) -> Value {
    rig.deliverer.handle(b).await.unwrap()
}

const UNVERIFIED: &str = "the request could not be verified";

#[tokio::test]
async fn a_valid_assertion_with_secrets_needs_no_card() {
    let rig = keyed().await;
    let a = assertion(|_| {}).sign(&assertion_key());
    let r = handled(&rig, &body("mcp", &["secrets"], Some(a))).await;
    assert_eq!(r["status"], "done", "{r}");
    assert!(rig.fx.mock.created().is_empty());
    assert!(rig.timeline_text().contains("mcp, no card"));
    assert_eq!(rig.delivered().len(), 1);
}

#[tokio::test]
async fn the_body_alone_cannot_claim_mcp_with_secrets() {
    let rig = keyed().await;
    // Claims MCP, no proof: refused and audited, nothing read, no card asked.
    let r = handled(&rig, &body("mcp", &["secrets"], None)).await;
    assert_eq!(
        (r["status"].as_str(), r["reason"].as_str()),
        (Some("refused"), Some(UNVERIFIED)),
        "{r}"
    );
    assert_eq!((rig.fetched(), rig.fx.mock.created().len()), (0, 0));
    assert!(
        rig.timeline_text().contains("unverified"),
        "{}",
        rig.timeline_text()
    );
    assert_eq!(rig.entries(), 1);
    // Any other kind claiming the capability is a service caller: the card path, never no-card.
    for kind in ["service", "chat", "agentd"] {
        let r = handled(&rig, &body(kind, &["secrets"], None)).await;
        assert_eq!(r["status"], "pending_card", "{kind}: {r}");
    }
    assert_eq!(rig.fetched(), 0);
    assert!(rig.delivered().is_empty());
}

#[tokio::test]
async fn a_valid_assertion_without_secrets_is_a_card_caller_even_if_the_body_says_secrets() {
    let rig = keyed().await;
    let a = assertion(|a| a.capabilities = vec!["notes".into()]).sign(&assertion_key());
    let r = handled(&rig, &body("mcp", &["secrets"], Some(a))).await;
    assert_eq!(r["status"], "pending_card", "{r}");
    assert_eq!(rig.fetched(), 0);
}

#[tokio::test]
async fn a_bad_signature_a_replay_an_expired_or_another_requests_assertion_is_refused() {
    let rig = keyed().await;
    let refused = |r: &Value, why: &str| {
        assert_eq!(
            (r["status"].as_str(), r["reason"].as_str()),
            (Some("refused"), Some(UNVERIFIED)),
            "{why}: {r}"
        )
    };

    let other = Ed25519KeyPair::from_seed_unchecked(&[9u8; 32]).unwrap();
    let r = handled(
        &rig,
        &body("mcp", &["secrets"], Some(assertion(|_| {}).sign(&other))),
    )
    .await;
    refused(&r, "bad signature");

    let r = handled(
        &rig,
        &body(
            "mcp",
            &["secrets"],
            Some(assertion(|a| (a.iat, a.exp) = (now() - 400, now() - 280)).sign(&assertion_key())),
        ),
    )
    .await;
    refused(&r, "expired");

    let r = handled(
        &rig,
        &body(
            "mcp",
            &["secrets"],
            Some(assertion(|a| a.target = "canary-two".into()).sign(&assertion_key())),
        ),
    )
    .await;
    refused(&r, "another target");
    let r = handled(
        &rig,
        &body(
            "mcp",
            &["secrets"],
            Some(assertion(|a| a.name = "OTHER".into()).sign(&assertion_key())),
        ),
    )
    .await;
    refused(&r, "another name");
    let r = handled(
        &rig,
        &body(
            "mcp",
            &["secrets"],
            Some(assertion(|a| a.project = Some("work".into())).sign(&assertion_key())),
        ),
    )
    .await;
    refused(&r, "another project");
    assert_eq!((rig.fetched(), rig.delivered().len()), (0, 0));

    // Replay: the first use is fine, the second with the same nonce is not.
    let once = assertion(|_| {}).sign(&assertion_key());
    assert_eq!(
        handled(&rig, &body("mcp", &["secrets"], Some(once.clone()))).await["status"],
        "done"
    );
    let r = handled(&rig, &body("mcp", &["secrets"], Some(once))).await;
    refused(&r, "replay");
    assert_eq!(rig.delivered().len(), 1);
    assert_eq!(rig.entries(), 7, "every refusal is in the timeline");
}

#[tokio::test]
async fn an_assertion_for_other_fields_does_not_burn_its_nonce_and_a_missing_key_refuses_mcp() {
    let rig = Rig::new().await; // no assertion key in this config
    let a = assertion(|_| {}).sign(&assertion_key());
    let r = handled(&rig, &body("mcp", &["secrets"], Some(a))).await;
    assert_eq!(r["reason"], UNVERIFIED);
    assert_eq!(rig.fetched(), 0);
    // And a non-MCP caller still works through the card.
    assert_eq!(
        handled(&rig, &body("chat", &[], None)).await["status"],
        "pending_card"
    );
}

// SDV-04: the nonce cache and `now` must agree across calls, whatever order the clock is read in.

/// A keyed rig whose assertion clock is the returned cell.
async fn keyed_at(t: i64) -> (Rig, Arc<std::sync::atomic::AtomicI64>) {
    let mut rig = keyed().await;
    let cell = Arc::new(std::sync::atomic::AtomicI64::new(t));
    let c = cell.clone();
    rig.deliverer
        .set_clock(Arc::new(move || c.load(Ordering::SeqCst)));
    (rig, cell)
}

/// The prover's `n4_out_of_order_replays`: A accepted at t, C evicts at t + 151, B (A again) read t + 150.
#[tokio::test]
async fn a_replay_that_read_the_clock_before_an_eviction_is_refused() {
    let t = now();
    let (rig, clock) = keyed_at(t).await;
    let a = assertion(|a| (a.iat, a.exp) = (t, t + 120)).sign(&assertion_key());
    let c = assertion(|a| (a.iat, a.exp) = (t + 130, t + 250)).sign(&assertion_key());
    let r = handled(&rig, &body("mcp", &["secrets"], Some(a.clone()))).await;
    assert_eq!(r["status"], "done", "A: {r}");
    clock.store(t + 151, Ordering::SeqCst);
    let r = handled(&rig, &body("mcp", &["secrets"], Some(c))).await;
    assert_eq!(r["status"], "done", "C: {r}");
    assert_eq!(rig.fetched(), 2);
    clock.store(t + 150, Ordering::SeqCst);
    let r = handled(&rig, &body("mcp", &["secrets"], Some(a))).await;
    assert_eq!(
        (r["status"].as_str(), r["reason"].as_str()),
        (Some("refused"), Some(UNVERIFIED)),
        "B: {r}"
    );
    assert_eq!(rig.fetched(), 2, "nothing fetched for B");
    assert_eq!(rig.delivered().len(), 2);
    assert!(rig.fx.mock.created().is_empty(), "no card asked");
}

#[tokio::test]
async fn a_replay_after_the_clock_steps_back_is_refused() {
    let t = now();
    let (rig, clock) = keyed_at(t).await;
    let a = assertion(|a| (a.iat, a.exp) = (t, t + 120)).sign(&assertion_key());
    let r = handled(&rig, &body("mcp", &["secrets"], Some(a.clone()))).await;
    assert_eq!(r["status"], "done", "{r}");
    // Another call far ahead evicts A's nonce; then the wall clock steps back inside A's window.
    clock.store(t + 200, Ordering::SeqCst);
    let c = assertion(|a| (a.iat, a.exp) = (t + 190, t + 300)).sign(&assertion_key());
    let r = handled(&rig, &body("mcp", &["secrets"], Some(c))).await;
    assert_eq!(r["status"], "done", "{r}");
    clock.store(t + 5, Ordering::SeqCst);
    let r = handled(&rig, &body("mcp", &["secrets"], Some(a))).await;
    assert_eq!(r["reason"], UNVERIFIED, "{r}");
    assert_eq!((rig.fetched(), rig.delivered().len()), (2, 2));
    assert!(rig.fx.mock.created().is_empty());
}

#[tokio::test]
async fn an_in_order_replay_inside_the_window_is_refused() {
    let t = now();
    let (rig, clock) = keyed_at(t).await;
    let a = assertion(|a| (a.iat, a.exp) = (t, t + 120)).sign(&assertion_key());
    let r = handled(&rig, &body("mcp", &["secrets"], Some(a.clone()))).await;
    assert_eq!(r["status"], "done", "{r}");
    clock.store(t + 10, Ordering::SeqCst);
    let r = handled(&rig, &body("mcp", &["secrets"], Some(a))).await;
    assert_eq!(r["reason"], UNVERIFIED, "{r}");
    assert_eq!((rig.fetched(), rig.delivered().len()), (1, 1));
    assert!(rig.fx.mock.created().is_empty());
}

// --- the broker's exec reply is exactly {"env":{"V":…}} -------------------------------------------------------------

#[tokio::test]
async fn any_other_broker_reply_shape_is_a_bad_reply() {
    let rig = Rig::new().await;
    for result in [
        json!({"V": CANARY}),
        json!({"env": {"W": CANARY}}),
        json!({"env": {"V": 7}}),
        json!({"env": {"V": ""}}),
        json!({"env": {"V": CANARY}, "extra": 1}),
        json!(null),
    ] {
        *rig.broker.mode.lock().unwrap() = BrokerMode::Raw(result.clone());
        let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
        assert_eq!(r.status, Status::Refused, "{result}");
        assert!(
            reason(&r).contains("broker_bad_reply"),
            "{result}: {}",
            reason(&r)
        );
        assert!(!r.to_json().to_string().contains(CANARY));
    }
    assert!(rig.delivered().is_empty());
}

// --- the route ----------------------------------------------------------------------------------------------------

async fn post(d: Option<&Deliverer>, b: Value) -> (u16, Value) {
    use http_body_util::BodyExt;
    let body = axum::body::Body::from(b.to_string());
    match route(d, body).await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice(&bytes).unwrap_or_default())
        }
        Err(e) => (
            e.status.as_u16(),
            json!({"code": e.code, "message": e.message}),
        ),
    }
}

#[tokio::test]
async fn the_route_is_503_when_the_feature_is_off() {
    let (status, v) = post(None, body("chat", &[], None)).await;
    assert_eq!(status, 503, "{v}");
    assert_eq!(v["code"], "secret_deliver_off");
}

#[tokio::test]
async fn the_route_refuses_a_value_shaped_body_with_400() {
    let rig = Rig::new().await;
    for extra in ["value", "secret", "password"] {
        let mut b = body("chat", &[], None);
        b[extra] = json!(CANARY);
        let (status, v) = post(Some(&rig.deliverer), b).await;
        assert_eq!(status, 400, "{extra}: {v}");
        assert!(
            !v.to_string().contains(CANARY),
            "the refusal does not echo it"
        );
    }
    let (status, _) = post(Some(&rig.deliverer), json!("not an object")).await;
    assert_eq!(status, 400);
    assert_eq!(rig.fetched(), 0);
}

#[tokio::test]
async fn the_route_delivers_with_a_valid_assertion_and_the_reply_has_no_value() {
    let rig = keyed().await;
    let a = assertion(|_| {}).sign(&assertion_key());
    let (status, v) = post(Some(&rig.deliverer), body("mcp", &["secrets"], Some(a))).await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["data"]["status"], "done", "{v}");
    assert_eq!(
        (
            v["data"]["secret_name"].as_str(),
            v["data"]["target"].as_str()
        ),
        (Some("CANARY_PSK"), Some("canary-vpn"))
    );
    assert!(!v.to_string().contains(CANARY));
    // And the card path answers pending_card through the same route.
    let (status, v) = post(Some(&rig.deliverer), body("chat", &[], None)).await;
    assert_eq!(
        (status, v["data"]["status"].as_str()),
        (200, Some("pending_card")),
        "{v}"
    );
}

// --- SD-R008: verdict SD-R006 findings -----------------------------------------------------------------------------

#[tokio::test]
async fn an_empty_caller_kind_is_refused_before_anything_happens() {
    let rig = Rig::new().await;
    for kind in ["", "  "] {
        let (status, v) = post(Some(&rig.deliverer), body(kind, &["secrets"], None)).await;
        assert_eq!(status, 400, "{kind:?}: {v}");
        assert!(
            rig.deliverer
                .handle(&body(kind, &["secrets"], None))
                .await
                .is_err(),
            "{kind:?}"
        );
    }
    assert_eq!(rig.fetched(), 0);
    assert!(rig.fx.mock.created().is_empty(), "no card was made");
    assert!(rig.delivered().is_empty());
}

#[tokio::test]
async fn an_unknown_target_reads_nothing_and_makes_no_card() {
    let rig = Rig::new().await;
    for caller in [mcp_secrets(), chat()] {
        let r = rig
            .deliverer
            .deliver(&Request {
                target: "clipboard".into(),
                ..request(caller)
            })
            .await;
        assert_eq!(r.status, Status::Refused, "{r:?}");
        assert!(reason(&r).contains("target"), "{}", reason(&r));
    }
    assert_eq!(rig.fetched(), 0);
    assert!(rig.fx.mock.created().is_empty(), "no card was made");
    assert!(rig.delivered().is_empty());
}

async fn get_targets(d: Option<&Deliverer>, method: &str) -> (u16, Value) {
    use http_body_util::BodyExt;
    match targets_route(d, method) {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice(&bytes).unwrap_or_default())
        }
        Err(e) => (
            e.status.as_u16(),
            json!({"code": e.code, "message": e.message}),
        ),
    }
}

#[tokio::test]
async fn the_targets_route_lists_ids_labels_and_kinds_and_only_for_get() {
    let rig = Rig::new().await;
    let (status, v) = get_targets(Some(&rig.deliverer), "GET").await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        v["data"],
        json!({"targets": [
            {"id": "vpn-vodafone-salerno-l2tp", "label": "Vodafone Salerno L2TP VPN on your Mac",
             "kind": "macos_vpn_shared_secret"},
            {"id": "canary-vpn", "label": "Canary item (test)", "kind": "macos_vpn_shared_secret_canary"},
        ]})
    );
    assert!(!v.to_string().contains("secret://"), "{v}");
    let (status, _) = get_targets(Some(&rig.deliverer), "POST").await;
    assert_eq!(status, 405);
    let (status, v) = get_targets(None, "GET").await;
    assert_eq!(
        (status, v["code"].as_str()),
        (503, Some("secret_deliver_off"))
    );
}

#[tokio::test]
async fn a_value_over_the_receivers_4096_bytes_never_leaves_lucina() {
    let rig = Rig::new().await;
    *rig.broker.mode.lock().unwrap() = BrokerMode::Value("v".repeat(4097));
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Refused, "{r:?}");
    assert_eq!(reason(&r), "the secret is too long for the Mac receiver");
    assert!(rig.delivered().is_empty(), "the receiver saw no deliver");
    // The limit itself is fine.
    *rig.broker.mode.lock().unwrap() = BrokerMode::Value("v".repeat(4096));
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Done, "{r:?}");
    assert_eq!(rig.delivered().len(), 1);
}

#[tokio::test]
async fn a_mac_that_does_not_answer_hello_is_refused_before_anything_is_read() {
    let rig = Rig::new().await;
    *rig.receiver.hello_error.lock().unwrap() = Some(RecvError::Timeout);
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Refused, "{r:?}");
    assert_eq!(reason(&r), "the Mac did not answer");
    assert_eq!(rig.fetched(), 0);
    assert!(rig.delivered().is_empty());
}

const VPN_UNVERIFIABLE: &str =
    "written; macOS lets only its VPN tools read it, so connecting the VPN is the proof";

fn vpn_request() -> Request {
    Request {
        name: "VODAFONE_SALERNO_L2TP_PSK".into(),
        target: "vpn-vodafone-salerno-l2tp".into(),
        ..request(mcp_secrets())
    }
}

#[tokio::test]
async fn the_real_vpn_target_is_done_written_but_not_verified() {
    let rig = Rig::new().await;
    *rig.receiver.deliver_result.lock().unwrap() = Ok(false);
    let r = rig.deliverer.deliver(&vpn_request()).await;
    assert_eq!(r.status, Status::Done, "{r:?}");
    assert_eq!(r.verified, Some(false));
    assert_eq!(reason(&r), VPN_UNVERIFIABLE);
    assert_eq!(rig.delivered().len(), 1);
    let t = rig.timeline_text();
    assert!(t.contains("written, not verified"), "{t}");
    assert!(!t.contains(CANARY), "{t}");
    // A verified write to it is still plain done and verified.
    *rig.receiver.deliver_result.lock().unwrap() = Ok(true);
    let r = rig.deliverer.deliver(&vpn_request()).await;
    assert_eq!((r.status, r.verified), (Status::Done, Some(true)), "{r:?}");
    assert!(rig.timeline_text().contains("done, verified"));
}

#[tokio::test]
async fn the_canary_target_still_needs_its_verification() {
    let rig = Rig::new().await;
    *rig.receiver.deliver_result.lock().unwrap() = Ok(false);
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Refused, "{r:?}");
    assert_eq!(reason(&r), "the Mac could not verify what it wrote");
    assert_eq!(r.verified, None);
}

#[tokio::test]
async fn a_deadline_hit_before_the_deliver_sends_nothing() {
    let mut rig = Rig::new().await;
    rig.deliverer.set_deadline(Duration::from_millis(300));
    *rig.receiver.hello_delay.lock().unwrap() = Duration::from_secs(5);
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    assert_eq!(r.status, Status::Refused, "{r:?}");
    assert!(reason(&r).contains("took too long"), "{}", reason(&r));
    assert_eq!(rig.fetched(), 0);
    assert!(rig.delivered().is_empty());
    assert_eq!(rig.entries(), 1);
}

#[tokio::test]
async fn a_deadline_hit_during_the_deliver_says_the_mac_may_or_may_not_have_it() {
    let mut rig = Rig::new().await;
    rig.deliverer.set_deadline(Duration::from_millis(300));
    *rig.receiver.deliver_delay.lock().unwrap() = Duration::from_secs(5);
    let r = rig.deliverer.deliver(&request(mcp_secrets())).await;
    let late = "the Mac did not answer in time; it may or may not have the new secret";
    assert_eq!((r.status, reason(&r).as_str()), (Status::Refused, late));
    assert_eq!(r.verified, None);
    assert_eq!(rig.delivered().len(), 1, "the deliver had started");
    let t = rig.timeline_text();
    assert!(t.contains(late), "{t}");
    assert!(!t.contains(CANARY));
}

#[test]
fn the_whole_run_has_a_90_second_deadline_under_the_chat_timeout() {
    assert_eq!(RUN_DEADLINE, Duration::from_secs(90));
}
