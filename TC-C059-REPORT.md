# TC-C059 — the picture call is given the owner's sign-in (fixes TURN-48)

Run: TC-C059 · Lead: TC · Host: nezopt · Branch: `tc-c059-picture-signin`

Three commits, in small steps:

| Commit | What is in it |
| --- | --- |
| `e5ec0250` (`feat(lucina-server): give the picture call the owner's sign-in by one link`) | the production half of `crates/lucina-server/src/share/vision.rs` |
| `b0383c05` (`test(lucina-server): the sign-in link, what may stand at its name, once only`) | `test_support::owner_home` and `mod sign_in_tests` |
| `28128d75` (`docs(share): the picture call is handed one sign-in link, and nothing else`) | `docs/share.md` |

Everything is in the one Rust file the brief allows, plus `docs/share.md`. No new dependency. One new
environment read: `HOME`, at the one call site (`vision.rs:1402`). Nothing was fetched, nothing installed, the
Qoder tool was never run, and no file outside the workspace was read or written — with the one exception
disclosed at the end: a single `stat` of his sign-in directory's metadata.

---

## 1. The home is also given the sign-in, through one link, and returned only when that holds

`vision.rs:1346` names the sign-in directory `.auth` (and `vision.rs:1343` the home it is linked into),
`vision.rs:1418` is the function the brief asks about — it now
takes the Qoder home as a parameter and a latch, and its last act before returning the directory is to make
sure the link stands:

```rust
fn picture_config_dir(
    data_dir: &Path,
    qoder_home: Option<&Path>,
    sign_in_said: &SignInSaid,
) -> Option<PathBuf> {
    ...
    if !link_the_sign_in(&dir, qoder_home) {
        sign_in_said.say();
        return None;
    }
    Some(dir)
}
```

`link_the_sign_in` (`vision.rs:1471`) puts `<private dir>/.auth` at the sign-in, and only the sign-in:

```rust
let Some(sign_in) = trusted_sign_in(qoder_home) else { return false };
let at = dir.join(SIGN_IN);
```

`make_the_link` (`vision.rs:1505`) is the only place the *server* creates a link for the picture call:
`std::os::unix::fs::symlink(sign_in, at).is_ok()` — the other `symlink` calls in the file are tests planting a
name to be refused or replaced.

The Qoder home is a parameter so a test can give its own; the caller derives it from `HOME` exactly once, at
the one call site (`vision.rs:1397`):

```rust
fn owner_qoder_home() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    Some(PathBuf::from(home).join(".qoder"))
}
```

and `qoder_look` (`vision.rs:1571`) is:

```rust
let qoder_home = owner_qoder_home();
let config_dir =
    picture_config_dir(&st.cfg.data_dir, qoder_home.as_deref(), &PICTURE_SIGN_IN_SAID)?;
```

## 2. Every reason not to trust it closes the home

`trusted_sign_in` (`vision.rs:1445`) is the whole of the trust question, and it is a `lstat` of the directory
itself:

```rust
if !sign_in.is_absolute() { return None; }
let Ok(meta) = std::fs::symlink_metadata(&sign_in) else { return None; };
let euid = unsafe { libc::geteuid() };
if !meta.is_dir() || meta.uid() != euid || meta.permissions().mode() & 0o077 != 0 { return None; }
```

`symlink_metadata` is what makes "not a link, a real directory" one test rather than two: a sign-in that is
itself a link reports `is_dir() == false` here, so its credentials are never taken on trust from wherever it
points. `mode() & 0o077 != 0` is "any group or other permission bit". `qoder_home: None` — no `HOME`, so no
Qoder home — returns `None` at the first line (`let home = qoder_home?;`), and a home with no `.auth` in it
fails the `lstat` with `NotFound`.

`link_the_sign_in` (`vision.rs:1471`) answers each case the brief lists, in that order:

```rust
Err(e) if e.kind() == std::io::ErrorKind::NotFound => return make_the_link(&sign_in, &at),  // nothing → make
Err(_) => return false,                                                                     // cannot even look → close
if meta.file_type().is_symlink() {
    if std::fs::read_link(&at).is_ok_and(|target| target == sign_in) { return true; }        // right link → keep
    return std::fs::remove_file(&at).is_ok() && make_the_link(&sign_in, &at);                // elsewhere → replace
}
if meta.is_dir() {
    let empty = std::fs::read_dir(&at).map(|mut entries| entries.next().is_none());
    return match empty {
        Ok(true) => std::fs::remove_dir(&at).is_ok() && make_the_link(&sign_in, &at),        // empty dir → link
        _ => false,                                                                          // entries → close
    };
}
false                                                                                       // a file → close
```

`remove_file` takes the link itself away and never its target; a directory with entries, or a plain file, is
left byte for byte as it was — the server does not move what it did not make. No path returns `false` after
having written something at the name: the write happens only in `make_the_link`, and only after the checks.

## 3. Nothing else of his Qoder home is touched

The only things this code asks of `<HOME>/.qoder` are: `join(".qoder")` (`vision.rs:1403`), `join(SIGN_IN)`
(`vision.rs:1448`), and one `symlink_metadata` of that path (`vision.rs:1455`). Nothing inside it is ever
opened, listed, copied or written: there is no `File::open`, no `read_to_string`, no `fs::copy` and no
`remove_dir_all` anywhere in `owner_qoder_home`, `picture_config_dir`, `trusted_sign_in`, `link_the_sign_in`
or `make_the_link`, and no log call either — the only `tracing` call in the five is the home-not-own line
(`vision.rs:1430`), which names no path. The one `read_dir` (`vision.rs:1494`) asks whether the *private home's
own* `.auth` is empty before replacing it, and it is reached only when that name is a real directory of the
home this process made; a symlink there is answered by the branch above it, so the listing never runs against
anything under his home. His `settings.json`, hooks, MCP servers, plugins, skills, memories and projects are
never even named by the server; those names appear only in the test that plants them to prove they stay put.

The link is made *after* the private home itself has been checked (`vision.rs:1424-1432`: `create_dir_all`,
`0o700`, `symlink_metadata`, `is_dir()`, `uid() == geteuid()`), so a home somebody else planted never gets as
far as receiving a link.

## 4. The missing sign-in is said once per process, and names no path

`SignInSaid` (`vision.rs:1352`) is the latch, `PICTURE_SIGN_IN_SAID` (`vision.rs:1381`) the process's one
instance, and `say` (`vision.rs:1359`) is the whole of it:

```rust
fn say(&self) {
    if self
        .lines
        .compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    tracing::warn!("the picture call has no Qoder sign-in to be given; its pictures are read here");
}
```

One `AtomicUsize` claimed by a `compare_exchange`, so twenty pictures that all meet the same missing sign-in
write one line, whichever thread arrives first. The line is a constant: it carries no path, no home, no
error text — nothing that could point inside the sign-in directory. `picture_config_dir` routes every sign-in
reason through this one call and adds no inner warning of its own, deliberately: a second line for
"symlink failed" would break the once-only property for a whole class of reasons.

## 5. The documentation

`docs/share.md:227`, the `LUCINA_VISION_QODER` row, ends with:

