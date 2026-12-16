//! Differential test: `Policy::check`, `SecretRef::in_folder` and
//! `policy::hard_denied` against a plain-Rust copy of the Verus kernel
//! `verification/verus/secrets_policy.rs`. References are random
//! (`secret://<project>/<env>/<path>#<KEY>` built from pieces that hit the
//! hard list, the deny terms, look-alike folders and mixed case), checked
//! against random scopes (with and without the leading or trailing '/'), extra
//! configured folders and owner/JEV grants (active, expired, unattributed), and
//! allow lists. The deny-term match is the kernel's input `deny_hit`, computed
//! here with the real `policy::tokens`.
//!
//! `witness_s1_pin_with_digit_passes` keeps the known gap S1 visible: it
//! fails once `tokens` splits digits from letters (then flip it).

use lucina_secrets::policy::{
    hard_denied, tokens, GrantSource, Policy, Scope, ScopeGrant, DEFAULT_DENY, HARD_DENY,
};
use lucina_secrets::{SecretError, SecretRef};

/// Plain-Rust copy of the Verus kernel (exec part).
mod kernel {
    use lucina_secrets::SecretRef;

    pub const SLASH: u8 = 47;
    pub const BAR: u8 = 124;
    pub const UNDERSCORE: u8 = 95;

    fn trim_end_exec(f: &[u8]) -> usize {
        let mut n = f.len();
        while n > 0 && f[n - 1] == SLASH {
            n -= 1;
        }
        n
    }

    pub fn in_folder_exec(p: &[u8], folder: &[u8]) -> bool {
        let n = trim_end_exec(folder);
        if n == 0 {
            return true;
        }
        let mut eq = p.len() == n;
        let mut pre = p.len() > n && p[n] == SLASH;
        let mut i = 0;
        while i < n {
            if i < p.len() && p[i] == folder[i] {
            } else {
                eq = false;
                pre = false;
            }
            i += 1;
        }
        eq || pre
    }

    fn lower_exec(c: u8) -> u8 {
        if (65..=90).contains(&c) {
            c + 32
        } else {
            c
        }
    }

    fn contains_exec(h: &[u8], t: &[u8]) -> bool {
        if t.len() > h.len() {
            return false;
        }
        let mut i = 0;
        while i <= h.len() - t.len() {
            let mut same = true;
            for k in 0..t.len() {
                if h[i + k] != t[k] {
                    same = false;
                }
            }
            if same {
                return true;
            }
            i += 1;
        }
        false
    }

    fn hay_exec(key: &[u8], path: &[u8]) -> Vec<u8> {
        let mut h: Vec<u8> = key.iter().map(|&c| lower_exec(c)).collect();
        h.push(BAR);
        h.extend(path.iter().map(|&c| lower_exec(c)));
        h
    }

    fn squash_exec(s: &[u8]) -> Vec<u8> {
        s.iter()
            .copied()
            .filter(|&c| {
                (48..=57).contains(&c) || (65..=90).contains(&c) || (97..=122).contains(&c)
            })
            .collect()
    }

    fn no_underscore_exec(s: &[u8]) -> Vec<u8> {
        s.iter().copied().filter(|&c| c != UNDERSCORE).collect()
    }

