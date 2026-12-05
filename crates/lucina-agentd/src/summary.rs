//! One count of what runs: `lane` runs and agent sessions in one number (LA-C102, AGENT-17).
//!
//! `GET /agents/summary` answers with it, so Juno's Home card, the Mac and the phone all read
//! the same number. Before this they counted rows of `GET /agents/items`, which holds only agent
//! sessions (`Manager::list`): a run that goes through `lane` is not an agent session, so the
//! card said "1 running" while `lane ls` had 15 running and 22 queued.
//!
//! [`count`] is pure: the rows of `lane ls`, the work jobs agentd holds, the agent list items.
//! Nothing here reaches the daemon, so the rules are all tested by the tests below.

use std::collections::HashSet;

use lucina_agents::work::{lane_state_unknown, LsRows, WorkJob};
use lucina_agents::{AgentListItem, AgentStatus};
use serde::Serialize;
use serde_json::Value;

/// A helper agent the owner never sees, as the apps label it (`web/src/state/agents.ts:449`).
/// agentd keeps the same agents out of the list through `AgentRecord::internal`
/// (`manager.rs:999`); a record that carries the label is skipped here as well.
pub const INTERNAL_LABEL: &str = "lucina.internal";

/// The branch an agent works on, as the session hook reports it (`manager/sessions.rs:237`).
/// A `lane` worktree is named for its run, so this is the second way a session and a run meet.
const BRANCH_LABEL: &str = "branch";

/// `lane`'s word for a run that works now.
const RUNNING: &str = "running";
/// `lane`'s word for a run the lane queue holds.
const QUEUED: &str = "queued";
/// A job agentd has started but `lane` has not taken: it waits in agentd's own queue.
const STARTING: &str = "starting";
/// A job whose last `lane` answer was in words `WorkState::from_lane` does not know: it wears the
/// state from before that answer, which is not `lane`'s word. Such a run counts in neither total,
/// and it is one of the reasons the answer says `partial` (WORK-29).
const UNKNOWN_LANE_WORD: &str = "unknown_lane_word";

/// One run: the id `lane` knows it by, the state word it carries and the checkout it works in.
/// `state` is `lane`'s own word for a row of `lane ls` (`running`, `queued`, `prepared`,
/// `reported_done`, …) and `WorkState::as_str` for a job agentd holds — or `unknown_lane_word`,
/// for a job whose last `lane` word this code does not know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub id: String,
    pub state: String,
    pub workspace: String,
}

impl Run {
    /// A row of `lane ls --json`. A row with no id is not a run — `from_direct`
    /// (`lucina-agents/src/work.rs:637`) needs one too — so it counts nowhere.
    pub fn from_ls(row: &Value) -> Option<Run> {
        let text = |k: &str| {
            row.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let id = text("id");
        (!id.is_empty()).then_some(Run {
            state: text("state"),
            workspace: text("workspace"),
            id,
        })
    }

    /// A job agentd started, by the state the daemon holds for it. A job whose last `lane` state
    /// is a word this code does not know comes out as `unknown_lane_word` instead of that state:
    /// the state it carries is the one from before the answer it could not read.
    pub fn from_job(job: &WorkJob) -> Run {
        Run {
            id: job.id.clone(),
            state: if lane_state_unknown(job) {
                UNKNOWN_LANE_WORD.to_string()
            } else {
                job.state.as_str().to_string()
            },
            workspace: job.workspace.clone(),
        }
    }

    /// Whether this run is one of the two states that count.
    fn works(&self) -> bool {
        self.state == RUNNING
    }
}

/// What one `lane ls` answered: its rows and the lines that were not JSON objects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lane {
    pub runs: Vec<Run>,
    pub unparsed: usize,
}

impl Lane {
    pub fn from_ls(ls: &LsRows) -> Lane {
        Lane {
            runs: ls.rows.iter().filter_map(Run::from_ls).collect(),
            unparsed: ls.unparsed,
        }
    }
}

/// The `lane` runs, as the answer reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub running: usize,
    pub queued: usize,
}

/// The agent sessions, as the answer reports them: the running ones that are not themselves a
/// counted run (see `tied_to`), so no run is in the answer twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sessions {
    pub running: usize,
}

