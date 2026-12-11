//! The master key and the two encrypted files.
//!
//! Everything on disk goes through [`seal`] and [`open`]: AES-256-GCM with a
//! fresh 96-bit nonce per write and the file's own name as additional
//! authenticated data, so `vault.enc` and `replication-queue.enc` cannot be
//! swapped for each other. A secret value gets its own seal inside the vault,
//! bound to the project, environment, folder and name it belongs to, so a
//! copied row cannot speak for another.
//!
//! The key lives in a [`MasterKey`] that zeroizes on drop and never reaches
//! `Debug`, a log line or an error message.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

/// Bytes in the master key.
pub const KEY_BYTES: usize = 32;
/// Magic and version of a sealed file.
const MAGIC: &[u8; 4] = b"LSV1";
/// Prefix of a sealed secret value inside the vault.
const VALUE_PREFIX: &str = "lucina1:";
/// File name a key is auto-created under, for the error hint.
pub const DEFAULT_KEY_FILE: &str = "master.key";

pub type CryptoResult<T> = Result<T, CryptoError>;

/// Why the key or a vault file could not be used. Never carries a value.
#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("cannot write the vault: {0}")]
    Io(String),
    #[error("the master key is not usable: {0}")]
    BadKey(String),
    #[error("the vault file is not readable (wrong key or corrupt file)")]
    Corrupt,
}

impl From<std::io::Error> for CryptoError {
    fn from(e: std::io::Error) -> Self {
        CryptoError::Io(e.to_string())
    }
}

/// The 32-byte vault key.
pub struct MasterKey(Zeroizing<[u8; KEY_BYTES]>);

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MasterKey([redacted])")
    }
}

impl MasterKey {
    pub fn from_bytes(bytes: &[u8]) -> CryptoResult<Self> {
        if bytes.len() != KEY_BYTES {
            return Err(CryptoError::BadKey(format!(
                "expected {KEY_BYTES} bytes, got {}",
                bytes.len()
            )));
        }
        let mut buf = Zeroizing::new([0u8; KEY_BYTES]);
        buf.copy_from_slice(bytes);
        Ok(Self(buf))
    }

    /// [`KEY_BYTES`] from the CSPRNG.
    pub fn generate() -> CryptoResult<Self> {
        let mut buf = Zeroizing::new([0u8; KEY_BYTES]);
        rand_bytes(buf.as_mut())?;
        Ok(Self(buf))
    }

    pub fn as_hex(&self) -> String {
        hex::encode(&self.0[..])
    }

    fn aead(&self) -> CryptoResult<LessSafeKey> {
        UnboundKey::new(&AES_256_GCM, &self.0[..])
            .map(LessSafeKey::new)
            .map_err(|_| CryptoError::BadKey("not usable as an AES-256 key".into()))
    }

    /// Seal one secret value, bound to where it lives (`project|env|path|key`).
    pub fn seal_value(&self, aad: &str, plain: &str) -> CryptoResult<String> {
        let (nonce, key) = self.nonce_and_key()?;
        let mut buf = plain.as_bytes().to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad.as_bytes()),
            &mut buf,
        )
        .map_err(|_| CryptoError::Corrupt)?;
        let mut out = nonce.to_vec();
        out.extend_from_slice(&buf);
        buf.zeroize();
        Ok(format!("{VALUE_PREFIX}{}", URL_SAFE_NO_PAD.encode(out)))
    }

    /// Open a value sealed by [`MasterKey::seal_value`].
    pub fn open_value(&self, aad: &str, sealed: &str) -> CryptoResult<String> {
        let raw = URL_SAFE_NO_PAD
            .decode(
                sealed
                    .strip_prefix(VALUE_PREFIX)
                    .ok_or(CryptoError::Corrupt)?,
            )
            .map_err(|_| CryptoError::Corrupt)?;
        let plain = self.open_bytes(aad, &raw)?;
        let out = String::from_utf8(plain).map_err(|_| CryptoError::Corrupt)?;
        Ok(out)
    }

    fn nonce_and_key(&self) -> CryptoResult<([u8; NONCE_LEN], LessSafeKey)> {
        let mut nonce = [0u8; NONCE_LEN];
        rand_bytes(&mut nonce)?;
        Ok((nonce, self.aead()?))
    }

    fn open_bytes(&self, aad: &str, raw: &[u8]) -> CryptoResult<Vec<u8>> {
        if raw.len() < NONCE_LEN {
            return Err(CryptoError::Corrupt);
        }
        let (nonce, cipher) = raw.split_at(NONCE_LEN);
        let mut buf = cipher.to_vec();
        let key = self.aead()?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| CryptoError::Corrupt)?;
        let plain = key
            .open_in_place(nonce, Aad::from(aad.as_bytes()), &mut buf)
            .map_err(|_| CryptoError::Corrupt)?
            .to_vec();
        buf.zeroize();
        Ok(plain)
    }
}

