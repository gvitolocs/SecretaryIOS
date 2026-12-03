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
//   the request's fields, the clock's reading. `Seen` (since SDV-04) as its entries, a list of (nonce, until), and its
//   floor; the check takes the lock first, its `now` is max(clock, floor) and becomes the floor, and verify (at that
//   now), the field check, retain, the nonce check and the insert all run under the lock with it. A nonce as the
//   128-bit number its 32 lowercase hex characters spell (verify admits no other nonce); until =
//   exp.saturating_add(30). The calls that take the lock, in lock order, as Ops (N2-N4), each with verify's expiry check
//   (now <= exp + 30, assertion_verify.rs V1) explicit.
// Not modelled: the reasons' texts (one variant each; the differential test maps them to the code's texts); the I/O
// (Tailscale, ssh, the broker, the approvals service), whose answers are the observations; the timeline entry; the
// device loop's early exit (only whether a device is present matters: secret_deliver_decide.rs P1/P2); the HashMap (a
// list here, with at most one entry per nonce); concurrency, except as the order in which calls take the cache's lock
// (N2-N4); the clock itself (any reading, stepping back included).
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
//      entry at the check's now, `secrets` among its capabilities and the config's mcp+secrets flag false; the floor is
//      that now and the entry (nonce, exp + 30) is then in the cache (a8_no_card_only_verified). A body without an assertion gets no
//      capability, and one that claims `mcp` is refused (a8_body_alone).
//   N1 retain keeps a nonce exactly when one of its entries has until >= now (n1_keep_exactly).
//   N0 the cache part of authenticate is one op_step (n0_auth_is_op_step).
//   N2 the floor makes the checks' `now` non-decreasing in lock order, whatever the clock does (n2_now_never_goes_back).
//   N3 at most once, with no condition on the clock: an assertion accepted once is refused by every later call that
//      carries it, either by the nonce check (its entry is still there) or by verify's expiry (n3_at_most_once).
//   N4 the floor closes SDV-04: the replay that read the clock before another call's eviction, and the replay after the
//      clock stepped back, are both refused (n4_the_floor_closes_the_race). Before SDV-04 (now read before the lock, no
//      floor) the first was accepted a second time: that shape is no longer in the code and no longer modelled.
//   X  gate_exec == run and auth_exec == auth (the cache's entries and floor) on every input.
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

// ------------------------------------------------------------------ what the run means

/// G3.
pub proof fn g3_no_step_after_a_stop(o: ObsS)
    ensures
        0 <= stop_at(o) <= 8,
        ends(o, stop_at(o)),
        forall|j: int| #![trigger ends(o, j)] 0 <= j < stop_at(o) ==> !ends(o, j),
        forall|j: int| #![trigger passes(o, j)] 0 <= j < stop_at(o) ==> passes(o, j) && !fires(o, j),
        run(o).fetched <==> stop_at(o) >= 5,
        run(o).sent <==> stop_at(o) >= 7,
        run(o).reply == end_reply(o, stop_at(o)),
{
    assert(!passes(o, 8));
    assert forall|j: int| #![trigger ends(o, j)] 0 <= j < stop_at(o) implies !ends(o, j) by {
        if j == 0 {
        } else if j == 1 {
        } else if j == 2 {
        } else if j == 3 {
        } else if j == 4 {
        } else if j == 5 {
        } else if j == 6 {
        } else {
        }
    }
    assert forall|j: int| #![trigger passes(o, j)] 0 <= j < stop_at(o) implies passes(o, j) && !fires(o, j) by {
        assert(!ends(o, j));
    }
}

/// G1: the broker is asked only after every gate passed.
pub proof fn g1_fetch_needs_every_gate(o: ObsS)
    requires
        run(o).fetched,
    ensures
        o.target_listed,
        o.resolved == Resolved::One,
        !o.needs_card || o.approvals,
        approval(o.needs_card, card_seen(o)) == Approval::Go,
        o.needs_card ==> o.card == CardState::Approved,
        o.tailnet,
        presence(o.devices) is Some,
        o.mac_on,
        o.hello == Hello::Answered(Console::Unlocked),
{
    g3_no_step_after_a_stop(o);
    assert(!ends(o, 0));
    assert(!ends(o, 1));
    assert(!ends(o, 2));
    assert(!ends(o, 3));
    assert(!ends(o, 4));
    assert(hello_unlocked(o.hello));
}

/// G2: a deliver is sent only with a fetched value that fits.
pub proof fn g2_send_needs_a_fitting_value(o: ObsS)
    requires
        run(o).sent,
    ensures
        run(o).fetched,
        o.fetched_ok,
        0 < o.value_len <= MAX_VALUE_BYTES,
{
    g3_no_step_after_a_stop(o);
    assert(!ends(o, 5));
    assert(!ends(o, 6));
}

/// G4: the deadline's reply says whether the deliver had started.
pub proof fn g4_deadline_reply(o: ObsS)
    ensures
        run(o).reply == Reply::Refused(Why::TooSlow) ==> !run(o).sent && fires(o, stop_at(o)),
        run(o).reply == Reply::Refused(Why::Late) ==> run(o).sent && fires(o, stop_at(o)),
        fires(o, stop_at(o)) && !run(o).sent ==> run(o).reply == Reply::Refused(Why::TooSlow),
        fires(o, stop_at(o)) && run(o).sent ==> run(o).reply == Reply::Refused(Why::Late),
{
    g3_no_step_after_a_stop(o);
}

