#!/usr/bin/env python3
"""Unit tests of the two halves of the browser secret fill (docs/lucina-rust/BROWSER-SECRET-FILL.md).

    python3 -m unittest deploy/lucina-rs/test_lucinet_fill.py

Nothing here needs X11, ssh, LucinaNet or a value on disk: `xdotool`, `ssh`, the lucina-ax
socket and stdin are stubs, and the two scripts are loaded by path because they carry no `.py`
suffix. Every test checks the same promise the programs make — the secret value never reaches
stdout, stderr, an argv or a log — through `no_secret`.
"""
import base64, contextlib, io, json, os, subprocess, sys, types, unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
FILL = ROOT / "deploy" / "lucina-rs" / "lucinet-fill"
HELPER = ROOT / "deploy" / "lucina-rs" / "lucinet-fill-secret"

SECRET = "sup3r-s3cret-value-never-printed"
NODE = "00000000000053a0"
HOST = "login.microsoftonline.com"
TITLE = "Sign in - Outlook"
B64 = base64.urlsafe_b64encode(TITLE.encode()).decode().rstrip("=")


def load(path, name):
    """The two scripts carry no `.py` suffix: read, compile and run them by hand."""
    mod = types.ModuleType(name)
    mod.__file__ = str(path)
    exec(compile(path.read_text(encoding="utf-8"), str(path), "exec"), mod.__dict__)
    return mod


def b64(title):
    return base64.urlsafe_b64encode(title.encode()).decode().rstrip("=")


def fake_sys(argv, stdin=b""):
    """`sys` with the argv of the call and the value on stdin, and an `exit` that raises."""

    def _exit(code=0):
        raise SystemExit(code)

    return types.SimpleNamespace(
        argv=["lucinet-fill", *argv],
        stdin=types.SimpleNamespace(buffer=io.BytesIO(stdin)),
        exit=_exit,
    )


def fake_os(environ=None, **attrs):
    stub = types.SimpleNamespace(
        path=types.SimpleNamespace(
            join=os.path.join, basename=os.path.basename, getmtime=lambda p: 0.0
        ),
        environ=dict(environ or {}),
        geteuid=lambda: 1000,
        setgroups=lambda groups: None,
        setgid=lambda gid: None,
        setuid=lambda uid: None,
    )
    for k, v in attrs.items():
        setattr(stub, k, v)
    return stub


def fake_pwd(uid=1001, gid=1001, home="/home/tetris"):
    entry = types.SimpleNamespace(pw_uid=uid, pw_gid=gid, pw_dir=home)
    return types.SimpleNamespace(getpwuid=lambda u: entry, getpwnam=lambda n: entry)


def done(text="", code=0):
    return types.SimpleNamespace(returncode=code, stdout=text.encode(), stderr=b"")


def missing(_path):
    raise OSError("no such file")


class Xdotool:
    """Stands in for `xdotool`: records every call, answers `search`/`getwindowname` from a table.

    `windowactivate` records the id it activates, and `getactivewindow` reports it
    back, so the helper's "did the window stay active" re-check passes by default.
    `activate_ok`/`click_ok` make those calls fail; `active` overrides what
    `getactivewindow` reports (a different id means the window did not stay active).
    """

    def __init__(self, windows=(), typed_ok=True, activate_ok=True, click_ok=True, active=None):
        self.windows = list(windows)
        self.typed_ok = typed_ok
        self.activate_ok = activate_ok
        self.click_ok = click_ok
        self.active = active
        self.activated = None
        self.calls = []
        self.typed_input = None

    def run(self, argv, **kw):
        self.calls.append(list(argv))
        what = argv[1]
        if what == "search":
            return done("".join(f"{w}\n" for w, _ in self.windows))
        if what == "getwindowname":
            return done(dict(self.windows).get(argv[2], "") + "\n")
        if what == "windowactivate":
            self.activated = argv[3]
            return done("", 0 if self.activate_ok else 1)
        if what == "getactivewindow":
            shown = self.active if self.active is not None else self.activated
            return done((shown or "") + "\n")
        if what == "mousemove":
            return done("", 0 if self.click_ok else 1)
        if what == "type":
            self.typed_input = kw.get("input")
            return done("", 0 if self.typed_ok else 1)
        return done()

    def args_of(self, *what):
        """The recorded calls whose second word is `what`, minus the program itself."""
        return [c[1:] for c in self.calls if c[1] in what]


