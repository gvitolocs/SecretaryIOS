//! Juno's tools on the JSON planner (the live default), for every owner turn
//! (Juno's Chat, the iPhone, web, Mac, S20; not guarded, consult or shared-content turns)
//! once a Juno device has polled since Lucina started. In tools mode they are
//! in her registry like every other tool; the JSON planner does not know them, so:
//!
//! - a pending `juno_*` action (`delete_file`, `write_file` with `overwrite`,
//!   `wifi_connect`) is settled by this turn: yes runs it, no drops it;
//! - otherwise Jev's first-tool guess over her owner registry decides: when it
//!   names a `juno_*` tool, a tool loop (at most [`MAX_ROUNDS`]) runs with the
//!   Juno tools. In a Juno Chat session, or right after a turn that used them
//!   ([`PREVIOUS_WINDOW`]), Jev's top `juno_*` choice runs at any confidence,
//!   and any other top tool of her owner registry (not "none") runs the loop
//!   with the Juno tools plus that one (`notes`), so she can pick the right one;
//!   elsewhere a `juno_*` choice from `LUCINA_JEV_TOOL_MIN`. The loop's system
//!   text lists the laptop's tools and intents from its last answers. Jev's state holds facts only: the
//!   device and the previous turn's juno_* calls and how it ended. The one message
//!   match is [`wants_browser`] (LucinaNet by name, or Juno with a page or a
//!   browser word): it starts the loop whatever Jev guessed. Without Jev the
//!   turn goes on as itself, and with no Juno device ever seen Jev is not asked at all.
//! - an MCP turn of one of the owner's own apps whose prefix says `allow=juno_browser` runs the
//!   loop with `juno_browser` alone (no Jev, no pending actions, no laptop lists). An offline laptop's error
//!   reaches her through the tool, and she says so.
//! - when no loop runs in such a session, the JSON planner's system text
//!   (`TURN_SYSTEM`) gets [`JUNO_SYSTEM`] and [`NO_TOOL_RULE`]: no narrated actions.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use lucina_intent::mcp;
use lucina_llm::Message;
use lucina_store::timeline::NewItem;
use lucina_tools::agent::{self, AgentConfig, AgentOutcome, ToolRecord};
use lucina_tools::carry;
use lucina_tools::pending::{classify_reply, Reply};
use lucina_tools::tools::juno::{device_of_session, fetch_lists, known_lists, BROWSER, NAMES};
use lucina_tools::{Ctx, Origin, Registry};

use super::{asked_in_time, effects_to_finish, Finish, Turn, JUNO_SYSTEM};
use crate::api::{PLATFORM_LABEL, USER_LABEL};
use crate::jev_route::TopTool;
use crate::planner::TurnInput;
use crate::prompts::Prompts;

const GUIDE: &str = "You have Juno's tools: juno_tools lists what the laptop can do now, juno_screenshot shows its screen, juno_call runs one driver tool (apps, input, files, status, settings), juno_bash one shell command and juno_events reads what the laptop reported. juno_browser is LucinaNet, her own browser on Juno, signed in to HER accounts: open the page, read or find, then click or type by element id; a password field is never typed by you. A call that answers \"waiting on decision <id>\" has not run: tell the owner it waits for his Go. Report what the tools actually returned; never invent the laptop's state. If Juno is offline, say so.";

/// Jev's guess may take at most this long.
const ROUTE_BUDGET: Duration = Duration::from_secs(4);

/// Model calls of one Juno tool loop.
const MAX_ROUNDS: usize = 16;

/// Fetching the laptop's tool and intent lists at the loop's start takes at most this long.
const LISTS_BUDGET: Duration = Duration::from_secs(8);

/// After the laptop's lists in the loop's system text.
const LISTS_NOTE: &str = "The laptop's tools and intents are listed above; call juno_tools or intents only if you need a schema that is not shown.";

/// The planner path's rule in a Juno session (or after a juno_* turn) when no tool loop ran.
pub const NO_TOOL_RULE: &str = "No tool ran in this turn. Do not say you are doing, sending, opening, creating or playing anything now or next; say plainly that nothing was done yet and what you need (for example a go-ahead).";

/// A previous turn with juno_* calls counts for this long.
const PREVIOUS_WINDOW: chrono::Duration = chrono::Duration::minutes(15);

/// The loop guide of an MCP turn that may use LucinaNet only.
const GUIDE_BROWSER_ONLY: &str = "You have one tool on Juno, the owner's laptop: juno_browser, LucinaNet, Lucina's OWN browser, signed in to HER accounts, not Giuseppe's. Open the page first (op open), then read or find, then click or type by element id from the tree. A password, one-time-code or card field is never typed by you. A call that answers \"waiting on decision <id>\" has not run: say it waits for the owner's Go. Report what the tool actually returned; never invent the page. If Juno is offline, say so.";

/// Jev's device fact for a Juno Chat session.
const DEVICE_FACT: &str = "the owner wrote this in Juno's Chat, on his laptop Juno";

/// The last round's note when the loop is about to end at [`MAX_ROUNDS`].
const ROUND_LIMIT_NOTE: &str = "This is the last step of this turn: no more juno_* calls can run now. Tell the owner plainly which of his requests the juno_* calls above did, and which have not been done yet.";

/// The juno_* calls of a session's last Lucina turn that had any.
#[derive(Debug, Clone, PartialEq)]
struct Previous {
    at: DateTime<Utc>,
    /// (tool, ok) in call order.
    calls: Vec<(String, bool)>,
    /// "finished", "round limit", "time limit" or "failed".
    ended: &'static str,
}

static PREVIOUS: LazyLock<Mutex<HashMap<String, Previous>>> = LazyLock::new(Default::default);

/// The session's previous turn, when it used juno_* tools in the last [`PREVIOUS_WINDOW`].
fn previous(session: &str, now: DateTime<Utc>) -> Option<Previous> {
    let map = PREVIOUS.lock().unwrap_or_else(|e| e.into_inner());
    map.get(session)
        .filter(|p| now - p.at <= PREVIOUS_WINDOW)
        .cloned()
}

/// Remember this turn's juno_* calls (`None` or no calls: this turn had none).
fn remember(session: &str, turn: Option<Previous>, now: DateTime<Utc>) {
    let mut map = PREVIOUS.lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, p| now - p.at <= PREVIOUS_WINDOW);
    match turn.filter(|p| !p.calls.is_empty()) {
        Some(p) => {
            map.insert(session.to_owned(), p);
        }
        None => {
            map.remove(session);
            // The carried loop never outlives this record (juno-lucina-tools' rule).
            carry::forget(session);
        }
    }
}

/// The facts joining the message in Jev's state: nothing guessed, no hints.
fn facts(juno_session: bool, previous: Option<&Previous>) -> Value {
    let mut f = serde_json::Map::new();
    if juno_session {
        f.insert("device".into(), Value::from(DEVICE_FACT));
    }
    if let Some(p) = previous {
        let calls: Vec<Value> = p
            .calls
            .iter()
            .map(|(tool, ok)| json!({"tool": tool, "result": if *ok { "ok" } else { "error" }}))
            .collect();
        f.insert("previous_turn_tools".into(), Value::Array(calls));
        f.insert("previous_turn_ended".into(), Value::from(p.ended));
    }
    Value::Object(f)
}

