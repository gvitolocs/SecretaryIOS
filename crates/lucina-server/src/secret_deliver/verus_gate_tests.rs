//! Differential test: the shipped `Deliverer` (`run` and `go`, and `authenticate` with its nonce cache) against a
//! plain-Rust copy of the Verus kernel `verification/verus/secret_deliver_gate.rs` (its exec part: `gate_exec`,
//! `auth_exec`).
//!
//! The shipped side runs for real with the fakes of flow_tests.rs (a broker socket, a tailnet, a Mac receiver, the
//! approvals mock) over a generated grid of scenarios: the target, the ref, the caller, the config's card flag, owner
//! approvals, the card's answer, each device online and proving itself, the Mac's hello and console, the broker's
//! answer and the value's length, the receiver's deliver and check, a slow Mac under a short deadline. The kernel gets
//! the same scenario as observations; the shipped run's (fetched?, sent?, reply) must be the kernel's. For
//! `authenticate`: (accepted?, the caller's kind, its capabilities) and the nonce cache after each call, over calls with
//! and without assertions, good and broken ones, replays, and cache entries planted at the edges of `now`.
//!
//! The same samples run against copies of the kernel with one bug planted each. Every bug must be caught: a grid that
//! misses one would pass a broken gate too. The outcomes the grid must reach are listed, or it never exercised them.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use lucina_approvals::testing::GrantSpec;
use lucina_assertion::ring::signature::{Ed25519KeyPair, KeyPair};
use lucina_assertion::Assertion;
use lucina_secrets::SecretRef;
use serde_json::Value;

use super::config;
use super::decide::{self, Console};
use super::flow_tests::{
    assertion, assertion_key, chat, mcp_notes, mcp_secrets, now, BrokerMode, Rig, CANARY,
    IPHONE_ID, IPHONE_IP, JUNO_ID, JUNO_IP, MAC_ID,
};
use super::receiver::RecvError;
use super::{
    Caller, Deliverer, Deps, Reply, Request, Status, LATE_AFTER_SEND, MAX_VALUE_BYTES, RUN_DEADLINE,
};

