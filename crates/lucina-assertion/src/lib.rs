//! The delivery assertion (owner decision 2026-11-30: no card over the authenticated MCP, so the proof that a request
//! came through it must be unforgeable by the other holders of the shared service token).
//!
//! secretary-server signs, per request, with an Ed25519 key of its own for this purpose (not the owner-grant key):
//! canonical JSON (keys sorted, no whitespace) of
//! `{"aud":"lucina-rs/secret-deliver","v":1,"caller_name","caller_id","capabilities","name","target","project"|null,
//! "environment"|null,"path"|null,"nonce":"<32 hex>","iat","exp"}` plus `sig`, base64 (standard) of the signature over
//! exactly those canonical bytes. lucina-rs verifies it with the public key pinned in its config, then checks the
//! fields against the request and that the nonce is new (that part is lucina-rs's: [`verify`] only proves the signature,
//! the audience, the shape and the time window).

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
pub use ring;
use serde_json::{json, Value};

pub const AUD: &str = "lucina-rs/secret-deliver";
/// Longest `exp - iat`.
pub const MAX_LIFETIME_SECS: i64 = 120;
/// Clock skew allowed either way.
pub const SKEW_SECS: i64 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assertion {
    pub caller_name: String,
    pub caller_id: String,
    pub capabilities: Vec<String>,
    pub name: String,
    pub target: String,
    pub project: Option<String>,
    pub environment: Option<String>,
    pub path: Option<String>,
    /// 32 lowercase hex characters.
    pub nonce: String,
    pub iat: i64,
    pub exp: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssertionError {
    Malformed,
    BadSignature,
    WrongAudience,
    /// `now` is past `exp` (plus skew).
    Expired,
    /// `iat` is in the future (beyond skew).
    NotYetValid,
    /// `exp - iat` is not in 1..=120.
    TooLong,
}

impl Assertion {
    /// The signed object without `sig`.
    pub fn to_value(&self) -> Value {
        json!({
            "aud": AUD, "v": 1, "caller_name": self.caller_name, "caller_id": self.caller_id,
            "capabilities": self.capabilities, "name": self.name, "target": self.target,
            "project": self.project, "environment": self.environment, "path": self.path,
            "nonce": self.nonce, "iat": self.iat, "exp": self.exp,
        })
    }

    /// The exact bytes that are signed.
    pub fn canonical(&self) -> String {
        canonical_json(&self.to_value())
    }

    /// The object to send: the assertion plus `sig`.
    pub fn sign(&self, key: &ring::signature::Ed25519KeyPair) -> Value {
        let mut v = self.to_value();
        v["sig"] = json!(STANDARD.encode(key.sign(self.canonical().as_bytes()).as_ref()));
        v
    }
}

/// Compact JSON with object keys sorted.
pub fn canonical_json(v: &Value) -> String {
    let mut out = String::new();
    write(v, &mut out);
    out
}

fn write(v: &Value, out: &mut String) {
    match v {
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(x, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                write(&o[k], out);
            }
            out.push('}');
        }
        other => out.push_str(&serde_json::to_string(other).unwrap_or_default()),
    }
}

/// The public key as base64 of 32 bytes.
pub fn public_key_from_base64(s: &str) -> Result<[u8; 32], String> {
    let raw = STANDARD
        .decode(s.trim())
        .map_err(|_| "assertion public key is not base64".to_owned())?;
    <[u8; 32]>::try_from(raw.as_slice())
        .map_err(|_| format!("assertion public key is {} bytes, expected 32", raw.len()))
}

fn text(v: &Value, k: &str) -> Result<String, AssertionError> {
    v[k].as_str()
        .map(str::to_owned)
        .ok_or(AssertionError::Malformed)
}

fn maybe(v: &Value, k: &str) -> Result<Option<String>, AssertionError> {
    match &v[k] {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        _ => Err(AssertionError::Malformed),
    }
}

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

