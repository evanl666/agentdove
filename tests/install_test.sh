#!/usr/bin/env bash
# End-to-end installer test. Serves locally built release artifacts over HTTP
# (standing in for GitHub Releases) and runs install.sh:
#   1. on this Mac with a throwaway HOME (checks PATH + agent setup, and that
#      the real agent configs are untouched),
#   2. in clean Debian (curl) and Alpine (wget only) containers,
#   3. the exact "install and join" one-liner printed by `agentdove share`,
#      in a fresh container, against a node on this Mac (cold start).
#
#   cargo build --release --bins && tests/install_test.sh      (needs docker)
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
T=${AGENTDOVE_TEST_DIR:-/tmp/agentdove-install-test}
PORT=${PORT:-8777}
PASS=0; FAIL=0; SERVER_PID=""
ok() { echo "PASS  $1"; PASS=$((PASS + 1)); }
bad() { echo "FAIL  $1"; FAIL=$((FAIL + 1)); }
sha() { python3 -c "import hashlib,sys;print(hashlib.sha256(open(sys.argv[1],'rb').read()).hexdigest())" "$1"; }
UNSET=(); for v in COPILOT_CLI COPILOT_AGENT_SESSION_ID CLAUDECODE CLAUDE_CODE_ENTRYPOINT CODEX_THREAD_ID CODEX_SESSION_ID CODEX_TOOL_CALL_ID CODEX_SANDBOX CODEX_SANDBOX_NETWORK_DISABLED CODEX_MANAGED_BY_NPM CURSOR_AGENT GEMINI_CLI; do UNSET+=(-u "$v"); done
cleanup() {
    [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null
    [ -S "$T/mac/agentdove.sock" ] && AGENTDOVE_HOME="$T/mac" "$ROOT/target/release/agentdove" stop >/dev/null 2>&1
    [ -S "$T/home/.agentdove/agentdove.sock" ] && AGENTDOVE_HOME="$T/home/.agentdove" "$T/home/.local/bin/agentdove" stop >/dev/null 2>&1
    [ -S "$T/plughome/.agentdove/agentdove.sock" ] && AGENTDOVE_HOME="$T/plughome/.agentdove" "$T/plughome/.local/bin/agentdove" stop >/dev/null 2>&1
    for q in second .agentdove; do [ -S "$T/autohome/$q/agentdove.sock" ] && AGENTDOVE_HOME="$T/autohome/$q" "$ROOT/target/release/agentdove" stop >/dev/null 2>&1; done
    true
}
trap cleanup EXIT
cleanup
rm -rf "$T" && mkdir -p "$T/dist"

# --- build release artifacts -------------------------------------------------
case "$(uname -m)" in arm64) MAC_TARGET=aarch64-apple-darwin ;; *) MAC_TARGET=x86_64-apple-darwin ;; esac
case "$(docker info --format '{{.Architecture}}' 2>/dev/null)" in aarch64 | arm64) LINUX_TARGET=aarch64-unknown-linux-musl ;; *) LINUX_TARGET=x86_64-unknown-linux-musl ;; esac
package() { # <binary> <target>
    mkdir -p "$T/pkg-$2" && cp "$1" "$T/pkg-$2/agentdove"
    tar -C "$T/pkg-$2" -czf "$T/dist/agentdove-$2.tar.gz" agentdove
    (cd "$T/dist" && echo "$(sha "agentdove-$2.tar.gz")  agentdove-$2.tar.gz" >"agentdove-$2.tar.gz.sha256")
}
package "$ROOT/target/release/agentdove" "$MAC_TARGET"
echo "building static Linux binary..."
docker run --rm -v "$ROOT":/src:ro -v agentdove-musl-target:/target -v agentdove-cargo:/usr/local/cargo/registry \
    -w /src -e CARGO_TARGET_DIR=/target rust:alpine sh -c 'apk add --no-cache musl-dev >/dev/null 2>&1 && cargo build --release --bins -q' || { echo "linux build failed"; exit 2; }
docker run --rm -v agentdove-musl-target:/t:ro alpine cat /t/release/agentdove >"$T/agentdove-linux"
package "$T/agentdove-linux" "$LINUX_TARGET"
cp "$ROOT/install.sh" "$T/dist/"
python3 -m http.server "$PORT" --bind 0.0.0.0 --directory "$T/dist" >/dev/null 2>&1 &
SERVER_PID=$!
disown "$SERVER_PID"
sleep 1
LOCAL="http://127.0.0.1:$PORT"
FROM_DOCKER="http://host.docker.internal:$PORT"

