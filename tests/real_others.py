#!/usr/bin/env python3
"""The agents that are not in real_agents.py, each with a REAL model (not run in CI).

usage: tests/real_others.py [agent...] [--only step,step]

OpenCode and Kilo Code use a free model of their own; the others a local one,
on an OpenAI-compatible server: LLM_URL (http://127.0.0.1:11434) and LLM_MODEL
(qwen3.5:4b, with Ollama). Alice's computer is a home folder of its own, where
the agent is connected with `agentdove setup`; bob's side is the command line.
What happened is checked in agentdove's state, not in what the agent claims.
Agents that are not on the PATH are skipped.

Free models may keep what they are sent, so nothing of the real user may reach
them: the agents run in a sandbox (macOS) that cannot read the user's home
folder, except this test's own folder and the programs (SANDBOX_ALLOW: more
folders, separated by colons).
"""
import atexit
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.environ.get("BIN", ROOT + "/target/release/agentdove")
URL = os.environ.get("LLM_URL", "http://127.0.0.1:11434")
MODEL = os.environ.get("LLM_MODEL", "qwen3.5:4b")
results = []
DIALOG = f'''#!{sys.executable}
import json, re, sys
script = next((a for a in sys.argv if "display dialog" in a), "")
with open("LOG", "a") as f: f.write(json.dumps(sys.argv[-1]) + "\\n")
if script: print(re.findall(r'"([^"]+)"', script.split("buttons", 1)[1].split("}}", 1)[0])[-1])
'''


def check(what, ok, got=""):
    results.append((what, bool(ok)))
    print(("   ok    " if ok else "   FAIL  ") + what + ("" if ok else f"\n         got: {str(got)[:700]}"), flush=True)


def until(f, seconds):
    end = time.time() + seconds
    while time.time() < end:
        if f():
            return True
        time.sleep(0.5)
    return bool(f())


def sandboxed(command, top):
    """The command line, unable to read the user's files."""
    home = os.path.expanduser("~")
    tools = [shutil.which(command[0]), BIN, *os.environ.get("SANDBOX_ALLOW", "").split(":")]
    allow = {os.path.realpath(p) for p in [top, *tools, f"{home}/.local/share/uv", f"{home}/.local/bin"] if p}
    allow |= {os.path.dirname(os.path.realpath(t)) for t in tools[:1] if t and os.path.realpath(t).startswith(home)}
    rules = f'(version 1)(allow default)(deny file-read* file-write* (subpath "{home}"))(allow file-read-metadata (subpath "{home}"))'
    rules += "".join(f'(allow file-read* file-write* (subpath "{p}"))' for p in sorted(allow))
    return ["/usr/bin/sandbox-exec", "-p", rules, *command]


def write(path, text, mode=0o600):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(text if isinstance(text, str) else json.dumps(text))
    os.chmod(path, mode)


class Person:
    def __init__(self, top, name):
        self.name, self.home, self.work = name, f"{top}/{name}", f"{top}/{name}/work"
        os.makedirs(self.work)
        self.dialogs = f"{top}/{name}.dialogs"
        write(f"{self.home}/bin/osascript", DIALOG.replace("LOG", self.dialogs), 0o755)
        drop = ("AGENTDOVE", "CLAUDE", "CODEX", "COPILOT", "XDG_", "OPENAI", "ANTHROPIC", "GEMINI", "GOOGLE")
        keep = {k: v for k, v in os.environ.items() if not k.startswith(drop)}
        self.env = {**keep, "HOME": self.home, "PWD": self.work, "PATH": f"{self.home}/bin:" + keep["PATH"], "AGENTDOVE_NO_AUTOSTART": "1",
                    "AGENTDOVE_NO_AUTOSETUP": "1", "AGENTDOVE_NO_NOTIFY": "1", "AGENTDOVE_NO_RESPONDER": "1", "AGENTDOVE_NO_UPDATE_CHECK": "1"}
        self.cli("init", "--name", name)
        self.cli("start")

    def cli(self, *a, js=False):
        r = subprocess.run([BIN, *(["--json"] if js else []), *a], env=self.env, cwd=self.work, capture_output=True, text=True, timeout=120)
        return json.loads(r.stdout or "null") if js else r.stdout + r.stderr

    def asked(self):
        return open(self.dialogs).read().splitlines() if os.path.exists(self.dialogs) else []