/// Read the master key file: raw 32 bytes or 64 hex characters, trailing
/// whitespace allowed. `auto_init` writes a fresh key (0600) when the file is
/// missing; a key that exists is never overwritten.
pub fn load_master_key(path: &Path, auto_init: bool) -> CryptoResult<MasterKey> {
    match std::fs::read(path) {
        Ok(raw) => key_from_bytes(&raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && auto_init => {
            let key = MasterKey::generate()?;
            write_private(path, key.as_hex().as_bytes())?;
            Ok(key)
        }
        Err(e) => Err(CryptoError::BadKey(format!(
            "{}: {} (create it, or start with --auto-init-key)",
            path.display(),
            e.kind()
        ))),
    }
}

fn key_from_bytes(raw: &[u8]) -> CryptoResult<MasterKey> {
    let trimmed = raw.trim_ascii();
    if trimmed.len() == KEY_BYTES {
        return MasterKey::from_bytes(trimmed);
    }
    if trimmed.len() == KEY_BYTES * 2 {
        if let Some(hex) = std::str::from_utf8(trimmed).ok().and_then(hex::decode) {
            return MasterKey::from_bytes(&hex);
        }
    }
    Err(CryptoError::BadKey(format!(
        "expected {KEY_BYTES} raw bytes or {} hex characters",
        KEY_BYTES * 2
    )))
}

/// `0700` data directory, created if it is not there: only the owner walks in.
pub fn ensure_private_dir(dir: &Path) -> CryptoResult<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Write `bytes` to `path` atomically with mode `0600`: a private temp file
/// beside the target, fsync, rename, then fsync the directory so the rename
/// survives a crash. A half-written file is never left behind.
pub fn write_private(path: &Path, bytes: &[u8]) -> CryptoResult<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = dir {
        std::fs::create_dir_all(dir)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let tmp = dir.unwrap_or(Path::new(".")).join(format!(
        ".{name}.{}.{:08x}.tmp",
        std::process::id(),
        rand_u32()
    ));
    let result = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        if let Some(dir) = dir {
            if let Ok(d) = std::fs::File::open(dir) {
                let _ = d.sync_all();
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// True when `path` is not readable by group or others.
pub fn mode_is_private(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o077 == 0)
        .unwrap_or(true)
}

/// Encrypt `plain` into `LSV1 || nonce || ciphertext+tag`.
pub fn seal(key: &MasterKey, aad: &str, plain: &[u8]) -> CryptoResult<Vec<u8>> {
    let (nonce, aead) = key.nonce_and_key()?;
    let mut buf = plain.to_vec();
    aead.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(aad.as_bytes()),
        &mut buf,
    )
    .map_err(|_| CryptoError::Corrupt)?;
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&buf);
    buf.zeroize();
    Ok(out)
}

/// Decrypt what [`seal`] wrote, refusing a file sealed under another name.
pub fn open(key: &MasterKey, aad: &str, blob: &[u8]) -> CryptoResult<Vec<u8>> {
    let body = blob
        .strip_prefix(MAGIC.as_slice())
        .ok_or(CryptoError::Corrupt)?;
    key.open_bytes(aad, body)
}

/// SHA-256 of a credential, hex: all the vault keeps of a client secret.
pub fn digest(what: &str) -> String {
    hex::encode(&Sha256::digest(what.as_bytes()))
}

/// Compare two digests without leaking which byte differed.
pub fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn rand_bytes(buf: &mut [u8]) -> CryptoResult<()> {
    SystemRandom::new()
        .fill(buf)
        .map_err(|_| CryptoError::BadKey("the system random source failed".into()))
}

fn rand_u32() -> u32 {
    let mut buf = [0u8; 4];
    if rand_bytes(&mut buf).is_ok() {
        u32::from_le_bytes(buf)
    } else {
        std::process::id()
    }
}

/// CSPRNG bytes, hex: client ids, client secrets and access tokens.
pub fn token_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand_bytes(&mut buf).expect("the system random source is there");
    hex::encode(&buf)
}

