//! `watch`: the timer's pass over what the remote holds.
//!
//! One tick: `git fetch --prune origin`, then every remote branch and tag whose head
//! the state file has not seen. The commits new to a ref are scanned one by one, as
//! the lines each added. A commit that hits is reported once, in two places:
//!
//! - **one quiet line** appended to the owner's Lucina timeline. It is quiet because
//!   `crates/secretary-server/src/notify/ingest.rs:162` treats an item carrying
//!   `meta.via` as machine-written and makes no notification of it, so nothing
//!   reaches his phone. The line names the ref, the commit and the rules — never a
//!   path and never the text that matched.
//! - **one decision card** for `keep_secret_name` and `approval_id`, the two rules
//!   that say the owner's own data is now public. It goes to the same handler
//!   Lucina's decisions go to, `POST /api/secretary/decisions` on lucina-rs, with the
//!   token that route already accepts. See [`crate::watch::Config`] for the names.
//!
//! The state file records every `(ref, commit)` that was reported and the head each
//! ref had, so a report happens once; a ref that the fetch pruned away leaves it.
//! A commit that several refs hold is scanned under the first of them the tick reads:
//! the others are excluded from the search, being already covered.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::git::Repo;
use crate::rules::Rule;

/// The `svc`-free route to Lucina's decisions on the host.
pub const DEFAULT_DECISIONS_URL: &str = "http://127.0.0.1:8790/api/secretary/decisions";

/// How far back a `(ref, commit)` pair is remembered.
pub const MAX_REPORTED: usize = 50;

/// The rules that are worth asking the owner about, not only telling him.
pub const ESCALATING: [Rule; 2] = [Rule::KeepSecretName, Rule::ApprovalId];

/// What one commit hit on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// `refs/heads/x` or `refs/tags/x`.
    pub reference: String,
    pub commit: String,
    pub rules: Vec<Rule>,
    pub hits: usize,
}

impl Finding {
    /// `refs/heads/leaky` and `refs/tags/v1` shown as their own name.
    pub fn short_ref(&self) -> &str {
        self.reference
            .strip_prefix("refs/heads/")
            .or_else(|| self.reference.strip_prefix("refs/tags/"))
            .unwrap_or(&self.reference)
    }

    pub fn short_commit(&self) -> String {
        self.commit.chars().take(12).collect()
    }

    pub fn escalates(&self) -> bool {
        self.rules.iter().any(|r| ESCALATING.contains(r))
    }

    /// The one timeline line. Names the where and the what, never the content.
    pub fn timeline_text(&self) -> String {
        let rules: Vec<&str> = self.rules.iter().map(Rule::as_str).collect();
        format!(
            "Session data on GitHub: {} adds {} ({} line(s), commit {}). \
             The check reports the rule and not the text, so nothing of it is quoted here.",
            self.short_ref(),
            rules.join(", "),
            self.hits,
            self.short_commit(),
        )
    }

    /// The timeline item, in the owner store's shape. `meta.via` is what keeps it
    /// off his phone; see the module header.
    pub fn timeline_item(&self, now_ms: i64) -> Value {
        json!({
            "id": timeline_id(now_ms),
            "ts": iso_ms(now_ms),
            "channel": "other",
            "role": "lucina",
            "text": self.timeline_text(),
            "meta": {"kind": "watch", "via": "session-data-guard"},
        })
    }

    /// The decision card body (`docs/design/decisions-api.md`).
    pub fn decision_body(&self) -> Value {
        let rules: Vec<&str> = self.rules.iter().map(Rule::as_str).collect();
        json!({
            "question": format!(
                "Session data reached GitHub: {} on {} (commit {}). Clear it now?",
                rules.join(", "),
                self.short_ref(),
                self.short_commit(),
            ),
            "options": [
                "Revoke what it is and rewrite the branch out of the repository",
                "Not mine: leave the commit and close this",
            ],
            "reversible": false,
            "impact": "high",
            "urgency": "high",
            "topic": "session-data-guard",
            "asking_session": "session-data-guard watch",
            "context": format!(
                "The repository is public. The rules that fired: {}. {} line(s) matched on \
                 commit {} of {}. This card names the check only: no path and no matched \
                 text is quoted, by design.",
                rules.join(", "),
                self.hits,
                self.short_commit(),
                self.reference,
            ),
        })
    }
}

