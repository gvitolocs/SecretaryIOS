//! Differential test: `lucina_assertion::verify` and `canonical_json` against a plain-Rust copy of the Verus kernel
//! `verification/verus/assertion_verify.rs` (its exec part: `verify_exec`, `canonical_exec`).
//!
//! The kernel's inputs that Verus does not model are computed here: the object's fields as the kernel's values (an
//! out-of-class value carries the code's own text), `sig64` (the base64 decode of `sig`, 64 bytes) and `ring` (ring's
//! Ed25519 verify on the kernel's own message bytes, so a code that signed or checked other bytes would differ).
//!
//! Inputs: a good assertion signed with a key made here; each field removed, retyped or changed one at a time (signed
//! again, to reach the checks after the signature, and changed after signing, to hit the signature); every `sig` shape;
//! times around the edges of the window; objects of random keys and values for canonical_json, each in several key
//! orders. Integers stay well inside i64: `a.exp - a.iat` and `a.exp + SKEW_SECS` overflow near its ends (see the
//! report of SD-R011), which panics in a test build.
//!
//! The same inputs run against copies with one bug planted each; every bug must be caught. Every verdict must occur.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use lucina_assertion::ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use lucina_assertion::{
    canonical_json, verify, Assertion, AssertionError, AUD, MAX_LIFETIME_SECS, SKEW_SECS,
};
use serde_json::{json, Map, Value};

/// The kernel's exec part. `Bug` plants one fault at a time.
mod kernel {
    #[derive(Clone, Debug)]
    pub enum Val {
        Null,
        Int(i64),
        Str(Vec<u8>),
        Strs(Vec<Vec<u8>>),
        Other(Vec<u8>),
    }

    #[derive(Clone, Debug, Default)]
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

    #[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
    pub enum Verdict {
        Ok,
        Malformed,
        BadSignature,
        WrongAudience,
        Expired,
        NotYetValid,
        TooLong,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Bug {
        None,
        /// `/` is escaped as `\/`.
        EscapeSolidus,
        /// `\u001F`, not `\u001f`.
        UppercaseHex,
        /// A newline is written `\u000a`.
        NamedAsU,
        /// Control bytes are written as they are.
        NoEscapeControl,
        /// The keys are written in the object's own order.
        NoSort,
        /// The keys are sorted ignoring ASCII case.
        SortCaseFold,
        /// `": "` between a key and its value.
        SpaceAfterColon,
        /// Another key besides the 14 is let through.
        ExtraAllowed,
        /// A missing `path` is let through.
        MissingPathAllowed,
        /// The signature is not checked.
        SignatureIgnored,
        /// The audience is not checked.
        AudienceIgnored,
        /// `v` is not checked.
        VersionIgnored,
        /// An uppercase nonce passes.
        NonceUppercase,
        /// A nonce of any length passes.
        NonceAnyLength,
        /// 121 seconds of lifetime pass.
        LifetimeOffByOne,
        /// exp == iat passes.
        ZeroLifetime,
        /// iat 31 s ahead passes.
        SkewAheadOffByOne,
        /// Refused already at exp + 30.
        ExpiredOffByOne,
        /// `name` may be null.
        NullNameAllowed,
        /// `project` must be a string.
        ProjectMustBeString,
        /// An array of anything passes as the capabilities.
        CapabilitiesAnyArray,
    }

    pub const BUGS: &[Bug] = &[
        Bug::EscapeSolidus,
        Bug::UppercaseHex,
        Bug::NamedAsU,
        Bug::NoEscapeControl,
        Bug::NoSort,
        Bug::SortCaseFold,
        Bug::SpaceAfterColon,
        Bug::ExtraAllowed,
        Bug::MissingPathAllowed,
        Bug::SignatureIgnored,
        Bug::AudienceIgnored,
        Bug::VersionIgnored,
        Bug::NonceUppercase,
        Bug::NonceAnyLength,
        Bug::LifetimeOffByOne,
        Bug::ZeroLifetime,
        Bug::SkewAheadOffByOne,
        Bug::ExpiredOffByOne,
        Bug::NullNameAllowed,
        Bug::ProjectMustBeString,
        Bug::CapabilitiesAnyArray,
    ];

    pub const AUD: &[u8] = b"lucina-rs/secret-deliver";

