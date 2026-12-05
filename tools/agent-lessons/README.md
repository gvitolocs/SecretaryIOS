# agent-lessons

The nightly learner (LA-C085, `docs/design/agent-lessons.md`). Once a night it reads how Lucina
Agents was used — the lane run records, agentd's run store and the id store — computes the numbers
worth watching, writes a dated report and the one short page a day the coordinator reads, and for a
finding that crossed a stated threshold it writes a proposal package. **It reports and proposes only.** It changes no rule, no gate, no config and no
line of code, and it applies nothing it proposed. It reads metadata only: never a message, a prompt,
a transcript or a diff. It writes only under `--out`.

## Build and run

Standalone, outside the workspace, like `tools/deploy-guard`:

```sh
cargo build --release --manifest-path tools/agent-lessons/Cargo.toml
cargo test  --manifest-path tools/agent-lessons/Cargo.toml
agent-lessons [--lane-dir DIR] [--state-dir DIR] [--out DIR] [--date YYYY-MM-DD] [--window-days N]
```

Exit codes: `0` a report was written and nothing crossed a line, `1` proposals were raised, `2` bad
arguments or an `--out` it cannot write. No dependencies, no network, no clock, no environment: the
same records always give the same bytes, which is what `tests/determinism.rs` is for.

## What it reads, and what it gives back

`<lane-dir>/<run>/status.json`, `<state-dir>/work/jobs.json`, `<state-dir>/ids/ids.jsonl` — states,
timestamps, counts, ids, lane names, exit codes, and a guideline hash if a record ever carries one.
`spec.md`, `run.out`, `run.err`, a transcript, a diff and a repository file are never opened; the
fixtures hold `CANARY` in every text field and a test fails if the word appears in any output.

Under `--out`: `report-<date>.md`, `package-<date>.md`, and `proposals/<slug>/{proposal.md,evidence/metrics.csv,check.md}`
for each finding that crossed a threshold. A proposal is text: what is proposed, the measured numbers,
the alternative, the risk, and how the owner would know it worked. Nothing in the output tree is a
diff, a patch, a script or a unit.

`package-<date>.md` is the one short page a day (LA-C087): at most five of the findings that crossed a
line, ranked by the runs, attempts or records a change would save in the window — the threshold code
breaking a tie, the rule printed on the page — each one paragraph with its measured numbers, its ask,
its mechanical check (`M15 measured = agent records read`) and the path of its proposal directory. It states at
the top that nothing was applied and that rules change only through the coordinator. Findings ranked out
of the page keep their full packages, and a night that crossed nothing writes a page that says so.

`M15` — which guideline version a run saw — is **not measured**: the version is written on the agent
records the daemon starts (`agents.db`, `guidelines_hash`), and this job reads only the lane run records,
agentd's `work/jobs.json` and the id ledger. A row of `jobs.json` is a lane run, so it carries none by
design and is no evidence of a missing version; `T11` crosses nothing until some change gives this job the
agent records. Entries under `<lane-dir>` whose name starts with `_` are lane's own bookkeeping and are
skipped, not counted as records it could not read.

## Deploy

Files only, as of 2026-12-01: `deploy/lucina-agent-lessons.service` and `.timer` (a user timer at
03:10 `Europe/Copenhagen`, `ProtectSystem=strict`, `ProtectHome=read-only` with `ReadWritePaths` for
`--out` alone, `PrivateNetwork=yes`, `Nice=19`, `CPUWeight=10`). Nothing has been copied to
`~/.local/bin`, nothing has been enabled, started or reloaded — the units are written so the owner can
read the sandbox before anything runs inside it. `docs/design/agent-lessons.md` says what the report
cannot say yet and which thresholds the nightly uses.
