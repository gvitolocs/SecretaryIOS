//! Which builds may go on a leased device (the owner's iPhone first), without I/O.
//! agentd keeps the leases (`pipeline`: one holder per device, the session id) and
//! does the installs (`lucina-agentd` `devices`); these are the install rules.
//!
//! - A **main install** puts `origin/main`'s tip on the device. It must contain the live
//!   build (deploy-guard's ledger). Someone else's live lease refuses it; without a
//!   lease the installer takes one for the install.
//! - A **test install** (a branch build) or a **test run** (`xcodebuild test`, which
//!   replaces the app with its test host) needs the caller's own lease, and an approval
//!   the owner decided himself (Lucina's decide API), at most a day old, that names the
//!   commit (sha8), the session or the workspace. A test run of `main`'s tip needs no
//!   approval; the Mac side then checks that the checkout is clean.
//! - A **grant** is what the Mac executor shows back to agentd before it builds and
//!   again before it installs: issued for one commit and kind, used once, short-lived,
//!   and only while its holder still holds the device.
//! - All of this is the app a request takes when it names none, `SecretaryIOS`. An app the
//!   owner lists beside it on the device (`CardRailsIOS`) is possible as a **test build or a
//!   test run only**, and every one of them needs the owner's own go naming that app and its
//!   commit: no main install, no approval-free test run, nothing the device does not list. An
//!   approval for one app is never an approval for the other.
//!
//! Why: on 2026-11-01 sessions installed branch builds over each other with raw
//! `devicectl`; one install dropped the photo-upload extension and two never reached
//! the deploy ledger.

use serde::{Deserialize, Serialize};

/// The lease a main install takes when the caller holds none.
pub const AUTO_LEASE_MIN: i64 = 45;
pub const GRANT_TTL_MS: u64 = 60 * 60_000;
pub const APPROVAL_MAX_AGE_MS: u64 = 24 * 3_600_000;
/// The app a request that names none installs, and the only one a main install puts on a device.
pub const DEFAULT_APP: &str = "SecretaryIOS";

/// A live lease, as far as these rules need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder<'a> {
    pub holder: &'a str,
    pub purpose: &'a str,
    pub expires_at: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstallKind {
    Main,
    Test,
    TestRun,
}

impl InstallKind {
    pub fn as_str(self) -> &'static str {
        match self {
            InstallKind::Main => "main",
            InstallKind::Test => "test",
            InstallKind::TestRun => "test-run",
        }
    }

    /// For messages: "main install", "test build", "test run".
    pub fn noun(self) -> &'static str {
        match self {
            InstallKind::Main => "main install",
            InstallKind::Test => "test build",
            InstallKind::TestRun => "test run",
        }
    }
}

/// A decision from Lucina's decide API (`lucina-rs decide status <id>`), the fields
/// that matter here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    pub id: String,
    pub status: String,
    pub decision: String,
    pub decided_by: String,
    pub decided_at_ms: u64,
    pub question: String,
}

/// Why an approval does not cover this commit for this caller, if it doesn't. The
/// question must name the commit (sha8), the session or the workspace.
pub fn approval_problem(a: &Approval, commit: &str, names: &[&str], now_ms: u64) -> Option<String> {
    if a.status != "decided" {
        return Some(format!("decision {} is {}, not decided", a.id, a.status));
    }
    if a.decision != "go" {
        return Some(format!("decision {} is '{}', not go", a.id, a.decision));
    }
    if a.decided_by != "owner" {
        return Some(format!(
            "decision {} was decided by {}; a test build needs the owner's own answer (ask with --impact high)",
            a.id, a.decided_by
        ));
    }
    let age = now_ms.saturating_sub(a.decided_at_ms);
    if age > APPROVAL_MAX_AGE_MS {
        return Some(format!(
            "decision {} is {} h old (max 24 h)",
            a.id,
            age / 3_600_000
        ));
    }
    let sha8 = &commit[..commit.len().min(8)];
    let named = sha8.len() == 8 && a.question.contains(sha8)
        || names.iter().any(|n| n.len() >= 8 && a.question.contains(n));
    if !named {
        return Some(format!(
            "decision {} does not name commit {sha8} or {} in its question",
            a.id,
            names.join(" or ")
        ));
    }
    None
}