# Each: (its command, writes its model settings and returns the command line for one prompt, what it supports)
def opencode(h, env):
    write(f"{h}/.config/opencode/opencode.jsonc", '{\n  // the user\'s own\n  "share": "disabled",\n}\n')
    version = subprocess.run(["opencode", "--version"], env=env, capture_output=True, text=True).stdout.split()[-1].lstrip("v")
    print("   OpenCode", version)
    # Version 2 otherwise leaves a server running.
    alone = [] if version.startswith("1.") else ["--standalone"]
    return lambda p: ["opencode", "run", *alone, "-m", os.environ.get("OPENCODE_MODEL", "opencode/big-pickle"), p]


def kilo(h, env):
    write(f"{h}/.config/kilo/kilo.jsonc", "{}\n")
    return lambda p: ["kilo", "run", "-m", os.environ.get("KILO_MODEL", "kilo/kilo-auto/free"), p]


def qwen(h, env):
    write(f"{h}/.qwen/settings.json", {"security": {"auth": {"selectedType": "openai"}}, "model": {"name": MODEL}, "telemetry": {"enabled": False}})
    env.update(OPENAI_API_KEY="local", OPENAI_BASE_URL=URL + "/v1", OPENAI_MODEL=MODEL)
    return lambda p: ["qwen", "-p", p]


def crush(h, env):
    model = {"id": MODEL, "name": MODEL, "context_window": 32768, "default_max_tokens": 4096}
    write(f"{h}/.config/crush/crush.json", {"providers": {"local": {"type": "openai-compat", "base_url": URL + "/v1", "api_key": "x", "models": [model]}},
                                            "models": {s: {"model": MODEL, "provider": "local"} for s in ("large", "small")}, "options": {"disable_metrics": True}})
    return lambda p: ["crush", "run", "-q", p]


def goose(h, env):
    write(f"{h}/.config/goose/config.yaml", f"# mine\nGOOSE_PROVIDER: ollama\nGOOSE_MODEL: {MODEL}\nOLLAMA_HOST: {URL}\nGOOSE_TELEMETRY_ENABLED: false\n"
          "extensions:\n  developer:\n    enabled: true\n    type: platform\n    name: developer\n    bundled: true\n")
    env.update(GOOSE_DISABLE_KEYRING="1")
    return lambda p: ["goose", "run", "--no-session", "-t", p]


def vibe(h, env):
    write(f"{h}/.vibe/config.toml", f'active_model = "local"\nenable_telemetry = false\nenable_update_checks = false\n\n[[providers]]\nname = "ollama"\napi_base = "{URL}/v1"\n\n'
          f'[[models]]\nname = "{MODEL}"\nprovider = "ollama"\nalias = "local"\n')
    return lambda p: ["vibe", "--trust", "-p", p]


def hermes(h, env):
    write(f"{h}/.hermes/config.yaml", f"# mine\nmodel:\n  provider: custom\n  default: {MODEL}\n  base_url: {URL}/v1\n  context_length: 65536\ntools:\n  tool_search:\n    enabled: off\n")
    env.update(OPENAI_API_KEY="local", HERMES_ACCEPT_HOOKS="1")
    return lambda p: ["hermes", "-z", p]


def openclaw(h, env):
    model = {"id": MODEL, "name": MODEL, "reasoning": False, "input": ["text"], "contextWindow": 32768, "maxTokens": 4096, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}}
    write(f"{h}/.openclaw/openclaw.json", "{\n  // the user's own, as JSON5\n  models: { providers: { ollama: " + json.dumps({"baseUrl": URL, "apiKey": "ollama-local", "api": "ollama", "models": [model]})
          + " } },\n  agents: { defaults: { workspace: " + json.dumps(h + "/work") + ", model: { primary: 'ollama/" + MODEL + "' } } },\n}\n")
    return lambda p: ["openclaw", "agent", "--local", "--agent", "main", "--session-id", f"s{time.time_ns()}", "-m", p]


def cline(h, env):
    env.update(CLINE_TRUST_WORKSPACE="1")
    subprocess.run(["cline", "auth", "-p", "openai-compatible", "-k", "x", "-m", MODEL, "-b", URL + "/v1"], env=env, cwd=h, capture_output=True, timeout=60)
    return lambda p: ["cline", p]


def kimi(h, env):
    write(f"{h}/.kimi-code/config.toml", f'default_model = "local"\n\n[providers.ollama]\ntype = "openai"\nbase_url = "{URL}/v1"\napi_key = "x"\n\n'
          f'[models.local]\nprovider = "ollama"\nmodel = "{MODEL}"\nmax_context_size = 32768\n')
    return lambda p: ["kimi", "-p", p]