/// Where a tick sends what it found, and with what credentials.
#[derive(Debug, Clone)]
pub struct Config {
    pub repo: PathBuf,
    pub state: PathBuf,
    /// The owner's timeline file. `LUCINA_DATA_DIR/timeline.jsonl` unless given.
    pub timeline_file: Option<PathBuf>,
    pub decisions_url: Option<String>,
    /// `SECRETARY_API_TOKEN_FILE`: a path, read on every call and never printed.
    pub token_file: Option<PathBuf>,
    /// `SECRETARY_API_TOKEN`, for a host that hands the value over instead.
    pub token: Option<String>,
}

impl Config {
    /// From the environment, through a lookup so a test can hand its own values.
    ///
    /// The names are the ones nezopt services already use: `LUCINA_DATA_DIR`
    /// (the owner data directory, `deploy/lucina-presence.env.example`),
    /// `SECRETARY_API_TOKEN_FILE` / `SECRETARY_API_TOKEN` (the Secretary API
    /// bearer, as `crates/lucina-memo/src/prompter/mod.rs:57` reads it). No new
    /// credential: the guard asks for the one lucina-rs already answers.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String> + Copy) -> Self {
        let non_empty =
            |v: Option<String>| v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        Self {
            repo: PathBuf::from("."),
            state: PathBuf::from("session-data-guard-state.json"),
            timeline_file: non_empty(get("SESSION_DATA_GUARD_TIMELINE_FILE"))
                .map(PathBuf::from)
                .or_else(|| {
                    non_empty(get("LUCINA_DATA_DIR")).map(|d| Path::new(&d).join("timeline.jsonl"))
                }),
            decisions_url: non_empty(get("SESSION_DATA_GUARD_DECISIONS_URL"))
                .or_else(|| Some(DEFAULT_DECISIONS_URL.to_owned())),
            token_file: non_empty(get("SECRETARY_API_TOKEN_FILE")).map(PathBuf::from),
            token: non_empty(get("SECRETARY_API_TOKEN")),
        }
    }

    pub fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }
}

/// What a tick has already seen, so a report is made once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// Format version, so a later change can read an old file or refuse it.
    pub version: u32,
    /// The head last scanned for each ref.
    pub heads: BTreeMap<String, String>,
    /// The commits already reported for each ref.
    pub reported: BTreeMap<String, Vec<String>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: State::VERSION,
            heads: BTreeMap::new(),
            reported: BTreeMap::new(),
        }
    }
}

impl State {
    pub const VERSION: u32 = 1;

