"""Single GPU writer: fresh Ace ingestion, bounded exploration, periodic checks."""
import fcntl
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import time

from common import ARMS, files, freeze, gpu_slot, guard, labels, read, reserve, save, sha, verify

child = None
interrupted = False


def stop(signum, _frame):
    global interrupted
    interrupted = True
    if child is not None and child.poll() is None:
        child.send_signal(signum)


def command(argv):
    global child
    child = subprocess.Popen(argv)
    code = child.wait()
    child = None
    if code:
        raise subprocess.CalledProcessError(code, argv)


def publish_live(root, value):
    value = dict(value, at=time.time(), retiredModel31=True)
    save(root / 'live.json', value)
    save(Path(read(root / 'config.json')['oldRuntime']) / 'gpu-live.json', value)


def prepare(root, state, arm, kind, rows=None):
    before = state['arms'][arm]
    sequence = before['transactions'] + 1
    folder = root / 'transactions' / arm / f'{sequence:08d}'
    folder.mkdir(parents=True, exist_ok=True)
    manifest = read(folder / 'manifest.json')
    if manifest is None:
        manifest = dict(arm=arm, kind=kind, sequence=sequence, before=before,
                        inputFiles=freeze(before['checkpoint'], folder / 'input'))
        if kind == 'ace':
            cfg = read(root / 'config.json')
            if cfg.get('replay'):
                from replay import mix
                rows, manifest['replay'] = mix(cfg['database'], rows, before['cursors'],
                    cfg['teacherIdentity'], before['aceRound'] + 1, cfg['replay'])
            save(folder / 'labels.json', dict(rows=rows))
            manifest['selectionFiles'] = {'labels.json': sha(folder / 'labels.json')}
        else:
            cfg = read(root / 'config.json')
            manifest.update(games=cfg['explorationGames'], epsilon=cfg['epsilon'],
                            seed=reserve(root, 'exploration', before['explorationRounds'] + 1, cfg['explorationGames']))
        save(folder / 'manifest.json', manifest)
    assert manifest['before'] == before and manifest['kind'] == kind and manifest['arm'] == arm
    state['active'] = str(folder)
    save(root / 'state.json', state)
    return folder


def complete(root, state, folder):
    manifest = read(folder / 'manifest.json')
    arm, kind = manifest['arm'], manifest['kind']
    publish_live(root, dict(status='training', arm=arm, mode=kind,
        aceRound=manifest['before']['aceRound'], epsilon=manifest.get('epsilon', 0)))
    cfg = read(root / 'config.json')
    if not read(folder / 'receipt.json'):
        with gpu_slot(root):
            command([cfg['python'], str(root / 'worker.py'), str(root), str(folder)])
    result = read(folder / 'receipt.json')
    assert result['status'] == 'complete' and result['wpFrozen']
    verify(result['checkpoint'], result['resultFiles'])
    # Archive scientific rows/games before advancing the transaction pointer.
    archive = Path(cfg['archive']) / 'transactions' / arm / folder.name
    if not (archive / 'archive.json').exists():
        assert Path('/Volumes/TerraMasterWDBlue').is_mount(), 'Archive volume unavailable'
        archive.mkdir(parents=True, exist_ok=True)
        for item in folder.iterdir():
            if item.name in ('input', 'work', 'result'):
                continue
            target = archive / item.name
            if item.is_dir():
                shutil.copytree(item, target, dirs_exist_ok=True)
            else:
                shutil.copy2(item, target)
        retained = {k: v for k, v in files(folder).items() if k.split('/')[0] not in ('input', 'work', 'result')}
        verify(archive, retained)
        save(archive / 'archive.json', dict(status='complete', files=retained))
    old = state['arms'][arm]
    assert old == manifest['before']
    after = dict(old, checkpoint=result['checkpoint'], cursors=result['cursors'], transactions=old['transactions'] + 1,
                 gpuSeconds=old['gpuSeconds'] + result['seconds'])
    if kind == 'ace':
        after['aceRound'] += 1
        counts = manifest.get('replay', {})
        fresh = result.get('freshLabels', counts.get('freshLabels'))
        if fresh is None:
            fresh = len(read(folder / 'labels.json')['rows'])
        after['freshLabels'] = old.get('freshLabels', 0) + fresh
        after['replayedLabels'] = old.get('replayedLabels', 0) + result.get('replayedLabels', 0)
    else:
        assert result['cursors'] == old['cursors'], 'Exploration consumed Ace labels'
        after['explorationRounds'] += 1
        after['explorationGames'] += result['games']
    state['arms'][arm] = after
    state['active'] = None
    state['updatedAt'] = time.time()
    save(root / 'state.json', state)
    # Keep two recent transactions per arm; initial and retired anchors are separate.
    for prior in sorted((root / 'transactions' / arm).iterdir())[:-2]:
        if (Path(cfg['archive']) / 'transactions' / arm / prior.name / 'archive.json').exists():
            shutil.rmtree(prior)