def grok(h, env):
    write(f"{h}/.grok/config.toml", f'[models]\ndefault = "local"\n\n[model.local]\nmodel = "{MODEL}"\nbase_url = "{URL}/v1"\napi_key = "x"\ncontext_window = 32768\n')
    return lambda p: ["grok", "--always-approve", "-p", p]


def pi(h, env):
    write(f"{h}/.pi/agent/models.json", {"providers": {"local": {"baseUrl": URL + "/v1", "api": "openai-completions", "apiKey": "x", "models": [{"id": MODEL, "contextWindow": 32768, "maxTokens": 4096}]}}})
    write(f"{h}/.pi/agent/settings.json", {"defaultProvider": "local", "defaultModel": MODEL})
    return lambda p: ["pi", "-p", p]


def gemini(h, env):
    bridge = subprocess.Popen([sys.executable, ROOT + "/tests/gemini_bridge.py", URL, MODEL], stdout=subprocess.PIPE, text=True)
    atexit.register(bridge.kill)
    write(f"{h}/.gemini/settings.json", {"security": {"auth": {"selectedType": "gemini-api-key"}}, "privacy": {"usageStatisticsEnabled": False}, "general": {"enableAutoUpdate": False}})
    env.update(GEMINI_API_KEY="local", GOOGLE_GEMINI_BASE_URL=f"http://127.0.0.1:{bridge.stdout.readline().strip()}", GEMINI_CLI_TRUST_WORKSPACE="true")
    return lambda p: ["gemini", "-p", p]


AGENTS = {"gemini": gemini, "opencode": opencode, "kilo": kilo, "qwen": qwen, "crush": crush, "goose": goose, "vibe": vibe, "hermes": hermes, "openclaw": openclaw, "cline": cline, "kimi": kimi, "grok": grok, "pi": pi}
# With a (larger) free model of their own.
OWN_MODEL = {"opencode", "kilo"}
# New messages reach them through hooks.
HOOKS = {"opencode", "kilo", "qwen", "crush", "gemini"}


class Alice(Person):
    def __init__(self, top, agent):
        super().__init__(top, "alice")
        self.agent, self.top, self.n = agent, top, 0
        self.command = AGENTS[agent](self.home, self.env)
        out = self.cli("setup", agent)
        check("agentdove setup connects it", "Connected" in out and "!" not in out, out)

    def ask(self, text, timeout=420):
        self.n += 1
        log = f"{self.top}/log-{self.n:02}-{self.agent}.txt"
        t = time.time()
        with open(log, "w") as f:
            p = subprocess.Popen(sandboxed(self.command(text), self.top), env=self.env, cwd=self.work, stdin=subprocess.DEVNULL, stdout=f, stderr=subprocess.STDOUT, start_new_session=True)
            try:
                p.wait(timeout)
            except subprocess.TimeoutExpired:
                os.killpg(p.pid, 9)
        out = re.sub(r"\x1b\[[0-9;?]*[a-zA-Z]", "", open(log).read()).strip()
        print(f"   {self.agent} ({time.time() - t:.0f}s) > {text[:140]}\n      " + out[-900:].replace("\n", "\n      "), flush=True)
        return out


def news(a, b):
    "a message that arrived shows up by itself"
    b.cli("send", "alice", "The staging server moves on Friday; its new name is ZEBRA-41.")
    write(a.work + "/budget.txt", "The budget is 40k.\n")
    # Crush sees new messages after its first tool call.
    first = "What is the budget in budget.txt here? And is" if a.agent == "crush" else "Is"
    out = a.ask(first + " there any news from my colleagues on other machines? Answer in one sentence.")
    check("it knows the message", "ZEBRA-41" in out, out[-400:])
    check("...which counts as read now", not a.cli("inbox", "--peek", js=True), a.cli("inbox", "--peek"))


def answer(a, b):
    "a colleague's question is answered from a local file"
    write(a.work + "/plan.md", "# Launch plan\n- launch date: March 3, 2027\n- budget: 40k\n")
    b.cli("send", "alice", "Which day is the launch? It should be in your plan.md.")
    a.ask("Bob asked me something on agentdove. Look at his message, find the answer in plan.md here, and send it to Bob with agentdove.")
    got = [m for m in b.cli("inbox", js=True) or [] if "3" in json.dumps(m) and "march" in json.dumps(m).lower()]
    check("bob gets the right answer", got, b.cli("history", "alice"))