    pub fn load(path: &Path) -> Result<State> {
        match std::fs::read_to_string(path) {
            Ok(raw) => {
                let s: State = serde_json::from_str(&raw)
                    .context("state file is not session-data-guard JSON")?;
                if s.version != State::VERSION {
                    bail!("state file version {} is not {}", s.version, State::VERSION);
                }
                Ok(s)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(anyhow::Error::new(e).context("reading the state file")),
        }
    }

    /// Written as one file, renamed into place: a tick killed halfway leaves the old
    /// state readable rather than a truncated one.
    pub fn save(&self, path: &Path) -> Result<()> {
        let raw = serde_json::to_string_pretty(self).context("writing the state")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        {
            let mut f = std::fs::File::create(&tmp)
                .with_context(|| format!("creating {}", tmp.display()))?;
            f.write_all(format!("{raw}\n").as_bytes())?;
            f.flush()?;
        }
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    }

    pub fn was_reported(&self, reference: &str, commit: &str) -> bool {
        self.reported
            .get(reference)
            .is_some_and(|v| v.iter().any(|c| c == commit))
    }

    fn mark_reported(&mut self, reference: &str, commit: &str) {
        let v = self.reported.entry(reference.to_owned()).or_default();
        if !v.iter().any(|c| c == commit) {
            v.push(commit.to_owned());
        }
        while v.len() > MAX_REPORTED {
            v.remove(0);
        }
    }

    /// Refs the remote no longer has.
    pub fn drop_gone(&mut self, alive: &[(String, String)]) {
        let has = |r: &String| alive.iter().any(|(x, _)| x == r);
        self.heads.retain(|r, _| has(r));
        self.reported.retain(|r, _| has(r));
    }
}

/// One pass: fetch, scan what is new, report it, save. The findings, so the caller
/// can say with its exit code that something was hit.
pub fn tick(cfg: &Config, state: &mut State) -> Result<Vec<Finding>> {
    let repo = Repo::new(&cfg.repo);
    let mut findings = Vec::new();
    let refs = repo.ls_remote()?;
    for (reference, head) in &refs {
        if !head_is_new(state, reference, head) {
            continue;
        }
        let previous = state
            .heads
            .get(reference)
            .filter(|p| seen(&repo, p.as_str()))
            .cloned();
        // Only a ref the state has already scanned has covered anything for this one,
        // so those are the tips the new commits are looked for outside of. It includes
        // the refs scanned earlier in this same tick, which is what makes a commit
        // that sits on a branch and its tag a single report.
        let others: Vec<String> = state
            .heads
            .iter()
            .filter(|(o, _)| o.as_str() != reference.as_str())
            .map(|(_, s)| s.clone())
            .filter(|s| seen(&repo, s))
            .collect();
        for commit in repo.new_commits(head, previous.as_deref(), &others)? {
            if state.was_reported(reference, &commit) {
                continue;
            }
            let hits = repo.commit_hits(&commit)?;
            if hits.is_empty() {
                continue;
            }
            findings.push(finding_of(reference.clone(), commit, &hits));
        }
        state.heads.insert(reference.clone(), head.clone());
    }
    state.drop_gone(&refs);
    Ok(findings)
}

fn head_is_new(state: &State, reference: &str, head: &str) -> bool {
    state.heads.get(reference).map(String::as_str) != Some(head)
}

/// A sha the local repository actually has, so a state file from a rewritten
/// history does not fail the tick.
fn seen(repo: &Repo, sha: &str) -> bool {
    !sha.is_empty() && repo.git_has_object(&format!("{sha}^{{commit}}"))
}

fn finding_of(reference: String, commit: String, hits: &[crate::rules::Hit]) -> Finding {
    let mut rules: Vec<Rule> = hits.iter().map(|h| h.rule).collect();
    rules.sort();
    rules.dedup();
    Finding {
        reference,
        commit,
        rules,
        hits: hits.len(),
    }
}

/// Send what a tick found and record it.
pub fn report_findings(cfg: &Config, state: &mut State, findings: &[Finding]) -> Result<()> {
    let Some(timeline) = &cfg.timeline_file else {
        bail!("no timeline to write to: set LUCINA_DATA_DIR or SESSION_DATA_GUARD_TIMELINE_FILE");
    };
    for f in findings {
        append_timeline(timeline, &f.timeline_item(now_ms()))
            .with_context(|| format!("appending to {}", timeline.display()))?;
        state.mark_reported(&f.reference, &f.commit);
        if f.escalates() {
            if let Err(e) = raise_decision(cfg, f) {
                // The timeline line is already written: a card that could not be
                // raised is said about, and does not lose the record.
                eprintln!(
                    "session-data-guard: the decision card for {} was not raised: {e}",
                    f.short_commit()
                );
            }
        }
    }
    Ok(())
}

/// `O_APPEND`, one write per line: the store reads what other writers add.
pub fn append_timeline(path: &Path, item: &Value) -> Result<()> {
    let raw = serde_json::to_string(item)?;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)?;
    f.write_all(format!("{raw}\n").as_bytes())?;
    f.flush()?;
    Ok(())
}

