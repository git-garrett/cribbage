"""Real native parity, exploratory learning, resume and frozen-input checks."""
import ctypes as ct
from pathlib import Path
import sys

from common import files, read, reserve, save, verify
from worker import ace_batch, dependencies, run


def pilot(root):
    import numpy as np
    c, Backend, Player = dependencies(root)
    cfg = read(root / 'config.json')
    import sqlite3, json
    with sqlite3.connect(Path(cfg['database']).as_uri() + '?mode=ro', uri=True) as db:
        rows = []
        for role in range(4):
            for row_id, payload in db.execute('SELECT rowid,payload FROM labels WHERE role=? AND split=0 LIMIT 20', (role,)):
                row = dict(json.loads(payload), rowId=row_id)
                if len(set(row['legal'])) > 1:
                    rows.append(row)
                    break
    assert len(rows) == 4
    backend = Backend(root)
    # A tiny network exercises the exact native loss/Adam path without updating either live arm.
    with np.load(root / 'initial-model32/wp.npz') as data:
        prior = data['prior']
    p = Player(backend, 32, prior, widths=(8, 8), seed=32322026, gpu=True)
    a = root / 'pilot/input'
    a.parent.mkdir(exist_ok=True)
    p.save(a)
    p.close()
    lhs, rhs = Player.load(backend, a, True), Player.load(backend, a, True)
    try:
        backend.lib.m3233_ace.argtypes = [ct.c_void_p, ct.POINTER(ct.c_uint8), ct.POINTER(ct.c_float),
                                        ct.c_int, ct.c_float, ct.POINTER(ct.c_float), ct.c_int]
        from native import ptr, U, F
        expected = 0
        for row in rows:
            raw = np.ascontiguousarray(row['raw'], np.uint8)
            features = np.ascontiguousarray(row['features'], np.float32)
            out = np.zeros(3, np.float32)
            backend.check(backend.lib.m3233_ace(lhs.networks[int(row['role'] >= 2)].handle,
                ptr(raw, U), ptr(features, F), row['action'], 1e-4, ptr(out, F), 1))
            expected += int(out[2] > 0)
        assert ace_batch(root, backend, rhs, rows) == expected
        for x, y in zip(lhs.networks, rhs.networks):
            assert x.step == y.step
            for param in range(7):
                for kind in range(3):
                    assert np.array_equal(x.state(param, kind), y.state(param, kind)), 'Native Ace batching changed math'
    finally:
        lhs.close()
        rhs.close()
    folder = root / 'pilot/explore'
    folder.mkdir(exist_ok=True)
    import shutil
    shutil.copytree(a, folder / 'input')
    manifest = dict(kind='explore', arm='pilot', seed=reserve(root, 'pilot', 1, 4), games=4,
        epsilon=cfg['epsilon'], inputFiles=files(folder / 'input'), before=dict(cursors=[0] * 4))
    save(folder / 'manifest.json', manifest)
    before = files(root / 'initial-model32')
    run(root, folder)
    first = read(folder / 'receipt.json')
    assert first['wpFrozen'] and first['cursors'] == [0] * 4
    run(root, folder)
    assert read(folder / 'receipt.json') == first, 'Completed transaction learned twice'
    neural_files = {k: v for k, v in first['resultFiles'].items() if k.startswith('stage-')}
    (folder / 'receipt.json').unlink()
    run(root, folder)
    assert {k: v for k, v in read(folder / 'receipt.json')['resultFiles'].items()
            if k.startswith('stage-')} == neural_files, 'Interrupted final publication repeated updates'
    verify(root / 'initial-model32', before)
    result = read(folder / 'result/checkpoint.json')
    assert sum(n['step'] for n in result['networks']) > 0, 'Exploration produced no updates'
    assert files(a) != files(folder / 'result'), 'Exploration did not change weights'
    save(root / 'pilot.json', dict(status='complete', nativeAceMathAndOptimizerExact=True,
        exploratoryGames=4, epsilon=cfg['epsilon'], wpFrozen=True,
        completedResumeNoDuplicate=True, interruptedPublicationNoDuplicate=True,
        primarySnapshotUnchanged=True, inputBefore=before))


if __name__ == '__main__':
    pilot(Path(sys.argv[1]))
