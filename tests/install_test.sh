#!/usr/bin/env bash
# End-to-end installer test. Serves locally built release artifacts over HTTP
# (standing in for GitHub Releases) and runs install.sh:
#   1. on this Mac with a throwaway HOME (checks PATH + agent setup, and that
#      the real agent configs are untouched),
#   2. in clean Debian (curl) and Alpine (wget only) containers,
#   3. the exact "install and join" one-liner printed by `agentlink share`,
#      in a fresh container, against a node on this Mac (cold start).
#
#   cargo build --release --bins && tests/install_test.sh      (needs docker)
set -uo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
T=${AGENTLINK_TEST_DIR:-/tmp/agentlink-install-test}
PORT=${PORT:-8777}
PASS=0; FAIL=0; SERVER_PID=""
ok() { echo "PASS  $1"; PASS=$((PASS + 1)); }
bad() { echo "FAIL  $1"; FAIL=$((FAIL + 1)); }
sha() { python3 -c "import hashlib,sys;print(hashlib.sha256(open(sys.argv[1],'rb').read()).hexdigest())" "$1"; }
UNSET=(); for v in COPILOT_CLI COPILOT_AGENT_SESSION_ID CLAUDECODE CLAUDE_CODE_ENTRYPOINT CODEX_THREAD_ID CODEX_SESSION_ID CODEX_TOOL_CALL_ID CODEX_SANDBOX CODEX_SANDBOX_NETWORK_DISABLED CODEX_MANAGED_BY_NPM CURSOR_AGENT GEMINI_CLI; do UNSET+=(-u "$v"); done
cleanup() {
    [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null
    [ -S "$T/mac/agentlink.sock" ] && AGENTLINK_HOME="$T/mac" "$ROOT/target/release/agentlink" stop >/dev/null 2>&1
    [ -S "$T/home/.agentlink/agentlink.sock" ] && AGENTLINK_HOME="$T/home/.agentlink" "$T/home/.local/bin/agentlink" stop >/dev/null 2>&1
    true
}
trap cleanup EXIT
cleanup
rm -rf "$T" && mkdir -p "$T/dist"

# --- build release artifacts -------------------------------------------------
case "$(uname -m)" in arm64) MAC_TARGET=aarch64-apple-darwin ;; *) MAC_TARGET=x86_64-apple-darwin ;; esac
case "$(docker info --format '{{.Architecture}}' 2>/dev/null)" in aarch64 | arm64) LINUX_TARGET=aarch64-unknown-linux-musl ;; *) LINUX_TARGET=x86_64-unknown-linux-musl ;; esac
package() { # <binary> <target>
    mkdir -p "$T/pkg-$2" && cp "$1" "$T/pkg-$2/agentlink"
    tar -C "$T/pkg-$2" -czf "$T/dist/agentlink-$2.tar.gz" agentlink
    (cd "$T/dist" && echo "$(sha "agentlink-$2.tar.gz")  agentlink-$2.tar.gz" >"agentlink-$2.tar.gz.sha256")
}
package "$ROOT/target/release/agentlink" "$MAC_TARGET"
echo "building static Linux binary..."
docker run --rm -v "$ROOT":/src:ro -v agentlink-musl-target:/target -v agentlink-cargo:/usr/local/cargo/registry \
    -w /src -e CARGO_TARGET_DIR=/target rust:alpine sh -c 'apk add --no-cache musl-dev >/dev/null 2>&1 && cargo build --release --bins -q' || { echo "linux build failed"; exit 2; }
docker run --rm -v agentlink-musl-target:/t:ro alpine cat /t/release/agentlink >"$T/agentlink-linux"
package "$T/agentlink-linux" "$LINUX_TARGET"
cp "$ROOT/install.sh" "$T/dist/"
python3 -m http.server "$PORT" --bind 0.0.0.0 --directory "$T/dist" >/dev/null 2>&1 &
SERVER_PID=$!
disown "$SERVER_PID"
sleep 1
LOCAL="http://127.0.0.1:$PORT"
FROM_DOCKER="http://host.docker.internal:$PORT"

