"""Real native replay ingestion on disposable tiny weights; no live model edits."""
from pathlib import Path
import os
import sys
import time

from common import files, labels, next_cursors, read, save, sha
from replay import mix
from worker import dependencies, run


def pilot(root):
    import numpy as np
    cfg = read(root / 'config.json')
    _, Backend, Player = dependencies(root)
    origin = Path(cfg['originRuntime'])
    before = read(origin / 'initial-model32/checkpoint.json')['teacherCursor']
    initial_files = files(origin / 'initial-model32')
    fresh = labels(cfg['database'], before, 4, cfg['teacherIdentity'])
    assert len(fresh) == 16
    began = time.monotonic()
    rows, metadata = mix(cfg['database'], fresh, before, cfg['teacherIdentity'], 723, cfg['replay'])
    selection_seconds = time.monotonic() - began
    assert metadata['replayedLabels'] == 4
    folder = root / 'transaction'
    folder.mkdir(exist_ok=True)
    backend = Backend(root)
    if not (folder / 'input').exists():
        with np.load(origin / 'initial-model32/wp.npz', allow_pickle=False) as wp:
            p = Player(backend, 32, wp['prior'], widths=(8, 8), seed=20261202, gpu=True)
        try:
            p.teacher_cursor = before
            p.save(folder / 'input')
        finally:
            p.close()
    if not (folder / 'manifest.json').exists():
        save(folder / 'labels.json', dict(rows=rows))
        save(folder / 'manifest.json', dict(kind='ace', arm='pilot', before=dict(cursors=before),
            replay=metadata, inputFiles=files(folder / 'input'),
            selectionFiles={'labels.json': sha(folder / 'labels.json')}))
    run(root, folder)
    first = read(folder / 'receipt.json')
    assert first['freshLabels'] == 16 and first['replayedLabels'] == 4
    assert first['cursors'] == next_cursors(before, fresh)
    assert first['acceptedUpdates'] > 0 and first['wpFrozen']
    neural = {k: v for k, v in first['resultFiles'].items() if k.startswith('stage-')}
    (folder / 'receipt.json').unlink()
    changed = dict(cfg, replay=dict(freshPerOld=1, seed=99))
    save(root / 'config.json', changed)
    run(root, folder)
    resumed = read(folder / 'receipt.json')
    assert resumed['freshLabels'] == 16 and resumed['replayedLabels'] == 4
    assert resumed['cursors'] == first['cursors']
    assert {k: v for k, v in resumed['resultFiles'].items() if k.startswith('stage-')} == neural
    assert files(origin / 'initial-model32') == initial_files
    save(root / 'replay-pilot.json', dict(status='complete', freshLabels=16, replayedLabels=4,
        freshCursorsPreserved=True, pendingSelectionSurvivesPolicyChange=True,
        interruptedResumeNoDuplicateUpdates=True, nativeAcceptedUpdates=first['acceptedUpdates'],
        primarySnapshotUnchanged=True, wpFrozen=True, selectionSeconds=selection_seconds))


if __name__ == '__main__':
    root = Path(sys.argv[1])
    cfg = read(root / 'config.json')
    sys.path.insert(0, cfg['oldRuntime'])
    from hybrid import reserve_workers
    while True:
        with reserve_workers(cfg['cpuLedger'], root.name + '-pilot', 1, os.cpu_count() or 12) as count:
            if count:
                pilot(root)
                break
        time.sleep(3)