/// The kernel's exec part. `GateBug` and `AuthBug` plant one fault at a time.
mod kernel {
    pub const MAX_VALUE_BYTES: usize = 4096;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum CardState {
        None,
        Approved,
        WrongRequest,
        Expired,
        Replayed,
        Denied,
        Waiting,
        Unavailable,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
    pub enum CardWhy {
        CardNeeded,
        WrongRequest,
        Expired,
        Replayed,
        Denied,
        Unavailable,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Approval {
        Go,
        Wait,
        Stop(CardWhy),
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Dev {
        pub online: bool,
        pub proven: bool,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Console {
        Unlocked,
        Locked,
        NoUser,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum ConsoleVerdict {
        Go,
        Locked,
        NoUser,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Resolved {
        One,
        NotAllowed,
        Ambiguous,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Hello {
        Answered(Console),
        Failed,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Wrote {
        Verified,
        Unverified,
        Failed,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Phase {
        Presence,
        MacHello,
        Fetch,
        Deliver,
        Check,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
    pub enum Why {
        NotListed,
        NotAllowed,
        Ambiguous,
        NoApprovals,
        Card(CardWhy),
        TailnetDown,
        Absent,
        MacOff,
        MacHello,
        Locked,
        NoUser,
        FetchFailed,
        Empty,
        TooLong,
        NotVerified,
        WriteFailed,
        Unchecked,
        TooSlow,
        Late,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
    pub enum Reply {
        Done(bool),
        Pending,
        Refused(Why),
    }

    #[derive(Clone, Debug)]
    pub struct Obs {
        pub target_listed: bool,
        pub resolved: Resolved,
        pub needs_card: bool,
        pub approvals: bool,
        pub card: CardState,
        pub tailnet: bool,
        pub devices: Vec<Dev>,
        pub mac_on: bool,
        pub hello: Hello,
        pub fetched_ok: bool,
        pub value_len: usize,
        pub unreadable: bool,
        pub wrote: Wrote,
        pub checked: bool,
        pub deadline: Option<Phase>,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Outcome {
        pub fetched: bool,
        pub sent: bool,
        pub reply: Reply,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum GateBug {
        None,
        /// The two refusals of resolve_ref swap their reasons.
        RefReasonSwap,
        /// An ambiguous name goes ahead.
        AmbiguousGoes,
        /// A card caller goes on without owner approvals.
        NoApprovalsGoes,
        /// An open card goes ahead.
        WaitGoes,
        /// The value is read while the card is still open.
        PendingFetches,
        /// Presence is decided after the fetch.
        PresenceAfterFetch,
        /// The Mac's console is checked after the fetch.
        ConsoleAfterFetch,
        /// A Mac off the tailnet is not a refusal (another device was present).
        MacOffIgnored,
        /// A Mac whose hello failed goes ahead.
        HelloFailGoes,
        /// A locked Mac goes ahead.
        LockedGoes,
        /// The size is checked after the deliver started.
        SizeAfterSend,
        /// A value of exactly 4096 bytes is refused.
        LimitOffByOne,
        /// No deadline.
        DeadlineIgnored,
        /// A deadline before the deliver says "may or may not have".
        EarlySaysMaybe,
        /// A deadline during the deliver says "nothing was sent".
        LateSaysNothingSent,
        /// A deadline during the deliver is counted as nothing sent.
        DeliverDeadlineUnsent,
        /// An unverified write is done, whatever the kind.
        UnverifiedAccepted,
        /// The unreadable VPN kind must verify too.
        UnreadableIgnored,
        /// A failed deliver goes on to the check.
        WriteErrorGoes,
        /// `verified` is always true.
        VerifiedAlways,
        /// A failed check is done.
        CheckIgnored,
    }

    pub const GATE_BUGS: &[GateBug] = &[
        GateBug::RefReasonSwap,
        GateBug::AmbiguousGoes,
        GateBug::NoApprovalsGoes,
        GateBug::WaitGoes,
        GateBug::PendingFetches,
        GateBug::PresenceAfterFetch,
        GateBug::ConsoleAfterFetch,
        GateBug::MacOffIgnored,
        GateBug::HelloFailGoes,
        GateBug::LockedGoes,
        GateBug::SizeAfterSend,
        GateBug::LimitOffByOne,
        GateBug::DeadlineIgnored,
        GateBug::EarlySaysMaybe,
        GateBug::LateSaysNothingSent,
        GateBug::DeliverDeadlineUnsent,
        GateBug::UnverifiedAccepted,
        GateBug::UnreadableIgnored,
        GateBug::WriteErrorGoes,
        GateBug::VerifiedAlways,
        GateBug::CheckIgnored,
    ];

    pub fn approval(needs_card: bool, card: CardState) -> Approval {
        match card {
            CardState::Approved => Approval::Go,
            CardState::None if needs_card => Approval::Stop(CardWhy::CardNeeded),
            CardState::None => Approval::Go,
            CardState::Waiting => Approval::Wait,
            CardState::WrongRequest => Approval::Stop(CardWhy::WrongRequest),
            CardState::Expired => Approval::Stop(CardWhy::Expired),
            CardState::Replayed => Approval::Stop(CardWhy::Replayed),
            CardState::Denied => Approval::Stop(CardWhy::Denied),
            CardState::Unavailable => Approval::Stop(CardWhy::Unavailable),
        }
    }

    fn presence(devs: &[Dev]) -> bool {
        let mut i = 0;
        while i < devs.len() {
            if devs[i].online && devs[i].proven {
                return true;
            }
            i += 1;
        }
        false
    }

    fn console(c: Console) -> ConsoleVerdict {
        match c {
            Console::Unlocked => ConsoleVerdict::Go,
            Console::Locked => ConsoleVerdict::Locked,
            Console::NoUser => ConsoleVerdict::NoUser,
        }
    }

    fn ended(fetched: bool, sent: bool, why: Why) -> Outcome {
        Outcome {
            fetched,
            sent,
            reply: Reply::Refused(why),
        }
    }

    /// `gate_exec`.
    pub fn gate(o: &Obs, bug: GateBug) -> Outcome {
        use GateBug as B;
        let fires = |p: Phase| bug != B::DeadlineIgnored && o.deadline == Some(p);
        let early = if bug == B::EarlySaysMaybe {
            Why::Late
        } else {
            Why::TooSlow
        };
        let late = if bug == B::LateSaysNothingSent {
            Why::TooSlow
        } else {
            Why::Late
        };
        if !o.target_listed {
            return ended(false, false, Why::NotListed);
        }
        match o.resolved {
            Resolved::One => {}
            Resolved::NotAllowed if bug == B::RefReasonSwap => {
                return ended(false, false, Why::Ambiguous)
            }
            Resolved::NotAllowed => return ended(false, false, Why::NotAllowed),
            Resolved::Ambiguous if bug == B::AmbiguousGoes => {}
            Resolved::Ambiguous if bug == B::RefReasonSwap => {
                return ended(false, false, Why::NotAllowed)
            }
            Resolved::Ambiguous => return ended(false, false, Why::Ambiguous),
        }
        if o.needs_card && !o.approvals && bug != B::NoApprovalsGoes {
            return ended(false, false, Why::NoApprovals);
        }
        let card = if o.needs_card {
            o.card
        } else {
            CardState::None
        };
        match approval(o.needs_card, card) {
            Approval::Go => {}
            Approval::Wait if bug == B::WaitGoes => {}
            Approval::Wait => {
                return Outcome {
                    fetched: bug == B::PendingFetches,
                    sent: false,
                    reply: Reply::Pending,
                }
            }
            Approval::Stop(w) => return ended(false, false, Why::Card(w)),
        }
        if fires(Phase::Presence) {
            return ended(false, false, early);
        }
        if !o.tailnet {
            return ended(false, false, Why::TailnetDown);
        }
        if !presence(&o.devices) {
            return ended(bug == B::PresenceAfterFetch, false, Why::Absent);
        }
        if fires(Phase::MacHello) {
            return ended(false, false, early);
        }
        if !o.mac_on && bug != B::MacOffIgnored {
            return ended(false, false, Why::MacOff);
        }
        match o.hello {
            Hello::Failed if bug == B::HelloFailGoes => {}
            Hello::Failed => return ended(false, false, Why::MacHello),
            Hello::Answered(c) => match console(c) {
                ConsoleVerdict::Go => {}
                ConsoleVerdict::Locked if bug == B::LockedGoes => {}
                ConsoleVerdict::Locked => {
                    return ended(bug == B::ConsoleAfterFetch, false, Why::Locked)
                }
                ConsoleVerdict::NoUser => {
                    return ended(bug == B::ConsoleAfterFetch, false, Why::NoUser)
                }
            },
        }
        if fires(Phase::Fetch) {
            return ended(true, false, early);
        }
        if !o.fetched_ok {
            return ended(true, false, Why::FetchFailed);
        }
        if o.value_len == 0 {
            return ended(true, false, Why::Empty);
        }
        let too_long = if bug == B::LimitOffByOne {
            o.value_len >= MAX_VALUE_BYTES
        } else {
            o.value_len > MAX_VALUE_BYTES
        };
        if too_long {
            return ended(true, bug == B::SizeAfterSend, Why::TooLong);
        }
        if fires(Phase::Deliver) {
            return ended(true, bug != B::DeliverDeadlineUnsent, late);
        }
        match o.wrote {
            Wrote::Verified => {}
            Wrote::Unverified if bug == B::UnverifiedAccepted => {}
            Wrote::Unverified if !o.unreadable || bug == B::UnreadableIgnored => {
                return ended(true, true, Why::NotVerified)
            }
            Wrote::Unverified => {}
            Wrote::Failed if bug == B::WriteErrorGoes => {}
            Wrote::Failed => return ended(true, true, Why::WriteFailed),
        }
        let verified = o.wrote == Wrote::Verified || bug == B::VerifiedAlways;
        if fires(Phase::Check) {
            return ended(true, true, late);
        }
        if o.checked || bug == B::CheckIgnored {
            Outcome {
                fetched: true,
                sent: true,
                reply: Reply::Done(verified),
            }
        } else {
            ended(true, true, Why::Unchecked)
        }
    }

    // ---------------------------------------------------------------- authenticate

    #[derive(Clone, Debug)]
    pub struct Signed {
        pub caps: Vec<String>,
        pub name: String,
        pub target: String,
        pub project: Option<String>,
        pub environment: Option<String>,
        pub path: Option<String>,
        pub nonce: u128,
        pub exp: i64,
    }

    #[derive(Clone, Debug)]
    pub struct Ask {
        pub kind: String,
        pub name: String,
        pub target: String,
        pub project: Option<String>,
        pub environment: Option<String>,
        pub path: Option<String>,
        pub assertion: bool,
        pub key: bool,
        pub verified: Option<Signed>,
        pub now: i64,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
    pub struct Entry {
        pub nonce: u128,
        pub until: i128,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Who {
        Mcp,
        Chat,
        Telegram,
        Web,
        Service,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum AuthBug {
        None,
        /// A body that claims `mcp` without an assertion is a plain caller.
        BodyMcpAccepted,
        /// `MCP` is refused like `mcp`.
        KindCaseFold,
        /// `telegram` and `web` become `service`.
        KindsCollapse,
        /// No key configured, the assertion is still believed.
        NoKeyAccepted,
        /// A verify error is not a refusal.
        VerifyIgnored,
        NameUnchecked,
        TargetUnchecked,
        ProjectUnchecked,
        EnvironmentUnchecked,
        PathUnchecked,
        /// No replay check.
        NoReplayCheck,
        /// retain drops an entry whose until is now.
        RetainStrict,
        /// Nothing is ever dropped from the cache.
        NoRetain,
        /// The entry is kept until exp, without the skew.
        UntilNoSkew,
        /// The assertion's capabilities are dropped.
        CapsDropped,
    }

    pub const AUTH_BUGS: &[AuthBug] = &[
        AuthBug::BodyMcpAccepted,
        AuthBug::KindCaseFold,
        AuthBug::KindsCollapse,
        AuthBug::NoKeyAccepted,
        AuthBug::VerifyIgnored,
        AuthBug::NameUnchecked,
        AuthBug::TargetUnchecked,
        AuthBug::ProjectUnchecked,
        AuthBug::EnvironmentUnchecked,
        AuthBug::PathUnchecked,
        AuthBug::NoReplayCheck,
        AuthBug::RetainStrict,
        AuthBug::NoRetain,
        AuthBug::UntilNoSkew,
        AuthBug::CapsDropped,
    ];

    fn no() -> (bool, Who, Vec<String>) {
        (false, Who::Service, Vec::new())
    }

    /// `auth_exec`: (ok, the caller's kind, its capabilities); `seen` is the cache, changed as the call changes it.
    pub fn auth(q: &Ask, seen: &mut Vec<Entry>, bug: AuthBug) -> (bool, Who, Vec<String>) {
        use AuthBug as B;
        if !q.assertion {
            let mcp = if bug == B::KindCaseFold {
                q.kind.eq_ignore_ascii_case("mcp")
            } else {
                q.kind == "mcp"
            };
            if mcp && bug != B::BodyMcpAccepted {
                return no();
            }
            let collapse = bug == B::KindsCollapse;
            let who = match q.kind.as_str() {
                "chat" => Who::Chat,
                "telegram" if !collapse => Who::Telegram,
                "web" if !collapse => Who::Web,
                _ => Who::Service,
            };
            return (true, who, Vec::new());
        }
        if !q.key && bug != B::NoKeyAccepted {
            return no();
        }
        let Some(a) = &q.verified else {
            if bug == B::VerifyIgnored {
                return (true, Who::Mcp, Vec::new());
            }
            return no();
        };
        let same = (a.name == q.name || bug == B::NameUnchecked)
            && (a.target == q.target || bug == B::TargetUnchecked)
            && (a.project == q.project || bug == B::ProjectUnchecked)
            && (a.environment == q.environment || bug == B::EnvironmentUnchecked)
            && (a.path == q.path || bug == B::PathUnchecked);
        if !same {
            return no();
        }
        let now = q.now as i128;
        if bug != B::NoRetain {
            seen.retain(|e| {
                if bug == B::RetainStrict {
                    e.until > now
                } else {
                    e.until >= now
                }
            });
        }
        let held = seen.iter().any(|e| e.nonce == a.nonce);
        if held && bug != B::NoReplayCheck {
            return no();
        }
        let skew = if bug == B::UntilNoSkew { 0 } else { 30 };
        seen.push(Entry {
            nonce: a.nonce,
            until: a.exp as i128 + skew,
        });
        let caps = if bug == B::CapsDropped {
            Vec::new()
        } else {
            a.caps.clone()
        };
        (true, Who::Mcp, caps)
    }

    /// `decide::card_needed` on the bytes of the caller kind.
    pub fn card_needed(who: Who, caps: &[String], flag: bool) -> bool {
        !(who == Who::Mcp && caps.iter().any(|c| c == "secrets") && !flag)
    }
}

use kernel::{AuthBug, GateBug};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }

    fn pick<T: Clone>(&mut self, v: &[T]) -> T {
        v[self.below(v.len())].clone()
    }
}

// ---------------------------------------------------------------- the gate

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tgt {
    Canary,
    Vpn,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Asker {
    McpSecrets,
    McpNotes,
    Chat,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CardMode {
    Open,
    Approve,
    Deny,
    Expire,
    WrongPayload,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fetch {
    Value,
    Refused,
    Long,
    Limit,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Write {
    Verified,
    Unverified,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Slow {
    No,
    Hello,
    Deliver,
}

/// One scenario: what the fakes will answer.
#[derive(Clone, Copy, Debug)]
struct Scenario {
    target: Tgt,
    right_name: bool,
    /// The config lists a second ref with the same key in another project.
    ambiguous: bool,
    asker: Asker,
    /// `[cards] "mcp+secrets"`.
    flag: bool,
    approvals: bool,
    card: CardMode,
    /// mac, iphone, juno.
    online: [bool; 3],
    /// iphone, juno answer the ping.
    pong: [bool; 2],
    hello_fails: bool,
    console: Console,
    fetch: Fetch,
    write: Write,
    present: bool,
    slow: Slow,
}

const BASE: Scenario = Scenario {
    target: Tgt::Canary,
    right_name: true,
    ambiguous: false,
    asker: Asker::McpSecrets,
    flag: false,
    approvals: true,
    card: CardMode::Approve,
    online: [true; 3],
    pong: [true; 2],
    hello_fails: false,
    console: Console::Unlocked,
    fetch: Fetch::Value,
    write: Write::Verified,
    present: true,
    slow: Slow::No,
};

/// The base, every dimension changed alone, the combinations the single changes cannot reach, and random ones.
fn scenarios() -> Vec<Scenario> {
    let mut out = vec![BASE];
    let b = BASE;
    for target in [Tgt::Vpn, Tgt::Unknown] {
        out.push(Scenario { target, ..b });
    }
    out.push(Scenario {
        right_name: false,
        ..b
    });
    out.push(Scenario {
        ambiguous: true,
        ..b
    });
    out.push(Scenario { flag: true, ..b });
    for asker in [Asker::McpNotes, Asker::Chat] {
        for approvals in [true, false] {
            for card in [
                CardMode::Open,
                CardMode::Approve,
                CardMode::Deny,
                CardMode::Expire,
                CardMode::WrongPayload,
            ] {
                out.push(Scenario {
                    asker,
                    approvals,
                    card,
                    ..b
                });
            }
        }
    }
    for i in 0..3 {
        let mut s = b;
        s.online[i] = false;
        out.push(s);
    }
    for i in 0..2 {
        let mut s = b;
        s.pong[i] = false;
        out.push(s);
    }
    out.push(Scenario {
        online: [false; 3],
        ..b
    });
    out.push(Scenario {
        hello_fails: true,
        pong: [false; 2],
        ..b
    });
    out.push(Scenario {
        online: [false, true, false],
        ..b
    });
    out.push(Scenario {
        hello_fails: true,
        ..b
    });
    for console in [Console::Locked, Console::NoUser] {
        out.push(Scenario { console, ..b });
    }
    for fetch in [Fetch::Refused, Fetch::Long, Fetch::Limit] {
        out.push(Scenario { fetch, ..b });
    }
    for target in [Tgt::Canary, Tgt::Vpn] {
        for write in [Write::Verified, Write::Unverified, Write::Failed] {
            for present in [true, false] {
                out.push(Scenario {
                    target,
                    write,
                    present,
                    ..b
                });
            }
        }
    }
    for slow in [Slow::Hello, Slow::Deliver] {
        out.push(Scenario { slow, ..b });
        out.push(Scenario {
            slow,
            online: [false, true, true],
            ..b
        });
    }
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    // Each gate fails rarely, so that a good share of the random runs reach the fetch and the deliver.
    for _ in 0..260 {
        out.push(Scenario {
            target: rng.pick(&[Tgt::Canary, Tgt::Canary, Tgt::Vpn, Tgt::Vpn, Tgt::Unknown]),
            right_name: rng.below(10) != 0,
            ambiguous: rng.below(12) == 0,
            asker: rng.pick(&[
                Asker::McpSecrets,
                Asker::McpSecrets,
                Asker::McpNotes,
                Asker::Chat,
            ]),
            flag: rng.below(6) == 0,
            approvals: rng.below(8) != 0,
            card: rng.pick(&[
                CardMode::Open,
                CardMode::Approve,
                CardMode::Approve,
                CardMode::Deny,
                CardMode::Expire,
                CardMode::WrongPayload,
            ]),
            online: [rng.below(8) != 0, rng.below(3) != 0, rng.below(3) != 0],
            pong: [rng.below(3) != 0, rng.below(3) != 0],
            hello_fails: rng.below(10) == 0,
            console: rng.pick(&[
                Console::Unlocked,
                Console::Unlocked,
                Console::Unlocked,
                Console::Unlocked,
                Console::Locked,
                Console::NoUser,
            ]),
            fetch: rng.pick(&[
                Fetch::Value,
                Fetch::Value,
                Fetch::Refused,
                Fetch::Long,
                Fetch::Limit,
            ]),
            write: rng.pick(&[
                Write::Verified,
                Write::Verified,
                Write::Unverified,
                Write::Failed,
            ]),
            present: rng.below(6) != 0,
            slow: if rng.below(14) == 0 {
                rng.pick(&[Slow::Hello, Slow::Deliver])
            } else {
                Slow::No
            },
        });
    }
    out
}

fn caller_of(a: Asker) -> Caller {
    match a {
        Asker::McpSecrets => mcp_secrets(),
        Asker::McpNotes => mcp_notes(),
        Asker::Chat => chat(),
    }
}

fn request_of(s: &Scenario) -> Request {
    let (target, key) = match s.target {
        Tgt::Canary => ("canary-vpn", "CANARY_PSK"),
        Tgt::Vpn => ("vpn-vodafone-salerno-l2tp", "VODAFONE_SALERNO_L2TP_PSK"),
        Tgt::Unknown => ("not-on-the-list", "CANARY_PSK"),
    };
    Request {
        name: if s.right_name { key } else { "OTHER_PSK" }.into(),
        project: None,
        environment: None,
        path: None,
        target: target.into(),
        caller: caller_of(s.asker),
    }
}

/// The scenario as the kernel's observations; `card` is what the card came to by this call.
fn observe(s: &Scenario, card: kernel::CardState) -> kernel::Obs {
    use kernel::{Dev, Hello, Phase, Resolved, Wrote};
    let caller = caller_of(s.asker);
    kernel::Obs {
        target_listed: s.target != Tgt::Unknown,
        resolved: if !s.right_name {
            Resolved::NotAllowed
        } else if s.ambiguous {
            Resolved::Ambiguous
        } else {
            Resolved::One
        },
        needs_card: decide::card_needed(&caller.kind, &caller.capabilities, s.flag),
        approvals: s.approvals,
        card,
        tailnet: true,
        devices: vec![
            Dev {
                online: s.online[0],
                proven: s.online[0] && !s.hello_fails,
            },
            Dev {
                online: s.online[1],
                proven: s.online[1] && s.pong[0],
            },
            Dev {
                online: s.online[2],
                proven: s.online[2] && s.pong[1],
            },
        ],
        mac_on: s.online[0],
        hello: if s.hello_fails {
            Hello::Failed
        } else {
            Hello::Answered(match s.console {
                Console::Unlocked => kernel::Console::Unlocked,
                Console::Locked => kernel::Console::Locked,
                Console::NoUser => kernel::Console::NoUser,
            })
        },
        fetched_ok: s.fetch != Fetch::Refused,
        value_len: match s.fetch {
            Fetch::Value => CANARY.len(),
            Fetch::Refused => 0,
            Fetch::Long => 4097,
            Fetch::Limit => 4096,
        },
        unreadable: s.target == Tgt::Vpn,
        wrote: match s.write {
            Write::Verified => Wrote::Verified,
            Write::Unverified => Wrote::Unverified,
            Write::Failed => Wrote::Failed,
        },
        checked: s.present,
        // A slow hello is first awaited by presence when the Mac is online (it is the first device); a Mac that is
        // off is never greeted. A slow deliver is awaited by the deliver.
        deadline: match s.slow {
            Slow::No => None,
            Slow::Hello => s.online[0].then_some(Phase::Presence),
            Slow::Deliver => Some(Phase::Deliver),
        },
    }
}

/// The code's reason texts, back to the kernel's reasons.
fn why_of(reason: &str) -> kernel::Why {
    use kernel::{CardWhy, Why};
    match reason {
        "that target is not on the owner's list" => Why::NotListed,
        "that is not one of the secrets this target may receive" => Why::NotAllowed,
        "that name is in more than one project: name the project" => Why::Ambiguous,
        "owner approvals are not configured here, so a card cannot be asked" => Why::NoApprovals,
        "a card is needed" => Why::Card(CardWhy::CardNeeded),
        "the approval was for another request" => Why::Card(CardWhy::WrongRequest),
        "the card expired" => Why::Card(CardWhy::Expired),
        "that card was already used" => Why::Card(CardWhy::Replayed),
        "Giuseppe said no" => Why::Card(CardWhy::Denied),
        "the approval service is unreachable" => Why::Card(CardWhy::Unavailable),
        "I can't tell whether you are around: Tailscale did not answer" => Why::TailnetDown,
        "none of your devices is online and proving itself right now" => Why::Absent,
        "your Mac is not on the tailnet right now" => Why::MacOff,
        // The injected hello error is RecvError::Timeout.
        "the Mac did not answer" => Why::MacHello,
        "your Mac is locked" => Why::Locked,
        "nobody is logged in on your Mac" => Why::NoUser,
        // The injected broker error is `not_found`.
        "that secret does not exist in the secret store" => Why::FetchFailed,
        "the secret store returned a value the Mac receiver cannot take" => Why::Empty,
        "the secret is too long for the Mac receiver" => Why::TooLong,
        "the Mac could not verify what it wrote" => Why::NotVerified,
        // The injected deliver error is Refused("keychain_error").
        "the Mac keychain refused the write" => Why::WriteFailed,
        "the secret was sent but could not be checked on the Mac" => Why::Unchecked,
        "it took too long; nothing was sent to your Mac" => Why::TooSlow,
        r if r == LATE_AFTER_SEND => Why::Late,
        other => panic!("a reason the kernel does not know: {other:?}"),
    }
}

fn reply_of(r: &Reply) -> kernel::Reply {
    match r.status {
        Status::Done => kernel::Reply::Done(r.verified.expect("done says whether it verified")),
        Status::PendingCard => kernel::Reply::Pending,
        Status::Refused => kernel::Reply::Refused(why_of(r.reason.as_deref().unwrap_or(""))),
    }
}

async fn shipped(d: &Deliverer, rig: &Rig, req: &Request) -> (kernel::Outcome, Reply) {
    let calls = rig.broker.calls.load(Ordering::SeqCst);
    let sent = rig.receiver.delivered.lock().unwrap().len();
    let r = d.deliver(req).await;
    let out = kernel::Outcome {
        fetched: rig.broker.calls.load(Ordering::SeqCst) > calls,
        sent: rig.receiver.delivered.lock().unwrap().len() > sent,
        reply: reply_of(&r),
    };
    (out, r)
}

/// Run one scenario on the shipped Deliverer: one call, and a second one after the owner answers an open card.
async fn run(s: &Scenario) -> Vec<(kernel::Obs, kernel::Outcome)> {
    let rig = Rig::new().await;
    let mut cfg = config::parse(config::EXAMPLE).unwrap();
    cfg.mcp_secrets_needs_card = s.flag;
    if s.ambiguous {
        for t in cfg.targets.iter_mut() {
            let key = t.allowed[0].key.clone();
            t.allowed
                .push(SecretRef::parse(&format!("secret://work/prod#{key}")).unwrap());
        }
    }
    let mut d = Deliverer::new(Deps {
        cfg,
        tailnet: rig.tailnet.clone(),
        receiver: rig.receiver.clone(),
        approvals: s.approvals.then(|| Arc::new(rig.fx.approvals())),
        timeline: rig.timeline.clone(),
        broker_socket: rig.dir.path().join("broker.sock"),
        token_file: Some(rig.dir.path().join("token")),
        card_wait: Duration::from_millis(30),
    });
    for (id, on) in [
        (MAC_ID, s.online[0]),
        (IPHONE_ID, s.online[1]),
        (JUNO_ID, s.online[2]),
    ] {
        rig.tailnet.set_online(id, on);
    }
    {
        let mut pongs = rig.tailnet.pongs.lock().unwrap();
        pongs.clear();
        if s.pong[0] {
            pongs.insert(IPHONE_IP.into());
        }
        if s.pong[1] {
            pongs.insert(JUNO_IP.into());
        }
    }
    *rig.receiver.console.lock().unwrap() = s.console;
    *rig.receiver.hello_error.lock().unwrap() = s.hello_fails.then_some(RecvError::Timeout);
    *rig.receiver.deliver_result.lock().unwrap() = match s.write {
        Write::Verified => Ok(true),
        Write::Unverified => Ok(false),
        Write::Failed => Err(RecvError::Refused("keychain_error".into())),
    };
    *rig.receiver.present.lock().unwrap() = s.present;
    *rig.broker.mode.lock().unwrap() = match s.fetch {
        Fetch::Value => BrokerMode::Value(CANARY.into()),
        Fetch::Refused => BrokerMode::Error {
            code: "not_found",
            message: "no such secret".into(),
        },
        Fetch::Long => BrokerMode::Value("v".repeat(4097)),
        Fetch::Limit => BrokerMode::Value("v".repeat(4096)),
    };
    match s.slow {
        Slow::No => {}
        Slow::Hello => *rig.receiver.hello_delay.lock().unwrap() = Duration::from_secs(5),
        Slow::Deliver => *rig.receiver.deliver_delay.lock().unwrap() = Duration::from_secs(5),
    }
    if s.slow != Slow::No {
        d.set_deadline(Duration::from_millis(300));
    }

    let req = request_of(s);
    let mut out = Vec::new();
    let first_card = if s.approvals {
        kernel::CardState::Waiting
    } else {
        kernel::CardState::None
    };
    let (first, reply) = shipped(&d, &rig, &req).await;
    out.push((observe(s, first_card), first));
    if let (Status::PendingCard, Some(id)) = (reply.status, reply.card_id.as_deref()) {
        let card = match s.card {
            CardMode::Open => kernel::CardState::Waiting,
            CardMode::Approve => {
                rig.fx.mock.approve(id);
                kernel::CardState::Approved
            }
            CardMode::Deny => {
                rig.fx.mock.deny(id);
                kernel::CardState::Denied
            }
            CardMode::Expire => {
                rig.fx.mock.expire(id);
                kernel::CardState::Expired
            }
            CardMode::WrongPayload => {
                rig.fx.mock.approve_with(
                    id,
                    &GrantSpec {
                        payload_hash: Some("sha256:00ff".into()),
                        ..Default::default()
                    },
                );
                kernel::CardState::WrongRequest
            }
        };
        let (second, _) = shipped(&d, &rig, &req).await;
        out.push((observe(s, card), second));
    }
    out
}

fn gate_differ(samples: &[(kernel::Obs, kernel::Outcome)], bug: GateBug) -> usize {
    samples
        .iter()
        .filter(|(o, real)| kernel::gate(o, bug) != *real)
        .count()
}

#[tokio::test]
async fn the_shipped_gate_order_is_the_kernel_and_every_planted_bug_bites() {
    let mut samples = Vec::new();
    for s in scenarios() {
        samples.extend(run(&s).await);
    }
    let wrong: Vec<_> = samples
        .iter()
        .filter(|(o, real)| kernel::gate(o, GateBug::None) != *real)
        .take(5)
        .map(|(o, real)| {
            format!(
                "{o:?}\n  code {real:?}\n  kernel {:?}",
                kernel::gate(o, GateBug::None)
            )
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "the code differs from the kernel:\n{}",
        wrong.join("\n")
    );

    // The grid reaches every outcome the fakes can produce.
    use kernel::{CardWhy, Reply as R, Why};
    let seen: std::collections::HashSet<R> = samples.iter().map(|(_, r)| r.reply).collect();
    for want in [
        R::Done(true),
        R::Done(false),
        R::Pending,
        R::Refused(Why::NotListed),
        R::Refused(Why::NotAllowed),
        R::Refused(Why::Ambiguous),
        R::Refused(Why::NoApprovals),
        R::Refused(Why::Card(CardWhy::WrongRequest)),
        R::Refused(Why::Card(CardWhy::Expired)),
        R::Refused(Why::Card(CardWhy::Denied)),
        R::Refused(Why::Absent),
        R::Refused(Why::MacOff),
        R::Refused(Why::MacHello),
        R::Refused(Why::Locked),
        R::Refused(Why::NoUser),
        R::Refused(Why::FetchFailed),
        R::Refused(Why::TooLong),
        R::Refused(Why::NotVerified),
        R::Refused(Why::WriteFailed),
        R::Refused(Why::Unchecked),
        R::Refused(Why::TooSlow),
        R::Refused(Why::Late),
    ] {
        assert!(seen.contains(&want), "the grid never reached {want:?}");
    }
    let fetched = samples.iter().filter(|(_, r)| r.fetched).count();
    let sent = samples.iter().filter(|(_, r)| r.sent).count();
    assert!(
        fetched > 50 && samples.len() - fetched > 50 && sent > 30 && fetched - sent > 10,
        "{fetched} fetched, {sent} sent of {}",
        samples.len()
    );

    for bug in kernel::GATE_BUGS {
        assert!(
            gate_differ(&samples, *bug) > 0,
            "the grid would not notice {bug:?}"
        );
    }
}

// ---------------------------------------------------------------- authenticate

struct AuthSample {
    ask: kernel::Ask,
    before: Vec<kernel::Entry>,
    ok: bool,
    who: kernel::Who,
    caps: Vec<String>,
    after: Vec<kernel::Entry>,
}

fn cache(d: &Deliverer) -> Vec<kernel::Entry> {
    let mut v: Vec<kernel::Entry> = d
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|(n, until)| kernel::Entry {
            nonce: u128::from_str_radix(n, 16).unwrap(),
            until: *until as i128,
        })
        .collect();
    v.sort();
    v
}

fn who_of(kind: &str) -> kernel::Who {
    match kind {
        "mcp" => kernel::Who::Mcp,
        "chat" => kernel::Who::Chat,
        "telegram" => kernel::Who::Telegram,
        "web" => kernel::Who::Web,
        "service" => kernel::Who::Service,
        other => panic!("authenticate returned a kind the kernel does not know: {other:?}"),
    }
}

fn signed_of(a: Assertion) -> kernel::Signed {
    kernel::Signed {
        caps: a.capabilities,
        name: a.name,
        target: a.target,
        project: a.project,
        environment: a.environment,
        path: a.path,
        nonce: u128::from_str_radix(&a.nonce, 16).unwrap(),
        exp: a.exp,
    }
}

fn hex(n: u128) -> String {
    format!("{n:032x}")
}

fn keyed_deliverer(rig: &Rig, key: Option<[u8; 32]>) -> Deliverer {
    let mut cfg = config::parse(config::EXAMPLE).unwrap();
    cfg.assertion_key = key;
    Deliverer::new(Deps {
        cfg,
        tailnet: rig.tailnet.clone(),
        receiver: rig.receiver.clone(),
        approvals: None,
        timeline: rig.timeline.clone(),
        broker_socket: rig.dir.path().join("broker.sock"),
        token_file: Some(rig.dir.path().join("token")),
        card_wait: Duration::from_millis(30),
    })
}

/// Calls on two Deliverers (key configured, and not), each sample read with its cache before and after.
async fn auth_samples() -> Vec<AuthSample> {
    let rig = Rig::new().await;
    let pk: [u8; 32] = assertion_key().public_key().as_ref().try_into().unwrap();
    let keyed = keyed_deliverer(&rig, Some(pk));
    let bare = keyed_deliverer(&rig, None);
    let other = Ed25519KeyPair::from_seed_unchecked(&[9u8; 32]).unwrap();
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut sent: Vec<Value> = Vec::new();
    let mut planted: Vec<u128> = Vec::new();
    let mut out = Vec::new();
    for round in 0..1600u32 {
        // Stay away from a second boundary: the code reads its own `now`.
        let sub = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_millis();
        if sub > 900 {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let d = if rng.below(6) == 0 { &bare } else { &keyed };
        let t = now();
        // Entries at the edges of `now`, in the shipped cache itself; this round's assertion carries one of them.
        let mut reuse = None;
        if round % 20 == 0 {
            let mut seen = d.seen.lock().unwrap();
            let mut fresh = Vec::new();
            for delta in [-31, -1, 0, 1, 30] {
                let n = rng.next() as u128 | ((rng.next() as u128) << 64);
                seen.insert(hex(n), t + delta);
                fresh.push(n);
            }
            reuse = Some(rng.pick(&fresh));
            planted.extend(fresh);
        }
        let kind = rng.pick(&[
            "mcp", "mcp", "mcp", "chat", "telegram", "web", "service", "agentd", "MCP", "",
        ]);
        let claim: Vec<String> = rng.pick(&[vec![], vec!["secrets".to_string()]]);
        let req = Request {
            name: rng.pick(&["CANARY_PSK", "OTHER"]).into(),
            project: rng.pick(&[None, Some("personal".to_string())]),
            environment: rng.pick(&[None, Some("prod".to_string())]),
            path: rng.pick(&[None, Some("/".to_string())]),
            target: rng.pick(&["canary-vpn", "canary-two"]).into(),
            caller: Caller {
                kind: kind.into(),
                name: "grok-bot".into(),
                id: "sess-1".into(),
                capabilities: claim,
            },
        };
        let caps: Vec<String> = rng
            .pick(&[
                &["secrets"][..],
                &["secrets"][..],
                &["notes"][..],
                &[][..],
                &["notes", "secrets"][..],
                &["Secrets"][..],
            ])
            .iter()
            .map(|c| c.to_string())
            .collect();
        let for_req = |a: &mut Assertion| {
            a.name = req.name.clone();
            a.target = req.target.clone();
            a.project = req.project.clone();
            a.environment = req.environment.clone();
            a.path = req.path.clone();
            a.capabilities = caps.clone();
        };
        let signed: Option<Value> = match rng.below(12) {
            _ if reuse.is_some() => Some(
                assertion(|a| {
                    for_req(a);
                    a.nonce = hex(reuse.unwrap());
                })
                .sign(&assertion_key()),
            ),
            0 | 1 => None,
            2 if !sent.is_empty() => Some(rng.pick(&sent)),
            3 => Some(assertion(for_req).sign(&other)),
            4 => Some(
                assertion(|a| {
                    for_req(a);
                    (a.iat, a.exp) = (t - 400, t - 280);
                })
                .sign(&assertion_key()),
            ),
            5 => {
                let field = rng.below(5);
                Some(
                    assertion(|a| {
                        for_req(a);
                        match field {
                            0 => a.name = "ELSEWHERE".into(),
                            1 => a.target = "elsewhere".into(),
                            2 => a.project = a.project.is_none().then(|| "work".into()),
                            3 => a.environment = a.environment.is_none().then(|| "dev".into()),
                            _ => a.path = a.path.is_none().then(|| "/x".into()),
                        }
                    })
                    .sign(&assertion_key()),
                )
            }
            6 if !planted.is_empty() => {
                let n = rng.pick(&planted);
                Some(
                    assertion(|a| {
                        for_req(a);
                        a.nonce = hex(n);
                    })
                    .sign(&assertion_key()),
                )
            }
            _ => Some(assertion(for_req).sign(&assertion_key())),
        };
        if let Some(v) = &signed {
            sent.push(v.clone());
        }
        let before = cache(d);
        let t0 = now();
        let r = d.authenticate(&req, signed.as_ref());
        let t1 = now();
        let after = cache(d);
        if t0 != t1 {
            continue;
        }
        let (ok, who, caps) = match r {
            Ok(c) => (true, who_of(&c.kind), c.capabilities),
            Err(()) => (false, kernel::Who::Service, Vec::new()),
        };
        out.push(AuthSample {
            ask: kernel::Ask {
                kind: kind.into(),
                name: req.name.clone(),
                target: req.target.clone(),
                project: req.project.clone(),
                environment: req.environment.clone(),
                path: req.path.clone(),
                assertion: signed.is_some(),
                key: d.deps.cfg.assertion_key.is_some(),
                verified: signed
                    .as_ref()
                    .and_then(|v| lucina_assertion::verify(&pk, v, t0).ok())
                    .map(signed_of),
                now: t0,
            },
            before,
            ok,
            who,
            caps,
            after,
        });
    }
    out
}

/// The kernel on the sample's cache: differs from the code in the answer or in the cache it leaves.
fn auth_differs(s: &AuthSample, bug: AuthBug) -> bool {
    let mut seen = s.before.clone();
    let (ok, who, caps) = kernel::auth(&s.ask, &mut seen, bug);
    seen.sort();
    (ok, who, &caps) != (s.ok, s.who, &s.caps) || seen != s.after
}

#[tokio::test]
async fn the_shipped_authenticate_is_the_kernel_and_every_planted_bug_bites() {
    let samples = auth_samples().await;
    assert!(samples.len() > 1_400, "{} samples", samples.len());
    let wrong: Vec<_> = samples
        .iter()
        .filter(|s| auth_differs(s, AuthBug::None))
        .take(5)
        .map(|s| format!("{:?}\n  code ({}, {:?}, {:?})", s.ask, s.ok, s.who, s.caps))
        .collect();
    assert!(
        wrong.is_empty(),
        "the code differs from the kernel:\n{}",
        wrong.join("\n")
    );

    // A8 on the code itself: no card only for a verified assertion of this request, a fresh nonce and `secrets`.
    let mut no_card = 0;
    for s in &samples {
        let needs = |flag| decide::card_needed(kind_str(s.who), &s.caps, flag);
        assert!(needs(true), "the config flag set: always a card");
        assert_eq!(needs(false), kernel::card_needed(s.who, &s.caps, false));
        if s.ok && !needs(false) {
            no_card += 1;
            let a = s.ask.verified.as_ref().expect("verified");
            assert!(s.ask.assertion && s.ask.key);
            assert_eq!(
                (&a.name, &a.target, &a.project, &a.environment, &a.path),
                (
                    &s.ask.name,
                    &s.ask.target,
                    &s.ask.project,
                    &s.ask.environment,
                    &s.ask.path
                )
            );
            assert!(
                !s.before
                    .iter()
                    .any(|e| e.nonce == a.nonce && e.until >= s.ask.now as i128),
                "a live nonce was accepted"
            );
            assert!(a.caps.iter().any(|c| c == "secrets"));
        }
    }

    // The samples reach every branch.
    let count = |f: &dyn Fn(&AuthSample) -> bool| samples.iter().filter(|s| f(s)).count();
    let replays = count(&|s| {
        s.ask.key
            && s.ask.verified.as_ref().is_some_and(|a| {
                s.before
                    .iter()
                    .any(|e| e.nonce == a.nonce && e.until >= s.ask.now as i128)
            })
    });
    let expired_planted = count(&|s| {
        s.ok && s.ask.verified.as_ref().is_some_and(|a| {
            s.before
                .iter()
                .any(|e| e.nonce == a.nonce && e.until < s.ask.now as i128)
        })
    });
    let body_mcp = count(&|s| !s.ask.assertion && s.ask.kind == "mcp");
    let bad = count(&|s| s.ask.assertion && s.ask.verified.is_none());
    assert!(
        no_card > 50 && replays > 20 && expired_planted > 0 && body_mcp > 20 && bad > 50,
        "no card {no_card}, replays {replays}, planted and expired {expired_planted}, body mcp {body_mcp}, bad {bad}"
    );

    for bug in kernel::AUTH_BUGS {
        assert!(
            samples.iter().any(|s| auth_differs(s, *bug)),
            "the samples would not notice {bug:?}"
        );
    }
}

fn kind_str(w: kernel::Who) -> &'static str {
    match w {
        kernel::Who::Mcp => "mcp",
        kernel::Who::Chat => "chat",
        kernel::Who::Telegram => "telegram",
        kernel::Who::Web => "web",
        kernel::Who::Service => "service",
    }
}

/// The kernel's copy of the approval decision (secret_deliver_decide.rs proves it) is the code's, for every card state,
/// the two the fakes cannot produce included.
#[test]
fn the_kernels_approval_is_decides() {
    use decide::{Approval as A, CardState as C};
    use kernel::{Approval as KA, CardState as KC};
    for (real, k) in [
        (C::None, KC::None),
        (C::Approved, KC::Approved),
        (C::WrongRequest, KC::WrongRequest),
        (C::Expired, KC::Expired),
        (C::Replayed, KC::Replayed),
        (C::Denied, KC::Denied),
        (C::Waiting, KC::Waiting),
        (C::Unavailable, KC::Unavailable),
    ] {
        for needs_card in [false, true] {
            let same = match (
                decide::approval_decision(needs_card, real),
                kernel::approval(needs_card, k),
            ) {
                (A::Go, KA::Go) | (A::Wait, KA::Wait) => true,
                (A::Stop(text), KA::Stop(w)) => why_of(text) == kernel::Why::Card(w),
                _ => false,
            };
            assert!(same, "{real:?}, needs_card {needs_card}");
        }
    }
}

/// The kernel's constants are the code's.
#[test]
fn the_kernels_constants_are_the_codes() {
    assert_eq!(MAX_VALUE_BYTES, kernel::MAX_VALUE_BYTES);
    assert_eq!(RUN_DEADLINE, Duration::from_secs(90));
    assert_eq!(lucina_assertion::SKEW_SECS, 30);
    assert_eq!(
        LATE_AFTER_SEND,
        "the Mac did not answer in time; it may or may not have the new secret"
    );
}
