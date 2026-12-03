// The delivery assertion: what `lucina_assertion::verify` accepting one means, and the canonical JSON it signs.
//
// Production: crates/lucina-assertion/src/lib.rs `verify`, `canonical_json` (`write`), `Assertion::sign`/`canonical`.
// Design: docs/design/secret-deliver.md, "Trust boundary" (the delivery assertion).
// Differential test with planted bugs: crates/lucina-assertion/tests/verus_assertion_verify.rs.
//
// Modelled:
//   JSON text as serde_json writes it: a string as `"` + each byte escaped by serde_json's ESCAPE table (`\"`, `\\`,
//   `\b`, `\t`, `\n`, `\f`, `\r`, `\u00xx` with lowercase hex for the other bytes below 0x20, every other byte as it
//   is) + `"`; an i64 as its decimal digits, `-` first when negative; `null`; an array of strings; an object as `{`,
//   then `"key":value` joined by `,`, then `}`. Values outside that class (bool, float, an integer past i64, nested
//   arrays and objects) are `Other(text)`, with serde_json's text for them.
//   canonical_json(object) = that object text with the entries in increasing key order (byte-lexicographic: str's Ord).
//   verify's input: whether it is an object, the value of each of the 14 named fields if present, and how many other
//   keys it has (serde_json's Map has distinct keys, so "len == 14 and every field present" is "every field present
//   and no other key"). The message it checks the signature on, msg(o): canonical_json of the 13 signed fields.
// Trusted, not modelled: ring's Ed25519 verify (a predicate `ed` on the message bytes, for one public key and
//   signature; the proofs hold for every such predicate); the base64 decode of `sig` (an observation: it is a string
//   that decodes to 64 bytes); std's sort (keys.sort() returns the keys in increasing order); serde_json's parser (the
//   differential test reads its values).
// Also modelled: iat, exp, now and every number as i64 (`as_i64`); the time checks as the code does them since SDV-05, with
//   checked_sub / checked_add: a difference or sum outside i64 is a refusal by the check it belongs to, never a wrap
//   (the exec mirror computes each exactly in i128 and refuses outside i64, which is checked_*'s result).
//
// Proven:
//   V1 verify Ok means: an object with exactly the 14 fields; `sig` decodes to 64 bytes; ed holds on msg(o), which is
//      canonical_json of o minus `sig` (its entries in key order, every value in the class); aud == AUD and v == 1;
//      over i64 and in mathematical integers, 0 < exp - iat <= 120, iat <= now + 30, now <= exp + 30, with now + 30 and
//      exp + 30 inside i64; the nonce is 32 lowercase hex characters; each field of the returned assertion is the
//      signed field (v1_accepted_means).
//   T1 for every i64 iat, exp, now (the ends included) the three checked time checks pass exactly when the lifetime is
//      in (0, 120], iat <= now + 30 and now <= exp + 30 with both sums inside i64: no input overflows them, none
//      accepts a lifetime outside (0, 120] (t1_time_checks; witness_verify refuses iat = i64::MIN, exp = i64::MAX,
//      now = i64::MAX).
//   V2 hence an accepted now lies within [iat - 30, iat + 150] (in V1).
//   V3 the signature binds every field: two accepted objects with the same message carry the same 13 values, and
//      return the same assertion (v3_the_signature_binds_the_fields).
//   C1 canonical text is self-delimiting and injective on the class: a string (c1_string), an i64 followed by `,`,
//      `]` or `}` (c1_int), an array of strings, a value, a field, and an object: obj(f1) == obj(f2) ==> f1 == f2
//      (c1_object_injective). Equal canonical bytes: the same keys in the same order with the same values.
//   C2 key order: two key-sorted entry lists with the same entries are equal (c2_sorted_is_unique), so canonical_json
//      writes the same bytes for every key order of an object; the 13 signed keys in the order of kfields are sorted
//      (c2_signed_keys_sorted), so any key order of the unsigned assertion gives msg(o) (c2_any_order_gives_msg).
//   C3 determinism: canonical_exec's bytes are obj of its entries, a function of them alone (canonical_exec's ensures).
//   X  verify_exec == verdict and canonical_exec == obj on every input.
//   Non-vacuity: witness_verify (accepted; expired, not yet valid, wrong audience, bad signature refused),
//   witness_text (an escaped quote; two strings, two keys, two values with different text), witness_order.
// The round trip (verify of a.sign(k) returns a) is the differential test's, with a key made in the test.
use vstd::prelude::*;

