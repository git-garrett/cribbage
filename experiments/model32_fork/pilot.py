"""Real native parity, exploratory learning, resume and frozen-input checks."""
import ctypes as ct
from pathlib import Path
import sys

from common import files, freeze, read, reserve, save, verify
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
    if not a.exists():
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
                    # Independent calls to the former GPU path also vary at ~1e-11.
                    np.testing.assert_allclose(x.state(param, kind), y.state(param, kind), rtol=1e-6, atol=1e-9)
    finally:
        lhs.close()
        rhs.close()
    folder = root / 'pilot/explore'
    folder.mkdir(exist_ok=True)
    import shutil
    if not (folder / 'input').exists():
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
    # Exercise the actual two-arm baseline reporter and archive at a small fixed size.
    evaluation = root / 'pilot/checkpoint'
    evaluation.mkdir(exist_ok=True)
    inputs = {}
    for arm in ('ace', 'explore'):
        inputs.update({f'{arm}/{name}': digest for name, digest in
                       freeze(root / 'initial-model32', evaluation / arm).items()})
    manifest = dict(sequence=0, files=inputs, pairs=2, seed=reserve(root, 'pilot-evaluation', 1, 2),
        arms=read(root / 'state.json')['arms'], archive=str(Path(cfg['archive']) / 'pilot/checkpoint'))
    save(evaluation / 'manifest.json', manifest)
    from evaluate import run as evaluate
    for stage in ('verify-inputs', 'compare-ace', 'compare-explore', 'verify-results', 'report', 'archive'):
        if not read(evaluation / f'{stage}.json'):
            evaluate(root, evaluation, stage)
    assert read(evaluation / 'compare-ace.json')['winRate'] == read(evaluation / 'compare-explore.json')['winRate']
    # Prove that the first real checkpoint reservation fits the current seed ledger.
    first_benchmark_seed = reserve(root, 'benchmark', read(root / 'state.json')['checkpointSequence'] + 1, cfg['pairs'])
    save(root / 'pilot.json', dict(status='complete', nativeAceMathAndOptimizerEquivalent=True,
        exploratoryGames=4, epsilon=cfg['epsilon'], wpFrozen=True,
        completedResumeNoDuplicate=True, interruptedPublicationNoDuplicate=True,
        primarySnapshotUnchanged=True, baselinePilotGamesPerArm=4, firstBenchmarkSeed=first_benchmark_seed,
        inputBefore=before))


if __name__ == '__main__':
    pilot(Path(sys.argv[1]))
