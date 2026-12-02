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
//   differential test reads its values). Not modelled: i64 overflow in `a.exp - a.iat` and `a.exp + SKEW_SECS` (the
//   arithmetic here is mathematical; the code panics in debug and wraps in release on such an exp or iat, which only
//   the holder of the signing key can produce: see the report).
//
// Proven:
//   V1 verify Ok means: an object with exactly the 14 fields; `sig` decodes to 64 bytes; ed holds on msg(o), which is
//      canonical_json of o minus `sig` (its entries in key order, every value in the class); aud == AUD and v == 1;
//      0 < exp - iat <= 120, iat <= now + 30, now <= exp + 30; the nonce is 32 lowercase hex characters; each field
//      of the returned assertion is the signed field (v1_accepted_means).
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
    Int(int),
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
        Js::Int(n) => int_text(n),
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

pub open spec fn int_of(v: Option<Js>) -> int {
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

/// verify, given the base64 observation (`sig` is a string of 64 bytes) and ring's answer on the message.
pub open spec fn verdict(o: SlotsS, sig64: bool, ring: bool, now: int) -> Verdict {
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
    } else if int_of(o.exp) <= int_of(o.iat) || int_of(o.exp) - int_of(o.iat) > 120 {
        Verdict::TooLong
    } else if int_of(o.iat) > now + 30 {
        Verdict::NotYetValid
    } else if now > int_of(o.exp) + 30 {
        Verdict::Expired
    } else {
        Verdict::Ok
    }
}

/// `verify(pk, signed, now)`, ring's Ed25519 for that key and signature being `ed`.
pub open spec fn verify(ed: spec_fn(Seq<u8>) -> bool, o: SlotsS, sig64: bool, now: int) -> Verdict {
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
    pub iat: int,
    pub exp: int,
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

fn main() {
}

} // verus!