/// Check shape, audience, time window and signature. The fields are the caller's to compare with the request.
pub fn verify(
    public_key: &[u8; 32],
    signed: &Value,
    now: i64,
) -> Result<Assertion, AssertionError> {
    let obj = signed.as_object().ok_or(AssertionError::Malformed)?;
    if obj.len() != FIELDS.len() || !FIELDS.iter().all(|f| obj.contains_key(*f)) {
        return Err(AssertionError::Malformed);
    }
    let sig = STANDARD
        .decode(signed["sig"].as_str().ok_or(AssertionError::Malformed)?)
        .map_err(|_| AssertionError::Malformed)?;
    if sig.len() != 64 {
        return Err(AssertionError::Malformed);
    }
    let capabilities = signed["capabilities"]
        .as_array()
        .ok_or(AssertionError::Malformed)?
        .iter()
        .map(|c| {
            c.as_str()
                .map(str::to_owned)
                .ok_or(AssertionError::Malformed)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let a = Assertion {
        caller_name: text(signed, "caller_name")?,
        caller_id: text(signed, "caller_id")?,
        capabilities,
        name: text(signed, "name")?,
        target: text(signed, "target")?,
        project: maybe(signed, "project")?,
        environment: maybe(signed, "environment")?,
        path: maybe(signed, "path")?,
        nonce: text(signed, "nonce")?,
        iat: signed["iat"].as_i64().ok_or(AssertionError::Malformed)?,
        exp: signed["exp"].as_i64().ok_or(AssertionError::Malformed)?,
    };
    if signed["v"] != 1
        || a.nonce.len() != 32
        || !a
            .nonce
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(AssertionError::Malformed);
    }
    // The signature first: nothing below is believed before it holds. The audience is inside the signed bytes.
    let mut unsigned = signed.clone();
    if let Some(o) = unsigned.as_object_mut() {
        o.remove("sig");
    }
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public_key)
        .verify(canonical_json(&unsigned).as_bytes(), &sig)
        .map_err(|_| AssertionError::BadSignature)?;
    if signed["aud"] != AUD {
        return Err(AssertionError::WrongAudience);
    }
    // Checked: a sum or difference outside i64 is a refusal by the check it belongs to, never a wrap (SDV-05).
    if a.exp <= a.iat
        || a.exp
            .checked_sub(a.iat)
            .is_none_or(|life| life > MAX_LIFETIME_SECS)
    {
        return Err(AssertionError::TooLong);
    }
    if now
        .checked_add(SKEW_SECS)
        .is_none_or(|latest| a.iat > latest)
    {
        return Err(AssertionError::NotYetValid);
    }
    if a.exp.checked_add(SKEW_SECS).is_none_or(|last| now > last) {
        return Err(AssertionError::Expired);
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    const NOW: i64 = 1_800_000_000;

    fn key() -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[7u8; 32]).unwrap()
    }

    fn pubkey() -> [u8; 32] {
        key().public_key().as_ref().try_into().unwrap()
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

    /// A fixed vector, for the signing side (secretary-server) to reproduce byte for byte.
    #[test]
    fn the_canonical_bytes_and_the_signature_are_fixed() {
        assert_eq!(
            sample().canonical(),
            r#"{"aud":"lucina-rs/secret-deliver","caller_id":"sess-1","caller_name":"grok-bot","capabilities":["secrets"],"environment":"prod","exp":1800000120,"iat":1800000000,"name":"VODAFONE_SALERNO_L2TP_PSK","nonce":"00112233445566778899aabbccddeeff","path":null,"project":null,"target":"vpn-vodafone-salerno-l2tp","v":1}"#
        );
        assert_eq!(
            STANDARD.encode(pubkey()),
            "6kpsY+KcUgq+9VB7Ey7F+ZVHdq6+vnuSQh7qaRRG0iw="
        );
        assert_eq!(sample().sign(&key())["sig"], "omPpEsBSojwJvkOQQDGw9b0qAcodwbjnAfYXz2Y9HGygf6iJMaQnn9weGkia4Ei7JygxAA55kR8i3vEG6GiIAw==");
    }

    #[test]
    fn a_signed_assertion_verifies_and_round_trips() {
        let signed = sample().sign(&key());
        assert_eq!(verify(&pubkey(), &signed, NOW + 5), Ok(sample()));
        assert_eq!(
            public_key_from_base64(&STANDARD.encode(pubkey())),
            Ok(pubkey())
        );
        assert!(public_key_from_base64("AAAA").is_err());
        assert!(public_key_from_base64("not base64!").is_err());
    }

    #[test]
    fn a_wrong_key_or_a_changed_field_fails_the_signature() {
        let signed = sample().sign(&key());
        let other = Ed25519KeyPair::from_seed_unchecked(&[8u8; 32]).unwrap();
        let other_pub: [u8; 32] = other.public_key().as_ref().try_into().unwrap();
        assert_eq!(
            verify(&other_pub, &signed, NOW),
            Err(AssertionError::BadSignature)
        );
        for (field, value) in [
            ("target", json!("canary-vpn")),
            ("name", json!("OTHER")),
            ("capabilities", json!(["secrets", "admin"])),
            ("project", json!("work")),
            ("nonce", json!("ffeeddccbbaa99887766554433221100")),
            ("exp", json!(NOW + 100)),
        ] {
            let mut v = signed.clone();
            v[field] = value;
            assert_eq!(
                verify(&pubkey(), &v, NOW),
                Err(AssertionError::BadSignature),
                "{field}"
            );
        }
        let mut v = signed.clone();
        v["sig"] = json!("");
        assert_eq!(verify(&pubkey(), &v, NOW), Err(AssertionError::Malformed));
    }

    #[test]
    fn the_time_window_is_two_minutes_with_thirty_seconds_of_skew() {
        let sign = |iat: i64, exp: i64| {
            Assertion {
                iat,
                exp,
                ..sample()
            }
            .sign(&key())
        };
        assert!(
            verify(&pubkey(), &sign(NOW, NOW + 120), NOW + 150).is_ok(),
            "exp + skew"
        );
        assert_eq!(
            verify(&pubkey(), &sign(NOW, NOW + 120), NOW + 151),
            Err(AssertionError::Expired)
        );
        assert!(
            verify(&pubkey(), &sign(NOW + 30, NOW + 100), NOW).is_ok(),
            "iat within skew"
        );
        assert_eq!(
            verify(&pubkey(), &sign(NOW + 31, NOW + 100), NOW),
            Err(AssertionError::NotYetValid)
        );
        assert_eq!(
            verify(&pubkey(), &sign(NOW, NOW + 121), NOW),
            Err(AssertionError::TooLong)
        );
        assert_eq!(
            verify(&pubkey(), &sign(NOW, NOW), NOW),
            Err(AssertionError::TooLong),
            "exp must be after iat"
        );
    }

    // SDV-05: times at the ends of i64 are refused, never wrapped and never a panic.
    fn signed_at(iat: i64, exp: i64) -> Value {
        Assertion {
            iat,
            exp,
            ..sample()
        }
        .sign(&key())
    }

    #[test]
    fn a_lifetime_that_overflows_is_too_long() {
        assert_eq!(
            verify(&pubkey(), &signed_at(i64::MIN, NOW + 1_000_000_000), NOW),
            Err(AssertionError::TooLong)
        );
    }

    #[test]
    fn an_exp_at_the_end_of_i64_is_refused() {
        let signed = signed_at(i64::MAX - 60, i64::MAX);
        for now in [NOW, i64::MAX - 10] {
            assert!(verify(&pubkey(), &signed, now).is_err(), "now = {now}");
        }
    }

    #[test]
    fn a_now_at_the_end_of_i64_is_refused() {
        assert!(verify(&pubkey(), &sample().sign(&key()), i64::MAX).is_err());
    }

    #[test]
    fn audience_version_extra_fields_and_bad_nonces_are_refused() {
        let resign = |edit: &dyn Fn(&mut Value)| {
            // A correctly signed object that is wrong in itself: sign the edited bytes.
            let mut v = sample().to_value();
            edit(&mut v);
            v["sig"] = json!(STANDARD.encode(
                key()
                    .sign(
                        canonical_json(&{
                            let mut c = v.clone();
                            c.as_object_mut().unwrap().remove("sig");
                            c
                        })
                        .as_bytes()
                    )
                    .as_ref()
            ));
            v
        };
        assert_eq!(
            verify(
                &pubkey(),
                &resign(&|v| v["aud"] = json!("lucina-rs/other")),
                NOW
            ),
            Err(AssertionError::WrongAudience)
        );
        assert_eq!(
            verify(&pubkey(), &resign(&|v| v["v"] = json!(2)), NOW),
            Err(AssertionError::Malformed)
        );
        assert_eq!(
            verify(&pubkey(), &resign(&|v| v["extra"] = json!(1)), NOW),
            Err(AssertionError::Malformed)
        );
        assert_eq!(
            verify(&pubkey(), &resign(&|v| v["nonce"] = json!("ABCD")), NOW),
            Err(AssertionError::Malformed)
        );
        assert_eq!(
            verify(&pubkey(), &resign(&|v| v["capabilities"] = json!([1])), NOW),
            Err(AssertionError::Malformed)
        );
        assert_eq!(
            verify(&pubkey(), &json!("x"), NOW),
            Err(AssertionError::Malformed)
        );
    }
}
