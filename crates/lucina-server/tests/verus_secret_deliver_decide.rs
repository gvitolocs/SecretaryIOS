//! Differential test: `secret_deliver::decide` against a plain-Rust copy of the Verus kernel
//! `verification/verus/secret_deliver_decide.rs` (its exec part), on generated inputs: kinds and their look-alikes,
//! every caller kind / capability list / config flag from a pool, every card state, every list of up to four devices,
//! every console state, and random allowed-ref lists with names, whole refs, projects, environments and paths.
//!
//! The kernel's inputs that Verus does not model are computed here as the code computes them: the trimmed name
//! (`str::trim`), the folder (`"/" + path.trim_matches('/')`) and each ref's text (`to_string()`).
//!
//! The same inputs run against copies with one bug planted each. Every bug must be caught: inputs that miss one
//! would pass a broken decision too. Both outcomes of every decision must occur, or the inputs never exercised it.

use lucina_secrets::SecretRef;
use lucina_server::secret_deliver::decide::{
    approval_decision, card_needed, console_decision, kind_allowed, presence_decision, resolve_ref,
    Approval, CardState, Console, DeviceObs, ResolveError, SEALED_KINDS,
};

/// The kernel's exec part. `Bug` plants one fault at a time.
mod kernel {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Bug {
        None,
        /// A kind is compared ignoring ASCII case.
        KindCaseFold,
        /// A kind that starts with a sealed kind passes.
        KindPrefix,
        /// Any caller kind may skip the card.
        CardAnyKind,
        /// `MCP` counts as `mcp`.
        CardKindCaseFold,
        /// The config flag is ignored.
        CardIgnoresFlag,
        /// `secrets_read` counts as `secrets`.
        CardCapPrefix,
        /// The capability is not checked.
        CardNoCap,
        /// No card although one is needed: go.
        ApprovalNoneGoes,
        /// An open card goes.
        ApprovalWaitGoes,
        /// An expired card goes.
        ApprovalExpiredGoes,
        /// An unreachable approval service goes when no card is needed.
        ApprovalUnavailableGoes,
        /// Expired is reported as replayed.
        ApprovalReasonSwap,
        /// Online is enough, without the proof.
        PresenceOnlineEnough,
        /// The proof is enough, offline.
        PresenceProvenEnough,
        /// The last present device is returned, not the first.
        PresenceLast,
        /// A locked Mac passes.
        ConsoleLockedGoes,
        /// Locked and no user swap their reasons.
        ConsoleReasonSwap,
        /// The first match wins: no ambiguity.
        ResolveFirstWins,
        /// The project is not checked.
        ResolveNoProject,
        /// The environment is not checked.
        ResolveNoEnvironment,
        /// The folder is not checked.
        ResolveNoFolder,
        /// The key is compared ignoring ASCII case.
        ResolveKeyCaseFold,
        /// A key that starts with the name matches.
        ResolveKeyPrefix,
        /// A whole ref is compared with the key.
        ResolveWholeByKey,
        /// Whether the name is a whole ref is decided on the untrimmed name.
        ResolveWholeUntrimmed,
    }

    pub const BUGS: &[Bug] = &[
        Bug::KindCaseFold,
        Bug::KindPrefix,
        Bug::CardAnyKind,
        Bug::CardKindCaseFold,
        Bug::CardIgnoresFlag,
        Bug::CardCapPrefix,
        Bug::CardNoCap,
        Bug::ApprovalNoneGoes,
        Bug::ApprovalWaitGoes,
        Bug::ApprovalExpiredGoes,
        Bug::ApprovalUnavailableGoes,
        Bug::ApprovalReasonSwap,
        Bug::PresenceOnlineEnough,
        Bug::PresenceProvenEnough,
        Bug::PresenceLast,
        Bug::ConsoleLockedGoes,
        Bug::ConsoleReasonSwap,
        Bug::ResolveFirstWins,
        Bug::ResolveNoProject,
        Bug::ResolveNoEnvironment,
        Bug::ResolveNoFolder,
        Bug::ResolveKeyCaseFold,
        Bug::ResolveKeyPrefix,
        Bug::ResolveWholeByKey,
        Bug::ResolveWholeUntrimmed,
    ];