    pub fn hard_denied_exec(key: &[u8], path: &[u8], terms: &[Vec<u8>]) -> bool {
        let h = hay_exec(key, path);
        let sq = squash_exec(&h);
        for t in terms {
            let tu = no_underscore_exec(t);
            if contains_exec(&h, t) || contains_exec(&sq, &tu) {
                return true;
            }
        }
        false
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Decision {
        Ok,
        OutOfScope,
        HardDenied,
        Denied,
    }

    pub fn decide(scope_ok: bool, hard_hit: bool, allowed: bool, deny_hit: bool) -> Decision {
        if !scope_ok {
            return Decision::OutOfScope;
        }
        if hard_hit {
            return Decision::HardDenied;
        }
        if allowed {
            return Decision::Ok;
        }
        if deny_hit {
            return Decision::Denied;
        }
        Decision::Ok
    }

    /// One folder Lucina may read: a configured one or a granted one.
    #[derive(Debug, Clone)]
    pub struct ScopeK {
        pub project: String,
        pub environment: String,
        pub path: String,
    }

    pub fn scope_of(project: &str, environment: &str, path: &str) -> ScopeK {
        ScopeK {
            project: project.into(),
            environment: environment.into(),
            path: path.into(),
        }
    }

    /// A folder granted outside the config, with what makes it count.
    #[derive(Debug, Clone)]
    pub struct GrantK {
        pub scope: ScopeK,
        pub approval_id: String,
        pub expires_at_unix: Option<u64>,
    }

    /// `Scope::matches`: the ref's project, environment and folder.
    pub fn scope_matches_exec(r: &SecretRef, s: &ScopeK) -> bool {
        r.project == s.project
            && r.environment == s.environment
            && in_folder_exec(r.path.as_bytes(), s.path.as_bytes())
    }

    /// Fail closed: no approval id of its own, or the moment it is due, a
    /// grant opens nothing.
    pub fn grant_active_exec(approval_id: &str, expires_at_unix: Option<u64>, now: u64) -> bool {
        !approval_id.trim().is_empty() && expires_at_unix.is_none_or(|expires| now < expires)
    }

    /// `Policy::in_scope_at`: a configured folder, or one an active grant opened.
    pub fn any_scope_ok_exec(
        r: &SecretRef,
        scopes: &[ScopeK],
        grants: &[GrantK],
        now: u64,
    ) -> bool {
        if scopes.iter().any(|s| scope_matches_exec(r, s)) {
            return true;
        }
        grants.iter().any(|g| {
            let open = grant_active_exec(&g.approval_id, g.expires_at_unix, now);
            open && scope_matches_exec(r, &g.scope)
        })
    }
}

use kernel::Decision;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len())]
    }
}

const KEY_PIECES: &[&str] = &[
    "SUDO", "sudo", "Su", "do", "S", "U", "D", "O", "ROOT", "Ro", "ot", "Login", "LOGON", "PASS",
    "pass", "Word", "WORD", "PIN", "pin", "Pin", "2", "1", "_", "-", ".", "API", "KEY", "Token",
    "GMAIL", "SMTP", "x", "shadow", "Unix", "SSH", "passwd", "Pinecone", "code", "Phrase", "ADMIN",
    "NEZ", "giuseppe", "os", "user", "account", "system", "kodeord", "Parola", "TODOIST",
];
const SEGMENTS: &[&str] = &[
    "lucina",
    "lucina-evil",
    "lucinax",
    "luci",
    "Lucina",
    "github",
    "root",
    "sudo",
    "a.b",
    "x",
    "pass-word",
    "login_x",
];
const FOLDERS: &[&str] = &[
    "/lucina",
    "/lucina/",
    "/lucina//",
    "lucina",
    "/",
    "",
    "/lucina/github",
    "/luci",
    "/root",
];

fn deny_hit(deny: &[String], key: &str) -> bool {
    let toks = tokens(key);
    let lower = key.to_lowercase();
    deny.iter()
        .any(|t| toks.iter().any(|k| k == t) || (t.len() >= 6 && lower.contains(t.as_str())))
}

fn classify(res: &Result<(), SecretError>) -> Decision {
    match res {
        Ok(()) => Decision::Ok,
        Err(SecretError::OutOfScope(_)) => Decision::OutOfScope,
        Err(SecretError::Denied(_, why)) if why.contains("login, sudo or root") => {
            Decision::HardDenied
        }
        Err(SecretError::Denied(..)) => Decision::Denied,
        Err(e) => panic!("unexpected error {e:?}"),
    }
}