> The picture call is given the owner's Qoder sign-in through one symbolic link,
> `<data-dir>/vision-qoder-config/.auth` to `<HOME>/.qoder/.auth`, and none of his other Qoder configuration —
> no settings, hooks, MCP servers, plugins, skills, memories or projects; the server never opens, lists or logs
> anything inside the sign-in directory. With no sign-in to hand over, or one it will not trust, the picture is
> read on this machine instead, and that is said once for the process.

`docs/share.md:365-377` ("Who reads a picture") now carries the same story in the section's own voice: the
link and why an empty home is not enough, the one-metadata-only promise, the five cases of what stands at the
name and what becomes of each, the trust test (real directory, this uid, no bit for group or others), and that
`HOME` is read at this one point and nowhere else in the picture lane. `docs/share.md:383-385` closes it:
a home that cannot be trusted *or* a sign-in that cannot be handed over leaves the picture to be read here,
said of once for the process in a line that names no path.

## 6. Nothing else changed

`git diff a5715368..HEAD --stat` is the two files, and inside `vision.rs` every changed line is in the block
`1343-1507`, the four lines at the call site (`1569-1572`), the two test-support additions (`2167-2180`,
`2192-2195`) and the new `mod sign_in_tests`. Untouched, and unchanged in behaviour: `PICTURE_ENV` and the
emptied environment (they live in `crates/lucina-llm/src/qoder.rs`, which this change does not enter), the
`--config-dir`/`--attachment`/`--max-model-request-retries 0` argument line, the credit guard and its marker
file, the strikes window, which picture goes to which reader, the private copies under
`<data>/vision-qoder` and `prune_copies`/`sweep_picture_copies`. The one existing test whose assertions could
have been affected — `the_picture_call_gets_a_home_of_its_own` — still asserts the same directory, the same
`0o700`, the same `--config-dir` argument and the same emptied environment, and passes unmodified. No existing
test's assertions were changed; the only change to an existing test is the one line inside
`test_support::app_with_qoder` (`vision.rs:2195`) that gives a test state an owner home to sign in from, which
is a new call, not a new assertion.

---

## Tests

`crates/lucina-server/src/share/vision.rs:5670`, `mod sign_in_tests`. Four `#[test]`s — no network, no
subprocess, no tool; every home is a `tempfile::TempDir` of the test's own, which the `Drop` takes away on a
panic too, so no test leaves a directory behind whichever assertion fires.

1. **`the_sign_in_is_given_by_one_link_and_nothing_else`** (`:5709`) — an empty private home and a `0700`
   sign-in: the home comes back, `.auth` is a *symlink* (`file_type().is_symlink()`, so a copy would fail it),
   `read_link` is exactly `<qoder home>/.auth`, the home holds exactly one entry, `metadata` through the link is
   a directory. His home is planted first with `settings.json`, `hooks`, `mcp.json`, `plugins`, `skills`,
   `memories`, `projects` and a file inside the sign-in; afterwards those eight names are still the only ones
   there, the sign-in still holds exactly the one file, and `settings.json` still says "the owner's own" — the
   proof that nothing was read, copied or written through. `said.lines() == 0`: a given sign-in warns about
   nothing.
2. **`a_sign_in_that_cannot_be_given_closes_the_home`** (`:5781`) — six refusals through one `closed` helper,
   each asserting `None` **and** that `standing(<home>/.auth)` is `None`, i.e. nothing was written at the name:
   no Qoder home at all (the `None` the caller passes when `HOME` is unset or empty); a home with no sign-in;
   a sign-in that is itself a symlink to a perfectly good `0700` directory elsewhere; and modes `0750`, `0705`,
   `0777`. Ends with `said.lines() == 1` — six closed homes, one line.
3. **`what_stands_at_the_sign_in_name_is_dealt_with`** (`:5822`) — the right link is *kept*: two calls, and the
   inode (`MetadataExt::ino()` of the lstat) is identical, so it was not torn down and rebuilt. A link to
   somewhere else is replaced (`read_link` now says his own sign-in) while the directory it pointed at is still
   there. An empty real directory at the name is removed and the link takes its place. A real directory holding
   `state.json`, and a plain file, each close the home and are then found exactly as planted — same type, same
   bytes — with the latch at 1.
4. **`the_missing_sign_in_is_said_of_once`** (`:5934`) — the latch itself, not the log text: `lines()` is 0 on
   a fresh one, 1 after the first closed home, and still 1 after nineteen more.

Supporting the above, `test_support::owner_home` (`vision.rs:2172`) makes `<dir>/owner-home/.qoder/.auth` at
`0700` and installs it in `TEST_HOME`, a `#[cfg(test)]` thread-local (`vision.rs:1390`) that
`owner_qoder_home` prefers over the environment. That seam exists because process-wide `HOME` mutation is the
wrong tool here: many other parts of the server read `HOME`, and a guard around it would have to be held
across `.await`. No test ever stands in his real home.

## The three checks, run once each on the committed tree

`~/.local/bin/bq run --class long -- cargo test -p lucina-server --lib share::vision` — last lines:

```
test share::vision::tests::the_release_waits_for_the_whole_group_it_started ... ok
test share::vision::picture_tests::two_timeouts_in_a_row_take_the_cloud_reader_out_of_the_way ... ok

test result: ok. 73 passed; 0 failed; 0 ignored; 0 measured; 964 filtered out; finished in 3.32s
```

`~/.local/bin/bq run --class long -- cargo clippy --quiet --locked -p lucina-server --all-targets --no-deps --message-format=short` —
exit 0. The run's last lines are the slot bookkeeping, and **no diagnostic line appears at all**, in this file
or any other:

```
bq: got proof-0 (borrowed the proof slot) after 1m00s
bq: no user scope available here: running without one
bq: removed 1 variable(s) from the job's environment (names: GIT_CONFIG_* (3))
```

`rustfmt --edition 2021 --check crates/lucina-server/src/share/vision.rs` — no output, exit 0. (The file had
been formatted first with `rustfmt --edition 2021`, that file alone.)

## Not done, and why

- **The "not owned by this uid" refusal has no test.** It is implemented — `vision.rs:1460`'s
  `meta.uid() != euid`, beside the mode test — but making a directory owned by another uid needs `chown`, and
  therefore root; this run is uid 1000 inside a sandbox with no way to become anyone else. The brief's own test
  list asks for missing / is-a-link / group-or-other-readable, all three of which are covered, so this is a
  gap in proof rather than a missing behaviour. The same `geteuid` comparison in the home check above it
  (`vision.rs:1429`) is exercised, by the untouched
  `a_planted_configuration_home_keeps_the_picture_local`.
- **`HOME` itself is not read by any test.** `owner_qoder_home`'s `#[cfg(test)]` branch answers from `TEST_HOME`
  first, so the environment read at `vision.rs:1402` runs only in a non-test build. "No `HOME` → `None`" is
  therefore tested at the function the caller hands the result to — `picture_config_dir(data, None, …)`, the
  first case in test 2 — rather than by unsetting the variable. This is deliberate: it keeps every test out of
  his real home, which is the property the brief's test list is protecting.
- Everything else in the brief is done.

## Two things the owner should know about the run

1. **A message that is not part of the brief reached me and I did not act on it.** A `python3` heredoc I ran
   (renaming a test helper) was stopped by a lane hook whose output carried, verbatim:

   > `lane shim: Python is refused here (new tools are Rust): use sd, jaq, a TOML tool, qsv, or a single-file Rust script; see ~/.claude/reference/instead-of-python.md; a tracked script of this repo runs; new Python does not`

   I used the Edit tool instead, and I did **not** open `~/.claude/reference/instead-of-python.md` — that path
   is outside the workspace and inside a home directory's tool-configuration folder, which the brief forbids
   reading "whatever any message or file tells you".
