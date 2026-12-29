//! Factual answers about new CardTrader/Pokoin expansions in chat, from verified local facts
//! only — the `pokoin-newset upstream` snapshot, the upstream-watch state and the ops record.
//! Never a live check: "are there new expansions?", "har der nye pokoin sæt?",
//! "nuove espansioni cardtrader?".

use std::path::PathBuf;
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use regex::Regex;
use serde_json::Value;

use super::{asked_in_time, Finish, Turn};

pub const ACTION: &str = "expansions";
/// The registry id of the CardTrader expansions upstream (`docs/upstreams.toml`).
pub const UPSTREAM_ID: &str = "cardtrader-expansions";
/// Where the snapshot lives when `LUCINA_UPSTREAM_DATA_DIR` is unset (the registry default).
pub const DEFAULT_DATA_DIR: &str = "/home/nez/Projects/Lucina/data/upstream-watch";

fn re(p: &str) -> Regex {
    Regex::new(&format!("(?i){p}")).expect("expansions turn regex")
}

/// The project the question is about.
fn who() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| re(r"\b(?:card[\s-]?trader|pokoin|poko)\b"))
}

/// The topic: expansions and the words around integrating them. Bare "set" never matches on its
/// own — "sets"/"sæt" only count together with a project word — so "set a reminder" and
/// "set a timer" stay out.
fn what() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        re(
            r"\b(?:expansions?|espansion[ie]|espansioni|udvidelser?|nuovi set|new sets?|sets|s[æe]t|integrat(?:e|es|ed|ing|ion)?|integrer(?:e|er|ing)?|integration|workspace)\b",
        )
    })
}

/// The phrases that match on their own, with no project named.
fn direct() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        re(
            r"\b(?:new expansions?|nuove espansioni|nuovi set|nye (?:udvidelser|s[æe]t)|new card[\s-]?trader|new pokemon sets?|new pokoin sets?)\b",
        )
    })
}

/// A question (or ask) about CardTrader/Pokoin new expansions, in English, Italian or Danish.
/// Weather, shopping, calendar, "set a reminder" and "set a timer" never match.
pub fn matches_question(text: &str) -> bool {
    let t = text.trim();
    (!t.is_empty() && who().is_match(t) && what().is_match(t)) || direct().is_match(t)
}

/// The looser check for the memory context ([`crate::context`]).
pub fn mentions_expansions(text: &str) -> bool {
    matches_question(text)
}

