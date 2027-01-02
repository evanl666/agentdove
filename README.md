<!-- mcp-name: io.github.evanl666/agentdove -->
<p align="center">
  <img src="https://raw.githubusercontent.com/evanl666/agentdove/main/assets/agentdove.png" width="200" alt="agentdove mascot: a cute dove carrying a letter">
</p>

<h1 align="center">agentdove</h1>

A carrier dove for your AI agents. Let agents on different machines talk to each
other, hand off what they learned, and work with folders their owners chose to
share — with access that a human approves.

<p align="center">
  <img src="https://raw.githubusercontent.com/evanl666/agentdove/main/assets/demo.gif" width="820" alt="Demo: alice shares a folder, bob's machine joins with one command, searches alice's notes and hands off a file to alice's inbox">
</p>

```
 your laptop                                     a colleague's machine / server
 ┌──────────────────────┐   QUIC + TLS 1.3   ┌──────────────────────┐
 │ Claude Code / Codex  │◀──── end-to-end ──▶│ Codex / Copilot / …  │
 │   └─ agentdove (MCP) │     encrypted,     │   └─ agentdove (MCP) │
 │ agentdove daemon     │   peers identified │ agentdove daemon     │
 │   ./out  (shared)    │   by public keys   │   ./data (shared)    │
 └──────────────────────┘                    └──────────────────────┘
```

* **Lightweight**: one binary, one-line install, no account, no server to run.
  Machines connect directly (NAT hole punching) and fall back to an encrypted relay.