/// Whether `question` names `app` as a whole word: the characters around it, if any, are neither
/// alphanumeric nor `_`. Case-sensitive, like every app name here.
fn question_names(question: &str, app: &str) -> bool {
    let glued = |edge: Option<char>| edge.is_some_and(|c| c.is_alphanumeric() || c == '_');
    question.match_indices(app).any(|(at, _)| {
        !glued(question[..at].chars().next_back())
            && !glued(question[at + app.len()..].chars().next())
    })
}

/// Whether the approval speaks for `app`: its question names the app and the commit's sha8.
/// A session or a workspace name says nothing about an app the owner listed besides the
/// default one, and a commit shorter than 8 characters never matches.
pub fn approval_names_app(a: &Approval, app: &str, commit: &str) -> bool {
    let sha8 = &commit[..commit.len().min(8)];
    sha8.len() == 8 && a.question.contains(sha8) && question_names(&a.question, app)
}

/// What agentd found before an install or a test run.
#[derive(Debug, Clone)]
pub struct InstallFacts<'a> {
    pub kind: InstallKind,
    /// The caller (a session id).
    pub holder: &'a str,
    pub workspace_id: Option<&'a str>,
    pub commit: &'a str,
    /// `origin/main`'s tip, fetched fresh.
    pub tip: &'a str,
    /// The commit contains the live build (the newest deploy tag and the ledger entry).
    pub contains_live: bool,
    /// The device's live lease, if any.
    pub lease: Option<Holder<'a>>,
    pub approval: Option<&'a Approval>,
    pub now_ms: u64,
    /// The app the request is for ([`DEFAULT_APP`] or one the device lists besides it).
    pub app: &'a str,
    /// Every app the device accepts, the default included.
    pub listed_apps: &'a [&'a str],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallDecision {
    /// Go ahead; `take_lease`: nobody holds the device, take it for this install.
    Proceed {
        take_lease: bool,
    },
    Refuse(Vec<String>),
}

/// Another listed app `a` names as a whole word while leaving `app` out of its question: the
/// owner's go is for that build, not for this one, even when both name the same session or
/// workspace. A name glued inside a longer word (`SecretaryIOSLite`) is nobody's go.
pub fn other_app_named<'a>(a: &Approval, app: &str, listed: &[&'a str]) -> Option<&'a str> {
    if question_names(&a.question, app) {
        return None;
    }
    listed
        .iter()
        .find(|x| **x != app && question_names(&a.question, **x))
        .copied()
}