    /// The 13 signed keys, in the kernel's order (`ks()`).
    pub const KS: [&str; 13] = [
        "aud",
        "caller_id",
        "caller_name",
        "capabilities",
        "environment",
        "exp",
        "iat",
        "name",
        "nonce",
        "path",
        "project",
        "target",
        "v",
    ];

    // ---------------------------------------------------------------- canonical text

    fn hex_digit(d: u8, bug: Bug) -> u8 {
        if d < 10 {
            48 + d
        } else if bug == Bug::UppercaseHex {
            55 + d
        } else {
            87 + d
        }
    }

    /// `esc_byte_exec`.
    fn esc_byte(c: u8, out: &mut Vec<u8>, bug: Bug) {
        match c {
            34 => out.extend([92, 34]),
            92 => out.extend([92, 92]),
            47 if bug == Bug::EscapeSolidus => out.extend([92, 47]),
            c if c < 32 && bug == Bug::NoEscapeControl => out.push(c),
            10 if bug == Bug::NamedAsU => out.extend([92, 117, 48, 48, 48, 97]),
            8 => out.extend([92, 98]),
            9 => out.extend([92, 116]),
            10 => out.extend([92, 110]),
            12 => out.extend([92, 102]),
            13 => out.extend([92, 114]),
            c if c < 32 => {
                let hi = if c < 16 { 48 } else { 49 };
                let lo = if c < 16 { c } else { c - 16 };
                out.extend([92, 117, 48, 48, hi, hex_digit(lo, bug)]);
            }
            c => out.push(c),
        }
    }

    /// `esc_exec`.
    pub fn esc(s: &[u8], out: &mut Vec<u8>, bug: Bug) {
        out.push(34);
        for &c in s {
            esc_byte(c, out, bug);
        }
        out.push(34);
    }

    /// `udigits_exec`.
    fn udigits(u: u64, out: &mut Vec<u8>) {
        if u < 10 {
            out.push(48 + u as u8);
        } else {
            udigits(u / 10, out);
            out.push(48 + (u % 10) as u8);
        }
    }

    /// `int_text_exec`.
    fn int_text(n: i64, out: &mut Vec<u8>) {
        if n < 0 {
            out.push(45);
            udigits((0i128 - n as i128) as u64, out);
        } else {
            udigits(n as u64, out);
        }
    }

    /// `more_exec`.
    fn more(l: &[Vec<u8>], i: usize, out: &mut Vec<u8>, bug: Bug) {
        if i == l.len() {
            out.push(93);
        } else {
            out.push(44);
            esc(&l[i], out, bug);
            more(l, i + 1, out, bug);
        }
    }

    /// `val_exec`.
    pub fn val(v: &Val, out: &mut Vec<u8>, bug: Bug) {
        match v {
            Val::Null => out.extend(b"null"),
            Val::Int(n) => int_text(*n, out),
            Val::Str(s) => esc(s, out, bug),
            Val::Strs(l) => {
                out.push(91);
                if l.is_empty() {
                    out.push(93);
                } else {
                    esc(&l[0], out, bug);
                    more(l, 1, out, bug);
                }
            }
            Val::Other(t) => out.extend(t),
        }
    }

    fn field(key: &[u8], v: &Val, out: &mut Vec<u8>, bug: Bug) {
        esc(key, out, bug);
        out.push(58);
        if bug == Bug::SpaceAfterColon {
            out.push(32);
        }
        val(v, out, bug);
    }

    /// `canonical_exec`: the object text of these entries, in this order.
    pub fn obj(fs: &[(Vec<u8>, Val)], bug: Bug) -> Vec<u8> {
        let mut out = vec![123];
        if fs.is_empty() {
            out.push(125);
            return out;
        }
        field(&fs[0].0, &fs[0].1, &mut out, bug);
        for f in &fs[1..] {
            out.push(44);
            field(&f.0, &f.1, &mut out, bug);
        }
        out.push(125);
        out
    }

    /// canonical_json as the kernel states it: the entries sorted by key (`str`'s Ord, byte-lexicographic), then obj.
    pub fn canonical(fs: &[(Vec<u8>, Val)], bug: Bug) -> Vec<u8> {
        let mut fs = fs.to_vec();
        match bug {
            Bug::NoSort => {}
            Bug::SortCaseFold => fs.sort_by_key(|f| f.0.to_ascii_lowercase()),
            _ => fs.sort_by(|a, b| a.0.cmp(&b.0)),
        }
        obj(&fs, bug)
    }

