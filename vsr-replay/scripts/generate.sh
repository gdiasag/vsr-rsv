#!/usr/bin/env bash
# Regenerates a .node/.edge test suite from VR_INC_RESEND.tla.
#
#   1. TLC dumps the state graph as a .dot with action labels on edges.
#   2. Mocket's path_generator.py walks that graph, edge-coverage guided,
#      and writes <out>.node and <out>.edge.
#
# Model choice matters a great deal here; see STRATEGY.md ("Why the
# published model does not fit"). The defaults below produce the pure
# view-change sub-protocol: 1,582 states, 6,211 edges, a 5.8 MB .dot, and
# 2,743 paths. Setting VALUES='{v1}' instead adds normal operations and
# takes it to 52,635 states and a 295 MB .dot; the spec's own
# `Values = {v1, v2}, StartViewOnTimerLimit = 2` exceeded 1.6 GB without
# terminating.
set -euo pipefail

SPEC_DIR="${SPEC_DIR:-$HOME/code/tla/vsr-tlaplus/vsr-revisited/paper/analysis/01-view-changes}"
MOCKET="${MOCKET:-$HOME/code/java/Mocket}"
OUT="${OUT:-$(pwd)/generated}"
END_ACTION="${END_ACTION:-ReceiveSV}"
VALUES="${VALUES:-{\}}"           # '{}' = view changes only; '{v1}' adds normal ops
SVC_LIMIT="${SVC_LIMIT:-1}"
REPLICAS="${REPLICAS:-3}"

# tla2tools needs to be new enough for TLCExt; the VS Code extension ships
# a current one alongside the community modules the spec EXTENDS.
TLA_TOOLS="${TLA_TOOLS:-$(ls "$HOME"/.vscode/extensions/tlaplus.vscode-ide-*/tools/tla2tools.jar | tail -1)}"
COMMUNITY="${COMMUNITY:-$(ls "$HOME"/.vscode/extensions/tlaplus.vscode-ide-*/tools/CommunityModules-deps.jar | tail -1)}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cp "$SPEC_DIR/VR_INC_RESEND.tla" "$work/"

cat > "$work/VR_INC_RESEND.cfg" <<CFG
CONSTANTS
    ReplicaCount = $REPLICAS
    Values = $VALUES
    StartViewOnTimerLimit = $SVC_LIMIT
    NoProgressChangeLimit = 0
    Normal = Normal
    ViewChange = ViewChange
    PrepareMsg = PrepareMsg
    PrepareOkMsg = PrepareOkMsg
    StartViewChangeMsg = StartViewChangeMsg
    DoViewChangeMsg = DoViewChangeMsg
    StartViewMsg = StartViewMsg
    Nil = Nil
SPECIFICATION Spec
VIEW view
INVARIANT
AcknowledgedWritesExistOnMajority
NoLogDivergence
NoReplicaMoreThanOneViewAheadOfMajority
CFG

# -deadlock: a bounded model reaches quiescent states with no successor,
#   which is not an error here.
# SPECIFICATION Spec (not LivenessSpec): liveness checking is both slower
#   and unnecessary for generating a state graph.
( cd "$work" && java -XX:+UseParallelGC -cp "$TLA_TOOLS:$COMMUNITY" tlc2.TLC \
    -workers 4 -deadlock -dump dot,colorize,actionlabels state.dot VR_INC_RESEND )

mkdir -p "$(dirname "$OUT")"
python3 "$MOCKET/inputs/path_generator.py" "$END_ACTION" "$work/state.dot" "$OUT"
echo "wrote $OUT.node and $OUT.edge"
echo "replay with: cargo run --release -p vsr-replay --example replay -- $OUT.node $OUT.edge $REPLICAS $END_ACTION"