verus! {

// ------------------------------------------------------------------ strings (serde_json's ESCAPE table)

pub open spec fn hex_digit(d: int) -> u8 {
    if d < 10 {
        (48 + d) as u8
    } else {
        (87 + d) as u8
    }
}

/// One byte of a string, escaped.
pub open spec fn esc_byte(c: u8) -> Seq<u8> {
    if c == 34 {
        seq![92u8, 34u8]
    } else if c == 92 {
        seq![92u8, 92u8]
    } else if c == 8 {
        seq![92u8, 98u8]
    } else if c == 9 {
        seq![92u8, 116u8]
    } else if c == 10 {
        seq![92u8, 110u8]
    } else if c == 12 {
        seq![92u8, 102u8]
    } else if c == 13 {
        seq![92u8, 114u8]
    } else if c < 32 {
        seq![
            92u8,
            117u8,
            48u8,
            48u8,
            if c < 16 { 48u8 } else { 49u8 },
            hex_digit(if c < 16 { c as int } else { c - 16 }),
        ]
    } else {
        seq![c]
    }
}

pub open spec fn body(s: Seq<u8>) -> Seq<u8>
    decreases s.len(),
{
    if s.len() == 0 {
        Seq::empty()
    } else {
        esc_byte(s[0]) + body(s.drop_first())
    }
}

/// `"` + the escaped bytes + `"`.
pub open spec fn esc(s: Seq<u8>) -> Seq<u8> {
    seq![34u8] + body(s) + seq![34u8]
}

// ------------------------------------------------------------------ integers

pub open spec fn udigits(n: nat) -> Seq<u8>
    decreases n,
{
    if n < 10 {
        seq![(48 + n) as u8]
    } else {
        udigits((n / 10) as nat) + seq![(48 + n % 10) as u8]
    }
}

/// An i64 as serde_json (itoa) writes it.
pub open spec fn int_text(n: int) -> Seq<u8> {
    if n < 0 {
        seq![45u8] + udigits((-n) as nat)
    } else {
        udigits(n as nat)
    }
}

// ------------------------------------------------------------------ values, arrays, objects

pub enum Js {
    Null,
    /// A number that `as_i64` reads (an i64, or a u64 up to i64::MAX).
    Int(i64),
    Str(Seq<u8>),
    Strs(Seq<Seq<u8>>),
    /// Outside the class: serde_json's text for it.
    Other(Seq<u8>),
}

pub open spec fn in_class(v: Js) -> bool {
    !(v is Other)
}

/// `,` + string, ..., then `]`.
pub open spec fn more(l: Seq<Seq<u8>>) -> Seq<u8>
    decreases l.len(),
{
    if l.len() == 0 {
        seq![93u8]
    } else {
        seq![44u8] + esc(l[0]) + more(l.drop_first())
    }
}

pub open spec fn arr(l: Seq<Seq<u8>>) -> Seq<u8> {
    if l.len() == 0 {
        seq![91u8, 93u8]
    } else {
        seq![91u8] + esc(l[0]) + more(l.drop_first())
    }
}

pub open spec fn val(v: Js) -> Seq<u8> {
    match v {
        Js::Null => seq![110u8, 117u8, 108u8, 108u8],
        Js::Int(n) => int_text(n as int),
        Js::Str(s) => esc(s),
        Js::Strs(l) => arr(l),
        Js::Other(t) => t,
    }
}

pub struct Field {
    pub key: Seq<u8>,
    pub v: Js,
}

pub open spec fn field(f: Field) -> Seq<u8> {
    esc(f.key) + seq![58u8] + val(f.v)
}

/// `,` + field, ..., then `}`.
pub open spec fn rest(fs: Seq<Field>) -> Seq<u8>
    decreases fs.len(),
{
    if fs.len() == 0 {
        seq![125u8]
    } else {
        seq![44u8] + field(fs[0]) + rest(fs.drop_first())
    }
}

/// The object text with the entries in the given order.
pub open spec fn obj(fs: Seq<Field>) -> Seq<u8> {
    if fs.len() == 0 {
        seq![123u8, 125u8]
    } else {
        seq![123u8] + field(fs[0]) + rest(fs.drop_first())
    }
}

pub open spec fn all_in_class(fs: Seq<Field>) -> bool {
    forall|i: int| 0 <= i < fs.len() ==> in_class((#[trigger] fs[i]).v)
}

// ------------------------------------------------------------------ key order

/// `str`'s Ord: byte-lexicographic, a proper prefix first.
pub open spec fn lt(a: Seq<u8>, b: Seq<u8>) -> bool
    decreases a.len(),
{
    if a.len() == 0 {
        b.len() > 0
    } else if b.len() == 0 {
        false
    } else if a[0] != b[0] {
        a[0] < b[0]
    } else {
        lt(a.drop_first(), b.drop_first())
    }
}

pub open spec fn sorted(fs: Seq<Field>) -> bool {
    forall|i: int, j: int| #![trigger fs[i], fs[j]] 0 <= i < j < fs.len() ==> lt(fs[i].key, fs[j].key)
}

pub open spec fn same_entries(a: Seq<Field>, b: Seq<Field>) -> bool {
    forall|f: Field| a.contains(f) <==> b.contains(f)
}

// ------------------------------------------------------------------ the fields

/// `lucina-rs/secret-deliver`
pub open spec fn aud() -> Seq<u8> {
    seq![
        108u8, 117, 99, 105, 110, 97, 45, 114, 115, 47, 115, 101, 99, 114, 101, 116, 45, 100, 101, 108, 105,
        118, 101, 114
    ]
}

pub open spec fn k_aud() -> Seq<u8> {
    seq![97u8, 117, 100]
}

pub open spec fn k_caller_id() -> Seq<u8> {
    seq![99u8, 97, 108, 108, 101, 114, 95, 105, 100]
}

pub open spec fn k_caller_name() -> Seq<u8> {
    seq![99u8, 97, 108, 108, 101, 114, 95, 110, 97, 109, 101]
}

pub open spec fn k_capabilities() -> Seq<u8> {
    seq![99u8, 97, 112, 97, 98, 105, 108, 105, 116, 105, 101, 115]
}

pub open spec fn k_environment() -> Seq<u8> {
    seq![101u8, 110, 118, 105, 114, 111, 110, 109, 101, 110, 116]
}

pub open spec fn k_exp() -> Seq<u8> {
    seq![101u8, 120, 112]
}

pub open spec fn k_iat() -> Seq<u8> {
    seq![105u8, 97, 116]
}

pub open spec fn k_name() -> Seq<u8> {
    seq![110u8, 97, 109, 101]
}

pub open spec fn k_nonce() -> Seq<u8> {
    seq![110u8, 111, 110, 99, 101]
}

pub open spec fn k_path() -> Seq<u8> {
    seq![112u8, 97, 116, 104]
}

pub open spec fn k_project() -> Seq<u8> {
    seq![112u8, 114, 111, 106, 101, 99, 116]
}

pub open spec fn k_target() -> Seq<u8> {
    seq![116u8, 97, 114, 103, 101, 116]
}

pub open spec fn k_v() -> Seq<u8> {
    seq![118u8]
}

/// The 13 signed keys, in the order of kfields (c2_signed_keys_sorted: increasing).
pub open spec fn ks() -> Seq<Seq<u8>> {
    seq![
        k_aud(),
        k_caller_id(),
        k_caller_name(),
        k_capabilities(),
        k_environment(),
        k_exp(),
        k_iat(),
        k_name(),
        k_nonce(),
        k_path(),
        k_project(),
        k_target(),
        k_v()
    ]
}

/// The object verify gets: is it an object, how many keys besides the 14 named, and each named field's value.
pub struct SlotsS {
    pub obj: bool,
    pub extra: nat,
    pub aud: Option<Js>,
    pub caller_id: Option<Js>,
    pub caller_name: Option<Js>,
    pub capabilities: Option<Js>,
    pub environment: Option<Js>,
    pub exp: Option<Js>,
    pub iat: Option<Js>,
    pub name: Option<Js>,
    pub nonce: Option<Js>,
    pub path: Option<Js>,
    pub project: Option<Js>,
    pub target: Option<Js>,
    pub v: Option<Js>,
    pub sig: Option<Js>,
}

pub open spec fn unwrap_js(v: Option<Js>) -> Js {
    match v {
        Some(x) => x,
        None => Js::Null,
    }
}

/// The i-th signed field's value, in the order of ks().
pub open spec fn slot(o: SlotsS, i: int) -> Js {
    unwrap_js(
        if i == 0 {
            o.aud
        } else if i == 1 {
            o.caller_id
        } else if i == 2 {
            o.caller_name
        } else if i == 3 {
            o.capabilities
        } else if i == 4 {
            o.environment
        } else if i == 5 {
            o.exp
        } else if i == 6 {
            o.iat
        } else if i == 7 {
            o.name
        } else if i == 8 {
            o.nonce
        } else if i == 9 {
            o.path
        } else if i == 10 {
            o.project
        } else if i == 11 {
            o.target
        } else {
            o.v
        },
    )
}

/// The 13 signed entries, in key order.
pub open spec fn kfields(o: SlotsS) -> Seq<Field> {
    Seq::new(13, |i: int| Field { key: ks()[i], v: slot(o, i) })
}

/// The bytes the signature is checked on: canonical_json of the object without `sig`.
pub open spec fn msg(o: SlotsS) -> Seq<u8> {
    obj(kfields(o))
}

pub open spec fn present14(o: SlotsS) -> bool {
    &&& o.aud is Some
    &&& o.caller_id is Some
    &&& o.caller_name is Some
    &&& o.capabilities is Some
    &&& o.environment is Some
    &&& o.exp is Some
    &&& o.iat is Some
    &&& o.name is Some
    &&& o.nonce is Some
    &&& o.path is Some
    &&& o.project is Some
    &&& o.target is Some
    &&& o.v is Some
    &&& o.sig is Some
}

pub open spec fn is_str(v: Option<Js>) -> bool {
    match v {
        Some(Js::Str(_)) => true,
        _ => false,
    }
}

pub open spec fn str_or_null(v: Option<Js>) -> bool {
    match v {
        Some(Js::Str(_)) => true,
        Some(Js::Null) => true,
        _ => false,
    }
}

pub open spec fn is_int(v: Option<Js>) -> bool {
    match v {
        Some(Js::Int(_)) => true,
        _ => false,
    }
}

pub open spec fn is_strs(v: Option<Js>) -> bool {
    match v {
        Some(Js::Strs(_)) => true,
        _ => false,
    }
}

pub open spec fn str_of(v: Option<Js>) -> Seq<u8> {
    match v {
        Some(Js::Str(s)) => s,
        _ => Seq::empty(),
    }
}

pub open spec fn opt_of(v: Option<Js>) -> Option<Seq<u8>> {
    match v {
        Some(Js::Str(s)) => Some(s),
        _ => None,
    }
}

pub open spec fn int_of(v: Option<Js>) -> i64 {
    match v {
        Some(Js::Int(n)) => n,
        _ => 0,
    }
}

pub open spec fn strs_of(v: Option<Js>) -> Seq<Seq<u8>> {
    match v {
        Some(Js::Strs(l)) => l,
        _ => Seq::empty(),
    }
}

pub open spec fn lower_hex(c: u8) -> bool {
    (48 <= c <= 57) || (97 <= c <= 102)
}

pub open spec fn hex_nonce(s: Seq<u8>) -> bool {
    s.len() == 32 && forall|i: int| 0 <= i < 32 ==> lower_hex(#[trigger] s[i])
}

/// The field types verify reads.
pub open spec fn typed(o: SlotsS) -> bool {
    &&& is_strs(o.capabilities)
    &&& is_str(o.caller_name)
    &&& is_str(o.caller_id)
    &&& is_str(o.name)
    &&& is_str(o.target)
    &&& str_or_null(o.project)
    &&& str_or_null(o.environment)
    &&& str_or_null(o.path)
    &&& is_str(o.nonce)
    &&& is_int(o.iat)
    &&& is_int(o.exp)
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Verdict {
    Ok,
    Malformed,
    BadSignature,
    WrongAudience,
    Expired,
    NotYetValid,
    TooLong,
}

/// `i64::checked_add` / `checked_sub` of two i64: the result, or None outside i64.
pub open spec fn checked(x: int) -> Option<i64> {
    if i64::MIN <= x <= i64::MAX {
        Some(x as i64)
    } else {
        None
    }
}

/// `a.exp <= a.iat || a.exp.checked_sub(a.iat).is_none_or(|life| life > MAX_LIFETIME_SECS)`.
pub open spec fn too_long(iat: i64, exp: i64) -> bool {
    exp <= iat || match checked(exp - iat) {
        Some(life) => life > 120,
        None => true,
    }
}

/// `now.checked_add(SKEW_SECS).is_none_or(|latest| a.iat > latest)`.
pub open spec fn not_yet(iat: i64, now: i64) -> bool {
    match checked(now + 30) {
        Some(latest) => iat > latest,
        None => true,
    }
}

/// `a.exp.checked_add(SKEW_SECS).is_none_or(|last| now > last)`.
pub open spec fn expired(exp: i64, now: i64) -> bool {
    match checked(exp + 30) {
        Some(last) => now > last,
        None => true,
    }
}

/// verify, given the base64 observation (`sig` is a string of 64 bytes) and ring's answer on the message. The time
/// checks are checked i64 arithmetic: a sum or difference outside i64 is a refusal by its check (SDV-05).
pub open spec fn verdict(o: SlotsS, sig64: bool, ring: bool, now: i64) -> Verdict {
    if !(o.obj && o.extra == 0 && present14(o)) {
        Verdict::Malformed
    } else if !sig64 {
        Verdict::Malformed
    } else if !typed(o) {
        Verdict::Malformed
    } else if !(o.v == Some(Js::Int(1)) && hex_nonce(str_of(o.nonce))) {
        Verdict::Malformed
    } else if !ring {
        Verdict::BadSignature
    } else if o.aud != Some(Js::Str(aud())) {
        Verdict::WrongAudience
    } else if too_long(int_of(o.iat), int_of(o.exp)) {
        Verdict::TooLong
    } else if not_yet(int_of(o.iat), now) {
        Verdict::NotYetValid
    } else if expired(int_of(o.exp), now) {
        Verdict::Expired
    } else {
        Verdict::Ok
    }
}

/// `verify(pk, signed, now)`, ring's Ed25519 for that key and signature being `ed`.
pub open spec fn verify(ed: spec_fn(Seq<u8>) -> bool, o: SlotsS, sig64: bool, now: i64) -> Verdict {
    verdict(o, sig64, ed(msg(o)), now)
}

pub struct AssertionS {
    pub caller_name: Seq<u8>,
    pub caller_id: Seq<u8>,
    pub capabilities: Seq<Seq<u8>>,
    pub name: Seq<u8>,
    pub target: Seq<u8>,
    pub project: Option<Seq<u8>>,
    pub environment: Option<Seq<u8>>,
    pub path: Option<Seq<u8>>,
    pub nonce: Seq<u8>,
    pub iat: i64,
    pub exp: i64,
}

/// The assertion verify returns.
pub open spec fn fields_of(o: SlotsS) -> AssertionS {
    AssertionS {
        caller_name: str_of(o.caller_name),
        caller_id: str_of(o.caller_id),
        capabilities: strs_of(o.capabilities),
        name: str_of(o.name),
        target: str_of(o.target),
        project: opt_of(o.project),
        environment: opt_of(o.environment),
        path: opt_of(o.path),
        nonce: str_of(o.nonce),
        iat: int_of(o.iat),
        exp: int_of(o.exp),
    }
}

/// An optional field as it is signed.
pub open spec fn js_opt(p: Option<Seq<u8>>) -> Js {
    match p {
        Some(s) => Js::Str(s),
        None => Js::Null,
    }
}

// ------------------------------------------------------------------ C1: the text is self-delimiting

pub open spec fn stop(c: u8) -> bool {
    c == 44 || c == 93 || c == 125
}

pub open spec fn numchar(c: u8) -> bool {
    (48 <= c <= 57) || c == 45
}

proof fn lemma_strip(p: Seq<u8>, x: Seq<u8>, y: Seq<u8>)
    requires
        p + x == p + y,
    ensures
        x == y,
{
    assert(x =~= (p + x).subrange(p.len() as int, (p + x).len() as int));
    assert(y =~= (p + y).subrange(p.len() as int, (p + y).len() as int));
}

proof fn lemma_esc_byte_shape(c: u8)
    ensures
        esc_byte(c).len() == 1 || esc_byte(c).len() == 2 || esc_byte(c).len() == 6,
        esc_byte(c)[0] != 34,
        esc_byte(c).len() == 1 <==> esc_byte(c)[0] != 92,
        esc_byte(c).len() == 2 ==> esc_byte(c)[1] != 117,
        esc_byte(c).len() == 6 ==> esc_byte(c)[1] == 117,
{
}

pub open spec fn unhex(h: u8) -> int {
    if h < 58 {
        h - 48
    } else {
        h - 87
    }
}

/// Reads one escaped byte back.
pub open spec fn dec(e: Seq<u8>) -> int {
    if e.len() == 1 {
        e[0] as int
    } else if e[1] == 34 {
        34
    } else if e[1] == 92 {
        92
    } else if e[1] == 98 {
        8
    } else if e[1] == 116 {
        9
    } else if e[1] == 110 {
        10
    } else if e[1] == 102 {
        12
    } else if e[1] == 114 {
        13
    } else {
        (if e[4] == 48 {
            0int
        } else {
            16int
        }) + unhex(e[5])
    }
}

proof fn lemma_dec(c: u8)
    ensures
        dec(esc_byte(c)) == c as int,
{
}

/// One escaped byte is a code word: it is read back, and nothing after it is part of it.
proof fn lemma_esc_byte_code(c1: u8, c2: u8, x: Seq<u8>, y: Seq<u8>)
    requires
        esc_byte(c1) + x == esc_byte(c2) + y,
    ensures
        c1 == c2,
        x == y,
{
    let e1 = esc_byte(c1);
    let e2 = esc_byte(c2);
    let l = e1 + x;
    let r = e2 + y;
    lemma_esc_byte_shape(c1);
    lemma_esc_byte_shape(c2);
    assert(l[0] == e1[0]);
    assert(r[0] == e2[0]);
    if e1.len() != e2.len() {
        if e1.len() != 1 && e2.len() != 1 {
            assert(l[1] == e1[1]);
            assert(r[1] == e2[1]);
        }
        assert(false);
    }
    assert(e1 =~= e2) by {
        assert forall|i: int| 0 <= i < e1.len() implies e1[i] == e2[i] by {
            assert(l[i] == e1[i]);
            assert(r[i] == e2[i]);
        }
    }
    lemma_dec(c1);
    lemma_dec(c2);
    lemma_strip(e1, x, y);
}

pub open spec fn quote() -> Seq<u8> {
    seq![34u8]
}

proof fn lemma_body(a: Seq<u8>, b: Seq<u8>, x: Seq<u8>, y: Seq<u8>)
    requires
        body(a) + (quote() + x) == body(b) + (quote() + y),
    ensures
        a == b,
        x == y,
    decreases a.len(),
{
    let q = quote();
    if a.len() == 0 && b.len() == 0 {
        assert(body(a) + (q + x) =~= q + x);
        assert(body(b) + (q + y) =~= q + y);
        lemma_strip(q, x, y);
        assert(a =~= b);
    } else if a.len() == 0 {
        lemma_esc_byte_shape(b[0]);
        assert(body(a) + (q + x) =~= q + x);
        assert(body(b) + (q + y) =~= esc_byte(b[0]) + (body(b.drop_first()) + (q + y)));
        assert((q + x)[0] == 34);
        assert((esc_byte(b[0]) + (body(b.drop_first()) + (q + y)))[0] == esc_byte(b[0])[0]);
    } else if b.len() == 0 {
        lemma_esc_byte_shape(a[0]);
        assert(body(b) + (q + y) =~= q + y);
        assert(body(a) + (q + x) =~= esc_byte(a[0]) + (body(a.drop_first()) + (q + x)));
        assert((q + y)[0] == 34);
        assert((esc_byte(a[0]) + (body(a.drop_first()) + (q + x)))[0] == esc_byte(a[0])[0]);
    } else {
        let a1 = a.drop_first();
        let b1 = b.drop_first();
        assert(body(a) + (q + x) =~= esc_byte(a[0]) + (body(a1) + (q + x)));
        assert(body(b) + (q + y) =~= esc_byte(b[0]) + (body(b1) + (q + y)));
        lemma_esc_byte_code(a[0], b[0], body(a1) + (q + x), body(b1) + (q + y));
        lemma_body(a1, b1, x, y);
        assert(a =~= b) by {
            assert forall|i: int| 0 <= i < a.len() implies a[i] == b[i] by {
                if i > 0 {
                    assert(a[i] == a1[i - 1]);
                    assert(b[i] == b1[i - 1]);
                }
            }
        }
    }
}

proof fn lemma_esc_first(s: Seq<u8>)
    ensures
        esc(s).len() >= 2,
        esc(s)[0] == 34,
{
}

/// C1: a string's text ends where it ends.
pub proof fn c1_string(a: Seq<u8>, b: Seq<u8>, x: Seq<u8>, y: Seq<u8>)
    requires
        esc(a) + x == esc(b) + y,
    ensures
        a == b,
        x == y,
{
    let q = quote();
    assert(esc(a) + x =~= q + (body(a) + (q + x)));
    assert(esc(b) + y =~= q + (body(b) + (q + y)));
    lemma_strip(q, body(a) + (q + x), body(b) + (q + y));
    lemma_body(a, b, x, y);
}

proof fn lemma_udigits(n: nat)
    ensures
        udigits(n).len() >= 1,
        n >= 10 ==> udigits(n).len() >= 2,
        forall|i: int| 0 <= i < udigits(n).len() ==> 48 <= #[trigger] udigits(n)[i] <= 57,
    decreases n,
{
    if n >= 10 {
        lemma_udigits((n / 10) as nat);
        let u = udigits((n / 10) as nat);
        let d = seq![(48 + n % 10) as u8];
        assert forall|i: int| 0 <= i < (u + d).len() implies 48 <= #[trigger] (u + d)[i] <= 57 by {
            if i < u.len() {
                assert((u + d)[i] == u[i]);
            } else {
                assert((u + d)[i] == d[i - u.len()]);
            }
        }
    }
}

proof fn lemma_udigits_inj(n: nat, m: nat)
    requires
        udigits(n) == udigits(m),
    ensures
        n == m,
    decreases n,
{
    lemma_udigits(n);
    lemma_udigits(m);
    if n < 10 && m < 10 {
        assert(udigits(n)[0] == udigits(m)[0]);
    } else if n >= 10 && m >= 10 {
        let un = udigits((n / 10) as nat);
        let um = udigits((m / 10) as nat);
        let dn = seq![(48 + n % 10) as u8];
        let dm = seq![(48 + m % 10) as u8];
        assert(udigits(n) == un + dn);
        assert(udigits(m) == um + dm);
        assert(un.len() == um.len());
        assert(un =~= (un + dn).subrange(0, un.len() as int));
        assert(um =~= (um + dm).subrange(0, um.len() as int));
        lemma_udigits_inj((n / 10) as nat, (m / 10) as nat);
        assert((un + dn)[un.len() as int] == (um + dm)[um.len() as int]);
        assert(n % 10 == m % 10);
        vstd::arithmetic::div_mod::lemma_fundamental_div_mod(n as int, 10);
        vstd::arithmetic::div_mod::lemma_fundamental_div_mod(m as int, 10);
    }
}

proof fn lemma_int_text_shape(n: int)
    ensures
        int_text(n).len() >= 1,
        forall|i: int| 0 <= i < int_text(n).len() ==> numchar(#[trigger] int_text(n)[i]),
        int_text(n)[0] == 45 <==> n < 0,
{
    if n < 0 {
        let u = udigits((-n) as nat);
        lemma_udigits((-n) as nat);
        let t = seq![45u8] + u;
        assert forall|i: int| 0 <= i < t.len() implies numchar(#[trigger] t[i]) by {
            if i > 0 {
                assert(t[i] == u[i - 1]);
            }
        }
    } else {
        lemma_udigits(n as nat);
    }
}

proof fn lemma_int_text_inj(n: int, m: int)
    requires
        int_text(n) == int_text(m),
    ensures
        n == m,
{
    lemma_int_text_shape(n);
    lemma_int_text_shape(m);
    if n < 0 && m < 0 {
        lemma_strip(seq![45u8], udigits((-n) as nat), udigits((-m) as nat));
        lemma_udigits_inj((-n) as nat, (-m) as nat);
    } else if n >= 0 && m >= 0 {
        lemma_udigits_inj(n as nat, m as nat);
    }
}

/// C1: an integer's text ends at the `,`, `]` or `}` after it.
pub proof fn c1_int(n: int, m: int, x: Seq<u8>, y: Seq<u8>)
    requires
        int_text(n) + x == int_text(m) + y,
        x.len() > 0,
        y.len() > 0,
        stop(x[0]),
        stop(y[0]),
    ensures
        n == m,
        x == y,
{
    let a = int_text(n);
    let b = int_text(m);
    let l = a + x;
    let r = b + y;
    lemma_int_text_shape(n);
    lemma_int_text_shape(m);
    if a.len() < b.len() {
        assert(l[a.len() as int] == x[0]);
        assert(r[a.len() as int] == b[a.len() as int]);
        assert(numchar(b[a.len() as int]));
        assert(false);
    } else if b.len() < a.len() {
        assert(r[b.len() as int] == y[0]);
        assert(l[b.len() as int] == a[b.len() as int]);
        assert(numchar(a[b.len() as int]));
        assert(false);
    }
    assert(a =~= b) by {
        assert forall|i: int| 0 <= i < a.len() implies a[i] == b[i] by {
            assert(l[i] == a[i]);
            assert(r[i] == b[i]);
        }
    }
    lemma_int_text_inj(n, m);
    lemma_strip(a, x, y);
}

proof fn lemma_more(l1: Seq<Seq<u8>>, l2: Seq<Seq<u8>>, x: Seq<u8>, y: Seq<u8>)
    requires
        more(l1) + x == more(l2) + y,
    ensures
        l1 == l2,
        x == y,
    decreases l1.len(),
{
    let c = seq![44u8];
    let e = seq![93u8];
    if l1.len() == 0 && l2.len() == 0 {
        lemma_strip(e, x, y);
        assert(l1 =~= l2);
    } else if l1.len() == 0 {
        assert((more(l1) + x)[0] == 93);
        assert(more(l2) + y =~= c + (esc(l2[0]) + (more(l2.drop_first()) + y)));
        assert((c + (esc(l2[0]) + (more(l2.drop_first()) + y)))[0] == 44);
    } else if l2.len() == 0 {
        assert((more(l2) + y)[0] == 93);
        assert(more(l1) + x =~= c + (esc(l1[0]) + (more(l1.drop_first()) + x)));
        assert((c + (esc(l1[0]) + (more(l1.drop_first()) + x)))[0] == 44);
    } else {
        let t1 = l1.drop_first();
        let t2 = l2.drop_first();
        assert(more(l1) + x =~= c + (esc(l1[0]) + (more(t1) + x)));
        assert(more(l2) + y =~= c + (esc(l2[0]) + (more(t2) + y)));
        lemma_strip(c, esc(l1[0]) + (more(t1) + x), esc(l2[0]) + (more(t2) + y));
        c1_string(l1[0], l2[0], more(t1) + x, more(t2) + y);
        lemma_more(t1, t2, x, y);
        assert(l1 =~= l2) by {
            assert forall|i: int| 0 <= i < l1.len() implies l1[i] == l2[i] by {
                if i > 0 {
                    assert(l1[i] == t1[i - 1]);
                    assert(l2[i] == t2[i - 1]);
                }
            }
        }
    }
}

proof fn lemma_arr(l1: Seq<Seq<u8>>, l2: Seq<Seq<u8>>, x: Seq<u8>, y: Seq<u8>)
    requires
        arr(l1) + x == arr(l2) + y,
    ensures
        l1 == l2,
        x == y,
{
    let o = seq![91u8];
    if l1.len() == 0 && l2.len() == 0 {
        lemma_strip(seq![91u8, 93u8], x, y);
        assert(l1 =~= l2);
    } else if l1.len() == 0 {
        lemma_esc_first(l2[0]);
        assert((arr(l1) + x)[1] == 93);
        assert(arr(l2) + y =~= o + (esc(l2[0]) + (more(l2.drop_first()) + y)));
        assert((o + (esc(l2[0]) + (more(l2.drop_first()) + y)))[1] == esc(l2[0])[0]);
    } else if l2.len() == 0 {
        lemma_esc_first(l1[0]);
        assert((arr(l2) + y)[1] == 93);
        assert(arr(l1) + x =~= o + (esc(l1[0]) + (more(l1.drop_first()) + x)));
        assert((o + (esc(l1[0]) + (more(l1.drop_first()) + x)))[1] == esc(l1[0])[0]);
    } else {
        let t1 = l1.drop_first();
        let t2 = l2.drop_first();
        assert(arr(l1) + x =~= o + (esc(l1[0]) + (more(t1) + x)));
        assert(arr(l2) + y =~= o + (esc(l2[0]) + (more(t2) + y)));
        lemma_strip(o, esc(l1[0]) + (more(t1) + x), esc(l2[0]) + (more(t2) + y));
        c1_string(l1[0], l2[0], more(t1) + x, more(t2) + y);
        lemma_more(t1, t2, x, y);
        assert(l1 =~= l2) by {
            assert forall|i: int| 0 <= i < l1.len() implies l1[i] == l2[i] by {
                if i > 0 {
                    assert(l1[i] == t1[i - 1]);
                    assert(l2[i] == t2[i - 1]);
                }
            }
        }
    }
}

proof fn lemma_val_first(v: Js)
    requires
        in_class(v),
    ensures
        val(v).len() >= 1,
        v is Null ==> val(v)[0] == 110,
        v is Int ==> numchar(val(v)[0]),
        v is Str ==> val(v)[0] == 34,
        v is Strs ==> val(v)[0] == 91,
{
    match v {
        Js::Int(n) => {
            lemma_int_text_shape(n as int);
        },
        Js::Str(s) => {
            lemma_esc_first(s);
        },
        Js::Strs(l) => {
            if l.len() > 0 {
                assert((seq![91u8] + esc(l[0]) + more(l.drop_first()))[0] == 91);
            }
        },
        _ => {},
    }
}

/// C1: a value's text ends at the `,`, `]` or `}` after it.
pub proof fn c1_value(v1: Js, v2: Js, x: Seq<u8>, y: Seq<u8>)
    requires
        in_class(v1),
        in_class(v2),
        val(v1) + x == val(v2) + y,
        x.len() > 0,
        y.len() > 0,
        stop(x[0]),
        stop(y[0]),
    ensures
        v1 == v2,
        x == y,
{
    lemma_val_first(v1);
    lemma_val_first(v2);
    let l = val(v1) + x;
    let r = val(v2) + y;
    assert(l[0] == val(v1)[0]);
    assert(r[0] == val(v2)[0]);
    match v1 {
        Js::Null => {
            if v2 is Null {
                lemma_strip(val(v1), x, y);
            }
        },
        Js::Int(n) => {
            match v2 {
                Js::Int(m) => {
                    c1_int(n as int, m as int, x, y);
                },
                _ => {},
            }
        },
        Js::Str(s) => {
            match v2 {
                Js::Str(t) => {
                    c1_string(s, t, x, y);
                },
                _ => {},
            }
        },
        Js::Strs(a) => {
            match v2 {
                Js::Strs(b) => {
                    lemma_arr(a, b, x, y);
                },
                _ => {},
            }
        },
        Js::Other(_) => {},
    }
}

proof fn lemma_rest_first(fs: Seq<Field>)
    ensures
        rest(fs).len() >= 1,
        stop(rest(fs)[0]),
        fs.len() == 0 <==> rest(fs)[0] == 125,
{
    if fs.len() > 0 {
        assert((seq![44u8] + field(fs[0]) + rest(fs.drop_first()))[0] == 44);
    }
}

proof fn lemma_field(f1: Field, f2: Field, x: Seq<u8>, y: Seq<u8>)
    requires
        in_class(f1.v),
        in_class(f2.v),
        field(f1) + x == field(f2) + y,
        x.len() > 0,
        y.len() > 0,
        stop(x[0]),
        stop(y[0]),
    ensures
        f1 == f2,
        x == y,
{
    let c = seq![58u8];
    assert(field(f1) + x =~= esc(f1.key) + (c + (val(f1.v) + x)));
    assert(field(f2) + y =~= esc(f2.key) + (c + (val(f2.v) + y)));
    c1_string(f1.key, f2.key, c + (val(f1.v) + x), c + (val(f2.v) + y));
    lemma_strip(c, val(f1.v) + x, val(f2.v) + y);
    c1_value(f1.v, f2.v, x, y);
}

proof fn lemma_tail_in_class(fs: Seq<Field>)
    requires
        fs.len() > 0,
        all_in_class(fs),
    ensures
        all_in_class(fs.drop_first()),
        in_class(fs[0].v),
{
    let t = fs.drop_first();
    assert forall|i: int| 0 <= i < t.len() implies in_class((#[trigger] t[i]).v) by {
        assert(t[i] == fs[i + 1]);
    }
}

proof fn lemma_rest(f1: Seq<Field>, f2: Seq<Field>, x: Seq<u8>, y: Seq<u8>)
    requires
        all_in_class(f1),
        all_in_class(f2),
        rest(f1) + x == rest(f2) + y,
    ensures
        f1 == f2,
        x == y,
    decreases f1.len(),
{
    let c = seq![44u8];
    let e = seq![125u8];
    lemma_rest_first(f1);
    lemma_rest_first(f2);
    assert((rest(f1) + x)[0] == rest(f1)[0]);
    assert((rest(f2) + y)[0] == rest(f2)[0]);
    if f1.len() == 0 && f2.len() == 0 {
        lemma_strip(e, x, y);
        assert(f1 =~= f2);
    } else if f1.len() > 0 && f2.len() > 0 {
        let t1 = f1.drop_first();
        let t2 = f2.drop_first();
        lemma_tail_in_class(f1);
        lemma_tail_in_class(f2);
        assert(rest(f1) + x =~= c + (field(f1[0]) + (rest(t1) + x)));
        assert(rest(f2) + y =~= c + (field(f2[0]) + (rest(t2) + y)));
        lemma_strip(c, field(f1[0]) + (rest(t1) + x), field(f2[0]) + (rest(t2) + y));
        lemma_rest_first(t1);
        lemma_rest_first(t2);
        assert((rest(t1) + x)[0] == rest(t1)[0]);
        assert((rest(t2) + y)[0] == rest(t2)[0]);
        lemma_field(f1[0], f2[0], rest(t1) + x, rest(t2) + y);
        lemma_rest(t1, t2, x, y);
        assert(f1 =~= f2) by {
            assert forall|i: int| 0 <= i < f1.len() implies f1[i] == f2[i] by {
                if i > 0 {
                    assert(f1[i] == t1[i - 1]);
                    assert(f2[i] == t2[i - 1]);
                }
            }
        }
    }
}

/// C1: equal object texts are the same entries, in the same order, with the same values.
pub proof fn c1_object_injective(f1: Seq<Field>, f2: Seq<Field>)
    requires
        all_in_class(f1),
        all_in_class(f2),
        obj(f1) == obj(f2),
    ensures
        f1 == f2,
{
    let o = seq![123u8];
    if f1.len() == 0 && f2.len() == 0 {
        assert(f1 =~= f2);
    } else if f1.len() == 0 {
        lemma_esc_first(f2[0].key);
        assert(obj(f1)[1] == 125);
        assert(obj(f2) =~= o + (esc(f2[0].key) + (seq![58u8] + val(f2[0].v) + rest(f2.drop_first()))));
        assert(obj(f2)[1] == esc(f2[0].key)[0]);
    } else if f2.len() == 0 {
        lemma_esc_first(f1[0].key);
        assert(obj(f2)[1] == 125);
        assert(obj(f1) =~= o + (esc(f1[0].key) + (seq![58u8] + val(f1[0].v) + rest(f1.drop_first()))));
        assert(obj(f1)[1] == esc(f1[0].key)[0]);
    } else {
        let t1 = f1.drop_first();
        let t2 = f2.drop_first();
        lemma_tail_in_class(f1);
        lemma_tail_in_class(f2);
        assert(obj(f1) =~= o + (field(f1[0]) + rest(t1)));
        assert(obj(f2) =~= o + (field(f2[0]) + rest(t2)));
        lemma_strip(o, field(f1[0]) + rest(t1), field(f2[0]) + rest(t2));
        lemma_rest_first(t1);
        lemma_rest_first(t2);
        lemma_field(f1[0], f2[0], rest(t1), rest(t2));
        assert(rest(t1) + Seq::<u8>::empty() =~= rest(t1));
        assert(rest(t2) + Seq::<u8>::empty() =~= rest(t2));
        lemma_rest(t1, t2, Seq::<u8>::empty(), Seq::<u8>::empty());
        assert(f1 =~= f2) by {
            assert forall|i: int| 0 <= i < f1.len() implies f1[i] == f2[i] by {
                if i > 0 {
                    assert(f1[i] == t1[i - 1]);
                    assert(f2[i] == t2[i - 1]);
                }
            }
        }
    }
}

// ------------------------------------------------------------------ C2: key order

proof fn lemma_lt_asym(a: Seq<u8>, b: Seq<u8>)
    ensures
        !(lt(a, b) && lt(b, a)),
    decreases a.len(),
{
    if a.len() > 0 && b.len() > 0 && a[0] == b[0] {
        lemma_lt_asym(a.drop_first(), b.drop_first());
    }
}

proof fn lemma_lt_trans(a: Seq<u8>, b: Seq<u8>, c: Seq<u8>)
    requires
        lt(a, b),
        lt(b, c),
    ensures
        lt(a, c),
    decreases a.len(),
{
    if a.len() > 0 && b.len() > 0 && c.len() > 0 && a[0] == b[0] && b[0] == c[0] {
        lemma_lt_trans(a.drop_first(), b.drop_first(), c.drop_first());
    }
}

/// a and b agree before index i, and a[i] < b[i].
proof fn lemma_lt_from(a: Seq<u8>, b: Seq<u8>, i: int)
    requires
        0 <= i < a.len(),
        i < b.len(),
        forall|k: int| 0 <= k < i ==> #[trigger] a[k] == b[k],
        a[i] < b[i],
    ensures
        lt(a, b),
    decreases i,
{
    if i > 0 {
        assert(a[0] == b[0]);
        let a1 = a.drop_first();
        let b1 = b.drop_first();
        assert forall|k: int| 0 <= k < i - 1 implies #[trigger] a1[k] == b1[k] by {
            assert(a1[k] == a[k + 1]);
            assert(b1[k] == b[k + 1]);
        }
        assert(a1[i - 1] == a[i]);
        assert(b1[i - 1] == b[i]);
        lemma_lt_from(a1, b1, i - 1);
    }
}

/// `caller_id` < `caller_name`: equal for 7 bytes (`caller_`), then `i` < `n`.
proof fn lemma_caller_keys()
    ensures
        lt(k_caller_id(), k_caller_name()),
{
    let a = k_caller_id();
    let b = k_caller_name();
    assert forall|k: int| 0 <= k < 7 implies #[trigger] a[k] == b[k] by {
        if k == 0 {
        } else if k == 1 {
        } else if k == 2 {
        } else if k == 3 {
        } else if k == 4 {
        } else if k == 5 {
        } else {
        }
    }
    lemma_lt_from(a, b, 7);
}

/// The pairs that agree on their first byte (or two): `caller_name` < `capabilities` (`ca`, then `l` < `p`),
/// `environment` < `exp`, `name` < `nonce`, `path` < `project` (then `n` < `x`, `a` < `o`, `a` < `r`).
proof fn lemma_prefixed_keys()
    ensures
        lt(k_caller_name(), k_capabilities()),
        lt(k_environment(), k_exp()),
        lt(k_name(), k_nonce()),
        lt(k_path(), k_project()),
{
    let a = k_caller_name();
    let b = k_capabilities();
    assert forall|k: int| 0 <= k < 2 implies #[trigger] a[k] == b[k] by {
        if k == 0 {
        } else {
        }
    }
    lemma_lt_from(a, b, 2);
    let a = k_environment();
    let b = k_exp();
    assert forall|k: int| 0 <= k < 1 implies #[trigger] a[k] == b[k] by {
        assert(k == 0);
    }
    lemma_lt_from(a, b, 1);
    let a = k_name();
    let b = k_nonce();
    assert forall|k: int| 0 <= k < 1 implies #[trigger] a[k] == b[k] by {
        assert(k == 0);
    }
    lemma_lt_from(a, b, 1);
    let a = k_path();
    let b = k_project();
    assert forall|k: int| 0 <= k < 1 implies #[trigger] a[k] == b[k] by {
        assert(k == 0);
    }
    lemma_lt_from(a, b, 1);
}