fn hard_terms() -> Vec<Vec<u8>> {
    HARD_DENY.iter().map(|t| t.as_bytes().to_vec()).collect()
}

#[test]
fn random_refs_agree_with_the_kernel() {
    let terms = hard_terms();
    let mut rng = Rng(0x05ec_2e75);
    let mut counts = [0usize; 4];
    let mut parsed = 0;
    for _ in 0..60_000 {
        let mut key = String::new();
        for _ in 0..1 + rng.below(5) {
            key.push_str(rng.pick(KEY_PIECES));
        }
        let mut path = String::new();
        for i in 0..rng.below(4) {
            if i > 0 {
                path.push('/');
            }
            // Mostly under the configured folder, so every outcome is common.
            if i == 0 && rng.below(4) != 0 {
                path.push_str("lucina");
            } else {
                path.push_str(rng.pick(SEGMENTS));
            }
        }
        let project = rng.pick(&["lucina", "lucina", "lucina", "pokoin"]);
        let env = rng.pick(&["prod", "prod", "prod", "dev"]);
        let Ok(r) = SecretRef::parse(&format!("secret://{project}/{env}/{path}#{key}")) else {
            continue;
        };
        parsed += 1;
        let folder = if rng.below(2) == 0 {
            "/lucina"
        } else {
            rng.pick(FOLDERS)
        };
        let mut policy = Policy::new(Scope {
            project: "lucina".into(),
            environment: "prod".into(),
            path: folder.into(),
        });
        if rng.below(4) == 0 {
            policy.allow_names.push(r.key.clone());
        }
        if rng.below(4) == 0 {
            policy.allow_names.push("SUDO_PASSWORD".into());
        }
        if rng.below(3) == 0 {
            policy.deny.push("gmail".into());
        }

        // The pieces against the real functions.
        let in_f = kernel::in_folder_exec(r.path.as_bytes(), folder.as_bytes());
        assert_eq!(in_f, r.in_folder(folder), "in_folder {} {folder:?}", r.path);
        let hard = kernel::hard_denied_exec(r.key.as_bytes(), r.path.as_bytes(), &terms);
        assert_eq!(hard, hard_denied(&r.key, &r.path).is_some(), "hard {r}");

        // The decision.
        let scope_ok = r.project == "lucina" && r.environment == "prod" && in_f;
        let allowed = policy.allow_names.iter().any(|a| a == &r.key);
        let want = kernel::decide(scope_ok, hard, allowed, deny_hit(&policy.deny, &r.key));
        let got = classify(&policy.check(&r));
        assert_eq!(
            got, want,
            "{r} in {folder:?}, allow {:?}",
            policy.allow_names
        );
        counts[got as usize] += 1;
    }
    assert!(parsed > 50_000, "parsed {parsed}");
    // Not vacuous: every outcome many times.
    assert!(counts.iter().all(|&n| n > 1_000), "{counts:?}");
}

#[test]
fn folder_scope_edges() {
    for (path, folder, want) in [
        ("/lucina", "/lucina", true),
        ("/lucina/github", "/lucina", true),
        ("/lucina-evil", "/lucina", false),
        ("/lucinax", "/lucina", false),
        ("/luci", "/lucina", false),
        ("/", "/lucina", false),
        ("/lucina", "lucina", false),
        ("/lucina/github", "/lucina/", true),
        ("/anything", "/", true),
        ("/anything", "", true),
    ] {
        assert_eq!(
            kernel::in_folder_exec(path.as_bytes(), folder.as_bytes()),
            want
        );
        let r = SecretRef::parse(&format!("secret://lucina/prod{path}#K")).unwrap();
        assert_eq!(r.in_folder(folder), want, "{path} in {folder}");
    }
}