# --- 1. macOS, throwaway HOME ------------------------------------------------
REAL=("$HOME/.claude.json" "$HOME/.codex/config.toml" "$HOME/.copilot/mcp-config.json")
before=""; for f in "${REAL[@]}"; do [ -f "$f" ] && before+="$(sha "$f")"; done
H="$T/home"; mkdir -p "$H"
run_install() {
    env "${UNSET[@]}" HOME="$H" SHELL=/bin/zsh CODEX_HOME="$H/.codex" COPILOT_HOME="$H/.copilot" \
        AGENTLINK_HOME="$H/.agentlink" AGENTLINK_DOWNLOAD_BASE="$LOCAL" AGENTLINK_NO_AUTOSTART=1 \
        sh -c "curl -fsSL $LOCAL/install.sh | sh"
}
OUT=$(run_install 2>&1)
[ -x "$H/.local/bin/agentlink" ] && ok "installed to ~/.local/bin without sudo" || bad "not installed: $OUT"
grep -q "Installed agentlink" <<<"$OUT" && ok "installer reports version" || bad "installer output: $OUT"
[ "$(grep -c 'added by the agentlink installer' "$H/.zshrc" 2>/dev/null)" = 1 ] && ok "PATH added to ~/.zshrc" || bad "PATH not added"
run_install >/dev/null 2>&1
[ "$(grep -c 'added by the agentlink installer' "$H/.zshrc")" = 1 ] && ok "re-install does not duplicate PATH line" || bad "PATH line duplicated"
for a in "claude:Claude Code:$H/.claude.json" "codex:Codex:$H/.codex/config.toml" "copilot:GitHub Copilot CLI:$H/.copilot/mcp-config.json"; do
    bin=${a%%:*}; rest=${a#*:}; name=${rest%%:*}; file=${rest#*:}
    if command -v "$bin" >/dev/null; then
        grep -q "Connected $name" <<<"$OUT" && grep -q "agentlink" "$file" 2>/dev/null && ok "installer connected $name" || bad "$name not connected: $OUT"
    else
        echo "SKIP  $name not installed here"
    fi
done
STATUS=$(env "${UNSET[@]}" HOME="$H" CODEX_HOME="$H/.codex" COPILOT_HOME="$H/.copilot" AGENTLINK_HOME="$H/.agentlink" "$H/.local/bin/agentlink" doctor 2>&1)
grep -q "can use agentlink" <<<"$STATUS" && ok "doctor sees the connected agents" || bad "doctor: $STATUS"
OUT=$(env "${UNSET[@]}" HOME="$H" CODEX_HOME="$H/.codex" COPILOT_HOME="$H/.copilot" AGENTLINK_HOME="$H/.agentlink" "$H/.local/bin/agentlink" uninstall 2>&1)
grep -q "Disconnected" <<<"$OUT" && ! grep -q '"agentlink"' "$H/.copilot/mcp-config.json" 2>/dev/null && ok "uninstall disconnects agents" || bad "uninstall: $OUT"
after=""; for f in "${REAL[@]}"; do [ -f "$f" ] && after+="$(sha "$f")"; done
[ "$before" = "$after" ] && ok "real agent configs untouched" || bad "REAL AGENT CONFIGS CHANGED"
BAD=$(AGENTLINK_DOWNLOAD_BASE="$LOCAL/nope" sh "$ROOT/install.sh" 2>&1); [ $? -ne 0 ] && grep -q "download failed" <<<"$BAD" && ok "clear error when download fails" || bad "download failure: $BAD"
cp -R "$T/dist" "$T/dist-bad" && echo "0000  x" >"$T/dist-bad/agentlink-$MAC_TARGET.tar.gz.sha256"
python3 -m http.server $((PORT + 1)) --bind 127.0.0.1 --directory "$T/dist-bad" >/dev/null 2>&1 &
BADSRV=$!; disown "$BADSRV"; sleep 1
BAD=$(env HOME="$T/home2" AGENTLINK_DOWNLOAD_BASE="http://127.0.0.1:$((PORT + 1))" sh "$ROOT/install.sh" 2>&1); RC=$?
kill $BADSRV 2>/dev/null
[ $RC -ne 0 ] && grep -q "checksum mismatch" <<<"$BAD" && [ ! -e "$T/home2/.local/bin/agentlink" ] && ok "tampered download refused" || bad "checksum: $BAD"

# --- 2. clean Linux containers -----------------------------------------------
OUT=$(docker run --rm --add-host host.docker.internal:host-gateway -e AGENTLINK_NO_AUTOSTART=1 debian:bookworm-slim sh -c \
    "apt-get update -qq >/dev/null && apt-get install -y -qq curl >/dev/null 2>&1 && curl -fsSL $FROM_DOCKER/install.sh | AGENTLINK_DOWNLOAD_BASE=$FROM_DOCKER sh && ~/.local/bin/agentlink --version && grep -c agentlink ~/.profile" 2>&1)
grep -q "Installed agentlink" <<<"$OUT" && grep -q "No supported coding agent found" <<<"$OUT" && ok "debian (curl): installs, explains when no agent is present" || bad "debian: $OUT"
OUT=$(docker run --rm --add-host host.docker.internal:host-gateway alpine:latest sh -c \
    "wget -qO- $FROM_DOCKER/install.sh | AGENTLINK_DOWNLOAD_BASE=$FROM_DOCKER sh && ~/.local/bin/agentlink --version" 2>&1)
grep -q "Installed agentlink" <<<"$OUT" && ok "alpine (wget only): installs" || bad "alpine: $OUT"

# --- 3. cold start: the printed one-liner in a fresh container ---------------
mkdir -p "$T/shared" && echo "notes from the mac" >"$T/shared/notes.md"
SHARE_OUT=$(env "${UNSET[@]}" AGENTLINK_HOME="$T/mac" AGENTLINK_NO_DIALOG=1 AGENTLINK_NO_NOTIFY=1 AGENTLINK_NO_AUTOSETUP=1 \
    AGENTLINK_NO_AUTOSTART=1 AGENTLINK_INSTALL_URL="$FROM_DOCKER/install.sh" "$ROOT/target/release/agentlink" share "$T/shared" --name notes 2>&1)
ONE_LINER=$(grep -E '^\s+curl -fsSL .* \| sh -s -- join ' <<<"$SHARE_OUT" | sed 's/^ *//')
[ -n "$ONE_LINER" ] && ok "share printed an install-and-join one-liner" || bad "no one-liner: $SHARE_OUT"
ONE_LINER=${ONE_LINER/| sh -s/| AGENTLINK_DOWNLOAD_BASE=$FROM_DOCKER sh -s}
OUT=$(docker run --rm --add-host host.docker.internal:host-gateway -e AGENTLINK_NO_NOTIFY=1 debian:bookworm-slim sh -c \
    "apt-get update -qq >/dev/null && apt-get install -y -qq curl >/dev/null 2>&1 && $ONE_LINER && sleep 1 && ~/.local/bin/agentlink cat \$(~/.local/bin/agentlink --json peers | sed -n 's/.*\"name\": \"\\([^\"]*\\)\".*/\\1/p' | head -1) notes notes.md" 2>&1)
grep -q "Paired with" <<<"$OUT" && ok "fresh machine paired with one command" || bad "cold start pairing: $OUT"
grep -q "notes from the mac" <<<"$OUT" && ok "fresh machine read the shared file right away" || bad "cold start read: $OUT"
grep -q "start at login" <<<"$OUT" && ok "no systemd: start-at-login failure explained, not fatal" || bad "autostart message: $OUT"

echo
echo "================ $PASS passed, $FAIL failed ================"
[ "$FAIL" -eq 0 ]
