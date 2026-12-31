#!/usr/bin/env python3
"""Drives `agentdove ui` in a pseudo-terminal like a person would, and checks
what changed through the CLI. Used by tests/live.sh.

  tui_check.py <agentdove> <home> <peer> <share> [text]

<home> must have, from <peer>: a pending WRITE access request for <share>, and
three pending task requests, oldest first: one whose text contains terminal
escapes, one 80 lines long (ending in "LAST"), and one starting "BBB". It
should also hold a grant from <peer> that expires after the year 9999.

With "text": <home> must have exactly two pending task requests from <peer>,
the second titled with 40 "🍎" and "TITLE_END", whose text has zero-width
characters (U+0301 after a tab, U+1161, stacked U+FE0F, U+200D), thousands of
soft hyphens and ends in "ZW_END".
Prints PASS/FAIL lines; exits non-zero if any check fails.
"""
import json, os, pty, re, select, signal, struct, subprocess, sys, threading, time, fcntl, termios

BIN, HOME, PEER, SHARE = sys.argv[1:5]
MODE = sys.argv[5] if len(sys.argv) > 5 else "decisions"
# Must match AGENT_ENV_VARS in src/main.rs: the dashboard refuses to run in agent shells.
AGENT_VARS = ("CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CODEX_THREAD_ID", "CODEX_SESSION_ID", "CODEX_TOOL_CALL_ID",
              "CODEX_SANDBOX", "CODEX_SANDBOX_NETWORK_DISABLED", "CODEX_MANAGED_BY_NPM", "COPILOT_CLI",
              "COPILOT_AGENT_SESSION_ID", "CURSOR_AGENT", "GEMINI_CLI", "COPILOT_HOME")
ENV = {k: v for k, v in os.environ.items() if k not in AGENT_VARS}
ENV.update(AGENTDOVE_HOME=HOME, TERM="xterm-256color")
FAILS = 0


def check(name, ok, detail=""):
    global FAILS
    print(("PASS  " if ok else "FAIL  ") + name + ("" if ok else f": {detail!r}"[:700]))
    FAILS += 0 if ok else 1


def cli(*args):
    out = subprocess.run([BIN, "--json", *args], env=ENV, capture_output=True, text=True, timeout=60)
    return json.loads(out.stdout or "null")


def task_id(prefix):
    return next(t["task_id"] for t in cli("tasks", "--all")["tasks"] if t["task"].startswith(prefix))


def task_status(prefix):
    return next(t["status"] for t in cli("tasks", "--all")["tasks"] if t["task"].startswith(prefix))


pid, fd = pty.fork()
if pid == 0:
    os.execve(BIN, [BIN, "ui"], ENV)
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
raw = b""


def pump(secs):
    global raw
    end = time.time() + secs
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.1)
        if r:
            try:
                raw += os.read(fd, 65536)
            except OSError:
                return


def text_since(mark):
    # Crude screen text: drop escape sequences (cursor moves become spaces).
    t = raw[mark:].decode("utf-8", "replace")
    t = re.sub(r"\x1b\[[0-9;?]*[ -/]*[@-~]", " ", t)
    return re.sub(r"\s+", " ", t)


def press(keys, wait=1.5):
    mark = len(raw)
    os.write(fd, keys.encode())
    pump(wait)
    return text_since(mark)


def wait_for(pattern, secs=15):
    end = time.time() + secs
    while time.time() < end:
        pump(0.3)
        if re.search(pattern, text_since(0)):
            return True
    return False


def text_flow():
    check("the dashboard opens", wait_for(r"Needs you"), text_since(0)[-800:])
    out = press("j", 2)
    check("a title is shown whole (cut by characters, not bytes)", "TITLE_END" in out, out[-1500:])
    marks = ("[U+0301]", "[U+1161]", "[U+FE0F]", "[U+200D]")
    check("characters that would not be drawn are written out", all(m in out for m in marks), out[-1500:])
    out = press("a")
    check("...and count: the task cannot be accepted before the end was on screen", "Read the whole task first" in out, out)
    mark = len(raw)
    for _ in range(300):
        if "ZW_END" in text_since(mark):
            break
        press(" ", 0.1)
    check("the end of a task that grew past 64 KiB once written out can be reached", "ZW_END" in text_since(mark), text_since(mark)[-300:])
    for _ in range(3):
        press(" ", 0.3)
    out = press("a")
    check("...then it can be accepted", "Accept" in out and "y yes" in out, out)
    press("y", 3)
    agent_env = dict(ENV, CLAUDECODE="1")
    inbox = subprocess.run([BIN, "--json", "inbox"], env=agent_env, capture_output=True, text=True, timeout=60).stdout
    got = next((m["body"] for m in json.loads(inbox or "[]") if "ZW_END" in m.get("body", "")), "")
    check("the agent gets the text exactly as shown",
          got and all(m in got for m in marks) and not any(c in got for c in "\u0301\u1161\ufe0f\u200d\u00ad\t"), inbox[-600:])


