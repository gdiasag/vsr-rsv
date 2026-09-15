#!/usr/bin/env bash
#
# Generates a .node/.edge test suite from one of the two VSR specifications.
#
#   1. TLC dumps the state graph as a .dot with action labels on edges.
#   2. Mocket's path_generator.py walks that graph, edge-coverage guided,
#      and writes <out>.node and <out>.edge.
#
# Neither step is modified; the whole point of the exercise is to consume
# the model checker's output as the tool produces it.
#
# BOUNDING THE MODEL
#
# The spec's published constants do not fit through this pipeline: TLC
# passed 1.6 GB of state.dot without terminating, and path_generator.py
# loads the entire graph into a networkx DiGraph in memory. What explodes
# is the message bag -- Discard never removes a key, so `messages` grows
# monotonically and every delivery interleaving is a distinct state.
#
# --max-in-flight is usually the better of the two bounds. --max-messages
# caps how many distinct messages may ever exist, so a long behaviour trips
# it even if only two are ever in flight at once; --max-in-flight caps only
# how many may be undelivered simultaneously, which is what actually drives
# the interleaving count, and lets a behaviour run to completion.
#
# So the model is bounded with a TLA+ state CONSTRAINT rather than by
# truncating the dump. TLC writes breadth-first, so a size-truncated dump
# is a *shallow* prefix: every short behaviour and no completed view change
# carrying a non-trivial log. A constraint prunes width instead, leaving
# SendSV, ReceiveSV and SendGetState reachable, and every generated path
# stays a complete spec behaviour within a bound you can state in one line.
#
# --max-dot-gb is therefore only a safety valve: it aborts rather than
# filling the disk. If a run trips it, tighten --max-messages.
#
set -euo pipefail

usage() {
    sed -n '2,40p' "$0" | sed 's/^#\s\?//'
    cat <<'EOF_USAGE'

USAGE
    generate.sh [options]

OPTIONS
    --spec NAME          view-change (default) or state-transfer
    --replicas N         ReplicaCount (default 3)
    --values SET         Values, e.g. '{}' '{v1}' '{v1,v2}' (default '{}')
    --svc-limit N        StartViewOnTimerLimit (default 1)

    --max-messages N     bound |DOMAIN messages|, i.e. how many distinct
                         messages may ever exist
    --max-in-flight N    bound how many may be UNDELIVERED at once -- usually
                         the better lever: it caps concurrency without
                         capping how far a behaviour can run
    --max-view N         bound rep_view_number
    --max-ops N          bound rep_op_number
                         omit any of these to leave that conjunct out

    --end-action NAME    path_generator.py's END_ACTION
                         (default ReceiveSV / ReceiveNewState per spec)
    --por                enable Mocket's partial-order reduction
    --jvm-heap SIZE      TLC -Xmx (default 8g)
    --workers N          TLC workers (default 1; >1 makes the dump order,
                         and so the generated suite, non-reproducible)
    --max-dot-gb N       abort if state.dot exceeds this (default 16)
    --out PREFIX         output prefix (default ./generated)
    --keep-dot           keep state.dot next to the output
EOF_USAGE
    exit "${1:-0}"
}

SPEC=view-change
REPLICAS=3
VALUES='{}'
SVC_LIMIT=1
MAX_MESSAGES=
MAX_IN_FLIGHT=
MAX_VIEW=
MAX_OPS=
END_ACTION=
POR=
JVM_HEAP=8g
WORKERS=1
MAX_DOT_GB=16
OUT="$(pwd)/generated"
KEEP_DOT=

while [ $# -gt 0 ]; do
    case "$1" in
        --spec)         SPEC="$2"; shift 2 ;;
        --replicas)     REPLICAS="$2"; shift 2 ;;
        --values)       VALUES="$2"; shift 2 ;;
        --svc-limit)    SVC_LIMIT="$2"; shift 2 ;;
        --max-messages) MAX_MESSAGES="$2"; shift 2 ;;
        --max-in-flight) MAX_IN_FLIGHT="$2"; shift 2 ;;
        --max-view)     MAX_VIEW="$2"; shift 2 ;;
        --max-ops)      MAX_OPS="$2"; shift 2 ;;
        --end-action)   END_ACTION="$2"; shift 2 ;;
        --por)          POR=POR; shift ;;
        --jvm-heap)     JVM_HEAP="$2"; shift 2 ;;
        --workers)      WORKERS="$2"; shift 2 ;;
        --max-dot-gb)   MAX_DOT_GB="$2"; shift 2 ;;
        --out)          OUT="$2"; shift 2 ;;
        --keep-dot)     KEEP_DOT=1; shift ;;
        -h|--help)      usage 0 ;;
        *) echo "unknown option: $1" >&2; usage 1 ;;
    esac