/// G4: a deadline in presence, the Mac's hello or the fetch, once reached: nothing sent, and the reply says so.
pub proof fn g4_early_deadline(o: ObsS, p: Phase)
    requires
        o.deadline == Some(p),
        phase_step(p) < 7,
        phase_step(p) <= stop_at(o),
    ensures
        stop_at(o) == phase_step(p),
        !run(o).sent,
        run(o).reply == Reply::Refused(Why::TooSlow),
{
    g3_no_step_after_a_stop(o);
    assert(fires(o, phase_step(p)));
    assert(ends(o, phase_step(p)));
}

/// G4: a deadline in the deliver or the check, once reached: sent, and the reply is "may or may not have".
pub proof fn g4_late_deadline(o: ObsS, p: Phase)
    requires
        o.deadline == Some(p),
        phase_step(p) >= 7,
        phase_step(p) <= stop_at(o),
    ensures
        stop_at(o) == phase_step(p),
        run(o).sent,
        run(o).reply == Reply::Refused(Why::Late),
{
    g3_no_step_after_a_stop(o);
    assert(fires(o, phase_step(p)));
    assert(ends(o, phase_step(p)));
}

/// G5.
pub proof fn g5_done_and_pending(o: ObsS)
    ensures
        run(o).reply is Done ==> run(o).sent && stop_at(o) == 8 && !fires(o, 8) && o.checked && (o.wrote
            == Wrote::Verified || (o.wrote == Wrote::Unverified && o.unreadable)) && run(o).reply == Reply::Done(
            o.wrote == Wrote::Verified,
        ),
        run(o).reply == Reply::Pending ==> !run(o).fetched && stop_at(o) == 2 && o.needs_card && o.approvals
            && o.card == CardState::Waiting,
{
    g3_no_step_after_a_stop(o);
    if run(o).reply is Done {
        assert(stop_at(o) == 8);
        assert(!ends(o, 7));
    }
}

// ------------------------------------------------------------------ the run, as the code does it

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

pub open spec fn obs_view(o: Obs) -> ObsS {
    ObsS {
        target_listed: o.target_listed,
        resolved: o.resolved,
        needs_card: o.needs_card,
        approvals: o.approvals,
        card: o.card,
        tailnet: o.tailnet,
        devices: o.devices@,
        mac_on: o.mac_on,
        hello: o.hello,
        fetched_ok: o.fetched_ok,
        value_len: o.value_len as nat,
        unreadable: o.unreadable,
        wrote: o.wrote,
        checked: o.checked,
        deadline: o.deadline,
    }
}

/// `decide::approval_decision`.
fn approval_exec(needs_card: bool, card: CardState) -> (r: Approval)
    ensures
        r == approval(needs_card, card),
{
    match card {
        CardState::Approved => Approval::Go,
        CardState::None => {
            if needs_card {
                Approval::Stop(CardWhy::CardNeeded)
            } else {
                Approval::Go
            }
        },
        CardState::Waiting => Approval::Wait,
        CardState::WrongRequest => Approval::Stop(CardWhy::WrongRequest),
        CardState::Expired => Approval::Stop(CardWhy::Expired),
        CardState::Replayed => Approval::Stop(CardWhy::Replayed),
        CardState::Denied => Approval::Stop(CardWhy::Denied),
        CardState::Unavailable => Approval::Stop(CardWhy::Unavailable),
    }
}

/// `decide::presence_decision(..).is_ok()`.
fn presence_exec(devs: &Vec<Dev>) -> (r: bool)
    ensures
        r == (presence(devs@) is Some),
{
    let mut i: usize = 0;
    while i < devs.len()
        invariant
            i <= devs@.len(),
            first_from(devs@, 0) == first_from(devs@, i as int),
        decreases devs.len() - i,
    {
        if devs[i].online && devs[i].proven {
            return true;
        }
        i += 1;
    }
    false
}

/// `decide::console_decision`.
fn console_exec(c: Console) -> (r: ConsoleVerdict)
    ensures
        r == console(c),
{
    match c {
        Console::Unlocked => ConsoleVerdict::Go,
        Console::Locked => ConsoleVerdict::Locked,
        Console::NoUser => ConsoleVerdict::NoUser,
    }
}

fn phase_step_exec(p: Phase) -> (r: u8)
    ensures
        r as int == phase_step(p),
{
    match p {
        Phase::Presence => 3,
        Phase::MacHello => 4,
        Phase::Fetch => 5,
        Phase::Deliver => 7,
        Phase::Check => 8,
    }
}

/// The deadline interrupts phase p.
fn fires_exec(o: &Obs, p: Phase) -> (b: bool)
    ensures
        b == fires(obs_view(*o), phase_step(p)),
{
    match o.deadline {
        Some(q) => phase_step_exec(q) == phase_step_exec(p),
        None => false,
    }
}

