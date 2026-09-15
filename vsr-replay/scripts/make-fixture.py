#!/usr/bin/env python3
"""Cut a small, committable fixture out of a generated .node/.edge pair.

A full suite is tens of megabytes; `cargo test` wants something that lives
in the repository. This picks a subset of paths that still covers every
action the suite covers, keeps a few complete scenarios (paths that reach
the END_ACTION rather than stopping where edge coverage ran out), and
writes out only the states those paths reference.

Selection is deterministic given the same input, so the fixture can be
regenerated and diffed.

    make-fixture.py IN_PREFIX OUT_PREFIX END_ACTION [MAX_PATHS] [MIN_COMPLETE]
"""
import collections
import pathlib
import sys


def main():
    if len(sys.argv) < 4:
        sys.exit(__doc__)
    src, dst, end = sys.argv[1], sys.argv[2], sys.argv[3]
    max_paths = int(sys.argv[4]) if len(sys.argv) > 4 else 60
    min_complete = int(sys.argv[5]) if len(sys.argv) > 5 else 12

    paths = [line.split() for line in
             pathlib.Path(src + '.edge').read_text().splitlines() if line.strip()]
    nodes = dict(line.split(' ', 1) for line in
                 pathlib.Path(src + '.node').read_text().splitlines() if line.strip())

    all_actions = {a for p in paths for a in p[1::2]}

    # Deterministic order: rarest-action-first, then by original index, so a
    # rule that only fires in a handful of paths still makes the cut.
    freq = collections.Counter(a for p in paths for a in p[1::2])

    def rarity(entry):
        i, p = entry
        acts = set(p[1::2])
        return (min(freq[a] for a in acts), i)

    ordered = sorted(enumerate(paths), key=rarity)

    chosen, seen, complete = [], set(), 0
    for _, p in ordered:
        if len(chosen) >= max_paths:
            break
        acts = set(p[1::2])
        is_complete = p[-2] == end
        if (acts - seen) or (is_complete and complete < min_complete):
            chosen.append(p)
            seen |= acts
            complete += is_complete
    # Top up with the shortest remaining paths, for a few cheap prefixes.
    for _, p in sorted(enumerate(paths), key=lambda e: (len(e[1]), e[0])):
        if len(chosen) >= max_paths:
            break
        if p not in chosen:
            chosen.append(p)
            seen |= set(p[1::2])

    ids = sorted({s for p in chosen for s in p[0::2]})
    out = pathlib.Path(dst)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.with_suffix('.edge').write_text(''.join(' '.join(p) + ' \n' for p in chosen))
    out.with_suffix('.node').write_text(''.join(f'{i} {nodes[i]}\n' for i in ids))

    cov = collections.Counter(a for p in chosen for a in p[1::2])
    steps = sum(len(p) // 2 for p in chosen)
    missing = all_actions - set(cov)
    print(f'paths    {len(chosen)}')
    print(f'states   {len(ids)}')
    print(f'steps    {steps}')
    print(f'complete {sum(1 for p in chosen if p[-2] == end)} (end action {end})')
    print(f'actions  {dict(sorted(cov.items()))}')
    print(f'missing  {sorted(missing) if missing else "none (every action in the source suite)"}')


main()
