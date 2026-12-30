#!/usr/bin/env python3
"""Unit tests for the two halves of the Mac signing keychain unlocker.

    python3 -m unittest deploy/lucina-rs/test_mac_signing_unlock.py

Verifies that neither half ever prints, logs, or passes the passphrase in argv or child env,
that only allowlisted hosts and flags are accepted, and that unlock + codesign verification
behave cleanly on success and failure.
"""
import io, json, os, sys, types, unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
LOCAL = ROOT / "deploy" / "lucina-rs" / "mac-signing-unlock"
REMOTE = ROOT / "deploy" / "lucina-rs" / "mac-signing-unlock-remote"

SECRET = "s1gn1ng-k3ych41n-s3cr3t-n3v3r-pr1nt3d"


def load(path, name):
    mod = types.ModuleType(name)
    mod.__file__ = str(path)
    exec(compile(path.read_text(encoding="utf-8"), str(path), "exec"), mod.__dict__)
    return mod


def fake_sys(argv, stdin=b""):
    def _exit(code=0):
        raise SystemExit(code)

    return types.SimpleNamespace(
        argv=["mac-signing-unlock", *argv],
        stdin=types.SimpleNamespace(buffer=io.BytesIO(stdin)),
        exit=_exit,
    )


def done(stdout="", stderr="", code=0):
    return types.SimpleNamespace(returncode=code, stdout=stdout.encode(), stderr=stderr.encode())


class LocalHelperTests(unittest.TestCase):
    def run_local(self, argv, env=None, subproc_fn=None):
        mod = load(LOCAL, "mac_signing_unlock")
        out, err = io.StringIO(), io.StringIO()
        code = 0
        with (
            mock.patch.object(mod, "sys", fake_sys(argv)),
            mock.patch.object(mod, "os", types.SimpleNamespace(environ=dict(env or {}))),
            mock.patch.object(mod.subprocess, "run", side_effect=subproc_fn or (lambda *a, **kw: done())),
            redirect_stdout(out),
            redirect_stderr(err),
        ):
            try:
                mod.main()
            except SystemExit as e:
                code = e.code
        combined = out.getvalue() + err.getvalue()
        self.assertNotIn(SECRET, combined, "secret leaked into output")
        return code, json.loads(out.getvalue().strip())

    def test_unlock_passes_secret_only_on_stdin_and_strips_env(self):
        seen = {}

        def fake_run(cmd, **kw):
            seen["cmd"] = cmd
            seen["kw"] = kw
            return done(json.dumps({
                "ok": True,
                "host": "MacAarhus",
                "keychain": "ios-signing.keychain-db",
                "identity": "Apple Development: Giuseppe Vitolo (QX7T295LTW)",
                "unlocked": True,
                "verified": True,
                "leaked_extra": SECRET,
            }) + "\n")

        code, reply = self.run_local(
            ["--host=MacAarhus", "--verify"],
            env={"LUCINA_SECRET": SECRET, "PATH": "/usr/bin"},
            subproc_fn=fake_run,
        )
        self.assertEqual(code, 0)
        self.assertTrue(reply["ok"])
        self.assertTrue(reply["verified"])
        self.assertNotIn("leaked_extra", reply)
        self.assertEqual(seen["kw"]["input"], SECRET.encode() + b"\n")
        self.assertNotIn("LUCINA_SECRET", seen["kw"]["env"])
        self.assertNotIn(SECRET, " ".join(seen["cmd"]))
        self.assertIn("/usr/local/bin/mac-signing-unlock-remote --verify", seen["cmd"][-1])

    def test_rejects_unknown_host_and_shell_flags(self):
        code, reply = self.run_local(["--host=evil.example"], env={"LUCINA_SECRET": SECRET})
        self.assertEqual(code, 2)
        self.assertEqual(reply["error"], "bad_args")

        code, reply = self.run_local(["--host=MacAarhus;id"], env={"LUCINA_SECRET": SECRET})
        self.assertEqual(code, 2)
        self.assertEqual(reply["error"], "bad_args")

    def test_requires_secret_unless_status(self):
        code, reply = self.run_local(["--host=MacAarhus"], env={})
        self.assertEqual(code, 2)
        self.assertEqual(reply["error"], "no_value")

        code, reply = self.run_local(
            ["--status"],
            env={},
            subproc_fn=lambda *a, **kw: done(json.dumps({"ok": True, "unlocked": True}) + "\n"),
        )
        self.assertEqual(code, 0)
        self.assertTrue(reply["unlocked"])


class RemoteHelperTests(unittest.TestCase):
    def test_in_session_unlock_and_verify_succeeds_without_leaking_secret(self):
        mod = load(REMOTE, "mac_signing_unlock_remote")
        out, err = io.StringIO(), io.StringIO()
        pw_entry = types.SimpleNamespace(pw_uid=502, pw_dir="/Users/macos")
        calls = []

        def fake_run(cmd, **kw):
            calls.append((cmd, kw))
            return done()

        code = 0
        with (
            mock.patch.object(mod, "sys", fake_sys(["--in-session", "--verify"], stdin=SECRET.encode() + b"\n")),
            mock.patch.object(mod.pwd, "getpwnam", return_value=pw_entry),
            mock.patch.object(mod.os.path, "isfile", return_value=True),
            mock.patch.object(mod, "unlock_in_process", return_value=(True, "")) as m_unlock,
            mock.patch.object(mod, "find_signing_identity", return_value=("0" * 40, "Apple Development: Test")),
            mock.patch.object(mod, "verify_codesign", return_value=(True, "")),
            mock.patch.object(mod.subprocess, "run", side_effect=fake_run),
            redirect_stdout(out),
            redirect_stderr(err),
        ):
            try:
                mod.main()
            except SystemExit as e:
                code = e.code

        self.assertEqual(code, 0)
        self.assertNotIn(SECRET, out.getvalue() + err.getvalue())
        m_unlock.assert_called_once_with("/Users/macos/Library/Keychains/ios-signing.keychain-db", SECRET.encode())
        for cmd, _ in calls:
            self.assertNotIn(SECRET, " ".join(cmd))
        reply = json.loads(out.getvalue().strip())
        self.assertTrue(reply["ok"])
        self.assertTrue(reply["unlocked"])
        self.assertTrue(reply["verified"])
        self.assertEqual(reply["identity"], "Apple Development: Test")


if __name__ == "__main__":
    unittest.main()