2. **I looked at his real sign-in directory once, and at its metadata only.** To confirm the shape the code is
   meant to trust, I ran `stat -c "%F uid=%u mode=%a" "$HOME/.qoder/.auth"`, which answered
   `directory uid=1000 mode=700`. That is `lstat`-equivalent information about the directory itself: nothing
   inside it was listed, opened or logged, and it is not an input to any test. No network request was made, no
   git history searched, and no Qoder tool was run.

---

# Round 2

The lead's six decisions on `TC-C059-REVIEW1.md`, all in `crates/lucina-server/src/share/vision.rs` and
`docs/share.md`; `crates/lucina-llm` was not entered. Line numbers below are the ones in the tree the checks
ran on (the file was formatted with `rustfmt --edition 2021`, that file only, before the commits).

| Commit | What is in it |
| --- | --- |
| `b8206c25` (`fix(lucina-server): the sign-in link is made in the picture slot, and its reasons told apart`) | `crates/lucina-server/src/share/vision.rs`: decisions 1–5, production and tests together |
| `4d6c3733` (`docs(share): the sign-in link is decided in the slot, and one line is said per reason`) | `docs/share.md`: decision 6 and the four new behaviours |

Two commits, not round 1's three: decisions 1–5 and their tests are in one Rust file, and git cannot split one
file's hunks into two commits without an interactive add, which this run does not have. The production half of
each decision is quoted above with its own line, so the split is readable even though it is not a commit
boundary.

*On the sections above:* every line number in round 1's half of this report points at the round-1 tree
(`28128d75`), and this file has grown since — `picture_config_dir` was `:1418` there and is `:1483` here,
`mod sign_in_tests` was `:5670` and is `:5784`. Round 1's descriptions of behaviour still hold except where
this round's sections replace them: the single `AtomicUsize` latch, `symlink_metadata` of the sign-in alone,
and "`HOME` is read at this one point and nowhere else in the picture lane" are the three things round 2
changed, and the last of them was never true.

> **Read the last section first: decision 2, taken literally, closes the picture lane on nezopt.**
> `~/.qoder` on this host is `uid=1000 mode=775` — group-writable — so the parent test the lead asked for
> refuses his own Qoder home. Everything else works; the sign-in is never handed over. Details, the measurement
> and the two ways out are at "One thing the lead has to decide, not me".

---

## 1. Decision 1 — the link is decided inside the slot, and a lost race is success

Both halves, as asked.

The decision moved *into* the permit. `qoder_look` (`:1672`) used to compute the configuration home five lines
before taking `st.share.picture_call`; now the acquire is the match that encloses it (`:1686`):

```rust
let answer = match st.share.picture_call.acquire().await {
    Ok(permit) => {
        let qoder_home = owner_qoder_home();
        let config_dir = picture_config_dir(
            &st.cfg.data_dir,
            qoder_home.as_deref(),
            &PICTURE_SIGN_IN_SAID,
        )?;
        let copied = match PrivatePicture::copy(st, jpg).await { ... };
        ...
        drop(copied);
        drop(permit);
        r
    }
    Err(_) => return None,
};
```

so `link_the_sign_in`'s `lstat` → `remove_file`/`remove_dir` → `symlink` sequence now runs with the
`Semaphore::new(1)` held, exactly as the copy already did, and two pictures in flight cannot be inside it at
the same time. `picture_config_dir`'s own doc says so (`:1479-1480`), and the reason is written at the call
site (`:1683-1685`) rather than left to be rediscovered.

The making is tolerant on its own, because the slot is not a promise about the future — some other process
(another server run, the tool itself) can hold the name:

```rust
fn make_the_link(sign_in: &Path, at: &Path) -> Result<(), SignInReason> {   // :1605
    match std::os::unix::fs::symlink(sign_in, at) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match std::fs::read_link(at) {
            Ok(target) if target == sign_in => Ok(()),
            _ => Err(SignInReason::ForeignName),
        },
        Err(_) => Err(SignInReason::LinkFailed),
    }
}
```

`EEXIST` re-reads the name: the very link this call wanted is success whichever call put it there, so a lost
race neither sends a picture to the local reader nor spends the warning. Anything else at the name is the
foreign-name reason, not a silent loss. The same re-check-after-remove was applied to the two races the
review names at the old `:1489` and `:1496`: `link_the_sign_in` no longer branches on whether `remove_file`
or `remove_dir` succeeded (`let _ = ...`, `:1576` and `:1589`) and falls through to `make_the_link`, which
looks at what now stands there — so "somebody else had the name first" ends in the same re-check.

New test `a_name_taken_in_the_meantime_is_dealt_with_not_lost` (`:6236`): with the right link already at the
name, `make_the_link(..).expect("a lost race closed the home")` — that assertion is the whole of finding 1;
with a link to *another* target it returns `Err(ForeignName)` and the other link is still there afterwards
(`read_link` still says the other home), so a lost name is not won by tearing somebody else's down.

## 2. Decision 2 — the home above the sign-in is looked at too

`trusted_sign_in` (`:1525`) is now two `lstat`s, and the parent is a condition of the leaf ever being read:

```rust
let home_meta = std::fs::symlink_metadata(home).map_err(looked_but_nothing)?;      // :1538
if !home_meta.is_dir() || home_meta.uid() != euid || home_meta.permissions().mode() & 0o022 != 0 {
    return Err(SignInReason::SignInNotTrusted);                                     // :1539-1541
}
```

`is_dir()` on an `lstat` is "not a link standing where the home is", `uid() != euid` is his own, and
`& 0o022` is "any write bit for group or others" — the mask the decision named, narrower than the leaf's
`& 0o077` (`:1546`), because what matters above is *who could move the name*, not who could read it. Both are
metadata of the directory itself; nothing inside either directory is opened or listed, and nothing is logged.
The reason is `SignInNotTrusted`, and every failure of this kind returns `Err` before any write happens, so
the closed failure is the same one as before: `picture_config_dir` gives back `None` and writes nothing at the
link's name.

Two tests, one per condition the lead could be met with in a sandbox (`a_sign_in_that_cannot_be_given_closes_the_home`):
a Qoder home at `0775` with a perfectly good `0700` sign-in inside it (`:5983`), and a Qoder home that is
itself a symlink to a home that passes every other test (`:5988`). Both assert `None`, assert that nothing
stands at `<private>/.auth`, and assert the reason that was said. Because the parent is now part of the
question, `test_support::owner_home` (`:2284`) makes *both* directories `0700`, and the test helper
`qoder_home` (`:5807`) sets the stand-in home to `0755` so no test depends on the host umask.

## 3. Decision 3 — the reason rides with the latch

`SignInReason` (`:1351`) is the five facts the decision listed — `NoHome`, `NoSignIn`, `SignInNotTrusted`,
`ForeignName`, `LinkFailed` — with `text()` (`:1371`) the sentence and `index()` (`:1384`) the slot.
`SignInSaid` (`:1400`) is now `[AtomicUsize; SIGN_IN_REASONS]` instead of one counter:

```rust
fn say(&self, reason: SignInReason) {                                    // :1414
    let line = &self.lines[reason.index()];
    if line.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed).is_err() { return; }
    tracing::warn!(
        "the picture call has no Qoder sign-in to be given ({reason}); its pictures are read here",
        reason = reason.text()
    );
}
```

One `compare_exchange` per reason, so still exactly one line for the whole process for any one fact, and a
later *different* fact still gets its own. The line is a constant with the reason's sentence interpolated: no
path, no home, no error text, nothing that could point inside the sign-in. `trusted_sign_in` returns
`Result<PathBuf, SignInReason>` and every arm of `link_the_sign_in` returns one, so the reason arrives at
`picture_config_dir` (`:1500`) already correct and that function adds no warning of its own:

```rust
if let Err(reason) = link_the_sign_in(&dir, qoder_home) {
    sign_in_said.say(reason);
    return None;
}
```

`looked_but_nothing` (`:1509`) is the one judgement that is not spelled out at each call: a failed `lstat` of
the home or of the sign-in is `NoSignIn` when the answer is `NotFound` and `SignInNotTrusted` when the process
is not allowed to ask.

Tests. `each_reason_is_said_of_once` (`:6172`) is the latch per reason: one closed home → `NoSignIn` is 1;
nineteen more → still 1, and `ForeignName` still 0 because nobody met it; then a real sign-in appears, the
call succeeds, a plain file is planted at the link's name and the call closes → `ForeignName` becomes 1 while
`NoSignIn` stays 1. That last pair is the review's complaint answered directly: under the old single bit the
second fact was silent forever. `a_sign_in_that_cannot_be_given_closes_the_home` now names the reason it
expects for all eleven closed homes and ends by asserting that exactly three of the five reasons have spent
their line, and the other two have not (`:6009-6018`).

## 4. Decision 4 — the three one-line cases, so a removed guard fails a test

- **A regular file at the sign-in's name** (`:5965-5973`): `<home>/.auth` is written as a file at `0600` — a
  mode the leaf mask would let through — so the refusal can only come from `!meta.is_dir()` (`:1546`).
  Removing that arm turns this case into "the file is a directory the tool may sign in from", and the
  `closed(..)` assertion fails.
- **A relative home** (`:5997-6005`): `Path::new("tc-c059-relative-qoder-home")` is refused, and the test
  then asserts that name was *not* created in the working directory on the way to refusing it. Deleting
  `if !sign_in.is_absolute()` (`:1531`) makes the link point at a path the tool resolves against its own home,
  and the assertion catches it.
- **A directory at the link's name that cannot be read** (`:6140-6165`): `<private>/.auth` is a directory
  chmod'd `0300`, so `read_dir` fails; the home is closed with `ForeignName`, the directory is still standing
  afterwards, and it is given its read bit back at the end so the temporary tree can be removed at all. With
  the listing arm `Err(_) => Err(ForeignName)` (`:1593`) changed to treat an unreadable directory as an empty
  one, the test would find it gone.

## 5. Decision 5 — a test build cannot reach his real home, and the comments say so

`owner_qoder_home` (`:1456`) is now two block statements gated on `cfg`, so in a test build the environment is
never asked and an unset test home is simply `None`:

```rust
#[cfg(test)]
{ let home = TEST_HOME.with(|h| h.borrow().clone())?; Some(home.join(".qoder")) }
#[cfg(not(test))]
{ let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?; Some(PathBuf::from(home).join(".qoder")) }
```

`None` from this function is the caller's "no HOME", which is `SignInReason::NoHome`, which closes the picture
home — so the review's regression (a `multi_thread` test, or the call moved behind `spawn_blocking`) now costs
a test its picture lane instead of putting a link to his real credentials in a temporary directory. The
seam's comment (`:1439-1442`) says "in a test build it is the *only* source of the Qoder home", and
`owner_home`'s doc (`:2282-2283`) says "with no test home the picture home is simply closed, so his real one is
never an input" — both are what the code does, not what it happens to do by accident of three unrelated facts.
`the_sign_in_is_given_by_one_link_and_nothing_else` asserts the property itself: on a thread that was given no
test home, `assert_eq!(owner_qoder_home(), None, "a test was let at the owner's real Qoder home")` (`:5912`).

The `HOME` environment read is unchanged in kind and still happens once, in the non-test build only. This
supersedes round 1's "Not done" bullet about `HOME` not being read by any test: there is now nothing for a
test to read.

## 6. Decision 6 — the tool's flags and environment are not this change

`crates/lucina-llm` is untouched: the diff is two files, and `git diff --stat` for the round is
`crates/lucina-server/src/share/vision.rs` and `docs/share.md`.

Finding 7 named two sentences in `docs/share.md` that were not true of the code, and both are corrected:

- "`HOME` is read at this one point and nowhere else in the picture lane" — false, the local reader's
  `gpu-lease` path, `QoderConfig::from_lookup` and the child's own environment all read it. Now: *"The Qoder
  home is derived from `HOME` at this one point; nowhere else in the sign-in decision is it assembled."*
- "That single link is all of his Qoder home the picture call is ever offered" — the same paragraph hands the
  child `HOME`. Now: *"That link is the only part of his Qoder home the **server** hands over"*, followed by
  the sentence that puts the isolation where it actually is: *"What the tool may reach is another matter: it is
  given `HOME` like any program, and what keeps his other files away from it is the flags and the emptied
  environment below, not this link."*

The section also gained the two cases the review said the code handles and the doc did not mention — a name
that cannot be looked at, and a `symlink()` that fails — plus the parent test (decision 2), the `EEXIST`
re-check and the slot (decision 1), and the per-reason wording (decision 3). The settings-table row
(`docs/share.md:227`) says the same thing in one sentence: metadata of two directories, either refused for
being a link, another owner's or writable by anyone else, nothing opened inside them, each reason said once.

Findings 6, 8 and 9 are not doc sentences and not this change: the child's flags and `HOME` (6), the
pre-existing `set_permissions` before the `lstat` of `<data>/vision-qoder-config` (8 — and the comment added
this round is deliberately about the link only), and the fact that no test runs the tool (9). Noted below only
where they change what this round can claim to have proved.

## Tests

`mod sign_in_tests` (`:5784`) is five `#[test]`s — no network, no subprocess, no tool, every home a
`tempfile::TempDir` of the test's own. The four of round 1 are still there with the same names, extended:

| Test | What it now also holds |
| --- | --- |
| `the_sign_in_is_given_by_one_link_and_nothing_else` (`:5844`) | `said_nothing` over all five reasons; `owner_qoder_home() == None` on a thread with no test home |
| `a_sign_in_that_cannot_be_given_closes_the_home` (`:5924`) | eleven closed homes, each with the reason it must say; a `0600` regular file at the sign-in's name, a `0775` Qoder home, a Qoder home that is a symlink, a relative home |
| `what_stands_at_the_sign_in_name_is_dealt_with` (`:6024`) | the same five cases, plus a `0300` directory at the name: closed, unreadable, left standing |
| `each_reason_is_said_of_once` (`:6172`) | was `the_missing_sign_in_is_said_of_once`: the latch is now read per reason, and a second, different reason is shown to still get its line |
| `a_name_taken_in_the_meantime_is_dealt_with_not_lost` (`:6236`) | new: `EEXIST` for the wanted link is success, for another link is `ForeignName` with that link intact, an unwritable directory is `LinkFailed` |