#[test]
fn hard_terms_beat_case_separators_and_allow_names() {
    let terms = hard_terms();
    let mut policy = Policy::new(Scope {
        project: "lucina".into(),
        environment: "prod".into(),
        path: "/lucina".into(),
    });
    for key in [
        "S-u-D_o",
        "Login.Password",
        "ssh.pass",
        "R_O_O_T",
        "x.unix.y",
        "OS-Password",
    ] {
        policy.allow_names.push(key.into());
        let r = SecretRef::parse(&format!("secret://lucina/prod/lucina#{key}")).unwrap();
        assert!(
            kernel::hard_denied_exec(key.as_bytes(), r.path.as_bytes(), &terms),
            "{key}"
        );
        assert_eq!(classify(&policy.check(&r)), Decision::HardDenied, "{key}");
    }
}

/// Known gap S1: a deny term glued to a digit is not a token of its own, so
/// these names pass although "pin" is a deny term. Flip to `Denied` when the
/// tokenizer splits digits from letters.
#[test]
fn witness_s1_pin_with_digit_passes() {
    let policy = Policy::new(Scope {
        project: "lucina".into(),
        environment: "prod".into(),
        path: "/lucina".into(),
    });
    assert!(DEFAULT_DENY.contains(&"pin"));
    for key in ["BANK_PIN2", "PIN1", "SIM_PIN0", "card-pin4"] {
        let r = SecretRef::parse(&format!("secret://lucina/prod/lucina#{key}")).unwrap();
        assert_eq!(classify(&policy.check(&r)), Decision::Ok, "{key}");
    }
    // The same names with a separator before the digit are refused.
    for key in ["BANK_PIN_2", "PIN-1"] {
        let r = SecretRef::parse(&format!("secret://lucina/prod/lucina#{key}")).unwrap();
        assert_eq!(classify(&policy.check(&r)), Decision::Denied, "{key}");
    }
}

/// The folders a policy may configure (`[scope]` and `[[scopes]]`) or open with
/// a grant, each with the spellings a config or a request may use for it.
const SCOPE_SPECS: &[(&str, &str, &[&str])] = &[
    (
        "lucina",
        "prod",
        &["/lucina", "/lucina/", "lucina", "/lucina/github", "/"],
    ),
    ("pokoin", "prod", &["/app", "/app/", "/"]),
    ("cardrails", "dev", &["/card", "/card/"]),
    ("vesta", "prod", &["/ops", "/"]),
];
const PROJECTS: &[&str] = &["lucina", "pokoin", "cardrails", "vesta", "nada"];
const ENVS: &[&str] = &["prod", "dev", "staging", "qa"];

fn to_scope(s: &kernel::ScopeK) -> Scope {
    Scope {
        project: s.project.clone(),
        environment: s.environment.clone(),
        path: s.path.clone(),
    }
}

fn rand_scope(rng: &mut Rng) -> kernel::ScopeK {
    let (project, environment, folders) = SCOPE_SPECS[rng.below(SCOPE_SPECS.len())];
    kernel::ScopeK {
        project: project.into(),
        environment: environment.into(),
        path: rng.pick(folders).to_owned(),
    }
}