class Ssh:
    """Stands in for `ssh`: records the command and the value written to its stdin."""

    TimeoutExpired = subprocess.TimeoutExpired

    def __init__(self, reply='{"ok": true, "target": "lucinanet", "filled": true}', code=0, timeout=False):
        self.reply = reply
        self.code = code
        self.timeout = timeout
        self.commands = []
        self.inputs = []
        self.envs = []

    def run(self, argv, **kw):
        self.commands.append(argv)
        self.inputs.append(kw.get("input"))
        self.envs.append(kw.get("env"))
        if self.timeout:
            raise subprocess.TimeoutExpired("ssh", 22)
        return done(self.reply, self.code)


def call(mod, argv, stdin=b"", **stubs):
    """Run `mod.main()` with argv, stdin and the named module attributes replaced.

    Returns (exit code, stdout, stderr): a refusal is `SystemExit`, whose code it is.
    """
    out, err = io.StringIO(), io.StringIO()
    code = 0
    patches = {"sys": fake_sys(argv, stdin), **stubs}
    with contextlib.ExitStack() as stack:
        stack.enter_context(redirect_stdout(out))
        stack.enter_context(redirect_stderr(err))
        for name, value in patches.items():
            stack.enter_context(mock.patch.object(mod, name, value))
        try:
            mod.main()
        except SystemExit as e:
            code = e.code if e.code is not None else 0
    return code, out.getvalue(), err.getvalue()


def no_secret(case, out, err):
    """The promise of both halves: the value reaches neither stream."""
    case.assertNotIn(SECRET, out)
    case.assertNotIn(SECRET, err)