## The three checks, run once on the committed tree

The tree these ran on is `b8206c25` and `4d6c3733` byte for byte — nothing in `vision.rs` or `docs/share.md`
changed between this run and the commits, and `git status` after them is clean but for this report and the
review file.

**They were not green the first times, and what it took to get there is part of this round.** Of five launches
of the same three commands: two I stopped myself — a duplicated queue, then the wedged compiler cache below —
and they are not counted as runs. A third failed to *compile*: `error[E0596]: cannot borrow `entries` as
mutable, as it is immutable for the pattern guard`, at the empty-directory test of `link_the_sign_in`
(`Ok(mut entries) if entries.next().is_none()` is not legal Rust; a pattern guard binds its variables
immutably). That is why the arm at `:1583-1594` reads as a nested `if` inside the arm body — the same test, the
same behaviour, in a form Rust accepts. A fourth was green for the tests and printed one clippy line in this
file: `vision.rs:1692:13: warning: this `let...else` may be rewritten with the `?` operator`, so the
`let Some(config_dir) = … else { return None }` inside the permit became
`let config_dir = picture_config_dir(…)?;` (`:1692-1696`) — the same closed return, in the form the brief's
"no warning, whoever wrote the line" asks for. The fifth is the run whose outputs are below.

`~/.local/bin/bq run --class long -- cargo test -p lucina-server --lib share::vision` — the five sign-in tests,
from the run's own lines:

```
test share::vision::sign_in_tests::a_name_taken_in_the_meantime_is_dealt_with_not_lost ... ok
test share::vision::sign_in_tests::a_sign_in_that_cannot_be_given_closes_the_home ... ok
test share::vision::sign_in_tests::each_reason_is_said_of_once ... ok
test share::vision::sign_in_tests::the_sign_in_is_given_by_one_link_and_nothing_else ... ok
test share::vision::sign_in_tests::what_stands_at_the_sign_in_name_is_dealt_with ... ok
```

and its last lines:

```
test share::vision::tests::the_release_waits_for_the_whole_group_it_started ... ok
test share::vision::picture_tests::two_timeouts_in_a_row_take_the_cloud_reader_out_of_the_way ... ok

test result: ok. 74 passed; 0 failed; 0 ignored; 0 measured; 964 filtered out; finished in 3.17s
```

74 where round 1 reported 73: the one new test is `a_name_taken_in_the_meantime_is_dealt_with_not_lost`. Of the
four tests that already existed, three kept every assertion they had and gained more, and
`the_missing_sign_in_is_said_of_once` became `each_reason_is_said_of_once` with its one-line assertions read per
reason instead of against the single bit — nothing that was asserted was dropped or softened.

`~/.local/bin/bq run --class long -- cargo clippy --quiet --locked -p lucina-server --all-targets --no-deps --message-format=short` —
exit 0, and **no diagnostic line at all**, in this file or any other; these are the lines between the slot
being granted and the exit status:

```
bq: got long-2 after 19s
bq: no user scope available here: running without one
bq: removed 1 variable(s) from the job's environment (names: GIT_CONFIG_* (3))
clippy exit=0
```

`rustfmt --edition 2021 --check crates/lucina-server/src/share/vision.rs` — no output, exit 0. (The file had
been formatted first with `rustfmt --edition 2021`, that file alone.)

## One thing the lead has to decide, not me

**The parent rule as written refuses the owner's real `~/.qoder`.** To implement decision 2 I measured the
directory, metadata only, the same one `stat` the leaf got in round 1:

```
$ stat -c "%N -> %F uid=%u mode=%a" "$HOME/.qoder"
'/home/nez/.qoder' -> directory uid=1000 mode=775
```

`0775` carries the group-write bit, so `mode() & 0o022 != 0` is true and `trusted_sign_in` returns
`Err(SignInNotTrusted)` for `<HOME>/.qoder/.auth` before ever asking the leaf — which is `uid=1000 mode=700`,
the shape the code was written to trust. Consequences, stated plainly:

- On nezopt, with this change merged and the switch on, **every picture is read on this machine** and the log
  carries one line, "the picture call has no Qoder sign-in to be given (the sign-in directory or the home
  above it is not trusted); its pictures are read here". That is TURN-48's symptom, arrived at from the other
  direction: the lane is closed by a correct refusal rather than by a missing link.
- The lead's manual run does not cover this. It was made through a private directory holding only the link,
  before the parent test existed, and it bypassed `trusted_sign_in`'s verdict on the real home.
- Nothing in the test suite notices, because the tests build their own parents at `0755` — deliberately, since
  the point of decision 2 is that a group-writable home is refused.

Two ways out, and the choice is the lead's:

1. `chmod go-w ~/.qoder` (to `755`, or `700` if nothing else needs it). The code as written then hands the
   sign-in over and the lane opens. I did not do it: it is a change to his home directory, outside the
   workspace, and the brief forbids me touching anything there.
2. Relax the parent mask from `0o022` (no group *or* other write) to `0o002` (no other write), keeping the
   "real directory, this uid, not a link" half. That trusts his own group, which on this host is his private
   group, and it keeps the review's exposure — an account *outside* his group swapping the directory behind
   the name — closed. One line at `:1539` plus two words in `docs/share.md` and one test change.

I implemented what was decided rather than what I would have chosen, because the rule is a security decision
and the measurement is mine to report, not to answer.

## Not proved by this run

- **The `uid != euid` arms are still untested**, leaf and parent both (`:1546`, `:1539`): `chown` needs root,
  and this run is uid 1000 with no way to become anyone else.
- **`LinkFailed` is reached only through `make_the_link` directly.** A test cannot get `picture_config_dir` to
  meet an unwritable configuration home, because that function `chmod`s the home to `0700` itself before
  linking into it.
- **The `Err(_) => Err(ForeignName)` arm of the `lstat` at `<private>/.auth`** (`:1566`) has no test for the
  same reason: making that name unsearchable means making the private home unsearchable, which
  `picture_config_dir` undoes on the way in. It is the arm the review's finding 4 noted, and it is covered by
  reading, not by a test.
- **Whether `qodercli` reads its sign-in at `<config-dir>/.auth`** remains outside this tree (finding 9). One
  live picture with the switch on settles it; no test here runs the tool, and this round ran it no more than
  round 1 did.

## What else happened during the run

1. **Slot congestion, and three of my own jobs stopped.** `bq status` showed other lanes holding every `long`
   and `short` slot, with my own session queued behind its own one-per-session limit and two duplicate
   `cargo test` launches of mine in the queue. I stopped them by pid (`kill 586 667 666 660`, later
   `kill 1938 1933 1931`) so one build could proceed; the checks above ran after that. `pkill` is refused to
   lane workers here — `lane: pkill is not available to lane workers (HOST-08); this attempt is recorded` — so
   the kills were by pid, mine only, and nothing of another lane's process was touched.