    fn slot(o: &Slots, i: usize) -> Option<&Val> {
        [
            &o.aud,
            &o.caller_id,
            &o.caller_name,
            &o.capabilities,
            &o.environment,
            &o.exp,
            &o.iat,
            &o.name,
            &o.nonce,
            &o.path,
            &o.project,
            &o.target,
            &o.v,
        ][i]
            .as_ref()
    }

    /// `msg`: the 13 signed entries in key order (kfields), as an object.
    pub fn msg(o: &Slots, bug: Bug) -> Vec<u8> {
        let fs: Vec<(Vec<u8>, Val)> = (0..13)
            .map(|i| {
                (
                    KS[i].as_bytes().to_vec(),
                    slot(o, i).cloned().unwrap_or(Val::Null),
                )
            })
            .collect();
        obj(&fs, bug)
    }

    // ---------------------------------------------------------------- verify

    fn is_str(v: &Option<Val>) -> bool {
        matches!(v, Some(Val::Str(_)))
    }

    fn str_or_null(v: &Option<Val>) -> bool {
        matches!(v, Some(Val::Str(_)) | Some(Val::Null))
    }

    fn int(v: &Option<Val>) -> Option<i64> {
        match v {
            Some(Val::Int(n)) => Some(*n),
            _ => None,
        }
    }

    fn hex(s: &[u8], bug: Bug) -> bool {
        (s.len() == 32 || bug == Bug::NonceAnyLength)
            && s.iter().all(|&c| {
                c.is_ascii_digit()
                    || (b'a'..=b'f').contains(&c)
                    || (bug == Bug::NonceUppercase && (b'A'..=b'F').contains(&c))
            })
    }

    /// `verify_exec`.
    pub fn verify(o: &Slots, sig64: bool, ring: bool, now: i64, bug: Bug) -> Verdict {
        let present = [
            &o.aud,
            &o.caller_id,
            &o.caller_name,
            &o.capabilities,
            &o.environment,
            &o.exp,
            &o.iat,
            &o.name,
            &o.nonce,
            &o.target,
            &o.v,
            &o.sig,
        ]
        .iter()
        .all(|s| s.is_some())
            && (o.path.is_some() || bug == Bug::MissingPathAllowed);
        if !o.obj || (o.extra != 0 && bug != Bug::ExtraAllowed) || !present {
            return Verdict::Malformed;
        }
        if !sig64 {
            return Verdict::Malformed;
        }
        let caps = match &o.capabilities {
            Some(Val::Strs(_)) => true,
            Some(Val::Other(t)) => bug == Bug::CapabilitiesAnyArray && t.first() == Some(&91),
            _ => false,
        };
        let name =
            is_str(&o.name) || (bug == Bug::NullNameAllowed && matches!(o.name, Some(Val::Null)));
        let project = if bug == Bug::ProjectMustBeString {
            is_str(&o.project)
        } else {
            str_or_null(&o.project)
        };
        let path = str_or_null(&o.path) || (bug == Bug::MissingPathAllowed && o.path.is_none());
        let typed = caps
            && is_str(&o.caller_name)
            && is_str(&o.caller_id)
            && name
            && is_str(&o.target)
            && project
            && str_or_null(&o.environment)
            && path
            && is_str(&o.nonce)
            && int(&o.iat).is_some()
            && int(&o.exp).is_some();
        if !typed {
            return Verdict::Malformed;
        }
        let v_one = matches!(o.v, Some(Val::Int(1))) || bug == Bug::VersionIgnored;
        let nonce_ok = match &o.nonce {
            Some(Val::Str(s)) => hex(s, bug),
            _ => false,
        };
        if !v_one || !nonce_ok {
            return Verdict::Malformed;
        }
        if !ring && bug != Bug::SignatureIgnored {
            return Verdict::BadSignature;
        }
        let aud_ok = matches!(&o.aud, Some(Val::Str(s)) if s == AUD);
        if !aud_ok && bug != Bug::AudienceIgnored {
            return Verdict::WrongAudience;
        }
        let iat = int(&o.iat).unwrap() as i128;
        let exp = int(&o.exp).unwrap() as i128;
        let t = now as i128;
        let longest = if bug == Bug::LifetimeOffByOne {
            121
        } else {
            120
        };
        let too_short = if bug == Bug::ZeroLifetime {
            exp < iat
        } else {
            exp <= iat
        };
        if too_short || exp - iat > longest {
            return Verdict::TooLong;
        }
        let ahead = if bug == Bug::SkewAheadOffByOne {
            31
        } else {
            30
        };
        if iat > t + ahead {
            return Verdict::NotYetValid;
        }
        let late = if bug == Bug::ExpiredOffByOne {
            t >= exp + 30
        } else {
            t > exp + 30
        };
        if late {
            return Verdict::Expired;
        }
        Verdict::Ok
    }
}

use kernel::{Bug, Val, Verdict};

const NOW: i64 = 1_800_000_000;

/// The 14 fields `verify` requires.
const FIELDS: [&str; 14] = [
    "aud",
    "v",
    "caller_name",
    "caller_id",
    "capabilities",
    "name",
    "target",
    "project",
    "environment",
    "path",
    "nonce",
    "iat",
    "exp",
    "sig",
];

fn key() -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[42u8; 32]).unwrap()
}