/// `GET /agents/summary`: one count of what runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub running: usize,
    pub queued: usize,
    /// `None` when `lane ls` did not answer: what it holds is then unknown, not zero.
    pub lane: Option<Counts>,
    pub sessions: Sessions,
    /// `lane ls` failed, printed lines nobody could read, or agentd holds a job whose last `lane`
    /// state is a word this code does not know: the counts are short of the truth.
    pub partial: bool,
    /// RFC 3339, as [`crate::now_iso`] writes it.
    pub at: String,
}

/// Count what runs.
///
/// - `lane`: the rows of a `lane ls` that answered; `None` when it failed or timed out.
/// - `own`: the work jobs agentd holds, taken or not. A job whose id is among the lane rows is
///   dropped — the row is `lane`'s own word about the same run. This is the dedupe `work_list`
///   uses (`manager/work.rs:1281`): the key is `WorkJob.id`, the lane run id.
/// - `agents`: what `Manager::list` gives.
/// - `at`: the timestamp the answer carries.
///
/// A run counts by its state word and nothing else: `running` and `queued` count, and every
/// other lane state counts nowhere — `prepared` (the run is set up, not started), `all_exhausted`,
/// `dirty_after_quota`, `dismissed`, `ended_dirty`, `ended_empty`, `ended_with_jobs_queued`,
/// `failed`, `injection_reported`, `lane_busy`, `lost`, `reported_done`, `stopped`, `verified`,
/// `verify_failed` and a state this code does not know (`WorkState::from_lane` in
/// `lucina-agents/src/work.rs` lists the same words).
/// `reported_done` is lane's word for a run that says it finished but was not verified: it is not
/// working, and the merge queue owns it. `dismissed` is lane's word for a finished run the owner
/// said needs nothing further, and `from_lane` gives it the end of a run a person stopped.
/// `injection_reported` is a run that stopped to wait for its lead, and `lane_busy` a short hold
/// that failed nothing: a row in either word is not work going on, so it counts nowhere here.
///
/// Of agentd's own jobs `starting` counts as queued (lane has not taken it: it waits in agentd's
/// own queue) and `running` as running (a run on another host is never in nezopt's `lane ls`).
/// One of those jobs carries the state `from_lane` gives its last lane word, so a job held by a
/// busy lane is `queued` and counts as queued, where its row on the lane counts nowhere.
/// A job whose last `lane` state is a word `from_lane` does not know counts in neither: the state
/// it carries is the one from before the answer nobody could read, and `partial` says so (WORK-29).
///
/// A session counts when it is `AgentStatus::Running`, not archived and not labelled
/// [`INTERNAL_LABEL`]. A session that is itself a running run counts once, in the run part —
/// `tied_to` says how the two are known to be the same thing.
pub fn count(lane: Option<&Lane>, own: &[Run], agents: &[AgentListItem], at: &str) -> Summary {
    let rows: &[Run] = lane.map(|l| l.runs.as_slice()).unwrap_or_default();
    let listed: HashSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let mine: Vec<&Run> = own
        .iter()
        .filter(|r| !listed.contains(r.id.as_str()))
        .collect();

    let lane_running = rows.iter().filter(|r| r.works()).count();
    let lane_queued = rows.iter().filter(|r| r.state == QUEUED).count();
    let own_running = mine.iter().filter(|r| r.works()).count();
    let own_queued = mine
        .iter()
        .filter(|r| r.state == QUEUED || r.state == STARTING)
        .count();

    let working: Vec<&Run> = rows.iter().chain(mine.iter().copied()).collect();
    let workspaces: HashSet<&str> = working
        .iter()
        .filter(|r| r.works())
        .map(|r| r.workspace.as_str())
        .filter(|w| !w.is_empty())
        .collect();
    let ids: HashSet<&str> = working
        .iter()
        .filter(|r| r.works())
        .map(|r| r.id.as_str())
        .collect();
    let sessions = agents
        .iter()
        .filter(|a| running_session(a) && !tied_to(a, &workspaces, &ids))
        .count();

    // A job wearing the state from before a word nobody could read says less than the answer lets
    // on: the counts hold for what agentd knows, and `partial` says the rest (WORK-29).
    let unread_state = mine.iter().any(|r| r.state == UNKNOWN_LANE_WORD);

    Summary {
        running: lane_running + own_running + sessions,
        queued: lane_queued + own_queued,
        lane: lane.is_some().then_some(Counts {
            running: lane_running,
            queued: lane_queued,
        }),
        sessions: Sessions { running: sessions },
        partial: lane.is_none_or(|l| l.unparsed > 0) || unread_state,
        at: at.to_string(),
    }
}