# --- 1. macOS, throwaway HOME ------------------------------------------------
REAL=("$HOME/.claude.json" "$HOME/.codex/config.toml" "$HOME/.copilot/mcp-config.json" "$HOME/.claude/settings.json" "$HOME/.codex/hooks.json" "$HOME/.copilot/hooks/agentdove.json")
before=""; for f in "${REAL[@]}"; do [ -f "$f" ] && before+="$(sha "$f")"; done
H="$T/home"; mkdir -p "$H"
run_install() {
    env "${UNSET[@]}" HOME="$H" SHELL=/bin/zsh CODEX_HOME="$H/.codex" COPILOT_HOME="$H/.copilot" \
        AGENTDOVE_HOME="$H/.agentdove" AGENTDOVE_DOWNLOAD_BASE="$LOCAL" AGENTDOVE_NO_AUTOSTART=1 \
        sh -c "curl -fsSL $LOCAL/install.sh | sh"
}
OUT=$(run_install 2>&1)
[ -x "$H/.local/bin/agentdove" ] && ok "installed to ~/.local/bin without sudo" || bad "not installed: $OUT"
grep -q "Installed agentdove" <<<"$OUT" && ok "installer reports version" || bad "installer output: $OUT"
[ "$(grep -c 'added by the agentdove installer' "$H/.zshenv" 2>/dev/null)" = 1 ] && ok "PATH added to ~/.zshenv" || bad "PATH not added"
run_install >/dev/null 2>&1
[ "$(grep -c 'added by the agentdove installer' "$H/.zshenv")" = 1 ] && ok "re-install does not duplicate PATH line" || bad "PATH line duplicated"
for a in "claude:Claude Code:$H/.claude.json" "codex:Codex:$H/.codex/config.toml" "copilot:GitHub Copilot CLI:$H/.copilot/mcp-config.json"; do
    bin=${a%%:*}; rest=${a#*:}; name=${rest%%:*}; file=${rest#*:}
    if command -v "$bin" >/dev/null; then
        grep -q "Connected $name" <<<"$OUT" && grep -q "agentdove" "$file" 2>/dev/null && ok "installer connected $name" || bad "$name not connected: $OUT"
    else
        echo "SKIP  $name not installed here"
    fi
done
HOOKS=("claude:$H/.claude/settings.json" "codex:$H/.codex/hooks.json" "copilot:$H/.copilot/hooks/agentdove.json")
for a in "${HOOKS[@]}"; do
    bin=${a%%:*}; file=${a#*:}
    command -v "$bin" >/dev/null || continue
    grep -Eq "agentdove'? hook 2>/dev/null" "$file" 2>/dev/null && ok "installer added the new-message hook for $bin" || bad "no hook for $bin: $(cat "$file" 2>&1 | head -c 300)"
done
if command -v codex >/dev/null; then
    python3 - "$H/.codex/config.toml" <<'EOF2' && ok "Codex leaves the tools agentdove confirms itself to agentdove (no second question)" || bad "codex tool approvals: $(cat "$H/.codex/config.toml")"
import re, sys
text = open(sys.argv[1]).read()
assert not re.search(r'tools\.(send_file|handoff)\]', text), "file sending must stay asked"
for t in ["share_folder", "grant_access", "approve_request", "create_invite", "join", "accept_task", "send_message", "wait_for_message", "write_file"]:
    assert re.search(r'^\[mcp_servers\.agentdove\.tools\.%s\]\s*\napproval_mode = "approve"' % t, text, re.M), t
EOF2
    grep -q '"PostToolUse"' "$H/.codex/hooks.json" && grep -q '"Stop"' "$H/.codex/hooks.json" && ok "Codex gets the PostToolUse and Stop hooks" || bad "codex hook events"
fi
if command -v claude >/dev/null; then
    python3 -c "import json,sys; d=json.load(open(sys.argv[1])); assert sys.argv[2] in d['permissions']['additionalDirectories']; assert 'Stop' in d['hooks'] and 'PostToolUse' in d['hooks']" \
        "$H/.claude/settings.json" "$H/.agentdove/mirror" && ok "Claude Code reads local copies without asking, and gets Stop/PostToolUse hooks" || bad "claude settings: $(cat "$H/.claude/settings.json")"
    python3 -c "import json,sys; a=json.load(open(sys.argv[1]))['permissions']['allow']; p='mcp__agentdove__'; assert {p+'send_message', p+'inbox', p+'accept_task'} <= set(a) and not {p+'send_file', p+'handoff', p+'join'} & set(a)" \
        "$H/.claude/settings.json" && ok "Claude Code uses the everyday tools without asking; sending files stays asked" || bad "claude allow list: $(cat "$H/.claude/settings.json")"
fi
STATUS=$(env "${UNSET[@]}" HOME="$H" CODEX_HOME="$H/.codex" COPILOT_HOME="$H/.copilot" AGENTDOVE_HOME="$H/.agentdove" "$H/.local/bin/agentdove" doctor 2>&1)
grep -q "can use agentdove" <<<"$STATUS" && ok "doctor sees the connected agents" || bad "doctor: $STATUS"
cp "$H/.local/bin/agentdove" "$T/agentdove-installed"
OUT=$(env "${UNSET[@]}" HOME="$H" CODEX_HOME="$H/.codex" COPILOT_HOME="$H/.copilot" AGENTDOVE_HOME="$H/.agentdove" "$H/.local/bin/agentdove" uninstall 2>&1)
grep -q "Disconnected" <<<"$OUT" && ! grep -q '"agentdove"' "$H/.copilot/mcp-config.json" 2>/dev/null && ok "uninstall disconnects agents" || bad "uninstall: $OUT"
[ ! -e "$H/.local/bin/agentdove" ] && grep -q "Removed .*/\.local/bin/agentdove" <<<"$OUT" && ok "uninstall removes the installed program" || bad "uninstall left the program: $OUT"
LEFT=""; for a in "${HOOKS[@]}"; do grep -Eq "agentdove'? hook" "${a#*:}" 2>/dev/null && LEFT+=" ${a%%:*}"; done
[ -z "$LEFT" ] && ok "uninstall removes the hooks" || bad "hooks left after uninstall:$LEFT"
! grep -q "agentdove" "$H/.claude/settings.json" 2>/dev/null && ok "uninstall removes the local-copy access from Claude Code" || bad "claude settings after uninstall: $(cat "$H/.claude/settings.json")"
! grep -q "agentdove" "$H/.codex/config.toml" 2>/dev/null && ok "uninstall removes agentdove from Codex's config" || bad "codex config after uninstall: $(cat "$H/.codex/config.toml")"
# A plugin left behind starts agentdove again: it must not reconnect the agents
# the user disconnected.
(sleep 20) | env "${UNSET[@]}" -u AGENTDOVE_HOME HOME="$H" CODEX_HOME="$H/.codex" COPILOT_HOME="$H/.copilot" \
    AGENTDOVE_NO_AUTOSTART=1 "$T/agentdove-installed" mcp >/dev/null 2>&1
LEFT=""; for a in "${HOOKS[@]}"; do grep -Eq "agentdove'? hook" "${a#*:}" 2>/dev/null && LEFT+=" ${a%%:*}"; done
[ -z "$LEFT" ] && ! grep -q "agentdove" "$H/.codex/config.toml" 2>/dev/null && ok "after uninstall, a plugin starting agentdove does not reconnect the agents" || bad "reconnected after uninstall:$LEFT"

# --- 1b. agents that already have agentdove another way ---------------------
P="$T/plughome"; mkdir -p "$P/.codex" "$P/.copilot" "$P/.local/bin" "$P/proj"
cp "$T/agentdove-installed" "$P/.local/bin/agentdove"
PR() { (cd "$P/proj" && env "${UNSET[@]}" HOME="$P" CODEX_HOME="$P/.codex" COPILOT_HOME="$P/.copilot" AGENTDOVE_NO_AUTOSTART=1 PATH="$P/.local/bin:$PATH" "$@"); }
if command -v claude >/dev/null; then
    PR claude mcp add agentdove -- npx -y agentdove mcp >/dev/null 2>&1 # local scope, this project only
    OUT=$(PR agentdove setup claude 2>&1) && ok "setup works next to a project-local agentdove entry" || bad "setup with a local entry: $OUT"
    PR claude mcp remove agentdove -s local >/dev/null 2>&1
    PR agentdove setup --remove claude >/dev/null 2>&1
fi
if command -v codex >/dev/null; then
    PR agentdove setup codex >/dev/null 2>&1
    python3 - "$P/.codex/config.toml" <<'EOF2'
import sys; p = sys.argv[1]; s = open(p).read()
open(p, "w").write(s.replace("[mcp_servers.agentdove]\n", "[mcp_servers.agentdove]\ndefault_tools_approval_mode = \"approve\"\n", 1))
EOF2
    OUT=$(PR agentdove setup codex 2>&1)
    grep -q "already connected" <<<"$OUT" && grep -q approve "$P/.codex/config.toml" && ok "re-running setup keeps settings added to the registration" || bad "setup dropped user settings: $OUT"
    PR agentdove setup --remove codex >/dev/null 2>&1
    PR agentdove setup --refresh-hooks >/dev/null 2>&1 # run by `agentdove update`
    ! grep -q agentdove <<<"$(PR codex mcp list 2>&1)" && ok "update's hook refresh does not reconnect a disconnected agent" || bad "refresh-hooks reconnected Codex"
    PR codex mcp add agentdove -- npx -y agentdove mcp >/dev/null 2>&1
    grep -q "Codex can use agentdove" <<<"$(PR agentdove doctor 2>&1)" && ok "an npx registration counts as connected" || bad "npx registration flagged"
    PR codex mcp remove agentdove >/dev/null 2>&1
fi
AGENTS=()
for a in "claude:Claude Code" "codex:Codex" "copilot:GitHub Copilot CLI"; do
    bin=${a%%:*}; command -v "$bin" >/dev/null || continue
    AGENTS+=("${a#*:}")
    PR "$bin" plugin marketplace add "$ROOT" >/dev/null 2>&1
    case $bin in
        claude) PR claude plugin install agentdove@agentdove >/dev/null 2>&1 ;;
        codex) PR codex plugin add agentdove@agentdove >/dev/null 2>&1 ;;
        copilot) PR copilot plugin install agentdove@agentdove >/dev/null 2>&1 ;;
    esac
