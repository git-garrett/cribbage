import json
from pathlib import Path
import sqlite3
import tempfile
import unittest

from common import freeze, labels, next_cursors


class SelectionTests(unittest.TestCase):
    def test_independent_cursors_exclude_heldout_and_do_not_skip_unused_roles(self):
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / 'labels.sqlite'
            with sqlite3.connect(db) as conn:
                conn.execute('CREATE TABLE labels(role INTEGER,split INTEGER,payload TEXT)')
                for role, split in [(0, 0), (1, 1), (0, 0), (2, 0), (1, 0), (3, 0)]:
                    row = dict(role=role, split=split, teacherIdentity='teacher', actor='Ace 28.3.fast', action=1, legal=[1, 2])
                    conn.execute('INSERT INTO labels VALUES(?,?,?)', (role, split, json.dumps(row)))
            first = labels(db, [0] * 4, 1, 'teacher')
            self.assertEqual({r['rowId'] for r in first}, {1, 4, 5, 6})
            cursor = next_cursors([0] * 4, first)
            self.assertEqual(cursor, [1, 5, 4, 6])
            self.assertEqual([r['rowId'] for r in labels(db, cursor, 1, 'teacher')], [3])
            self.assertEqual(labels(db, [0] * 4, 1, 'teacher'), first)

    def test_snapshot_survives_atomic_replacement_of_live_weights(self):
        with tempfile.TemporaryDirectory() as tmp:
            source, frozen = Path(tmp) / 'source', Path(tmp) / 'snapshot'
            source.mkdir()
            (source / 'weights').write_text('original')
            freeze(source, frozen)
            (source / 'next').write_text('updated')
            (source / 'next').replace(source / 'weights')
            self.assertEqual((frozen / 'weights').read_text(), 'original')


if __name__ == '__main__':
    unittest.main()