    /// `vpn_kind()`, `canary_kind()`.
    pub const SEALED: [&[u8]; 2] = [
        b"macos_vpn_shared_secret",
        b"macos_vpn_shared_secret_canary",
    ];
    pub const MCP: &[u8] = b"mcp";
    pub const SECRETS: &[u8] = b"secrets";
    pub const SCHEME: &[u8] = b"secret://";

    pub fn kind_allowed(k: &[u8], kinds: &[&[u8]], bug: Bug) -> bool {
        kinds.iter().any(|s| match bug {
            Bug::KindCaseFold => k.eq_ignore_ascii_case(s),
            Bug::KindPrefix => k.starts_with(s),
            _ => k == *s,
        })
    }

    pub fn card_needed(
        kind: &[u8],
        caps: &[&[u8]],
        mcp_secrets_needs_card: bool,
        bug: Bug,
    ) -> bool {
        let is_mcp = match bug {
            Bug::CardAnyKind => true,
            Bug::CardKindCaseFold => kind.eq_ignore_ascii_case(MCP),
            _ => kind == MCP,
        };
        let has_secrets = match bug {
            Bug::CardNoCap => true,
            Bug::CardCapPrefix => caps.iter().any(|c| c.starts_with(SECRETS)),
            _ => caps.contains(&SECRETS),
        };
        let skips =
            is_mcp && has_secrets && (!mcp_secrets_needs_card || bug == Bug::CardIgnoresFlag);
        !skips
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Why {
        CardNeeded,
        WrongRequest,
        Expired,
        Replayed,
        Denied,
        Unavailable,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Approval {
        Go,
        Wait,
        Stop(Why),
    }

    pub fn approval(needs_card: bool, card: CardState, bug: Bug) -> Approval {
        match card {
            CardState::Approved => Approval::Go,
            CardState::None => {
                if needs_card && bug != Bug::ApprovalNoneGoes {
                    Approval::Stop(Why::CardNeeded)
                } else {
                    Approval::Go
                }
            }
            CardState::Waiting if bug == Bug::ApprovalWaitGoes => Approval::Go,
            CardState::Waiting => Approval::Wait,
            CardState::WrongRequest => Approval::Stop(Why::WrongRequest),
            CardState::Expired if bug == Bug::ApprovalExpiredGoes => Approval::Go,
            CardState::Expired if bug == Bug::ApprovalReasonSwap => Approval::Stop(Why::Replayed),
            CardState::Expired => Approval::Stop(Why::Expired),
            CardState::Replayed => Approval::Stop(Why::Replayed),
            CardState::Denied => Approval::Stop(Why::Denied),
            CardState::Unavailable if bug == Bug::ApprovalUnavailableGoes && !needs_card => {
                Approval::Go
            }
            CardState::Unavailable => Approval::Stop(Why::Unavailable),
        }
    }

    /// (online, proven) per device; the index of the device returned.
    pub fn presence(devs: &[(bool, bool)], bug: Bug) -> Option<usize> {
        let present = |d: &(bool, bool)| match bug {
            Bug::PresenceOnlineEnough => d.0,
            Bug::PresenceProvenEnough => d.1,
            _ => d.0 && d.1,
        };
        if bug == Bug::PresenceLast {
            devs.iter().rposition(present)
        } else {
            devs.iter().position(present)
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Console {
        Unlocked,
        Locked,
        NoUser,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum ConsoleVerdict {
        Go,
        Locked,
        NoUser,
    }

    pub fn console(c: Console, bug: Bug) -> ConsoleVerdict {
        match c {
            Console::Unlocked => ConsoleVerdict::Go,
            Console::Locked if bug == Bug::ConsoleLockedGoes => ConsoleVerdict::Go,
            Console::Locked if bug == Bug::ConsoleReasonSwap => ConsoleVerdict::NoUser,
            Console::Locked => ConsoleVerdict::Locked,
            Console::NoUser if bug == Bug::ConsoleReasonSwap => ConsoleVerdict::Locked,
            Console::NoUser => ConsoleVerdict::NoUser,
        }
    }

    pub struct RefK {
        pub project: Vec<u8>,
        pub environment: Vec<u8>,
        pub path: Vec<u8>,
        pub key: Vec<u8>,
        pub text: Vec<u8>,
    }

    pub struct QueryK {
        pub name: Vec<u8>,
        pub trimmed: Vec<u8>,
        pub project: Option<Vec<u8>>,
        pub environment: Option<Vec<u8>>,
        pub folder: Option<Vec<u8>>,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Pick {
        One(usize),
        NotAllowed,
        Ambiguous,
    }

    fn opt_ok(field: &[u8], o: &Option<Vec<u8>>, checked: bool) -> bool {
        match o {
            Some(w) => !checked || field == w.as_slice(),
            None => true,
        }
    }

    fn hit(r: &RefK, q: &QueryK, whole: bool, bug: Bug) -> bool {
        let by_name = if whole && bug != Bug::ResolveWholeByKey {
            r.text == q.trimmed
        } else {
            match bug {
                Bug::ResolveKeyCaseFold => r.key.eq_ignore_ascii_case(&q.name),
                Bug::ResolveKeyPrefix => r.key.starts_with(&q.name),
                _ => r.key == q.name,
            }
        };
        by_name
            && opt_ok(&r.project, &q.project, bug != Bug::ResolveNoProject)
            && opt_ok(
                &r.environment,
                &q.environment,
                bug != Bug::ResolveNoEnvironment,
            )
            && opt_ok(&r.path, &q.folder, bug != Bug::ResolveNoFolder)
    }

    pub fn resolve(refs: &[RefK], q: &QueryK, bug: Bug) -> Pick {
        let whole = if bug == Bug::ResolveWholeUntrimmed {
            q.name.starts_with(SCHEME)
        } else {
            q.trimmed.starts_with(SCHEME)
        };
        let first_hit = |from: usize| (from..refs.len()).find(|&i| hit(&refs[i], q, whole, bug));
        match first_hit(0) {
            None => Pick::NotAllowed,
            Some(i) if bug == Bug::ResolveFirstWins => Pick::One(i),
            Some(i) => match first_hit(i + 1) {
                Some(_) => Pick::Ambiguous,
                None => Pick::One(i),
            },
        }
    }
}

use kernel::Bug;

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

    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

// ---------------------------------------------------------------- 1. kinds

fn kinds() -> Vec<String> {
    let mut out: Vec<String> = [
        "clipboard",
        "file",
        "env_file",
        "macos_clipboard",
        "",
        "macos_vpn",
        "x",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for k in SEALED_KINDS {
        out.push(k.to_string());
        out.push(k.to_uppercase());
        out.push(format!("M{}", &k[1..]));
        out.push(format!("{k} "));
        out.push(format!(" {k}"));
        out.push(format!("{k}x"));
        out.push(k[..k.len() - 1].to_string());
    }
    let mut r = Rng(0x5eed_0001_d00d_f00d);
    let parts = [
        "macos", "_", "vpn", "shared", "secret", "canary", "MACOS", "clip", "board",
    ];
    for _ in 0..5_000 {
        let mut k = String::new();
        for _ in 0..r.below(8) {
            k.push_str(r.pick(&parts));
        }
        out.push(k);
    }
    out
}

fn kinds_differ(bug: Bug) -> usize {
    kinds()
        .iter()
        .filter(|k| kernel::kind_allowed(k.as_bytes(), &kernel::SEALED, bug) != kind_allowed(k))
        .count()
}

// ---------------------------------------------------------------- 2. the card

const CALLER_KINDS: &[&str] = &[
    "mcp",
    "MCP",
    "Mcp",
    "mcp ",
    " mcp",
    "mc",
    "mcpx",
    "chat",
    "telegram",
    "web",
    "",
    "mcp+secrets",
];
const CAPS: &[&str] = &[
    "secrets",
    "Secrets",
    "SECRETS",
    "secrets_read",
    "secret",
    "secrets ",
    "notes",
    "",
];

/// Every caller kind, every capability list of up to two from the pool, both flags.
fn card_cases() -> Vec<(&'static str, Vec<&'static str>, bool)> {
    let mut lists: Vec<Vec<&str>> = vec![vec![]];
    for a in CAPS {
        lists.push(vec![a]);
        for b in CAPS {
            lists.push(vec![a, b]);
        }
    }
    let mut out = Vec::new();
    for kind in CALLER_KINDS {
        for caps in &lists {
            for flag in [false, true] {
                out.push((*kind, caps.clone(), flag));
            }
        }
    }
    out
}

fn card_differ(bug: Bug) -> usize {
    card_cases()
        .iter()
        .filter(|(kind, caps, flag)| {
            let owned: Vec<String> = caps.iter().map(|c| c.to_string()).collect();
            let bytes: Vec<&[u8]> = caps.iter().map(|c| c.as_bytes()).collect();
            kernel::card_needed(kind.as_bytes(), &bytes, *flag, bug)
                != card_needed(kind, &owned, *flag)
        })
        .count()
}

// ---------------------------------------------------------------- 3. approval

const STATES: [(CardState, kernel::CardState); 8] = [
    (CardState::None, kernel::CardState::None),
    (CardState::Approved, kernel::CardState::Approved),
    (CardState::WrongRequest, kernel::CardState::WrongRequest),
    (CardState::Expired, kernel::CardState::Expired),
    (CardState::Replayed, kernel::CardState::Replayed),
    (CardState::Denied, kernel::CardState::Denied),
    (CardState::Waiting, kernel::CardState::Waiting),
    (CardState::Unavailable, kernel::CardState::Unavailable),
];

/// The code's text for each of the kernel's reasons.
fn why_text(w: kernel::Why) -> &'static str {
    match w {
        kernel::Why::CardNeeded => "a card is needed",
        kernel::Why::WrongRequest => "the approval was for another request",
        kernel::Why::Expired => "the card expired",
        kernel::Why::Replayed => "that card was already used",
        kernel::Why::Denied => "Giuseppe said no",
        kernel::Why::Unavailable => "the approval service is unreachable",
    }
}

fn same_approval(k: kernel::Approval, real: &Approval) -> bool {
    match (k, real) {
        (kernel::Approval::Go, Approval::Go) | (kernel::Approval::Wait, Approval::Wait) => true,
        (kernel::Approval::Stop(w), Approval::Stop(text)) => why_text(w) == *text,
        _ => false,
    }
}

fn approval_differ(bug: Bug) -> usize {
    let mut n = 0;
    for needs in [false, true] {
        for (real, k) in STATES {
            if !same_approval(
                kernel::approval(needs, k, bug),
                &approval_decision(needs, real),
            ) {
                n += 1;
            }
        }
    }
    n
}

// ---------------------------------------------------------------- 4. presence

const OBS: [(bool, bool); 4] = [(false, false), (true, false), (false, true), (true, true)];

/// Every list of up to four devices.
fn device_lists() -> Vec<Vec<(bool, bool)>> {
    let mut out = vec![vec![]];
    let mut frontier: Vec<Vec<(bool, bool)>> = vec![vec![]];
    for _ in 0..4 {
        let mut next = Vec::new();
        for l in &frontier {
            for o in OBS {
                let mut m = l.clone();
                m.push(o);
                next.push(m);
            }
        }
        out.extend(next.iter().cloned());
        frontier = next;
    }
    out
}

fn devices(l: &[(bool, bool)]) -> Vec<DeviceObs> {
    l.iter()
        .enumerate()
        .map(|(i, &(online, proven))| DeviceObs {
            name: format!("d{i}"),
            online,
            proven,
        })
        .collect()
}

fn presence_differ(bug: Bug) -> usize {
    device_lists()
        .iter()
        .filter(|l| {
            let want = kernel::presence(l, bug).map(|i| format!("d{i}"));
            presence_decision(&devices(l)).ok() != want
        })
        .count()
}

// ---------------------------------------------------------------- 5. console

const CONSOLES: [(Console, kernel::Console); 3] = [
    (Console::Unlocked, kernel::Console::Unlocked),
    (Console::Locked, kernel::Console::Locked),
    (Console::NoUser, kernel::Console::NoUser),
];

fn console_differ(bug: Bug) -> usize {
    CONSOLES
        .iter()
        .filter(|(real, k)| {
            let want = match kernel::console(*k, bug) {
                kernel::ConsoleVerdict::Go => Ok(()),
                kernel::ConsoleVerdict::Locked => Err("your Mac is locked"),
                kernel::ConsoleVerdict::NoUser => Err("nobody is logged in on your Mac"),
            };
            console_decision(*real) != want
        })
        .count()
}

// ---------------------------------------------------------------- 6. resolve_ref

fn ref_pool() -> Vec<SecretRef> {
    let mut out = Vec::new();
    for p in ["personal", "work"] {
        for e in ["prod", "dev"] {
            for path in ["", "/vpn", "/vpn/l2tp"] {
                for k in ["PSK", "OTHER", "psk", "PSK2"] {
                    out.push(
                        SecretRef::parse(&format!("secret://{p}/{e}{path}#{k}"))
                            .expect("a valid ref"),
                    );
                }
            }
        }
    }
    out
}

struct Case {
    allowed: Vec<SecretRef>,
    name: String,
    project: Option<&'static str>,
    environment: Option<&'static str>,
    path: Option<&'static str>,
}

fn resolve_cases() -> Vec<Case> {
    let pool = ref_pool();
    let names = [
        "PSK",
        "OTHER",
        "psk",
        "PSK2",
        "PS",
        "PSKX",
        " PSK",
        "PSK ",
        "",
        "GITHUB_TOKEN",
        "secret://",
        "SECRET://personal/prod#PSK",
    ];
    let projects = [None, Some("personal"), Some("work"), Some("nope"), Some("")];
    let environments = [None, Some("prod"), Some("dev"), Some("PROD")];
    let paths = [
        None,
        Some("/"),
        Some(""),
        Some("vpn"),
        Some("/vpn/"),
        Some("vpn/l2tp"),
        Some("//vpn//"),
        Some("/VPN"),
        Some("/vpn/l2tp"),
    ];
    let mut r = Rng(0x0dec_1de0_5ec2_e7d0);
    let mut out = Vec::new();
    for _ in 0..40_000 {
        let allowed: Vec<SecretRef> = (0..r.below(5)).map(|_| r.pick(&pool).clone()).collect();
        // A whole ref, from the allowed list most of the time, sometimes padded or changed.
        let name = if r.below(3) == 0 {
            let whole = if allowed.is_empty() || r.below(4) == 0 {
                r.pick(&pool).to_string()
            } else {
                r.pick(&allowed).to_string()
            };
            match r.below(5) {
                0 => format!(" {whole} "),
                1 => format!("{whole}\n"),
                2 => whole.to_uppercase(),
                _ => whole,
            }
        } else {
            r.pick(&names).to_string()
        };
        // Few narrowings at a time, so that a match stays likely.
        let mut narrow =
            |v: &[Option<&'static str>]| if r.below(3) == 0 { *r.pick(v) } else { None };
        let (project, environment, path) =
            (narrow(&projects), narrow(&environments), narrow(&paths));
        out.push(Case {
            allowed,
            name,
            project,
            environment,
            path,
        });
    }
    out
}

fn kernel_refs(allowed: &[SecretRef]) -> Vec<kernel::RefK> {
    allowed
        .iter()
        .map(|r| kernel::RefK {
            project: r.project.as_bytes().to_vec(),
            environment: r.environment.as_bytes().to_vec(),
            path: r.path.as_bytes().to_vec(),
            key: r.key.as_bytes().to_vec(),
            text: r.to_string().into_bytes(),
        })
        .collect()
}

fn kernel_query(c: &Case) -> kernel::QueryK {
    kernel::QueryK {
        name: c.name.as_bytes().to_vec(),
        trimmed: c.name.trim().as_bytes().to_vec(),
        project: c.project.map(|s| s.as_bytes().to_vec()),
        environment: c.environment.map(|s| s.as_bytes().to_vec()),
        folder: c
            .path
            .map(|p| format!("/{}", p.trim_matches('/')).into_bytes()),
    }
}

fn same_pick(
    k: kernel::Pick,
    allowed: &[SecretRef],
    real: &Result<SecretRef, ResolveError>,
) -> bool {
    match (k, real) {
        (kernel::Pick::One(i), Ok(r)) => allowed[i] == *r,
        (kernel::Pick::NotAllowed, Err(ResolveError::NotAllowed))
        | (kernel::Pick::Ambiguous, Err(ResolveError::Ambiguous)) => true,
        _ => false,
    }
}

fn resolve_differ(cases: &[Case], bug: Bug) -> usize {
    cases
        .iter()
        .filter(|c| {
            let real = resolve_ref(&c.allowed, &c.name, c.project, c.environment, c.path);
            !same_pick(
                kernel::resolve(&kernel_refs(&c.allowed), &kernel_query(c), bug),
                &c.allowed,
                &real,
            )
        })
        .count()
}

// ---------------------------------------------------------------- the tests

/// The kernel's constants are the code's.
#[test]
fn the_kernels_constants_are_the_codes() {
    assert_eq!(SEALED_KINDS.len(), kernel::SEALED.len());
    for (real, k) in SEALED_KINDS.iter().zip(kernel::SEALED) {
        assert_eq!(real.as_bytes(), k);
    }
    assert_eq!(SecretRef::SCHEME.as_bytes(), kernel::SCHEME);
}

#[test]
fn the_real_decisions_are_the_kernel() {
    assert_eq!(kinds_differ(Bug::None), 0);
    assert_eq!(card_differ(Bug::None), 0);
    assert_eq!(approval_differ(Bug::None), 0);
    assert_eq!(presence_differ(Bug::None), 0);
    assert_eq!(console_differ(Bug::None), 0);
    let cases = resolve_cases();
    assert_eq!(resolve_differ(&cases, Bug::None), 0);
}

/// Both outcomes of every decision occur in the inputs.
#[test]
fn the_inputs_reach_every_outcome() {
    let k = kinds();
    let yes = k.iter().filter(|s| kind_allowed(s)).count();
    assert!(
        yes >= 2 && k.len() - yes > 1_000,
        "kinds: {yes} allowed of {}",
        k.len()
    );

    let cards = card_cases();
    let skipped = cards
        .iter()
        .filter(|(kind, caps, flag)| {
            !card_needed(
                kind,
                &caps.iter().map(|c| c.to_string()).collect::<Vec<_>>(),
                *flag,
            )
        })
        .count();
    assert!(
        skipped > 10 && cards.len() - skipped > 1_000,
        "cards: {skipped} skipped of {}",
        cards.len()
    );

    let lists = device_lists();
    let found = lists
        .iter()
        .filter(|l| presence_decision(&devices(l)).is_ok())
        .count();
    assert!(
        found > 100 && lists.len() - found > 50,
        "presence: {found} of {}",
        lists.len()
    );

    let cases = resolve_cases();
    let (mut one, mut not_allowed, mut ambiguous) = (0, 0, 0);
    for c in &cases {
        match resolve_ref(&c.allowed, &c.name, c.project, c.environment, c.path) {
            Ok(_) => one += 1,
            Err(ResolveError::NotAllowed) => not_allowed += 1,
            Err(ResolveError::Ambiguous) => ambiguous += 1,
        }
    }
    assert!(
        one > 1_000 && not_allowed > 1_000 && ambiguous > 100,
        "resolve: {one} one, {not_allowed} not allowed, {ambiguous} ambiguous"
    );
}

#[test]
fn every_planted_bug_is_caught() {
    let cases = resolve_cases();
    for bug in kernel::BUGS {
        let caught = kinds_differ(*bug)
            + card_differ(*bug)
            + approval_differ(*bug)
            + presence_differ(*bug)
            + console_differ(*bug)
            + resolve_differ(&cases, *bug);
        assert!(caught > 0, "the inputs would not notice {bug:?}");
    }
}
