# 🕊️ agentdove

A carrier dove for your AI agents. Let agents on different machines talk to each
other, hand off what they learned, and work with folders their owners chose to
share — with access that a human approves.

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
* **Works with any MCP agent**: Claude Code, Codex, GitHub Copilot CLI, Cursor, …
* **Owner-controlled**: nothing is visible to anyone until you share a folder and
  grant access. Read-only by default; write access needs your explicit approval.

## Install

One line, no Rust, no sudo (macOS and Linux):

```sh
curl -fsSL https://github.com/evanl666/agentdove/releases/latest/download/install.sh | sh
```

It installs a single binary into `~/.local/bin`, adds it to your PATH, and connects
agentdove to the coding agents it finds (Claude Code, Codex, GitHub Copilot CLI,
Cursor, Gemini CLI). You can also simply ask your agent to run that command.
`agentdove update` upgrades in place (`agentdove doctor` tells you when a new
release is out).

Or use a package manager (same binary, nothing to compile):

```sh
npm install -g agentdove        # or without installing: npx -y agentdove <command>
uv tool install agentdove       # or: pipx install agentdove, or uvx agentdove <command>
```

When run through `npx`/`uvx`, agentdove keeps a copy in `~/.local/bin` for your
agents and the login item, because those caches get cleaned. From source:
`cargo install --path .`

## Quick start

On the machine with the files:

```sh
agentdove share ./my-folder
```

It prints one line for the other machine, which installs agentdove there if needed
and pairs in one step:

```sh
curl -fsSL …/install.sh | sh -s -- join ad2…      # or, if installed: agentdove join ad2…
npx -y agentdove join ad2…                        # or with Node.js, nothing to install
```

That's it. Both machines start agentdove at login, and the agents on both sides can
now use it. Ask your agent things like *"what did alice share with me?"*, *"search
alice's notes for the launch date"*, or *"send bob a handoff summary of this task"*.

Need write access? The agent (or you) asks: `agentdove request alice my-folder --write
--reason "add results"`. The owner gets a native dialog and a notification (or uses
`agentdove requests` / `approve <id>` / `deny <id>`).

`agentdove` with no arguments shows where you are and what to do next;
`agentdove doctor` checks everything and explains how to fix problems.

## What agents can do (MCP tools)

| Tool | What it does | Approval in Codex (default) |
|---|---|---|
| `status`, `peers` | who am I, who am I paired with, who can access what | no |
| `ping` | check a peer is online | no |
| `list_shares` | shares on a peer (and your access), or your own shares | no |
| `list_files`, `read_file` | browse / read a peer's share; images are returned as images | no |
| `search_files` | search a peer's share (names + contents) without downloading it | no |
| `inbox`, `wait_for_message` | new messages, files and access decisions; wait for a reply | no |
| `history` | the conversation with a peer in both directions (resume a collaboration in a new session) | no |
| `fetch_file` | download a file or folder (resumable; `sync` refreshes only what changed) | yes |
| `write_file` | write into a peer's share (needs write access) | yes |
| `send_message` | message a peer's agent (`reply_to` threads answers) | yes |
| `send_file`, `save_file` | push a document (e.g. a handoff summary) to a peer's inbox (queued if they're offline); save one you received | yes |
| `request_access` | ask an owner for read/write access | yes |

Tools carry MCP annotations (`readOnlyHint`, `openWorldHint`, …), so clients can
auto-allow reads and ask before anything leaves the machine. For fully autonomous
Codex runs: `default_tools_approval_mode = "approve"` under `[mcp_servers.agentdove]`.

Agents **cannot** share folders, create invites, join peers, approve requests or
grant access — those are owner decisions.