/// Lowercase hex, so the crate needs no new dependency for it.
mod hex {
    pub fn encode(bytes: &[u8]) -> String {
        const DIGITS: [char; 16] = [
            '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
        ];
        let mut out = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            out.push(DIGITS[(b >> 4) as usize]);
            out.push(DIGITS[(b & 0x0f) as usize]);
        }
        out
    }

    /// `None` unless it is even-length hex.
    pub fn decode(text: &str) -> Option<Vec<u8>> {
        let b = text.as_bytes();
        if !b.len().is_multiple_of(2) {
            return None;
        }
        let mut out = Vec::with_capacity(b.len() / 2);
        for pair in b.chunks(2) {
            let hi = (pair[0] as char).to_digit(16)?;
            let lo = (pair[1] as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> MasterKey {
        MasterKey::generate().unwrap()
    }

    #[test]
    fn the_master_key_never_prints() {
        assert_eq!(format!("{:?}", key()), "MasterKey([redacted])");
    }

    #[test]
    fn files_round_trip_and_bind_to_their_name() {
        let k = key();
        let blob = seal(&k, "vault.enc", b"{\"a\":1}").unwrap();
        assert_eq!(open(&k, "vault.enc", &blob).unwrap(), b"{\"a\":1}");
        assert!(open(&k, "replication-queue.enc", &blob).is_err());
        assert_ne!(blob, seal(&k, "vault.enc", b"{\"a\":1}").unwrap());
        assert!(open(&k, "vault.enc", b"not our file").is_err());
    }

    #[test]
    fn tampering_is_refused() {
        let k = key();
        let mut blob = seal(&k, "vault.enc", b"payload").unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 1;
        assert!(open(&k, "vault.enc", &blob).is_err());
    }

    #[test]
    fn secret_values_are_sealed_and_bound_to_their_row() {
        let k = key();
        let aad = "p1|prod|/lucina|API_KEY";
        let sealed = k.seal_value(aad, "hunter2-app-password").unwrap();
        assert!(sealed.starts_with(VALUE_PREFIX));
        assert!(!sealed.contains("hunter2"));
        assert_eq!(k.open_value(aad, &sealed).unwrap(), "hunter2-app-password");
        assert!(k.open_value("p1|prod|/other|API_KEY", &sealed).is_err());
        assert!(k.open_value(aad, "plaintext").is_err());
    }

    #[test]
    fn the_key_file_accepts_raw_bytes_or_hex() {
        assert_eq!(key_from_bytes(&[7u8; KEY_BYTES]).unwrap().0[..], [7u8; 32]);
        assert_eq!(
            key_from_bytes(format!("{}\n", "ab".repeat(KEY_BYTES)).as_bytes())
                .unwrap()
                .0[..],
            [0xab; 32]
        );
        assert!(key_from_bytes(b"tooshort").is_err());
        assert!(key_from_bytes("zz".repeat(KEY_BYTES).as_bytes()).is_err());
    }

    #[test]
    fn auto_init_writes_the_key_once_and_privately() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DEFAULT_KEY_FILE);

        let k = load_master_key(&path, true).unwrap();
        let mode = path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(load_master_key(&path, true).unwrap().0[..], k.0[..]);
        assert_eq!(load_master_key(&path, false).unwrap().0[..], k.0[..]);

        assert!(load_master_key(&dir.path().join("nothing"), false).is_err());
        assert!(path.exists());
    }

    #[test]
    fn atomic_write_leaves_no_temp_file_and_keeps_it_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.enc");
        write_private(&path, b"first").unwrap();
        write_private(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        let mode = path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(mode_is_private(&path));
        std::fs::write(dir.path().join("loose"), b"x").unwrap();
        std::fs::set_permissions(
            dir.path().join("loose"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(!mode_is_private(&dir.path().join("loose")));
        let leftovers = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn data_dir_is_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("lucina-secrets");
        ensure_private_dir(&vault).unwrap();
        assert_eq!(
            vault.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn digests_are_compared_in_constant_time() {
        let a = digest("client-secret-value");
        assert_eq!(a, digest("client-secret-value"));
        assert_ne!(a, digest("client-secret-valuF"));
        assert!(ct_eq(&a, &digest("client-secret-value")));
        assert!(!ct_eq(&a, "dead"));
        assert!(!ct_eq(&a, &a.repeat(2)));
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn hex_and_tokens() {
        assert_eq!(hex::encode(b"\x0a\xff"), "0aff");
        assert_eq!(hex::decode("0Aff").unwrap(), vec![0x0a, 0xff]);
        assert!(hex::decode("0").is_none());
        assert!(hex::decode("zz").is_none());
        let t = token_hex(32);
        assert_eq!(t.len(), 64);
        assert_ne!(t, token_hex(32));
    }
}