/// A session that works now, before the runs are folded in.
fn running_session(a: &AgentListItem) -> bool {
    a.status == AgentStatus::Running
        && a.archived_at.is_none()
        && a.labels.get(INTERNAL_LABEL).is_none_or(|v| v.is_empty())
}

/// Is this session the agent of one of the runs that work now?
///
/// Nothing in the code records it (see the report): agentd never makes an agent for a `lane` run,
/// and no label holds a lane run id. What the two worlds do share is the checkout. A `lane` run
/// works in the worktree named for it (`lane_run_id`, `lucina-agents/src/ids.rs:923`, and the
/// `workspace` field of its own row), and a session says where it works by its `cwd` and, for a
/// session the hook reports, by its branch (`BRANCH_LABEL`, `manager/sessions.rs:237`).
/// Either one naming a run that works means this session is that run, which is already counted.
fn tied_to(a: &AgentListItem, workspaces: &HashSet<&str>, ids: &HashSet<&str>) -> bool {
    (!a.cwd.is_empty() && workspaces.contains(a.cwd.as_str()))
        || a.labels
            .get(BRANCH_LABEL)
            .is_some_and(|b| ids.contains(b.as_str()))
}

#[cfg(test)]
mod tests {
    use lucina_agents::bucket::Bucket;
    use lucina_agents::work::{parse_ls, WorkState};
    use serde_json::json;

    use super::*;

    /// The state of a real list item, with the fields the rules read and none else that matters.
    fn item(
        id: &str,
        status: AgentStatus,
        cwd: &str,
        labels: &[(&str, &str)],
        archived: bool,
    ) -> AgentListItem {
        AgentListItem {
            id: id.into(),
            short_id: id.chars().take(7).collect(),
            title: None,
            provider: "claude".into(),
            model: None,
            thinking_option_id: None,
            status,
            cwd: cwd.into(),
            created_at: "2026-12-05T07:00:00.000Z".into(),
            updated_at: "2026-12-05T07:00:00.000Z".into(),
            last_user_message_at: None,
            archived_at: archived.then(|| "2026-12-05T07:30:00.000Z".into()),
            requires_attention: None,
            attention_reason: None,
            attention_timestamp: None,
            labels: labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            provider_unavailable: None,
            bucket: Bucket::Running,
            external: None,
            owner_device_id: None,
            host: None,
        }
    }

    /// Rows of `lane ls --json` (JSON Lines), read by the same `parse_ls` the daemon uses.
    fn rows(lines: &[String]) -> LsRows {
        parse_ls(&lines.join("\n"))
    }

    fn lane(lines: &[String]) -> Option<Lane> {
        Some(Lane::from_ls(&rows(lines)))
    }

    fn run(id: &str, state: &str, workspace: &str) -> Run {
        Run {
            id: id.into(),
            state: state.into(),
            workspace: workspace.into(),
        }
    }

    /// A `lane ls` row, as lane prints it.
    fn ls(id: &str, state: &str, workspace: &str) -> String {
        json!({"id": id, "state": state, "workspace": workspace, "lead": "L1", "updated": "2026-12-05T07:00:00"}).to_string()
    }

    const AT: &str = "2026-12-05T07:00:00.000Z";

    /// What `lane ls` answers on nezopt today: 15 running, 22 queued. Agentd holds those 37 jobs
    /// as its own too, and one agent session runs besides. This is the bug AGENT-17 reports: the
    /// card read 1.
    #[test]
    fn the_nezopt_case_counts_the_lane_and_not_the_one_session() {
        let mut lines: Vec<String> = (0..15)
            .map(|n| ls(&format!("r{n}"), RUNNING, &format!("/wt/r{n}")))
            .collect();
        lines.extend((15..37).map(|n| ls(&format!("r{n}"), QUEUED, &format!("/wt/r{n}"))));
        let l = lane(&lines);
        let own: Vec<Run> = (0..37)
            .map(|n| run(&format!("r{n}"), RUNNING, &format!("/wt/r{n}")))
            .collect();
        let agents = [item(
            "a1",
            AgentStatus::Running,
            "/home/nez/other",
            &[],
            false,
        )];
        let s = count(l.as_ref(), &own, &agents, AT);
        assert_eq!((s.running, s.queued), (16, 22));
        assert_eq!(
            s.lane,
            Some(Counts {
                running: 15,
                queued: 22
            })
        );
        assert_eq!(s.sessions, Sessions { running: 1 });
        // The parts add to the whole. Nothing of agentd's own is outside the lane rows here, so
        // `lane` and the sessions are the answer: never less than either part, never more.
        assert_eq!(s.running, s.lane.unwrap().running + s.sessions.running);
        assert_eq!(s.queued, s.lane.unwrap().queued);
        assert!(!s.partial);
        assert_eq!(s.at, AT);
    }

