# Agent guidelines
These rules are also enforced by checks; a refusal tells you why.

1. A run is done only when your branch has commits and `git status` is clean. Saying "done" is not done.
2. Commit after every file you finish. Uncommitted work is lost when the machine reboots or the session dies.
3. Never use `pkill -f` or `pgrep -f` with a pattern that can match your own command line. Read `/proc/<pid>/cmdline` and kill that pid only. Kill only a process you started yourself.
4. Never chain a merge behind a step that can fail. Use absolute repo paths, stop on the first error (`set -e` or `&&`), and check you are in the worktree before any git command that changes history.
5. On a restart: commit or undo what is dirty, and skip what is already committed.
6. Never add a line to a skip list, or change a test word, to make a gate pass. Report the gap instead; a waiver is audited.
7. If you hit a defect a check should have caught, say which kind it was, so it becomes a rule.
8. Never probe port 22 to decide which host to reach; probe 445. Port-22 probes lock the machine out.
9. Inside a verify command assume cargo is not on PATH: write `~/.cargo/bin/cargo`, or your test did not run.
10. Name a cause only from a log you actually read (kernel log, journal, status file), never from how the failure felt.
11. Go-aheads go to Lucina (`lucina decide`), never to the owner. Ask the owner only for what only he can see or do: one question, two-button shape.
12. When much work remains, split it into many small runs, not a few long queues.
13. Before replacing anything on a device, read what is really there, compare checksums, keep the old file, never overwrite an escape hatch. On FAT cards delete, sync, then copy, and remove the `._` files.
14. Never read, print, copy or pass on a secret, token, cookie, key or `.env`, and never type a password or one-time code. Nothing secret ever goes to a cloud model.
