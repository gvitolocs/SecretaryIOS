// The order of `secret_deliver`'s gates, and who counts as the authenticated MCP with `secrets`: part 2 of the
// secret_deliver proofs (part 1, the decisions themselves: secret_deliver_decide.rs).
//
// Production: crates/lucina-server/src/secret_deliver/mod.rs `Deliverer::run` and `go` (the order, `RUN_DEADLINE` and
// `trail.sent`, `MAX_VALUE_BYTES`, `UNREADABLE_KIND`), `Deliverer::authenticate` and its nonce cache `seen`. Design:
// docs/design/secret-deliver.md (steps 1 to 8 of the flow, the 90 s deadline, "Trust boundary").
// Differential test with planted bugs: crates/lucina-server/src/secret_deliver/verus_gate_tests.rs (it drives the
// shipped Deliverer with the fakes of flow_tests.rs).
//
// Modelled:
//   The run as nine steps, each a pure function of what was observed at it: 0 the target is on the list, 1 resolve_ref,
//   2 the approval (card needed, owner approvals configured, the card's state), 3 presence (Tailscale answered; each
//   pinned device as (online, proven)), 4 the Mac's precondition (on the tailnet; its hello answered with a console
//   state, or failed), 5 the broker fetch (a value, or a refusal), 6 the size check (the value's length), 7 the deliver
//   (verified, written but unverified, failed; whether the target is the unreadable VPN kind), 8 the check. The run
//   ends at the first step that does not pass; a step is reached when every step before it passed. "Fetched" is
//   "step 5 was reached" (the broker was asked), "sent" is "step 7 was reached" (`trail.sent`, set before the deliver).
//   The 90 s deadline as the phase whose await it interrupts (presence, the Mac's hello, the fetch, the deliver, the
//   check): if the run reaches that phase, it ends there with the deadline's reply instead of the phase's own answer.
//   The decisions of steps 2 to 4 (card_needed, approval_decision, presence_decision, console_decision) are copies of
//   the specs of secret_deliver_decide.rs, where they are proven equal to decide.rs.
//   authenticate: the claimed caller kind as bytes, whether the body carries an `assertion`, whether the key is
//   configured, what lucina_assertion::verify returned (Ok(fields) or an error; what Ok means is assertion_verify.rs),
//   the request's fields, now. The nonce cache as a list of (nonce, until) entries; a nonce as the 128-bit number its
//   32 lowercase hex characters spell (verify admits no other nonce); until = exp + 30 in mathematical integers.
// Not modelled: the reasons' texts (one variant each; the differential test maps them to the code's texts); the I/O
// (Tailscale, ssh, the broker, the approvals service), whose answers are the observations; the timeline entry; the
// device loop's early exit (only whether a device is present matters: secret_deliver_decide.rs P1/P2); the HashMap (a
// list here, with at most one entry per nonce); concurrency, except as the order in which calls take the cache's lock
// (N3, N4); `a.exp + SKEW_SECS` overflowing i64 (verify refuses such an exp first in release builds; see the report).
//
// Proven:
//   G1 the broker is asked only if the target is listed, resolve_ref named exactly one ref, the approval is Go (a
//      needed card was Approved, and owner approvals exist), Tailscale answered and a device is present, the Mac is on
//      the tailnet and its hello said unlocked (g1_fetch_needs_every_gate). So a refusal before step 5 never fetched.
//   G2 a deliver is sent only after a fetch that returned a value of 1 to 4096 bytes (g2_send_needs_a_fitting_value).
//   G3 no step after a stop: every step before the stopping one passed, the stopping one ended the run, and nothing
//      after it ran: fetched and sent are "step 5 / step 7 reached" (g3_no_step_after_a_stop).
//   G4 the deadline: "nothing was sent" (TooSlow) only when the deliver had not started; once it had, "may or may not
//      have" (Late), never TooSlow; a deadline reached before the deliver sends nothing (g4_deadline_reply,
//      g4_early_deadline, g4_late_deadline).
//   G5 done only after a sent deliver that verified, or wrote the unreadable VPN kind, and a check that found it,
//      `verified` saying which; pending only for an open card, nothing fetched (g5_done_and_pending).
//   A8 no card (card_needed false for the caller authenticate returns) only with an assertion, the key configured,
//      verify Ok, its name, target, project, environment and path equal to the request's, its nonce with no live
//      entry in the cache, `secrets` among its capabilities and the config's mcp+secrets flag false; the entry
//      (nonce, exp + 30) is then in the cache (a8_no_card_only_verified). A body without an assertion gets no
//      capability, and one that claims `mcp` is refused (a8_body_alone).
//   N1 retain keeps a nonce exactly when one of its entries has until >= now (n1_keep_exactly).
//   N3 if the `now` of the calls is non-decreasing in the order they take the cache's lock, a nonce accepted once is
//      refused by every later call whose now <= its exp + 30: the whole window in which verify could accept the same
//      assertion again (n3_at_most_once).
//   N4 the code does NOT guarantee that order: `now` is read from the wall clock before the lock is taken, so a call
//      that read 151 can take the lock before one that read 150, drop the entry, and the same nonce is accepted a
//      second time inside its window (n4_out_of_order_replays). "At most once" holds only under N3's premise.
//   X  gate_exec == run and auth_exec == auth (with the cache) on every input.
//   Non-vacuity: witness_gate (done, refused before the fetch, pending, both deadlines), witness_auth (accepted, a
//   replay refused, the body alone refused, a service caller with a card).
use vstd::prelude::*;