class FillTest(unittest.TestCase):
    """`deploy/lucina-rs/lucinet-fill`, on nezopt: the flags and the one ssh command."""

    def setUp(self):
        self.fill = load(FILL, "lucinet_fill_under_test")

    def run_fill(self, argv, ssh=None, stdin=SECRET.encode() + b"\n", value=SECRET):
        stub = ssh or Ssh()
        env = {"PATH": "/usr/bin:/bin"}
        if value:
            env["LUCINA_SECRET"] = value
        code, out, err = call(self.fill, argv, stdin, os=fake_os(env), subprocess=stub)
        no_secret(self, out, err)
        return code, out, err, stub

    def test_lucinanet_is_the_default_target(self):
        code, out, _, ssh = self.run_fill([f"--node={NODE}", f"--host={HOST}"])
        self.assertEqual(code, 0, out)
        self.assertEqual(
            ssh.commands[0][-1],
            f"/usr/local/bin/lucinet-fill-secret --target=lucinanet --node={NODE} --host={HOST}",
        )
        self.assertEqual(ssh.inputs[0], SECRET.encode() + b"\n")
        self.assertNotIn(SECRET, " ".join(ssh.commands[0]))
        self.assertNotIn("LUCINA_SECRET", ssh.envs[0])
        self.assertEqual(json.loads(out)["ok"], True)

    def test_window_target_builds_one_token_per_flag(self):
        argv = ["--target=window", f"--window-b64={B64}", "--click=120:240", "--no-clear", "--submit"]
        code, out, _, ssh = self.run_fill(argv)
        self.assertEqual(code, 0, out)
        self.assertEqual(
            ssh.commands[0][-1],
            f"/usr/local/bin/lucinet-fill-secret --target=window --window-b64={B64} "
            "--click=120:240 --no-clear --submit",
        )
        self.assertEqual(ssh.inputs[0], SECRET.encode() + b"\n")

    def test_clear_is_the_default_on_both_targets(self):
        _, _, _, ssh = self.run_fill([f"--node={NODE}", f"--host={HOST}"])
        self.assertNotIn("--no-clear", ssh.commands[0][-1])

    def test_window_refuses_node_and_host(self):
        code, out, _, ssh = self.run_fill(["--target=window", f"--window-b64={B64}", f"--node={NODE}"])
        self.assertEqual(code, 2)
        self.assertEqual(json.loads(out)["error"], "bad_args")
        self.assertEqual(ssh.commands, [])

    def test_lucinanet_refuses_window_b64_and_click(self):
        for extra in ([f"--window-b64={B64}"], ["--click=1:2"]):
            code, out, _, ssh = self.run_fill([f"--node={NODE}", f"--host={HOST}", *extra])
            self.assertEqual(code, 2, out)
            self.assertEqual(json.loads(out)["error"], "bad_args")
            self.assertEqual(ssh.commands, [])

    def test_every_flag_is_checked_before_ssh(self):
        bad = [
            [f"--node={NODE.upper()}", f"--host={HOST}"],
            ["--node=00000000000053a", f"--host={HOST}"],
            [f"--node={NODE}", "--host=a b"],
            [f"--node={NODE}", "--host=a.b;xdotool type x"],
            ["--target=window"],
            ["--target=window", "--window-b64=ab"],
            ["--target=window", f"--window-b64={B64}", "--click=1:2:3"],
            ["--target=window", f"--window-b64={B64}", "--click=9999:1"],
            ["--target=window", f"--window-b64={b64('x' * 121)}"],
            ["--target=window", f"--window-b64={b64('ok title' + chr(10))}"],
            ["--target=nope", f"--node={NODE}", f"--host={HOST}"],
            ["--node"],
        ]
        for argv in bad:
            code, out, _, ssh = self.run_fill(argv)
            self.assertEqual(code, 2, f"{argv}: {out}")
            self.assertEqual(json.loads(out)["error"], "bad_args", argv)
            self.assertEqual(ssh.commands, [], argv)

    def test_a_value_is_required(self):
        code, out, _, ssh = self.run_fill([f"--node={NODE}", f"--host={HOST}"], value="")
        self.assertEqual(code, 2)
        self.assertEqual(json.loads(out)["error"], "no_value")
        self.assertEqual(ssh.commands, [])

    def test_a_timeout_and_a_silent_helper_are_answers(self):
        code, out, _, _ = self.run_fill([f"--node={NODE}", f"--host={HOST}"], ssh=Ssh(timeout=True))
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "timeout")
        code, out, _, _ = self.run_fill([f"--node={NODE}", f"--host={HOST}"], ssh=Ssh(reply=""))
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "no_reply")
        code, out, _, _ = self.run_fill([f"--node={NODE}", f"--host={HOST}"], ssh=Ssh(reply="[1,2]"))
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "no_reply")

    def test_only_the_known_keys_of_the_answer_are_printed(self):
        reply = json.dumps(
            {"ok": True, "target": "window", "window": TITLE, "filled": True, "submitted": True,
             "value": SECRET, "length": len(SECRET)}
        )
        code, out, _, _ = self.run_fill(["--target=window", f"--window-b64={B64}"], ssh=Ssh(reply=reply))
        self.assertEqual(code, 0, out)
        line = json.loads(out)
        self.assertEqual(
            set(line), {"ok", "target", "window", "filled", "submitted"}
        )
        no_secret(self, out, "")

    def test_a_failed_fill_is_answered_as_one(self):
        reply = json.dumps({"ok": False, "target": "window", "error": "ambiguous_window", "why": "two windows"})
        code, out, _, _ = self.run_fill(["--target=window", f"--window-b64={B64}"], ssh=Ssh(reply=reply))
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "ambiguous_window")

    def test_an_unexpected_error_from_subprocess_is_clean_json(self):
        """The `__main__` guard: an OSError escaping main prints one JSON line, not a traceback.

        Load the script under `__name__ == "__main__"` so its guard runs, with the
        real `subprocess.run` raising, so we check the entry point and not a copy.
        """

        def boom(*args, **kw):
            raise OSError("ssh is gone")

        code, printed = None, ""
        with mock.patch.object(subprocess, "run", boom), \
             mock.patch.object(sys, "argv", ["lucinet-fill", f"--node={NODE}", f"--host={HOST}"]), \
             mock.patch.dict(os.environ, {"LUCINA_SECRET": SECRET}, clear=True), \
             redirect_stdout(io.StringIO()) as out:
            try:
                load(FILL, "__main__")
            except SystemExit as e:
                code = e.code
            printed = out.getvalue()
        self.assertEqual(code, 1, printed)
        reply = json.loads(printed.strip().splitlines()[-1])
        self.assertEqual(reply["ok"], False)
        self.assertEqual(reply["error"], "internal")
        self.assertEqual(reply["why"], "OSError")
        no_secret(self, printed, "")