/// The Juno loop Jev's top choice starts.
#[derive(Debug, Clone, PartialEq)]
enum Choice {
    /// The juno_* tools.
    Juno,
    /// The juno_* tools and this tool of her owner registry.
    JunoWith(String),
}

/// Does Jev's top choice start the Juno loop? `open`: a Juno session, or a
/// previous juno_* turn; then any confidence will do, and any other tool of
/// `tools` (not "none") joins the juno_* ones.
fn runs(
    top: Option<(&str, f64)>,
    open: bool,
    min: f64,
    tools: &[(String, String)],
) -> Option<Choice> {
    let (tool, c) = top?;
    if wants_juno(Some(tool)) {
        return (open || c >= min).then_some(Choice::Juno);
    }
    (open && tools.iter().any(|(n, _)| n == tool)).then(|| Choice::JunoWith(tool.to_owned()))
}

/// Ask Jev (with the facts) and decide whether, and with what, the Juno loop runs.
async fn route(
    router: &dyn TopTool,
    message: &str,
    juno_session: bool,
    previous: Option<&Previous>,
    tools: &[(String, String)],
) -> Option<Choice> {
    let top = tokio::time::timeout(
        ROUTE_BUDGET,
        router.first_tool_with(message, facts(juno_session, previous), tools),
    )
    .await
    .ok()
    .flatten();
    let open = juno_session || previous.is_some();
    runs(
        top.as_ref().map(|(t, c)| (t.as_str(), *c)),
        open,
        crate::jev_route::tool_min(),
        tools,
    )
}

/// The planner path's system text for a session in the Juno window: a Juno
/// Chat session or one whose last turn used juno_* tools (call before
/// [`try_turn`], which closes the window when no loop runs). `None` elsewhere.
pub(super) fn planner_system(session: &str) -> Option<String> {
    if device_of_session(session).is_some() {
        return Some(format!("{JUNO_SYSTEM} {NO_TOOL_RULE}"));
    }
    previous(session, Utc::now()).map(|_| NO_TOOL_RULE.to_owned())
}

/// The loop's extra system text: the Juno fact, the guide, and the laptop's
/// lists from its last answers, when known.
fn loop_extra(fact: &str, lists: Option<&str>) -> String {
    match lists {
        Some(l) => format!("{fact} {GUIDE}\n\n{l}\n\n{LISTS_NOTE}"),
        None => format!("{fact} {GUIDE}"),
    }
}

/// The loop's config: [`MAX_ROUNDS`], and the cap's note on the last round.
fn loop_config(deadline: Duration) -> AgentConfig {
    AgentConfig {
        deadline,
        max_rounds: MAX_ROUNDS,
        last_round_note: Some(ROUND_LIMIT_NOTE.to_owned()),
        ..AgentConfig::default()
    }
}

fn ended(stop: agent::Stop) -> &'static str {
    match stop {
        agent::Stop::Answered => "finished",
        agent::Stop::MaxRounds => "round limit",
        agent::Stop::Deadline => "time limit",
    }
}

/// Which Juno tools a loop holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopSet {
    /// Every `juno_*` tool of her owner registry.
    All,
    /// `juno_browser` alone.
    BrowserOnly,
}

/// Who started the turn, as far as the Juno tools care.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asker {
    /// The owner's own message.
    Owner,
    /// An MCP caller; `trusted`: one of the owner's own apps on a trusted relay (not an agent,
    /// not a guarded relay); `allows_browser`: its prefix says `allow=juno_browser`.
    Mcp { trusted: bool, allows_browser: bool },
    /// A shared file or page: its content is untrusted.
    Shared,
    /// Any other guarded turn (a channel that is not the owner's).
    Guarded,
}

/// The Juno tools a turn's loop may hold (`None`: no Juno loop). The owner: all of them; a
/// trusted owner-delegate MCP client that was allowed `juno_browser`: that one; everybody else: none.
fn loop_for(asker: &Asker) -> Option<LoopSet> {
    match asker {
        Asker::Owner => Some(LoopSet::All),
        Asker::Mcp {
            trusted: true,
            allows_browser: true,
        } => Some(LoopSet::BrowserOnly),
        Asker::Mcp { .. } | Asker::Shared | Asker::Guarded => None,
    }
}

fn asker_of(t: &Turn<'_>) -> Asker {
    asker_for(
        t.share.is_container(),
        t.mcp.as_ref().map(|m| m.allows(BROWSER)),
        t.guarded,
        t.consult,
    )
}

/// Who is asking: `share`, a shared-content turn; `mcp`, an MCP caller (and whether its prefix
/// allows `juno_browser`); `guarded` and `consult`, the turn's own flags. An MCP caller is trusted
/// only when the turn is neither guarded nor a consultation (an owner-delegate client on a trusted relay).
fn asker_for(share: bool, mcp: Option<bool>, guarded: bool, consult: bool) -> Asker {
    if share {
        Asker::Shared
    } else if let Some(allows_browser) = mcp {
        Asker::Mcp {
            trusted: !guarded && !consult,
            allows_browser,
        }
    } else if guarded || consult {
        Asker::Guarded
    } else {
        Asker::Owner
    }
}

/// A pending `juno_*` action is settled by this turn's yes or no only in the owner's own loop;
/// an MCP caller never settles (or runs) one.
fn settles_pending(set: LoopSet, tool: &str) -> bool {
    set == LoopSet::All && NAMES.contains(&tool)
}

/// The Juno tools of `owner` for `set` (`None`: one is missing). A tool list from before
/// `juno_browser` keeps the five it had.
fn registry_for(owner: &Registry, set: LoopSet) -> Option<Registry> {
    let mut reg = Registry::new();
    match set {
        LoopSet::All => {
            for n in NAMES {
                match owner.get(n) {
                    Some(tool) => reg.register(tool.clone()).ok()?,
                    None if *n == BROWSER => {}
                    None => return None,
                }
            }
        }
        LoopSet::BrowserOnly => reg.register(owner.get(BROWSER)?.clone()).ok()?,
    }
    Some(reg)
}

/// Lower-case `message` has `word` with no letter or digit right before or after it.
fn has_word(h: &str, word: &str) -> bool {
    let alnum = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    h.match_indices(word).any(|(i, _)| {
        !alnum(h[..i].chars().next_back()) && !alnum(h[i + word.len()..].chars().next())
    })
}