fn pubkey() -> [u8; 32] {
    key().public_key().as_ref().try_into().unwrap()
}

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

/// A value as the kernel sees it; outside the class it carries the code's own text.
fn val_of(v: &Value) -> Val {
    match v {
        Value::Null => Val::Null,
        Value::Number(n) if n.as_i64().is_some() => Val::Int(n.as_i64().unwrap()),
        Value::String(s) => Val::Str(s.as_bytes().to_vec()),
        Value::Array(a) if a.iter().all(Value::is_string) => Val::Strs(
            a.iter()
                .map(|x| x.as_str().unwrap().as_bytes().to_vec())
                .collect(),
        ),
        other => Val::Other(canonical_json(other).into_bytes()),
    }
}

/// The entries, shuffled: serde_json's Map hands them over sorted, and the kernel must sort them itself.
fn entries(o: &Map<String, Value>, rng: &mut Rng) -> Vec<(Vec<u8>, Val)> {
    let mut es: Vec<(Vec<u8>, Val)> = o
        .iter()
        .map(|(k, v)| (k.as_bytes().to_vec(), val_of(v)))
        .collect();
    for i in (1..es.len()).rev() {
        es.swap(i, rng.below(i + 1));
    }
    es
}

fn slots_of(v: &Value) -> kernel::Slots {
    let Some(o) = v.as_object() else {
        return kernel::Slots::default();
    };
    let get = |k: &str| o.get(k).map(val_of);
    kernel::Slots {
        obj: true,
        extra: o.keys().filter(|k| !FIELDS.contains(&k.as_str())).count(),
        aud: get("aud"),
        caller_id: get("caller_id"),
        caller_name: get("caller_name"),
        capabilities: get("capabilities"),
        environment: get("environment"),
        exp: get("exp"),
        iat: get("iat"),
        name: get("name"),
        nonce: get("nonce"),
        path: get("path"),
        project: get("project"),
        target: get("target"),
        v: get("v"),
        sig: get("sig"),
    }
}

fn sig_bytes(v: &Value) -> Option<Vec<u8>> {
    STANDARD
        .decode(v.get("sig")?.as_str()?)
        .ok()
        .filter(|s| s.len() == 64)
}

/// The kernel's verdict on a signed object: sig64 and ring computed here, ring on the kernel's message.
fn kernel_verdict(v: &Value, now: i64, bug: Bug) -> Verdict {
    let o = slots_of(v);
    let sig = sig_bytes(v);
    let ring = sig.as_ref().is_some_and(|s| {
        UnparsedPublicKey::new(&ED25519, pubkey())
            .verify(&kernel::msg(&o, bug), s)
            .is_ok()
    });
    kernel::verify(&o, sig.is_some(), ring, now, bug)
}

fn verdict_of(r: &Result<Assertion, AssertionError>) -> Verdict {
    match r {
        Ok(_) => Verdict::Ok,
        Err(AssertionError::Malformed) => Verdict::Malformed,
        Err(AssertionError::BadSignature) => Verdict::BadSignature,
        Err(AssertionError::WrongAudience) => Verdict::WrongAudience,
        Err(AssertionError::Expired) => Verdict::Expired,
        Err(AssertionError::NotYetValid) => Verdict::NotYetValid,
        Err(AssertionError::TooLong) => Verdict::TooLong,
    }
}

fn sample() -> Assertion {
    Assertion {
        caller_name: "grok-bot".into(),
        caller_id: "sess-1".into(),
        capabilities: vec!["secrets".into()],
        name: "VODAFONE_SALERNO_L2TP_PSK".into(),
        target: "vpn-vodafone-salerno-l2tp".into(),
        project: None,
        environment: Some("prod".into()),
        path: None,
        nonce: "00112233445566778899aabbccddeeff".into(),
        iat: NOW,
        exp: NOW + 120,
    }
}

