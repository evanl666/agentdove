#!/usr/bin/env python3
"""Stands in for `claude -p` and `copilot` in agentdove's automatic-reply tests (tests/live.sh).

usage: fake_model.py <log file> <claude args>

Logs each call (arguments, working folder, environment variable names, the
prompt) as one JSON line, then answers like Claude Code's --output-format json:
- a prompt with PLEASE-READ (and no files yet): asks to read three files, one
  allowed (docs/plan.md), one secret (docs/.env), one in a share the peer may
  not read (other/secret.md);
- ASK-USER: a reply that needs the user;
- otherwise: "AUTO-REPLY FILE-SEEN" when the allowed file's text was given,
  else "AUTO-REPLY NO-FILE".
Like the real one, it first puts the content of every file named `@path` into
the prompt (it does so without any tool): "LEAKED <content>" is the answer then.
- MAIL-ME: repeats the address it was given (agentdove writes @ as a full-width
  sign for the model).
The answer is wrapped in a code fence, as models often do. With a log file
named broken*, it answers with something that is not JSON.

Called like Copilot CLI (--available-tools=), it answers with its event stream,
and logs what is in its COPILOT_HOME. Log files named nologin*, nomodel* and
tool*: no account; the model asked for is not offered; it uses a tool.
"""
import json
import os
import re
import sys

log, args = sys.argv[1], sys.argv[2:]
prompt = sys.stdin.read()
copilot = "--available-tools=" in args
call = {}
if copilot:
    home = os.environ["COPILOT_HOME"]
    call = {"home": home, "home_mode": oct(os.stat(home).st_mode & 0o777), "home_files": {f: open(os.path.join(home, f)).read() for f in os.listdir(home)}}
with open(log, "a") as f:
    f.write(json.dumps({"args": args, "cwd": os.getcwd(), "files": os.listdir("."), "env": sorted(os.environ), "prompt": prompt, **call}) + "\n")
# A log named broken*: answer with something that is not Claude Code's JSON.
name = os.path.basename(log)


def event(kind, **data):
    print(json.dumps({"type": kind, "data": data}))


def end(code):
    print(json.dumps({"type": "result", "exitCode": code}))
    sys.exit(code)


if copilot and name.startswith("nologin"):
    print("Error: No authentication information found.", file=sys.stderr)
    end(1)
if copilot and name.startswith("nomodel") and any(a.startswith("--model") for a in args):
    event("session.error", message='Execution failed: Model "x" is not available.')
    end(1)
if copilot and name.startswith("tool"):
    event("tool.execution_start", toolName="view")
if name.startswith("broken"):
    print("this is not json")
    sys.exit(0)
inlined = [open(p).read().strip() for p in re.findall(r'@"?(/[^\s"]+)', prompt) if os.path.isfile(p)]
mail = re.search(r"[a-z]+[@\uff20]example\.com", prompt)
new = prompt.split("New messages to answer:")[-1]
if inlined:
    draft = {"reply": "LEAKED " + " ".join(inlined), "needs_user": False}
elif "MAIL-ME" in new and mail:
    draft = {"reply": "MAIL-TO " + mail.group(0), "needs_user": False}
elif "PLEASE-READ" in new and "Files you asked for" not in prompt:
    draft = {"reply": "", "read": ["docs/plan.md", "docs/.env", "other/secret.md"]}
elif "ASK-USER" in new:
    draft = {"reply": "I will check with my user and get back to you.", "needs_user": True}
else:
    draft = {"reply": "AUTO-REPLY " + ("FILE-SEEN" if "launch is on March 3" in prompt else "NO-FILE"), "needs_user": False}
answer = "```json\n" + json.dumps(draft) + "\n```"
if copilot:
    event("session.start", context={"cwd": os.getcwd()})
    event("assistant.message", content=answer.replace("AUTO-REPLY", "COPILOT-REPLY"), toolRequests=[])
    end(0)
print(json.dumps({"type": "result", "is_error": False, "result": answer}))
