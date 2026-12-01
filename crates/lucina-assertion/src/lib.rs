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
    let _ = v;
    String::new()
}

/// The public key as base64 of 32 bytes.
pub fn public_key_from_base64(s: &str) -> Result<[u8; 32], String> {
    let _ = s;
    Err("not written".into())
}

/// Check shape, audience, time window and signature. The fields are the caller's to compare with the request.
pub fn verify(public_key: &[u8; 32], signed: &Value, now: i64) -> Result<Assertion, AssertionError> {
    let _ = (public_key, signed, now);
    Err(AssertionError::Malformed)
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
        assert_eq!(STANDARD.encode(pubkey()), "TODO-PUBLIC-KEY");
        assert_eq!(sample().sign(&key())["sig"], "TODO-SIGNATURE");
    }

    #[test]
    fn a_signed_assertion_verifies_and_round_trips() {
        let signed = sample().sign(&key());
        assert_eq!(verify(&pubkey(), &signed, NOW + 5), Ok(sample()));
        assert_eq!(public_key_from_base64(&STANDARD.encode(pubkey())), Ok(pubkey()));
        assert!(public_key_from_base64("AAAA").is_err());
        assert!(public_key_from_base64("not base64!").is_err());
    }

    #[test]
    fn a_wrong_key_or_a_changed_field_fails_the_signature() {
        let signed = sample().sign(&key());
        let other = Ed25519KeyPair::from_seed_unchecked(&[8u8; 32]).unwrap();
        let other_pub: [u8; 32] = other.public_key().as_ref().try_into().unwrap();
        assert_eq!(verify(&other_pub, &signed, NOW), Err(AssertionError::BadSignature));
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
            assert_eq!(verify(&pubkey(), &v, NOW), Err(AssertionError::BadSignature), "{field}");
        }
        let mut v = signed.clone();
        v["sig"] = json!("");
        assert_eq!(verify(&pubkey(), &v, NOW), Err(AssertionError::Malformed));
    }

    #[test]
    fn the_time_window_is_two_minutes_with_thirty_seconds_of_skew() {
        let sign = |iat: i64, exp: i64| Assertion { iat, exp, ..sample() }.sign(&key());
        assert!(verify(&pubkey(), &sign(NOW, NOW + 120), NOW + 150).is_ok(), "exp + skew");
        assert_eq!(verify(&pubkey(), &sign(NOW, NOW + 120), NOW + 151), Err(AssertionError::Expired));
        assert!(verify(&pubkey(), &sign(NOW + 30, NOW + 100), NOW).is_ok(), "iat within skew");
        assert_eq!(verify(&pubkey(), &sign(NOW + 31, NOW + 100), NOW), Err(AssertionError::NotYetValid));
        assert_eq!(verify(&pubkey(), &sign(NOW, NOW + 121), NOW), Err(AssertionError::TooLong));
        assert_eq!(verify(&pubkey(), &sign(NOW, NOW), NOW), Err(AssertionError::TooLong), "exp must be after iat");
    }

    #[test]
    fn audience_version_extra_fields_and_bad_nonces_are_refused() {
        let resign = |edit: &dyn Fn(&mut Value)| {
            // A correctly signed object that is wrong in itself: sign the edited bytes.
            let mut v = sample().to_value();
            edit(&mut v);
            v["sig"] = json!(STANDARD.encode(key().sign(canonical_json(&{
                let mut c = v.clone();
                c.as_object_mut().unwrap().remove("sig");
                c
            }).as_bytes()).as_ref()));
            v
        };
        assert_eq!(verify(&pubkey(), &resign(&|v| v["aud"] = json!("lucina-rs/other")), NOW), Err(AssertionError::WrongAudience));
        assert_eq!(verify(&pubkey(), &resign(&|v| v["v"] = json!(2)), NOW), Err(AssertionError::Malformed));
        assert_eq!(verify(&pubkey(), &resign(&|v| v["extra"] = json!(1)), NOW), Err(AssertionError::Malformed));
        assert_eq!(verify(&pubkey(), &resign(&|v| v["nonce"] = json!("ABCD")), NOW), Err(AssertionError::Malformed));
        assert_eq!(verify(&pubkey(), &resign(&|v| v["capabilities"] = json!([1])), NOW), Err(AssertionError::Malformed));
        assert_eq!(verify(&pubkey(), &json!("x"), NOW), Err(AssertionError::Malformed));
    }
}