done

ANALYSIS="${ANALYSIS:-$HOME/code/tla/vsr-tlaplus/vsr-revisited/paper/analysis}"
MOCKET="${MOCKET:-$HOME/code/java/Mocket}"

case "$SPEC" in
    view-change)
        MODULE=VR_INC_RESEND
        SPEC_DIR="$ANALYSIS/01-view-changes"
        INVARIANTS=$'AcknowledgedWritesExistOnMajority\nNoLogDivergence\nNoReplicaMoreThanOneViewAheadOfMajority'
        : "${END_ACTION:=ReceiveSV}"
        EXTRA_CONSTANTS=
        ;;
    state-transfer)
        MODULE=VR_STATE_TRANSFER
        SPEC_DIR="$ANALYSIS/03-state-transfer"
        INVARIANTS=$'AcknowledgedWritesExistOnMajority\nNoLogDivergence\nCommitNumberNeverHigherThanOpNumber'
        : "${END_ACTION:=ReceiveNewState}"
        EXTRA_CONSTANTS=$'    StateTransfer = StateTransfer\n    GetStateMsg = GetStateMsg\n    NewStateMsg = NewStateMsg\n    AnyDest = AnyDest'
        ;;
    *) echo "unknown --spec: $SPEC (expected view-change or state-transfer)" >&2; exit 1 ;;
esac

