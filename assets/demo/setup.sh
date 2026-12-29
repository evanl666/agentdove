# Hidden setup for demo.tape: two agentdove "machines" (alice, bob) in one
# terminal. `as_alice` / `as_bob` switch between them.
export AGENTDOVE_NO_AUTOSTART=1 AGENTDOVE_NO_AUTOSETUP=1 AGENTDOVE_NO_NOTIFY=1 AGENTDOVE_NO_DIALOG=1
export AGENTDOVE_INSTALL_URL=https://github.com/evanl666/agentdove/releases/latest/download/install.sh
export HISTFILE=/dev/null
rm -rf /demo && mkdir -p /demo/alice/research/notes /demo/bob

cat >/demo/alice/research/notes/plan.md <<'EOF'
# Launch plan
- Owner: alice
- Launch date: October 14 (announce on the 13th)
- Open question: pricing for teams
EOF
cat >/demo/alice/research/notes/interviews.md <<'EOF'
# Customer interviews
Most teams want agents to hand off work between laptops and build servers.
EOF
echo "API_KEY=never-shared" >/demo/alice/research/.env

cat >/demo/bob/handoff.md <<'EOF'
# Handoff: pricing page
Done: draft copy, comparison table. Decided: per-seat pricing.
Open: confirm the launch date in alice's plan. Next: final review.
EOF

as_alice() {
    export AGENTDOVE_HOME=/demo/alice/.agentdove
    cd /demo/alice || return
    PS1='\[\e[1;35m\]alice@laptop\[\e[0m\] \[\e[2m\]~/work\[\e[0m\] $ '
}
as_bob() {
    export AGENTDOVE_HOME=/demo/bob/.agentdove
    cd /demo/bob || return
    PS1='\[\e[1;36m\]bob@build-server\[\e[0m\] \[\e[2m\]~/work\[\e[0m\] $ '
}
for who in alice bob; do
    "as_$who"
    agentdove init --name "$who" >/dev/null
    agentdove start >/dev/null
done
# Let both daemons come online before recording.
sleep 4
as_alice
clear
# Keep the last output so the tape can "paste" the invite code.
agentdove() { command agentdove "$@" 2>&1 | tee /tmp/last.out; return "${PIPESTATUS[0]}"; }