/// Sign any object as secretary-server does: `sig` over canonical_json of the rest.
fn sign_value(mut v: Value, k: &Ed25519KeyPair) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.remove("sig");
    }
    let sig = STANDARD.encode(k.sign(canonical_json(&v).as_bytes()).as_ref());
    if let Some(o) = v.as_object_mut() {
        o.insert("sig".into(), json!(sig));
    }
    v
}

/// The signed objects verify is run on, each with a `now`.
fn verify_cases() -> Vec<(Value, i64)> {
    let k = key();
    let good = sample().to_value();
    let mut out = vec![(sample().sign(&k), NOW + 5)];

    // Each field removed, signed again.
    for f in FIELDS {
        let mut v = good.clone();
        v.as_object_mut().unwrap().remove(f);
        out.push((sign_value(v, &k), NOW));
    }
    // An extra field; not an object at all.
    let mut v = good.clone();
    v["extra"] = json!(1);
    out.push((sign_value(v, &k), NOW));
    for v in [json!("x"), json!(null), json!([1, 2]), json!(7)] {
        out.push((v, NOW));
    }
    // Each field with another type or value, signed again (the checks after the signature), and changed after the
    // signature (the signature).
    let edits: Vec<(&str, Value)> = vec![
        ("aud", json!("lucina-rs/other")),
        ("aud", json!("lucina-rs/secret-deliver ")),
        ("aud", json!(1)),
        ("aud", json!(null)),
        ("v", json!(2)),
        ("v", json!(0)),
        ("v", json!("1")),
        ("v", json!(1.0)),
        ("v", json!(true)),
        ("v", json!(1u64)),
        ("caller_name", json!(null)),
        ("caller_name", json!(5)),
        ("caller_id", json!(["a"])),
        ("capabilities", json!("secrets")),
        ("capabilities", json!([1])),
        ("capabilities", json!([["secrets"]])),
        ("capabilities", json!([])),
        ("capabilities", json!(["secrets", "notes"])),
        ("capabilities", json!({"a": "b"})),
        ("name", json!(null)),
        ("name", json!(1)),
        ("name", json!("ANOTHER")),
        ("target", json!(null)),
        ("target", json!("canary-vpn")),
        ("project", json!("work")),
        ("project", json!(1)),
        ("project", json!(["x"])),
        ("environment", json!(null)),
        ("environment", json!(false)),
        ("path", json!("/")),
        ("path", json!(3)),
        ("nonce", json!("0011223344556677889AABBCCDDEEFF0")),
        ("nonce", json!("00112233445566778899aabbccddeef")),
        ("nonce", json!("00112233445566778899aabbccddeeff0")),
        ("nonce", json!("00112233445566778899aabbccddeefg")),
        ("nonce", json!("ffffffffffffffffffffffffffffffff")),
        ("nonce", json!(12)),
        ("iat", json!("1800000000")),
        ("iat", json!(1_800_000_000.5)),
        ("iat", json!(u64::MAX)),
        ("iat", json!(null)),
        ("exp", json!(1_800_000_120.0)),
        ("exp", json!(NOW + 60)),
        ("exp", json!(null)),
    ];
    for (f, x) in &edits {
        let mut v = good.clone();
        v[*f] = x.clone();
        out.push((sign_value(v.clone(), &k), NOW));
        let mut after = sample().sign(&k);
        after[*f] = x.clone();
        out.push((after, NOW));
    }
    // Every shape of `sig`.
    let other = Ed25519KeyPair::from_seed_unchecked(&[7u8; 32]).unwrap();
    out.push((sample().sign(&other), NOW));
    for s in [
        json!(1),
        json!(null),
        json!("not base64!"),
        json!(STANDARD.encode([0u8; 63])),
        json!(STANDARD.encode([0u8; 65])),
        json!(STANDARD.encode([0u8; 64])),
    ] {
        let mut v = sample().sign(&k);
        v["sig"] = s;
        out.push((v, NOW));
    }
    // The window's edges: lifetimes around 0 and 120, now around iat - 30 and exp + 30.
    for life in [-1, 0, 1, 60, 119, 120, 121] {
        let a = Assertion {
            iat: NOW,
            exp: NOW + life,
            ..sample()
        };
        let signed = a.sign(&k);
        for d in [-31, -30, -29, 0, 5, life + 29, life + 30, life + 31, 200] {
            out.push((signed.clone(), NOW + d));
        }
    }
    // Strings that need escaping, signed: they must still verify (signer and verifier agree byte for byte).
    for s in [
        "a\"b",
        "back\\slash",
        "tab\tnl\ncr\r",
        "\u{1}\u{1f}\u{7f}",
        "ünï/cödé 😀",
        "/",
    ] {
        let a = Assertion {
            caller_name: s.into(),
            name: s.into(),
            path: Some(s.into()),
            capabilities: vec![s.into(), "secrets".into()],
            ..sample()
        };
        out.push((a.sign(&k), NOW));
        out.push((
            Assertion {
                nonce: "0123456789abcdef0123456789abcdef".into(),
                ..a
            }
            .sign(&k),
            NOW + 149,
        ));
    }
    out
}