# tla2tools must be new enough for TLCExt, which both specs EXTEND; the
# VS Code extension ships a current one alongside the community modules.
TLA_TOOLS="${TLA_TOOLS:-$(ls "$HOME"/.vscode/extensions/tlaplus.vscode-ide-*/tools/tla2tools.jar 2>/dev/null | tail -1)}"
COMMUNITY="${COMMUNITY:-$(ls "$HOME"/.vscode/extensions/tlaplus.vscode-ide-*/tools/CommunityModules-deps.jar 2>/dev/null | tail -1)}"
[ -n "$TLA_TOOLS" ] || { echo "tla2tools.jar not found; set TLA_TOOLS" >&2; exit 1; }
[ -f "$MOCKET/inputs/path_generator.py" ] || { echo "path_generator.py not found; set MOCKET" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cp "$SPEC_DIR/$MODULE.tla" "$work/"

# --- Assemble the state constraint --------------------------------------
# Appended to a scratch copy of the module, before its closing ====, so the
# spec repository is never touched. With no bounds given, the constraint is
# TRUE and the .cfg omits it entirely.
conjuncts=()
[ -n "$MAX_MESSAGES" ] && conjuncts+=("Cardinality(DOMAIN messages) <= $MAX_MESSAGES")
[ -n "$MAX_IN_FLIGHT" ] && conjuncts+=("Cardinality({ mm \\in DOMAIN messages : messages[mm] > 0 }) <= $MAX_IN_FLIGHT")
[ -n "$MAX_VIEW" ]     && conjuncts+=("\\A r \\in replicas : rep_view_number[r] <= $MAX_VIEW")
[ -n "$MAX_OPS" ]      && conjuncts+=("\\A r \\in replicas : rep_op_number[r] <= $MAX_OPS")

CONSTRAINT_LINE=
if [ ${#conjuncts[@]} -gt 0 ]; then
    {
        echo ""
        echo "\\* Appended by vsr-replay/scripts/generate.sh. Bounds the model for"
        echo "\\* test-case generation; see the header of that script for why the"
        echo "\\* bound is semantic rather than a cap on the dump size."
        echo "GenerationBound =="
        for c in "${conjuncts[@]}"; do echo "    /\\ $c"; done
        echo ""
        echo "============================================================================="
    } > "$work/bound.txt"
    # Replace the module's trailing ==== with the appended operator.
    python3 - "$work/$MODULE.tla" "$work/bound.txt" <<'PY'
import sys, pathlib, re
mod, bound = (pathlib.Path(p) for p in sys.argv[1:3])
text = mod.read_text()
text = re.sub(r'\n=+\s*$', '\n', text)
mod.write_text(text + bound.read_text())
PY
    CONSTRAINT_LINE="CONSTRAINT GenerationBound"
fi

cat > "$work/$MODULE.cfg" <<CFG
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
$EXTRA_CONSTANTS
SPECIFICATION Spec
VIEW view
$CONSTRAINT_LINE
INVARIANT
$INVARIANTS
CFG

echo "=== model ==========================================================="
echo "spec          $MODULE ($SPEC)"
echo "constants     ReplicaCount=$REPLICAS Values=$VALUES StartViewOnTimerLimit=$SVC_LIMIT"
if [ ${#conjuncts[@]} -gt 0 ]; then
    for c in "${conjuncts[@]}"; do echo "constraint    $c"; done
else
    echo "constraint    (none -- the full reachable state space)"
fi
echo "end action    $END_ACTION${POR:+  (partial-order reduction on)}"
echo "====================================================================="

# --- 1. TLC --------------------------------------------------------------
# -deadlock: a bounded model reaches quiescent states with no successor,
#   which is expected here rather than an error.
# SPECIFICATION Spec (not LivenessSpec): liveness checking is slower and
#   irrelevant to generating a state graph.
started=$SECONDS
(
    cd "$work"
    # -fp 0 pins the fingerprint function. Without it TLC picks one at
    # random per run, so state ids -- and therefore the order
    # path_generator.py walks the graph in, and the suite it emits -- differ
    # between two runs of the same model. A generated suite has to be
    # reproducible to be worth comparing against.
    # -workers 1 for the same reason: with several workers the order states
    # are written to the dump depends on thread scheduling.
    java -Xmx"$JVM_HEAP" -XX:+UseParallelGC -cp "$TLA_TOOLS:$COMMUNITY" tlc2.TLC \
        -workers "$WORKERS" -fp 0 -deadlock \
        -dump dot,colorize,actionlabels state.dot "$MODULE" > tlc.log 2>&1
) &
tlc_pid=$!

max_bytes=$(( MAX_DOT_GB * 1024 * 1024 * 1024 ))
while kill -0 "$tlc_pid" 2>/dev/null; do
    sleep 5
    size=$(stat -c%s "$work/state.dot" 2>/dev/null || echo 0)
    if [ "$size" -gt "$max_bytes" ]; then
        kill -9 "$tlc_pid" 2>/dev/null || true
        wait "$tlc_pid" 2>/dev/null || true
        echo >&2
        echo "ABORTED: state.dot passed ${MAX_DOT_GB} GB." >&2
        echo "The model is too large for this pipeline. Tighten the bound --" >&2
        echo "--max-messages is the lever that matters, since the message bag" >&2
        echo "is what grows combinatorially -- or raise --max-dot-gb if you" >&2
        echo "have the memory for path_generator.py to load the result." >&2
        exit 2
    fi
done
wait "$tlc_pid" || { echo "TLC failed:" >&2; tail -25 "$work/tlc.log" >&2; exit 1; }
tlc_secs=$(( SECONDS - started ))

grep -E 'distinct states found|depth of the complete' "$work/tlc.log" || true
dot_bytes=$(stat -c%s "$work/state.dot")
edges=$(grep -c ' -> ' "$work/state.dot" || true)
echo "dot           $(numfmt --to=iec "$dot_bytes")  ($edges edge lines, ${tlc_secs}s)"

# --- 2. Mocket's path generator -----------------------------------------
mkdir -p "$(dirname "$OUT")"
started=$SECONDS
python3 "$MOCKET/inputs/path_generator.py" "$END_ACTION" "$work/state.dot" "$OUT" ${POR:+POR} \
    | grep -E 'contains|root' || true
gen_secs=$(( SECONDS - started ))

paths=$(wc -l < "$OUT.edge")
states=$(wc -l < "$OUT.node")
steps=$(awk '{ s += (NF - 1) / 2 } END { print s }' "$OUT.edge")
complete=$(awk -v e="$END_ACTION" '$(NF-1) == e' "$OUT.edge" | wc -l)

echo "=== generated ======================================================="
printf 'states   %s\npaths    %s\nsteps    %s\ncomplete %s (%.0f%%, end action %s)\ntime     %ss TLC + %ss generation\n' \
    "$states" "$paths" "$steps" "$complete" \
    "$(awk -v c="$complete" -v p="$paths" 'BEGIN { print (p ? 100 * c / p : 0) }')" \
    "$END_ACTION" "$tlc_secs" "$gen_secs"
echo "actions:"
tr ' ' '\n' < "$OUT.edge" | grep -E '^[A-Za-z]' | sort | uniq -c | sort -rn | sed 's/^/  /'
echo "====================================================================="
echo "wrote $OUT.node and $OUT.edge"

if [ -n "$KEEP_DOT" ]; then
    cp "$work/state.dot" "$OUT.dot"
    echo "wrote $OUT.dot"
fi

case "$SPEC" in
    view-change)    example=replay ;;
    state-transfer) example=replay-st ;;
esac
echo "replay:  cargo run --release -p vsr-replay --example $example -- \\"
echo "             $OUT.node $OUT.edge $REPLICAS $END_ACTION"
