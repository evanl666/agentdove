#!/bin/bash
# fake_claude.sh <claude args>: runs fake_claude.py under a process named
# "claude" with these arguments, as Claude Code would start agentdove's MCP
# server. perl (unlike macOS's python3) keeps the argv[0] given by exec -a.
FAKE_PY="$(cd "$(dirname "$0")" && pwd)/fake_claude.py"
export FAKE_PY
exec -a claude perl -e 'exit(system("python3", $ENV{FAKE_PY}) >> 8)' -- "$@"