    /// A session that works in the checkout of a run that works is that run: once, in `lane`.
    #[test]
    fn a_session_at_a_running_worktree_is_not_counted_twice() {
        let l = lane(&[ls("r1", RUNNING, "/wt/r1")]);
        let agents = [
            item("a1", AgentStatus::Running, "/wt/r1", &[], false),
            item("a2", AgentStatus::Running, "/wt/r2", &[], false),
        ];
        let s = count(l.as_ref(), &[], &agents, AT);
        assert_eq!((s.running, s.sessions.running), (2, 1));
    }

    /// The branch the session hook reports is the other name of the same checkout: for a `lane`
    /// worktree it is the run id.
    #[test]
    fn a_session_on_a_running_branch_is_not_counted_twice() {
        let l = lane(&[ls("LA-C102", RUNNING, "/wt/LA-C102")]);
        let agents = [
            item(
                "a1",
                AgentStatus::Running,
                "/srv/elsewhere",
                &[("branch", "LA-C102")],
                false,
            ),
            item(
                "a2",
                AgentStatus::Running,
                "/srv/elsewhere",
                &[("branch", "main")],
                false,
            ),
        ];
        let s = count(l.as_ref(), &[], &agents, AT);
        assert_eq!((s.running, s.sessions.running), (2, 1));
    }

    /// A worktree shared with a run that only waits: the session is its own work, so it counts.
    #[test]
    fn a_session_at_a_queued_run_is_counted_as_a_session() {
        let l = lane(&[ls("r1", QUEUED, "/wt/r1")]);
        let agents = [item("a1", AgentStatus::Running, "/wt/r1", &[], false)];
        let s = count(l.as_ref(), &[], &agents, AT);
        assert_eq!((s.running, s.queued, s.sessions.running), (1, 1, 1));
    }

    /// `lane ls` failed: `lane` is `null`, not zeros, and the answer is partial.
    #[test]
    fn no_lane_answer_is_not_a_zero_lane() {
        let own = [run("r1", RUNNING, "/wt/r1"), run("r2", STARTING, "/wt/r2")];
        let agents = [item("a1", AgentStatus::Running, "/srv/app", &[], false)];
        let s = count(None, &own, &agents, AT);
        assert_eq!(s.lane, None);
        assert!(s.partial);
        // agentd's own jobs count with no lane rows to dedupe them against: r1 runs, r2 waits.
        assert_eq!((s.running, s.queued), (2, 1));
        assert_eq!(s.sessions.running, 1);
    }

    /// An empty `lane ls` is an answer of its own: zeros, and not partial.
    #[test]
    fn an_empty_lane_answer_is_zeros_and_not_missing() {
        let s = count(lane(&[]).as_ref(), &[], &[], AT);
        assert_eq!(
            s.lane,
            Some(Counts {
                running: 0,
                queued: 0
            })
        );
        assert!(!s.partial);
        assert_eq!((s.running, s.queued), (0, 0));
    }

    /// Only `running` and `queued` count: `prepared`, `reported_done` and the ends count nowhere,
    /// and a row with no `id` is no run at all.
    #[test]
    fn only_running_and_queued_count() {
        let lines = [
            ls("r1", RUNNING, "/wt/r1"),
            ls("r2", QUEUED, "/wt/r2"),
            ls("r3", "prepared", "/wt/r3"),
            ls("r4", "reported_done", "/wt/r4"),
            ls("r5", "ended_dirty", "/wt/r5"),
            ls("r6", "ended_empty", "/wt/r6"),
            ls("r7", "ended_with_jobs_queued", "/wt/r7"),
            ls("r8", "dismissed", "/wt/r8"),
            ls("r9", "injection_reported", "/wt/r9"),
            ls("r10", "", "/wt/r10"),
            ls("r11", "a_state_this_code_does_not_know", "/wt/r11"),
            ls("r12", RUNNING, ""),
            json!({"state": RUNNING, "workspace": "/wt/no-id"}).to_string(),
        ];
        let s = count(lane(&lines).as_ref(), &[], &[], AT);
        assert_eq!(
            s.lane,
            Some(Counts {
                running: 2,
                queued: 1
            })
        );
        assert_eq!((s.running, s.queued, s.partial), (2, 1, false));
    }