/// A policy of one primary folder, more folders beside it and owner/JEV grants
/// (active, expired, due, unattributed) decides exactly what
/// `any_scope_ok_exec` -> `decide` says, on 60 000 random cases.
#[test]
fn random_multiscope_and_grants_agree_with_the_kernel() {
    let terms = hard_terms();
    let now = 1_700_000_000u64;
    let mut rng = Rng(0x05ec_2e76);
    let mut counts = [0usize; 4];
    let mut parsed = 0;
    for _ in 0..60_000 {
        let mut scopes = vec![rand_scope(&mut rng)];
        for _ in 0..rng.below(4) {
            scopes.push(rand_scope(&mut rng));
        }
        let mut grants = Vec::new();
        for i in 0..rng.below(4) {
            let approval_id = match rng.below(6) {
                0 => String::new(),
                1 => "   ".to_owned(),
                _ => format!("ap-{i}"),
            };
            let expires_at_unix = match rng.below(4) {
                0 => None,
                1 => Some(now + 1 + rng.below(1000) as u64),
                2 => Some(now),
                _ => Some(now - 1 - rng.below(1000) as u64),
            };
            grants.push(kernel::GrantK {
                scope: rand_scope(&mut rng),
                approval_id,
                expires_at_unix,
            });
        }
        // A ref, mostly under one of those folders, so every outcome is common.
        let base = scopes[rng.below(scopes.len())].clone();
        let (project, env) = if rng.below(3) != 0 {
            (base.project.clone(), base.environment.clone())
        } else {
            (rng.pick(PROJECTS).to_owned(), rng.pick(ENVS).to_owned())
        };
        let mut key = String::new();
        for _ in 0..1 + rng.below(5) {
            key.push_str(rng.pick(KEY_PIECES));
        }
        let mut path = String::new();
        if rng.below(4) != 0 {
            path.push_str(base.path.trim_end_matches('/'));
        }
        for _ in 0..rng.below(3) {
            path.push('/');
            path.push_str(rng.pick(SEGMENTS));
        }
        let Ok(r) = SecretRef::parse(&format!("secret://{project}/{env}/{path}#{key}")) else {
            continue;
        };
        parsed += 1;

        let mut policy = Policy::with_scopes(
            to_scope(&scopes[0]),
            scopes.iter().skip(1).map(to_scope).collect(),
        );
        for (i, g) in grants.iter().enumerate() {
            let source = if i % 2 == 0 {
                GrantSource::Owner
            } else {
                GrantSource::Jev
            };
            policy.add_grant(ScopeGrant::new(
                to_scope(&g.scope),
                source,
                g.approval_id.clone(),
                g.expires_at_unix,
            ));
        }
        if rng.below(4) == 0 {
            policy.allow_names.push(r.key.clone());
        }
        if rng.below(3) == 0 {
            policy.deny.push("gmail".into());
        }

        let scope_ok = kernel::any_scope_ok_exec(&r, &scopes, &grants, now);
        assert_eq!(scope_ok, policy.in_scope_at(&r, now), "{r} {scopes:?}");
        let hard = kernel::hard_denied_exec(r.key.as_bytes(), r.path.as_bytes(), &terms);
        assert_eq!(hard, hard_denied(&r.key, &r.path).is_some(), "hard {r}");
        let allowed = policy.allow_names.iter().any(|a| a == &r.key);
        let want = kernel::decide(scope_ok, hard, allowed, deny_hit(&policy.deny, &r.key));
        let got = classify(&policy.check_at(&r, now));
        assert_eq!(got, want, "{r} scopes {scopes:?} grants {grants:?}");
        counts[got as usize] += 1;
    }
    assert!(parsed > 45_000, "parsed {parsed}");
    // Not vacuous: every outcome, many times.
    assert!(counts.iter().all(|&n| n > 1_000), "{counts:?}");
}