/// A web address in `h` (lower case): a scheme, `www.`, or a name with a known top-level domain.
fn has_url(h: &str) -> bool {
    const TLDS: &[&str] = &[
        "com", "org", "net", "dk", "it", "io", "app", "dev", "edu", "gov", "co", "uk", "de", "se",
        "no", "fr", "nl", "eu", "info", "ai",
    ];
    h.contains("http://")
        || h.contains("https://")
        || h.contains("www.")
        || h.split(|c: char| c.is_whitespace() || "\"'()<>,;!?".contains(c))
            .map(|w| w.trim_end_matches('.'))
            .any(|w| {
                let host = w.split(['/', '?', '#']).next().unwrap_or("");
                host.rsplit_once('.').is_some_and(|(name, tld)| {
                    !name.is_empty()
                        && !name.contains('@')
                        && TLDS.contains(&tld)
                        && name
                            .chars()
                            .all(|c| c.is_alphanumeric() || c == '-' || c == '.')
                })
            })
}

/// Does the message ask for a web page on Juno? LucinaNet by name, or Juno together with a web
/// address or a browser word (English, Danish, Italian).
pub(super) fn wants_browser(message: &str) -> bool {
    const BROWSER_WORDS: &[&str] = &[
        // English
        "open",
        "page",
        "site",
        "browser",
        "website",
        "sign up",
        "signup",
        "log in",
        "login",
        "sign in",
        "web",
        // Danish
        "åbn",
        "åbne",
        "siden",
        "hjemmeside",
        "hjemmesiden",
        "websted",
        "log ind",
        "opret konto",
        "tilmeld",
        // Italian
        "apri",
        "aprire",
        "pagina",
        "sito",
        "registrati",
        "iscriviti",
        "accedi",
    ];
    let h = message.to_lowercase();
    if ["lucinanet", "lucina net", "lucina-net"]
        .iter()
        .any(|n| has_word(&h, n))
    {
        return true;
    }
    has_word(&h, "juno") && (has_url(&h) || BROWSER_WORDS.iter().any(|w| has_word(&h, w)))
}

/// The Juno loop a browser message starts whatever Jev guessed (it holds `juno_browser` with the rest).
fn forced_choice(message: &str) -> Option<Choice> {
    wants_browser(message).then_some(Choice::Juno)
}

/// The Juno tools of `owner`, her owner registry (`None`: off), and `with` when it has it.
fn registry(owner: &Registry, with: Option<&str>) -> Option<Registry> {
    let mut reg = registry_for(owner, LoopSet::All)?;
    if let Some(tool) = with.and_then(|w| owner.get(w)) {
        reg.register(tool.clone()).ok()?;
    }
    Some(reg)
}

/// Jev's first tool is one of Juno's.
fn wants_juno(first: Option<&str>) -> bool {
    first.is_some_and(|t| NAMES.contains(&t))
}

fn record_tool(t: &Turn<'_>, r: &ToolRecord) {
    t.st.timeline_for(&t.session).record(NewItem {
        channel: t.channel.clone(),
        role: "lucina".into(),
        text: format!("🔧 {} → {}", r.summary, if r.ok { "ok" } else { "error" }),
        meta: Some(super::tool_meta(&t.agent_mark(), r)),
        ..Default::default()
    });
}

pub(super) async fn try_turn(t: &Turn<'_>, memory: &str) -> Option<Finish> {
    let st = t.st;
    let set = loop_for(&asker_of(t))?;
    if !st.juno.ever_seen() {
        return None;
    }
    let reg = registry_for(&st.registry, set)?;
    let now = Utc::now();
    let browser_only = set == LoopSet::BrowserOnly;
    // A pending laptop action is the owner's to settle, never an MCP caller's.
    if let Some(p) = st
        .pending
        .current(&t.session, now)
        .filter(|p| settles_pending(set, &p.tool))
    {
        match classify_reply(&t.message) {
            Reply::Yes => {
                let action = st.pending.take(&p.id)?;
                let ctx = Ctx::new(st.tool_env.clone(), &t.channel, &t.session).confirmed();
                let started = std::time::Instant::now();
                let (ok, output, summary) = agent::execute(
                    &reg,
                    &action.tool,
                    action.args.clone(),
                    &ctx,
                    agent::PER_TOOL_TIMEOUT,
                )
                .await;
                remember(
                    &t.session,
                    Some(Previous {
                        at: now,
                        calls: vec![(action.tool.clone(), ok)],
                        ended: "finished",
                    }),
                    now,
                );
                record_tool(
                    t,
                    &ToolRecord {
                        call_id: action.id.clone(),
                        name: action.tool.clone(),
                        args: action.args,
                        ok,
                        output: output.clone(),
                        summary: summary.clone(),
                        pending: None,
                        ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    },
                );
                let result = format!("The owner confirmed \"{summary}\" and it has now run (ok: {ok}). Result: {output}");
                let input = TurnInput {
                    user_text: &t.message,
                    memory,
                    user_label: USER_LABEL,
                    platform: PLATFORM_LABEL,
                    device: "",
                };
                // The relay of what the confirmed action did is one of the turn's model calls, so it
                // gets what the turn has left and not a 90 s attempt of its own (review 4, finding 2);
                // a miss is the fixed sentence this arm already fell back to.
                let reply = asked_in_time(
                    t.turn_left(),
                    st.planner.generate_skill_reply(&input, "Juno", &result, "Tell the owner what happened on his laptop in one or two sentences, in English (Danish when he writes Danish; never Italian)."),
                )
                .await
                .and_then(|r| r.ok())
                .unwrap_or_else(|| if ok { format!("Done: {summary}.") } else { format!("That did not work: {summary}.") });
                return Some(effects_to_finish(&ctx.effects(), reply));
            }
            Reply::No => {
                st.pending.take(&p.id);
                return Some(Finish::reply(
                    format!("OK, not done: {}.", p.summary),
                    "reply",
                ));
            }
            Reply::Other => {}
        }
    }
    // The MCP caller's `allow=juno_browser` is the choice; a message that names LucinaNet (or Juno
    // with a page) runs the loop whatever Jev guessed; otherwise Jev's first tool decides.
    let forced = if browser_only {
        Some(Choice::Juno)
    } else {
        forced_choice(&t.message)
    };
    let choice = match forced {
        Some(c) => c,
        None => {
            let router: Arc<dyn TopTool> = crate::jev_route::top_tool_router()?;
            let tools: Vec<(String, String)> = st
                .registry
                .specs()
                .into_iter()
                .map(|s| (s.function.name, s.function.description))
                .collect();
            let juno_session = device_of_session(&t.session).is_some();
            let prev = previous(&t.session, now);
            let Some(choice) = route(
                router.as_ref(),
                &t.message,
                juno_session,
                prev.as_ref(),
                &tools,
            )
            .await
            else {
                remember(&t.session, None, now);
                return None;
            };
            choice
        }
    };
    let reg = match &choice {
        Choice::Juno => reg,
        Choice::JunoWith(tool) => registry(&st.registry, Some(tool))?,
    };
    let (ctx, extra) = if browser_only {
        // An MCP turn of one of the owner's own apps: LucinaNet alone, no laptop lists.
        let ctx = Ctx::new(st.tool_env.clone(), &t.channel, &t.session).with_origin(Origin::Mcp);
        let note = t.mcp.as_ref().map(mcp::note_trusted).unwrap_or_default();
        (
            ctx,
            crate::capabilities::subloop_extra(GUIDE_BROWSER_ONLY, &note),
        )
    } else {
        let ctx = Ctx::new(st.tool_env.clone(), &t.channel, &t.session)
            .with_origin(Origin::Owner)
            .owner_turn();
        let fact = match super::juno_fact(st, &t.session, false) {
            f if f.is_empty() => JUNO_SYSTEM.to_owned(),
            f => f,
        };
        fetch_lists(&ctx, LISTS_BUDGET).await;
        let lists = known_lists(&t.session);
        let extra = crate::capabilities::subloop_extra(&loop_extra(&fact, lists.as_deref()), "");
        (ctx, extra)
    };
    let system = st.planner.prompts.agent_system(
        PLATFORM_LABEL,
        &t.message,
        memory,
        extra.trim(),
        now,
        st.cfg.time_zone,
    );
    let msgs = loop_messages(
        &t.session,
        system,
        Prompts::user_block(&t.user_label, memory, &t.message),
    );
    let opening = msgs.len();
    // The turn's clock, not a fresh one (review M4) — and the turn's budget as it reads *here*: longer
    // once JEV judged the turn hard, so this loop is bounded by the time that verdict bought rather
    // than cancelling inside it (TC-C038 review, finding 4).
    let (budget, left) = t.loop_clock_at(st.turn_deadline());
    let cfg = loop_config(left);
    let calls = Mutex::new(Vec::new());
    let on_tool = |r: &ToolRecord| {
        calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((r.name.clone(), r.ok));
        record_tool(t, r);
    };
    let run = agent::run(
        st.model.as_ref(),
        &reg,
        msgs,
        &ctx,
        &st.pending,
        &cfg,
        &on_tool,
    )
    .await;
    let turn = Previous {
        at: now,
        calls: calls.into_inner().unwrap_or_else(|e| e.into_inner()),
        ended: run.as_ref().map_or("failed", |out| ended(out.stop)),
    };
    remember(&t.session, Some(turn), now);
    keep_loop(&t.session, &t.message, opening, &run);
    match run {
        Ok(out) if !out.text.is_empty() => {
            let mut f = effects_to_finish(&ctx.effects(), out.text.clone());
            t.note_loop(&mut f, &out, budget);
            Some(f)
        }
        Ok(out) => {
            // The loop ended without a sentence of its own (review 7, finding 1; review 9, findings
            // 3–4): a play that ran on his laptop ran whatever ended the loop — his clock, its round
            // limit, or a model that answered with nothing — so the arm says what did run, on the same
            // finish its answer uses, instead of letting the turn answer "ask me again". A call parked
            // on a decision card changed nothing and is not named (finding 1). Nothing that changed
            // something ran: the fall-through is honest.
            let text = super::loop_answer(&reg, &super::LoopEnd::stopped(&out))?;
            let mut f = effects_to_finish(&ctx.effects(), text);
            t.note_loop(&mut f, &out, budget);
            Some(f)
        }
        Err(e) => {
            // A model error carries the calls that ran before it (review 9, finding 9): the play that
            // went is named, then the error's own line. Nothing ran: the fall-through this arm always
            // had.
            let line = super::model_error_line(t.st, &e.error);
            let text = super::loop_answer(&reg, &super::LoopEnd::failed(&e, &line))?;
            let f = effects_to_finish(&ctx.effects(), text);
            Some(f)
        }
    }
}

