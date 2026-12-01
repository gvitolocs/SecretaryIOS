//! The Mac receiver client (protocol v1, fixed by the lead): SSH with the pinned host key and the deliver key,
//! one JSON line per request on stdin, one per reply on stdout, no remote command (the Mac's `authorized_keys`
//! forces `lucina-secret-receiver`). The value goes ONLY on the ssh child's stdin, as base64 inside the deliver
//! line, built in a zeroizing buffer. Never in argv, never in the child's environment, never in a reply.

use std::ffi::OsString;

use lucina_secrets::SecretValue;
use zeroize::Zeroizing;

use super::config::Ssh;
use super::decide::Console;

/// Why a receiver call did not work. Never carries a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecvError {
    /// ssh exit 255 or a host key mismatch.
    Identity,
    /// No answer in time.
    Timeout,
    /// The receiver refused with this code (`locked`, `no_user`, `unknown_target`, ...).
    Refused(String),
    /// Anything else: bad JSON, a wrong nonce, an ssh that could not start.
    Protocol,
}

impl RecvError {
    /// The plain reason for the caller.
    pub fn reason(&self) -> String {
        match self {
            RecvError::Identity => "receiver identity check failed".into(),
            RecvError::Timeout => "the Mac did not answer".into(),
            RecvError::Protocol => "the Mac receiver answered badly".into(),
            RecvError::Refused(code) => match code.as_str() {
                "locked" => "your Mac is locked".into(),
                "no_user" => "nobody is logged in on your Mac".into(),
                "unknown_target" => "the Mac does not know that target".into(),
                "bad_request" => "the Mac receiver did not accept the request".into(),
                "helper_failed" => "the Mac helper failed".into(),
                "keychain_error" => "the Mac keychain refused the write".into(),
                "verify_failed" => "the Mac could not verify what it wrote".into(),
                "config_error" => "the Mac receiver is misconfigured".into(),
                _ => "the Mac receiver refused".into(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub receiver: String,
    pub console: Console,
}

#[async_trait::async_trait]
pub trait Receiver: Send + Sync {
    async fn hello(&self, ip: &str) -> Result<Hello, RecvError>;
    /// `Ok(verified)`.
    async fn deliver(&self, ip: &str, target: &str, value: &SecretValue) -> Result<bool, RecvError>;
    /// Whether the keychain item exists.
    async fn check(&self, ip: &str, target: &str) -> Result<bool, RecvError>;
}

/// The deliver line, `{"v":1,"op":"deliver","target":…,"value_b64":…}\n`, in a buffer that is wiped on drop.
pub fn deliver_line(target: &str, value: &SecretValue) -> Zeroizing<Vec<u8>> {
    let _ = (target, value);
    Zeroizing::new(Vec::new())
}

/// The ssh argv of the contract, for the Mac at `ip`. No remote command.
pub fn ssh_args(cfg: &Ssh, ip: &str) -> Vec<OsString> {
    let _ = (cfg, ip);
    Vec::new()
}

pub struct SshReceiver {
    pub cfg: Ssh,
}

#[async_trait::async_trait]
impl Receiver for SshReceiver {
    async fn hello(&self, ip: &str) -> Result<Hello, RecvError> {
        let _ = ip;
        Err(RecvError::Protocol)
    }
    async fn deliver(&self, ip: &str, target: &str, value: &SecretValue) -> Result<bool, RecvError> {
        let _ = (ip, target, value);
        Err(RecvError::Protocol)
    }
    async fn check(&self, ip: &str, target: &str) -> Result<bool, RecvError> {
        let _ = (ip, target);
        Err(RecvError::Protocol)
    }
}

#[cfg(test)]
pub(crate) mod fake_ssh {
    //! A shell script standing in for `ssh`: records argv, environment and the request line in its own folder
    //! and answers as the Mac receiver would, from files in that folder. Only for tests.
    use std::path::{Path, PathBuf};

    pub fn scratch() -> tempfile::TempDir {
        let base = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("scratch/tmp")))
            .expect("TMPDIR or HOME");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::Builder::new().prefix("sd-deliver-").tempdir_in(base).unwrap()
    }

    pub fn install(dir: &Path) -> PathBuf {
        let d = dir.display();
        let script = format!(
            r#"#!/bin/sh
D='{d}'
printf '%s\n' "$@" > "$D/argv"
env > "$D/env"
if [ -f "$D/exit" ]; then exit "$(cat "$D/exit")"; fi
IFS= read -r line
printf '%s\n' "$line" >> "$D/stdin"
case "$line" in
  *'"op":"hello"'*)
    nonce=$(printf '%s' "$line" | sed 's/.*"nonce":"\([0-9a-f]*\)".*/\1/')
    printf '{{"v":1,"op":"hello","ok":true,"nonce":"%s","receiver":"mac-test","console":"%s"}}\n' "$nonce" "$(cat "$D/console" 2>/dev/null || echo unlocked)"
    ;;
  *'"op":"deliver"'*)
    if [ -f "$D/deliver_reason" ]; then
      printf '{{"v":1,"op":"deliver","ok":false,"target":"t","reason":"%s"}}\n' "$(cat "$D/deliver_reason")"
    else
      printf '{{"v":1,"op":"deliver","ok":true,"target":"t","verified":true}}\n'
    fi
    ;;
  *'"op":"check"'*)
    printf '{{"v":1,"op":"check","ok":true,"target":"t","present":%s}}\n' "$(cat "$D/present" 2>/dev/null || echo true)"
    ;;
  *) echo 'garbage' ;;
esac
"#
        );
        let path = dir.join("ssh");
        std::fs::write(&path, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

#[cfg(test)]
mod tests {
    use super::fake_ssh::*;
    use super::*;
    use std::path::Path;

    const CANARY: &str = "canary-psk-Zq7v3Lk9wRt2-not-real";

    fn cfg(ssh: &Path) -> Ssh {
        Ssh {
            binary: ssh.to_path_buf(),
            user: "giuseppe".into(),
            deliver_key: "/keys/deliver".into(),
            known_hosts: "/keys/known".into(),
            connect_timeout_secs: 8,
        }
    }

    fn read(dir: &Path, f: &str) -> String {
        std::fs::read_to_string(dir.join(f)).unwrap_or_default()
    }

    #[test]
    fn the_ssh_argv_is_the_contract_and_has_no_remote_command() {
        let args: Vec<String> = ssh_args(&cfg(Path::new("/usr/bin/ssh")), "100.64.0.7").iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(
            args,
            [
                "-T", "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes", "-i", "/keys/deliver", "-o", "StrictHostKeyChecking=yes", "-o",
                "UserKnownHostsFile=/keys/known", "-o", "ConnectTimeout=8", "giuseppe@100.64.0.7"
            ]
        );
    }

    #[test]
    fn the_deliver_line_is_one_json_line_with_the_base64() {
        use base64::Engine;
        let line = deliver_line("canary-vpn", &SecretValue::new(CANARY.into()));
        assert_eq!(line.last(), Some(&b'\n'));
        assert_eq!(line.iter().filter(|b| **b == b'\n').count(), 1);
        let v: serde_json::Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["op"], "deliver");
        assert_eq!(v["target"], "canary-vpn");
        let got = base64::engine::general_purpose::STANDARD.decode(v["value_b64"].as_str().unwrap()).unwrap();
        assert_eq!(got, CANARY.as_bytes());
    }

    #[tokio::test]
    async fn hello_deliver_and_check_through_a_fake_ssh() {
        let dir = scratch();
        let rx = SshReceiver { cfg: cfg(&install(dir.path())) };
        let h = rx.hello("100.64.0.7").await.unwrap();
        assert_eq!(h, Hello { receiver: "mac-test".into(), console: Console::Unlocked });
        std::fs::write(dir.path().join("console"), "locked").unwrap();
        assert_eq!(rx.hello("100.64.0.7").await.unwrap().console, Console::Locked);
        std::fs::write(dir.path().join("console"), "no_user").unwrap();
        assert_eq!(rx.hello("100.64.0.7").await.unwrap().console, Console::NoUser);

        assert_eq!(rx.deliver("100.64.0.7", "canary-vpn", &SecretValue::new(CANARY.into())).await, Ok(true));
        assert_eq!(rx.check("100.64.0.7", "canary-vpn").await, Ok(true));
        std::fs::write(dir.path().join("present"), "false").unwrap();
        assert_eq!(rx.check("100.64.0.7", "canary-vpn").await, Ok(false));

        // The value went on stdin and nowhere else: not argv, not the environment.
        let stdin = read(dir.path(), "stdin");
        assert!(!stdin.contains(CANARY) && stdin.contains("value_b64"));
        for f in ["argv", "env"] {
            let text = read(dir.path(), f);
            assert!(!text.contains(CANARY), "{f}");
            assert!(!text.contains("Y2FuYXJ5"), "{f} holds base64 of the value");
        }
        assert!(read(dir.path(), "env").lines().count() <= 3, "the child's environment is empty: {}", read(dir.path(), "env"));
    }

    #[tokio::test]
    async fn the_receivers_refusal_codes_become_plain_reasons() {
        let dir = scratch();
        let rx = SshReceiver { cfg: cfg(&install(dir.path())) };
        for (code, text) in [("locked", "your Mac is locked"), ("no_user", "nobody is logged in on your Mac"), ("verify_failed", "the Mac could not verify what it wrote")] {
            std::fs::write(dir.path().join("deliver_reason"), code).unwrap();
            let err = rx.deliver("100.64.0.7", "t", &SecretValue::new(CANARY.into())).await.unwrap_err();
            assert_eq!(err, RecvError::Refused(code.into()));
            assert_eq!(err.reason(), text);
        }
    }

    #[tokio::test]
    async fn ssh_exit_255_is_an_identity_failure() {
        let dir = scratch();
        let rx = SshReceiver { cfg: cfg(&install(dir.path())) };
        std::fs::write(dir.path().join("exit"), "255").unwrap();
        assert_eq!(rx.hello("100.64.0.7").await, Err(RecvError::Identity));
        assert_eq!(RecvError::Identity.reason(), "receiver identity check failed");
        std::fs::write(dir.path().join("exit"), "1").unwrap();
        assert_eq!(rx.hello("100.64.0.7").await, Err(RecvError::Protocol));
    }

    #[tokio::test]
    async fn a_garbled_or_missing_reply_is_a_protocol_error() {
        let dir = scratch();
        let rx = SshReceiver { cfg: Ssh { binary: dir.path().join("nonexistent-ssh"), ..cfg(Path::new("x")) } };
        assert_eq!(rx.hello("100.64.0.7").await, Err(RecvError::Protocol));
    }
}
