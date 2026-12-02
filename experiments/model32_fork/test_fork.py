import json
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest import mock
import contextlib
import subprocess

from common import freeze, labels, next_cursors, read, reserve, save
import train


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

    def test_benchmark_pool_fits_fragmented_seed_space(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / 'runtime'
            save(root / 'config.json', dict(python='python', seedTools='tools', repo='repo', historicalSeeds='history'))
            def allocate(argv, **kwargs):
                self.assertEqual(int(argv[-1]), 80000)
                return json.dumps({'benchmark': [100000, 179999]})
            with mock.patch('common.subprocess.check_output', side_effect=allocate):
                self.assertEqual(reserve(root, 'benchmark', 25, 5000), 140000)

    def test_checkpoint_preparation_recovers_after_manifest_before_job(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            save(root / 'config.json', dict(python='python', archive=str(root / 'archive'), pairs=1, intervalSeconds=21600))
            snapshot = root / 'initial'
            snapshot.mkdir()
            (snapshot / 'weights').write_text('weights')
            state = dict(arms={arm: dict(checkpoint=str(snapshot)) for arm in ('ace', 'explore')},
                         checkpointSequence=24, nextCheckpointAt=0)
            actual_save = train.save
            def crash(path, value):
                actual_save(path, value)
                if Path(path).name == 'manifest.json':
                    raise RuntimeError('power loss after manifest')
            with mock.patch.object(train, 'reserve', return_value=1234), mock.patch.object(train, 'save', side_effect=crash):
                with self.assertRaisesRegex(RuntimeError, 'power loss'):
                    train.checkpoint(root, state)
            folder = root / 'checkpoints/checkpoint-000025'
            def finish(argv):
                self.assertTrue((folder / 'job.json').exists())
                actual_save(folder / 'archive.json', dict(status='complete'))
            with mock.patch.object(train, 'publish_live'), mock.patch.object(train, 'gpu_slot', return_value=contextlib.nullcontext()), mock.patch.object(train, 'command', side_effect=finish):
                train.checkpoint(root, state)
            self.assertEqual(read(folder / 'manifest.json')['seed'], 1234)
            self.assertEqual(state['checkpointSequence'], 25)

    def test_stop_during_active_worker_preserves_transaction(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            save(root / 'config.json', {})
            save(root / 'state.json', dict(active=str(root / 'pending')))
            def stop_worker(*args):
                (root / 'STOP').touch()
                raise subprocess.CalledProcessError(1, ['worker'])
            with mock.patch.object(train, 'guard'), mock.patch.object(train, 'complete', side_effect=stop_worker):
                train.run(root)
            self.assertEqual(read(root / 'stopped.json')['status'], 'complete')
            self.assertEqual(read(root / 'state.json')['active'], str(root / 'pending'))

    def test_new_ace_labels_do_not_replace_unpublished_exploration_manifest(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            state = dict(active=None, arms={arm: dict(transactions=0) for arm in ('ace', 'explore')})
            pending = root / 'transactions/explore/00000001'
            save(pending / 'manifest.json', dict(kind='explore', before=state['arms']['explore']))
            def recover(r, current, folder):
                self.assertEqual(folder, pending)
                self.assertEqual(read(folder / 'manifest.json')['kind'], 'explore')
                (root / 'STOP').touch()
            with mock.patch.object(train, 'guard'), mock.patch.object(train, 'complete', side_effect=recover), mock.patch.object(train, 'labels') as select:
                train.loop(root, {}, state)
            select.assert_not_called()


if __name__ == '__main__':
    unittest.main()
