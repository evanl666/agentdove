# The README demo. Re-record (needs docker and a Linux agentdove binary):
#   docker run --rm -v "$PWD":/vhs -v /path/to/linux/agentdove:/usr/local/bin/agentdove:ro \
#     ghcr.io/charmbracelet/vhs assets/demo/demo.tape
Output assets/demo.gif

Require agentdove
Set Shell "bash"
Set FontSize 16
Set Width 1280
Set Height 720
Set Padding 26
Set Theme "Catppuccin Mocha"
Set WindowBar Colorful
Set BorderRadius 10
Set TypingSpeed 32ms

Hide
Type "source /vhs/assets/demo/setup.sh" Enter
Sleep 8s
Show

Type "# alice shares a folder with bob's machine (.env and other secrets stay hidden)" Sleep 500ms Enter
Type "agentdove share ./research" Sleep 400ms Enter
Wait+Screen@30s /expires/
Sleep 3.5s

Hide
Type `CODE=$(grep -oE 'ad2[A-Za-z0-9_-]{40,}' /tmp/last.out | head -1); bind "\"\C-x\": \"$CODE\""; as_bob; clear` Enter
Sleep 600ms
Show

Type "# on bob's machine, one command pairs the two" Sleep 500ms Enter
Type "agentdove join " Sleep 300ms Ctrl+X Sleep 900ms Enter
Wait+Screen@40s /access to their folder/
Sleep 2.5s
Type "# bob's agent can now search alice's notes..." Sleep 500ms Enter
Type `agentdove search alice research "launch date"` Sleep 400ms Enter
Wait+Screen@30s /plan.md/
Sleep 2.5s
Type "# ...and hand off what it learned" Sleep 500ms Enter
Type `agentdove send-file alice handoff.md --note "where I left off"` Sleep 400ms Enter
Wait+Screen@30s /Sent handoff/
Sleep 2s

Hide
Type "as_alice; clear" Enter
Sleep 600ms
Show

Type "# back on alice's laptop" Sleep 500ms Enter
Type "agentdove inbox" Sleep 400ms Enter
Wait+Screen@30s /where I left off/
Sleep 3s
Type "# agents do all of this through MCP tools: search_files, send_file, inbox, wait_for_message, ..." Sleep 500ms Enter
Sleep 1.5s
Type "# add it to Claude Code: /plugin install agentdove --marketplace evanl666/agentdove" Sleep 500ms Enter
Sleep 5s