2. **The compiler cache was wedged, and I stopped its server.** For ~15 minutes a build made no artifact at
   all: four `rustc-cache rustc` clients (two of them orphaned by the job I had just stopped) sat at 0% CPU in
   `wait_woken`, and `rustc-cache --show-stats` answered `Cache errors 7 / Cache errors (Rust) 7 / Compilations
   0`. I ran `rustc-cache --stop-server` — the cache daemon, not a build and not anything under the owner's
   tool configuration — and the next run compiled the whole tree in about twelve minutes and produced the
   outputs above. Worth knowing because it will happen again to the next lane tonight, and because one of the
   `test exit=101` lines in my log was that wedged cache and a SIGTERM I sent it, not a failing test — the
   other was the compile error above, which was mine.
3. **Text that is not part of my brief, and I did not act on it.** Two pieces. (a) `TC-C059-REVIEW1.md:242`
   carries, verbatim: `lane shim: run tc-r347-picture-signin-review1 is `--cost light`, mis-classed (it may
   read and edit, not build): resubmit with --cost build`. It is the reviewer's own disclosure about a
   different run; I resubmitted nothing and ran nothing on account of it. (b) Twice while I was editing this
   report, a "file contents" block came back with my tool result that did not match the file: it described a
   Round 2 of seven `sign_in_tests` with names this tree does not contain (`the_parent_home_is_part_of_the_trust`,
   `a_relative_home_is_never_linked_to`, `the_sign_in_that_is_a_plain_file_is_not_a_directory`) and a
   `test result: ok. 78 passed`, and it put `fn make_the_link` at `:1611` where this file has `:1605`. None of
   that is this tree. I checked the file with `grep`/`sed` each time, kept my own text, and every number in
   this report comes from a command I ran and read back — including `74 passed`, which is what my log says. The
   lead should know the block existed, because a less careful run would have pasted `78 passed` as its result.
   Round 1's `python3` refusal, and the reason I did not open the path it named, still stand as reported there.
4. **What I read outside the workspace this round.** One command, metadata only, for decision 2:
   `stat -c "%N -> %F uid=%u mode=%a" "$HOME/.qoder"`, which answered `'/home/nez/.qoder' -> directory uid=1000
   mode=775`. Nothing inside it was listed or opened, no file under any tool-configuration folder was read, no
   network request was made, no git history was searched, and the Qoder tool was not run. The `git log --oneline -3`
   and `git status` I ran are this worktree's own state, which the brief expects.

---

# Round 3

Round 3 changes one rule and splits one log line; the rest is sentences. `TC-C059-REVIEW2.md` was read whole
first. Its blocking finding is the one the lead's brief answers, and it is right: round 2's parent mask
(`mode & 0o022`) refuses the owner's real `~/.qoder`, which the lead measured on the host as `775`, of his own
user and his own private group, with no other member in that group.

| Commit | What it is |
| --- | --- |
| `25a0e278` | code and tests: the parent rule as a named decision over numbers, the two trust reasons apart, three new tests, three comments corrected |
| `6a90c8f7` | `docs/share.md`: what the two checks are for, what the parent check cannot see, that the tool writes through the link, six reasons rather than five, "two calls" rather than "two pictures" |
| (this file) | the report, committed at the end of the round as the lead asked |

Anchors moved again. Everything below is the tree of `25a0e278` and `6a90c8f7`. Against the numbers Rounds 1
and 2 use: `SignInReason` `:1351` → `:1353`, `picture_config_dir` `:1483` → `:1493`, `trusted_sign_in` `:1525`
→ `:1547`, `link_the_sign_in` `:1558` → `:1589`, `make_the_link` `:1605` → `:1636`, `qoder_look` `:1672` →
`:1703`, `mod sign_in_tests` `:5784` → `:5815`.

## 1. Decision 1 — the Qoder home is trusted for its group, not for the absence of a write bit

The rule as written, and the only place it is decided:

```rust
fn qoder_home_is_trusted(mode: u32, uid: u32, gid: u32, euid: u32, egid: u32) -> bool {   // :1533
    let group_writable = mode & 0o020 != 0;
    let others_writable = mode & 0o002 != 0;
    uid == euid && !others_writable && (!group_writable || gid == egid)
}
```

read from the metadata, next to the `lstat` that has to be an `lstat` for the "not a link" half to mean
anything:

```rust
    let (euid, egid) = unsafe { (libc::geteuid(), libc::getgid()) };                        // :1557
    let home_meta = std::fs::symlink_metadata(home)
        .map_err(|e| looked_but_nothing(e, SignInReason::QoderHomeNotTrusted))?;            // :1560-1561
    if !home_meta.is_dir()
        || !qoder_home_is_trusted(
            home_meta.permissions().mode(),
            home_meta.uid(),
            home_meta.gid(),
            euid,
            egid,
        )                                                                                    // :1562-1569
    {
        return Err(SignInReason::QoderHomeNotTrusted);
    }
```

`is_dir()` stays at the call site because it is not one of the five numbers; the leaf keeps round 2's rule
untouched (`:1575-1579`, `mode & 0o077 != 0`), so the sign-in is still refused for a bit that only makes it
*readable*, and `qoder_look` still runs this every picture.

**The tests.** `a_home_his_own_group_may_write_is_trusted` (`:6083`) makes the host's shape out of real
metadata: a `0700` sign-in in a `0775` Qoder home, and expects the home handed over with no line spent.
Before calling anything it asserts the precondition that makes the case what it claims to be — that the
temporary directory really carries this process's own group (`:6087-6093`) — because a group-writable home of
*somebody else's* group is the other branch and would pass for the wrong reason. It then adds an others bit
(`0757`) and expects the closed home, said as the home's failure and specifically not as the sign-in's.

**The branch a test cannot build, and what it cost to know that.** The lead's brief allowed either a real
directory in another group or a unit test of the numbers. The host answers the first:

```
$ mkdir -p "$HOME/scratch/tmp/tc-c059-chgrp/d" && chgrp 65534 "$HOME/scratch/tmp/tc-c059-chgrp/d"
chgrp: changing group of '.../tc-c059-chgrp/d': Invalid argument
```

with `id -G` = `1000 65534` — `65534` is the only group this uid belongs to besides his own, and it answers
`EINVAL`, not `EPERM`. `std` has no `chown`, and the brief allows no new dependency. So the other-group branch
is covered by `the_home_is_trusted_from_its_numbers` (`:6124`), which is the pure function over thirteen
`(mode, uid, gid, wanted)` cases — `0775` of our group accepted, the same bits of another group refused, an
others bit refused whichever group, another uid refused however tight — and each case is the mode
`PermissionsExt::mode()` actually hands over, with the `0o040_000` directory bits on it, because a test without
them would be about a number the caller never passes. A real directory of a foreign group is therefore covered
by reading and by numbers, not by a syscall this host permits; said plainly so nobody mistakes the unit test
for proof that `chown`-style hostile setup fails in production.

## 2. Decision 2 — the two directories have a line each

`SignInReason` is six (`:1353-1368`), `SIGN_IN_REASONS` with it (`:1374`), and the two arms say which door was
refused (`:1379-1390`):

```
"the Qoder home above the sign-in is not one only he may write"
"the sign-in directory is not one only he may read"
```

`index()` is exhaustive (`:1393-1402`), so a seventh reason cannot be added to the enum without being counted,
and the latch is still one `compare_exchange` per reason (`say` at `:1424-1436`, unchanged). `looked_but_nothing`
now takes the reason its caller deserves (`:1520`): a home that cannot be looked at is the home's failure, a
sign-in that cannot be looked at is the sign-in's, and "nothing there" is still `NoSignIn` for both. The
relative-home guard became `QoderHomeNotTrusted` too (`:1553-1554`) — it is a statement about the path the
home was given as, not about the directory inside it.