pub open spec fn rising(k: Seq<Seq<u8>>) -> bool {
    forall|i: int| 0 <= i < k.len() - 1 ==> lt(#[trigger] k[i], k[i + 1])
}

proof fn lemma_chain(k: Seq<Seq<u8>>, i: int, j: int)
    requires
        rising(k),
        0 <= i < j < k.len(),
    ensures
        lt(k[i], k[j]),
    decreases j - i,
{
    if j > i + 1 {
        lemma_chain(k, i, j - 1);
        assert(lt(k[j - 1], k[j]));
        lemma_lt_trans(k[i], k[j - 1], k[j]);
    }
}

/// C2: aud < caller_id < caller_name < capabilities < environment < exp < iat < name < nonce < path < project < target
/// < v.
pub proof fn c2_signed_keys_sorted()
    ensures
        forall|i: int, j: int| 0 <= i < j < 13 ==> lt(#[trigger] ks()[i], #[trigger] ks()[j]),
{
    let k = ks();
    assert(k.len() == 13);
    lemma_lt_from(k_aud(), k_caller_id(), 0);
    lemma_caller_keys();
    lemma_prefixed_keys();
    lemma_lt_from(k_capabilities(), k_environment(), 0);
    lemma_lt_from(k_exp(), k_iat(), 0);
    lemma_lt_from(k_iat(), k_name(), 0);
    lemma_lt_from(k_nonce(), k_path(), 0);
    lemma_lt_from(k_project(), k_target(), 0);
    lemma_lt_from(k_target(), k_v(), 0);
    assert(rising(k)) by {
        assert forall|i: int| 0 <= i < k.len() - 1 implies lt(#[trigger] k[i], k[i + 1]) by {
            if i == 0 {
                assert(k[0] == k_aud() && k[1] == k_caller_id());
            } else if i == 1 {
                assert(k[1] == k_caller_id() && k[2] == k_caller_name());
            } else if i == 2 {
                assert(k[2] == k_caller_name() && k[3] == k_capabilities());
            } else if i == 3 {
                assert(k[3] == k_capabilities() && k[4] == k_environment());
            } else if i == 4 {
                assert(k[4] == k_environment() && k[5] == k_exp());
            } else if i == 5 {
                assert(k[5] == k_exp() && k[6] == k_iat());
            } else if i == 6 {
                assert(k[6] == k_iat() && k[7] == k_name());
            } else if i == 7 {
                assert(k[7] == k_name() && k[8] == k_nonce());
            } else if i == 8 {
                assert(k[8] == k_nonce() && k[9] == k_path());
            } else if i == 9 {
                assert(k[9] == k_path() && k[10] == k_project());
            } else if i == 10 {
                assert(k[10] == k_project() && k[11] == k_target());
            } else {
                assert(k[11] == k_target() && k[12] == k_v());
            }
        }
    }
    assert forall|i: int, j: int| 0 <= i < j < 13 implies lt(#[trigger] ks()[i], #[trigger] ks()[j]) by {
        lemma_chain(k, i, j);
    }
}

proof fn lemma_kfields_sorted(o: SlotsS)
    ensures
        sorted(kfields(o)),
        kfields(o).len() == 13,
{
    c2_signed_keys_sorted();
    let f = kfields(o);
    assert forall|i: int, j: int| #![trigger f[i], f[j]] 0 <= i < j < f.len() implies lt(f[i].key, f[j].key) by {
        assert(f[i].key == ks()[i]);
        assert(f[j].key == ks()[j]);
    }
}

/// C2: an object has one key-sorted entry list, so its canonical text does not depend on the order of its keys.
pub proof fn c2_sorted_is_unique(t1: Seq<Field>, t2: Seq<Field>)
    requires
        sorted(t1),
        sorted(t2),
        same_entries(t1, t2),
    ensures
        t1 == t2,
    decreases t1.len(),
{
    if t1.len() == 0 {
        if t2.len() > 0 {
            assert(t2.contains(t2[0]));
            assert(t1.contains(t2[0]));
        }
        assert(t1 =~= t2);
    } else if t2.len() == 0 {
        assert(t1.contains(t1[0]));
        assert(t2.contains(t1[0]));
    } else {
        assert(t1.contains(t1[0]));
        assert(t2.contains(t1[0]));
        let j = choose|j: int| 0 <= j < t2.len() && t2[j] == t1[0];
        assert(t2.contains(t2[0]));
        assert(t1.contains(t2[0]));
        let i = choose|i: int| 0 <= i < t1.len() && t1[i] == t2[0];
        if j > 0 {
            assert(lt(t2[0].key, t2[j].key));
            if i > 0 {
                assert(lt(t1[0].key, t1[i].key));
                lemma_lt_asym(t1[0].key, t2[0].key);
            } else {
                lemma_lt_asym(t2[0].key, t2[0].key);
            }
        }
        assert(t1[0] == t2[0]);
        let r1 = t1.drop_first();
        let r2 = t2.drop_first();
        assert(sorted(r1)) by {
            assert forall|a: int, b: int| #![trigger r1[a], r1[b]] 0 <= a < b < r1.len() implies lt(
                r1[a].key,
                r1[b].key,
            ) by {
                assert(r1[a] == t1[a + 1] && r1[b] == t1[b + 1]);
            }
        }
        assert(sorted(r2)) by {
            assert forall|a: int, b: int| #![trigger r2[a], r2[b]] 0 <= a < b < r2.len() implies lt(
                r2[a].key,
                r2[b].key,
            ) by {
                assert(r2[a] == t2[a + 1] && r2[b] == t2[b + 1]);
            }
        }
        assert(same_entries(r1, r2)) by {
            assert forall|f: Field| r1.contains(f) <==> r2.contains(f) by {
                if r1.contains(f) {
                    let k = choose|k: int| 0 <= k < r1.len() && r1[k] == f;
                    assert(t1[k + 1] == f);
                    assert(t1.contains(f));
                    assert(t2.contains(f));
                    let m = choose|m: int| 0 <= m < t2.len() && t2[m] == f;
                    assert(lt(t1[0].key, t1[k + 1].key));
                    if m == 0 {
                        lemma_lt_asym(t1[0].key, t1[0].key);
                    }
                    assert(r2[m - 1] == f);
                }
                if r2.contains(f) {
                    let k = choose|k: int| 0 <= k < r2.len() && r2[k] == f;
                    assert(t2[k + 1] == f);
                    assert(t2.contains(f));
                    assert(t1.contains(f));
                    let m = choose|m: int| 0 <= m < t1.len() && t1[m] == f;
                    assert(lt(t2[0].key, t2[k + 1].key));
                    if m == 0 {
                        lemma_lt_asym(t2[0].key, t2[0].key);
                    }
                    assert(r1[m - 1] == f);
                }
            }
        }
        c2_sorted_is_unique(r1, r2);
        assert(t1 =~= t2) by {
            assert forall|a: int| 0 <= a < t1.len() implies t1[a] == t2[a] by {
                if a > 0 {
                    assert(t1[a] == r1[a - 1]);
                    assert(t2[a] == r2[a - 1]);
                }
            }
        }
    }
}