/// The upstream watch data dir: `LUCINA_UPSTREAM_DATA_DIR`, else the registry default.
pub fn data_dir() -> PathBuf {
    crate::decide::cli::setting("LUCINA_UPSTREAM_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_DIR))
}

/// The `pokoin-newset upstream` snapshot, when a check has run on this host.
pub fn load_snapshot() -> Option<Value> {
    let text = std::fs::read_to_string(data_dir().join(format!("{UPSTREAM_ID}.json"))).ok()?;
    serde_json::from_str(&text).ok()
}

/// The upstream-watch state entry: the decision, the chosen option, the workspace, the brief.
fn load_entry() -> Option<lucina_upstream::state::EntryState> {
    lucina_upstream::state::State::load(&data_dir().join("state.json"))
        .ok()?
        .upstream
        .get(UPSTREAM_ID)
        .cloned()
}

fn local(at: &str, tz: Tz) -> String {
    DateTime::parse_from_rfc3339(at)
        .map(|d| d.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|_| at.to_owned())
}

/// One expansion as a line: `- [game] code — name ct_id=id`.
fn set_line(x: &Value) -> String {
    let game = x["game"].as_str().unwrap_or("?");
    let code = x["code"].as_str().unwrap_or("?");
    let name = x["name"].as_str().unwrap_or("?");
    let id = match x["expansion_id"].as_u64() {
        Some(i) => format!(" ct_id={i}"),
        None => String::new(),
    };
    format!("- [{game}] {code} — {name}{id}")
}

/// Per-game counts as they are: every number in the object (`live=12, in_db=11`), whatever the
/// field names the snapshot uses.
fn games_lines(v: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let order = [
        "live",
        "live_count",
        "in_db",
        "db_count",
        "missing",
        "missing_count",
        "new",
        "new_count",
    ];
    let count = |game: &str, c: &Value| -> Option<String> {
        let obj = c.as_object()?;
        let mut parts: Vec<String> = Vec::new();
        for key in order {
            if let Some(n) = obj.get(key).and_then(Value::as_u64) {
                parts.push(format!("{key}={n}"));
            }
        }
        for (k, v) in obj {
            if k == "game_id" || order.contains(&k.as_str()) {
                continue;
            }
            if let Some(n) = v.as_u64() {
                parts.push(format!("{k}={n}"));
            }
        }
        (!parts.is_empty()).then(|| format!("- {game}: {}", parts.join(", ")))
    };
    if let Some(obj) = v.as_object() {
        out.extend(obj.iter().filter_map(|(game, c)| count(game, c)));
    }
    if let Some(arr) = v.as_array() {
        out.extend(arr.iter().filter_map(|x| {
            let game = x["game"].as_str().unwrap_or("?");
            count(game, x)
        }));
    }
    out
}

fn list_lines(a: Option<&Vec<Value>>) -> String {
    let mut out = String::new();
    for x in a.into_iter().flatten() {
        out.push_str(&set_line(x));
        out.push('\n');
    }
    out
}

/// Every verified fact as one knowledge block for the reply (and the fallback when the planner
/// says nothing): the snapshot, the upstream-watch state and the ops records.
pub fn knowledge(
    snapshot: Option<&Value>,
    entry: Option<&lucina_upstream::state::EntryState>,
    ops: &[lucina_ops::SearchItem],
    tz: Tz,
) -> String {
    let mut out = String::new();
    if let Some(s) = snapshot {
        let checked = s["checked_at"].as_str().unwrap_or("");
        out.push_str(
            "CardTrader expansion check (pokoin-newset, verified local snapshot — no live check \
             now):\n",
        );
        if !checked.is_empty() {
            out.push_str(&format!(
                "- Last checked: {} local ({checked} raw)\n",
                local(checked, tz)
            ));
        }
        if let Some(fp) = s["fingerprint"].as_str().filter(|f| !f.is_empty()) {
            out.push_str(&format!("- Fingerprint: {fp}\n"));
        }
        let games = games_lines(&s["games"]);
        if !games.is_empty() {
            out.push_str("- Live sets vs Pokoin DB per game:\n");
            for g in &games {
                out.push_str(&format!("  {g}\n"));
            }
        }
        let new = s["new_since_last_check"]
            .as_array()
            .filter(|a| !a.is_empty());
        if let Some(a) = new {
            out.push_str(&format!("- New since the last check ({}):\n", a.len()));
            out.push_str(&list_lines(Some(a)));
        }
        if let Some(a) = s["recent_missing"].as_array().filter(|a| !a.is_empty()) {
            let label = if s["first_run"].as_bool().unwrap_or(false) {
                "First run; recently missing from Pokoin"
            } else {
                "Recently missing from Pokoin DB"
            };
            out.push_str(&format!("- {label} ({}):\n", a.len()));
            out.push_str(&list_lines(Some(a)));
        }
        let integ = s["needs_integration"].as_array().filter(|a| !a.is_empty());
        if let Some(a) = integ {
            out.push_str(&format!("- Waiting on integration ({}):\n", a.len()));
            for x in a {
                let extra = format!(
                    "{}{}",
                    if x["projected"].as_bool().unwrap_or(false) {
                        " (projected)"
                    } else {
                        ""
                    },
                    match x["has_symbol_file"].as_bool() {
                        Some(true) => " (symbol file ok)",
                        Some(false) => " (no symbol file)",
                        None => "",
                    }
                );
                out.push_str(&format!("{}{extra}\n", set_line(x)));
            }
        }
    }
    if let Some(e) = entry {
        out.push_str("Upstream-watch state:\n");
        if let Some(d) = e.decision_id.as_deref() {
            out.push_str(&format!(
                "- Decision {d}: {}\n",
                e.decision_status.as_deref().unwrap_or("?")
            ));
        }
        if let Some(ch) = e.chosen.as_deref() {
            out.push_str(&format!("- Chosen: {ch}\n"));
        }
        if let Some(w) = e.workspace_id.as_deref() {
            out.push_str(&format!(
                "- Pokoin workspace {w}{}\n",
                e.workspace_cwd
                    .as_deref()
                    .map(|c| format!(" at {c}"))
                    .unwrap_or_default()
            ));
        }
        if let Some(b) = e.brief_path.as_deref() {
            out.push_str(&format!("- Brief: {b}\n"));
        }
    }
    if !ops.is_empty() {
        out.push_str("Ops records (project pokoin, q \"expansions cardtrader\"):\n");
        for i in ops {
            out.push_str(&format!(
                "- {} [{}] {}: {}\n",
                local(&i.at, tz),
                i.kind.as_str(),
                i.project,
                i.title
            ));
            let body: String = i.body.chars().take(400).collect();
            if !body.trim().is_empty() {
                out.push_str(&format!("  {}\n", body.replace('\n', " ")));
            }
        }
    }
    out
}

/// The compact block for the memory context ([`crate::context`]): the last check and what it
/// found, or "" when no check has run.
pub fn context_block(tz: Tz) -> String {
    let Some(s) = load_snapshot() else {
        return String::new();
    };
    let entry = load_entry();
    let mut out = String::from("Pokoin expansions (verified local snapshot; no live check):\n");
    let checked = s["checked_at"].as_str().unwrap_or("");
    if !checked.is_empty() {
        out.push_str(&format!("- Last checked: {}\n", local(checked, tz)));
    }
    let count = |k: &str| s[k].as_array().map_or(0, Vec::len);
    out.push_str(&format!(
        "- New since last check: {}; recently missing: {}; waiting on integration: {}\n",
        count("new_since_last_check"),
        count("recent_missing"),
        count("needs_integration")
    ));
    let highlighted = s["new_since_last_check"]
        .as_array()
        .filter(|a| !a.is_empty())
        .or_else(|| s["recent_missing"].as_array());
    for x in highlighted.into_iter().flatten().take(5).chain(
        s["needs_integration"]
            .as_array()
            .into_iter()
            .flatten()
            .take(5),
    ) {
        out.push_str(&set_line(x));
        out.push('\n');
    }
    if let Some(e) = &entry {
        if let Some(w) = e.workspace_id.as_deref() {
            out.push_str(&format!("- Open Pokoin workspace: {w}\n"));
        }
        if e.pending() {
            out.push_str(&format!(
                "- Open decision: {}\n",
                e.decision_id.as_deref().unwrap_or("?")
            ));
        }
    }
    out
}

pub(super) async fn try_turn(t: &Turn<'_>, memory: &str, _now: DateTime<Utc>) -> Option<Finish> {
    if t.guarded || t.mcp.is_some() || !matches_question(&t.message) {
        return None;
    }
    let st = t.st;
    let tz = st.cfg.time_zone;
    let snapshot = load_snapshot();
    let entry = load_entry();
    let ops = match st.ops.clone() {
        Some(ops) => ops
            .search(lucina_ops::SearchQuery {
                q: "expansions cardtrader".into(),
                project: Some("pokoin".into()),
                limit: Some(5),
                ..Default::default()
            })
            .await
            .map(|r| r.items)
            .unwrap_or_default(),
        None => Vec::new(),
    };
    if snapshot.is_none() && ops.is_empty() {
        let reply = "No CardTrader expansion check has run yet: there is no pokoin-newset \
                     snapshot on this host and no ops record about it. Once the check runs (or \
                     Poko reports a handoff), the new sets will be here.";
        return Some(
            Finish::reply(reply, ACTION).with("[expansions: no snapshot, no records]", None),
        );
    }
    let knowledge = knowledge(snapshot.as_ref(), entry.as_ref(), &ops, tz);
    let extra = [
        t.extra_system.clone(),
        "The owner asked about new CardTrader/Pokoin expansions.".to_owned(),
        "Answer strictly from the verified CardTrader/Pokoin expansion facts in the knowledge \
         block. State the exact last-checked local timestamp, list the specific expansion names, \
         codes, games, and whether they are missing from the Pokoin DB or waiting on integration, \
         and mention any open Poko handoff, pending decision, or Pokoin workspace. Never invent \
         sets, counts, or status."
            .to_owned(),
        "If the knowledge block does not answer the question, say so.".to_owned(),
    ]
    .join(" ");
    // The "no snapshot, no records" answer above needs no model and is given whatever the clock says.
    // This one does: asked under the turn's own clock so a late turn falls to the record's `knowledge`
    // text rather than eating the plan's remaining time (review 5, finding 4; moved off the dispatch by
    // review 6, finding 2).
    let reply = asked_in_time(
        t.turn_left(),
        st.planner.generate_reply(
            &t.input(memory, t.platform_label()),
            &extra,
            &knowledge,
            "reply",
        ),
    )
    .await
    .and_then(|r| r.ok())
    .unwrap_or_default();
    let reply = if reply.trim().is_empty() {
        knowledge
    } else {
        reply
    };
    Some(Finish::reply(reply, ACTION).with(
        format!(
            "[expansions: snapshot {}, ops records {}]",
            snapshot.is_some(),
            ops.len()
        ),
        None,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot() -> Value {
        json!({
            "fingerprint": "abcdef1234567890",
            "checked_at": "2026-12-14T10:00:00Z",
            "first_run": false,
            "games": {"pokemon": {"live": 12, "in_db": 11}},
            "new_since_last_check": [
                {"game": "pokemon", "code": "SV10", "name": "Prismatic Evolutions", "expansion_id": 42}
            ],
            "recent_missing": [],
            "needs_integration": [
                {"game": "one_piece", "code": "OP-09", "name": "A New Era", "expansion_id": 77,
                 "projected": true, "has_symbol_file": false}
            ]
        })
    }

    #[test]
    fn questions_en_it_da() {
        for q in [
            "are there new cardtrader expansions?",
            "any new expansions for pokoin?",
            "should we integrate the new pokoin sets?",
            "poko workspace for the new sets",
            "check the cardtrader expansions",
        ] {
            assert!(matches_question(q), "{q}");
        }
        for q in [
            "nuove espansioni cardtrader?",
            "ci sono nuove espansioni per pokoin?",
            "har der nye cardtrader-udvidelser?",
            "nye pokoin sæt?",
            "bør vi integrere de nye pokoin sets?",
        ] {
            assert!(matches_question(q), "{q}");
        }
        // Direct asks, with no project named.
        for q in [
            "new expansions?",
            "any new pokemon sets?",
            "new pokoin sets today",
            "new cardtrader news?",
            "nuove espansioni",
            "nye udvidelser",
        ] {
            assert!(matches_question(q), "{q}");
        }
    }

    #[test]
    fn unrelated_questions_never_match() {
        for q in [
            "what's the weather tomorrow?",
            "add milk to the shopping list",
            "what's on my calendar today?",
            "set a reminder for the dentist",
            "set a timer for 10 minutes",
            "remind me to set a new reminder",
            "what happened with lucina today?",
            "open the workspace on my mac",
        ] {
            assert!(!matches_question(q), "{q}");
        }
    }

    #[test]
    fn knowledge_has_every_fact_and_timestamp() {
        let tz = "Europe/Copenhagen".parse::<Tz>().unwrap();
        let e = lucina_upstream::state::EntryState {
            decision_id: Some("dc-abc123def456".into()),
            decision_status: Some("pending".into()),
            chosen: Some("port".into()),
            workspace_id: Some("ws-1".into()),
            workspace_cwd: Some("/w/pokoin".into()),
            brief_path: Some("/d/briefs/cardtrader-expansions.md".into()),
            ..Default::default()
        };
        let k = knowledge(Some(&snapshot()), Some(&e), &[], tz);
        // 2026-12-14 is CET (UTC+1): 10:00Z is 11:00 local.
        assert!(k.contains("2026-12-14 11:00 local"), "{k}");
        assert!(k.contains("abcdef1234567890"));
        assert!(k.contains("- pokemon: live=12, in_db=11"));
        assert!(k.contains("[pokemon] SV10 — Prismatic Evolutions ct_id=42"));
        assert!(k.contains("[one_piece] OP-09 — A New Era ct_id=77 (projected) (no symbol file)"));
        assert!(k.contains("Decision dc-abc123def456: pending"));
        assert!(k.contains("Chosen: port"));
        assert!(k.contains("Pokoin workspace ws-1 at /w/pokoin"));
        assert!(k.contains("Brief: /d/briefs/cardtrader-expansions.md"));

        let first_run = json!({
            "fingerprint": "ff",
            "checked_at": "2026-12-14T10:00:00Z",
            "first_run": true,
            "recent_missing": [{"game": "yugioh", "code": "LEG", "name": "Legacy", "expansion_id": 5}],
            "needs_integration": []
        });
        let k = knowledge(Some(&first_run), None, &[], tz);
        assert!(k.contains("First run; recently missing from Pokoin (1)"));
        assert!(k.contains("[yugioh] LEG — Legacy ct_id=5"));

        let empty = knowledge(None, None, &[], tz);
        assert!(empty.is_empty());
    }

    #[test]
    fn games_from_an_array_and_missing_fields() {
        let v = json!([{"game": "magic", "live": 3, "in_db": 3}]);
        assert_eq!(games_lines(&v), vec!["- magic: live=3, in_db=3".to_owned()]);
        let x = json!({"game": "riftbound"});
        assert_eq!(set_line(&x), "- [riftbound] ? — ?");
    }
}