The server also offers MCP **prompts** (slash commands in clients that support them,
e.g. `/agentdove:handoff` in Claude Code): `handoff` (write a handoff document and
send it after you confirm), `ask` (ask a peer's agent and wait for the answer) and
`catch-up` (summarize the conversation with a peer and what is still open).

## Collaboration patterns

* **Hand off work** — "summarize what you learned (context, decisions, open
  questions, relevant files) and `send_file` it to bob". Bob's agent sees it in its
  inbox and `save_file`s it into its workspace. If bob is offline, messages and
  files are queued and delivered automatically when he comes back (up to 7 days).
* **Ask and wait** — `send_message` a question, then `wait_for_message(from=alice)`;
  the answer arrives in seconds, linked with `reply_to`.
* **Shared knowledge base** — share a notes/docs folder; peers' agents
  `search_files` and `read_file` it on demand, or `fetch_file(sync=true)` to keep a
  local copy current.
* **Team access** — `agentdove share ./kb --uses 5 --access-for 30d` gives a team a
  single code; `agentdove invite ls` / `invite rm <id>` manage outstanding codes.

## Works with agent orchestrators

`agentdove setup` registers the MCP server at **user scope** for Claude Code, Codex
and Copilot CLI, so agents launched by orchestrators (Orca, Chief of Staff, …) and
in any worktree get the tools automatically. For other tools, `agentdove setup json`
prints a standard `mcpServers` snippet, and every command supports `--json` for
scripting.

## Commands