class HelperWindowTest(unittest.TestCase):
    """`deploy/lucina-rs/lucinet-fill-secret`, `--target=window`: the window match and the typing."""

    def setUp(self):
        self.helper = load(HELPER, "lucinet_fill_secret_under_test")

    def run_window(self, argv, windows=(), typed_ok=True, root=False, owner=None,
                   activate_ok=True, click_ok=True, active=None, stdin=SECRET.encode() + b"\n"):
        xd = Xdotool(windows, typed_ok=typed_ok, activate_ok=activate_ok, click_ok=click_ok, active=active)
        sleeps = []
        os_attrs = {"geteuid": lambda: 0 if root else 1000}
        if owner is None:
            os_attrs.update({"listdir": missing, "stat": missing})
        else:
            uid, gid = owner
            os_attrs.update(
                {
                    "listdir": lambda p: ["1234.sock"],
                    "stat": lambda p: types.SimpleNamespace(st_uid=uid, st_gid=gid),
                }
            )
        pwd_stub = fake_pwd(*(owner or (1001, 1001)), home="/home/desktop")
        code, out, err = call(
            self.helper,
            argv,
            stdin,
            os=fake_os({"HOME": "/root"}, **os_attrs),
            pwd=pwd_stub,
            subprocess=xd,
            time=types.SimpleNamespace(sleep=sleeps.append),
        )
        no_secret(self, out, err)
        return code, out, err, xd, sleeps

    def test_one_window_is_activated_clicked_cleared_typed_and_submitted(self):
        code, out, _, xd, sleeps = self.run_window(
            ["--target=window", f"--window-b64={B64}", "--click=120:240", "--submit"],
            windows=[("101", "Other"), ("202", f"{TITLE} — Mozilla Firefox")],
        )
        self.assertEqual(code, 0, out)
        reply = json.loads(out)
        self.assertEqual(reply["ok"], True)
        self.assertEqual(reply["target"], "window")
        self.assertEqual(reply["window"], f"{TITLE} — Mozilla Firefox")
        self.assertEqual(reply["filled"], True)
        self.assertEqual(reply["submitted"], True)
        self.assertEqual(xd.args_of("search"), [["search", "--onlyvisible", "--name", "."]])
        self.assertEqual(xd.args_of("windowactivate"), [["windowactivate", "--sync", "202"]])
        self.assertEqual(xd.args_of("mousemove"), [["mousemove", "--sync", "120", "240", "click", "1"]])
        self.assertEqual(xd.args_of("key"), [["key", "--clearmodifiers", "ctrl+a"], ["key", "--clearmodifiers", "Return"]])
        self.assertEqual(xd.args_of("type"), [["type", "--clearmodifiers", "--delay", "8", "--file", "-"]])
        self.assertEqual(xd.typed_input, SECRET.encode())
        self.assertEqual(sleeps, [0.15])
        self.assertNotIn(SECRET.encode(), out.encode())

    def test_clear_is_the_default_and_no_submit_means_no_return(self):
        code, out, _, xd, _ = self.run_window(
            ["--target=window", f"--window-b64={B64}"], windows=[("303", TITLE)]
        )
        self.assertEqual(code, 0, out)
        self.assertEqual(json.loads(out)["submitted"], False)
        self.assertEqual(xd.args_of("key"), [["key", "--clearmodifiers", "ctrl+a"]])
        order = [c[1] for c in xd.calls]
        self.assertLess(order.index("windowactivate"), order.index("key"))
        self.assertLess(order.index("key"), order.index("type"))

    def test_no_clear_skips_ctrl_a(self):
        code, out, _, xd, _ = self.run_window(
            ["--target=window", f"--window-b64={B64}", "--no-clear"], windows=[("303", TITLE)]
        )
        self.assertEqual(code, 0, out)
        self.assertEqual(xd.args_of("key"), [])

    def test_the_match_is_a_literal_substring_ignoring_case(self):
        code, out, _, _, _ = self.run_window(
            ["--target=window", f"--window-b64={b64('outlook')}"],
            windows=[("404", "OUTLOOK — Inbox")],
        )
        self.assertEqual(code, 0, out)
        self.assertEqual(json.loads(out)["window"], "OUTLOOK — Inbox")

    def test_a_regex_in_the_title_is_text_not_a_pattern(self):
        code, out, _, _, _ = self.run_window(
            ["--target=window", f"--window-b64={b64('.*')}"], windows=[("505", ".*"), ("506", "anything")]
        )
        self.assertEqual(code, 0, out)
        self.assertEqual(json.loads(out)["window"], ".*")

    def test_no_window_is_an_answer(self):
        code, out, _, xd, _ = self.run_window(
            ["--target=window", f"--window-b64={B64}"], windows=[("606", "Something else")]
        )
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "no_window")
        self.assertEqual(json.loads(out)["target"], "window")
        self.assertEqual(xd.args_of("type"), [])

    def test_more_than_one_window_is_never_guessed(self):
        code, out, _, xd, _ = self.run_window(
            ["--target=window", f"--window-b64={B64}"],
            windows=[("707", f"{TITLE} one"), ("808", f"{TITLE} two")],
        )
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "ambiguous_window")
        self.assertEqual(xd.args_of("windowactivate"), [])
        self.assertEqual(xd.args_of("type"), [])

    def test_a_window_without_a_name_never_matches(self):
        code, out, _, _, _ = self.run_window(
            ["--target=window", f"--window-b64={B64}"], windows=[("", ""), ("909", TITLE)]
        )
        self.assertEqual(code, 0, out)
        self.assertEqual(json.loads(out)["window"], TITLE)

    def test_root_becomes_the_owner_of_the_desktop(self):
        code, out, _, _, _ = self.run_window(
            ["--target=window", f"--window-b64={B64}"], windows=[("909", TITLE)], root=True, owner=(1002, 1002)
        )
        self.assertEqual(code, 0, out)

    def test_without_lucinanet_it_falls_back_to_the_tetris_user(self):
        seen = []
        xd = Xdotool([("909", TITLE)])
        pwd_stub = fake_pwd(1001, 1001, home="/home/tetris")
        code, out, err = call(
            self.helper,
            ["--target=window", f"--window-b64={B64}"],
            SECRET.encode() + b"\n",
            os=fake_os(
                {"HOME": "/root"},
                geteuid=lambda: 0,
                listdir=missing,
                stat=missing,
                setuid=seen.append,
                setgid=seen.append,
                setgroups=seen.append,
            ),
            pwd=pwd_stub,
            subprocess=xd,
            time=types.SimpleNamespace(sleep=lambda s: None),
        )
        no_secret(self, out, err)
        self.assertEqual(code, 0, out)
        self.assertIn(1001, seen)

    def test_a_bad_title_is_refused_before_anything_is_typed(self):
        for bad in ["", "ab", "not!base64", b64("x" * 121), b64("ok" + chr(9)), b64("éé")]:
            xd = Xdotool([("909", TITLE)])
            code, out, err = call(
                self.helper,
                ["--target=window", f"--window-b64={bad}"],
                SECRET.encode() + b"\n",
                os=fake_os({}, listdir=missing, stat=missing),
                pwd=fake_pwd(),
                subprocess=xd,
                time=types.SimpleNamespace(sleep=lambda s: None),
            )
            no_secret(self, out, err)
            self.assertEqual(code, 1, f"{bad}: {out}")
            self.assertEqual(json.loads(out)["error"], "bad_args", bad)
            self.assertEqual(xd.calls, [], bad)

    def test_window_refuses_node_and_host(self):
        xd = Xdotool([("909", TITLE)])
        code, out, err = call(
            self.helper,
            ["--target=window", f"--window-b64={B64}", f"--node={NODE}", f"--host={HOST}"],
            SECRET.encode() + b"\n",
            os=fake_os({}, listdir=missing, stat=missing),
            pwd=fake_pwd(),
            subprocess=xd,
        )
        no_secret(self, out, err)
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "bad_args")
        self.assertEqual(xd.calls, [])

    def test_an_unknown_target_is_refused(self):
        code, out, err = call(
            self.helper, ["--target=nope", f"--node={NODE}", f"--host={HOST}"], SECRET.encode() + b"\n"
        )
        no_secret(self, out, err)
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "bad_args")

    def test_an_unknown_flag_is_refused(self):
        for bad in ["--foo=bar", "--foo", "--value=x"]:
            code, out, err = call(
                self.helper,
                ["--target=window", f"--window-b64={B64}", bad],
                SECRET.encode() + b"\n",
            )
            no_secret(self, out, err)
            self.assertEqual(code, 1, f"{bad}: {out}")
            self.assertEqual(json.loads(out)["error"], "bad_args", bad)

    def test_a_bad_value_is_refused_before_the_window_is_found(self):
        for bad in [b"", b"has\nnewline", b"\x01" + SECRET.encode()]:
            xd = Xdotool([("909", TITLE)])
            code, out, err = call(
                self.helper,
                ["--target=window", f"--window-b64={B64}"],
                bad,
                os=fake_os({}, listdir=missing, stat=missing),
                pwd=fake_pwd(),
                subprocess=xd,
            )
            no_secret(self, out, err)
            self.assertEqual(code, 1)
            self.assertEqual(json.loads(out)["error"], "bad_value")
            self.assertEqual(xd.calls, [])

    def test_a_failed_type_never_presses_return(self):
        code, out, _, xd, _ = self.run_window(
            ["--target=window", f"--window-b64={B64}", "--submit"],
            windows=[("909", TITLE)],
            typed_ok=False,
        )
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "type_failed")
        self.assertEqual(json.loads(out)["target"], "window")
        self.assertEqual(xd.args_of("key"), [["key", "--clearmodifiers", "ctrl+a"]])

    def test_a_failed_activate_never_types(self):
        code, out, _, xd, _ = self.run_window(
            ["--target=window", f"--window-b64={B64}"], windows=[("909", TITLE)], activate_ok=False
        )
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "activate_failed")
        self.assertEqual(json.loads(out)["target"], "window")
        self.assertEqual(json.loads(out)["window"], TITLE)
        self.assertEqual(xd.args_of("type"), [])

    def test_a_window_that_did_not_stay_active_never_types(self):
        code, out, _, xd, _ = self.run_window(
            ["--target=window", f"--window-b64={B64}"], windows=[("909", TITLE)], active="111"
        )
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "activate_failed")
        self.assertEqual(json.loads(out)["why"], "the matched window did not stay active")
        self.assertEqual(xd.args_of("type"), [])

    def test_a_failed_click_never_types(self):
        code, out, _, xd, _ = self.run_window(
            ["--target=window", f"--window-b64={B64}", "--click=10:20"],
            windows=[("909", TITLE)],
            click_ok=False,
        )
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "click_failed")
        self.assertEqual(json.loads(out)["window"], TITLE)
        self.assertEqual(xd.args_of("type"), [])