/// The loop's opening messages: the system text, then this session's previous
/// Juno loop when it ended within [`carry::TTL`] (its calls and results as the
/// model saw them; Hermes, LucinaCode and OpenBot replay a turn's tools the same
/// way), then the owner's message.
fn loop_messages(session: &str, system: String, user: String) -> Vec<Message> {
    let mut msgs = vec![Message::system(system)];
    // Only while the previous-turn record ([`PREVIOUS_WINDOW`]) still holds that turn.
    if previous(session, Utc::now()).is_some() {
        msgs.extend(carry::previous(session));
    }
    msgs.push(Message::user(user));
    msgs
}

/// Keep what this loop added (after its `opening` messages) for the session's
/// next Juno loop; a failed loop leaves nothing to carry.
fn keep_loop(
    session: &str,
    message: &str,
    opening: usize,
    run: &Result<AgentOutcome, agent::RunFailed>,
) {
    match run {
        Ok(out) => carry::remember(
            session,
            message,
            out.messages.get(opening..).unwrap_or_default(),
        ),
        Err(_) => carry::forget(session),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Jev's stand-in: a fixed top choice; keeps the state it was given.
    struct FakeJev {
        top: (&'static str, f64),
        seen: Mutex<Vec<Value>>,
    }

    impl FakeJev {
        fn new(tool: &'static str, confidence: f64) -> Self {
            Self {
                top: (tool, confidence),
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait::async_trait]
    impl TopTool for FakeJev {
        async fn first_tool_with(
            &self,
            user_text: &str,
            facts: Value,
            _: &[(String, String)],
        ) -> Option<(String, f64)> {
            self.seen
                .lock()
                .unwrap()
                .push(crate::jev_route::tool_state(user_text, facts));
            Some((self.top.0.to_owned(), self.top.1))
        }
    }

    fn tools() -> Vec<(String, String)> {
        vec![("juno_call".into(), "Run one driver tool on Juno.".into())]
    }

    fn capped(now: DateTime<Utc>) -> Previous {
        Previous {
            at: now,
            calls: vec![
                ("juno_tools".into(), true),
                ("juno_call".into(), false),
                ("juno_call".into(), false),
            ],
            ended: "round limit",
        }
    }

    #[test]
    fn only_a_juno_tool_starts_the_juno_turn() {
        assert!(wants_juno(Some("juno_screenshot")));
        assert!(wants_juno(Some("juno_call")));
        assert!(!wants_juno(Some("computer")));
        assert!(!wants_juno(Some("juno_other")));
        assert!(!wants_juno(None));
    }

    fn owner_tools() -> Vec<(String, String)> {
        vec![
            ("juno_call".into(), "Run one driver tool on Juno.".into()),
            ("notes".into(), "The owner's notes.".into()),
        ]
    }

    #[test]
    fn open_sessions_take_any_confidence_others_the_minimum() {
        let t = owner_tools();
        assert_eq!(
            runs(Some(("juno_call", 0.1)), true, 0.7, &t),
            Some(Choice::Juno)
        );
        assert_eq!(runs(Some(("juno_call", 0.69)), false, 0.7, &t), None);
        assert_eq!(
            runs(Some(("juno_call", 0.7)), false, 0.7, &t),
            Some(Choice::Juno)
        );
        assert_eq!(runs(Some(("none", 0.99)), true, 0.7, &t), None);
        assert_eq!(
            runs(Some(("computer", 0.99)), true, 0.7, &t),
            None,
            "not in her registry"
        );
        assert_eq!(
            runs(Some(("notes", 0.99)), false, 0.7, &t),
            None,
            "only in the Juno window"
        );
        assert_eq!(runs(None, true, 0.7, &t), None);
    }

    /// A tool of her owner registry by name only.
    struct Named(&'static str);

    #[async_trait::async_trait]
    impl lucina_tools::Tool for Named {
        fn name(&self) -> &'static str {
            self.0
        }
        fn description(&self) -> &'static str {
            "a test tool"
        }
        fn parameters(&self) -> Value {
            json!({"type": "object"})
        }
        fn side_effect(&self) -> lucina_tools::SideEffect {
            lucina_tools::SideEffect::None
        }
        fn outcome(&self, _: &Value, _: &Value) -> lucina_tools::CallOutcome {
            lucina_tools::CallOutcome::Nothing
        }
        async fn call(&self, _: Value, _: &Ctx) -> lucina_tools::ToolResult {
            Ok(json!({}))
        }
    }

    fn owner_registry() -> Registry {
        let mut reg = Registry::new();
        for n in NAMES.iter().copied().chain(["notes", "computer"]) {
            reg.register(Arc::new(Named(n))).unwrap();
        }
        reg
    }

    #[tokio::test]
    async fn a_juno_session_with_jevs_top_notes_runs_the_loop_with_juno_and_notes() {
        // 2026-11-04, gen 31: "go ahead, create the note titled Juno test …" → notes at 0.41, no loop.
        let jev = FakeJev::new("notes", 0.41);
        let choice = route(
            &jev,
            "go ahead, create the note",
            true,
            None,
            &owner_tools(),
        )
        .await;
        assert_eq!(choice, Some(Choice::JunoWith("notes".into())));
        let reg = registry(&owner_registry(), Some("notes")).unwrap();
        let mut names: Vec<String> = reg.specs().into_iter().map(|s| s.function.name).collect();
        names.sort_unstable();
        let mut want: Vec<&str> = NAMES.iter().copied().chain(["notes"]).collect();
        want.sort_unstable();
        assert_eq!(names, want);
        assert_eq!(
            registry(&owner_registry(), None).unwrap().specs().len(),
            NAMES.len()
        );
    }

    #[tokio::test]
    async fn a_juno_session_with_jevs_top_none_runs_no_loop() {
        let jev = FakeJev::new("none", 0.9);
        assert_eq!(
            route(&jev, "thanks", true, None, &owner_tools()).await,
            None
        );
    }

    #[test]
    fn juno_planner_rule_is_for_juno_sessions_and_the_juno_window_only() {
        let juno = planner_system("secretary_juno-dev_K8bGH74HE4k").unwrap();
        assert!(
            juno.starts_with(JUNO_SYSTEM) && juno.ends_with(NO_TOOL_RULE),
            "{juno}"
        );
        assert!(planner_system("secretary_web_test_rule").is_none());
        let now = Utc::now();
        remember("secretary_web_test_rule", Some(capped(now)), now);
        assert_eq!(
            planner_system("secretary_web_test_rule").as_deref(),
            Some(NO_TOOL_RULE)
        );
        remember("secretary_web_test_rule", None, now);
    }

    #[tokio::test]
    async fn the_json_planner_gets_the_juno_no_tool_rule_in_a_juno_session_only() {
        use crate::planner::{Planner, TurnInput, TURN_SYSTEM};
        let model = Arc::new(lucina_llm::ScriptedModel::new());
        model.push_text(r#"{"action":"reply","text":"Nothing was done yet."}"#);
        model.push_text(r#"{"action":"reply","text":"Hi."}"#);
        let planner = Planner {
            model: model.clone(),
            prompts: Prompts::minimal("Lucina"),
        };
        let input = TurnInput {
            user_text: "go ahead, create the note titled Juno test",
            memory: "",
            user_label: "Giuseppe",
            platform: "secretary",
            device: "",
        };
        for session in ["secretary_juno-dev_K8bGH74HE4k", "secretary_web_plain"] {
            match planner_system(session) {
                Some(rule) => {
                    TURN_SYSTEM
                        .scope(
                            super::super::with_juno_rule(&rule),
                            planner.plan_response(&input),
                        )
                        .await
                }
                None => planner.plan_response(&input).await,
            }
            .unwrap();
        }
        let reqs = model.requests.lock().unwrap().clone();
        let juno = reqs[0].messages[0].text();
        let web = reqs[1].messages[0].text();
        assert!(
            juno.contains(NO_TOOL_RULE) && juno.contains(JUNO_SYSTEM),
            "{juno}"
        );
        assert!(!web.contains(NO_TOOL_RULE) && !web.contains(JUNO_SYSTEM));
    }

    /// The bridge's stand-in for the lists: answers `tools` and `intents`.
    struct Lists;

    #[async_trait::async_trait]
    impl lucina_tools::tools::juno::JunoLink for Lists {
        async fn call(
            &self,
            _: Option<String>,
            tool: &str,
            _: Value,
            _: Duration,
            _: &lucina_tools::tools::juno::CallOpts,
        ) -> Result<Value, String> {
            Ok(match tool {
                "tools" => json!({"text": "Tools on this laptop now:", "tools": [
                    {"name": "intent", "description": "Run an app intent.", "available": true},
                    {"name": "ui_tree", "description": "The screen's elements.", "available": true},
                ]}),
                _ => json!({"text": "0 intents"}),
            })
        }
        fn status(&self) -> Value {
            json!({"devices": []})
        }
        async fn ask(&self, _: lucina_tools::tools::juno::Ask) -> Result<String, String> {
            Err("no decisions here".into())
        }
        fn decided(&self, _: &str, _: &str) -> Result<(), String> {
            Err("no decisions here".into())
        }
        fn events(&self, _: Option<&str>, _: &lucina_tools::tools::juno::EventQuery) -> Value {
            json!({"events": []})
        }
    }

    #[tokio::test]
    async fn the_juno_loop_text_lists_the_laptops_tools_after_one_tools_answer() {
        let session = "secretary_juno-dev_loop_lists";
        assert_eq!(
            loop_extra(JUNO_SYSTEM, known_lists(session).as_deref()),
            format!("{JUNO_SYSTEM} {GUIDE}")
        );
        let mut env =
            lucina_tools::ToolEnv::new(std::env::temp_dir(), chrono_tz::Europe::Copenhagen);
        env.juno = Some(Arc::new(Lists));
        let ctx = Ctx::new(Arc::new(env), "ios", session);
        lucina_tools::Tool::call(&lucina_tools::tools::juno::JunoToolsTool, json!({}), &ctx)
            .await
            .unwrap();
        let text = loop_extra(JUNO_SYSTEM, known_lists(session).as_deref());
        assert!(
            text.contains("intent: Run an app intent.\nui_tree: The screen's elements."),
            "{text}"
        );
        assert!(text.ends_with(LISTS_NOTE));
        assert_eq!(text.matches("ui_tree").count(), 1, "listed once");
    }

    #[tokio::test]
    async fn a_juno_session_runs_jevs_unsure_juno_choice() {
        // 2026-11-04: "open the gallery app … and take a screenshot" at 0.49.
        let jev = FakeJev::new("juno_call", 0.49);
        assert_eq!(
            route(&jev, "open the gallery app", true, None, &tools()).await,
            Some(Choice::Juno)
        );
        assert_eq!(
            jev.seen.lock().unwrap()[0],
            json!({"message": "open the gallery app", "device": DEVICE_FACT})
        );
    }

    #[tokio::test]
    async fn elsewhere_without_a_previous_juno_turn_it_does_not() {
        let jev = FakeJev::new("juno_call", 0.49);
        assert!(route(&jev, "open the gallery app", false, None, &tools())
            .await
            .is_none());
        assert_eq!(
            jev.seen.lock().unwrap()[0],
            json!({"message": "open the gallery app"})
        );
    }

    #[tokio::test]
    async fn go_after_a_capped_turn_runs_and_jev_sees_only_facts() {
        let now = Utc::now();
        let prev = capped(now);
        let jev = FakeJev::new("juno_call", 0.3);
        assert!(route(&jev, "go", false, Some(&prev), &tools())
            .await
            .is_some());
        assert!(route(&jev, "go", true, Some(&prev), &tools())
            .await
            .is_some());
        let seen = jev.seen.lock().unwrap();
        let calls = json!([
            {"tool": "juno_tools", "result": "ok"},
            {"tool": "juno_call", "result": "error"},
            {"tool": "juno_call", "result": "error"},
        ]);
        assert_eq!(
            seen[0],
            json!({"message": "go", "previous_turn_tools": calls, "previous_turn_ended": "round limit"})
        );
        assert_eq!(
            seen[1],
            json!({"message": "go", "device": DEVICE_FACT,
                "previous_turn_tools": calls, "previous_turn_ended": "round limit"})
        );
    }

    #[test]
    fn the_previous_turn_counts_for_fifteen_minutes_and_is_replaced() {
        let session = "test_previous_window";
        let now = Utc::now();
        remember(session, Some(capped(now)), now);
        assert_eq!(previous(session, now), Some(capped(now)));
        assert!(previous(session, now + chrono::Duration::minutes(14)).is_some());
        assert!(previous(session, now + chrono::Duration::minutes(16)).is_none());
        remember(session, None, now);
        assert!(
            previous(session, now).is_none(),
            "a turn without juno_* calls clears it"
        );
        let empty = Previous {
            calls: Vec::new(),
            ..capped(now)
        };
        remember(session, Some(empty), now);
        assert!(previous(session, now).is_none());
    }

    #[test]
    fn the_lists_prefetch_waits_at_most_eight_seconds() {
        assert_eq!(LISTS_BUDGET, Duration::from_secs(8));
    }

    #[test]
    fn the_juno_loop_has_sixteen_rounds_and_the_caps_note() {
        let cfg = loop_config(Duration::from_secs(90));
        assert_eq!(cfg.max_rounds, 16);
        assert_eq!(cfg.last_round_note.as_deref(), Some(ROUND_LIMIT_NOTE));
        assert_eq!(ended(agent::Stop::MaxRounds), "round limit");
        assert_eq!(ended(agent::Stop::Answered), "finished");
    }

    #[test]
    fn juno_system_forbids_claimed_laptop_actions() {
        // Both planners take the Juno fact from `juno_fact`, which starts with JUNO_SYSTEM.
        assert!(JUNO_SYSTEM
            .contains("You act on the laptop only through juno_* tool calls made in this turn."));
        assert!(JUNO_SYSTEM.contains("unless a juno_* call in this turn did it"));
    }

    #[tokio::test]
    async fn go_ahead_after_a_capped_turn_sees_the_previous_call_and_result() {
        use lucina_llm::Role;
        let session = "secretary_juno-dev_carry_test";
        let mut env =
            lucina_tools::ToolEnv::new(std::env::temp_dir(), chrono_tz::Europe::Copenhagen);
        env.juno = Some(Arc::new(Lists));
        let ctx = Ctx::new(Arc::new(env), "ios", session).with_origin(Origin::Owner);
        let mut reg = Registry::new();
        reg.register(Arc::new(lucina_tools::tools::juno::JunoCallTool))
            .unwrap();
        let model = lucina_llm::ScriptedModel::new();
        model.push_calls(&[("juno_call", json!({"tool": "intents"}))]);
        model.push_text("The rounds ran out: nothing was made yet.");
        let cfg = AgentConfig {
            max_rounds: 1,
            ..AgentConfig::default()
        };
        let pending =
            lucina_tools::pending::PendingStore::memory(lucina_tools::pending::DEFAULT_TTL);
        let msgs = loop_messages(session, "sys".into(), "make a note".into());
        let opening = msgs.len();
        let run = agent::run(&model, &reg, msgs, &ctx, &pending, &cfg, &|_| {}).await;
        assert_eq!(run.as_ref().unwrap().stop, agent::Stop::MaxRounds);
        remember(session, Some(capped(Utc::now())), Utc::now());
        keep_loop(session, "make a note", opening, &run);

        let next = loop_messages(session, "sys".into(), "go ahead".into());
        assert_eq!(next[0].role, Role::System);
        assert_eq!(next.last().unwrap().text(), "go ahead");
        assert_eq!(
            next[1].text(),
            "make a note",
            "the earlier request comes first"
        );
        let call = next
            .iter()
            .position(|m| {
                m.tool_calls
                    .iter()
                    .flatten()
                    .any(|c| c.function.name == "juno_call")
            })
            .expect("the previous juno_call is carried");
        assert!(
            next[call + 1].role == Role::Tool && next[call + 1].text().contains("0 intents"),
            "{:?}",
            next[call + 1]
        );
        assert!(next.iter().any(|m| m.text().contains("The rounds ran out")));
        // Only this session's loop: another session starts clean.
        assert_eq!(
            loop_messages("secretary_juno-dev_other", "sys".into(), "go".into()).len(),
            2
        );
        // A failed loop leaves nothing to carry.
        keep_loop(
            session,
            "x",
            2,
            &Err(agent::RunFailed::from(lucina_llm::LlmError::Timeout)),
        );
        assert_eq!(loop_messages(session, "sys".into(), "go".into()).len(), 2);
    }

    /// The laptop's stand-in for one intent: a note made, with its undo id.
    struct MadeNote;

    #[async_trait::async_trait]
    impl lucina_tools::tools::juno::JunoLink for MadeNote {
        async fn call(
            &self,
            _: Option<String>,
            tool: &str,
            _: Value,
            _: Duration,
            _: &lucina_tools::tools::juno::CallOpts,
        ) -> Result<Value, String> {
            Ok(match tool {
                "intent" => json!({"text": "Note made.", "action": "act_42", "undoable": true}),
                _ => json!({"text": "ok"}),
            })
        }
        fn status(&self) -> Value {
            json!({"devices": []})
        }
        async fn ask(&self, _: lucina_tools::tools::juno::Ask) -> Result<String, String> {
            Err("no decisions here".into())
        }
        fn decided(&self, _: &str, _: &str) -> Result<(), String> {
            Err("no decisions here".into())
        }
        fn events(&self, _: Option<&str>, _: &lucina_tools::tools::juno::EventQuery) -> Value {
            json!({"events": []})
        }
    }

    #[tokio::test]
    async fn go_ahead_sees_the_previous_intents_action_id_only_while_the_record_holds() {
        let session = "secretary_juno-dev_carry_action";
        let mut env =
            lucina_tools::ToolEnv::new(std::env::temp_dir(), chrono_tz::Europe::Copenhagen);
        env.juno = Some(Arc::new(MadeNote));
        let ctx = Ctx::new(Arc::new(env), "ios", session).with_origin(Origin::Owner);
        let mut reg = Registry::new();
        reg.register(Arc::new(lucina_tools::tools::juno::JunoCallTool))
            .unwrap();
        let model = lucina_llm::ScriptedModel::new();
        model.push_calls(&[(
            "juno_call",
            json!({"tool": "intent", "arguments": {"name": "notes.create", "args": {"title": "Juno test", "body": "hi"}}}),
        )]);
        model.push_text("Made the note; the rounds ran out before the undo.");
        let cfg = AgentConfig {
            max_rounds: 1,
            ..AgentConfig::default()
        };
        let pending =
            lucina_tools::pending::PendingStore::memory(lucina_tools::pending::DEFAULT_TTL);
        let msgs = loop_messages(session, "sys".into(), "make a note, then undo it".into());
        let opening = msgs.len();
        let run = agent::run(&model, &reg, msgs, &ctx, &pending, &cfg, &|_| {}).await;
        assert_eq!(run.as_ref().unwrap().stop, agent::Stop::MaxRounds);
        remember(session, Some(capped(Utc::now())), Utc::now());
        keep_loop(session, "make a note, then undo it", opening, &run);

        let next = loop_messages(session, "sys".into(), "go ahead".into());
        assert!(
            next.iter()
                .any(|m| m.role == lucina_llm::Role::Tool && m.text().contains("act_42")),
            "the undo id reaches the go-ahead turn: {next:?}"
        );
        // The record cleared (a turn without a loop): nothing is carried.
        remember(session, None, Utc::now());
        assert_eq!(
            loop_messages(session, "sys".into(), "go ahead".into()).len(),
            2
        );
    }

    /// Review 9, finding 1, driven: a risky `juno_call` parks on a decision card, and the answer it
    /// gives the loop carries `tool`, `decision_id` and the waiting text — no `status`, which is the
    /// field an outcome written from the answer's status shape would have read as nothing-happened.
    /// The real `JunoCallTool` on a real loop, asked of the real rule: for either ending, nothing that
    /// touched the laptop is claimed as run, because the call is waiting on Giuseppe's Go.
    #[tokio::test]
    async fn a_parked_juno_call_is_not_told_as_one_that_ran() {
        use lucina_tools::tools::juno::{Ask, CallOpts, EventQuery, JunoLink};

        /// A bridge that asks for a decision and is never reached by the driver call itself.
        #[derive(Default)]
        struct Parking {
            ran: std::sync::atomic::AtomicBool,
        }

        #[async_trait::async_trait]
        impl JunoLink for Parking {
            async fn call(
                &self,
                _: Option<String>,
                _: &str,
                _: Value,
                _: Duration,
                _: &CallOpts,
            ) -> Result<Value, String> {
                self.ran.store(true, std::sync::atomic::Ordering::SeqCst);
                Err("the driver must not be reached: the call is parked".into())
            }
            fn status(&self) -> Value {
                json!({"devices": [{"id": "juno-dev", "name": "Juno"}]})
            }
            async fn ask(&self, _: Ask) -> Result<String, String> {
                Ok("dc-9".into())
            }
            fn decided(&self, _: &str, _: &str) -> Result<(), String> {
                Err("nothing is decided here".into())
            }
            fn events(&self, _: Option<&str>, _: &EventQuery) -> Value {
                json!({"events": []})
            }
        }

        let parking = Arc::new(Parking::default());
        let mut env =
            lucina_tools::ToolEnv::new(std::env::temp_dir(), chrono_tz::Europe::Copenhagen);
        env.juno = Some(parking.clone());
        let ctx = Ctx::new(Arc::new(env), "ios", "secretary_juno-dev_parked_outcome")
            .with_origin(Origin::Owner);
        let mut reg = Registry::new();
        reg.register(Arc::new(lucina_tools::tools::juno::JunoCallTool))
            .unwrap();
        let model = lucina_llm::ScriptedModel::new();
        model.push_calls(&[("juno_call", json!({"tool": "reboot", "arguments": {}}))]);
        // The round limit ends the tool rounds, and the loop's one summary request is what answers after
        // it, so the ending has a sentence to be without: the calls are reported with none.
        model.push_text("");
        model.push_text("");
        let cfg = AgentConfig {
            max_rounds: 1,
            ..AgentConfig::default()
        };
        let pending =
            lucina_tools::pending::PendingStore::memory(lucina_tools::pending::DEFAULT_TTL);
        let out = agent::run(
            &model,
            &reg,
            loop_messages("parked", "sys".into(), "reboot the laptop".into()),
            &ctx,
            &pending,
            &cfg,
            &|_| {},
        )
        .await
        .expect("the loop ends on its round limit");
        assert_eq!(out.records.len(), 1, "one call, parked");
        let rec = &out.records[0];
        assert!(rec.ok, "a parked call is not a failure: {:?}", rec.output);
        assert!(
            !parking.ran.load(std::sync::atomic::Ordering::SeqCst),
            "a call parked on a decision reached the laptop"
        );
        assert!(
            rec.output.get("decision_id").is_some(),
            "this is not the parked answer: {:?}",
            rec.output
        );
        assert!(
            rec.output.get("status").is_none(),
            "the parked answer grew the field the outcome used to read: {:?}",
            rec.output
        );
        // The ending the loop had: no sentence, its rounds used up.
        assert_eq!(
            super::super::loop_answer(&reg, &super::super::LoopEnd::stopped(&out)),
            None,
            "a call that only asked for a decision is told to Giuseppe as one that ran"
        );
        // And the same call as the ending he cannot see coming: the model failed after it.
        let fail = agent::RunFailed {
            error: lucina_llm::LlmError::Status {
                status: 400,
                body: "the lane refused this request".into(),
            },
            records: out.records.clone(),
            rounds: out.rounds,
        };
        assert_eq!(
            super::super::loop_answer(
                &reg,
                &super::super::LoopEnd::failed(&fail, "the model lane is busy.")
            ),
            None,
            "an error after a parked call leaves Giuseppe with a This did run line"
        );
    }
}

#[cfg(test)]
mod browser_tests {
    use super::*;

    /// A tool of her owner registry by name only.
    struct Named(&'static str);

    #[async_trait::async_trait]
    impl lucina_tools::Tool for Named {
        fn name(&self) -> &'static str {
            self.0
        }
        fn description(&self) -> &'static str {
            "stub"
        }
        fn parameters(&self) -> Value {
            json!({"type": "object"})
        }
        fn side_effect(&self) -> lucina_tools::SideEffect {
            lucina_tools::SideEffect::None
        }
        fn outcome(&self, _: &Value, _: &Value) -> lucina_tools::CallOutcome {
            lucina_tools::CallOutcome::Nothing
        }
        async fn call(&self, _: Value, _: &Ctx) -> lucina_tools::ToolResult {
            Ok(json!({}))
        }
    }

    fn owner() -> Registry {
        let mut reg = Registry::new();
        for n in NAMES.iter().copied().chain(["notes", "computer"]) {
            reg.register(Arc::new(Named(n))).unwrap();
        }
        reg
    }

    fn names(reg: &Registry) -> Vec<String> {
        let mut n: Vec<String> = reg.specs().into_iter().map(|s| s.function.name).collect();
        n.sort_unstable();
        n
    }

    #[test]
    fn the_message_names_the_browser() {
        for yes in [
            "open example.com on Juno",
            "Juno: go to https://news.ycombinator.com/item?id=1",
            "use LucinaNet to sign up for the newsletter",
            "open lucina net and read the page",
            "Log in to the site on Juno",
            "read the website www.example.org in your browser on Juno",
            "åbn siden på Juno",
            "log ind på hjemmesiden med Juno",
            "brug LucinaNet til at oprette en konto",
            "apri il sito su Juno",
            "su Juno registrati alla pagina https://example.it",
            "usa LucinaNet per accedere",
            "Juno, open the browser",
        ] {
            assert!(wants_browser(yes), "{yes}");
        }
        for no in [
            "what is the battery on Juno",
            "open the garage door",
            "turn the volume up on Juno",
            "Juno",
            "I met Junior at the site",
            "visit example.com",
            "open the page in your browser",
            "play a song on Juno at 3.5 volume",
            "take a screenshot of Juno's screen",
            "",
        ] {
            assert!(!wants_browser(no), "{no}");
        }
    }

    #[test]
    fn a_browser_message_runs_the_juno_loop_whatever_jev_guessed() {
        assert_eq!(
            forced_choice("open example.com in LucinaNet"),
            Some(Choice::Juno)
        );
        assert_eq!(forced_choice("what is the weather"), None);
        let reg = registry(&owner(), None).unwrap();
        assert!(names(&reg).contains(&"juno_browser".to_owned()));
        assert_eq!(names(&reg).len(), NAMES.len());
    }

    fn set(asker: Asker) -> Option<Vec<String>> {
        loop_for(&asker)
            .and_then(|l| registry_for(&owner(), l))
            .map(|r| names(&r))
    }

    #[test]
    fn mcp_without_the_allow_gets_no_juno_tool() {
        for trusted in [true, false] {
            assert_eq!(
                set(Asker::Mcp {
                    trusted,
                    allows_browser: false
                }),
                None,
                "trusted={trusted}"
            );
        }
    }

    #[test]
    fn mcp_with_the_allow_from_a_trusted_owner_delegate_gets_only_the_browser() {
        assert_eq!(
            set(Asker::Mcp {
                trusted: true,
                allows_browser: true
            }),
            Some(vec!["juno_browser".to_owned()])
        );
    }

    #[test]
    fn mcp_with_the_allow_from_an_untrusted_client_gets_no_juno_tool() {
        assert_eq!(
            set(Asker::Mcp {
                trusted: false,
                allows_browser: true
            }),
            None
        );
    }

    #[test]
    fn a_shared_content_turn_gets_no_juno_tool() {
        assert_eq!(set(Asker::Shared), None);
    }

    #[test]
    fn an_owner_turn_gets_every_juno_tool_including_the_browser() {
        let got = set(Asker::Owner).unwrap();
        let mut want: Vec<String> = NAMES.iter().map(|n| (*n).to_owned()).collect();
        want.sort_unstable();
        assert_eq!(got, want);
        assert!(got.contains(&"juno_browser".to_owned()));
        for n in ["juno_call", "juno_bash", "juno_screenshot", "juno_events"] {
            assert!(got.contains(&n.to_owned()), "{n}");
        }
    }

    #[test]
    fn the_browser_only_set_still_works_without_the_older_tools_in_the_owner_registry() {
        let mut reg = Registry::new();
        reg.register(Arc::new(Named("juno_browser"))).unwrap();
        assert!(registry_for(&reg, LoopSet::BrowserOnly).is_some());
        assert!(registry_for(&reg, LoopSet::All).is_none());
        // A deployment whose tool list lacks juno_browser keeps the five it had.
        let mut old = Registry::new();
        for n in NAMES.iter().filter(|n| **n != "juno_browser") {
            old.register(Arc::new(Named(n))).unwrap();
        }
        assert_eq!(
            registry_for(&old, LoopSet::All).unwrap().specs().len(),
            NAMES.len() - 1
        );
        assert!(registry_for(&old, LoopSet::BrowserOnly).is_none());
    }
}

#[cfg(test)]
mod fix1_tests {
    use super::*;

    #[test]
    fn asker_for_each_turn_flag_matters() {
        // The owner's own turn.
        assert_eq!(asker_for(false, None, false, false), Asker::Owner);
        // A trusted owner-delegate MCP client, with and without the allow.
        assert_eq!(
            asker_for(false, Some(true), false, false),
            Asker::Mcp {
                trusted: true,
                allows_browser: true
            }
        );
        assert_eq!(
            asker_for(false, Some(false), false, false),
            Asker::Mcp {
                trusted: true,
                allows_browser: false
            }
        );
        // An agent's consultation is never trusted, whatever it was allowed.
        assert_eq!(
            asker_for(false, Some(true), false, true),
            Asker::Mcp {
                trusted: false,
                allows_browser: true
            }
        );
        // A guarded relay is never trusted.
        assert_eq!(
            asker_for(false, Some(true), true, false),
            Asker::Mcp {
                trusted: false,
                allows_browser: true
            }
        );
        // Shared content wins over everything.
        assert_eq!(asker_for(true, Some(true), false, false), Asker::Shared);
        assert_eq!(asker_for(true, None, false, false), Asker::Shared);
        // Guarded or consult turns that are not MCP.
        assert_eq!(asker_for(false, None, true, false), Asker::Guarded);
        assert_eq!(asker_for(false, None, false, true), Asker::Guarded);
        // And what the loop gets for each.
        for (a, want) in [
            (asker_for(false, Some(true), false, true), None),
            (asker_for(false, Some(true), true, false), None),
            (asker_for(true, Some(true), false, false), None),
            (
                asker_for(false, Some(true), false, false),
                Some(LoopSet::BrowserOnly),
            ),
            (asker_for(false, None, false, false), Some(LoopSet::All)),
        ] {
            assert_eq!(loop_for(&a), want, "{a:?}");
        }
    }

    #[test]
    fn a_pending_juno_action_is_settled_only_in_the_owners_loop() {
        assert!(settles_pending(LoopSet::All, "juno_call"));
        assert!(settles_pending(LoopSet::All, "juno_bash"));
        assert!(!settles_pending(LoopSet::BrowserOnly, "juno_call"));
        assert!(!settles_pending(LoopSet::BrowserOnly, "juno_browser"));
        assert!(!settles_pending(LoopSet::All, "notes"));
    }
}