```
agentdove                              overview and next steps
agentdove share <dir> [--write] [--uses N] [--access-for 7d] [--listed] [--exclude GLOB]
agentdove share ls | share rm <name>
agentdove join <code> [--peer-name NAME]
agentdove invite [--share N] [--write] [--uses N] [--access-for D] | invite ls | invite rm <id>
agentdove peers [rm <peer> | rename <peer> <new>]      agentdove ping <peer>
agentdove requests | approve <id> [--read-only] [--expires 2h] | deny <id>
agentdove grant <peer> <share> [--write] [--expires 7d] | grants | revoke <grant-id>
agentdove shares <peer> | ls <peer> <share> [path] [-r] | cat … | search <peer> <share> <query>
agentdove fetch <peer> <share> <path> [-o dest] [--sync] [--overwrite] | put <peer> <share> <file>
agentdove send <peer> <text> [--reply-to ID] | send-file <peer> <file> [--note …] | save <id>
agentdove inbox [--all] [--wait [SECS]] [--from PEER] | history <peer> [-n 30]
agentdove setup [claude|codex|copilot|cursor|gemini|json] [--remove]
agentdove autostart [on|off]   agentdove doctor   agentdove log   agentdove update
agentdove uninstall [--purge]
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

**Authorization (enforced by the owner on every request).** Per-share grants,
read or write, optional expiry, revocable instantly (`revoke`, `share rm`,
`peers rm`). Unlisted shares look nonexistent. Write requires explicit approval.

**Sandbox.** Paths are share-relative; `..`, backslashes and control characters
are rejected; symlinks must resolve inside the share; secret files (`.env*`, keys,
`*.pem`, `.git`, `.ssh`, `.aws`, …) are invisible and unwritable; files that tools
run or load automatically are never writable by a peer: editor/agent config
(`.vscode/`, `.claude/`, `.cursor/`, `.mcp.json`, …), agent instructions and skills
(`CLAUDE*.md`, `AGENT*.md`, `GEMINI*.md`, `.github/`, `.agents/`), hook runners
(`.husky/`, `.pre-commit-config.yaml`), `.envrc`, shell rc files and git repository
markers (`HEAD`, `gitdir`, `commondir`). Matching is case-insensitive and Unicode-folded, and is
re-checked against the on-disk names (APFS treats lookalikes such as `ſ`/`K` as `s`/`k`).
agentdove's own state can never be shared. Writes go to a temp file and are renamed
into place (never through a symlink) only after access is re-verified, so revoking
access also stops uploads in flight; overwritten files are backed up to
`~/.agentdove/backups` for 14 days. Every access is in `agentdove log`.

**Human in the loop.** Access-expanding commands (`share add`, `invite`, `join`,
`approve`, `grant`) refuse to run inside a detected AI-agent shell (Claude Code,
Codex, Copilot CLI, Cursor, Gemini CLI) and are not available as MCP tools. This is
a guard rail against a manipulated agent, not a sandbox: an agent with unrestricted
shell access runs with your privileges — keep your agent's command approvals on.

**Protecting the downloader.** A malicious owner cannot plant files: remote names are
validated (same secret/auto-run rules as above, plus git repository internals), all
local writes use `openat(…, O_NOFOLLOW)` below an opened directory, existing files are
never overwritten unless you pass `--overwrite` / `overwrite: true`, and sizes are
checked before anything is written.

**Protecting the agent.** Everything from a peer (messages, file contents, file and
share names, the reason in an access request) is shown to agents inside an
`UNTRUSTED-<random>` block that the content cannot close; peer error messages and
QUIC connection-close reasons are replaced by fixed local text. Files an agent downloads or uploads via MCP must be
inside its working directory, enforced at use time without following symlinks, so
agentdove cannot be used to escape the agent's own sandbox. Peer-supplied text is
stripped of terminal escape sequences before it is printed.

**Limits.** 4 MiB protocol frames, 64 KiB messages, 1000 unread messages and 5
pending requests per peer, 16 concurrent requests per peer, 32 concurrent unpaired
connections, 2 GiB per write, writes refused when less than 1 GiB would remain free,
transfers aborted after 60 s without progress.

**Metadata.** By default the n0 public relays and DNS discovery are used; they see
which keys talk to each other and traffic volume, never content. Use your own relay
with `"relays": ["https://relay.example.com"]` in `~/.agentdove/config.json` or
`AGENTDOVE_RELAYS`.

## Configuration

| | |
|---|---|
| `AGENTDOVE_HOME` | state directory (default `~/.agentdove`) |
| `AGENTDOVE_RELAYS` | comma-separated relay URLs (overrides config) |
| `AGENTDOVE_WORKDIR` | working directory for MCP downloads/uploads (default: the agent's cwd) |
| `AGENTDOVE_NO_DIALOG` / `AGENTDOVE_NO_NOTIFY` | disable the approval dialog / notifications |
| `AGENTDOVE_DIALOG_TIMEOUT` | seconds the approval dialog stays open (default 600; a reminder follows) |
| `AGENTDOVE_NO_AUTOSETUP` / `AGENTDOVE_NO_AUTOSTART` | do not connect agents / start at login automatically |
| `AGENTDOVE_INSTALL_DIR`, `AGENTDOVE_VERSION` | installer: target directory, release tag |
| `AGENTDOVE_LOG` | log filter, e.g. `agentdove=debug` |

Connections go directly between machines when possible and otherwise through
[iroh](https://iroh.computer) relays (end-to-end encrypted; the relay sees no
content). If your network blocks some relays (corporate firewalls, TLS-inspecting
proxies), agentdove notices and moves to one that works; `agentdove doctor` shows
which relay you are on. For a self-hosted relay set `AGENTDOVE_RELAYS`.

## Tests

```sh
cargo test                                   # unit tests (sandbox, store, protocol)
cargo build --release --bins --examples
tests/live.sh                                # live multi-node + attack + MCP tests
tests/install_test.sh                        # installer on macOS + clean Linux containers (docker)
tests/cross_vm.sh                            # macOS <-> Linux container across NAT (docker)
tests/packages_test.sh                       # npm + PyPI packages: npm, npx, uv, uvx, pip, pipx (docker)
```

`tests/live.sh` runs real nodes talking over the network, a real MCP client, and
`examples/adversary.rs`, which attacks a running node as an unpaired stranger, as a
malicious paired peer and as a malicious share owner. `tests/cross_vm.sh` repeats the
core flow between this machine and a Linux node in Docker (across NAT) and runs the
stranger attack from that other network.

## License

MIT — see [LICENSE](LICENSE).