/// A hard term is refused in every folder, however it was opened and whatever
/// `allow_names` says: the extra scopes and the owner/JEV grants change
/// nothing about it.
#[test]
fn hard_terms_beat_extra_scopes_and_owner_jev_grants() {
    let terms = hard_terms();
    let now = 1_700_000_000u64;
    let scopes = vec![
        kernel::scope_of("lucina", "prod", "/lucina"),
        kernel::scope_of("pokoin", "prod", "/app"),
        kernel::scope_of("vesta", "prod", "/"),
    ];
    let grants = vec![
        kernel::GrantK {
            scope: kernel::scope_of("cardrails", "prod", "/car"),
            approval_id: "owner-7".into(),
            expires_at_unix: None,
        },
        kernel::GrantK {
            scope: kernel::scope_of("cardrails", "dev", "/ops"),
            approval_id: "jev-7".into(),
            expires_at_unix: Some(now + 600),
        },
    ];
    let mut policy = Policy::with_scopes(
        to_scope(&scopes[0]),
        scopes.iter().skip(1).map(to_scope).collect(),
    );
    for (i, g) in grants.iter().enumerate() {
        let source = if i == 0 {
            GrantSource::Owner
        } else {
            GrantSource::Jev
        };
        policy.add_grant(ScopeGrant::new(
            to_scope(&g.scope),
            source,
            g.approval_id.clone(),
            g.expires_at_unix,
        ));
    }
    policy.allow_names = vec![
        "SUDO_PASSWORD".into(),
        "ROOT_TOKEN".into(),
        "NEZ_LOGIN".into(),
    ];
    for raw in [
        "secret://lucina/prod/lucina#SUDO_PASSWORD",
        "secret://pokoin/prod/app#SUDO_PASSWORD",
        "secret://cardrails/prod/car#ROOT_TOKEN",
        "secret://cardrails/dev/ops#NEZ_LOGIN",
        "secret://vesta/prod/ops#NEZ_LOGIN",
        "secret://lucina/prod/lucina/sudo#DEPLOY_KEY",
        "secret://cardrails/prod/car/login#DEPLOY_KEY",
    ] {
        let r = SecretRef::parse(raw).unwrap();
        // The kernel agrees the folder is open and the name is on the hard list.
        assert!(
            kernel::hard_denied_exec(r.key.as_bytes(), r.path.as_bytes(), &terms),
            "{raw}"
        );
        assert!(
            kernel::any_scope_ok_exec(&r, &scopes, &grants, now),
            "{raw}"
        );
        assert_eq!(
            classify(&policy.check_at(&r, now)),
            Decision::HardDenied,
            "{raw}"
        );
    }
}

/// An unattributed, due or expired grant opens nothing, and a revoked one stops
/// opening its folder: the same answer as the kernel's, fail closed.
#[test]
fn expired_revoked_and_unattributed_grants_fail_closed() {
    let now = 1_700_000_000u64;
    let r = SecretRef::parse("secret://pokoin/prod/app#POKO_TOKEN").unwrap();
    let granted = kernel::scope_of("pokoin", "prod", "/app");
    for (id, source, expires, opens) in [
        ("", GrantSource::Owner, Some(now + 600), false),
        ("   ", GrantSource::Owner, Some(now + 600), false),
        ("owner-due", GrantSource::Owner, Some(now), false),
        ("owner-past", GrantSource::Owner, Some(now - 1), false),
        ("", GrantSource::Jev, None, false),
        ("jev-open", GrantSource::Jev, None, true),
        ("jev-future", GrantSource::Jev, Some(now + 600), true),
    ] {
        let mut policy = Policy::new(Scope {
            project: "lucina".into(),
            environment: "prod".into(),
            path: "/lucina".into(),
        });
        policy.add_grant(ScopeGrant::new(to_scope(&granted), source, id, expires));
        let grants = [kernel::GrantK {
            scope: granted.clone(),
            approval_id: id.into(),
            expires_at_unix: expires,
        }];
        assert_eq!(
            kernel::grant_active_exec(id, expires, now),
            opens,
            "{id:?} {expires:?}"
        );
        assert_eq!(
            kernel::any_scope_ok_exec(&r, &[], &grants, now),
            policy.in_scope_at(&r, now),
            "{id:?} {expires:?}"
        );
        assert_eq!(
            classify(&policy.check_at(&r, now)),
            if opens {
                Decision::Ok
            } else {
                Decision::OutOfScope
            },
            "{id:?} {expires:?}"
        );
        // Revoking the approval closes the folder, whether it had opened one.
        policy.revoke_grant(id);
        assert!(!policy.in_scope_at(&r, now), "{id:?} outlived its approval");
        assert_eq!(
            classify(&policy.check_at(&r, now)),
            Decision::OutOfScope,
            "{id:?} {expires:?}"
        );
    }
}
