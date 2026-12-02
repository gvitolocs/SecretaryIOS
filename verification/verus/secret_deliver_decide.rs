// The decisions of `secret_deliver`: which target kinds may exist, who needs the owner's card, what the card's
// state allows, whether one of his devices is present, whether the Mac's console is open, and which allowed ref a
// request names.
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
        116
    ]
}

/// `macos_vpn_shared_secret_canary`
pub open spec fn canary_kind() -> Seq<u8> {
    seq![
        109u8, 97, 99, 111, 115, 95, 118, 112, 110, 95, 115, 104, 97, 114, 101, 100, 95, 115, 101, 99, 114, 101,
        116, 95, 99, 97, 110, 97, 114, 121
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

// ------------------------------------------------------------------ what that means

/// K1.
pub proof fn k1_only_the_sealed_kinds(k: Seq<u8>)
    ensures
        kind_ok(k, sealed()) <==> (k =~= vpn_kind() || k =~= canary_kind()),
{
    let s = sealed();
    assert(s.len() == 2);
    assert(s[0] == vpn_kind());
    assert(s[1] == canary_kind());
}

/// K2: the shipped kinds are 23 and 30 bytes long; any other length is refused.
pub proof fn k2_other_lengths_refused(k: Seq<u8>)
    requires
        k.len() != 23,
        k.len() != 30,
    ensures
        !kind_ok(k, sealed()),
{
    k1_only_the_sealed_kinds(k);
    assert(vpn_kind().len() == 23);
    assert(canary_kind().len() == 30);
}

/// K2: the readable kinds of the design.
pub proof fn readable_kinds_refused()
    ensures
        !kind_ok(seq![99u8, 108, 105, 112, 98, 111, 97, 114, 100], sealed()),  // clipboard
        !kind_ok(seq![102u8, 105, 108, 101], sealed()),  // file
        !kind_ok(seq![101u8, 110, 118, 95, 102, 105, 108, 101], sealed()),  // env_file
        !kind_ok(Seq::<u8>::empty(), sealed()),
{
    k2_other_lengths_refused(seq![99u8, 108, 105, 112, 98, 111, 97, 114, 100]);
    k2_other_lengths_refused(seq![102u8, 105, 108, 101]);
    k2_other_lengths_refused(seq![101u8, 110, 118, 95, 102, 105, 108, 101]);
    k2_other_lengths_refused(Seq::<u8>::empty());
}

/// C1.
pub proof fn c1_skip_exactly(kind: Seq<u8>, caps: Seq<Seq<u8>>, flag: bool)
    ensures
        !card_needed(kind, caps, flag) <==> (kind =~= mcp() && member(secrets_cap(), caps) && !flag),
{
}

/// C2.
pub proof fn c2_fail_closed(kind: Seq<u8>, caps: Seq<Seq<u8>>, flag: bool)
    ensures
        flag ==> card_needed(kind, caps, flag),
        !(kind =~= mcp()) ==> card_needed(kind, caps, flag),
        (forall|i: int| 0 <= i < caps.len() ==> !(secrets_cap() =~= #[trigger] caps[i])) ==> card_needed(
            kind,
            caps,
            flag,
        ),
{
}

/// A1.
pub proof fn a1_go_exactly(needs_card: bool, card: CardState)
    ensures
        approval(needs_card, card) == Approval::Go <==> (card == CardState::Approved || (card == CardState::None
            && !needs_card)),
{
}

/// A2.
pub proof fn a2_needed_card_only_approved(card: CardState)
    ensures
        approval(true, card) == Approval::Go <==> card == CardState::Approved,
{
}

/// A3.
pub proof fn a3_wait_and_stop(needs_card: bool, card: CardState)
    ensures
        approval(needs_card, card) == Approval::Wait <==> card == CardState::Waiting,
        needs_card && card == CardState::None ==> approval(needs_card, card) == Approval::Stop(Why::CardNeeded),
        card == CardState::WrongRequest ==> approval(needs_card, card) == Approval::Stop(Why::WrongRequest),
        card == CardState::Expired ==> approval(needs_card, card) == Approval::Stop(Why::Expired),
        card == CardState::Replayed ==> approval(needs_card, card) == Approval::Stop(Why::Replayed),
        card == CardState::Denied ==> approval(needs_card, card) == Approval::Stop(Why::Denied),
        card == CardState::Unavailable ==> approval(needs_card, card) == Approval::Stop(Why::Unavailable),
{
}

proof fn lemma_first_from(devs: Seq<Obs>, i: int)
    requires
        0 <= i <= devs.len(),
    ensures
        first_from(devs, i) matches Some(k) ==> i <= k < devs.len() && present(devs[k]) && forall|j: int|
            i <= j < k ==> !present(#[trigger] devs[j]),
        first_from(devs, i) is None ==> forall|j: int| i <= j < devs.len() ==> !present(#[trigger] devs[j]),
    decreases devs.len() - i,
{
    if i < devs.len() && !present(devs[i]) {
        lemma_first_from(devs, i + 1);
    }
}

/// P1.
pub proof fn p1_returned_is_present(devs: Seq<Obs>)
    ensures
        presence(devs) matches Some(k) ==> 0 <= k < devs.len() && devs[k].online && devs[k].proven && forall|
            j: int,
        |
            0 <= j < k ==> !present(#[trigger] devs[j]),
{
    lemma_first_from(devs, 0);
}

/// P2.
pub proof fn p2_none_exactly(devs: Seq<Obs>)
    ensures
        presence(devs) is None <==> forall|j: int|
            0 <= j < devs.len() ==> !(#[trigger] devs[j]).online || !devs[j].proven,
{
    lemma_first_from(devs, 0);
}

/// D1.
pub proof fn d1_console_exactly(c: Console)
    ensures
        console(c) == ConsoleVerdict::Go <==> c == Console::Unlocked,
        c == Console::Locked ==> console(c) == ConsoleVerdict::Locked,
        c == Console::NoUser ==> console(c) == ConsoleVerdict::NoUser,
{
}

/// R1.
pub proof fn r1_one_is_the_only_hit(refs: Seq<RefS>, q: QueryS)
    ensures
        resolve(refs, q) matches Pick::One(i) ==> 0 <= i < refs.len() && hit(refs[i], q) && forall|j: int|
            0 <= j < refs.len() && j != i ==> !hit(#[trigger] refs[j], q),
{
    if resolve(refs, q) is One {
        let i = the_hit(refs, q);
        assert(0 <= i < refs.len() && hit(refs[i], q));
        assert forall|j: int| 0 <= j < refs.len() && j != i implies !hit(#[trigger] refs[j], q) by {
            if hit(refs[j], q) {
                assert(two_hits(refs, q));
            }
        }
    }
}

/// R2.
pub proof fn r2_refusals_exactly(refs: Seq<RefS>, q: QueryS)
    ensures
        resolve(refs, q) == Pick::NotAllowed <==> forall|i: int|
            0 <= i < refs.len() ==> !hit(#[trigger] refs[i], q),
        resolve(refs, q) == Pick::Ambiguous <==> exists|i: int, j: int|
            0 <= i < j < refs.len() && hit(#[trigger] refs[i], q) && hit(#[trigger] refs[j], q),
        refs.len() == 0 ==> resolve(refs, q) == Pick::NotAllowed,
{
}

/// R3.
pub proof fn r3_match_is_exact(r: RefS, q: QueryS)
    requires
        hit(r, q),
    ensures
        !starts_with(q.trimmed, scheme()) ==> r.key =~= q.name,
        starts_with(q.trimmed, scheme()) ==> r.text =~= q.trimmed,
        q.project matches Some(p) ==> r.project =~= p,
        q.environment matches Some(e) ==> r.environment =~= e,
        q.folder matches Some(f) ==> r.path =~= f,
{
}

// ------------------------------------------------------------------ the code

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

fn starts_with_exec(p: &Vec<u8>, q: &Vec<u8>) -> (r: bool)
    ensures
        r == starts_with(p@, q@),
{
    if q.len() > p.len() {
        return false;
    }
    let mut i: usize = 0;
    while i < q.len()
        invariant
            q@.len() <= p@.len(),
            i <= q@.len(),
            forall|j: int| 0 <= j < i ==> p@[j] == q@[j],
        decreases q.len() - i,
    {
        if p[i] != q[i] {
            proof {
                assert(p@.subrange(0, q@.len() as int)[i as int] != q@[i as int]);
            }
            return false;
        }
        i += 1;
    }
    proof {
        assert(p@.subrange(0, q@.len() as int) =~= q@);
    }
    true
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

fn secrets_exec() -> (v: Vec<u8>)
    ensures
        v@ == secrets_cap(),
{
    let mut v: Vec<u8> = Vec::new();
    v.push(115);
    v.push(101);
    v.push(99);
    v.push(114);
    v.push(101);
    v.push(116);
    v.push(115);
    proof {
        assert(v@ =~= secrets_cap());
    }
    v
}

fn scheme_exec() -> (v: Vec<u8>)
    ensures
        v@ == scheme(),
{
    let mut v: Vec<u8> = Vec::new();
    v.push(115);
    v.push(101);
    v.push(99);
    v.push(114);
    v.push(101);
    v.push(116);
    v.push(58);
    v.push(47);
    v.push(47);
    proof {
        assert(v@ =~= scheme());
    }
    v
}

fn member_exec(c: &Vec<u8>, list: &Vec<Vec<u8>>) -> (r: bool)
    ensures
        r == member(c@, views(list@)),
{
    let ghost vs = views(list@);
    let mut i: usize = 0;
    while i < list.len()
        invariant
            i <= list@.len(),
            vs == views(list@),
            forall|j: int| 0 <= j < i ==> !(c@ =~= #[trigger] vs[j]),
        decreases list.len() - i,
    {
        proof {
            assert(vs[i as int] == list@[i as int]@);
        }
        if eq_exec(c, &list[i]) {
            return true;
        }
        i += 1;
    }
    false
}

/// `kind_allowed`: `kinds` is `SEALED_KINDS`.
pub fn kind_allowed_exec(k: &Vec<u8>, kinds: &Vec<Vec<u8>>) -> (r: bool)
    ensures
        r == kind_ok(k@, views(kinds@)),
{
    member_exec(k, kinds)
}

/// `card_needed`.
pub fn card_needed_exec(kind: &Vec<u8>, caps: &Vec<Vec<u8>>, mcp_secrets_needs_card: bool) -> (r: bool)
    ensures
        r == card_needed(kind@, views(caps@), mcp_secrets_needs_card),
{
    let m = mcp_exec();
    let s = secrets_exec();
    let skips = eq_exec(kind, &m) && member_exec(&s, caps) && !mcp_secrets_needs_card;
    !skips
}

/// `approval_decision`.
pub fn approval_exec(needs_card: bool, card: CardState) -> (r: Approval)
    ensures
        r == approval(needs_card, card),
{
    match card {
        CardState::Approved => Approval::Go,
        CardState::None => {
            if needs_card {
                Approval::Stop(Why::CardNeeded)
            } else {
                Approval::Go
            }
        },
        CardState::Waiting => Approval::Wait,
        CardState::WrongRequest => Approval::Stop(Why::WrongRequest),
        CardState::Expired => Approval::Stop(Why::Expired),
        CardState::Replayed => Approval::Stop(Why::Replayed),
        CardState::Denied => Approval::Stop(Why::Denied),
        CardState::Unavailable => Approval::Stop(Why::Unavailable),
    }
}

/// `presence_decision`: the index of the device whose name the code returns.
pub fn presence_exec(devs: &Vec<Obs>) -> (r: Option<usize>)
    ensures
        r matches Some(i) ==> presence(devs@) == Some(i as int),
        r is None ==> presence(devs@) is None,
{
    let mut i: usize = 0;
    while i < devs.len()
        invariant
            i <= devs@.len(),
            first_from(devs@, 0) == first_from(devs@, i as int),
        decreases devs.len() - i,
    {
        if devs[i].online && devs[i].proven {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// `console_decision`.
pub fn console_exec(c: Console) -> (r: ConsoleVerdict)
    ensures
        r == console(c),
{
    match c {
        Console::Unlocked => ConsoleVerdict::Go,
        Console::Locked => ConsoleVerdict::Locked,
        Console::NoUser => ConsoleVerdict::NoUser,
    }
}

pub struct RefV {
    pub project: Vec<u8>,
    pub environment: Vec<u8>,
    pub path: Vec<u8>,
    pub key: Vec<u8>,
    pub text: Vec<u8>,
}

pub struct QueryV {
    pub name: Vec<u8>,
    pub trimmed: Vec<u8>,
    pub project: Option<Vec<u8>>,
    pub environment: Option<Vec<u8>>,
    pub folder: Option<Vec<u8>>,
}

pub open spec fn ref_view(r: RefV) -> RefS {
    RefS { project: r.project@, environment: r.environment@, path: r.path@, key: r.key@, text: r.text@ }
}

pub open spec fn refs_view(v: Seq<RefV>) -> Seq<RefS> {
    Seq::new(v.len(), |i: int| ref_view(v[i]))
}

pub open spec fn opt_view(o: Option<Vec<u8>>) -> Option<Seq<u8>> {
    match o {
        Some(v) => Some(v@),
        None => None,
    }
}

pub open spec fn query_view(q: QueryV) -> QueryS {
    QueryS {
        name: q.name@,
        trimmed: q.trimmed@,
        project: opt_view(q.project),
        environment: opt_view(q.environment),
        folder: opt_view(q.folder),
    }
}

pub enum PickExec {
    One(usize),
    NotAllowed,
    Ambiguous,
}

pub open spec fn pick_view(p: PickExec) -> Pick {
    match p {
        PickExec::One(i) => Pick::One(i as int),
        PickExec::NotAllowed => Pick::NotAllowed,
        PickExec::Ambiguous => Pick::Ambiguous,
    }
}

fn opt_ok_exec(field: &Vec<u8>, o: &Option<Vec<u8>>) -> (r: bool)
    ensures
        r == opt_ok(field@, opt_view(*o)),
{
    match o {
        Some(w) => eq_exec(field, w),
        None => true,
    }
}

fn hit_exec(r: &RefV, q: &QueryV, whole_name: bool) -> (b: bool)
    requires
        whole_name == whole(query_view(*q)),
    ensures
        b == hit(ref_view(*r), query_view(*q)),
{
    let by_name = if whole_name {
        eq_exec(&r.text, &q.trimmed)
    } else {
        eq_exec(&r.key, &q.name)
    };
    by_name && opt_ok_exec(&r.project, &q.project) && opt_ok_exec(&r.environment, &q.environment)
        && opt_ok_exec(&r.path, &q.folder)
}

/// The first allowed ref at or after `from` that the request names.
fn first_hit(refs: &Vec<RefV>, q: &QueryV, whole_name: bool, from: usize) -> (r: Option<usize>)
    requires
        from <= refs@.len(),
        whole_name == whole(query_view(*q)),
    ensures
        r matches Some(k) ==> from <= k < refs@.len() && hit(refs_view(refs@)[k as int], query_view(*q))
            && forall|m: int| from <= m < k ==> !hit(#[trigger] refs_view(refs@)[m], query_view(*q)),
        r is None ==> forall|m: int|
            from <= m < refs@.len() ==> !hit(#[trigger] refs_view(refs@)[m], query_view(*q)),
{
    let ghost rv = refs_view(refs@);
    let ghost qv = query_view(*q);
    let mut i: usize = from;
    while i < refs.len()
        invariant
            from <= i <= refs@.len(),
            rv == refs_view(refs@),
            qv == query_view(*q),
            whole_name == whole(qv),
            forall|m: int| from <= m < i ==> !hit(#[trigger] rv[m], qv),
        decreases refs.len() - i,
    {
        proof {
            assert(rv[i as int] == ref_view(refs@[i as int]));
        }
        if hit_exec(&refs[i], q, whole_name) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// `resolve_ref`: the index of the ref the code returns a clone of.
pub fn resolve_exec(refs: &Vec<RefV>, q: &QueryV) -> (r: PickExec)
    ensures
        pick_view(r) == resolve(refs_view(refs@), query_view(*q)),
{
    let ghost rv = refs_view(refs@);
    let ghost qv = query_view(*q);
    let n = refs.len();
    let sch = scheme_exec();
    let whole_name = starts_with_exec(&q.trimmed, &sch);
    match first_hit(refs, q, whole_name, 0) {
        None => {
            proof {
                assert(!some_hit(rv, qv));
            }
            PickExec::NotAllowed
        },
        Some(i) => {
            proof {
                assert(i < n);
                assert(hit(rv[i as int], qv));
                assert(some_hit(rv, qv));
            }
            match first_hit(refs, q, whole_name, i + 1) {
                Some(j) => {
                    proof {
                        assert(hit(rv[i as int], qv) && hit(rv[j as int], qv));
                        assert(two_hits(rv, qv));
                    }
                    PickExec::Ambiguous
                },
                None => {
                    proof {
                        assert(!two_hits(rv, qv));
                        let c = the_hit(rv, qv);
                        assert(0 <= c < rv.len() && hit(rv[c], qv));
                        assert(c == i);
                    }
                    PickExec::One(i)
                },
            }
        },
    }
}

// ------------------------------------------------------------------ not vacuous

/// Both shipped kinds are allowed; the readable ones are refused (readable_kinds_refused).
pub proof fn witness_kinds() {
    k1_only_the_sealed_kinds(vpn_kind());
    k1_only_the_sealed_kinds(canary_kind());
    assert(kind_ok(vpn_kind(), sealed()));
    assert(kind_ok(canary_kind(), sealed()));
    readable_kinds_refused();
}

/// `Macos_vpn_shared_secret` (one byte's case) is refused.
pub proof fn witness_kind_case() {
    let k = vpn_kind().update(0, 77u8);
    assert(vpn_kind().len() == 23);
    assert(canary_kind().len() == 30);
    assert(k.len() == 23);
    assert(k[0] == 77u8);
    assert(vpn_kind()[0] == 109u8);
    assert(!(k =~= vpn_kind()));
    assert(!(k =~= canary_kind()));
    k1_only_the_sealed_kinds(k);
    assert(!kind_ok(k, sealed()));
}

/// mcp + [secrets] + no card configured: skipped. The flag set, `MCP`, `[Secrets]`, no capability: a card.
pub proof fn witness_card() {
    let caps = seq![secrets_cap()];
    assert(caps[0] == secrets_cap());
    assert(member(secrets_cap(), caps));
    assert(!card_needed(mcp(), caps, false));
    assert(card_needed(mcp(), caps, true));
    let upper = seq![77u8, 67, 80];
    assert(upper[0] != mcp()[0]);
    assert(!(upper =~= mcp()));
    assert(card_needed(upper, caps, false));
    let caps2 = seq![seq![83u8, 101, 99, 114, 101, 116, 115]];
    assert(caps2[0][0] != secrets_cap()[0]);
    assert(!(secrets_cap() =~= caps2[0]));
    assert(!member(secrets_cap(), caps2));
    assert(card_needed(mcp(), caps2, false));
    assert(!member(secrets_cap(), Seq::<Seq<u8>>::empty()));
    assert(card_needed(mcp(), Seq::<Seq<u8>>::empty(), false));
}

pub proof fn witness_approval() {
    assert(approval(true, CardState::Approved) == Approval::Go);
    assert(approval(false, CardState::None) == Approval::Go);
    assert(approval(true, CardState::None) == Approval::Stop(Why::CardNeeded));
    assert(approval(false, CardState::Denied) == Approval::Stop(Why::Denied));
    assert(approval(true, CardState::Waiting) == Approval::Wait);
}

/// [off, online and proven]: the second. [online unproven, proven offline] and []: none.
pub proof fn witness_presence() {
    let off = Obs { online: false, proven: false };
    let on = Obs { online: true, proven: true };
    let unproven = Obs { online: true, proven: false };
    let stale = Obs { online: false, proven: true };
    assert(presence(seq![off, on]) == Some(1int)) by {
        reveal_with_fuel(first_from, 4);
    }
    assert(presence(seq![unproven, stale]) is None) by {
        reveal_with_fuel(first_from, 4);
    }
    assert(presence(Seq::<Obs>::empty()) is None);
}

pub proof fn witness_console() {
    assert(console(Console::Unlocked) == ConsoleVerdict::Go);
    assert(console(Console::Locked) == ConsoleVerdict::Locked);
}

/// Two refs with the key `PSK`, in projects `p` and `w`: `PSK` alone is ambiguous, `PSK` in project `w` is the
/// second, `G` is not allowed.
pub proof fn witness_resolve() {
    let psk = seq![80u8, 83, 75];
    let a = RefS { project: seq![112u8], environment: seq![100u8], path: seq![47u8], key: psk, text: seq![97u8] };
    let b = RefS { project: seq![119u8], environment: seq![100u8], path: seq![47u8], key: psk, text: seq![98u8] };
    let refs = seq![a, b];
    assert(scheme().len() == 9);
    let q = QueryS { name: psk, trimmed: psk, project: None, environment: None, folder: None };
    assert(!whole(q));
    assert(hit(refs[0], q) && hit(refs[1], q));
    assert(two_hits(refs, q));
    assert(resolve(refs, q) == Pick::Ambiguous);
    let qw = QueryS { name: psk, trimmed: psk, project: Some(seq![119u8]), environment: None, folder: None };
    assert(!whole(qw));
    assert(refs[0].project[0] != seq![119u8][0]);
    assert(!hit(refs[0], qw));
    assert(hit(refs[1], qw));
    assert(some_hit(refs, qw));
    assert(!two_hits(refs, qw));
    assert(the_hit(refs, qw) == 1);
    assert(resolve(refs, qw) == Pick::One(1));
    let qn = QueryS { name: seq![71u8], trimmed: seq![71u8], project: None, environment: None, folder: None };
    assert(!whole(qn));
    assert(!hit(refs[0], qn) && !hit(refs[1], qn));
    assert(resolve(refs, qn) == Pick::NotAllowed);
}

fn main() {
}

} // verus!
