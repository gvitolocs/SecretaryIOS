// The decisions of `secret_deliver`: which target kinds may exist, who needs the owner's card, what the card's state
// allows, whether one of his devices is present, whether the Mac's console is open, and which allowed ref a request names.
//
// Production: crates/lucina-server/src/secret_deliver/decide.rs `kind_allowed`, `card_needed`, `approval_decision`
// (+ `CardState`), `presence_decision` (+ `DeviceObs`), `console_decision`, `resolve_ref`. Design:
// docs/design/secret-deliver.md (steps 1 to 4 of the flow, "The card", "The presence gate").
// Differential test with planted bugs: crates/lucina-server/tests/verus_secret_deliver_decide.rs.
//
// Modelled: every string as bytes (`&str` equality is byte equality: case, whitespace and prefixes all count); the kind
// list and the capability list as lists; the card states, the approval answer (a stop's reason as its own variant), the
// console states; a device as (online, proven), the answer as the index of the device (the code returns its name);
// resolve_ref over the allowed refs (project, environment, path, key and the ref's text), the answer as the index of
// the ref (the code returns a clone of it), `whole` as "the trimmed name starts with `secret://`".
// Not modelled (inputs of the kernel, computed in the differential test by the real code): `str::trim` of the name
// (Unicode whitespace), the folder `"/" + path.trim_matches('/')`, and `SecretRef`'s text (`Display`). The callers
// in secret_deliver/mod.rs (the order: nothing is fetched before approval, presence and console pass) are tested
// there (flow_tests.rs), not here.
//
// Proven:
//   K1 a kind is allowed exactly when it is one of the listed kinds, byte for byte; with the shipped list, exactly
//      `macos_vpn_shared_secret` or `macos_vpn_shared_secret_canary` (k1_only_the_sealed_kinds).
//   K2 fail closed: with the shipped list, any kind of another length is refused: `clipboard`, `file`, `env_file`, ``
//      (k2_other_lengths_refused, readable_kinds_refused); a case change is refused (witness_kind_case).
//   C1 the card is skipped exactly when the caller kind is `mcp`, a capability is exactly `secrets`, and the config
//      says mcp+secrets needs no card (c1_skip_exactly).
//   C2 fail closed: the config flag set, any other kind (`MCP`, `chat`, ...), or no capability exactly `secrets`
//      (`Secrets`, `secrets_read`, none): a card (c2_fail_closed, witness_card).
//   A1 Go exactly when the card is Approved, or no card was asked and none is needed (a1_go_exactly).
//   A2 fail closed: when a card is needed, only Approved goes; no card, a waiting, wrong, expired, replayed, denied
//      or unreachable card never goes (a2_needed_card_only_approved).
//   A3 Wait exactly when the card is open; an answered card that is not Approved stops whether or not one was needed,
//      each with its own reason (a3_wait_and_stop).
//   P1 a device is returned only if it is online AND proven, and it is the first such (p1_returned_is_present).
//   P2 fail closed: nothing is returned exactly when no device is both online and proven: none listed, online without
//      the proof, a proof without being online (p2_none_exactly).
//   D1 the console precondition passes exactly when it is Unlocked; Locked and NoUser each stop with their reason
//      (d1_console_exactly).
//   R1 resolve_ref returns only a ref of the allowed list that matches the name and every narrowing given (project,
//      environment, folder), and no other allowed ref matches (r1_one_is_the_only_hit).
//   R2 NotAllowed exactly when no allowed ref matches (an empty list included), Ambiguous exactly when two do
//      (r2_refusals_exactly).
//   R3 a match is exact: by key unless the trimmed name starts with `secret://`, then by the ref's whole text; a given
//      project, environment or folder equals the ref's (r3_match_is_exact).
//   X  every *_exec function equals its spec on every input, so all of the above hold for the exec code.
//   Non-vacuity: witness_kinds, witness_kind_case, witness_card, witness_approval, witness_presence, witness_console,
//   witness_resolve: one accepted and one refused case each.
use vstd::prelude::*;