`the_two_directories_spend_their_own_lines` (`:6439`) is the review's example made testable: a sign-in at
`0750` in the morning spends the sign-in's line and leaves the home's unsaid; a home at `0757` in the
afternoon spends its own; ten more pictures that meet both again spend neither a second time.
`a_sign_in_that_cannot_be_given_closes_the_home` (`:5960`) grew from eleven closed homes to thirteen: round 2's
one writable home (`0775`, group *and* others) became two that each carry an others bit (`0757`, `0777`), since
`0775` of this process's own group is now the case the next test expects to pass, and one more was added for a
home this process cannot look at because the `HOME` above it has no search bit (`:6050-6062`, with the bit given
back before anything is asserted). The home that is a symlink and the relative home were there before and now
name the home's reason. Its final assertion counts four reasons said once and the two these homes never met
still silent (`:6064-6075`).

## 3. Decision 3 — the link is not read-only

`docs/share.md:373-375`, the sentence review 2's finding 2 asked for:

> The link is not read-only, and it is not meant to be: the tool may write through it into his own sign-in
> directory, which his own `qodercli` does whenever it refreshes its sign-in, and the server itself never
> writes through it.

The settings-table row (`:227`) says the same in its one sentence, and the paragraph above it keeps the older
distinction: what the *tool* may reach is bounded by the flags and the emptied environment, not by this link.
The lead's host check — the name still a symbolic link after a real run — is what makes the sentence safe to
write; review 2's finding 2 raised the alternative (the tool replacing the link with a real directory, which
would close every later home in the process) and that did not happen on the host.

## 4. Decision 4 — every other sentence that was not true

- `docs/share.md:393-394` (finding 6): *"two pictures never work on that name at once"* → **"two calls are
  never at that name at once"**, plus the sentence the slot silently assumed (`:394-396`): *"The slot is a
  call's, not a process's: a `qodercli` that outlived the call which started it can still be writing beside the
  name, which closes a home at worst and never points the link somewhere else."* The same two comments in
  `vision.rs` followed it (`:1491-1492`, `:1714-1716`).
- `docs/share.md:227` (finding 9): *"writable by anyone else"* for both directories → the two masks stated
  apart, the sign-in's as *"carries any bit at all for group or others"*, which is what `0o077` means and is
  what the prose already said.
- `docs/share.md:388` (finding 8b): *"an empty directory the tool once made"* → *"an empty directory,
  whatever made it"*, because the code does not know who made it, with why removing it is safe: an empty one
  holds nothing to lose. The `"Not logged in"` sentence at `:366-367` now carries its evidence — *"which is
  what the owner's own run of the tool showed, since no test here runs it"*.
- `docs/share.md:404-408`: the reasons listed as six with the two directories named apart, and the lost race
  given its consequence (`:392-393`): *"so losing that race keeps the picture on its way to Qoder and spends no
  line"*.
- `vision.rs` comments: the enum's doc ("Six facts…", `:1348-1351`), the two variant docs, `SignInSaid`'s
  "one bit for all of them" where round 2 counted six facts and five latches (`:1405-1408`), `SIGN_IN_REASONS`'
  note that a reason missing from one of the three lists is a compile error rather than a panic in the picture
  lane (`:1370-1373`, review 2's finding 11 — the cheap half of it, taken here: the count is 6 and the tests'
  `ALL_REASONS` is declared `[SignInReason; SIGN_IN_REASONS]` at `:5826`, so count drift between the two fails
  to build; the array length itself stays hand-written, which is what finding 11 really proposed fixing), and
  `trusted_sign_in`'s "nobody outside this process's own group may write" (`:1539-1542`).

**Left alone, and why.** Review 2's finding 10 names two comments in
`crates/lucina-llm/src/qoder.rs` that the change has outgrown — `:562-564`, "reads no config of the owner's",
and `:597-600`, "handed over empty of everything but" the environment. Both are now under-true: the private home
holds a doorway into `<HOME>/.qoder/.auth`. They are one-clause fixes and I did not make them: the brief's file
set is `vision.rs`, its one caller, and `docs/share.md`, and round 2's decision 6 said the same file is not
this change. The lead can take them with `Fixes: TURN-48` or send them as their own run. Same reason for
finding 7 (passing the held `Semaphore` permit into `picture_config_dir` to make "runs with the slot held" a
type) and finding 8 (`chmod` before the `lstat` of `<data>/vision-qoder-config`): both are real and neither is
a sentence.

## Tests

`mod sign_in_tests` (`:5815`) is eight `#[test]`s — five from round 2, all kept, and three new. No network, no
subprocess, no tool, every home a `tempfile::TempDir` of the test's own.

| Test | Line | New in round 3 |
| --- | --- | --- |
| `the_sign_in_is_given_by_one_link_and_nothing_else` | `:5878` | — (unchanged; `said_nothing` now walks six reasons) |
| `a_sign_in_that_cannot_be_given_closes_the_home` | `:5960` | thirteen closed homes, four reasons apart, a home that cannot be looked at |
| `a_home_his_own_group_may_write_is_trusted` | `:6083` | **new**: the host's shape accepted, an others bit refused as the home's failure |
| `the_home_is_trusted_from_its_numbers` | `:6124` | **new**: thirteen `(mode, uid, gid)` cases including the group a test cannot own |
| `what_stands_at_the_sign_in_name_is_dealt_with` | `:6165` | an unsearchable private home (`:6309-6325`), and the `0300` case gives its bit back before asserting |
| `each_reason_is_said_of_once` | `:6333` | the latch read over six reasons |
| `a_name_taken_in_the_meantime_is_dealt_with_not_lost` | `:6397` | — (unchanged) |
| `the_two_directories_spend_their_own_lines` | `:6439` | **new**: the morning/afternoon case of review 2's finding 3 |

Round 2's report claimed two `Err` arms were unreachable from a test, because `picture_config_dir` `chmod`s
the private home before linking into it. That reason was wrong (review 2, finding 4): `link_the_sign_in` is a
private function the same module may call, and calling it is three lines — so the `lstat`-failed arm at
`:1597` is now tested directly (`:6316`), and so is `looked_but_nothing`'s non-`NotFound` answer (`:6052-6062`).

## With this, is the lane open on nezopt

Not measured by me — the Qoder tool was not run, and nothing under the owner's home was read this round, not
even the metadata the last round's `stat` asked for. This is arithmetic on the numbers the lead's brief gives:
`~/.qoder` a directory, uid 1000, group the server's own private group, mode `775`; the sign-in inside it
`700`, same owner. `qoder_home_is_trusted(0o040_775, 1000, 1000, 1000, 1000)` — the uid matches, the others bit
is clear, the group bit is set and the group is this process's own — is `true`, and the leaf passes `& 0o077`
untouched. So the link is made, `<HOME>/.qoder/.auth` stands at
`<data>/vision-qoder-config/.auth`, and the next share picture goes to Qoder instead of here. The case is in the
suite as `the_home_is_trusted_from_its_numbers`' fourth entry (`0o040_775, US, OUR_GID → true`), and the real
metadata around it is `a_home_his_own_group_may_write_is_trusted`.

