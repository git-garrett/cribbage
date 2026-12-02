"""Bounded replay selection by row ID; no scans of historical label payloads."""
from collections import Counter
import json
from pathlib import Path
import random
import sqlite3


def mix(database, fresh, cursors, identity, round_number, policy):
    ratio = policy['freshPerOld']
    assert type(ratio) is int and ratio >= 1
    fresh = [dict(row, replayed=False) for row in fresh]
    counts = Counter(row['role'] for row in fresh)
    targets = [counts[role] // ratio for role in range(4)]
    old = []
    seed = policy['seed'] + round_number * 13
    with sqlite3.connect(Path(database).as_uri() + '?mode=ro', uri=True, timeout=30) as db:
        for role, target in enumerate(targets):
            ceiling = cursors[role]
            if not target or ceiling < 1:
                continue
            rng = random.Random(seed + role)
            # Uniform ID proposals plus rejection give uniform eligible-row
            # sampling. A finite budget bounds work for sparse/short histories.
            proposals = rng.sample(range(1, ceiling + 1), min(ceiling, max(128, target * 64)))
            selected = 0
            for offset in range(0, len(proposals), 800):
                ids = proposals[offset:offset + 800]
                placeholders = ','.join('?' for _ in ids)
                found = dict(db.execute(
                    f'SELECT rowid,payload FROM labels WHERE role=? AND split=0 AND rowid IN ({placeholders})',
                    [role, *ids]))
                # Preserve random proposal order, rather than SQLite row order.
                for row_id in ids:
                    if row_id not in found:
                        continue
                    row = json.loads(found[row_id])
                    if row.get('teacherIdentity') != identity or row.get('actor') != 'Ace 28.3.fast':
                        continue
                    assert row['role'] == role and row['split'] == 0
                    assert row['action'] in row['legal']
                    if len(set(row['legal'])) < 2:
                        continue
                    old.append(dict(row, rowId=row_id, replayed=True))
                    selected += 1
                    if selected == target:
                        break
                if selected == target:
                    break
    random.Random(seed).shuffle(old)
    assert not {r['rowId'] for r in fresh} & {r['rowId'] for r in old}
    assert len({r['rowId'] for r in old}) == len(old)
    mixed = []
    at = 0
    for i, row in enumerate(fresh):
        mixed.append(row)
        if (i + 1) % ratio == 0 and at < len(old):
            mixed.append(old[at])
            at += 1
    assert at == len(old)
    return mixed, dict(version=1, freshPerOld=ratio, seed=seed,
        freshLabels=len(fresh), replayedLabels=len(old), requestedByRole=targets,
        selectedByRole=[sum(row['role'] == role for row in old) for role in range(4)],
        previouslyConsumedCursors=cursors, sampling='uniform eligible historical rows without replacement per batch')
