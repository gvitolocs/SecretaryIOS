#!/usr/bin/env python3
"""Fetch this branch onto nezopt and queue its merge. Prints job output. No secrets."""
import os
import subprocess
import sys

os.environ["XDG_RUNTIME_DIR"] = "/run/user/1000"
os.environ["HOME"] = "/home/nez"

repo = "/home/nez/Projects/Lucina/SecretaryIOS"
branch = "cursor/quiet-secret-run-b135"
wt = "/home/nez/Projects/.worktrees/SecretaryIOS/quiet-secret-run"
lagent = "/home/nez/.local/bin/lagent"


def run(argv: list[str]) -> None:
    print("+", " ".join(argv), flush=True)
    result = subprocess.run(argv, text=True, capture_output=True)
    sys.stdout.write(result.stdout)
    sys.stderr.write(result.stderr)
    if result.returncode != 0:
        raise SystemExit(result.returncode)


run(["/usr/bin/git", "-C", repo, "fetch", "origin", f"{branch}:{branch}"])
run(["/usr/bin/git", "-C", repo, "worktree", "add", wt, branch])
run([lagent, "task", "adopt", wt, "--title", "Stop-command-notifications"])
run([lagent, "merge", "--keep", "--no-wait", "--json", branch])