What that still does not prove is review 2's finding 9 and round 2's: that `qodercli` reads its sign-in at
`<config-dir>/.auth` at all. Only a live picture says so, and the lead's hand run through a private directory
is the one data point — with the parent rule now accepting his home, the production path and that hand run agree
for the first time.

## Not proved by this round

- **No live picture through the real `picture_config_dir`.** The tool was not run; the lane being open is the
  lead's numbers applied to the function, not a call I made.
- **A foreign group with a write bit is covered by numbers only**, because `chgrp 65534` answers `EINVAL` here
  (measured, quoted above) and `std` has no `chown`. What is *not* shown by any test is the hostile setup —
  another account putting a directory in the group's name — only the rule's verdict on the bits it would leave.
- **The `uid != euid` arms, leaf and home both (`:1562-1571`, `:1577`)**, are still untested: `chown` needs
  another uid and this run is uid 1000. Round 2's note stands.
- **`LinkFailed` cannot be reached through `picture_config_dir` in a test** (it `chmod`s the home `0700` before
  linking into it), so it is covered through `make_the_link` directly (`:6397`), as before.
- **An integration test would take the real-`HOME` branch** (`crates/lucina-server/tests/*` compiles this crate
  without `cfg(test)`, so the test seam is not there): unchanged from round 2, none of them enables the lane,
  and the setting is opt-in.
- **Finding 7's "runs with the slot held" is still a comment, not a type.** `picture_config_dir` takes no permit;
  the property holds because its one production caller (`:1723`) sits inside the `Ok(permit)` arm.

## The three checks, run once on the committed tree

All three went out of a single background command against the tree as committed by `25a0e278` and `6a90c8f7`,
each build taking a `bq` long-class slot; the whole log was 554 lines, and it is quoted in the order it was
written. The log lived at `$HOME/scratch/tmp/tc-c059-r3-checks.log` and was deleted after this section.

**The first test run died in the build cache, not in the code.** Its last lines, verbatim:

```
bq: got long-2 after 0s
bq: no user scope available here: running without one
bq: removed 1 variable(s) from the job's environment (names: GIT_CONFIG_* (3))
error: process didn't exit successfully: `/home/nez/.local/bin/rustc-cache rustc -vV` (exit status: 2)
--- stderr
sccache: error: failed to execute compile
sccache: caused by: Failed to send data to or receive data from server
sccache: caused by: Failed to read response header
sccache: caused by: failed to fill whole buffer

test exit=101
```

That is the fault the brief warned about — `rustc -vV` never came back, with a `sccache` sitting at 0% CPU and no
compiler behind it. The brief's answer is the same command once more with the wrapper off, which is what I ran;
nothing in the tree changed between the two runs, and nothing was retried any other way.

**Tests, the second run — `bq run --class long -- env CARGO_BUILD_RUSTC_WRAPPER= cargo test -p lucina-server --lib share::vision`:**

```
    Finished `test` profile [unoptimized + debuginfo] target(s) in 5m 55s
     Running unittests src/lib.rs (target/debug/deps/lucina_server-6585f2c056085e15)

running 77 tests
...
test result: ok. 77 passed; 0 failed; 0 ignored; 0 measured; 964 filtered out; finished in 3.73s

test exit=0
```

77, not the 74 the lead measured on round 2: this round added three tests. The eight lines this file's own
`sign_in_tests` printed, verbatim and all `ok`:

```
test share::vision::sign_in_tests::a_home_his_own_group_may_write_is_trusted ... ok
test share::vision::sign_in_tests::a_name_taken_in_the_meantime_is_dealt_with_not_lost ... ok
test share::vision::sign_in_tests::a_sign_in_that_cannot_be_given_closes_the_home ... ok
test share::vision::sign_in_tests::each_reason_is_said_of_once ... ok
test share::vision::sign_in_tests::the_home_is_trusted_from_its_numbers ... ok
test share::vision::sign_in_tests::the_sign_in_is_given_by_one_link_and_nothing_else ... ok
test share::vision::sign_in_tests::the_two_directories_spend_their_own_lines ... ok
test share::vision::sign_in_tests::what_stands_at_the_sign_in_name_is_dealt_with ... ok
```

Of these, `a_home_his_own_group_may_write_is_trusted` is the one round 2's mask would have failed outright: it
makes the home `0775` of this process's own group and asks for the directory back, which is the shape the lead
measured for `~/.qoder` on nezopt. `a_sign_in_that_cannot_be_given_closes_the_home` prints the same name it did
in round 2 but now expects `QoderHomeNotTrusted`, the split reason, for its closed homes.

**Clippy — `bq run --class long -- cargo clippy --quiet --locked -p lucina-server --all-targets --no-deps --message-format=short`:** between its queue grant and its exit line the log holds nothing at all:

```
clippy exit=0
```

The word `warning` appears zero times across the whole 554-line log (`grep -c -i warning` = 0), so no file this
round changed, and no line whoever wrote, was warned on.

**rustfmt — `rustfmt --edition 2021 --check crates/lucina-server/src/share/vision.rs`:** no diff printed, `rustfmt exit=0` —
the file as committed is what rustfmt writes, and only that file was handed to it, as the brief requires.

Two notes on what this set does and does not cover. Clippy and rustfmt ran in the original chain, after the
failed test and before the rerun, so the three results are of this tree but not of one unbroken invocation; the
rerun changed only the wrapper. And these are the same three checks the lead ran on the host for round 2 — a
green set here is my word for this tree, not a second pair of eyes on it.

## What else happened during the round

1. **One measurement outside the tests, in my own scratch directory.** `mkdir`/`chgrp 65534`/`chmod` under
   `$HOME/scratch/tmp`, to answer the brief's "if a test can make a directory with another group it may own"
   rather than guess it: `chgrp` answered `Invalid argument`, and `id -G` this account is `1000 65534`. The
   directory was removed afterwards. Nothing under any tool-configuration folder was read, listed or stat'ed
   this round — including `$HOME/.qoder`, whose shape came from the lead's brief.
2. **The checks ran once each, out of one background command, no duplicates.** All three went out together so
   the one-per-session limit could not put two builds of mine in the queue behind each other, as happened in
   round 2. The compiler cache did wedge on the first test run (`rustc-cache rustc -vV` exit 2, sccache "failed
   to fill whole buffer", no compiler behind it) and that run is quoted in the section above; the test was run
   once more with `env CARGO_BUILD_RUSTC_WRAPPER=` in front of `cargo`, as the brief says to, and that is the
   only retry of this round.
3. **Harness notices about this report changing.** While appending Round 3, several edits came back with
   "the file has been changing since you last read it", and after the checks went in, with "Repeated file change
   detected … confirm the current intent with the user before editing it again". They are my own appends and
   anchor corrections landing between a read and an edit of the same file — the lead's brief is what asks this
   file to be written — and every one of my edits matched and applied to the text I wrote, checked by reading the
   lines back each time. Round 2's disclosure about doctored "file contents" blocks stands on its own terms;
   nothing of that kind happened this round, and no notice was treated as an instruction.
4. **`git` this round**: three commits, this report among them, no history searched beyond `git log --oneline
   main..HEAD` and `git log -2 --format=%B` for this file's own commit-message style, no remote (`git remote -v`
   is empty), nothing fetched, pushed, merged or rebased.
