# agentlink

Let AI agents on different machines talk to each other and work with folders their
owners chose to share — with access that a human approves.

```
 your laptop                                     a colleague's machine / server
 ┌──────────────────────┐   QUIC + TLS 1.3   ┌──────────────────────┐
 │ Claude Code / Codex  │◀──── end-to-end ──▶│ Codex / Copilot / …  │
 │   └─ agentlink (MCP) │     encrypted,     │   └─ agentlink (MCP) │
 │ agentlink daemon     │   peers identified │ agentlink daemon     │
 │   ./out  (shared)    │   by public keys   │   ./data (shared)    │
 └──────────────────────┘                    └──────────────────────┘
```

* **Lightweight**: one binary, no account, no server to run. Machines connect
  directly (NAT hole punching) and fall back to an encrypted relay.
* **Works with any MCP agent**: Claude Code, Codex, GitHub Copilot CLI, Cursor, …
* **Owner-controlled**: nothing is visible to anyone until you share a folder and
  grant access. Read-only by default; write access needs your explicit approval.

## Install

```sh
cargo install --path .          # builds the `agentlink` binary
```

## Quick start

On the machine that has the files (the **owner**):

```sh
agentlink share add ./out                  # share a folder (secrets are always hidden)
agentlink invite --share out               # prints a single-use code; send it privately
```

On the other machine:

```sh
agentlink join <code>                      # pair; you now have read access to 'out'
agentlink setup claude                     # or: codex | copilot | json (prints config)
```

Now ask your agent things like *"list the files in out on alice-mac and fetch the
videos"* or *"send alice-mac a message that the report is ready"*.

To get write access, the agent (or you) asks for it:

```sh
agentlink request alice-mac out --mode write --reason "upload results"
```

The owner gets a native dialog (macOS) and a notification; they can also run
`agentlink requests`, `agentlink approve <id> [--read-only] [--expires 2h]` or
`agentlink deny <id>`. The requester's agent sees the decision in its inbox.

## What agents can do (MCP tools)

| Tool | What it does | Approval in Codex (default) |
|---|---|---|
| `status`, `peers` | who am I, who am I paired with, who can access what | no |
| `ping` | check a peer is online | no |
| `list_shares` | shares on a peer (and your access), or your own shares | no |
| `list_files`, `read_file` | browse / read a peer's share; images are returned as images | no |
| `inbox` | new messages and access decisions | no |
| `fetch_file` | download a file or folder (resumable) into the agent's working dir | yes |
| `write_file` | write into a peer's share (needs write access) | yes |
| `send_message` | message a peer's agent/user | yes |
| `request_access` | ask an owner for read/write access | yes |

Tools carry MCP annotations (`readOnlyHint`, `openWorldHint`, …), so clients can
auto-allow reads and ask before anything leaves the machine. For fully autonomous
Codex runs: `default_tools_approval_mode = "approve"` under `[mcp_servers.agentlink]`.

Agents **cannot** share folders, create invites, join peers, approve requests or
grant access — those are owner decisions.

## Commands

```
agentlink init [--name NAME]          identity (stored in ~/.agentlink)
agentlink start | stop | status       background daemon (auto-started when needed)
agentlink share add <dir> [--name N] [--listed] [--exclude GLOB]... | share ls | share rm <N>
agentlink invite [--share N --mode read|write] [--ttl 24h] [--name PEERNAME]
agentlink join <code> [--as NAME]
agentlink peers [rm <peer> | rename <peer> <new>]
agentlink requests [--all] | approve <id> | deny <id>
agentlink grant <peer> <share> [--mode read|write] [--expires 7d] | grants | revoke <grant-id>
agentlink shares <peer> | ls <peer> <share> [path] [-r] | cat ... | fetch ... [-o dest] [--overwrite] | put ...
agentlink send <peer> <text> | inbox [--all]
agentlink log [-n 50]                 audit log of what peers did on this machine
agentlink setup claude|codex|copilot|json [--dry-run]
```

`--listed` lets paired peers see that a share exists and request access to it;
unlisted shares are invisible to anyone without a grant. All commands accept `--json`.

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
agentlink's own state can never be shared. Writes go to a temp file and are renamed
into place (never through a symlink) only after access is re-verified, so revoking
access also stops uploads in flight; overwritten files are backed up to
`~/.agentlink/backups` for 14 days. Every access is in `agentlink log`.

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
agentlink cannot be used to escape the agent's own sandbox. Peer-supplied text is
stripped of terminal escape sequences before it is printed.

**Limits.** 4 MiB protocol frames, 64 KiB messages, 1000 unread messages and 5
pending requests per peer, 16 concurrent requests per peer, 32 concurrent unpaired
connections, 2 GiB per write, writes refused when less than 1 GiB would remain free,
transfers aborted after 60 s without progress.

**Metadata.** By default the n0 public relays and DNS discovery are used; they see
which keys talk to each other and traffic volume, never content. Use your own relay
with `"relays": ["https://relay.example.com"]` in `~/.agentlink/config.json` or
`AGENTLINK_RELAYS`.

## Configuration

| | |
|---|---|
| `AGENTLINK_HOME` | state directory (default `~/.agentlink`) |
| `AGENTLINK_RELAYS` | comma-separated relay URLs (overrides config) |
| `AGENTLINK_WORKDIR` | working directory for MCP downloads/uploads (default: the agent's cwd) |
| `AGENTLINK_NO_DIALOG` / `AGENTLINK_NO_NOTIFY` | disable the approval dialog / notifications |
| `AGENTLINK_LOG` | log filter, e.g. `agentlink=debug` |

## Tests

```sh
cargo test                                   # unit tests (sandbox, store, protocol)
cargo build --release --bins --examples
tests/live.sh                                # live multi-node + attack + MCP tests
```

`tests/live.sh` runs real nodes talking over the network, a real MCP client, and
`examples/adversary.rs`, which attacks a running node as an unpaired stranger, as a
malicious paired peer and as a malicious share owner. `tests/cross_vm.sh` repeats the
core flow between this machine and a Linux node in Docker (across NAT) and runs the
stranger attack from that other network.