done
if [ ${#AGENTS[@]} -gt 0 ]; then
    OUT=$(PR agentdove setup --dry-run 2>&1)
    [ "$(grep -c "uses its agentdove plugin" <<<"$OUT")" = ${#AGENTS[@]} ] && ok "setup --dry-run knows about the plugins" || bad "dry run with plugins: $OUT"
    OUT=$(PR agentdove setup 2>&1); RC=$?
    ALL=1; for n in "${AGENTS[@]}"; do grep -q "✓ $n can use agentdove through its agentdove plugin" <<<"$OUT" || ALL=""; done
    [ $RC = 0 ] && [ -n "$ALL" ] && ! grep -q "Connected" <<<"$OUT" && ok "setup leaves agents with the plugin alone" || bad "setup with plugins: $OUT"
    if command -v codex >/dev/null; then
        # Codex skips hooks of plugins with an Agent Plugins manifest.
        grep -Eq "agentdove'? hook" "$P/.codex/hooks.json" 2>/dev/null && ok "Codex with the plugin still gets the new-message hook" || bad "no Codex hook next to the plugin: $OUT"
    fi
    ! grep -Eq "agentdove'? hook" "$P/.claude/settings.json" "$P/.copilot/hooks/agentdove.json" 2>/dev/null && ok "plugins with their own hooks get no second one" || bad "duplicate hook next to a plugin"
    ! command -v claude >/dev/null || grep -q "No MCP server" <<<"$(PR claude mcp get agentdove 2>&1)" && ok "no duplicate agentdove next to the plugin" || bad "duplicate registration next to the plugin"
    OUT=$(PR agentdove doctor 2>&1)
    [ "$(grep -c "through its agentdove plugin" <<<"$OUT")" = ${#AGENTS[@]} ] && ok "doctor recognizes plugin installs" || bad "doctor with plugins: $OUT"
    if command -v claude >/dev/null; then
        # Another AGENTDOVE_HOME's registration is not ours to remove.
        PR env AGENTDOVE_HOME="$P/custom" agentdove setup claude >/dev/null 2>&1
        PR agentdove setup claude >/dev/null 2>&1
        grep -q "$P/custom" <<<"$(PR claude mcp get agentdove 2>&1)" && ok "setup leaves another home's registration alone" || bad "another home's registration removed"
        PR env AGENTDOVE_HOME="$P/custom" agentdove setup --remove claude >/dev/null 2>&1
        # Without Node.js the plugin cannot start: connect directly instead.
        if [ "$(head -c 2 "$(command -v claude)")" != "#!" ]; then
            NONODE="$T/nonode"; mkdir -p "$NONODE"; ln -sf "$(command -v claude)" "$NONODE/claude"
            OUT=$(PR env PATH="$P/.local/bin:$NONODE:/usr/bin:/bin" agentdove setup claude 2>&1)
            grep -q "Connected Claude Code" <<<"$OUT" && ok "no Node.js: connects directly instead of relying on the plugin" || bad "no-node setup: $OUT"
            grep -q "needs Node.js" <<<"$(PR env PATH="$P/.local/bin:$NONODE:/usr/bin:/bin" agentdove doctor 2>&1)" && ok "doctor explains the plugin needs Node.js" || bad "doctor without node"
            PR agentdove setup claude >/dev/null 2>&1
        fi
    fi
    OUT=$(PR agentdove uninstall 2>&1)
    [ "$(grep -c "still has the agentdove plugin" <<<"$OUT")" = ${#AGENTS[@]} ] && ok "uninstall explains how to remove the plugins" || bad "uninstall with plugins: $OUT"
    # Purge too (setup made a folder for local copies), with the plugins left.
    cp "$T/agentdove-installed" "$P/.local/bin/agentdove"
    PR agentdove setup >/dev/null 2>&1
    OUT=$(PR agentdove uninstall --purge 2>&1)
    grep -q "✓ Deleted" <<<"$OUT" && ok "uninstall --purge deletes a home with a local-copies folder" || bad "purge: $OUT"
    grep -q "kept only a note" <<<"$OUT" && ok "...keeping only a note while a plugin is left" || bad "purge note: $OUT"
    (sleep 20) | PR "$T/agentdove-installed" mcp >/dev/null 2>&1
    ! grep -Eq "agentdove'? hook" "$P/.codex/hooks.json" 2>/dev/null && ok "after uninstall --purge, a plugin starting agentdove does not reconnect the agents" || bad "reconnected after purge"
fi
# The user's own changes to what an agent asks survive updates.
if command -v codex >/dev/null && command -v claude >/dev/null; then
    V="$T/askhome"; mkdir -p "$V/.codex" "$V/.claude" "$V/proj"
    VR() { (cd "$V/proj" && env "${UNSET[@]}" -u AGENTDOVE_HOME HOME="$V" CODEX_HOME="$V/.codex" CLAUDE_CONFIG_DIR="$V/.claude" COPILOT_HOME="$V/.copilot" AGENTDOVE_NO_AUTOSTART=1 "$T/agentdove-installed" "$@"); }
    allow() { python3 -c "import json,sys; print(' '.join(json.load(open(sys.argv[1])).get('permissions',{}).get('allow',[])))" "$V/.claude/settings.json"; }
    echo '{"permissions":{"allow":["Bash(ls)"]}}' >"$V/.claude/settings.json"
    VR setup json >/dev/null 2>&1; VR setup claud >/dev/null 2>&1
    ! grep -q '"approved"' "$V/.agentdove/config.json" 2>/dev/null && ok "setup json, or a mistyped agent, changes nothing about asking" || bad "opted in: $(cat "$V/.agentdove/config.json")"
    VR setup claude codex >/dev/null 2>&1
    python3 - "$V/.claude/settings.json" "$V/.codex/config.toml" <<'EOF2'
import json, re, sys
p, c = sys.argv[1:]
d = json.load(open(p)); d["permissions"]["allow"].remove("mcp__agentdove__send_message"); json.dump(d, open(p, "w"))
t = open(c).read(); open(c, "w").write(re.sub(r'\[mcp_servers\.agentdove\.tools\.send_message\]\s*\napproval_mode = "approve"\n', "", t))
EOF2
    VR setup --refresh-hooks >/dev/null 2>&1 # run by `agentdove update`
    ! grep -q "__send_message" <<<"$(allow)" && ! grep -q "tools.send_message" "$V/.codex/config.toml" && grep -q "__inbox" <<<"$(allow)" && ok "an update keeps what the user changed about asking" || bad "update re-added: $(allow)"
    VR setup --ask claude codex >/dev/null 2>&1
    [ "$(allow)" = "Bash(ls)" ] && ! grep -q "tools.inbox" "$V/.codex/config.toml" && grep -q "tools.join" "$V/.codex/config.toml" && ok "setup --ask goes back to asking, and leaves the user's own rules" || bad "--ask: $(allow)"
    VR setup --no-ask claude codex >/dev/null 2>&1; VR setup --remove >/dev/null 2>&1
    [ "$(allow)" = "Bash(ls)" ] && ! grep -q agentdove "$V/.codex/config.toml" && ok "setup --remove takes agentdove's rules out again" || bad "--remove: $(allow) $(cat "$V/.codex/config.toml")"
fi

# --- 1c. only the default home connects the agents on its own ---------------
if command -v codex >/dev/null; then
    Q="$T/autohome"; mkdir -p "$Q/.codex" "$Q/.copilot" "$Q/proj"
    QR() { (cd "$Q/proj" && env "${UNSET[@]}" -u AGENTDOVE_HOME -u AGENTDOVE_NO_AUTOSETUP HOME="$Q" CODEX_HOME="$Q/.codex" COPILOT_HOME="$Q/.copilot" \
        AGENTDOVE_NO_AUTOSTART=1 AGENTDOVE_NO_DIALOG=1 AGENTDOVE_NO_NOTIFY=1 "$@"); }
    (sleep 20) | QR env AGENTDOVE_HOME="$Q/other" "$T/agentdove-installed" mcp >/dev/null 2>&1
    ! grep -q agentdove "$Q/.codex/config.toml" 2>/dev/null && ok "agentdove started with its own AGENTDOVE_HOME leaves the agents alone" || bad "a custom home connected the agents: $(cat "$Q/.codex/config.toml")"
    (sleep 30) | QR "$T/agentdove-installed" mcp >/dev/null 2>&1
    grep -q "mcp_servers.agentdove" "$Q/.codex/config.toml" 2>/dev/null && ! grep -q AGENTDOVE_HOME "$Q/.codex/config.toml" && grep -q '"approved"' "$Q/.agentdove/config.json" && ok "the first start of agentdove's MCP server (as a plugin runs it) connects the agents" || bad "no autosetup: $(cat "$Q/.codex/config.toml" 2>&1)"
    OUT=$(QR env AGENTDOVE_HOME="$Q/second" "$T/agentdove-installed" share "$Q/proj" --name p --no-invite 2>&1)
    ! grep -q AGENTDOVE_HOME "$Q/.codex/config.toml" && ! grep -q "$Q/second" "$Q/.codex/hooks.json" 2>/dev/null && grep -q "Codex uses another agentdove home" <<<"$OUT" \
        && ok "share in a second home does not take the agents from the first" || bad "a second home took Codex: $OUT"
    grep -q "AGENTDOVE_HOME=$Q/second .*setup codex" <<<"$OUT" && ok "...and says how to switch, for that home" || bad "switch hint: $OUT"
    QR env AGENTDOVE_HOME="$Q/second" "$T/agentdove-installed" stop >/dev/null 2>&1
    # AGENTDOVE_HOME set to the default folder is the default home: an old
    # registration of it is updated, not taken for another home.
    mkdir -p "$Q/old" && cp "$T/agentdove-installed" "$Q/old/agentdove"
    QR "$Q/old/agentdove" setup codex >/dev/null 2>&1 && rm -rf "$Q/.agentdove"
    OUT=$(QR env AGENTDOVE_HOME="$Q/.agentdove" "$T/agentdove-installed" share "$Q/proj" --name p --no-invite 2>&1)
    grep -Eq "^command = \"(/private)?$T/agentdove-installed\"" "$Q/.codex/config.toml" && ok "the default home named explicitly updates an old registration" || bad "old registration kept: $OUT $(cat "$Q/.codex/config.toml")"
    QR env AGENTDOVE_HOME="$Q/.agentdove" "$T/agentdove-installed" stop >/dev/null 2>&1
fi

after=""; for f in "${REAL[@]}"; do [ -f "$f" ] && after+="$(sha "$f")"; done
[ "$before" = "$after" ] && ok "real agent configs untouched" || bad "REAL AGENT CONFIGS CHANGED"
BAD=$(AGENTDOVE_DOWNLOAD_BASE="$LOCAL/nope" sh "$ROOT/install.sh" 2>&1); [ $? -ne 0 ] && grep -q "download failed" <<<"$BAD" && ok "clear error when download fails" || bad "download failure: $BAD"
cp -R "$T/dist" "$T/dist-bad" && echo "0000  x" >"$T/dist-bad/agentdove-$MAC_TARGET.tar.gz.sha256"
python3 -m http.server $((PORT + 1)) --bind 127.0.0.1 --directory "$T/dist-bad" >/dev/null 2>&1 &
BADSRV=$!; disown "$BADSRV"; sleep 1
BAD=$(env HOME="$T/home2" AGENTDOVE_DOWNLOAD_BASE="http://127.0.0.1:$((PORT + 1))" sh "$ROOT/install.sh" 2>&1); RC=$?
kill $BADSRV 2>/dev/null
[ $RC -ne 0 ] && grep -q "checksum mismatch" <<<"$BAD" && [ ! -e "$T/home2/.local/bin/agentdove" ] && ok "tampered download refused" || bad "checksum: $BAD"

# --- 2. clean Linux containers -----------------------------------------------
OUT=$(docker run --rm --add-host host.docker.internal:host-gateway -e AGENTDOVE_NO_AUTOSTART=1 debian:bookworm-slim sh -c \
    "apt-get update -qq >/dev/null && apt-get install -y -qq curl >/dev/null 2>&1 && curl -fsSL $FROM_DOCKER/install.sh | AGENTDOVE_DOWNLOAD_BASE=$FROM_DOCKER sh && ~/.local/bin/agentdove --version && grep -c agentdove ~/.profile" 2>&1)
grep -q "Installed agentdove" <<<"$OUT" && grep -q "No supported coding agent found" <<<"$OUT" && ok "debian (curl): installs, explains when no agent is present" || bad "debian: $OUT"
OUT=$(docker run --rm --add-host host.docker.internal:host-gateway alpine:latest sh -c \
    "wget -qO- $FROM_DOCKER/install.sh | AGENTDOVE_DOWNLOAD_BASE=$FROM_DOCKER sh && ~/.local/bin/agentdove --version" 2>&1)
grep -q "Installed agentdove" <<<"$OUT" && ok "alpine (wget only): installs" || bad "alpine: $OUT"

# --- 3. cold start: the printed one-liner in a fresh container ---------------
mkdir -p "$T/shared" && echo "notes from the mac" >"$T/shared/notes.md"
SHARE_OUT=$(env "${UNSET[@]}" AGENTDOVE_HOME="$T/mac" AGENTDOVE_NO_DIALOG=1 AGENTDOVE_NO_NOTIFY=1 AGENTDOVE_NO_AUTOSETUP=1 \
    AGENTDOVE_NO_AUTOSTART=1 AGENTDOVE_INSTALL_URL="$FROM_DOCKER/install.sh" "$ROOT/target/release/agentdove" share "$T/shared" --name notes 2>&1)
ONE_LINER=$(grep -E '^\s+curl -fsSL .* \| sh -s -- join ' <<<"$SHARE_OUT" | sed 's/^ *//')
[ -n "$ONE_LINER" ] && ok "share printed an install-and-join one-liner" || bad "no one-liner: $SHARE_OUT"
ONE_LINER=${ONE_LINER/| sh -s/| AGENTDOVE_DOWNLOAD_BASE=$FROM_DOCKER sh -s}
OUT=$(docker run --rm --add-host host.docker.internal:host-gateway -e AGENTDOVE_NO_NOTIFY=1 debian:bookworm-slim sh -c \
    "apt-get update -qq >/dev/null && apt-get install -y -qq curl >/dev/null 2>&1 && $ONE_LINER && sleep 1 && ~/.local/bin/agentdove cat \$(~/.local/bin/agentdove --json peers | sed -n 's/.*\"name\": \"\\([^\"]*\\)\".*/\\1/p' | head -1) notes notes.md" 2>&1)
grep -q "Paired with" <<<"$OUT" && ok "fresh machine paired with one command" || bad "cold start pairing: $OUT"
[ "$(grep -c "No supported coding agent" <<<"$OUT")" = 1 ] && ok "install + join report the agents once" || bad "agent lines repeated: $OUT"
grep -q "notes from the mac" <<<"$OUT" && ok "fresh machine read the shared file right away" || bad "cold start read: $OUT"
grep -q "start at login" <<<"$OUT" && ok "no systemd: start-at-login failure explained, not fatal" || bad "autostart message: $OUT"

echo
echo "================ $PASS passed, $FAIL failed ================"
[ "$FAIL" -eq 0 ]