def checkpoint(root, state):
    cfg = read(root / 'config.json')
    active = state.get('checkpointActive')
    if not active and time.time() < state['nextCheckpointAt']:
        return
    sequence = state['checkpointSequence'] + 1
    folder = Path(active) if active else root / 'checkpoints' / f'checkpoint-{sequence:06d}'
    folder.mkdir(parents=True, exist_ok=True)
    if not (folder / 'manifest.json').exists():
        inputs = {}
        for arm in ARMS:
            for name, digest in freeze(state['arms'][arm]['checkpoint'], folder / arm).items():
                inputs[f'{arm}/{name}'] = digest
        manifest = dict(sequence=sequence, arms=state['arms'], files=inputs, pairs=cfg['pairs'],
            seed=reserve(root, 'benchmark', sequence, cfg['pairs']), createdAt=time.time(),
            baseline='Unchanged original Model 31', epsilonDuringEvaluation=0,
            archive=str(Path(cfg['archive']) / 'checkpoints' / folder.name))
        save(folder / 'manifest.json', manifest)
    if not (folder / 'job.json').exists():
        stages = []
        for name in ('verify-inputs', 'compare-ace', 'compare-explore', 'verify-results', 'report', 'archive'):
            receipt = name + '.json'
            stages.append(dict(name=name, command=[cfg['python'], str(root / 'evaluate.py'), str(root), str(folder), name],
                completionChecks=[dict(type='json_field', path=str(folder / receipt), field='status', equals='complete')]))
        save(folder / 'job.json', dict(schemaVersion=1, jobId=f'model32-fork-checkpoint-{sequence:06d}',
            jobRoot=str(folder / 'supervisor'), stages=stages))
    state['checkpointActive'] = str(folder)
    save(root / 'state.json', state)
    publish_live(root, dict(status='evaluating frozen checkpoint', checkpoint=folder.name, arms=state['arms']))
    with gpu_slot(root):
        command([cfg['python'], str(root / 'cribbage_job_queue.py'), 'run', str(folder / 'job.json')])
    assert read(folder / 'archive.json')['status'] == 'complete'
    state.update(checkpointActive=None, checkpointSequence=sequence,
                 nextCheckpointAt=time.time() + cfg['intervalSeconds'], lastCheckpoint=str(folder))
    save(root / 'state.json', state)
    for prior in sorted((root / 'checkpoints').glob('checkpoint-*'))[:-2]:
        if read(prior / 'archive.json', {}).get('status') == 'complete':
            shutil.rmtree(prior)


def loop(root, cfg, state):
    while not interrupted and not (root / 'STOP').exists():
        guard(root)
        # Recover a manifest written just before the coordinator pointer.
        # Newly arrived Ace labels must not change that frozen transaction's kind.
        if not state['active']:
            for arm in ARMS:
                pending = root / 'transactions' / arm / f"{state['arms'][arm]['transactions'] + 1:08d}"
                if (pending / 'manifest.json').exists():
                    assert read(pending / 'manifest.json')['before'] == state['arms'][arm]
                    state['active'] = str(pending)
                    save(root / 'state.json', state)
                    break
        if state['active']:
            complete(root, state, Path(state['active']))
            continue
        checkpoint(root, state)
        for arm in ARMS:
            if interrupted or (root / 'STOP').exists():
                break
            rows = labels(cfg['database'], state['arms'][arm]['cursors'], cfg['labelsPerRole'],
                          cfg['teacherIdentity'], state['arms'][arm]['aceRound'] + 1)
            if len(rows) >= cfg['minimumLabels']:
                complete(root, state, prepare(root, state, arm, 'ace', rows))
        if not interrupted and not (root / 'STOP').exists():
            complete(root, state, prepare(root, state, 'explore', 'explore'))


def run(root):
    cfg = read(root / 'config.json')
    with (root / 'writer.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        state = read(root / 'state.json')
        try:
            loop(root, cfg, state)
        except (InterruptedError, subprocess.CalledProcessError):
            if not interrupted and not (root / 'STOP').exists():
                raise
        save(root / 'stopped.json', dict(status='complete', at=time.time()))


if __name__ == '__main__':
    for sig in (signal.SIGTERM, signal.SIGINT):
        signal.signal(sig, stop)
    run(Path(sys.argv[1]))
