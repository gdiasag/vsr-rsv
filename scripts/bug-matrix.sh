#!/usr/bin/env bash
#
# Runs every testing approach against every injected bug, and prints the
# table in COMPARISON.md.
#
# Three arms, over the same implementation:
#
#   replay        replays the model checker's schedules from a generated
#                 .node/.edge suite, comparing the whole TLA+ state
#   adversarial   drives its own schedules from a seed, checking the
#                 invariants and liveness properties the spec declares
#   regression    the hand-picked scenarios in each port's tests/
#
# Bugs live in bugs/*.patch, one hunk each, so what was injected is exact
# and reviewable rather than described in prose.
#
# The working tree is restored on every exit path, including Ctrl-C.
set -uo pipefail

cd "$(dirname "$0")/.."
ROOT="$PWD"

if ! git diff --quiet || ! git diff --cached --quiet; then
    echo "refusing to run with a dirty tree: patches are applied and reverted in place" >&2
    exit 2
fi

restore() {
    git checkout -- vsr-view-change/src vsr-state-transfer/src 2>/dev/null || true
}
trap restore EXIT INT TERM

SEEDS="${SEEDS:-20000}"
REPLAY_VC="${REPLAY_VC:-}"          # optional: prefix of a generated view-change suite
REPLAY_ST="${REPLAY_ST:-}"          # optional: prefix of a generated state-transfer suite

cargo build --release -q -p vsr-schedule -p vsr-replay --examples || exit 1

# Runs one arm, printing "caught (detail)" or "missed".
run_replay() {   # $1 = view-change|state-transfer
    local prefix example end fixture_test
    case "$1" in
        view-change)
            prefix="$REPLAY_VC"; example=replay; end=ReceiveSV
            fixture_test=replay_test ;;
        state-transfer)
            prefix="$REPLAY_ST"; example=replay-st; end=ReceiveNewState
            fixture_test=state_transfer_replay_test ;;
    esac
    if [ -z "$prefix" ]; then
        # No full suite given. The committed fixtures are a real, if
        # smaller, generated suite, so the matrix stays runnable anywhere;
        # set REPLAY_VC / REPLAY_ST to a generated prefix for the full one.
        if cargo test --release -q -p vsr-replay --test "$fixture_test" >/dev/null 2>&1
        then echo "missed"; else echo "caught (fixture)"; fi
        return
    fi
    local out
    out=$(cargo run --release -q -p vsr-replay --example "$example" -- \
            "$prefix.node" "$prefix.edge" 3 "$end" 2>&1)
    if grep -q "no divergences" <<<"$out"; then
        echo "missed"
    else
        echo "caught ($(grep -oE '^failed [0-9]+' <<<"$out" | head -1))"
    fi
}

run_adversarial() {  # $1 = view-change|state-transfer
    local out
    out=$(cargo run --release -q -p vsr-schedule --example soak -- "$1" 0 "$SEEDS" 2>&1)
    if grep -qE '^0/' <<<"$out"; then
        echo "missed"
    else
        local n first steps
        n=$(grep -oE '^[0-9]+/' <<<"$out" | tr -d /)
        first=$(grep -oE 'seed [0-9]+' <<<"$out" | head -1 | awk '{print $2}')
        steps=$(grep -oE 'minimal schedule \([0-9]+ steps' <<<"$out" | grep -oE '[0-9]+' | head -1)
        echo "caught ($n/$SEEDS seeds; first at $first, $steps steps)"
    fi
}

run_regression() {  # $1 = crate name
    if cargo test --release -q -p "$1" >/dev/null 2>&1; then echo "missed"; else echo "caught"; fi
}

printf '%-22s %-13s %-34s %-30s %s\n' BUG SPEC REPLAY ADVERSARIAL REGRESSION
printf '%s\n' "----------------------------------------------------------------------------------------------------------------------"

for patch in bugs/*.patch; do
    name=$(basename "$patch" .patch)
    case "$name" in
        vc-*) spec=view-change;    crate=vsr-view-change ;;
        st-*) spec=state-transfer; crate=vsr-state-transfer ;;
    esac

    git apply "$patch" || { echo "could not apply $patch" >&2; exit 1; }
    r=$(run_replay "$spec")
    a=$(run_adversarial "$spec")
    g=$(run_regression "$crate")
    restore

    printf '%-22s %-13s %-34s %-30s %s\n' "$name" "$spec" "$r" "$a" "$g"
done

echo
echo "control (no bug injected): every arm should say 'missed'"
r=$(run_replay view-change); a=$(run_adversarial view-change); g=$(run_regression vsr-view-change)
printf '%-22s %-13s %-34s %-30s %s\n' "(none)" view-change "$r" "$a" "$g"