/// C2: the unsigned assertion's entries, sorted from any key order, are kfields: its canonical text is msg.
pub proof fn c2_any_order_gives_msg(o: SlotsS, t: Seq<Field>)
    requires
        sorted(t),
        same_entries(t, kfields(o)),
    ensures
        t == kfields(o),
        obj(t) == msg(o),
{
    lemma_kfields_sorted(o);
    c2_sorted_is_unique(t, kfields(o));
}

// ------------------------------------------------------------------ V: what verify accepting means

proof fn lemma_kfields_in_class(o: SlotsS)
    requires
        present14(o),
        typed(o),
        o.aud == Some(Js::Str(aud())),
        o.v == Some(Js::Int(1)),
    ensures
        all_in_class(kfields(o)),
{
    let f = kfields(o);
    assert forall|i: int| 0 <= i < f.len() implies in_class((#[trigger] f[i]).v) by {
        assert(f[i].v == slot(o, i));
        if i == 0 {
        } else if i == 1 {
        } else if i == 2 {
        } else if i == 3 {
        } else if i == 4 {
        } else if i == 5 {
        } else if i == 6 {
        } else if i == 7 {
        } else if i == 8 {
        } else if i == 9 {
        } else if i == 10 {
        } else if i == 11 {
        } else {
        }
    }
}

/// T1: the three time checks, over every i64 (the ends included), are exactly: a lifetime in (0, 120], iat no more
/// than 30 s ahead, now no more than 30 s past exp, and each sum they take inside i64. No input overflows them (an
/// out-of-range sum is a refusal) and none accepts a lifetime outside (0, 120].
pub proof fn t1_time_checks(iat: i64, exp: i64, now: i64)
    ensures
        !too_long(iat, exp) <==> 0 < exp - iat <= 120,
        !not_yet(iat, now) <==> (iat <= now + 30 && now + 30 <= i64::MAX),
        !expired(exp, now) <==> (now <= exp + 30 && exp + 30 <= i64::MAX),
{
}

/// V1 and V2.
pub proof fn v1_accepted_means(ed: spec_fn(Seq<u8>) -> bool, o: SlotsS, sig64: bool, now: i64)
    requires
        verify(ed, o, sig64, now) == Verdict::Ok,
    ensures
        o.obj && o.extra == 0 && present14(o),
        sig64,
        ed(msg(o)),
        msg(o) == obj(kfields(o)) && sorted(kfields(o)) && all_in_class(kfields(o)),
        o.aud == Some(Js::Str(aud())),
        o.v == Some(Js::Int(1)),
        0 < fields_of(o).exp - fields_of(o).iat <= 120,
        fields_of(o).iat <= now + 30,
        now <= fields_of(o).exp + 30,
        now + 30 <= i64::MAX && fields_of(o).exp + 30 <= i64::MAX,
        fields_of(o).iat - 30 <= now <= fields_of(o).iat + 150,
        hex_nonce(fields_of(o).nonce),
        o.caller_name == Some(Js::Str(fields_of(o).caller_name)),
        o.caller_id == Some(Js::Str(fields_of(o).caller_id)),
        o.capabilities == Some(Js::Strs(fields_of(o).capabilities)),
        o.name == Some(Js::Str(fields_of(o).name)),
        o.target == Some(Js::Str(fields_of(o).target)),
        o.project == Some(js_opt(fields_of(o).project)),
        o.environment == Some(js_opt(fields_of(o).environment)),
        o.path == Some(js_opt(fields_of(o).path)),
        o.nonce == Some(Js::Str(fields_of(o).nonce)),
        o.iat == Some(Js::Int(fields_of(o).iat)),
        o.exp == Some(Js::Int(fields_of(o).exp)),
{
    lemma_kfields_sorted(o);
    lemma_kfields_in_class(o);
    t1_time_checks(fields_of(o).iat, fields_of(o).exp, now);
}

/// V3: one message, one assertion.
pub proof fn v3_the_signature_binds_the_fields(
    ed: spec_fn(Seq<u8>) -> bool,
    o1: SlotsS,
    o2: SlotsS,
    s1: bool,
    s2: bool,
    now1: i64,
    now2: i64,
)
    requires
        verify(ed, o1, s1, now1) == Verdict::Ok,
        verify(ed, o2, s2, now2) == Verdict::Ok,
        msg(o1) == msg(o2),
    ensures
        o1.aud == o2.aud && o1.caller_id == o2.caller_id && o1.caller_name == o2.caller_name,
        o1.capabilities == o2.capabilities && o1.environment == o2.environment && o1.exp == o2.exp,
        o1.iat == o2.iat && o1.name == o2.name && o1.nonce == o2.nonce && o1.path == o2.path,
        o1.project == o2.project && o1.target == o2.target && o1.v == o2.v,
        fields_of(o1) == fields_of(o2),
{
    v1_accepted_means(ed, o1, s1, now1);
    v1_accepted_means(ed, o2, s2, now2);
    c1_object_injective(kfields(o1), kfields(o2));
    let f1 = kfields(o1);
    let f2 = kfields(o2);
    assert(f1[0].v == f2[0].v);
    assert(f1[1].v == f2[1].v);
    assert(f1[2].v == f2[2].v);
    assert(f1[3].v == f2[3].v);
    assert(f1[4].v == f2[4].v);
    assert(f1[5].v == f2[5].v);
    assert(f1[6].v == f2[6].v);
    assert(f1[7].v == f2[7].v);
    assert(f1[8].v == f2[8].v);
    assert(f1[9].v == f2[9].v);
    assert(f1[10].v == f2[10].v);
    assert(f1[11].v == f2[11].v);
    assert(f1[12].v == f2[12].v);
}

// ------------------------------------------------------------------ the code

pub enum Val {
    Null,
    Int(i64),
    Str(Vec<u8>),
    Strs(Vec<Vec<u8>>),
    Other(Vec<u8>),
}

pub open spec fn views(v: Seq<Vec<u8>>) -> Seq<Seq<u8>> {
    Seq::new(v.len(), |i: int| v[i]@)
}

pub open spec fn js(v: Val) -> Js {
    match v {
        Val::Null => Js::Null,
        Val::Int(n) => Js::Int(n),
        Val::Str(s) => Js::Str(s@),
        Val::Strs(l) => Js::Strs(views(l@)),
        Val::Other(t) => Js::Other(t@),
    }
}

pub open spec fn ojs(v: Option<Val>) -> Option<Js> {
    match v {
        Some(x) => Some(js(x)),
        None => None,
    }
}

pub struct Slots {
    pub obj: bool,
    pub extra: usize,
    pub aud: Option<Val>,
    pub caller_id: Option<Val>,
    pub caller_name: Option<Val>,
    pub capabilities: Option<Val>,
    pub environment: Option<Val>,
    pub exp: Option<Val>,
    pub iat: Option<Val>,
    pub name: Option<Val>,
    pub nonce: Option<Val>,
    pub path: Option<Val>,
    pub project: Option<Val>,
    pub target: Option<Val>,
    pub v: Option<Val>,
    pub sig: Option<Val>,
}

pub open spec fn slots_view(o: Slots) -> SlotsS {
    SlotsS {
        obj: o.obj,
        extra: o.extra as nat,
        aud: ojs(o.aud),
        caller_id: ojs(o.caller_id),
        caller_name: ojs(o.caller_name),
        capabilities: ojs(o.capabilities),
        environment: ojs(o.environment),
        exp: ojs(o.exp),
        iat: ojs(o.iat),
        name: ojs(o.name),
        nonce: ojs(o.nonce),
        path: ojs(o.path),
        project: ojs(o.project),
        target: ojs(o.target),
        v: ojs(o.v),
        sig: ojs(o.sig),
    }
}

fn some_exec(v: &Option<Val>) -> (b: bool)
    ensures
        b == (ojs(*v) is Some),
{
    match v {
        Some(_) => true,
        None => false,
    }
}

fn is_str_exec(v: &Option<Val>) -> (b: bool)
    ensures
        b == is_str(ojs(*v)),
{
    match v {
        Some(Val::Str(_)) => true,
        _ => false,
    }
}

fn str_or_null_exec(v: &Option<Val>) -> (b: bool)
    ensures
        b == str_or_null(ojs(*v)),
{
    match v {
        Some(Val::Str(_)) => true,
        Some(Val::Null) => true,
        _ => false,
    }
}

fn is_int_exec(v: &Option<Val>) -> (b: bool)
    ensures
        b == is_int(ojs(*v)),
{
    match v {
        Some(Val::Int(_)) => true,
        _ => false,
    }
}

fn is_strs_exec(v: &Option<Val>) -> (b: bool)
    ensures
        b == is_strs(ojs(*v)),
{
    match v {
        Some(Val::Strs(_)) => true,
        _ => false,
    }
}

fn int_exec(v: &Option<Val>) -> (n: i64)
    requires
        is_int(ojs(*v)),
    ensures
        n == int_of(ojs(*v)),
{
    match v {
        Some(Val::Int(n)) => *n,
        _ => 0,
    }
}

fn v_one_exec(v: &Option<Val>) -> (b: bool)
    ensures
        b == (ojs(*v) == Some(Js::Int(1))),
{
    match v {
        Some(Val::Int(n)) => *n == 1,
        _ => false,
    }
}

fn hex_exec(s: &Vec<u8>) -> (b: bool)
    ensures
        b == hex_nonce(s@),
{
    if s.len() != 32 {
        return false;
    }
    let mut i: usize = 0;
    while i < 32
        invariant
            s@.len() == 32,
            i <= 32,
            forall|j: int| 0 <= j < i ==> lower_hex(#[trigger] s@[j]),
        decreases 32 - i,
    {
        let c = s[i];
        if !((48 <= c && c <= 57) || (97 <= c && c <= 102)) {
            proof {
                assert(!lower_hex(s@[i as int]));
            }
            return false;
        }
        i += 1;
    }
    true
}

fn nonce_ok_exec(v: &Option<Val>) -> (b: bool)
    ensures
        b == (is_str(ojs(*v)) && hex_nonce(str_of(ojs(*v)))),
{
    match v {
        Some(Val::Str(s)) => hex_exec(s),
        _ => false,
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

fn aud_exec() -> (v: Vec<u8>)
    ensures
        v@ == aud(),
{
    let mut v: Vec<u8> = Vec::new();
    v.push(108);
    v.push(117);
    v.push(99);
    v.push(105);
    v.push(110);
    v.push(97);
    v.push(45);
    v.push(114);
    v.push(115);
    v.push(47);
    v.push(115);
    v.push(101);
    v.push(99);
    v.push(114);
    v.push(101);
    v.push(116);
    v.push(45);
    v.push(100);
    v.push(101);
    v.push(108);
    v.push(105);
    v.push(118);
    v.push(101);
    v.push(114);
    proof {
        assert(v@ =~= aud());
    }
    v
}

fn aud_ok_exec(v: &Option<Val>) -> (b: bool)
    ensures
        b == (ojs(*v) == Some(Js::Str(aud()))),
{
    match v {
        Some(Val::Str(s)) => {
            let a = aud_exec();
            eq_exec(s, &a)
        },
        _ => false,
    }
}

fn shape_exec(o: &Slots) -> (b: bool)
    ensures
        b == (o.obj && o.extra == 0 && present14(slots_view(*o))),
{
    o.obj && o.extra == 0 && some_exec(&o.aud) && some_exec(&o.caller_id) && some_exec(&o.caller_name)
        && some_exec(&o.capabilities) && some_exec(&o.environment) && some_exec(&o.exp) && some_exec(&o.iat)
        && some_exec(&o.name) && some_exec(&o.nonce) && some_exec(&o.path) && some_exec(&o.project)
        && some_exec(&o.target) && some_exec(&o.v) && some_exec(&o.sig)
}

fn typed_exec(o: &Slots) -> (b: bool)
    ensures
        b == typed(slots_view(*o)),
{
    is_strs_exec(&o.capabilities) && is_str_exec(&o.caller_name) && is_str_exec(&o.caller_id) && is_str_exec(
        &o.name,
    ) && is_str_exec(&o.target) && str_or_null_exec(&o.project) && str_or_null_exec(&o.environment)
        && str_or_null_exec(&o.path) && is_str_exec(&o.nonce) && is_int_exec(&o.iat) && is_int_exec(&o.exp)
}

/// `i64::checked_add` / `checked_sub` on two i64 (their exact sum or difference fits an i128).
fn checked_exec(x: i128) -> (r: Option<i64>)
    ensures
        r == checked(x as int),
{
    if x < i64::MIN as i128 || x > i64::MAX as i128 {
        None
    } else {
        Some(x as i64)
    }
}

/// `verify`, statement for statement: `sig64` is the base64 decode of `sig` (a string, 64 bytes), `ring` ring's
/// answer on the canonical bytes of the object without `sig`.
pub fn verify_exec(o: &Slots, sig64: bool, ring: bool, now: i64) -> (r: Verdict)
    ensures
        r == verdict(slots_view(*o), sig64, ring, now),
{
    if !shape_exec(o) {
        return Verdict::Malformed;
    }
    if !sig64 {
        return Verdict::Malformed;
    }
    if !typed_exec(o) {
        return Verdict::Malformed;
    }
    if !v_one_exec(&o.v) || !nonce_ok_exec(&o.nonce) {
        return Verdict::Malformed;
    }
    if !ring {
        return Verdict::BadSignature;
    }
    if !aud_ok_exec(&o.aud) {
        return Verdict::WrongAudience;
    }
    let iat = int_exec(&o.iat);
    let exp = int_exec(&o.exp);
    // Checked, as the code: an out-of-range result is a refusal by its check, never a wrap.
    let life = checked_exec(exp as i128 - iat as i128);
    let too_long = exp <= iat || match life {
        Some(l) => l > 120,
        None => true,
    };
    if too_long {
        return Verdict::TooLong;
    }
    let latest = checked_exec(now as i128 + 30);
    let ahead = match latest {
        Some(l) => iat > l,
        None => true,
    };
    if ahead {
        return Verdict::NotYetValid;
    }
    let last = checked_exec(exp as i128 + 30);
    let late = match last {
        Some(l) => now > l,
        None => true,
    };
    if late {
        return Verdict::Expired;
    }
    Verdict::Ok
}

// ------------------------------------------------------------------ canonical_json, as the code writes it

proof fn lemma_body_snoc(a: Seq<u8>, c: u8)
    ensures
        body(a.push(c)) == body(a) + esc_byte(c),
    decreases a.len(),
{
    if a.len() == 0 {
        assert(a.push(c).drop_first() =~= Seq::<u8>::empty());
        assert(body(a.push(c)) =~= esc_byte(c) + body(Seq::<u8>::empty()));
        assert(body(a.push(c)) =~= body(a) + esc_byte(c));
    } else {
        lemma_body_snoc(a.drop_first(), c);
        assert(a.push(c).drop_first() =~= a.drop_first().push(c));
        assert(a.push(c)[0] == a[0]);
        assert(body(a.push(c)) =~= body(a) + esc_byte(c));
    }
}

fn push_all(out: &mut Vec<u8>, t: &Vec<u8>)
    ensures
        final(out)@ == old(out)@ + t@,
{
    let ghost o0 = out@;
    let mut i: usize = 0;
    while i < t.len()
        invariant
            i <= t@.len(),
            out@ == o0 + t@.subrange(0, i as int),
        decreases t.len() - i,
    {
        out.push(t[i]);
        proof {
            assert(out@ =~= o0 + t@.subrange(0, i + 1));
        }
        i += 1;
    }
    proof {
        assert(t@.subrange(0, t@.len() as int) =~= t@);
    }
}

fn esc_byte_exec(c: u8, out: &mut Vec<u8>)
    ensures
        final(out)@ == old(out)@ + esc_byte(c),
{
    let ghost o0 = out@;
    if c == 34 {
        out.push(92);
        out.push(34);
    } else if c == 92 {
        out.push(92);
        out.push(92);
    } else if c == 8 {
        out.push(92);
        out.push(98);
    } else if c == 9 {
        out.push(92);
        out.push(116);
    } else if c == 10 {
        out.push(92);
        out.push(110);
    } else if c == 12 {
        out.push(92);
        out.push(102);
    } else if c == 13 {
        out.push(92);
        out.push(114);
    } else if c < 32 {
        let hi: u8 = if c < 16 {
            48
        } else {
            49
        };
        let lo: u8 = if c < 16 {
            c
        } else {
            c - 16
        };
        let lo_hex: u8 = if lo < 10 {
            48 + lo
        } else {
            87 + lo
        };
        out.push(92);
        out.push(117);
        out.push(48);
        out.push(48);
        out.push(hi);
        out.push(lo_hex);
    } else {
        out.push(c);
    }
    proof {
        assert(out@ =~= o0 + esc_byte(c));
    }
}

fn esc_exec(s: &Vec<u8>, out: &mut Vec<u8>)
    ensures
        final(out)@ == old(out)@ + esc(s@),
{
    let ghost o0 = out@;
    out.push(34);
    proof {
        assert(s@.subrange(0, 0) =~= Seq::<u8>::empty());
        assert(out@ =~= o0 + seq![34u8] + body(s@.subrange(0, 0)));
    }
    let mut i: usize = 0;
    while i < s.len()
        invariant
            i <= s@.len(),
            out@ == o0 + seq![34u8] + body(s@.subrange(0, i as int)),
        decreases s.len() - i,
    {
        esc_byte_exec(s[i], out);
        proof {
            lemma_body_snoc(s@.subrange(0, i as int), s@[i as int]);
            assert(s@.subrange(0, i + 1) =~= s@.subrange(0, i as int).push(s@[i as int]));
            assert(out@ =~= o0 + seq![34u8] + body(s@.subrange(0, i + 1)));
        }
        i += 1;
    }
    proof {
        assert(s@.subrange(0, s@.len() as int) =~= s@);
    }
    out.push(34);
    proof {
        assert(out@ =~= o0 + esc(s@));
    }
}

fn udigits_exec(u: u64, out: &mut Vec<u8>)
    ensures
        final(out)@ == old(out)@ + udigits(u as nat),
    decreases u,
{
    let ghost o0 = out@;
    if u < 10 {
        out.push(48 + u as u8);
        proof {
            assert(out@ =~= o0 + udigits(u as nat));
        }
    } else {
        udigits_exec(u / 10, out);
        out.push(48 + (u % 10) as u8);
        proof {
            assert(((u as nat) / 10) as nat == (u / 10) as nat);
            assert(out@ =~= o0 + udigits(u as nat));
        }
    }
}

fn int_text_exec(n: i64, out: &mut Vec<u8>)
    ensures
        final(out)@ == old(out)@ + int_text(n as int),
{
    let ghost o0 = out@;
    if n < 0 {
        out.push(45);
        let u: u64 = (0i128 - n as i128) as u64;
        proof {
            assert(u as nat == (-(n as int)) as nat);
        }
        udigits_exec(u, out);
        proof {
            assert(out@ =~= o0 + int_text(n as int));
        }
    } else {
        udigits_exec(n as u64, out);
        proof {
            assert(out@ =~= o0 + int_text(n as int));
        }
    }
}

/// `more` of l[i..].
fn more_exec(l: &Vec<Vec<u8>>, i: usize, out: &mut Vec<u8>)
    requires
        i <= l@.len(),
    ensures
        final(out)@ == old(out)@ + more(views(l@).subrange(i as int, l@.len() as int)),
    decreases l@.len() - i,
{
    let ghost o0 = out@;
    let ghost sub = views(l@).subrange(i as int, l@.len() as int);
    if i == l.len() {
        out.push(93);
        proof {
            assert(sub.len() == 0);
            assert(out@ =~= o0 + more(sub));
        }
    } else {
        out.push(44);
        esc_exec(&l[i], out);
        more_exec(l, i + 1, out);
        proof {
            assert(sub[0] == l@[i as int]@);
            assert(sub.drop_first() =~= views(l@).subrange(i + 1, l@.len() as int));
            assert(out@ =~= o0 + more(sub));
        }
    }
}

fn arr_exec(l: &Vec<Vec<u8>>, out: &mut Vec<u8>)
    ensures
        final(out)@ == old(out)@ + arr(views(l@)),
{
    let ghost o0 = out@;
    let ghost vs = views(l@);
    out.push(91);
    if l.len() == 0 {
        out.push(93);
        proof {
            assert(out@ =~= o0 + arr(vs));
        }
    } else {
        esc_exec(&l[0], out);
        more_exec(l, 1, out);
        proof {
            assert(vs[0] == l@[0]@);
            assert(vs.drop_first() =~= vs.subrange(1, vs.len() as int));
            assert(out@ =~= o0 + arr(vs));
        }
    }
}

fn val_exec(v: &Val, out: &mut Vec<u8>)
    ensures
        final(out)@ == old(out)@ + val(js(*v)),
{
    let ghost o0 = out@;
    match v {
        Val::Null => {
            out.push(110);
            out.push(117);
            out.push(108);
            out.push(108);
            proof {
                assert(out@ =~= o0 + val(js(*v)));
            }
        },
        Val::Int(n) => int_text_exec(*n, out),
        Val::Str(s) => esc_exec(s, out),
        Val::Strs(l) => arr_exec(l, out),
        Val::Other(t) => push_all(out, t),
    }
}

pub struct FieldV {
    pub key: Vec<u8>,
    pub v: Val,
}

pub open spec fn fview(f: FieldV) -> Field {
    Field { key: f.key@, v: js(f.v) }
}

pub open spec fn fviews(fs: Seq<FieldV>) -> Seq<Field> {
    Seq::new(fs.len(), |i: int| fview(fs[i]))
}

fn field_exec(f: &FieldV, out: &mut Vec<u8>)
    ensures
        final(out)@ == old(out)@ + field(fview(*f)),
{
    let ghost o0 = out@;
    esc_exec(&f.key, out);
    out.push(58);
    val_exec(&f.v, out);
    proof {
        assert(out@ =~= o0 + field(fview(*f)));
    }
}

/// `rest` of fs[i..].
fn rest_exec(fs: &Vec<FieldV>, i: usize, out: &mut Vec<u8>)
    requires
        i <= fs@.len(),
    ensures
        final(out)@ == old(out)@ + rest(fviews(fs@).subrange(i as int, fs@.len() as int)),
    decreases fs@.len() - i,
{
    let ghost o0 = out@;
    let ghost sub = fviews(fs@).subrange(i as int, fs@.len() as int);
    if i == fs.len() {
        out.push(125);
        proof {
            assert(sub.len() == 0);
            assert(out@ =~= o0 + rest(sub));
        }
    } else {
        out.push(44);
        field_exec(&fs[i], out);
        rest_exec(fs, i + 1, out);
        proof {
            assert(sub[0] == fview(fs@[i as int]));
            assert(sub.drop_first() =~= fviews(fs@).subrange(i + 1, fs@.len() as int));
            assert(out@ =~= o0 + rest(sub));
        }
    }
}

/// `canonical_json` of an object whose entries are fs, already in key order (the code sorts them first).
pub fn canonical_exec(fs: &Vec<FieldV>) -> (out: Vec<u8>)
    ensures
        out@ == obj(fviews(fs@)),
{
    let mut out: Vec<u8> = Vec::new();
    let ghost f = fviews(fs@);
    out.push(123);
    if fs.len() == 0 {
        out.push(125);
        proof {
            assert(out@ =~= obj(f));
        }
    } else {
        field_exec(&fs[0], &mut out);
        rest_exec(fs, 1, &mut out);
        proof {
            assert(f[0] == fview(fs@[0]));
            assert(f.drop_first() =~= f.subrange(1, f.len() as int));
            assert(out@ =~= obj(f));
        }
    }
    out
}

// ------------------------------------------------------------------ not vacuous

pub open spec fn good(iat: i64, exp: i64, aud_value: Js) -> SlotsS {
    SlotsS {
        obj: true,
        extra: 0,
        aud: Some(aud_value),
        caller_id: Some(Js::Str(seq![115u8])),
        caller_name: Some(Js::Str(seq![103u8])),
        capabilities: Some(Js::Strs(seq![seq![115u8, 101, 99, 114, 101, 116, 115]])),
        environment: Some(Js::Null),
        exp: Some(Js::Int(exp)),
        iat: Some(Js::Int(iat)),
        name: Some(Js::Str(seq![78u8])),
        nonce: Some(Js::Str(Seq::new(32, |i: int| 48u8))),
        path: Some(Js::Null),
        project: Some(Js::Null),
        target: Some(Js::Str(seq![84u8])),
        v: Some(Js::Int(1)),
        sig: Some(Js::Str(seq![65u8])),
    }
}

pub proof fn witness_verify() {
    let yes = |_m: Seq<u8>| true;
    let no = |_m: Seq<u8>| false;
    let now: i64 = 1000;
    let ok = good(1000, 1120, Js::Str(aud()));
    assert(hex_nonce(str_of(ok.nonce)));
    assert(typed(ok));
    assert(verify(yes, ok, true, now) == Verdict::Ok);
    // The edges of the window: accepted at iat + 150, refused at iat + 151; iat 30 s ahead accepted, 31 refused.
    assert(verify(yes, ok, true, 1150) == Verdict::Ok);
    assert(verify(yes, ok, true, 1151) == Verdict::Expired);
    assert(verify(yes, good(1030, 1100, Js::Str(aud())), true, now) == Verdict::Ok);
    assert(verify(yes, good(1031, 1100, Js::Str(aud())), true, now) == Verdict::NotYetValid);
    assert(verify(yes, good(1000, 1121, Js::Str(aud())), true, now) == Verdict::TooLong);
    assert(verify(yes, good(1000, 1000, Js::Str(aud())), true, now) == Verdict::TooLong);
    assert(verify(no, ok, true, now) == Verdict::BadSignature);
    assert(verify(yes, ok, false, now) == Verdict::Malformed);
    let other_aud = Js::Str(seq![97u8]);
    assert(seq![97u8] != aud()) by {
        assert(seq![97u8].len() != aud().len());
    }
    assert(verify(yes, good(1000, 1120, other_aud), true, now) == Verdict::WrongAudience);
    // The ends of i64 (SDV-05): a lifetime whose difference overflows is too long, not wrapped to a small one; an exp
    // whose exp + 30 overflows is expired; a now whose now + 30 overflows is refused.
    assert(verify(yes, good(i64::MIN, 2000, Js::Str(aud())), true, now) == Verdict::TooLong);
    let end = good(i64::MAX - 60, i64::MAX, Js::Str(aud()));
    assert(verify(yes, end, true, (i64::MAX - 40) as i64) == Verdict::Expired);
    assert(verify(yes, ok, true, i64::MAX) == Verdict::NotYetValid);
}

pub proof fn witness_text() {
    // A quote inside a string is escaped: `"\""`.
    reveal_with_fuel(body, 2);
    assert(seq![34u8].drop_first() =~= Seq::<u8>::empty());
    assert(body(seq![34u8]) =~= seq![92u8, 34u8]);
    assert(esc(seq![34u8]) =~= seq![34u8, 92u8, 34u8, 34u8]);
    // Two different strings have different texts; so do two different values.
    let a = seq![97u8];
    let b = seq![98u8];
    assert(a != b) by {
        assert(a[0] != b[0]);
    }
    if esc(a) == esc(b) {
        assert(esc(a) + Seq::<u8>::empty() =~= esc(a));
        assert(esc(b) + Seq::<u8>::empty() =~= esc(b));
        c1_string(a, b, Seq::<u8>::empty(), Seq::<u8>::empty());
    }
    assert(esc(a) != esc(b));
}

pub proof fn witness_order() {
    // `caller_id` < `caller_name` (they differ at byte 7), and not the other way round.
    lemma_caller_keys();
    lemma_lt_asym(k_caller_id(), k_caller_name());
    assert(lt(k_caller_id(), k_caller_name()));
    assert(!lt(k_caller_name(), k_caller_id()));
}

fn main() {
}

} // verus!
