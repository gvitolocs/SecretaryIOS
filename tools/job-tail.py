#!/usr/bin/env python3
"""Print the end of one lagent job log. No secrets."""
import os
from pathlib import Path

job = "job_cd3bba0a1d8e"
root = Path("/home/nez/.local/share/lucina-agentd/pipeline/jobs") / job
print("dir", root, "exists", root.is_dir())
if root.is_dir():
    for p in sorted(root.rglob("*")):
        if p.is_file():
            print("file", p, p.stat().st_size)
    logs = [p for p in root.rglob("*") if p.is_file() and "log" in p.name.lower()]
    target = logs[-1] if logs else None
    if target is None:
        files = [p for p in root.rglob("*") if p.is_file()]
        target = max(files, key=lambda p: p.stat().st_mtime) if files else None
    if target is not None:
        data = target.read_text(errors="replace")
        print("--- tail", target, "---")
        print(data[-1800:])