#[test]
fn verify_is_the_kernel_and_every_field_is_the_signed_one() {
    let cases = verify_cases();
    let mut seen = std::collections::HashSet::new();
    for (v, now) in &cases {
        let real = verify(&pubkey(), v, *now);
        let k = kernel_verdict(v, *now, Bug::None);
        assert_eq!(verdict_of(&real), k, "{v} at {now}");
        seen.insert(k);
        if let Ok(a) = real {
            // Each field of the assertion is the signed field.
            assert_eq!(a.to_value(), {
                let mut u = v.clone();
                u.as_object_mut().unwrap().remove("sig");
                u
            });
            assert!(a.iat - SKEW_SECS <= *now && *now <= a.iat + MAX_LIFETIME_SECS + SKEW_SECS);
        }
    }
    for want in [
        Verdict::Ok,
        Verdict::Malformed,
        Verdict::BadSignature,
        Verdict::WrongAudience,
        Verdict::Expired,
        Verdict::NotYetValid,
        Verdict::TooLong,
    ] {
        assert!(seen.contains(&want), "the cases never reached {want:?}");
    }
}

/// Random flat objects: keys and strings with every byte class that is escaped, values of the class and outside it.
fn objects() -> Vec<Map<String, Value>> {
    let mut rng = Rng(0xd1b5_4a32_d192_ed03);
    let pieces = [
        "a",
        "B",
        "z",
        "_",
        "/",
        "\"",
        "\\",
        "\n",
        "\t",
        "\r",
        "\u{8}",
        "\u{c}",
        "\u{1}",
        "\u{1f}",
        "\u{7f}",
        "é",
        "😀",
        " ",
        "0",
        "aud",
        "v",
        "caller_id",
        "caller_name",
    ];
    let word = |rng: &mut Rng| -> String { (0..rng.below(4)).map(|_| rng.pick(&pieces)).collect() };
    let mut out = Vec::new();
    for _ in 0..600 {
        let mut m = Map::new();
        for _ in 0..rng.below(7) {
            let key = word(&mut rng);
            let value = match rng.below(9) {
                0 => Value::Null,
                1 => json!(rng.next() as i64),
                2 => json!(rng.pick(&[0i64, -1, 9, 10, -10, i64::MAX, i64::MIN, 1_800_000_120])),
                3 | 4 => json!(word(&mut rng)),
                5 => json!((0..rng.below(4))
                    .map(|_| word(&mut rng))
                    .collect::<Vec<_>>()),
                6 => json!(rng.pick(&[true, false])),
                7 => json!(rng.next() as f64 / 7.0),
                _ => json!({"x": [1, "y"]}),
            };
            m.insert(key, value);
        }
        out.push(m);
    }
    out
}

/// The same object with its keys inserted in another order (the Map keeps or drops that order; either way the
/// canonical text must not move). Not through JSON text: serde_json's default float parser does not give back every
/// f64 it wrote.
fn reordered(m: &Map<String, Value>, rng: &mut Rng) -> Value {
    let mut keys: Vec<&String> = m.keys().collect();
    for i in (1..keys.len()).rev() {
        keys.swap(i, rng.below(i + 1));
    }
    let mut out = Map::new();
    for k in keys {
        out.insert(k.clone(), m[k.as_str()].clone());
    }
    Value::Object(out)
}

