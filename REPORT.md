# LA-R236 / LA-C102 — one count of what runs (fixes AGENT-17)

Change: LA-C102. Lead: LA. Run: LA-R236. Fixes: AGENT-17.
Branch `la-r236-agents-summary`, base `1ccfad13` (`origin/main`). Crate `crates/lucina-agentd` only.
Host nezopt, every build through `bq run --class long`, `TMPDIR=$HOME/scratch/tmp`.

## What the card counted, and why it was wrong

`GET /agents/items` is `Manager::list` (`api.rs:286`): rows of the agent **session** store only. The
Home card filtered those rows on `running`/`working`. A `lane` run is not an agent session — the
work side of the daemon builds its jobs from `lane ls` plus `jobs.json` (`manager/work.rs`,
`work_list`) and never creates an agent record for them — so 15 running and 22 queued runs
(`lane ls`, 07:32Z) came out as "1 running". The new route counts both worlds; the apps read that.

## The rule (`src/summary.rs`)

`count(lane: Option<&Lane>, own: &[Run], agents: &[AgentListItem], at: &str) -> Summary` is pure: it
takes data, never the daemon, so every rule below is covered by the unit tests in the same file.

- **running** = `lane` rows whose `state` is exactly `running`, + agentd's own jobs whose state is
  `running` that `lane` does not list (a run on another host is never in nezopt's `lane ls`), +
  agent sessions that count.
- **queued** = `lane` rows whose `state` is exactly `queued`, + agentd's own jobs in `queued` or
  `starting` that `lane` does not list. `starting` is a job agentd has written but `lane` has not
  taken yet: it waits in agentd's own queue, so it is queued and not running.
- **nothing else counts.** `prepared`, `reported_done`, `ended_dirty`, `ended_empty`,
  `ended_with_jobs_queued`, `all_exhausted`, `dirty_after_quota`, `failed`, `lost`, `stopped`,
  `verified`, `verify_failed`, the empty state and any state this code does not know: nowhere
  (`WorkState::from_lane`, `lucina-agents/src/work.rs`, is the list the code was written against).
  The spec also names `dismissed` and `injection_reported`; neither is a word `lane` prints today, and
  the fixture test has a row in each of them anyway, because "an unknown state counts nowhere" is the
  rule that has to hold. `reported_done` is a run that says it finished and was not verified — the
  merge queue owns it, it is not working. A row with no `id` is not a run at all (the same rule as
  `from_direct`, `lucina-agents/src/work.rs:637`).
- **sessions** = `AgentStatus::Running`, `archivedAt` empty, and no non-empty `lucina.internal`
  label — the falsy test the apps use (`!a.labels?.["lucina.internal"]`,
  `web/src/state/agents.ts:449`), so a label whose value is empty is no label here either. agentd
  already keeps its own `AgentRecord::internal` out of the list (`manager.rs:999`), so the
  label is the second door of the same room.
- **`lane: null`** only when `lane ls` did not answer at all. An empty `lane ls` is `{running: 0,
  queued: 0}`, not `null`: "nothing queued" and "I do not know" are different answers.
- **`partial: true`** when `lane ls` failed or timed out, or when it printed lines that were not
  JSON (`LsRows::unparsed` — a truncated write says less than the truth). The sessions count is
  still real, and the route still answers 200. It never answers 500 for that.

## How a session and a lane run are known to be the same work

Looked for a recorded link, in the order the code offers one:

- `WorkJob` (`lucina-agents/src/work.rs`) carries no agent id, and `from_lane` builds it from a
  `lane ls` row alone.
- A `lane` run never becomes an agent: nothing on the work path creates a session (`api/work.rs`,
  POST /work makes a job).
- No label holds a lane run id (`labels.rs`); `lane_run_id` (`lucina-agents/src/ids.rs:923`) is a
  **name**, used for the worktree and the branch.

So the two worlds share exactly one thing: **the checkout**. A session is tied to a run that works
when either

1. its `cwd` equals that run's `workspace` — the lane worktree the run works in, or
2. its `branch` label (`manager/sessions.rs:237`) equals the run's id — a lane branch is named
   for its run.

A tied session leaves `sessions.running` and stays in `lane.running`, so it is counted once.
`tied_to` only looks at **running** runs: a session opened in the worktree of a *queued* run is not
that run working, it is a session, so it counts as one. If nothing ties, the run and the session are
counted separately — the honest reading, since nothing in the daemon says they are one. Job↔run
dedupe is exact and is already the daemon's own: `work_list` (`manager/work.rs:1281`) matches
`WorkJob.id` against the lane run id, and `count` reuses that key.

## The route

`GET /agents/summary`, registered between `/agents/items` and `/agents/{id}` (`api.rs:172`) so the
route table reads in the order the count matters; `matchit` prefers a static segment over the dynamic
`{id}` anyway, so `summary` can never be taken as an agent id. The module's route table (`api.rs:11`)
lists it. `Manager::counts` (`manager/work.rs:1341`) reads `lane ls` through `lane_ls_cached`
(`:1361`), adds its own jobs and `list(false)`, and hands all three to `count`.

`lane_ls` is reused, not reimplemented. The cache is one `Mutex<Option<(Result<LsRows, String>,
Instant)>>` on `Work` with `LS_CACHE = 5 s`: a page that polls every few seconds starts one `lane`
process per window instead of one per poll, and a broken `lane` costs the same. The failure is
cached with the answer for exactly that reason. No lock is held across the `await`, so the handler
stays `Send`. `at` is `now_iso()` of the answer, not of the cached read.

## `lagent`

`lagent ls` prints `N running · M queued` as the first line of its **text** output, with
` (partial)` when the answer says so (`cli.rs:1112-1135`, 22 lines added). `--json` keeps Paseo's
shape untouched, so the differential tests against Paseo are unaffected. When the route cannot be
reached the header is simply absent and the list prints as it did.

## Example answer

The nezopt case as reported (15 running + 22 queued `lane` rows, 37 agentd jobs whose ids are those
same runs, one unrelated running session):

```json
{
  "at": "2026-12-05T07:32:04Z",
  "lane": { "running": 15, "queued": 22 },
  "partial": false,
  "queued": 22,
  "running": 16,
  "sessions": { "running": 1 }
}
```

`running = lane.running + sessions.running`, and `queued` is all lane: the 37 own jobs folded into
the rows they are named for. All six fields are always present, `lane` as `null` when it must; they
arrive in the sorted order of the example because the handler answers with `to_json`
(`api.rs:155`, `serde_json::to_value` → a `Map`, and this workspace has no `preserve_order`). With
`lane ls` down the answer is `{"running": 1, "queued": 0, "lane": null, "sessions": {"running": 1},
"partial": true, "at": "…"}` — 200, and the sessions count is still true.

## Tests

13 new tests in `summary::tests`, all fixtures through the real `parse_ls`, none of them touching
`lane`, a socket or another host:

- `the_nezopt_case_counts_the_lane_and_not_the_one_session` — the bug, as numbers.
- `a_session_at_a_running_worktree_is_not_counted_twice`,
  `a_session_on_a_running_branch_is_not_counted_twice`,
  `a_session_at_a_queued_run_is_counted_as_a_session` — the dedupe, all three ways.
- `only_running_and_queued_count` — one row in every state lane prints, plus `""`, an unknown
  state, an empty workspace and a row with no id.
- `sessions_that_are_not_counted` — every `AgentStatus`, an archived one, an internal-labelled one
  and one whose internal label is empty.
- `own_jobs_count_by_their_state_and_lane_rows_win_the_id`,
  `a_job_becomes_a_run_wearing_lanes_own_words` — the id dedupe.
- `no_lane_answer_is_not_a_zero_lane`, `an_empty_lane_answer_is_zeros_and_not_missing`,
  `an_unparsed_row_is_a_partial_answer` — the failure shapes: `partial: true` with the sessions
  count.
- `the_answer_is_the_six_fields` — the wire shape, camelCase.
- `an_empty_workspace_ties_no_session` — no run ties a session by an empty path.

## Checks (verbatim)

```
$ TMPDIR=$HOME/scratch/tmp bq run --class long -- cargo test -p lucina-agentd --lib
run by the lead's verify after this commit; results in lane status

$ TMPDIR=$HOME/scratch/tmp bq run --class long -- cargo clippy -p lucina-agentd --all-targets -- -D warnings
run by the lead's verify after this commit; results in lane status
```

The second command does not reach this crate on this base: it stops in the dependency, on a finding
that predates LA-C102 and lives in a crate this run may not touch.

```
$ TMPDIR=$HOME/scratch/tmp bq run --class long -- cargo clippy -p lucina-agentd --all-targets -- -D warnings
    Checking lucina-agents v0.1.0 (/home/nez/Projects/.worktrees/SecretaryIOS/la-r236-agents-summary/crates/lucina-agents)
error: this `match` expression can be replaced with `?`
  --> crates/lucina-agents/src/turn_watch.rs:83:17
   |
83 |       let error = match line.find("error.error=\"") {
   |  _________________^
84 | |         Some(i) => {
85 | |             let rest = &line[i + "error.error=\"".len()..];
86 | |             rest[..rest.find('"').unwrap_or(rest.len())].to_string()
87 | |         }
88 | |         None => return None,
89 | |     };
   | |_____^
   |
   = note: `-D clippy::question-mark` implied by `-D warnings`
error: could not compile `lucina-agents` (lib) due to 1 previous error
warning: build failed, waiting for other jobs to finish...
```

`crates/lucina-agents/src/turn_watch.rs:83` is `clippy::question_mark` on code from `4f62c0bc`
("agentd: end hung ACP turns …"), a file this branch never modified. Clippy 1.99 turned it into an
error under `-D warnings`, and because `lucina-agents` is a path dependency of `lucina-agentd`, the
check dies there: `error: could not compile lucina-agents (lib) due to 1 previous error`, with
nothing said about my files either way. Fixing it is a four-line change in another lead's crate —
outside "Crate: crates/lucina-agentd only", and the gate that checks whole touched files would then
also own that file's five rustfmt findings — so it is reported, not done here. What can be proven is
the rest: with the dependency kept out of the lint (`--no-deps`) the same command reaches this crate,
and its result is run by the lead's verify after this commit; results in lane status.

## Not done here, and why

- **The gateway line.** `daemon_path` (`crates/secretary-server/src/agents.rs:286`) maps
  `/v1/agents/summary` → `/agents/summary` already: `summary` is not in the `TOP` list at `:85`, and
  a path whose first segment is not in `TOP` goes out as `format!("/agents{rest}")` (`:303`). Read,
  not tested: a unit test there is one line in `paths_follow_the_contract` (`:464`), but the gate
  checks the whole touched file and `agents.rs` carries 32 rustfmt findings of its own (`rustfmt
  --edition 2021 --check`) — formatting a file outside this crate for someone else's change is not
  mine to do. Left for whoever touches the gateway next.
- **The clients.** Juno (`web/src/views/Agents.tsx:63`), the desk (`web/src/views/Desk.tsx:107`) and
  the phone (`ios/Secretary/Features/Agents/AgentsAPI.swift:16`) still count list rows. Another lead
  owns that change; they now have one route to read.
- **Integration tests.** None added: the count is pure and the route is three lines over it, so the
  unit tests cover both without a daemon and without the kill binary.