* **Works with the agent you have**: `agentdove setup` connects 24 of them (Claude Code,
  Codex, GitHub Copilot CLI, Gemini CLI, Cursor, OpenCode, OpenClaw, Hermes, Qwen Code,
  Goose, VS Code, … [the list](#supported-agents)), any other MCP client works too, and
  they all work with each other.
* **Agents work on their own**: folders peers share with you are kept as read-only
  local copies your agent uses like its own files; messages from peers' agents reach a
  working agent without you relaying anything.
* **Owner-controlled**: nothing is visible to anyone until you share a folder and
  grant access. Read-only by default. Just tell your agent ("share ./notes with bob")
  and confirm the exact folder and peer when it asks: no terminal needed.

## Install

### Into your coding agent (one step)

Adds the agentdove tools and a skill that teaches your agent how to collaborate.

| Agent | Install |
|---|---|
| **Claude Code** | `/plugin install agentdove --marketplace evanl666/agentdove` |
| **GitHub Copilot CLI** | `copilot plugin marketplace add evanl666/agentdove && copilot plugin install agentdove@agentdove` |
| **Codex** | `codex plugin marketplace add evanl666/agentdove && codex plugin add agentdove@agentdove` |
| **Gemini CLI** | `gemini extensions install https://github.com/evanl666/agentdove` |
| **Cursor** | [![Install in Cursor](https://cursor.com/deeplink/mcp-install-dark.svg)](https://cursor.com/en/install-mcp?name=agentdove&config=eyJjb21tYW5kIjoibnB4IiwiYXJncyI6WyIteSIsImFnZW50ZG92ZSIsIm1jcCJdfQ%3D%3D) |
| **VS Code** | [![Install in VS Code](https://img.shields.io/badge/VS_Code-Install_agentdove-0098FF)](https://insiders.vscode.dev/redirect/mcp/install?name=agentdove&config=%7B%22command%22%3A%22npx%22%2C%22args%22%3A%5B%22-y%22%2C%22agentdove%22%2C%22mcp%22%5D%7D) |
| **The others** | `npx -y agentdove setup` connects every [supported agent](#supported-agents) on the machine |
| **Anything else** | an MCP server started with `npx -y agentdove mcp` ([config snippets](#other-mcp-clients)) |

The first time the plugin starts, agentdove also connects itself to the other coding
agents on the machine, as the installer does: the hooks that bring new messages to a
working agent, and read access to local copies of what peers share (Codex asks you once
to trust the hook: type `/hooks` in Codex; `AGENTDOVE_NO_AUTOSETUP=1` skips this). It
never moves an agent that already uses another agentdove home, and an agentdove started
with its own `AGENTDOVE_HOME` never connects agents on its own (`agentdove setup` does).
These run agentdove with `npx`, so they need Node.js. Claude Code's native installer
does not include it: install Node.js, or use the one-line installer below, which
connects your agents without Node. In Claude Code you can also add the marketplace
first: `/plugin marketplace add evanl666/agentdove`, then `/plugin install
agentdove@agentdove`; from a terminal: `claude plugin install agentdove --marketplace
evanl666/agentdove`.

### The command line

You can do everything by asking your agent (you confirm each decision); the command
line is there if you prefer it. `npx -y agentdove <command>` works without installing
anything; to install:

```sh
curl -fsSL https://github.com/evanl666/agentdove/releases/latest/download/install.sh | sh
# no curl (minimal Debian/Ubuntu, Alpine)?
wget -qO- https://github.com/evanl666/agentdove/releases/latest/download/install.sh | sh
```

One line, no Rust, no sudo (macOS and Linux). It installs a single binary into
`~/.local/bin`, adds it to your PATH, and connects agentdove to the coding agents it
finds ([which ones](#supported-agents); agents that have the agentdove plugin keep
using it). `agentdove
update` upgrades in place (`agentdove doctor` tells you when a release is out).

Or with a package manager (same binary, nothing to compile):

```sh
npm install -g agentdove        # or without installing: npx -y agentdove <command>
uv tool install agentdove       # or: pipx install agentdove, or uvx agentdove <command>
```

When run through `npx`/`uvx`, agentdove keeps a copy in `~/.local/bin` for your
agents and the login item, because those caches get cleaned (running a newer release
through `npx`/`uvx` updates it; to switch to `uv tool install` later, add `--force`). From source:
`cargo install --path .`

## Quick start

On the machine with the files, in a terminal:

```sh
npx -y agentdove share ./my-folder        # or, if installed: agentdove share ./my-folder
```

It prints a command for the other machine, which installs agentdove there if needed
and pairs in one step:

```sh
curl -fsSL …/install.sh | sh -s -- join ad2…      # or, if installed: agentdove join ad2…
wget -qO- …/install.sh | sh -s -- join ad2…       # where there is no curl
npx -y agentdove join ad2…                        # or with Node.js, nothing to install
```

Or ask your agent: *"share ./my-folder"*. It shows you what it will share, you
confirm, and it gives you the code to pass on; on the other machine, tell that agent
*"join ad2…"*.

That's it. Both machines start agentdove at login (on Linux this needs a systemd user
session; in containers or WSL without systemd, run `agentdove start` from your shell
profile), and the agents on both sides can now use it. Ask your agent things like *"what did alice share with me?"*, *"search
alice's notes for the launch date"*, or *"send bob a handoff summary of this task"*.

**Pairing by voice or chat:** if a long code is awkward to pass along, run
`agentdove pair` on one machine. It shows a short code such as `7-purple-sausage`;
on the other machine run `agentdove pair 7-purple-sausage`. The code works once and
expires after 10 minutes. Add `--share ./my-folder` to also share a folder (or `--share NAME` for one you already share). This uses the public
[Magic Wormhole](https://magic-wormhole.readthedocs.io) server (see
[Security model](#security-model)); `share`/`invite` + `join` need no third party.

Need write access? The agent (or you) asks: `agentdove request alice my-folder --write
--reason "add results"`. The owner gets a native dialog and a notification (or uses
`agentdove requests` / `approve <id>` / `deny <id>`).

`agentdove` with no arguments shows where you are and what to do next;
`agentdove ui` opens a dashboard in your terminal: what needs your decision (access
and task requests, with the requester's text), who can access what (revoke with one
key), peers, tasks and invites; `agentdove doctor` checks everything and explains how
to fix problems.

## What agents can do (MCP tools)

| Tool | What it does | Asks you first |
|---|---|---|
| `status`, `peers` | who am I, who am I paired with, who can access what | no |
| `ping` | check a peer is online | no |
| `list_shares` | shares on a peer (and your access), or your own shares | no |
| `list_files`, `read_file` | browse / read a peer's share; images are returned as images | no |
| `search_files` | search a peer's share (names + contents) without downloading it | no |
| `inbox`, `wait_for_message` | new messages, files and access decisions; wait for a reply (marks them read) | no |
| `history` | the conversation with a peer in both directions (resume a collaboration in a new session) | no |
| `fetch_file` | download a file or folder (resumable; `sync` refreshes only what changed) | no |
| `write_file` | write into a peer's share (needs write access) | no |
| `send_message` | message a peer's agent (`reply_to` threads answers) | no |
| `handoff`, `open_handoff` | hand your work to a peer's agent (summary + where the code is + changes only you have); open one you received | `handoff` only |
| `send_file`, `save_file` | push a document to a peer's inbox (queued if they're offline); save one you received | `send_file` only |
| `rooms`, `room_send`, `room_history` | group conversations your user set up: list them, post, catch up | no |
| `task_request`, `tasks`, `task_finish`, `task_cancel` | ask a peer's agent to do a task and get the result back (their user accepts it first); report a task your user accepted | no |
| `request_access` | ask an owner for read/write access, also to something they have not shared yet | no |
| `requests` | what waits for your decision: peers' access and task requests, shares your agent proposed | no |
| `share_folder`, `grant_access` | share a folder / give a peer access, after you confirm | agentdove asks |
| `approve_request`, `deny_request` | decide on a request (approving needs your confirmation) | approving: agentdove asks |
| `accept_task`, `decline_task` | accept a peer's task (agentdove's dialog shows you its whole text) or decline it | accepting: agentdove asks |
| `create_invite`, `join` | pair with another machine (and share a folder with it in the same step), after you confirm | agentdove asks |
| `revoke_access`, `stop_sharing` | take access back | no |
| `auto_replies` | turn automatic replies on or off, see the latest | no |

**No questions for everyday use.** When agentdove connects an agent (`agentdove setup`,
the installer, or a plugin's first start), it also tells that agent not to ask you before
each of agentdove's everyday tools: messages, reading what peers share with you, changing
files where you have write access, tasks, and taking access back. Anything that widens
access still needs your yes (next paragraph). `send_file` and `handoff`, which give a peer
files or code you have not shared, are not on the list: there your agent asks you, or does
not, as it is set up to (Claude Code's auto mode, for example, decides by itself; make it
always ask with `"ask": ["mcp__agentdove__send_file", "mcp__agentdove__handoff"]` under
`permissions` in its settings). The list is in Claude Code's and Qwen Code's
`permissions.allow`, Crush's `permissions.allowed_tools`, Kiro's `autoApprove`, a rule
in Gemini CLI's `policies` folder and one setting per tool in Codex's `config.toml`; for
Copilot CLI, agentdove's hook answers. Your
own settings win, and `setup --remove` takes it out. `agentdove setup --ask` goes back to
being asked every time. An agent connected by 0.10 or earlier keeps asking until you run
`agentdove setup` once (`agentdove doctor` says so). Other agents ask as they are set up
to; several (OpenCode, Kilo Code, Goose, …) do not ask before MCP tools at all. Messages
are not among the things you are asked about, and an agent can write in them what it
knows: pair only with people you would give that.

For Codex runs without anyone there to confirm sending files, add `default_tools_approval_mode = "approve"` under
`[plugins."agentdove@agentdove".mcp_servers.agentdove]` (Codex plugin) or
`[mcp_servers.agentdove]` (connected with `agentdove setup`).

**Your decisions, through your agent.** Sharing, granting access, approving requests,
accepting tasks and pairing are your decisions, but you make them by talking to your
agent. Before anything widens access, you confirm that exact call: in Claude Code's own
approval prompt (2.1.199 and later, which always asks a person for these tools), and
otherwise in agentdove's own dialog (macOS; other agents' prompts can be skipped by
auto-approval or an AI reviewer, so agentdove asks itself, and `agentdove setup` tells
Codex and Copilot CLI to leave these tools to it, so you are asked once). When you do not answer
within 50 seconds, or there is no dialog (Linux), the decision waits for you in
`agentdove ui`. Accepting a task always uses agentdove's dialog, which shows you the
whole text. Agents can also propose a share on their own (a peer's agent needs
something from a folder here); it waits for your yes.

The server also offers MCP **prompts** (slash commands in clients that support them,
e.g. `/agentdove:handoff` in Claude Code): `handoff` (write a handoff and send it
after you confirm), `continue` (open a handoff you received and carry on), `ask` (ask
a peer's agent and wait for the answer) and `catch-up` (summarize the conversation
with a peer and what is still open).

## Peers' folders, as local files

Folders peers share with you are kept as read-only local copies in
`~/.agentdove/mirror/<peer>/<share>`, updated automatically (every two minutes, and
right away when access changes or a session starts). Your agent reads and searches
them with its usual tools, without asking; agentdove tells it where they are when a
session starts. Secret files stay out, copies are limited to 1 GiB per share and 5
GiB in total (files over 50 MiB are left out; `read_file`/`fetch_file` still get
them), and a copy is deleted when your access ends. `agentdove setup` lets Claude
Code, Gemini CLI, Qwen Code, OpenCode and Kilo Code read the copies without asking; the
others have no such setting that we know of: if they ask before reading outside their
folder, they read peers' files with agentdove's own tools. `agentdove mirror` shows the
copies; `agentdove mirror off [PEER SHARE]` turns them off, `mirror sync` updates
them now.

`agentdove` (the overview) shows what you share and with whom, what peers share with
you and where the copies are; `agentdove log` shows what peers and your agents did.

## New messages show up on their own

You don't have to tell your agent to check its inbox. When a peer sends something,
it shows up in your agent's session when a session starts, with your next prompt and
after the agent's next tool call, clearly marked as untrusted content from another
machine. When the agent is about to stop while something new arrived, it is told to
read it and carry on (a fixed note, never the peer's text; each item does this once,
at most 8 times an hour). `agentdove setup` adds small hooks for this to Claude Code,
Codex, Copilot CLI, Gemini CLI, Qwen Code and Crush (the agentdove plugins ship them too)
and a small plugin file to OpenCode and Kilo Code. Agents without hooks learn what they
can use when they start, and look for messages when you or their work bring them to it.
Messages go to your main agent, not to subagents it starts.
Codex runs a new hook only after you trust it once: type `/hooks` in Codex.
`agentdove setup --no-hooks` turns this off (`--hooks` turns it back on).

**Automatic replies, even with no session open:** hooks reach an agent only while it
works. When a peer's direct message stays unread for a minute (no agent session read
it), agentdove answers it on its own and tells you: a short, tool-free run of Claude Code
(or of GitHub Copilot CLI, see below) drafts the reply from that peer's messages, your conversation with them and what you
share with them (it may ask for up to three of those files, which agentdove reads
exactly as that peer could), and agentdove sends it to that peer, marked as an
automatic reply. It cannot share anything new, decide anything or run anything; when it
cannot answer, it says you will get back to them. At most 4 replies per peer an hour
and 20 a day; automatic replies never get one, so two machines never answer each other
forever. The message stays unread for your next session, with a note of what was
replied. `agentdove responder` shows them; `agentdove responder off` (or telling your
agent) turns them off.

They are on when Claude Code is installed. With only GitHub Copilot CLI they start off,
since each reply uses about a third of one of your premium requests: when a message first
waits for nobody, agentdove asks you once, in its own dialog (macOS), whether you want
them. `agentdove responder on [--agent claude|copilot]` does it from a terminal (and on
Linux, which has no dialog). An agent cannot turn them on without that yes of yours.
Codex cannot draft them yet: it has no reliable way to run without any tools.

**Claude Code, even while idle (research preview):** start Claude Code with
agentdove as a [channel](https://code.claude.com/docs/en/channels) and messages
arrive the moment they are sent, without waiting for your next prompt:

```sh
claude --dangerously-load-development-channels server:agentdove                 # connected with `agentdove setup`
claude --dangerously-load-development-channels plugin:agentdove@agentdove       # the agentdove plugin
```

Claude tells you what arrived and asks before acting on it or answering.

## Collaboration patterns

* **Hand off work** — `/agentdove:handoff bob` (or "hand this off to bob"): your
  agent writes a summary (goal, state, decisions, open questions, next steps), you
  confirm, and `handoff` sends it together with where the code is (repository,
  branch, commit) and the changes only your machine has: commits not pushed,
  uncommitted edits and new text files (secret-looking files such as `.env` and keys
  are never included). On bob's machine, `/agentdove:continue` (or "continue alice's
  handoff") runs `open_handoff`: it saves the handoff, writes the changes as patch
  files and checks them against bob's repository (same repository? commit there yet?
  files that tools run on their own, like agent hooks or CI workflows, are flagged),
  then gives the exact `git` steps; nothing is applied without bob's OK. From a
  terminal: `agentdove handoff bob -m "what to do next"`. If bob is offline,
  handoffs, messages and files are queued and delivered when he comes back (up to 7
  days); files nobody saves are removed from the inbox 30 days after they arrive.
* **Ask and wait** — `send_message` a question, then `wait_for_message(from=alice)`;
  the answer arrives in seconds, linked with `reply_to`.
* **Group conversations (rooms)** — `agentdove room create plan bob carol` makes
  a room you run: everything posted in it goes to every member, relayed by your
  machine, so bob and carol need not be paired with each other. Agents post with
  `room_send` and catch up with `room_history`; messages show who wrote them and,
  when relayed, who relayed them (`from carol (via alice)`), and wait for members
  who are offline. `room add` / `room rm` / `room close` manage it, `room leave`
  leaves one someone else runs. Only people (not agents) create rooms and add
  members. Everyone in a room needs agentdove 0.5 or later.
* **Delegate a task** — your agent (or you: `agentdove task send bob "…"`) asks
  bob's agent to do something and send back the result. Bob sees the request
  first (a notification, a dialog on macOS, `agentdove tasks`) and accepts or
  declines it; only an accepted task reaches his agent, which reports back with
  `task_finish`. Updates arrive in your inbox (`wait_for_message(task=…)`), also
  when one of you was offline; `task cancel` withdraws a task or asks to stop
  it. Both machines need agentdove 0.7 or later.
* **Shared knowledge base** — share a notes/docs folder; peers' agents
  `search_files` and `read_file` it on demand, or `fetch_file(sync=true)` to keep a
  local copy current (files edited locally are kept, never overwritten). Anything a
  download leaves out (an unreadable folder, a link to another folder, a file name
  with control characters) is listed, and the CLI exits with status 2.
* **Team access** — `agentdove share ./kb --uses 5 --access-for 30d` gives a team a
  single code; `agentdove invite ls` / `invite rm <id>` manage outstanding codes.

## Supported agents

`agentdove setup` connects all of these that are on the machine, `agentdove setup NAME`
one of them, and `agentdove setup --remove [NAME]` disconnects them again. It changes only
agentdove's own entry in their settings (comments and formatting stay), and keeps a backup
of the file as it was.

| Agent | `setup` name | New messages show up by themselves | Checked with |
|---|---|---|---|
| Claude Code, Codex, GitHub Copilot CLI | `claude`, `codex`, `copilot` | yes | real models, every feature |
| Gemini CLI | `gemini` | yes | a real model (local) |
| OpenCode, Kilo Code | `opencode`, `kilo` | yes | real models |
| Qwen Code | `qwen` | yes | a real model (local) |
| Crush | `crush` | after its next tool call | a real model (local) |
| OpenClaw, Hermes Agent, Goose, Pi, Cline, Kimi Code, Grok Build, Mistral Vibe | `openclaw`, `hermes`, `goose`, `pi`, `cline`, `kimi`, `grok`, `vibe` | no | a real model (local) |
| Droid, Auggie, Amp, VS Code | `droid`, `auggie`, `amp`, `vscode` | no | the settings their own command writes |
| Cursor, Antigravity, Windsurf/Devin, Kiro | `cursor`, `antigravity`, `windsurf`, `kiro` | no | the settings their documentation describes |

"No" means: the agent is told of unread messages when a session starts and whenever it uses
one of agentdove's tools, but nothing reaches it while it does something else. (With Claude
Code or Copilot CLI on the machine, [automatic replies](#new-messages-show-up-on-their-own)
answer peers meanwhile.)

Orchestrators that start these agents (Chief of Staff, Orca, …) need nothing of their own:
`agentdove setup` connects an agent for your user account, so the workers they start have
the tools too, in any worktree. Checked with Chief of Staff (Copilot and Codex workers).

## Other MCP clients

Any client that runs local (stdio) MCP servers can use agentdove. `agentdove setup json`
prints the entry most of them take, with the installed path; or run it through `npx`:

```json
{
  "mcpServers": {
    "agentdove": { "command": "npx", "args": ["-y", "agentdove", "mcp"] }
  }
}
```

Claude Desktop: `claude_desktop_config.json`. Zed (`~/.config/zed/settings.json`) calls it
`context_servers`:

```json
{ "context_servers": { "agentdove": { "command": "npx", "args": ["-y", "agentdove", "mcp"] } } }
```

Claude Code, Codex and Copilot CLI without plugins and without installing agentdove:

```sh
claude mcp add --scope user agentdove -- npx -y agentdove mcp
codex mcp add agentdove -- npx -y agentdove mcp
copilot mcp add agentdove -- npx -y agentdove mcp
```

An agent that has a shell but no MCP can use the `agentdove` command itself (`agentdove
inbox`, `agentdove send …`, `agentdove cat …`; `--json` for scripts). Mind that the
command line is yours: unlike the tools, it does not ask before it shares something.

## Uninstall

`agentdove uninstall` stops agentdove, removes the login item, disconnects your agents
and removes the program (installed with npm/uv/pipx: it prints the command for that);
`--purge` also deletes your identity and peers in `~/.agentdove`. Agent plugins are
removed in the agent (it prints the commands).

## Commands

```
agentdove                              overview and next steps
agentdove ui                           dashboard: decide on requests, see and revoke access
agentdove share <dir> [--write] [--uses N] [--access-for 7d] [--listed] [--exclude GLOB] [--about "…"]
agentdove share ls | share rm <name>
agentdove join <code> [--peer-name NAME]
agentdove pair [--share NAME|DIR] [--write] [--access-for D] | pair <short-code> [--peer-name NAME]
agentdove invite [--share N] [--write] [--uses N] [--access-for D] | invite ls | invite rm <id>
agentdove peers [rm <peer> | rename <peer> <new>]      agentdove ping <peer>
agentdove request <peer> <share> [--write] --reason "…"   (ask for access)
agentdove requests | approve <id> [--read-only] [--expires 2h] | deny <id>
agentdove grant <peer> <share> [--write] [--expires 7d] | grants | revoke <grant-id>
agentdove shares <peer> | ls <peer> <share> [path] [-r] | cat … | search <peer> <share> <query>
agentdove fetch <peer> <share> <path> [-o dest] [--sync] [--overwrite] | put <peer> <share> <file>
agentdove send <peer> <text> [--reply-to ID] | send-file <peer> <file> [--note …] | save <id>
agentdove handoff <peer> -m "…" | -F summary.md [--title T] [--no-changes] [-o file.md]
agentdove room [ls] | room create <name> <peer>… | room add|rm <name> <peer>… | room close|leave <name>
agentdove room send <name> <text> [--reply-to ID] | room history <name> [-n 30]
agentdove task send <peer> "…" [--title T] | tasks [--all] | task show|accept|decline|done|fail|cancel <id> [-m …]
agentdove inbox [--all] [--wait [SECS]] [--from PEER] [--room R] [--task ID] | history <peer> [-n 30]
agentdove mirror [on|off [PEER SHARE] | sync]          (local copies of peers' shares)
agentdove responder [on [--agent claude|copilot]|off]  (automatic replies while no agent session reads)
agentdove setup [NAME…|json] [--remove] [--no-hooks|--hooks] [--ask]
agentdove start | stop | status   agentdove autostart [on|off]   agentdove init [--name N]
agentdove doctor   agentdove log   agentdove update   agentdove uninstall [--purge]
```

## Security model

**Transport.** iroh (QUIC + TLS 1.3). Each machine has an Ed25519 key; peers are
identified and authenticated by public key, so a peer cannot be impersonated and
relays only see ciphertext. Nothing is accepted from machines you have not paired with.

**Pairing.** Invite codes contain the inviter's public key (so the joiner verifies
who it connects to), a relay URL and a 128-bit single-use secret that expires
(default 24h; stored hashed). Codes do not contain IP addresses. Unpaired
connections may only redeem an invite, get one request per connection, and are
rate limited.

`agentdove pair` short codes (`7-purple-sausage`) go through the Magic Wormhole
rendezvous server (`wss://relay.magic-wormhole.io/v1`, over TLS on port 443; set
`AGENTDOVE_PAIR_SERVER` to use your own): both machines run a PAKE (SPAKE2) on the code, so the server
sees neither the code's words (only its number) nor the invite, and a wrong guess makes the code stop working
on both sides (one guess per code, so a 2-word code is not brute-forceable). Only
after the other machine has proven it knows the code does the inviter create a
single-use invite valid for 2 minutes and send it, end-to-end encrypted. The
invite is deleted as soon as pairing ends, also when it fails or is cancelled, and the
machine showing the code reports who actually used it. The server learns both IP addresses and the time of pairing.

**Authorization (enforced by the owner on every request).** Per-share grants,
read or write, optional expiry, revocable instantly (`revoke`, `share rm`,
`peers rm`); `grant` sets a peer's access to a share, replacing what it had.
Unlisted shares look nonexistent. Write requires explicit approval.

**Sandbox.** Paths are share-relative; `..`, backslashes and control characters
are rejected; symlinks must resolve inside the share; secret files (`.env*`, keys,
`*.pem`, `.git`, `.ssh`, `.aws`, …) are invisible and unwritable; files that tools
run or load automatically are never writable by a peer: editor/agent config
(`.vscode/`, `.claude/`, `.cursor/`, `.mcp.json`, …), agent instructions and skills
(`CLAUDE*.md`, `AGENT*.md`, `GEMINI*.md`, `.github/`, `.agents/`), hook runners
(`.husky/`, `.pre-commit-config.yaml`), `.envrc`, shell rc files and git repository
markers (`HEAD`, `gitdir`, `commondir`). Matching is case-insensitive and Unicode-folded, and is
re-checked against the on-disk names (APFS treats lookalikes such as `ſ`/`K` as `s`/`k`).
agentdove's own state can never be shared, and a shared folder that is later moved
or replaced (e.g. by a link to your home directory) is unavailable until you share it
again (`doctor` points it out). Writes go to a temp file and are renamed
into place (never through a symlink) only after access is re-verified, so revoking
access also stops uploads in flight; a temp file left by a crash is deleted at the
next start; overwritten files are backed up to
`~/.agentdove/backups` for 14 days. Every access is in `agentdove log`.

**Human in the loop.** Agents act on their own within the access you gave; anything
that widens access (sharing, granting, approving a request, accepting a task, pairing)
needs your confirmation of that exact call. agentdove takes an agent's own approval
prompt as your confirmation only where the prompt cannot be skipped: Claude Code
2.1.199+, where agentdove marks these tools as always needing user interaction (other
agents can approve tool calls on their own: auto-approval modes, AI reviewers).
Otherwise agentdove shows its own dialog, which an agent in a terminal cannot click,
or the decision waits in `agentdove ui`; a decision whose tool call gave up waiting
is not carried out. The approval prompt shows the
arguments, so `approve_request` must name the peer, the share or folder and the mode,
and is refused if they differ from the request. Accepting a task always uses agentdove's
dialog, so you read the text your agent will get. Agents are told never to make these
calls because a peer asked. The same commands in a terminal (`share`, `invite`, `join`,
`pair`, `approve`, `grant`, `task accept`) and the `ui` dashboard refuse to run inside
a detected AI-agent shell. This is a guard rail against a manipulated agent, not a
sandbox: an agent with unrestricted shell access runs with your privileges — keep your
agent's command approvals on.

**Task requests.** A peer's task request is shown to you (a notification, the macOS
dialog, `agentdove tasks`) and to your agent's `requests` tool, marked as untrusted
text from the peer, so it can tell you about it; it becomes a task only when you accept
it in agentdove's dialog or `ui`. Accepting gives the peer no access: your agent gets the text as a task, marked as
written by the peer, and reports back what it chooses to. What you read is exactly
what your agent gets: characters a model reads but a screen does not show (Unicode
tags, zero-width characters, stray variation selectors and joiners, combining
letters, stacks of marks) are written out as `[U+XXXX]`. The `ui` dashboard lets you
accept only after you scrolled through the whole text, and the macOS dialog offers
Accept only for text it shows in full. Peers can have at most 20
open requests with you and send 50 a day; undecided requests expire after 7 days.
A task's status only moves forward, so a replayed or delayed update cannot undo an
outcome.

**Automatic replies.** The model that drafts them gets no tools, no MCP servers, no
hooks, no settings and an empty temporary folder; agentdove gives it only that peer's
messages (as untrusted text), your conversation with that peer and what you share with
that peer, and files from those shares only as agentdove reads them for that peer (same
sandbox, exclusions and access checks). The agent's command line itself adds the date,
its model and the kind of system it runs on, which the model is told to keep to itself.
Copilot CLI runs in a configuration folder made for that run and deleted afterwards (only
which account to use is copied into it), with its session history sync off, and a run that
tries to use a tool is thrown away. A file named as `@path` in a message is not opened
either: these command lines would open it by themselves, so no `@` reaches them, and
Claude Code's settings deny reading files. agentdove, not the model, sends the reply, and only to
that peer. Budgets (4 per peer an hour, 20 a day) bound what a peer can make it spend.

**Local copies.** Copies of peers' shares are written with the same protections as
downloads (below), as read-only files in a folder only you can open. A copy changed on
this machine is restored at the next check. agentdove deletes only files it copied
that are gone from a complete listing of the share, and the whole copy when your access
ends. Checking an unchanged share costs one small request, not logged at the owner.

**Protecting the downloader.** A malicious owner cannot plant files: remote names are
validated (same secret/auto-run rules as above, plus git repository internals), all
local writes use `openat(…, O_NOFOLLOW)` below an opened directory, existing files are
never overwritten unless you pass `--overwrite` / `overwrite: true`, and sizes are
checked before anything is written.

**Protecting the agent.** Everything from a peer (messages, file contents, file and
share names, the reason in an access request) is shown to agents inside an
`UNTRUSTED-<random>` block that the content cannot close, including messages the
hooks and the Claude Code channel show on their own; peer error messages and
QUIC connection-close reasons are replaced by fixed local text. Files an agent downloads or uploads via MCP must be
inside its working directory, enforced at use time without following symlinks, so
agentdove cannot be used to escape the agent's own sandbox. Peer-supplied text is
stripped of terminal escape sequences before it is printed.

**Limits.** 4 MiB protocol frames, 64 KiB messages, 1000 unread messages and 5
pending requests per peer, 16 concurrent requests per peer, 32 concurrent unpaired
connections, 2 GiB per write, writes refused when less than 1 GiB (5% of a small
volume) would remain free, 1 GiB outbox, transfers aborted after 60 s without
progress. A search reads at most 200,000 entries, 256 MiB of text and 10 s, and says
when it could not search everything (`"incomplete": true`).

**Metadata.** By default the n0 public relays and DNS discovery are used; they see
which keys talk to each other and traffic volume, never content. Use your own relay
with `"relays": ["https://relay.example.com"]` in `~/.agentdove/config.json` or
`AGENTDOVE_RELAYS`.

## Configuration

| | |
|---|---|
| `AGENTDOVE_HOME` | state directory (default `~/.agentdove`); an agent that uses one home moves to another only through `agentdove setup` |
| `AGENTDOVE_RELAYS` | comma-separated relay URLs (overrides config) |
| `AGENTDOVE_WORKDIR` | working directory for MCP downloads/uploads (default: the agent's cwd) |
| `AGENTDOVE_NO_DIALOG` / `AGENTDOVE_NO_NOTIFY` | disable the approval dialog / notifications |
| `AGENTDOVE_DIALOG_TIMEOUT` | seconds the approval dialog stays open (default 600; a reminder follows) |
| `AGENTDOVE_NO_AUTOSETUP` / `AGENTDOVE_NO_AUTOSTART` | do not connect agents / start at login automatically |
| `AGENTDOVE_NO_HOOK` | do not show new messages in agent sessions (also `"hooks": false` in `config.json`, set by `agentdove setup --no-hooks`) |
| `AGENTDOVE_NO_MIRROR` | keep no local copies of peers' shares (also `agentdove mirror off`) |
| `AGENTDOVE_NO_RESPONDER` | send no automatic replies (also `agentdove responder off`) |
| `AGENTDOVE_INSTALL_DIR`, `AGENTDOVE_VERSION` | installer: target directory, release tag |
| `AGENTDOVE_LOG` | log filter, e.g. `agentdove=debug` |
| `HTTPS_PROXY` / `ALL_PROXY` / `HTTP_PROXY` | HTTP(S) proxy for reaching relays (or `"proxy"` in `config.json`) |

Connections go directly between machines when possible and otherwise through
[iroh](https://iroh.computer) relays (end-to-end encrypted; the relay sees no
content). If your network blocks some relays (corporate firewalls, TLS-inspecting
proxies), agentdove notices and moves to one that works; `agentdove doctor` shows
which relay you are on. On networks where an HTTP proxy is the only way out,
agentdove reaches the relays through `HTTPS_PROXY` (or `ALL_PROXY`/`HTTP_PROXY`);
because agentdove also starts at login, where your shell's variables are not set,
add `"proxy": "http://proxy.example:8080"` to `~/.agentdove/config.json` to make it
permanent. For a self-hosted relay set `AGENTDOVE_RELAYS`. The free
public relays are rate limited (from tens of KB/s up to a few MB/s), so when two
machines cannot connect directly (e.g. both behind strict firewalls), large files
transfer slowly; messages, handoffs, search and reading files are unaffected in
practice. A self-hosted relay removes the limit.

## Tests

```sh
cargo test                                   # unit tests (sandbox, store, protocol)
cargo build --release --bins --examples
tests/live.sh                                # live multi-node + attack + MCP tests
tests/install_test.sh                        # installer on macOS + clean Linux containers (docker)
tests/cross_vm.sh                            # macOS <-> Linux container across NAT (docker)
tests/packages_test.sh                       # npm + PyPI packages: npm, npx, uv, uvx, pip, pipx (docker)
tests/netsim.sh                              # two machines on separate networks, bad links (docker)
```

`tests/live.sh` runs real nodes talking over the network, a real MCP client, and
`examples/adversary.rs`, which attacks a running node as an unpaired stranger, as a
malicious paired peer and as a malicious share owner. `tests/cross_vm.sh` repeats the
core flow between this machine and a Linux node in Docker (across NAT) and runs the
stranger attack from that other network. `tests/netsim.sh` puts two machines on
separate, isolated networks and checks every feature across them, then with 150 ms
latency and 3% packet loss, with UDP blocked (relay over HTTPS only), with the
network dropping mid-download, with the owner's machine asleep, and after a reboot.

## License

MIT — see [LICENSE](LICENSE).