    /// A job of agentd's own counts by its state alone, and one already listed by lane counts
    /// once: the row is lane's word about the same run (`work_list` dedupes by the same key).
    #[test]
    fn own_jobs_count_by_their_state_and_lane_rows_win_the_id() {
        let lines = [ls("r1", QUEUED, "/wt/r1"), ls("r2", RUNNING, "/wt/r2")];
        let own = [
            run("r1", RUNNING, "/wt/r1"),
            run("r2", RUNNING, "/wt/r2"),
            run("r3", STARTING, "/wt/r3"),
            run("r4", "ended_jobs_queued", "/wt/r4"),
            run("r5", "verified", "/wt/r5"),
            run("r6", "suspended", "/wt/r6"),
            run("r7", "done", "/wt/r7"),
            run("r8", "failed", "/wt/r8"),
            run("r9", "stopped", "/wt/r9"),
            run("r10", "lost", "/wt/r10"),
        ];
        let s = count(lane(&lines).as_ref(), &own, &[], AT);
        // r2 and r1 are lane's (queued, running); r3 waits in agentd's own queue; the rest ended.
        assert_eq!((s.running, s.queued), (1, 2));
        assert_eq!(
            s.lane,
            Some(Counts {
                running: 1,
                queued: 1
            })
        );
        // The job lane never listed adds to the answer and not to `lane`, which is lane's own tale.
        assert_eq!(s.queued, s.lane.unwrap().queued + 1);
    }

    /// A job lane never listed counts by the state agentd holds for it, and that state only moves
    /// when a word of `lane`'s is one this code knows: a run dismissed on the lane keeps filling
    /// the card with `running` until the read state is applied (WORK-29).
    #[test]
    fn a_dismissed_lane_state_takes_an_own_job_out_of_the_running_count() {
        use lucina_agents::work::apply_status;
        let mut job = WorkJob {
            id: "LA-R090".into(),
            lead: "LA".into(),
            state: WorkState::Running,
            workspace: "/wt/LA-R090".into(),
            note: Some("unknown lane state: dismissed".into()),
            ..Default::default()
        };
        let l = lane(&[ls("r1", RUNNING, "/wt/r1")]);
        // What the summary says while `dismissed` is a word from_lane does not know.
        let before = count(l.as_ref(), &[Run::from_job(&job)], &[], AT);
        assert_eq!(
            (before.running, before.queued),
            (2, 0),
            "the job still counts: {job:?}"
        );
        assert!(apply_status(
            &mut job,
            &json!({"state": "dismissed", "note": "the owner dismissed the run"})
        ));
        assert_eq!(job.state, WorkState::Stopped, "{job:?}");
        let after = count(l.as_ref(), &[Run::from_job(&job)], &[], AT);
        // The lane row is all that works now, and `lane` never spoke of the job at all.
        assert_eq!(
            (after.running, after.queued),
            (1, 0),
            "the dismissed job counts nowhere: {job:?}"
        );
        assert_eq!(
            after.lane,
            Some(Counts {
                running: 1,
                queued: 0
            })
        );
    }

    /// A word of `lane`'s that `WorkState::from_lane` does not know leaves the job wearing the
    /// state it had before: that state is agentd's guess, not `lane`'s answer, so the job counts
    /// nowhere and the answer says it is short of the truth (WORK-29, the rule the dismissed runs
    /// were missing).
    #[test]
    fn a_job_whose_lane_word_is_unknown_counts_nowhere_and_says_the_answer_partial() {
        use lucina_agents::work::apply_status;
        let mut job = WorkJob {
            id: "LA-R090".into(),
            lead: "LA".into(),
            state: WorkState::Running,
            workspace: "/wt/LA-R090".into(),
            ..Default::default()
        };
        // A word from_lane does not know: the job keeps `running` and gets the note instead.
        // `hibernating` is no word of lane's (`every_state_word_lane_can_print_is_one_from_lane_knows`
        // in `lucina-agents/src/work.rs` holds all seventeen): it stands for the word a newer lane
        // brings the day it speaks one nobody here has read.
        assert!(apply_status(&mut job, &json!({"state": "hibernating"})));
        assert_eq!(
            job.state,
            WorkState::Running,
            "the state before the word stays"
        );
        assert_eq!(job.note.as_deref(), Some("unknown lane state: hibernating"));
        let l = lane(&[ls("r1", RUNNING, "/wt/r1")]);
        let s = count(l.as_ref(), &[Run::from_job(&job)], &[], AT);
        assert_eq!(
            (s.running, s.queued),
            (1, 0),
            "the job with the unread word counts nowhere: {job:?}"
        );
        assert!(
            s.partial,
            "a job whose state lane was asked about in words nobody read: {s:?}"
        );
        // A job that carries no unknown word leaves `partial` to lane alone.
        let known = count(l.as_ref(), &[run("r2", RUNNING, "/wt/r2")], &[], AT);
        assert!(!known.partial, "{known:?}");
    }