class HelperLucinaNetTest(unittest.TestCase):
    """The `--target=lucinanet` half of `lucinet-fill-secret`, unchanged apart from `--no-clear`."""

    def setUp(self):
        self.helper = load(HELPER, "lucinet_fill_lucinanet_under_test")

    def run_lucinanet(self, argv, url=f"https://{HOST}/signin", role="password_input", typed_ok=True):
        """The helper with the lucina-ax socket answered from a table and xdotool stubbed."""
        xd = Xdotool([("1000", "LucinaNet")], typed_ok=typed_ok)

        def ask(path, req, timeout=12):
            op = req.get("op")
            if op == "status":
                return {"url": url}
            if op == "tree":
                return {"text": f"  {role} {NODE} bounds 1 2 3 4\n", "version": 7}
            if op == "act":
                return {"ok": True}
            if op == "eval":
                return {"value": True}
            return {"ok": True}

        code, out, err = call(
            self.helper,
            argv,
            SECRET.encode() + b"\n",
            os=fake_os(
                {},
                listdir=lambda p: [f"{NODE}.sock"],
                stat=lambda p: types.SimpleNamespace(st_uid=1001, st_gid=1001),
            ),
            pwd=fake_pwd(),
            subprocess=xd,
            time=types.SimpleNamespace(sleep=lambda s: None),
            ask=ask,
        )
        no_secret(self, out, err)
        return code, out, err, xd

    def test_the_field_is_checked_and_the_value_is_typed(self):
        code, out, _, xd = self.run_lucinanet(["--target=lucinanet", f"--node={NODE}", f"--host={HOST}"])
        self.assertEqual(code, 0, out)
        reply = json.loads(out)
        self.assertEqual(reply["target"], "lucinanet")
        self.assertEqual(reply["role"], "password_input")
        self.assertEqual(reply["host"], HOST)
        self.assertEqual(reply["filled"], True)
        self.assertEqual(xd.typed_input, SECRET.encode())
        self.assertEqual(xd.args_of("key"), [["key", "--clearmodifiers", "ctrl+a"]])
        self.assertEqual(xd.args_of("type"), [["type", "--clearmodifiers", "--delay", "8", "--file", "-"]])

    def test_no_clear_skips_the_select_all(self):
        code, out, _, xd = self.run_lucinanet(["--node", NODE, "--host", HOST, "--no-clear"])
        self.assertEqual(code, 0, out)
        self.assertEqual(xd.args_of("key"), [])
        self.assertEqual(xd.typed_input, SECRET.encode())

    def test_the_old_two_flag_call_still_means_lucinanet(self):
        code, out, _, _ = self.run_lucinanet(["--node", NODE, "--host", HOST])
        self.assertEqual(code, 0, out)
        self.assertEqual(json.loads(out)["target"], "lucinanet")

    def test_a_page_on_another_host_is_refused(self):
        code, out, _, xd = self.run_lucinanet(
            [f"--node={NODE}", f"--host={HOST}"], url="https://evil.example.com/signin"
        )
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "host_mismatch")
        self.assertEqual(xd.args_of("type"), [])

    def test_a_subdomain_boundary_is_not_a_subdomain(self):
        code, out, _, xd = self.run_lucinanet(
            [f"--node={NODE}", "--host=microsoftonline.com"], url="https://notmicrosoftonline.com/signin"
        )
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "host_mismatch")
        self.assertEqual(xd.args_of("type"), [])

    def test_a_node_that_is_not_a_field_is_refused(self):
        code, out, _, xd = self.run_lucinanet(
            [f"--node={NODE}", f"--host={HOST}"], role="button"
        )
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "not_a_field")
        self.assertEqual(xd.args_of("type"), [])

    def test_a_failed_type_never_presses_enter(self):
        code, out, _, xd = self.run_lucinanet(
            [f"--node={NODE}", f"--host={HOST}", "--submit"], typed_ok=False
        )
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "type_failed")
        self.assertEqual(xd.args_of("key"), [["key", "--clearmodifiers", "ctrl+a"]])

    def test_lucinanet_refuses_window_b64(self):
        code, out, _, xd = self.run_lucinanet([f"--node={NODE}", f"--host={HOST}", f"--window-b64={B64}"])
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["error"], "bad_args")
        self.assertEqual(xd.calls, [])


if __name__ == "__main__":
    unittest.main()