fn ended(fetched: bool, sent: bool, why: Why) -> (r: Outcome)
    ensures
        r == (Outcome { fetched, sent, reply: Reply::Refused(why) }),
{
    Outcome { fetched, sent, reply: Reply::Refused(why) }
}

/// `run` then `go`, statement for statement: the order of the gates, the deadline and `trail.sent`.
pub fn gate_exec(o: &Obs) -> (r: Outcome)
    ensures
        r == run(obs_view(*o)),
{
    let ghost v = obs_view(*o);
    // 0, 1: the list and the ref.
    if !o.target_listed {
        return ended(false, false, Why::NotListed);
    }
    match o.resolved {
        Resolved::One => {},
        Resolved::NotAllowed => {
            return ended(false, false, Why::NotAllowed);
        },
        Resolved::Ambiguous => {
            return ended(false, false, Why::Ambiguous);
        },
    }
    // 2: the approval.
    if o.needs_card && !o.approvals {
        return ended(false, false, Why::NoApprovals);
    }
    let card = if o.needs_card {
        o.card
    } else {
        CardState::None
    };
    match approval_exec(o.needs_card, card) {
        Approval::Go => {},
        Approval::Wait => {
            return Outcome { fetched: false, sent: false, reply: Reply::Pending };
        },
        Approval::Stop(w) => {
            return ended(false, false, Why::Card(w));
        },
    }
    proof {
        assert(!ends(v, 0) && !ends(v, 1) && !ends(v, 2));
    }
    // `go`, under the deadline. 3: presence.
    if fires_exec(o, Phase::Presence) {
        return ended(false, false, Why::TooSlow);
    }
    if !o.tailnet {
        return ended(false, false, Why::TailnetDown);
    }
    if !presence_exec(&o.devices) {
        return ended(false, false, Why::Absent);
    }
    // 4: the Mac is on the tailnet and unlocked.
    if fires_exec(o, Phase::MacHello) {
        return ended(false, false, Why::TooSlow);
    }
    if !o.mac_on {
        return ended(false, false, Why::MacOff);
    }
    match o.hello {
        Hello::Failed => {
            return ended(false, false, Why::MacHello);
        },
        Hello::Answered(c) => {
            match console_exec(c) {
                ConsoleVerdict::Go => {},
                ConsoleVerdict::Locked => {
                    return ended(false, false, Why::Locked);
                },
                ConsoleVerdict::NoUser => {
                    return ended(false, false, Why::NoUser);
                },
            }
        },
    }
    proof {
        assert(!ends(v, 3) && !ends(v, 4));
    }
    // 5: the fetch.
    if fires_exec(o, Phase::Fetch) {
        return ended(true, false, Why::TooSlow);
    }
    if !o.fetched_ok {
        return ended(true, false, Why::FetchFailed);
    }
    // 6: the size.
    if o.value_len == 0 {
        return ended(true, false, Why::Empty);
    }
    if o.value_len > MAX_VALUE_BYTES {
        return ended(true, false, Why::TooLong);
    }
    proof {
        assert(!ends(v, 5) && !ends(v, 6));
    }
    // 7: the deliver; `trail.sent` is set before it.
    if fires_exec(o, Phase::Deliver) {
        return ended(true, true, Why::Late);
    }
    match o.wrote {
        Wrote::Verified => {},
        Wrote::Unverified => {
            if !o.unreadable {
                return ended(true, true, Why::NotVerified);
            }
        },
        Wrote::Failed => {
            return ended(true, true, Why::WriteFailed);
        },
    }
    let verified = match o.wrote {
        Wrote::Verified => true,
        _ => false,
    };
    proof {
        assert(!ends(v, 7));
        assert(verified == (o.wrote == Wrote::Verified));
    }
    // 8: the check.
    if fires_exec(o, Phase::Check) {
        return ended(true, true, Why::Late);
    }
    if o.checked {
        Outcome { fetched: true, sent: true, reply: Reply::Done(verified) }
    } else {
        ended(true, true, Why::Unchecked)
    }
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

/// One call: the body's claim and fields, the config's key, verify's answer, the clock's reading.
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
    /// `verify(key, assertion, now)` at the check's `now` = max(clock, floor): Ok(fields), or None for any error.
    pub verified: Option<SignedS>,
    /// `(self.clock)()`.
    pub clock: int,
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

/// `a.exp.saturating_add(lucina_assertion::SKEW_SECS)`.
pub open spec fn until_of(exp: int) -> i128 {
    (if exp + 30 > i64::MAX {
        i64::MAX as int
    } else {
        exp + 30
    }) as i128
}

/// `Seen`: the nonce entries, and the largest `now` any check has used.
pub struct Cache {
    pub entries: Seq<Entry>,
    pub floor: int,
}

/// `(self.clock)().max(seen.floor)`: the one `now` of a check, never below an earlier one.
pub open spec fn eff_now(clock: int, floor: int) -> int {
    if clock > floor {
        clock
    } else {
        floor
    }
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

/// `Deliverer::authenticate`: the caller, and the cache after the call. With an assertion and a key the lock is
/// taken first, `now` = max(clock, floor) becomes the floor, and verify, the field check, retain, the nonce check and
/// the insert all use that `now` (SDV-04).
pub open spec fn auth(q: AskS, c: Cache) -> (Authd, Cache) {
    if !q.assertion {
        if q.kind =~= mcp() {
            (refused(), c)
        } else {
            (Authd { ok: true, who: plain_who(q.kind), caps: Seq::empty() }, c)
        }
    } else if !q.key {
        (refused(), c)
    } else {
        let now = eff_now(q.clock, c.floor);
        match q.verified {
            None => (refused(), Cache { entries: c.entries, floor: now }),
            Some(a) => if !same_fields(a, q) {
                (refused(), Cache { entries: c.entries, floor: now })
            } else {
                let st = cache_step(c.entries, a.nonce, until_of(a.exp), now);
                if st.0 {
                    (Authd { ok: true, who: Who::Mcp, caps: a.caps }, Cache { entries: st.1, floor: now })
                } else {
                    (refused(), Cache { entries: st.1, floor: now })
                }
            },
        }
    }
}

// ------------------------------------------------------------------ the cache's lemmas

proof fn lemma_push_parts(r: Seq<Entry>, e: Entry)
    ensures
        r.push(e).len() > 0,
        r.push(e).drop_last() == r,
        r.push(e).last() == e,
{
    assert(r.push(e).drop_last() =~= r);
}

/// N1: retain keeps a nonce exactly when one of its entries has until >= now.
pub proof fn n1_keep_exactly(s: Seq<Entry>, now: int, n: u128)
    ensures
        holds(keep(s, now), n) == live(s, n, now),
    decreases s.len(),
{
    if s.len() > 0 {
        n1_keep_exactly(s.drop_last(), now, n);
        if s.last().until >= now {
            lemma_push_parts(keep(s.drop_last(), now), s.last());
        }
    }
}

/// An entry live at t, with now <= t, survives retain at now.
proof fn lemma_keep_live(s: Seq<Entry>, now: int, n: u128, t: int)
    requires
        live(s, n, t),
        now <= t,
    ensures
        live(keep(s, now), n, t),
    decreases s.len(),
{
    if s.len() > 0 {
        let r = keep(s.drop_last(), now);
        if s.last().nonce == n && s.last().until >= t {
            lemma_push_parts(r, s.last());
        } else {
            lemma_keep_live(s.drop_last(), now, n, t);
            if s.last().until >= now {
                lemma_push_parts(r, s.last());
            }
        }
    }
}

proof fn lemma_live_push(r: Seq<Entry>, e: Entry, n: u128, t: int)
    requires
        live(r, n, t) || (e.nonce == n && e.until >= t),
    ensures
        live(r.push(e), n, t),
{
    lemma_push_parts(r, e);
}

proof fn lemma_live_holds(s: Seq<Entry>, n: u128, t: int)
    requires
        live(s, n, t),
    ensures
        holds(s, n),
    decreases s.len(),
{
    if s.len() > 0 && !(s.last().nonce == n && s.last().until >= t) {
        lemma_live_holds(s.drop_last(), n, t);
    }
}

/// One call that takes the cache's lock (an assertion, and the key configured): its nonce, exp + 30 (until_of), the
/// clock's reading, and whether verify's other checks and the field check pass at the `now` it gets.
pub struct Op {
    pub nonce: u128,
    pub until: i128,
    pub clock: int,
    pub valid: bool,
}

/// One call under the lock: `now` = max(clock, floor) becomes the floor; verify refuses past exp + 30 = until (its
/// expiry check, assertion_verify.rs V1); a call that passes goes on to retain, the nonce check and the insert.
pub open spec fn op_step(c: Cache, o: Op) -> (bool, Cache) {
    let now = eff_now(o.clock, c.floor);
    if o.valid && now <= o.until {
        let st = cache_step(c.entries, o.nonce, o.until, now);
        (st.0, Cache { entries: st.1, floor: now })
    } else {
        (false, Cache { entries: c.entries, floor: now })
    }
}

/// `Seen::default()`, at a process start.
pub open spec fn start() -> Cache {
    Cache { entries: Seq::empty(), floor: 0 }
}

/// The cache before call k, in lock order.
pub open spec fn state(ops: Seq<Op>, k: nat) -> Cache
    decreases k,
{
    if k == 0 {
        start()
    } else {
        let prev = (k - 1) as nat;
        op_step(state(ops, prev), ops[prev as int]).1
    }
}

/// The `now` call k checks with.
pub open spec fn now_of(ops: Seq<Op>, k: nat) -> int {
    eff_now(ops[k as int].clock, state(ops, k).floor)
}

pub open spec fn accepted(ops: Seq<Op>, k: nat) -> bool {
    op_step(state(ops, k), ops[k as int]).0
}

/// The Op of an authenticate call that verify accepted.
pub open spec fn op_of(q: AskS, a: SignedS) -> Op {
    Op { nonce: a.nonce, until: until_of(a.exp), clock: q.clock, valid: true }
}

/// op_step is authenticate's part under the lock, for an assertion of this request that verify accepted at the
/// check's `now`.
pub proof fn n0_auth_is_op_step(q: AskS, c: Cache, a: SignedS)
    requires
        q.assertion,
        q.key,
        q.verified == Some(a),
        same_fields(a, q),
        eff_now(q.clock, c.floor) <= until_of(a.exp),
    ensures
        auth(q, c).0.ok == op_step(c, op_of(q, a)).0,
        auth(q, c).1 == op_step(c, op_of(q, a)).1,
{
}

proof fn lemma_now_rises(ops: Seq<Op>, k: nat)
    ensures
        state(ops, (k + 1) as nat).floor == now_of(ops, k),
        now_of(ops, k) >= state(ops, k).floor,
{
    assert(state(ops, (k + 1) as nat) == op_step(state(ops, k), ops[k as int]).1);
}

/// N2: the floor makes the checks' `now` non-decreasing in lock order, whatever the clock does.
pub proof fn n2_now_never_goes_back(ops: Seq<Op>, a: nat, b: nat)
    requires
        a <= b,
    ensures
        now_of(ops, a) <= now_of(ops, b),
    decreases b - a,
{
    if a < b {
        let p = (b - 1) as nat;
        n2_now_never_goes_back(ops, a, p);
        lemma_now_rises(ops, p);
        assert((p + 1) as nat == b);
        lemma_now_rises(ops, b);
    }
}

/// After call i accepted its nonce, the entry is live at t up to call k, if no call in between checked past t.
proof fn lemma_stays(ops: Seq<Op>, i: nat, k: nat, t: int)
    requires
        i < k,
        accepted(ops, i),
        t <= ops[i as int].until,
        forall|m: nat| i < m < k ==> #[trigger] now_of(ops, m) <= t,
    ensures
        live(state(ops, k).entries, ops[i as int].nonce, t),
    decreases k,
{
    let n = ops[i as int].nonce;
    let prev = (k - 1) as nat;
    let o = ops[prev as int];
    let c = state(ops, prev);
    let now = eff_now(o.clock, c.floor);
    let kept = keep(c.entries, now);
    assert(state(ops, k) == op_step(c, o).1);
    if k == i + 1 {
        assert(prev == i);
        assert(state(ops, k).entries == kept.push(Entry { nonce: n, until: o.until }));
        lemma_live_push(kept, Entry { nonce: n, until: o.until }, n, t);
    } else {
        lemma_stays(ops, i, prev, t);
        assert(now_of(ops, prev) <= t);
        if o.valid && now <= o.until {
            lemma_keep_live(c.entries, now, n, t);
            if !holds(kept, o.nonce) {
                lemma_live_push(kept, Entry { nonce: o.nonce, until: o.until }, n, t);
            }
        }
    }
}

/// N3: an assertion accepted once is refused by every later call that carries it, with no condition on the clock: a
/// later call checks at a `now` no earlier (N2), so either its entry is still there, or now > exp + 30 and verify
/// refuses.
pub proof fn n3_at_most_once(ops: Seq<Op>, i: nat, j: nat)
    requires
        i < j < ops.len(),
        accepted(ops, i),
        ops[j as int].nonce == ops[i as int].nonce,
        ops[j as int].until == ops[i as int].until,
    ensures
        !accepted(ops, j),
{
    let t = now_of(ops, j);
    if t <= ops[i as int].until {
        assert forall|m: nat| i < m < j implies #[trigger] now_of(ops, m) <= t by {
            n2_now_never_goes_back(ops, m, j);
        }
        lemma_stays(ops, i, j, t);
        lemma_keep_live(state(ops, j).entries, t, ops[i as int].nonce, t);
        lemma_live_holds(keep(state(ops, j).entries, t), ops[i as int].nonce, t);
    }
}

/// N4: the floor closes SDV-04. Call 0 (clock 100) accepts nonce 1 with exp + 30 = 150; call 1 read 151 and took the
/// lock first, raising the floor; call 2 read 150 before it and replays: it checks at 151, past 150, and is refused.
/// A clock stepping back (100, then 90) does not let the same assertion through either.
pub proof fn n4_the_floor_closes_the_race() {
    let empty = Seq::<Entry>::empty();
    assert(keep(empty, 100) == empty);
    assert(!holds(empty, 1));
    let o0 = Op { nonce: 1, until: 150, clock: 100, valid: true };
    let o1 = Op { nonce: 2, until: 1000, clock: 151, valid: true };
    let o2 = Op { nonce: 1, until: 150, clock: 150, valid: true };
    let ops = seq![o0, o1, o2];
    assert(ops[0] == o0 && ops[1] == o1 && ops[2] == o2);
    assert(state(ops, 0) == start());
    assert(accepted(ops, 0));
    n3_at_most_once(ops, 0, 2);
    assert(!accepted(ops, 2));
    let o3 = Op { nonce: 1, until: 150, clock: 90, valid: true };
    let back = seq![o0, o3];
    assert(back[0] == o0 && back[1] == o3);
    assert(state(back, 0) == start());
    assert(accepted(back, 0));
    n3_at_most_once(back, 0, 1);
    assert(!accepted(back, 1));
}

// ------------------------------------------------------------------ what authenticate means

/// A8: no card only for a verified assertion of this request, with a nonce not live at the check's `now`, and
/// `secrets`; the floor is then that `now` and the entry (nonce, exp + 30) is in the cache.
pub proof fn a8_no_card_only_verified(q: AskS, c: Cache, flag: bool)
    requires
        auth(q, c).0.ok,
        !card_needed(who_bytes(auth(q, c).0.who), auth(q, c).0.caps, flag),
    ensures
        q.assertion,
        q.key,
        q.verified is Some,
        same_fields(q.verified.unwrap(), q),
        !live(c.entries, q.verified.unwrap().nonce, eff_now(q.clock, c.floor)),
        member(secrets_cap(), q.verified.unwrap().caps),
        !flag,
        auth(q, c).0.who == Who::Mcp,
        auth(q, c).1 == (Cache {
            entries: keep(c.entries, eff_now(q.clock, c.floor)).push(
                Entry { nonce: q.verified.unwrap().nonce, until: until_of(q.verified.unwrap().exp) },
            ),
            floor: eff_now(q.clock, c.floor),
        }),
{
    if !q.assertion {
        assert(!member(secrets_cap(), Seq::<Seq<u8>>::empty()));
    } else {
        let a = q.verified.unwrap();
        n1_keep_exactly(c.entries, eff_now(q.clock, c.floor), a.nonce);
    }
}

/// A8: a body without an assertion is only a claim; it does not touch the cache or its floor.
pub proof fn a8_body_alone(q: AskS, c: Cache, flag: bool)
    requires
        !q.assertion,
    ensures
        q.kind =~= mcp() ==> !auth(q, c).0.ok,
        auth(q, c).0.caps.len() == 0,
        card_needed(who_bytes(auth(q, c).0.who), auth(q, c).0.caps, flag),
        auth(q, c).1 == c,
{
    assert(!member(secrets_cap(), Seq::<Seq<u8>>::empty()));
}

// ------------------------------------------------------------------ authenticate, as the code does it

pub struct Signed {
    pub caps: Vec<Vec<u8>>,
    pub name: Vec<u8>,
    pub target: Vec<u8>,
    pub project: Option<Vec<u8>>,
    pub environment: Option<Vec<u8>>,
    pub path: Option<Vec<u8>>,
    pub nonce: u128,
    pub exp: i64,
}

pub struct Ask {
    pub kind: Vec<u8>,
    pub name: Vec<u8>,
    pub target: Vec<u8>,
    pub project: Option<Vec<u8>>,
    pub environment: Option<Vec<u8>>,
    pub path: Option<Vec<u8>>,
    pub assertion: bool,
    pub key: bool,
    pub verified: Option<Signed>,
    pub clock: i64,
}

pub open spec fn opt_view(o: Option<Vec<u8>>) -> Option<Seq<u8>> {
    match o {
        Some(v) => Some(v@),
        None => None,
    }
}

pub open spec fn signed_view(s: Signed) -> SignedS {
    SignedS {
        caps: views(s.caps@),
        name: s.name@,
        target: s.target@,
        project: opt_view(s.project),
        environment: opt_view(s.environment),
        path: opt_view(s.path),
        nonce: s.nonce,
        exp: s.exp as int,
    }
}

pub open spec fn ask_view(q: Ask) -> AskS {
    AskS {
        kind: q.kind@,
        name: q.name@,
        target: q.target@,
        project: opt_view(q.project),
        environment: opt_view(q.environment),
        path: opt_view(q.path),
        assertion: q.assertion,
        key: q.key,
        verified: match q.verified {
            Some(s) => Some(signed_view(s)),
            None => None,
        },
        clock: q.clock as int,
    }
}

fn eq_exec(a: &Vec<u8>, b: &Vec<u8>) -> (r: bool)
    ensures
        r == (a@ =~= b@),
{
    if a.len() != b.len() {
        return false;
    }
    let mut i: usize = 0;
    while i < a.len()
        invariant
            a@.len() == b@.len(),
            i <= a@.len(),
            forall|j: int| 0 <= j < i ==> a@[j] == b@[j],
        decreases a.len() - i,
    {
        if a[i] != b[i] {
            proof {
                assert(a@[i as int] != b@[i as int]);
            }
            return false;
        }
        i += 1;
    }
    true
}

fn opt_eq_exec(a: &Option<Vec<u8>>, b: &Option<Vec<u8>>) -> (r: bool)
    ensures
        r == (opt_view(*a) == opt_view(*b)),
{
    match a {
        Some(x) => match b {
            Some(y) => eq_exec(x, y),
            None => false,
        },
        None => match b {
            Some(_) => false,
            None => true,
        },
    }
}

fn mcp_exec() -> (v: Vec<u8>)
    ensures
        v@ == mcp(),
{
    let mut v: Vec<u8> = Vec::new();
    v.push(109);
    v.push(99);
    v.push(112);
    proof {
        assert(v@ =~= mcp());
    }
    v
}

fn chat_exec() -> (v: Vec<u8>)
    ensures
        v@ == chat(),
{
    let mut v: Vec<u8> = Vec::new();
    v.push(99);
    v.push(104);
    v.push(97);
    v.push(116);
    proof {
        assert(v@ =~= chat());
    }
    v
}

fn telegram_exec() -> (v: Vec<u8>)
    ensures
        v@ == telegram(),
{
    let mut v: Vec<u8> = Vec::new();
    v.push(116);
    v.push(101);
    v.push(108);
    v.push(101);
    v.push(103);
    v.push(114);
    v.push(97);
    v.push(109);
    proof {
        assert(v@ =~= telegram());
    }
    v
}

fn web_exec() -> (v: Vec<u8>)
    ensures
        v@ == web(),
{
    let mut v: Vec<u8> = Vec::new();
    v.push(119);
    v.push(101);
    v.push(98);
    proof {
        assert(v@ =~= web());
    }
    v
}

/// `seen.retain(|_, until| *until >= now)`.
fn keep_exec(s: &Vec<Entry>, now: i64) -> (r: Vec<Entry>)
    ensures
        r@ == keep(s@, now as int),
{
    let mut kept: Vec<Entry> = Vec::new();
    let mut i: usize = 0;
    while i < s.len()
        invariant
            i <= s@.len(),
            kept@ == keep(s@.subrange(0, i as int), now as int),
        decreases s.len() - i,
    {
        proof {
            let s1 = s@.subrange(0, i + 1);
            assert(s1.drop_last() =~= s@.subrange(0, i as int));
            assert(s1.last() == s@[i as int]);
        }
        if s[i].until >= now as i128 {
            kept.push(s[i]);
        }
        i += 1;
    }
    proof {
        assert(s@.subrange(0, s@.len() as int) =~= s@);
    }
    kept
}

/// `seen.contains_key(&nonce)`.
fn holds_exec(s: &Vec<Entry>, n: u128) -> (b: bool)
    ensures
        b == holds(s@, n),
{
    let mut found = false;
    let mut i: usize = 0;
    while i < s.len()
        invariant
            i <= s@.len(),
            found == holds(s@.subrange(0, i as int), n),
        decreases s.len() - i,
    {
        proof {
            let s1 = s@.subrange(0, i + 1);
            assert(s1.drop_last() =~= s@.subrange(0, i as int));
            assert(s1.last() == s@[i as int]);
        }
        if s[i].nonce == n {
            found = true;
        }
        i += 1;
    }
    proof {
        assert(s@.subrange(0, s@.len() as int) =~= s@);
    }
    found
}

/// `Ok(caller)` / `Err(())`: whether it is ok and the caller's kind (the capabilities are the assertion's for `mcp`,
/// none otherwise).
pub struct AuthdV {
    pub ok: bool,
    pub who: Who,
}

fn no() -> (r: AuthdV)
    ensures
        r.ok == refused().ok && r.who == refused().who,
{
    AuthdV { ok: false, who: Who::Service }
}

/// `Deliverer::authenticate`, statement for statement. The cache after the call is `r.1` when the call reached the
/// cache (retain, then maybe insert), and `seen` unchanged when it did not (None).
pub fn auth_exec(q: &Ask, seen: &Vec<Entry>, floor: i64) -> (r: (AuthdV, Option<i64>, Option<Vec<Entry>>))
    ensures
        r.0.ok == auth(ask_view(*q), Cache { entries: seen@, floor: floor as int }).0.ok,
        r.0.who == auth(ask_view(*q), Cache { entries: seen@, floor: floor as int }).0.who,
        r.1 is None ==> auth(ask_view(*q), Cache { entries: seen@, floor: floor as int }).1.floor == floor as int,
        r.1 is Some ==> auth(ask_view(*q), Cache { entries: seen@, floor: floor as int }).1.floor == r.1.unwrap() as int,
        r.2 is None ==> auth(ask_view(*q), Cache { entries: seen@, floor: floor as int }).1.entries == seen@,
        r.2 is Some ==> auth(ask_view(*q), Cache { entries: seen@, floor: floor as int }).1.entries == r.2.unwrap()@,
{
    if !q.assertion {
        let m = mcp_exec();
        if eq_exec(&q.kind, &m) {
            return (no(), None, None);
        }
        let c = chat_exec();
        let t = telegram_exec();
        let w = web_exec();
        let who = if eq_exec(&q.kind, &c) {
            Who::Chat
        } else if eq_exec(&q.kind, &t) {
            Who::Telegram
        } else if eq_exec(&q.kind, &w) {
            Who::Web
        } else {
            Who::Service
        };
        return (AuthdV { ok: true, who }, None, None);
    }
    if !q.key {
        return (no(), None, None);
    }
    // The lock is taken here: one `now`, never below the floor, which it becomes.
    let now: i64 = if q.clock > floor {
        q.clock
    } else {
        floor
    };
    match &q.verified {
        None => (no(), Some(now), None),
        Some(a) => {
            let same = eq_exec(&a.name, &q.name) && eq_exec(&a.target, &q.target) && opt_eq_exec(
                &a.project,
                &q.project,
            ) && opt_eq_exec(&a.environment, &q.environment) && opt_eq_exec(&a.path, &q.path);
            if !same {
                return (no(), Some(now), None);
            }
            let mut kept = keep_exec(seen, now);
            if holds_exec(&kept, a.nonce) {
                (no(), Some(now), Some(kept))
            } else {
                // `a.exp.saturating_add(SKEW_SECS)`.
                let until: i128 = if a.exp > i64::MAX - 30 {
                    i64::MAX as i128
                } else {
                    a.exp as i128 + 30
                };
                kept.push(Entry { nonce: a.nonce, until });
                (AuthdV { ok: true, who: Who::Mcp }, Some(now), Some(kept))
            }
        },
    }
}

// ------------------------------------------------------------------ not vacuous

pub open spec fn one_device(online: bool, proven: bool) -> Seq<Dev> {
    seq![Dev { online, proven }]
}

/// A request that passes every gate, but for what the arguments change.
pub open spec fn obs(needs_card: bool, card: CardState, hello: Hello, deadline: Option<Phase>) -> ObsS {
    ObsS {
        target_listed: true,
        resolved: Resolved::One,
        needs_card,
        approvals: true,
        card,
        tailnet: true,
        devices: one_device(true, true),
        mac_on: true,
        hello,
        fetched_ok: true,
        value_len: 32,
        unreadable: false,
        wrote: Wrote::Verified,
        checked: true,
        deadline,
    }
}

pub proof fn witness_gate() {
    let unlocked = Hello::Answered(Console::Unlocked);
    assert(present(one_device(true, true)[0]));
    assert(presence(one_device(true, true)) == Some(0int)) by {
        reveal_with_fuel(first_from, 2);
    }
    // Done, verified: fetched and sent.
    let ok = obs(false, CardState::None, unlocked, None);
    assert(stop_at(ok) == 8);
    assert(run(ok) == Outcome { fetched: true, sent: true, reply: Reply::Done(true) });
    // A locked Mac: refused at step 4, nothing fetched.
    let locked = obs(false, CardState::None, Hello::Answered(Console::Locked), None);
    assert(stop_at(locked) == 4);
    assert(run(locked) == Outcome { fetched: false, sent: false, reply: Reply::Refused(Why::Locked) });
    // An open card: pending, nothing fetched.
    let open = obs(true, CardState::Waiting, unlocked, None);
    assert(stop_at(open) == 2);
    assert(run(open) == Outcome { fetched: false, sent: false, reply: Reply::Pending });
    // The deadline in the fetch: fetched, nothing sent, and the reply says so.
    let slow = obs(false, CardState::None, unlocked, Some(Phase::Fetch));
    assert(stop_at(slow) == 5);
    assert(run(slow) == Outcome { fetched: true, sent: false, reply: Reply::Refused(Why::TooSlow) });
    // The deadline in the deliver: sent, "may or may not have".
    let late = obs(false, CardState::None, unlocked, Some(Phase::Deliver));
    assert(stop_at(late) == 7);
    assert(run(late) == Outcome { fetched: true, sent: true, reply: Reply::Refused(Why::Late) });
}

pub proof fn witness_auth() {
    let n = seq![78u8];
    let t = seq![84u8];
    let caps = seq![secrets_cap()];
    let a = SignedS {
        caps,
        name: n,
        target: t,
        project: None,
        environment: None,
        path: None,
        nonce: 7,
        exp: 1000,
    };
    let q = AskS {
        kind: mcp(),
        name: n,
        target: t,
        project: None,
        environment: None,
        path: None,
        assertion: true,
        key: true,
        verified: Some(a),
        clock: 900,
    };
    let empty = Seq::<Entry>::empty();
    let c0 = Cache { entries: empty, floor: 0 };
    // Accepted, no card; the floor becomes 900.
    assert(eff_now(900, 0) == 900);
    assert(keep(empty, 900) == empty);
    assert(!holds(empty, 7));
    assert(same_fields(a, q));
    assert(auth(q, c0).0.ok);
    assert(auth(q, c0).0.who == Who::Mcp);
    assert(caps[0] == secrets_cap());
    assert(member(secrets_cap(), caps));
    assert(!card_needed(who_bytes(auth(q, c0).0.who), auth(q, c0).0.caps, false));
    // The same assertion again: refused.
    let e = Entry { nonce: 7, until: 1030 };
    assert(until_of(1000) == 1030);
    let s1 = empty.push(e);
    let c1 = Cache { entries: s1, floor: 900 };
    assert(auth(q, c0).1 == c1);
    lemma_push_parts(empty, e);
    assert(keep(s1, 900) == s1);
    assert(holds(s1, 7));
    assert(!auth(q, c1).0.ok);
    // The body alone, claiming mcp: refused.
    let bare = AskS {
        kind: mcp(),
        name: n,
        target: t,
        project: None,
        environment: None,
        path: None,
        assertion: false,
        key: true,
        verified: None,
        clock: 900,
    };
    assert(!auth(bare, c0).0.ok);
    // A service claiming `secrets` with no assertion: a caller, with a card.
    let svc = AskS {
        kind: service(),
        name: n,
        target: t,
        project: None,
        environment: None,
        path: None,
        assertion: false,
        key: true,
        verified: None,
        clock: 900,
    };
    assert(service()[0] != mcp()[0]);
    assert(!(service() =~= mcp()));
    assert(auth(svc, c0).0.ok);
    a8_body_alone(svc, c0, false);
    assert(card_needed(who_bytes(auth(svc, c0).0.who), auth(svc, c0).0.caps, false));
}

fn main() {
}

} // verus!