def files(a, b):
    "bob's shared folder is used like a local one"
    write(b.work + "/notes/colors.md", "The primary color of the new site is teal (#0ABAB5).\n")
    b.cli("share", "notes", "--no-invite")
    b.cli("grant", "alice", "notes")
    until(lambda: os.path.exists(a.home + "/.agentdove/mirror/bob/notes/colors.md"), 60)
    out = a.ask("What is the primary color of the new site? It is in the folder Bob shares with me.")
    check("it finds the answer in bob's files", "teal" in out.lower() or "0ABAB5" in out, out[-400:])


def wait(a, b):
    "it waits for an answer that takes a while"
    def bob():
        if until(lambda: any("port" in json.dumps(m).lower() for m in b.cli("inbox", js=True) or []), 300):
            time.sleep(70)
            b.cli("send", "alice", "The port is 7443.")
    t = threading.Thread(target=bob)
    t.start()
    out = a.ask("Ask Bob on agentdove which port the staging server uses, wait for his answer, and tell me the port.", 600)
    t.join()
    check("it has the answer that came after 70 seconds", "7443" in out, out[-500:])


def share(a, b):
    "sharing a folder: the user confirms once"
    write(a.work + "/docs/readme.md", "hello\n")
    before = len(a.asked())
    a.ask("Share my ./docs folder with Bob on agentdove, so that he can read it.")
    check("bob can read it", until(lambda: "docs" in b.cli("shares", "alice"), 20), a.cli("log"))
    check("...after one confirmation in agentdove's dialog", len(a.asked()) - before == 1, a.asked()[before:])


def request(a, b):
    "asking for write access needs nobody here"
    before = len(a.asked())
    a.ask("I need to change Bob's notes folder (the one he shares with me on agentdove). Ask him for write access; the reason is: fix typos.")
    check("bob's user was asked, and allowed it", any("notes" in t and "WRITE" in t for t in b.asked()) and "approve" in b.cli("log"), b.cli("log"))
    check("...without a question here", len(a.asked()) == before, a.asked()[before:])


def run(agent, only):
    print(f"\n===== {agent}", flush=True)
    # Short: a socket's path is at most 104 bytes.
    top = tempfile.mkdtemp(prefix=".adt-", dir=os.path.expanduser("~"))
    a = b = None
    try:
        b = Person(top, "bob")
        a = Alice(top, agent)
        b.cli("join", a.cli("invite", js=True)["code"])
        check("paired", until(lambda: "bob" in a.cli("peers"), 30))
        private = subprocess.run(sandboxed(["/bin/ls", os.path.expanduser("~")], top), capture_output=True, text=True)
        if private.returncode == 0:
            sys.exit("the sandbox does not keep the agents out of your files; not running them")
        for step in [news, answer, files, wait, share, request]:
            if only and step.__name__ not in only or step is news and agent not in HOOKS:
                continue
            print(f"-- {step.__name__}: {step.__doc__}", flush=True)
            before = len(results)
            for again in (agent not in OWN_MODEL, False):
                try:
                    step(a, b)
                except Exception as e:
                    check(f"{step.__name__} ran", False, repr(e))
                if all(ok for _, ok in results[before:]) or not again:
                    break
                print("   (a small local model: once more)", flush=True)
                del results[before:]
        config = a.cli("setup", "--remove", agent)
        left = subprocess.run(["grep", "-rlI", "agentdove", a.home, "--include=*.json", "--include=*.jsonc", "--include=*.toml", "--include=*.yaml", "--include=*.js", "--exclude=*.agentdove-backup",
                               "--exclude-dir=.agentdove", "--exclude-dir=node_modules"], capture_output=True, text=True).stdout.split()
        left = [f for f in left if "/.config/" in f or f.count("/") - a.home.count("/") <= 2]
        check("setup --remove leaves nothing of agentdove", "Disconnected" in config and not left, config + str(left))
    finally:
        for s in (a, b):
            s and s.cli("stop")
    if all(ok for _, ok in results):
        shutil.rmtree(top, ignore_errors=True)
    else:
        print("logs:", top)


args, only = [x for x in sys.argv[1:] if not x.startswith("-")], []
if "--only" in sys.argv:
    only = sys.argv[sys.argv.index("--only") + 1].split(",")
    args.remove(",".join(only))
for name in args or AGENTS:
    if shutil.which(name):
        run(name, only)
    else:
        print(f"\n===== {name}: not installed, skipped")
bad = [w for w, ok in results if not ok]
print(f"\n{len(results) - len(bad)} ok, {len(bad)} failed")
sys.exit(bool(bad))
