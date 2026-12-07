"""Rebuild 28.4's score-order counts from the frozen 28.4-left benchmark database."""
import argparse
import collections
import hashlib
import itertools
import sqlite3
import struct
from pathlib import Path

EXPECTED_SHA256 = "609ddc2f1c2e20d96a1a53c495b28d85bc5136863b8194e1643d1c638bdd4cd1"
RECORD = struct.Struct("<4BII")


def build(database):
    counts = collections.defaultdict(lambda: [0, 0])
    connection = sqlite3.connect(database.resolve().as_uri() + "?mode=ro", uri=True)
    try:
        plays = connection.execute("""
            SELECT h.game_id, h.hand_number, h.dealer, h.start_left_score, h.start_right_score,
                   h.cut_card, h.left_pegging_points, h.right_pegging_points,
                   p.action, p.left_score, p.right_score
            FROM compact_hands h JOIN compact_peg_plays p USING(game_id, hand_number)
            WHERE max(h.start_left_score, h.start_right_score) <= 90
            ORDER BY h.game_id, h.hand_number, p.sequence
        """)
        for _, group in itertools.groupby(plays, key=lambda row: row[:2]):
            events = list(group)
            if sum(row[8] == 0 for row in events) != 8:
                continue
            _, _, dealer, left, right, cut, left_points, right_points = events[0][:8]
            start = [left, right]
            start[dealer] += 2 * (cut // 4 == 10)
            previous = start
            reached = [{}, {}]
            for sequence, event in enumerate(events):
                scores = event[-2:]
                if any(a < b for a, b in zip(scores, previous)) or all(a > b for a, b in zip(scores, previous)):
                    raise ValueError("ambiguous order of pegging awards")
                for side in (0, 1):
                    low = previous[side] - start[side]
                    high = min(10, scores[side] - start[side])
                    for gap in range(low + 1, high + 1):
                        reached[side][gap] = sequence
                previous = scores
            if (previous[0] - left, previous[1] - right) != (left_points, right_points):
                raise ValueError("recorded totals disagree with scoring events")
            pone = 1 - dealer
            totals = previous[dealer] - start[dealer], previous[pone] - start[pone]
            for d, first_d in reached[dealer].items():
                for p, first_p in reached[pone].items():
                    cell = counts[(*totals, d, p)]
                    cell[0] += 1
                    cell[1] += first_d < first_p
    finally:
        connection.close()
    return b"".join(RECORD.pack(*key, *value) for key, value in sorted(counts.items()))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    data = build(args.database)
    if hashlib.sha256(data).hexdigest() != EXPECTED_SHA256:
        raise SystemExit("input does not reproduce the pinned 28.4 evidence")
    args.output.write_bytes(data)
    print(f"{len(data) // RECORD.size:,} rows, {len(data):,} bytes, SHA-256 {EXPECTED_SHA256}")