verus! {

// ------------------------------------------------------------------ bytes (copies of secret_deliver_decide.rs)

pub open spec fn member(c: Seq<u8>, list: Seq<Seq<u8>>) -> bool {
    exists|i: int| 0 <= i < list.len() && c =~= #[trigger] list[i]
}

pub open spec fn views(v: Seq<Vec<u8>>) -> Seq<Seq<u8>> {
    Seq::new(v.len(), |i: int| v[i]@)
}

/// `mcp`
pub open spec fn mcp() -> Seq<u8> {
    seq![109u8, 99, 112]
}

/// `secrets`
pub open spec fn secrets_cap() -> Seq<u8> {
    seq![115u8, 101, 99, 114, 101, 116, 115]
}

/// `chat`
pub open spec fn chat() -> Seq<u8> {
    seq![99u8, 104, 97, 116]
}

/// `telegram`
pub open spec fn telegram() -> Seq<u8> {
    seq![116u8, 101, 108, 101, 103, 114, 97, 109]
}

/// `web`
pub open spec fn web() -> Seq<u8> {
    seq![119u8, 101, 98]
}

/// `service`
pub open spec fn service() -> Seq<u8> {
    seq![115u8, 101, 114, 118, 105, 99, 101]
}

/// `decide::card_needed`.
pub open spec fn card_needed(kind: Seq<u8>, caps: Seq<Seq<u8>>, mcp_secrets_needs_card: bool) -> bool {
    !(kind =~= mcp() && member(secrets_cap(), caps) && !mcp_secrets_needs_card)
}

// ------------------------------------------------------------------ steps 2 to 4 (copies of secret_deliver_decide.rs)

#[derive(PartialEq, Eq, Clone, Copy)]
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

/// The reason of an approval's stop.
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum CardWhy {
    CardNeeded,
    WrongRequest,
    Expired,
    Replayed,
    Denied,
    Unavailable,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Approval {
    Go,
    Wait,
    Stop(CardWhy),
}

/// `decide::approval_decision`.
pub open spec fn approval(needs_card: bool, card: CardState) -> Approval {
    match card {
        CardState::Approved => Approval::Go,
        CardState::None => if needs_card {
            Approval::Stop(CardWhy::CardNeeded)
        } else {
            Approval::Go
        },
        CardState::Waiting => Approval::Wait,
        CardState::WrongRequest => Approval::Stop(CardWhy::WrongRequest),
        CardState::Expired => Approval::Stop(CardWhy::Expired),
        CardState::Replayed => Approval::Stop(CardWhy::Replayed),
        CardState::Denied => Approval::Stop(CardWhy::Denied),
        CardState::Unavailable => Approval::Stop(CardWhy::Unavailable),
    }
}

/// One pinned device as observed now.
pub struct Dev {
    pub online: bool,
    pub proven: bool,
}

pub open spec fn present(d: Dev) -> bool {
    d.online && d.proven
}

pub open spec fn first_from(devs: Seq<Dev>, i: int) -> Option<int>
    decreases devs.len() - i,
{
    if i < 0 || i >= devs.len() {
        None
    } else if present(devs[i]) {
        Some(i)
    } else {
        first_from(devs, i + 1)
    }
}

/// `decide::presence_decision`: the index of the device whose name the code returns.
pub open spec fn presence(devs: Seq<Dev>) -> Option<int> {
    first_from(devs, 0)
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Console {
    Unlocked,
    Locked,
    NoUser,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum ConsoleVerdict {
    Go,
    Locked,
    NoUser,
}

/// `decide::console_decision`.
pub open spec fn console(c: Console) -> ConsoleVerdict {
    match c {
        Console::Unlocked => ConsoleVerdict::Go,
        Console::Locked => ConsoleVerdict::Locked,
        Console::NoUser => ConsoleVerdict::NoUser,
    }
}

// ------------------------------------------------------------------ the run (`Deliverer::run` and `go`)

/// `MAX_VALUE_BYTES`: the Mac receiver's limit.
pub const MAX_VALUE_BYTES: usize = 4096;

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Resolved {
    One,
    NotAllowed,
    Ambiguous,
}

/// The Mac receiver's `hello` for the target's precondition.
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Hello {
    Answered(Console),
    Failed,
}

/// The receiver's deliver: `Ok(true)`, `Ok(false)`, `Err(_)`.
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Wrote {
    Verified,
    Unverified,
    Failed,
}

/// The await the 90 s deadline interrupts.
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Phase {
    Presence,
    MacHello,
    Fetch,
    Deliver,
    Check,
}

/// The reason of a refusal, one per text of the code.
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Why {
    /// "that target is not on the owner's list"
    NotListed,
    /// "that is not one of the secrets this target may receive"
    NotAllowed,
    /// "that name is in more than one project: name the project"
    Ambiguous,
    /// "owner approvals are not configured here, so a card cannot be asked"
    NoApprovals,
    /// approval_decision's stop
    Card(CardWhy),
    /// "I can't tell whether you are around: Tailscale did not answer"
    TailnetDown,
    /// presence_decision's refusal
    Absent,
    /// "your Mac is not on the tailnet right now"
    MacOff,
    /// the hello's error, `e.reason()`
    MacHello,
    /// console_decision: Locked
    Locked,
    /// console_decision: NoUser
    NoUser,
    /// the fetch's error
    FetchFailed,
    /// "the secret store returned a value the Mac receiver cannot take"
    Empty,
    /// "the secret is too long for the Mac receiver"
    TooLong,
    /// "the Mac could not verify what it wrote"
    NotVerified,
    /// the deliver's error, `e.reason()`
    WriteFailed,
    /// "the secret was sent but could not be checked on the Mac"
    Unchecked,
    /// "it took too long; nothing was sent to your Mac"
    TooSlow,
    /// `LATE_AFTER_SEND`: "the Mac did not answer in time; it may or may not have the new secret"
    Late,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Reply {
    /// `status: done`, `verified`.
    Done(bool),
    /// `status: pending_card`.
    Pending,
    Refused(Why),
}

/// What one attempt did: the broker was asked, the deliver was sent, and the reply.
pub struct Outcome {
    pub fetched: bool,
    pub sent: bool,
    pub reply: Reply,
}

/// What was observed, step by step.
pub struct ObsS {
    pub target_listed: bool,
    pub resolved: Resolved,
    pub needs_card: bool,
    pub approvals: bool,
    pub card: CardState,
    pub tailnet: bool,
    pub devices: Seq<Dev>,
    pub mac_on: bool,
    pub hello: Hello,
    pub fetched_ok: bool,
    pub value_len: nat,
    pub unreadable: bool,
    pub wrote: Wrote,
    pub checked: bool,
    pub deadline: Option<Phase>,
}

/// The card the run sees: none is asked when none is needed.
pub open spec fn card_seen(o: ObsS) -> CardState {
    if o.needs_card {
        o.card
    } else {
        CardState::None
    }
}

pub open spec fn hello_unlocked(h: Hello) -> bool {
    match h {
        Hello::Answered(c) => console(c) == ConsoleVerdict::Go,
        Hello::Failed => false,
    }
}

/// Step k lets the run go on. Step 8 (the check) always ends it, done or refused.
pub open spec fn passes(o: ObsS, k: int) -> bool {
    if k == 0 {
        o.target_listed
    } else if k == 1 {
        o.resolved == Resolved::One
    } else if k == 2 {
        (!o.needs_card || o.approvals) && approval(o.needs_card, card_seen(o)) == Approval::Go
    } else if k == 3 {
        o.tailnet && presence(o.devices) is Some
    } else if k == 4 {
        o.mac_on && hello_unlocked(o.hello)
    } else if k == 5 {
        o.fetched_ok
    } else if k == 6 {
        0 < o.value_len <= MAX_VALUE_BYTES
    } else if k == 7 {
        o.wrote == Wrote::Verified || (o.wrote == Wrote::Unverified && o.unreadable)
    } else {
        false
    }
}

/// The reply when step k ends the run (and the deadline did not).
pub open spec fn reply_at(o: ObsS, k: int) -> Reply {
    if k == 0 {
        Reply::Refused(Why::NotListed)
    } else if k == 1 {
        if o.resolved == Resolved::Ambiguous {
            Reply::Refused(Why::Ambiguous)
        } else {
            Reply::Refused(Why::NotAllowed)
        }
    } else if k == 2 {
        if o.needs_card && !o.approvals {
            Reply::Refused(Why::NoApprovals)
        } else {
            match approval(o.needs_card, card_seen(o)) {
                Approval::Stop(w) => Reply::Refused(Why::Card(w)),
                _ => Reply::Pending,
            }
        }
    } else if k == 3 {
        if !o.tailnet {
            Reply::Refused(Why::TailnetDown)
        } else {
            Reply::Refused(Why::Absent)
        }
    } else if k == 4 {
        if !o.mac_on {
            Reply::Refused(Why::MacOff)
        } else {
            match o.hello {
                Hello::Failed => Reply::Refused(Why::MacHello),
                Hello::Answered(c) => if console(c) == ConsoleVerdict::NoUser {
                    Reply::Refused(Why::NoUser)
                } else {
                    Reply::Refused(Why::Locked)
                },
            }
        }
    } else if k == 5 {
        Reply::Refused(Why::FetchFailed)
    } else if k == 6 {
        if o.value_len == 0 {
            Reply::Refused(Why::Empty)
        } else {
            Reply::Refused(Why::TooLong)
        }
    } else if k == 7 {
        if o.wrote == Wrote::Failed {
            Reply::Refused(Why::WriteFailed)
        } else {
            Reply::Refused(Why::NotVerified)
        }
    } else {
        if o.checked {
            Reply::Done(o.wrote == Wrote::Verified)
        } else {
            Reply::Refused(Why::Unchecked)
        }
    }
}

pub open spec fn phase_step(p: Phase) -> int {
    match p {
        Phase::Presence => 3,
        Phase::MacHello => 4,
        Phase::Fetch => 5,
        Phase::Deliver => 7,
        Phase::Check => 8,
    }
}

/// The deadline interrupts step k.
pub open spec fn fires(o: ObsS, k: int) -> bool {
    match o.deadline {
        Some(p) => phase_step(p) == k,
        None => false,
    }
}

/// Step k ends the run.
pub open spec fn ends(o: ObsS, k: int) -> bool {
    fires(o, k) || !passes(o, k)
}

/// The reply of the step that ends the run. The deadline: nothing was sent before step 7, maybe after.
pub open spec fn end_reply(o: ObsS, k: int) -> Reply {
    if fires(o, k) {
        if k < 7 {
            Reply::Refused(Why::TooSlow)
        } else {
            Reply::Refused(Why::Late)
        }
    } else {
        reply_at(o, k)
    }
}

/// The step that ends the run: the first that does not pass.
pub open spec fn stop_at(o: ObsS) -> int {
    if ends(o, 0) {
        0
    } else if ends(o, 1) {
        1
    } else if ends(o, 2) {
        2
    } else if ends(o, 3) {
        3
    } else if ends(o, 4) {
        4
    } else if ends(o, 5) {
        5
    } else if ends(o, 6) {
        6
    } else if ends(o, 7) {
        7
    } else {
        8
    }
}

pub open spec fn run(o: ObsS) -> Outcome {
    Outcome { fetched: stop_at(o) >= 5, sent: stop_at(o) >= 7, reply: end_reply(o, stop_at(o)) }
}

// ------------------------------------------------------------------ authenticate and its nonce cache

/// What `lucina_assertion::verify` returned, as far as authenticate reads it.
pub struct SignedS {
    pub caps: Seq<Seq<u8>>,
    pub name: Seq<u8>,
    pub target: Seq<u8>,
    pub project: Option<Seq<u8>>,
    pub environment: Option<Seq<u8>>,
    pub path: Option<Seq<u8>>,
    pub nonce: u128,
    pub exp: int,
}

/// One call: the body's claim and fields, the config's key, verify's answer, now.
pub struct AskS {
    pub kind: Seq<u8>,
    pub name: Seq<u8>,
    pub target: Seq<u8>,
    pub project: Option<Seq<u8>>,
    pub environment: Option<Seq<u8>>,
    pub path: Option<Seq<u8>>,
    /// The body carries an `assertion` field.
    pub assertion: bool,
    /// `[mcp] assertion_public_key` is configured.
    pub key: bool,
    /// `verify(key, assertion, now)`: Ok(fields), or None for any error.
    pub verified: Option<SignedS>,
    pub now: int,
}

/// The caller kind authenticate returns.
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Who {
    Mcp,
    Chat,
    Telegram,
    Web,
    Service,
}

pub open spec fn who_bytes(w: Who) -> Seq<u8> {
    match w {
        Who::Mcp => mcp(),
        Who::Chat => chat(),
        Who::Telegram => telegram(),
        Who::Web => web(),
        Who::Service => service(),
    }
}

/// `Ok(caller)` (ok, its kind and capabilities) or `Err(())`.
pub struct Authd {
    pub ok: bool,
    pub who: Who,
    pub caps: Seq<Seq<u8>>,
}

/// One entry of `seen`: the nonce and the second until which it is kept.
#[derive(Clone, Copy)]
pub struct Entry {
    pub nonce: u128,
    pub until: i128,
}

/// `seen.retain(|_, until| *until >= now)`.
pub open spec fn keep(s: Seq<Entry>, now: int) -> Seq<Entry>
    decreases s.len(),
{
    if s.len() == 0 {
        Seq::empty()
    } else if s.last().until >= now {
        keep(s.drop_last(), now).push(s.last())
    } else {
        keep(s.drop_last(), now)
    }
}

/// `seen.contains_key(&nonce)`.
pub open spec fn holds(s: Seq<Entry>, n: u128) -> bool
    decreases s.len(),
{
    if s.len() == 0 {
        false
    } else {
        s.last().nonce == n || holds(s.drop_last(), n)
    }
}

/// An entry for the nonce that is kept at `now`.
pub open spec fn live(s: Seq<Entry>, n: u128, now: int) -> bool
    decreases s.len(),
{
    if s.len() == 0 {
        false
    } else {
        (s.last().nonce == n && s.last().until >= now) || live(s.drop_last(), n, now)
    }
}

/// The cache's part of one call that reached the lock: retain, then refuse a nonce it holds, else insert it.
pub open spec fn cache_step(s: Seq<Entry>, n: u128, until: i128, now: int) -> (bool, Seq<Entry>) {
    if holds(keep(s, now), n) {
        (false, keep(s, now))
    } else {
        (true, keep(s, now).push(Entry { nonce: n, until }))
    }
}

/// `a.exp + lucina_assertion::SKEW_SECS`.
pub open spec fn until_of(exp: int) -> i128 {
    (exp + 30) as i128
}

pub open spec fn plain_who(kind: Seq<u8>) -> Who {
    if kind =~= chat() {
        Who::Chat
    } else if kind =~= telegram() {
        Who::Telegram
    } else if kind =~= web() {
        Who::Web
    } else {
        Who::Service
    }
}

/// The assertion is for this very request.
pub open spec fn same_fields(a: SignedS, q: AskS) -> bool {
    &&& a.name =~= q.name
    &&& a.target =~= q.target
    &&& a.project == q.project
    &&& a.environment == q.environment
    &&& a.path == q.path
}

pub open spec fn refused() -> Authd {
    Authd { ok: false, who: Who::Service, caps: Seq::empty() }
}

/// `Deliverer::authenticate`: the caller, and the cache after the call.
pub open spec fn auth(q: AskS, seen: Seq<Entry>) -> (Authd, Seq<Entry>) {
    if !q.assertion {
        if q.kind =~= mcp() {
            (refused(), seen)
        } else {
            (Authd { ok: true, who: plain_who(q.kind), caps: Seq::empty() }, seen)
        }
    } else if !q.key {
        (refused(), seen)
    } else {
        match q.verified {
            None => (refused(), seen),
            Some(a) => if !same_fields(a, q) {
                (refused(), seen)
            } else {
                let st = cache_step(seen, a.nonce, until_of(a.exp), q.now);
                if st.0 {
                    (Authd { ok: true, who: Who::Mcp, caps: a.caps }, st.1)
                } else {
                    (refused(), st.1)
                }
            },
        }
    }
}

fn main() {
}

} // verus!