/// The assertion's own object, from JSON text with its keys in every rotation: the parser's order never reaches the
/// signed bytes.
#[test]
fn the_signed_bytes_do_not_depend_on_the_key_order_of_the_text() {
    let v = sample().to_value();
    let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
    for r in 0..keys.len() {
        let text: Vec<String> = keys[r..]
            .iter()
            .chain(&keys[..r])
            .map(|k| format!("{}:{}", json!(k), v[k.as_str()]))
            .collect();
        let parsed: Value = serde_json::from_str(&format!("{{{}}}", text.join(","))).unwrap();
        assert_eq!(canonical_json(&parsed), sample().canonical());
    }
}

#[test]
fn canonical_json_is_the_kernel_in_every_key_order() {
    let mut rng = Rng(0x0123_4567_89ab_cdef);
    for m in objects() {
        let v = Value::Object(m.clone());
        let real = canonical_json(&v);
        assert_eq!(
            real.as_bytes(),
            kernel::canonical(&entries(&m, &mut rng), Bug::None).as_slice(),
            "{v}"
        );
        for _ in 0..3 {
            assert_eq!(canonical_json(&reordered(&m, &mut rng)), real, "{v}");
        }
    }
    // The assertion: canonical() is msg of its fields, the fixed vector of the crate's own test included.
    let o = slots_of(&sample().sign(&key()));
    assert_eq!(
        sample().canonical().as_bytes(),
        kernel::msg(&o, Bug::None).as_slice()
    );
    let mut sorted = kernel::KS.to_vec();
    sorted.sort();
    assert_eq!(sorted, kernel::KS, "the kernel's key order is sorted");
}

/// Signer and verifier agree: verify of a.sign(k) returns a, for generated assertions, inside their window.
#[test]
fn a_signed_assertion_round_trips() {
    let mut rng = Rng(0x5851_f42d_4c95_7f2d);
    let strs = [
        "",
        "a",
        "grok-bot",
        "a\"b",
        "\\",
        "\n\u{1}",
        "ünï 😀",
        "/x/y",
    ];
    for _ in 0..400 {
        let life = 1 + rng.below(120) as i64;
        let iat = NOW + rng.below(1000) as i64 - 500;
        let a = Assertion {
            caller_name: rng.pick(&strs).into(),
            caller_id: rng.pick(&strs).into(),
            capabilities: (0..rng.below(4)).map(|_| rng.pick(&strs).into()).collect(),
            name: rng.pick(&strs).into(),
            target: rng.pick(&strs).into(),
            project: rng.pick(&[None, Some("personal".to_string()), Some("ü\"".to_string())]),
            environment: rng.pick(&[None, Some("prod".to_string())]),
            path: rng.pick(&[None, Some("/".to_string()), Some("/a/b".to_string())]),
            nonce: format!("{:016x}{:016x}", rng.next(), rng.next()),
            iat,
            exp: iat + life,
        };
        let signed = a.sign(&key());
        let now = iat - SKEW_SECS + rng.below((life + 2 * SKEW_SECS + 1) as usize) as i64;
        assert_eq!(verify(&pubkey(), &signed, now), Ok(a.clone()));
        assert_eq!(kernel_verdict(&signed, now, Bug::None), Verdict::Ok);
    }
}

#[test]
fn every_planted_bug_is_caught() {
    let cases = verify_cases();
    let objs = objects();
    let mut rng = Rng(0x94d0_49bb_1331_11eb);
    for bug in kernel::BUGS {
        let in_verify = cases
            .iter()
            .filter(|(v, now)| {
                verdict_of(&verify(&pubkey(), v, *now)) != kernel_verdict(v, *now, *bug)
            })
            .count();
        let in_canonical = objs
            .iter()
            .filter(|m| {
                canonical_json(&Value::Object((*m).clone())).as_bytes()
                    != kernel::canonical(&entries(m, &mut rng), *bug).as_slice()
            })
            .count();
        assert!(
            in_verify + in_canonical > 0,
            "the inputs would not notice {bug:?}"
        );
    }
}

#[test]
fn the_kernels_constants_are_the_codes() {
    assert_eq!(AUD.as_bytes(), kernel::AUD);
    assert_eq!(MAX_LIFETIME_SECS, 120);
    assert_eq!(SKEW_SECS, 30);
    let signed = sample().sign(&key());
    let mut keys: Vec<&str> = signed
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    let mut fields = FIELDS.to_vec();
    fields.sort();
    assert_eq!(
        keys, fields,
        "sign writes exactly the 14 fields verify requires"
    );
}
