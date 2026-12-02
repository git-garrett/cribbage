from collections import Counter
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest import mock

from common import files, next_cursors, read, save
from replay import mix
import train
import deploy_replay


class ReplayTests(unittest.TestCase):
    def fixture(self, root):
        path = root / 'labels.sqlite'
        fresh = []
        with sqlite3.connect(path) as db:
            db.execute('CREATE TABLE labels(role INTEGER,split INTEGER,payload TEXT)')
            for i in range(80):
                for role in range(4):
                    row = dict(role=role, split=int(i % 13 == 0), actor='Other' if i % 19 == 0 else 'Ace 28.3.fast',
                        teacherIdentity='other' if i % 17 == 0 else 'teacher', action=1,
                        legal=[1] if i % 11 == 0 else [1, 2])
                    db.execute('INSERT INTO labels VALUES(?,?,?)', (role, row['split'], json.dumps(row)))
            for role in range(4):
                for i in range(8):
                    row = dict(role=role, split=0, actor='Ace 28.3.fast', teacherIdentity='teacher', action=1, legal=[1, 2], rowId=1000 + role * 8 + i)
                    fresh.append(row)
                    db.execute('INSERT INTO labels(rowid,role,split,payload) VALUES(?,?,?,?)', (row['rowId'], role, 0, json.dumps(row)))
        return path, fresh, [320] * 4

    def test_ratio_eligibility_role_mix_and_deterministic_sampling(self):
        with tempfile.TemporaryDirectory() as tmp:
            db, fresh, cursors = self.fixture(Path(tmp))
            policy = dict(freshPerOld=4, seed=20261202)
            rows, metadata = mix(db, fresh, cursors, 'teacher', 723, policy)
            self.assertEqual((rows, metadata), mix(db, fresh, cursors, 'teacher', 723, policy))
            old = [r for r in rows if r['replayed']]
            self.assertEqual(len(rows), 40)
            self.assertEqual(Counter(r['role'] for r in old), Counter({r: 2 for r in range(4)}))
            self.assertEqual(len({r['rowId'] for r in old}), 8)
            self.assertTrue(all(r['split'] == 0 and r['teacherIdentity'] == 'teacher' and r['actor'] == 'Ace 28.3.fast' and len(r['legal']) > 1 and r['rowId'] <= cursors[r['role']] for r in old))
            self.assertEqual([r['rowId'] for r in rows if not r['replayed']], [r['rowId'] for r in fresh])
            self.assertEqual([i for i, r in enumerate(rows) if r['replayed']], list(range(4, 40, 5)))
            other, _ = mix(db, fresh, cursors, 'teacher', 724, policy)
            self.assertNotEqual([r['rowId'] for r in old], [r['rowId'] for r in other if r['replayed']])

    def test_short_history_keeps_all_fresh_and_never_moves_cursor_backwards(self):
        with tempfile.TemporaryDirectory() as tmp:
            db, fresh, _ = self.fixture(Path(tmp))
            rows, metadata = mix(db, fresh, [1, 0, 0, 0], 'teacher', 723, dict(freshPerOld=4, seed=1))
            self.assertEqual(metadata['replayedLabels'], 0)  # row 1 is held out
            self.assertEqual(len(rows), len(fresh))
            self.assertEqual(next_cursors([1, 0, 0, 0], [r for r in rows if not r['replayed']]), next_cursors([1, 0, 0, 0], fresh))

    def test_pending_selection_survives_new_ratio_and_new_labels(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            db, fresh, cursors = self.fixture(root)
            source = root / 'input'
            source.mkdir()
            (source / 'weights').write_text('untouched')
            save(root / 'config.json', dict(database=str(db), teacherIdentity='teacher', replay=dict(freshPerOld=4, seed=1)))
            before = dict(transactions=0, aceRound=722, checkpoint=str(source), cursors=cursors)
            state = dict(arms=dict(ace=before), active=None)
            folder = train.prepare(root, state, 'ace', 'ace', fresh)
            selection = files(folder)
            save(root / 'config.json', dict(database=str(db), teacherIdentity='teacher', replay=dict(freshPerOld=1, seed=2)))
            train.prepare(root, state, 'ace', 'ace', fresh[:4])
            self.assertEqual(files(folder), selection)
            self.assertEqual(read(folder / 'manifest.json')['replay']['freshPerOld'], 4)

    def test_rollback_write_failure_still_attempts_restart_and_reports_both_errors(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with mock.patch.object(deploy_replay.shutil, 'copy2', side_effect=OSError('restore failed')), mock.patch.object(deploy_replay, 'restart', side_effect=RuntimeError('restart failed')) as restart:
                with self.assertRaises(ExceptionGroup) as caught:
                    deploy_replay.restore_and_restart(root, root / 'backup', ['train.py'], {'train.py': True}, False)
            restart.assert_called_once_with(root)
            self.assertEqual([str(e) for e in caught.exception.exceptions], ['restore failed', 'restore failed', 'restart failed'])


if __name__ == '__main__':
    unittest.main()