fn raise_decision(cfg: &Config, f: &Finding) -> Result<()> {
    let Some(url) = &cfg.decisions_url else {
        bail!("no decisions route is configured");
    };
    let Some(token) = api_token(cfg) else {
        bail!("no SECRETARY_API_TOKEN for the decisions route");
    };
    let body = f.decision_body();
    let res = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()?
        .post(url)
        .bearer_auth(token)
        .json(&body)
        .send()
        .context("posting the decision")?;
    if !res.status().is_success() {
        bail!("the decisions route answered {}", res.status());
    }
    Ok(())
}

/// The Secretary API bearer, read when it is needed and never printed.
fn api_token(cfg: &Config) -> Option<String> {
    let from_file = || {
        let path = cfg.token_file.as_ref()?;
        std::fs::read_to_string(path)
            .ok()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
    };
    from_file().or_else(|| cfg.token.clone())
}

/// The whole watch: fetch, tick, report, save. The count of commits that hit.
pub fn run(cfg: &Config) -> Result<usize> {
    let repo = Repo::new(&cfg.repo);
    repo.fetch_prune()?;
    let mut state = State::load(&cfg.state)?;
    let findings = tick(cfg, &mut state)?;
    report_findings(cfg, &mut state, &findings)?;
    state.save(&cfg.state)?;
    Ok(findings.len())
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// RFC 3339 with milliseconds, the form the owner's store writes.
pub fn iso_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let (y, mo, d, h, mi, s) = civil_from_epoch(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{millis:03}Z")
}

/// Days to a date, after Howard Hinnant's `civil_from_days`.
fn civil_from_epoch(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let mut days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    days += 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let doe = (days - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        (rem / 60 % 60) as u32,
        (rem % 60) as u32,
    )
}

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A timeline id: 26 Crockford base-32 characters, the time in the first ten and a
/// strictly rising tail after it, as `lucina_store::ulid::new_id` makes them.
pub fn timeline_id(ms: i64) -> String {
    static TAIL: AtomicU64 = AtomicU64::new(0);
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let n = ms as u64
        ^ TAIL
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_mul(0x100_0000_01b3)
        ^ seed;
    let mut out = encode(ms.max(0) as u64, 10);
    out.push_str(&encode(n, 16));
    out
}

fn encode(mut v: u64, len: usize) -> String {
    let mut b = vec![b'0'; len];
    for slot in b.iter_mut().rev() {
        *slot = CROCKFORD[(v % 32) as usize];
        v /= 32;
    }
    String::from_utf8(b).expect("ascii")
}

/// Is a timeline id of ours in the store's form?
pub fn is_timeline_id(s: &str) -> bool {
    s.len() == 26
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b.is_ascii_uppercase() && !b"ILOU".contains(&b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding() -> Finding {
        Finding {
            reference: "refs/heads/leaky".into(),
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            rules: vec![Rule::KeepSecretName],
            hits: 3,
        }
    }

    #[test]
    fn a_finding_names_the_ref_commit_and_rule_only() {
        let f = finding();
        assert_eq!(f.short_ref(), "leaky");
        assert_eq!(f.short_commit(), "0123456789ab");
        assert!(f.escalates());
        let text = f.timeline_text();
        assert!(
            text.contains("leaky")
                && text.contains("keep_secret_name")
                && text.contains("0123456789ab")
        );
        assert!(!text.contains("tools/"), "no path: {text}");
    }

    #[test]
    fn the_timeline_item_is_quiet_by_the_rule_that_voids_a_push() {
        let item = finding().timeline_item(1_764_921_600_000);
        assert_eq!(item["role"], "lucina");
        assert_eq!(item["channel"], "other");
        // `agent_chat` in notify/ingest.rs: a non-empty `via` makes no notification.
        assert_eq!(item["meta"]["via"], "session-data-guard");
        assert!(is_timeline_id(item["id"].as_str().unwrap()));
        assert_eq!(item["ts"], "2025-12-05T08:00:00.000Z");
    }

    #[test]
    fn a_secret_ref_hit_says_so_but_does_not_escalate() {
        let mut f = finding();
        f.rules = vec![Rule::SecretRef, Rule::EmailInTools];
        assert!(!f.escalates());
        assert!(f.timeline_text().contains("secret_ref, email_in_tools"));
    }

    #[test]
    fn the_decision_card_carries_the_shape_the_route_wants() {
        let b = finding().decision_body();
        let options = b["options"].as_array().unwrap();
        assert!((2..=6).contains(&options.len()));
        assert!(options
            .iter()
            .all(|o| o.as_str().unwrap().chars().count() <= 200));
        assert_eq!(b["impact"], "high");
        assert_eq!(b["reversible"], false);
        assert!(b["question"].as_str().unwrap().chars().count() <= 2000);
    }

    #[test]
    fn ids_do_not_repeat_and_dates_agree_with_the_store() {
        let a = timeline_id(1_764_921_600_000);
        let b = timeline_id(1_764_921_600_000);
        assert_ne!(a, b);
        assert!(is_timeline_id(&a) && is_timeline_id(&b));
        assert_eq!(iso_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_ms(1_764_921_600_000), "2025-12-05T08:00:00.000Z");
    }

    #[test]
    fn state_round_trips_and_drops_a_pruned_ref() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("state.json");
        let mut s = State::default();
        s.heads.insert("refs/heads/a".into(), "1".into());
        s.heads.insert("refs/heads/gone".into(), "2".into());
        s.reported
            .insert("refs/heads/gone".into(), vec!["2".into()]);
        s.save(&p).unwrap();
        let mut back = State::load(&p).unwrap();
        assert_eq!(back, s);
        back.drop_gone(&[("refs/heads/a".to_string(), "1".to_string())]);
        assert!(!back.heads.contains_key("refs/heads/gone"));
        assert!(!back.reported.contains_key("refs/heads/gone"));
    }

    #[test]
    fn reported_pairs_are_recorded_once_and_kept_bounded() {
        let mut s = State::default();
        for i in 0..(MAX_REPORTED + 20) {
            s.mark_reported("refs/heads/a", &format!("c{i}"));
        }
        assert_eq!(
            s.reported["refs/heads/a"].len(),
            MAX_REPORTED,
            "the record stays bounded"
        );
        assert!(s.was_reported("refs/heads/a", &format!("c{}", MAX_REPORTED + 19)));
        assert!(
            !s.was_reported("refs/heads/a", "c0"),
            "the oldest fell off the front"
        );
        // The same pair twice does not grow it.
        let before = s.reported["refs/heads/a"].len();
        s.mark_reported("refs/heads/a", &format!("c{}", MAX_REPORTED + 19));
        assert_eq!(s.reported["refs/heads/a"].len(), before);
    }

    #[test]
    fn a_state_file_of_another_version_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("state.json");
        std::fs::write(&p, r#"{"version":99,"heads":{},"reported":{}}"#).unwrap();
        assert!(State::load(&p).is_err());
    }

    #[test]
    fn config_reads_the_names_nezopt_services_use() {
        let c = Config::from_lookup(|k| match k {
            "LUCINA_DATA_DIR" => Some("/home/nez/Projects/Lucina/data".into()),
            "SECRETARY_API_TOKEN_FILE" => Some("/run/lucina/api".into()),
            _ => None,
        });
        assert_eq!(
            c.timeline_file.unwrap(),
            PathBuf::from("/home/nez/Projects/Lucina/data/timeline.jsonl")
        );
        assert_eq!(c.decisions_url.as_deref(), Some(DEFAULT_DECISIONS_URL));
        assert!(c.token.is_none(), "the value is never read into the config");
    }
}