def decisions_flow():
    # Only changed cells are redrawn: the count arrives after the first frame.
    check("the dashboard opens with what needs a decision", wait_for(r"Needs you") and wait_for(r"\(4\) │ 2 Access"), text_since(0)[-800:])
    first = text_since(0)
    check("an access request shows who, what and their reason", "asks for WRITE access" in first and "Their reason" in first, first[-1500:])
    out = press("w")
    check("allowing write asks first, saying what it does, with the answer keys",
          f"Give {PEER} WRITE access" in out and "add or change files" in out and "y yes" in out, out)
    out = press("n")
    check("anything but y cancels", "Cancelled" in out, out)
    check("...and nothing changed", any(r["status"] == "pending" for r in cli("requests")["incoming"]), cli("requests"))
    press("w")
    press("y", 3)
    grants = cli("grants")["issued"]
    check("y allows it: the peer has write access", any(g["peer"] == PEER and g["share"] == SHARE and g["mode"] == "write" for g in grants), grants)
    pump(4)
    check("escape sequences in peer text never reach the terminal",
          b"\x1b]0;PWNED" not in raw and b"\x1b[2J\x1b[HFAKE" not in raw, raw[-300:])
    press("j")
    out = press("a")
    check("a long task cannot be accepted before all of it was on screen", "Read the whole task first" in out, out)
    for _ in range(8):
        press(" ", 0.5)
    out = press("a")
    check("...after reading to the end it can", "Accept" in out and "LAST" in text_since(0), out)
    press("n")
    press("j")
    # The list changes underneath (a request above is decided elsewhere):
    # the selection stays on the same task.
    threading.Thread(target=lambda: subprocess.run([BIN, "task", "decline", task_id("check it")], env=ENV, capture_output=True)).start()
    pump(6)
    out = press("a")
    check("the selection follows the task when the list changes", "it starts: BBB" in out, out)
    press("y", 3)
    check("y accepts exactly that task", task_status("BBB") == "accepted" and task_status("line 1") == "pending",
          (task_status("BBB"), task_status("line 1")))
    before = cli("grants")["issued"]
    out = press("2")
    check("a peer's far-future expiry is shown, not a crash", "9999-12-31" in out, out[-600:])
    out = press("x")
    check("revoking asks first", "Revoke" in out and "ends at once" in out, out)
    press("y", 3)
    after = cli("grants")["issued"]
    check("y revokes the selected grant", before and before[0]["id"] not in [g["id"] for g in after] and len(after) == len(before) - 1, (before, after))
    # A daemon that does not answer must not freeze the keys.
    dpid = int(open(os.path.join(HOME, "daemon.lock")).read().strip())
    os.kill(dpid, signal.SIGSTOP)
    try:
        pump(4)
        mark = len(raw)
        t0 = time.time()
        os.write(fd, b"q")
        status = None
        while time.time() - t0 < 10:
            done, status = os.waitpid(pid, os.WNOHANG)
            if done:
                break
            pump(0.3)
        else:
            status = None
    finally:
        os.kill(dpid, signal.SIGCONT)
    pump(0.5)
    check("q quits at once (even with the daemon stuck) and restores the terminal",
          status is not None and os.WEXITSTATUS(status) == 0 and b"\x1b[?1049l" in raw[mark:], (status, raw[mark:][-200:]))


try:
    text_flow() if MODE == "text" else decisions_flow()
finally:
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    # macOS: a dying process waits for its unread terminal output to drain;
    # closing our end drops it (otherwise waitpid can hang forever).
    os.close(fd)
    try:
        os.waitpid(pid, 0)
    except ChildProcessError:
        pass
sys.exit(1 if FAILS else 0)