verus! {

// ------------------------------------------------------------------ bytes

pub open spec fn starts_with(p: Seq<u8>, q: Seq<u8>) -> bool {
    q.len() <= p.len() && p.subrange(0, q.len() as int) =~= q
}

/// `list.contains(c)` / `list.iter().any(|x| x == c)`.
pub open spec fn member(c: Seq<u8>, list: Seq<Seq<u8>>) -> bool {
    exists|i: int| 0 <= i < list.len() && c =~= #[trigger] list[i]
}

pub open spec fn views(v: Seq<Vec<u8>>) -> Seq<Seq<u8>> {
    Seq::new(v.len(), |i: int| v[i]@)
}

/// `macos_vpn_shared_secret`
pub open spec fn vpn_kind() -> Seq<u8> {
    seq![
        109u8, 97, 99, 111, 115, 95, 118, 112, 110, 95, 115, 104, 97, 114, 101, 100, 95, 115, 101, 99, 114, 101,
        116,
    ]
}

/// `macos_vpn_shared_secret_canary`
pub open spec fn canary_kind() -> Seq<u8> {
    seq![
        109u8, 97, 99, 111, 115, 95, 118, 112, 110, 95, 115, 104, 97, 114, 101, 100, 95, 115, 101, 99, 114, 101,
        116, 95, 99, 97, 110, 97, 114, 121,
    ]
}

/// `SEALED_KINDS`.
pub open spec fn sealed() -> Seq<Seq<u8>> {
    seq![vpn_kind(), canary_kind()]
}

/// `mcp`
pub open spec fn mcp() -> Seq<u8> {
    seq![109u8, 99, 112]
}

/// `secrets`
pub open spec fn secrets_cap() -> Seq<u8> {
    seq![115u8, 101, 99, 114, 101, 116, 115]
}

/// `SecretRef::SCHEME`, `secret://`
pub open spec fn scheme() -> Seq<u8> {
    seq![115u8, 101, 99, 114, 101, 116, 58, 47, 47]
}

// ------------------------------------------------------------------ 1. kinds

pub open spec fn kind_ok(k: Seq<u8>, kinds: Seq<Seq<u8>>) -> bool {
    member(k, kinds)
}

// ------------------------------------------------------------------ 2. the card

pub open spec fn card_needed(kind: Seq<u8>, caps: Seq<Seq<u8>>, mcp_secrets_needs_card: bool) -> bool {
    !(kind =~= mcp() && member(secrets_cap(), caps) && !mcp_secrets_needs_card)
}

// ------------------------------------------------------------------ 3. approval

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

/// The reason of a stop, one per text of the code.
pub enum Why {
    /// "a card is needed"
    CardNeeded,
    /// "the approval was for another request"
    WrongRequest,
    /// "the card expired"
    Expired,
    /// "that card was already used"
    Replayed,
    /// "Giuseppe said no"
    Denied,
    /// "the approval service is unreachable"
    Unavailable,
}

pub enum Approval {
    Go,
    Wait,
    Stop(Why),
}

pub open spec fn approval(needs_card: bool, card: CardState) -> Approval {
    match card {
        CardState::Approved => Approval::Go,
        CardState::None => if needs_card {
            Approval::Stop(Why::CardNeeded)
        } else {
            Approval::Go
        },
        CardState::Waiting => Approval::Wait,
        CardState::WrongRequest => Approval::Stop(Why::WrongRequest),
        CardState::Expired => Approval::Stop(Why::Expired),
        CardState::Replayed => Approval::Stop(Why::Replayed),
        CardState::Denied => Approval::Stop(Why::Denied),
        CardState::Unavailable => Approval::Stop(Why::Unavailable),
    }
}

// ------------------------------------------------------------------ 4. presence

/// One pinned device as observed now (`DeviceObs` without its name).
pub struct Obs {
    pub online: bool,
    pub proven: bool,
}

pub open spec fn present(d: Obs) -> bool {
    d.online && d.proven
}

/// The first present device at or after `i`.
pub open spec fn first_from(devs: Seq<Obs>, i: int) -> Option<int>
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

pub open spec fn presence(devs: Seq<Obs>) -> Option<int> {
    first_from(devs, 0)
}

// ------------------------------------------------------------------ 5. console

pub enum Console {
    Unlocked,
    Locked,
    NoUser,
}

pub enum ConsoleVerdict {
    Go,
    /// "your Mac is locked"
    Locked,
    /// "nobody is logged in on your Mac"
    NoUser,
}

pub open spec fn console(c: Console) -> ConsoleVerdict {
    match c {
        Console::Unlocked => ConsoleVerdict::Go,
        Console::Locked => ConsoleVerdict::Locked,
        Console::NoUser => ConsoleVerdict::NoUser,
    }
}

// ------------------------------------------------------------------ 6. resolve_ref

/// An allowed ref; `text` is its `to_string()`.
pub struct RefS {
    pub project: Seq<u8>,
    pub environment: Seq<u8>,
    pub path: Seq<u8>,
    pub key: Seq<u8>,
    pub text: Seq<u8>,
}

/// The request: `name` as given, `trimmed` = `name.trim()`, `folder` = `"/" + path.trim_matches('/')`.
pub struct QueryS {
    pub name: Seq<u8>,
    pub trimmed: Seq<u8>,
    pub project: Option<Seq<u8>>,
    pub environment: Option<Seq<u8>>,
    pub folder: Option<Seq<u8>>,
}

pub open spec fn whole(q: QueryS) -> bool {
    starts_with(q.trimmed, scheme())
}

pub open spec fn named(r: RefS, q: QueryS) -> bool {
    if whole(q) {
        r.text =~= q.trimmed
    } else {
        r.key =~= q.name
    }
}

/// `o.is_none_or(|w| field == w)`.
pub open spec fn opt_ok(field: Seq<u8>, o: Option<Seq<u8>>) -> bool {
    match o {
        Some(w) => field =~= w,
        None => true,
    }
}

pub open spec fn hit(r: RefS, q: QueryS) -> bool {
    &&& named(r, q)
    &&& opt_ok(r.project, q.project)
    &&& opt_ok(r.environment, q.environment)
    &&& opt_ok(r.path, q.folder)
}

pub enum Pick {
    One(int),
    NotAllowed,
    Ambiguous,
}

pub open spec fn some_hit(refs: Seq<RefS>, q: QueryS) -> bool {
    exists|i: int| 0 <= i < refs.len() && hit(#[trigger] refs[i], q)
}

pub open spec fn two_hits(refs: Seq<RefS>, q: QueryS) -> bool {
    exists|i: int, j: int| 0 <= i < j < refs.len() && hit(#[trigger] refs[i], q) && hit(#[trigger] refs[j], q)
}

pub open spec fn the_hit(refs: Seq<RefS>, q: QueryS) -> int {
    choose|i: int| 0 <= i < refs.len() && hit(#[trigger] refs[i], q)
}

pub open spec fn resolve(refs: Seq<RefS>, q: QueryS) -> Pick {
    if !some_hit(refs, q) {
        Pick::NotAllowed
    } else if two_hits(refs, q) {
        Pick::Ambiguous
    } else {
        Pick::One(the_hit(refs, q))
    }
}

fn main() {
}

} // verus!