    /// `WorkJob::state` is a `WorkState`, whose word for the states that count is the same one.
    #[test]
    fn a_job_becomes_a_run_wearing_lanes_own_words() {
        let job = WorkJob {
            id: "r1".into(),
            state: WorkState::Running,
            workspace: "/wt/r1".into(),
            ..Default::default()
        };
        assert_eq!(Run::from_job(&job), run("r1", RUNNING, "/wt/r1"));
        let job = WorkJob {
            id: "r2".into(),
            state: WorkState::Starting,
            workspace: String::new(),
            ..Default::default()
        };
        assert_eq!(Run::from_job(&job), run("r2", STARTING, ""));
    }

    /// A session counts when it runs and the owner can see it, and not otherwise.
    /// An empty `lucina.internal` is no label: the apps read the same falsy test
    /// (`!a.labels?.["lucina.internal"]`, `web/src/state/agents.ts:449`), and so does this.
    #[test]
    fn sessions_that_are_not_counted() {
        let items = [
            item("a1", AgentStatus::Running, "/w1", &[], false),
            item(
                "a2",
                AgentStatus::Running,
                "/w2",
                &[(INTERNAL_LABEL, "juno")],
                false,
            ),
            item(
                "a3",
                AgentStatus::Running,
                "/w3",
                &[(INTERNAL_LABEL, "")],
                false,
            ),
            item("a4", AgentStatus::Running, "/w4", &[], true),
            item("a5", AgentStatus::Idle, "/w5", &[], false),
            item("a6", AgentStatus::Closed, "/w6", &[], false),
            item("a7", AgentStatus::Error, "/w7", &[], false),
            item("a8", AgentStatus::Initializing, "/w8", &[], false),
        ];
        let s = count(lane(&[]).as_ref(), &[], &items, AT);
        assert_eq!(s.sessions.running, 2, "a1 runs, a2 is internal, a3 is not");
        assert_eq!(s.running, 2);
    }

    /// A row that is not JSON leaves the whole lane unread: the answer is partial.
    #[test]
    fn an_unparsed_row_is_a_partial_answer() {
        let lines = [ls("r1", RUNNING, "/wt/r1"), "not json".into()];
        let l = lane(&lines).unwrap();
        assert_eq!(l.unparsed, 1);
        assert_eq!(l.runs.len(), 1);
        let s = count(Some(&l), &[], &[], AT);
        assert!(s.partial);
        assert_eq!(
            (s.running, s.lane),
            (
                1,
                Some(Counts {
                    running: 1,
                    queued: 0
                })
            )
        );
    }

    /// A run with no workspace ties nothing by path: the session is its own work.
    #[test]
    fn an_empty_workspace_ties_no_session() {
        let l = lane(&[json!({"id": "r1", "state": RUNNING}).to_string()]);
        let agents = [
            item("a1", AgentStatus::Running, "", &[], false),
            item("a2", AgentStatus::Running, "/srv/app", &[], false),
        ];
        let s = count(l.as_ref(), &[], &agents, AT);
        assert_eq!((s.running, s.sessions.running), (3, 2));
    }

    /// What the apps read: the six fields, and `lane` as an object or `null` — never missing.
    #[test]
    fn the_answer_is_the_six_fields() {
        let v = serde_json::to_value(count(None, &[], &[], AT)).unwrap();
        assert_eq!(
            v,
            json!({"running":0,"queued":0,"lane":null,"sessions":{"running":0},"partial":true,"at":AT})
        );
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["at", "lane", "partial", "queued", "running", "sessions"]
        );
        let l = lane(&[ls("r1", RUNNING, "/wt/r1")]);
        let v = serde_json::to_value(count(l.as_ref(), &[], &[], AT)).unwrap();
        assert_eq!(v["lane"], json!({"running": 1, "queued": 0}));
        assert_eq!(v["sessions"], json!({"running": 0}));
        assert_eq!(v["partial"], json!(false));
    }
}