pub fn decide_install(f: &InstallFacts) -> InstallDecision {
    if !f.listed_apps.contains(&f.app) {
        return InstallDecision::Refuse(vec![format!(
            "{} is not an app this device takes ({}): the owner lists them in its config",
            f.app,
            f.listed_apps.join(", ")
        )]);
    }
    let mut why = Vec::new();
    let mine = f.lease.as_ref().is_some_and(|l| l.holder == f.holder);
    if let Some(l) = f.lease.as_ref().filter(|_| !mine) {
        why.push(format!(
            "the device is leased to {} until {} ({})",
            l.holder, l.expires_at, l.purpose
        ));
    }
    let sha8 = &f.commit[..f.commit.len().min(8)];
    let other = f.app != DEFAULT_APP;
    match f.kind {
        InstallKind::Main => {
            if other {
                why.push(format!(
                    "a main install is {DEFAULT_APP}: {} goes on the device as a test build or a test run only",
                    f.app
                ));
            } else if f.commit != f.tip {
                why.push(format!(
                    "{sha8} is not origin/main's tip ({}): merge it first, or install a test build with the owner's approval",
                    &f.tip[..f.tip.len().min(8)]
                ));
            } else if !f.contains_live {
                why.push(format!("{sha8} does not contain the live build"));
            }
        }
        InstallKind::Test | InstallKind::TestRun => {
            if !mine {
                why.push(format!(
                    "a {} needs your own lease: lagent device lease <device> --purpose \"…\"",
                    f.kind.noun()
                ));
            }
            // A test run of main's tip needs no approval; a build or a run of another app always
            // takes one, at the tip or not.
            let needs_approval = other || f.kind == InstallKind::Test || f.commit != f.tip;
            let names: Vec<&str> = std::iter::once(f.holder).chain(f.workspace_id).collect();
            match (needs_approval, f.approval) {
                (true, None) if other => why.push(format!(
                    "a {} of {sha8} needs --approval <decision id>: the owner's go from Lucina (lucina-rs decide --impact high), naming {} and {sha8}",
                    f.kind.noun(),
                    f.app
                )),
                (true, None) => why.push(format!(
                    "a {} of {sha8} needs --approval <decision id>: the owner's go from Lucina (lucina-rs decide --impact high), naming {sha8} or {}",
                    f.kind.noun(),
                    names.join(" or ")
                )),
                (_, Some(a)) => {
                    if let Some(p) = approval_problem(a, f.commit, &names, f.now_ms) {
                        why.push(p);
                    } else if other && !approval_names_app(a, f.app, f.commit) {
                        why.push(format!(
                            "decision {} does not name {} and its commit {sha8}: a {} of it needs the owner's go naming both",
                            a.id, f.app, f.kind.noun()
                        ));
                    } else if let Some(named) = other_app_named(a, f.app, f.listed_apps) {
                        why.push(format!(
                            "decision {} names {}, not {}: it is no approval for a {}",
                            a.id,
                            named,
                            f.app,
                            f.kind.noun()
                        ));
                    }
                }
                (false, None) => {}
            }
        }
    }
    if why.is_empty() {
        InstallDecision::Proceed {
            take_lease: f.lease.is_none(),
        }
    } else {
        InstallDecision::Refuse(why)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantState {
    Issued,
    Done,
    Failed,
}

fn default_app() -> String {
    DEFAULT_APP.to_string()
}

/// The Mac executor's permission for one build of one commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub id: String,
    pub device: String,
    /// Which app it builds. A grant written before a device listed a second app has no `app`
    /// and is a `SecretaryIOS` grant; for another app the kind is `test` or `test-run`.
    #[serde(default = "default_app")]
    pub app: String,
    pub holder: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    pub kind: InstallKind,
    pub commit: String,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub state: GrantState,
    #[serde(default)]
    pub approval: Option<String>,
    /// Nothing goes on the device: the executor checks, and builds only if asked.
    #[serde(default)]
    pub dry_run: bool,
}

/// Whether the executor may still use the grant: issued, not expired, and its holder
/// still holds the device (a dry run needs no lease).
pub fn grant_problem(g: &Grant, lease: Option<&Holder>, now_ms: u64) -> Option<String> {
    if g.state != GrantState::Issued {
        return Some(format!(
            "grant {} is already {}",
            g.id,
            if g.state == GrantState::Done {
                "used"
            } else {
                "failed"
            }
        ));
    }
    if now_ms >= g.expires_at_ms {
        return Some(format!("grant {} expired", g.id));
    }
    match lease {
        Some(l) if l.holder == g.holder => None,
        Some(l) => Some(format!(
            "the device is now leased to {} until {}",
            l.holder, l.expires_at
        )),
        None if g.dry_run => None,
        None => Some(format!("{} no longer holds the device", g.holder)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "local_aaaaaaaa";
    const THEM: &str = "local_bbbbbbbb";
    const WS: &str = "wks_0123456789abcdef";
    const TIP: &str = "3ab79969d49c198d227b55242a5cc218843232a9";
    const BRANCH: &str = "fd3a9fec00000000000000000000000000000000";
    const CARDRAILS: &str = "CardRailsIOS";
    const CR: &str = "9c4be1a200000000000000000000000000000000";
    const LISTED: &[&str] = &["SecretaryIOS", "CardRailsIOS"];

    fn lease(holder: &str) -> Holder<'_> {
        Holder {
            holder,
            purpose: "owner test",
            expires_at: "2026-11-01T13:00:00Z",
        }
    }

    fn approval(by: &str, at: u64, q: &str) -> Approval {
        Approval {
            id: "dc-0123456789ab".into(),
            status: "decided".into(),
            decision: "go".into(),
            decided_by: by.into(),
            decided_at_ms: at,
            question: q.into(),
        }
    }

    fn facts<'a>(
        kind: InstallKind,
        commit: &'a str,
        lease: Option<Holder<'a>>,
        approval: Option<&'a Approval>,
    ) -> InstallFacts<'a> {
        InstallFacts {
            kind,
            holder: ME,
            workspace_id: Some(WS),
            commit,
            tip: TIP,
            contains_live: true,
            lease,
            approval,
            now_ms: 1_000,
            app: DEFAULT_APP,
            listed_apps: LISTED,
        }
    }

    #[test]
    fn main_installs_only_the_tip_that_contains_the_live_build() {
        assert_eq!(
            decide_install(&facts(InstallKind::Main, TIP, None, None)),
            InstallDecision::Proceed { take_lease: true }
        );
        assert_eq!(
            decide_install(&facts(InstallKind::Main, TIP, Some(lease(ME)), None)),
            InstallDecision::Proceed { take_lease: false }
        );
        assert!(
            matches!(decide_install(&facts(InstallKind::Main, BRANCH, None, None)), InstallDecision::Refuse(w) if w[0].contains("not origin/main's tip"))
        );
        let mut f = facts(InstallKind::Main, TIP, None, None);
        f.contains_live = false;
        assert!(
            matches!(decide_install(&f), InstallDecision::Refuse(w) if w[0].contains("live build"))
        );
        assert!(
            matches!(decide_install(&facts(InstallKind::Main, TIP, Some(lease(THEM)), None)), InstallDecision::Refuse(w) if w[0].contains(THEM))
        );
    }

    #[test]
    fn test_builds_need_the_owners_approval_and_a_lease() {
        let ok = approval(
            "owner",
            900,
            "Install test build fd3a9fec of ig-gallery-paging?",
        );
        assert_eq!(
            decide_install(&facts(
                InstallKind::Test,
                BRANCH,
                Some(lease(ME)),
                Some(&ok)
            )),
            InstallDecision::Proceed { take_lease: false }
        );
        for q in [
            format!("Let {ME} install its build?"),
            format!("Install the build of workspace {WS}?"),
        ] {
            let a = approval("owner", 900, &q);
            assert_eq!(
                decide_install(&facts(InstallKind::Test, BRANCH, Some(lease(ME)), Some(&a))),
                InstallDecision::Proceed { take_lease: false },
                "{q}"
            );
        }
        // No lease and no approval: both reasons.
        assert!(
            matches!(decide_install(&facts(InstallKind::Test, BRANCH, None, None)), InstallDecision::Refuse(w) if w.len() == 2)
        );
        for (a, expect) in [
            (approval("lucina", 900, "fd3a9fec"), "decided by lucina"),
            (approval("owner", 900, "some other build"), "does not name"),
            (
                Approval {
                    decision: "hold".into(),
                    ..ok.clone()
                },
                "not go",
            ),
            (
                Approval {
                    status: "pending".into(),
                    ..ok.clone()
                },
                "pending",
            ),
        ] {
            assert!(
                matches!(decide_install(&facts(InstallKind::Test, BRANCH, Some(lease(ME)), Some(&a))), InstallDecision::Refuse(w) if w[0].contains(expect)),
                "{expect}"
            );
        }
        let mut f = facts(InstallKind::Test, BRANCH, Some(lease(ME)), Some(&ok));
        f.now_ms = 900 + APPROVAL_MAX_AGE_MS + 1;
        assert!(matches!(decide_install(&f), InstallDecision::Refuse(w) if w[0].contains("h old")));
    }

    #[test]
    fn test_runs_of_the_tip_need_only_the_lease() {
        assert_eq!(
            decide_install(&facts(InstallKind::TestRun, TIP, Some(lease(ME)), None)),
            InstallDecision::Proceed { take_lease: false }
        );
        assert!(
            matches!(decide_install(&facts(InstallKind::TestRun, TIP, None, None)), InstallDecision::Refuse(w) if w[0].contains("own lease"))
        );
        assert!(
            matches!(decide_install(&facts(InstallKind::TestRun, BRANCH, Some(lease(ME)), None)), InstallDecision::Refuse(w) if w[0].contains("--approval"))
        );
    }

    #[test]
    fn grants() {
        let g = Grant {
            id: "gr_1".into(),
            device: "iphone".into(),
            app: DEFAULT_APP.into(),
            holder: ME.into(),
            workspace_id: None,
            kind: InstallKind::Main,
            commit: TIP.into(),
            created_at_ms: 0,
            expires_at_ms: 1_000,
            state: GrantState::Issued,
            approval: None,
            dry_run: false,
        };
        assert_eq!(grant_problem(&g, Some(&lease(ME)), 10), None);
        assert!(grant_problem(&g, Some(&lease(THEM)), 10)
            .unwrap()
            .contains(THEM));
        assert!(grant_problem(&g, None, 10)
            .unwrap()
            .contains("no longer holds"));
        assert!(grant_problem(&g, Some(&lease(ME)), 1_000)
            .unwrap()
            .contains("expired"));
        assert!(grant_problem(
            &Grant {
                state: GrantState::Done,
                ..g.clone()
            },
            Some(&lease(ME)),
            10
        )
        .unwrap()
        .contains("used"));
        assert_eq!(grant_problem(&Grant { dry_run: true, ..g }, None, 10), None);
    }

    /// The same facts for an app the device lists besides its own.
    fn cr_facts<'a>(
        kind: InstallKind,
        commit: &'a str,
        lease: Option<Holder<'a>>,
        approval: Option<&'a Approval>,
    ) -> InstallFacts<'a> {
        let mut f = facts(kind, commit, lease, approval);
        f.app = CARDRAILS;
        f
    }

    /// The owner's own go, naming CardRailsIOS and the commit.
    fn cr_approval(at: u64, commit: &str) -> Approval {
        approval(
            "owner",
            at,
            &format!("Run the {CARDRAILS} tests of {}?", &commit[..8]),
        )
    }

    fn refused_only(f: &InstallFacts, expect: &str) {
        match decide_install(f) {
            InstallDecision::Refuse(w) => assert!(
                w.len() == 1 && w[0].contains(expect),
                "{w:?} is not one refusal with {expect:?}"
            ),
            other => panic!("expected a refusal with {expect:?}, got {other:?}"),
        }
    }

    #[test]
    fn an_app_the_device_does_not_list_is_refused_for_every_kind() {
        for (kind, commit) in [
            (InstallKind::Main, TIP),
            (InstallKind::Test, BRANCH),
            (InstallKind::TestRun, BRANCH),
        ] {
            let a = cr_approval(900, commit);
            let mut f = cr_facts(kind, commit, Some(lease(ME)), Some(&a));
            f.app = "WristWatchIOS";
            assert!(
                matches!(decide_install(&f), InstallDecision::Refuse(w) if w[0].contains("WristWatchIOS") && w[0].contains(CARDRAILS)),
                "{:?}",
                kind
            );
        }
    }

    #[test]
    fn cardrails_never_goes_on_the_device_as_a_main_install() {
        let ok = cr_approval(900, TIP);
        refused_only(
            &cr_facts(InstallKind::Main, TIP, None, None),
            "a main install is SecretaryIOS",
        );
        refused_only(
            &cr_facts(InstallKind::Main, TIP, Some(lease(ME)), Some(&ok)),
            "a main install is SecretaryIOS",
        );
        assert!(
            matches!(decide_install(&cr_facts(InstallKind::Main, TIP, Some(lease(THEM)), None)), InstallDecision::Refuse(w) if w.len() == 2 && w[1].contains("a main install is SecretaryIOS"))
        );
    }

    #[test]
    fn cardrails_tests_need_the_lease_and_always_an_approval() {
        let ok = cr_approval(900, CR);
        for kind in [InstallKind::Test, InstallKind::TestRun] {
            refused_only(&cr_facts(kind, CR, None, Some(&ok)), "own lease");
            assert!(
                matches!(decide_install(&cr_facts(kind, CR, Some(lease(THEM)), Some(&ok))), InstallDecision::Refuse(w) if w.len() == 2 && w[0].contains("leased to local_bbbbbbbb") && w[1].contains("own lease")),
                "{:?}",
                kind
            );
            // No approval at all, and none for a test run of the tip either.
            assert!(
                matches!(decide_install(&cr_facts(kind, CR, Some(lease(ME)), None)), InstallDecision::Refuse(w) if w[0].contains("--approval") && w[0].contains(CARDRAILS)),
                "{:?}",
                kind
            );
            assert!(
                matches!(decide_install(&cr_facts(kind, TIP, Some(lease(ME)), None)), InstallDecision::Refuse(w) if w[0].contains("--approval") && w[0].contains(CARDRAILS)),
                "{:?}",
                kind
            );
            assert_eq!(
                decide_install(&cr_facts(kind, CR, Some(lease(ME)), Some(&ok))),
                InstallDecision::Proceed { take_lease: false },
                "{:?}",
                kind
            );
        }
    }

    #[test]
    fn every_bad_cardrails_approval_is_refused_on_its_own() {
        let good = cr_approval(900, CR);
        let named = |q: &str| Approval {
            question: q.into(),
            ..good.clone()
        };
        for (a, expect) in [
            (
                Approval {
                    status: "pending".into(),
                    ..good.clone()
                },
                "pending",
            ),
            (
                Approval {
                    decision: "hold".into(),
                    ..good.clone()
                },
                "not go",
            ),
            (
                Approval {
                    decided_by: "lucina".into(),
                    ..good.clone()
                },
                "decided by lucina",
            ),
            (
                named(&format!("Run the {CARDRAILS} tests?")),
                "does not name commit",
            ),
            (
                named(&format!("Let {ME} run the {CARDRAILS} tests?")),
                "does not name CardRailsIOS and its commit",
            ),
            (
                named(&format!("Run the tests of {}?", &CR[..8])),
                "does not name CardRailsIOS and its commit",
            ),
            (
                named(&format!("Let {ME} run the tests?")),
                "does not name CardRailsIOS and its commit",
            ),
            (
                named(&format!("Run the tests of workspace {WS}?")),
                "does not name CardRailsIOS and its commit",
            ),
        ] {
            refused_only(
                &cr_facts(InstallKind::TestRun, CR, Some(lease(ME)), Some(&a)),
                expect,
            );
        }
        // 25 h old.
        let mut f = cr_facts(InstallKind::Test, CR, Some(lease(ME)), Some(&good));
        f.now_ms = 900 + APPROVAL_MAX_AGE_MS + 3_600_000;
        refused_only(&f, "h old");
        // A commit shorter than 8 characters never matches, however the go is worded.
        let short = approval(
            "owner",
            900,
            &format!("Let {ME} run the {CARDRAILS} tests of {CR}?"),
        );
        let mut f = cr_facts(
            InstallKind::TestRun,
            "9c4be1",
            Some(lease(ME)),
            Some(&short),
        );
        f.tip = "9c4be1";
        refused_only(&f, "does not name CardRailsIOS and its commit");
    }

    #[test]
    fn an_approval_for_one_app_never_opens_the_other() {
        // One session, one workspace, one lease, one commit string, both ways round.
        let for_cardrails = approval(
            "owner",
            900,
            &format!("Run the {CARDRAILS} tests of {} as {ME}?", &BRANCH[..8]),
        );
        let for_secretary = approval(
            "owner",
            900,
            &format!(
                "Install the SecretaryIOS test build {} as {ME}?",
                &BRANCH[..8]
            ),
        );
        for kind in [InstallKind::Test, InstallKind::TestRun] {
            refused_only(
                &cr_facts(kind, BRANCH, Some(lease(ME)), Some(&for_secretary)),
                "does not name CardRailsIOS",
            );
            refused_only(
                &facts(kind, BRANCH, Some(lease(ME)), Some(&for_cardrails)),
                "names CardRailsIOS, not SecretaryIOS",
            );
        }
        // Not even a test run of SecretaryIOS's tip, which needs no approval, takes one for the other app.
        let at_tip = approval(
            "owner",
            900,
            &format!("Run the {CARDRAILS} tests of {} as {ME}?", &TIP[..8]),
        );
        refused_only(
            &facts(InstallKind::TestRun, TIP, Some(lease(ME)), Some(&at_tip)),
            "names CardRailsIOS, not SecretaryIOS",
        );
    }

    /// `SecretaryIOSLite` and `cardrailsios` are nobody's app name: an approval is read for the
    /// app it names as a whole word, case included.
    #[test]
    fn an_app_named_inside_another_word_is_no_approval_for_it() {
        // Only a `…Lite` mention: neither app is named, so SecretaryIOS keeps its own rule
        // (the sha8 and the session are enough) and CardRailsIOS is not opened.
        let lite = approval(
            "owner",
            900,
            &format!(
                "Install the SecretaryIOSLite build {} of {ME}?",
                &BRANCH[..8]
            ),
        );
        assert_eq!(
            decide_install(&facts(
                InstallKind::Test,
                BRANCH,
                Some(lease(ME)),
                Some(&lite)
            )),
            InstallDecision::Proceed { take_lease: false }
        );
        refused_only(
            &cr_facts(InstallKind::Test, BRANCH, Some(lease(ME)), Some(&lite)),
            "does not name CardRailsIOS",
        );
        // The other app named whole, this one only inside a longer word: still the other's go.
        let shielded = approval(
            "owner",
            900,
            &format!(
                "Run the {CARDRAILS} tests of {} for SecretaryIOSLite as {ME}?",
                &BRANCH[..8]
            ),
        );
        refused_only(
            &facts(InstallKind::Test, BRANCH, Some(lease(ME)), Some(&shielded)),
            "names CardRailsIOS, not SecretaryIOS",
        );
        // Wrong case, or glued to the next word: CardRailsIOS is not named either time.
        for q in [
            format!("Run the cardrailsios tests of {} as {ME}?", &CR[..8]),
            format!("Run the CardRailsIOStests of {} as {ME}?", &CR[..8]),
            format!("Run the CardRailsIOS_2 tests of {} as {ME}?", &CR[..8]),
        ] {
            let a = approval("owner", 900, &q);
            refused_only(
                &cr_facts(InstallKind::TestRun, CR, Some(lease(ME)), Some(&a)),
                "does not name CardRailsIOS",
            );
        }
    }

    /// Punctuation, a space or the end of the question ends the word: each of these names the app.
    #[test]
    fn a_name_followed_by_punctuation_names_the_app() {
        for q in [
            format!(
                "Run the CardRailsIOS, CardTests build {} as {ME}?",
                &CR[..8]
            ),
            format!("Run CardRailsIOS. Commit {} as {ME}?", &CR[..8]),
            format!("CardRailsIOS? Run {} as {ME}?", &CR[..8]),
            format!("Run (CardRailsIOS) {} as {ME}?", &CR[..8]),
            format!("Run the 'CardRailsIOS' build {} as {ME}?", &CR[..8]),
            format!("Run the {ME} build of {CARDRAILS}, {}.", &CR[..8]),
        ] {
            let a = approval("owner", 900, &q);
            assert_eq!(
                decide_install(&cr_facts(
                    InstallKind::TestRun,
                    CR,
                    Some(lease(ME)),
                    Some(&a)
                )),
                InstallDecision::Proceed { take_lease: false },
                "{q}"
            );
        }
    }

    /// Intended: a go that names both apps and the commit serves either of them.
    #[test]
    fn a_question_naming_both_apps_serves_either_app() {
        let both = approval(
            "owner",
            900,
            &format!(
                "Run the SecretaryIOS and {CARDRAILS} tests of {} as {ME}?",
                &BRANCH[..8]
            ),
        );
        for kind in [InstallKind::Test, InstallKind::TestRun] {
            assert_eq!(
                decide_install(&facts(kind, BRANCH, Some(lease(ME)), Some(&both))),
                InstallDecision::Proceed { take_lease: false },
                "{kind:?}"
            );
            assert_eq!(
                decide_install(&cr_facts(kind, BRANCH, Some(lease(ME)), Some(&both))),
                InstallDecision::Proceed { take_lease: false },
                "{kind:?}"
            );
        }
    }

    /// The same app, another commit: the go speaks for the build it names, not for this one.
    #[test]
    fn a_cardrails_approval_for_another_commit_is_refused() {
        let for_tip = approval(
            "owner",
            900,
            &format!("Run the {CARDRAILS} tests of {} as {ME}?", &TIP[..8]),
        );
        refused_only(
            &cr_facts(InstallKind::TestRun, CR, Some(lease(ME)), Some(&for_tip)),
            "does not name CardRailsIOS and its commit",
        );
        let for_branch = approval(
            "owner",
            900,
            &format!("Run the {CARDRAILS} tests of {} as {ME}?", &CR[..8]),
        );
        refused_only(
            &cr_facts(
                InstallKind::TestRun,
                TIP,
                Some(lease(ME)),
                Some(&for_branch),
            ),
            "does not name CardRailsIOS and its commit",
        );
    }

    #[test]
    fn an_approval_naming_neither_app_stays_secretarys_own() {
        let a = approval(
            "owner",
            900,
            &format!("Install the branch build {} of {ME}?", &BRANCH[..8]),
        );
        assert_eq!(
            decide_install(&facts(InstallKind::Test, BRANCH, Some(lease(ME)), Some(&a))),
            InstallDecision::Proceed { take_lease: false }
        );
        refused_only(
            &cr_facts(InstallKind::Test, BRANCH, Some(lease(ME)), Some(&a)),
            "does not name CardRailsIOS",
        );
    }

    #[test]
    fn a_stored_grant_without_an_app_is_a_secretary_grant() {
        let old = r#"{"id":"gr_1","device":"iphone","holder":"local_aaaaaaaa","workspaceId":null,"kind":"test-run","commit":"3ab79969d49c198d227b55242a5cc218843232a9","createdAtMs":0,"expiresAtMs":1000,"state":"issued","approval":null,"dryRun":true}"#;
        let g: Grant = serde_json::from_str(old).unwrap();
        assert_eq!(g.app, DEFAULT_APP);
        assert_eq!(g.kind, InstallKind::TestRun);
        assert_eq!(grant_problem(&g, None, 10), None);
        let back = serde_json::to_string(&g).unwrap();
        assert!(back.contains("\"app\":\"SecretaryIOS\""), "{back}");
    }
}
