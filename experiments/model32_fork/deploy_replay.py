"""Install replay at a committed boundary, preserving pending selections/journals."""
from pathlib import Path
import shutil
import subprocess
import sys
import time

from common import files, read, save, sha, verify


def restart(root):
    (root / 'STOP').unlink(missing_ok=True)
    (root / 'stopped.json').unlink(missing_ok=True)
    subprocess.run([sys.executable, str(root / 'cribbage_job_queue.py'), 'install', str(root / 'job.json')], check=True)
    spec = read(root / 'job.json')
    name = 'com.strongcribbage.job.' + spec['jobId'] + '.plist'
    shutil.copy2(Path(spec['jobRoot']) / name, Path.home() / 'Library/LaunchAgents' / name)


def restore_and_restart(root, backup, names, existed, replaced):
    errors = []
    if not replaced:
        for name in [*names, 'config.json']:
            try:
                if name == 'config.json' or existed[name]:
                    shutil.copy2(backup / name, root / name)
                else:
                    (root / name).unlink(missing_ok=True)
            except Exception as error:
                errors.append(error)
    try:
        restart(root)
    except Exception as error:
        errors.append(error)
    if errors:
        raise ExceptionGroup('Replay deployment recovery errors (restart was attempted)', errors)


def deploy(root, setup):
    assert read(setup / 'pilot.json')['status'] == 'complete'
    verify(setup / 'payload', read(setup / 'payload-manifest.json'))
    assert not (root / 'STOP').exists(), 'Existing STOP must be resolved before deployment'
    backup = setup / 'backup'
    backup.mkdir(exist_ok=True)
    names = ['train.py', 'worker.py', 'replay.py', 'install.py', 'README.md']
    existed = {name: (root / name).exists() for name in names}
    for name in names:
        if existed[name]:
            shutil.copy2(root / name, backup / name)
    shutil.copy2(root / 'config.json', backup / 'config.json')
    stopped = False
    replaced = False
    try:
        (root / 'STOP').touch()
        deadline = time.monotonic() + 900
        spec = read(root / 'job.json')
        while time.monotonic() < deadline:
            state = read(Path(spec['jobRoot']) / 'status.json')
            if state['state'] == 'complete' and (root / 'stopped.json').exists():
                stopped = True
                break
            if state['state'] == 'failed':
                raise RuntimeError('Trainer failed before its cooperative stop; inspect before resuming')
            time.sleep(2)
        if not stopped:
            raise TimeoutError('Trainer did not stop; no files changed')
        subprocess.run([sys.executable, str(root / 'cribbage_job_queue.py'), 'stop', str(root / 'job.json')], check=True)
        before = read(root / 'state.json')
        save(setup / 'boundary.json', dict(status='complete', state=before))
        # An unfinished transaction keeps its frozen label selection and policy.
        for name in names:
            temp = root / (name + '.replay-update')
            shutil.copy2(setup / 'payload' / name, temp)
            temp.replace(root / name)
        cfg = read(root / 'config.json')
        cfg['replay'] = dict(freshPerOld=4, seed=20261202)
        cfg['replayEnabledAt'] = time.time()
        cfg['replayStartsAfter'] = {arm: value['aceRound'] for arm, value in before['arms'].items()}
        save(root / 'config.json', cfg)
        assert read(root / 'state.json') == before, 'Deployment must not change model state'
        replaced = True
    finally:
        if stopped:
            restore_and_restart(root, backup, names, existed, replaced)
        else:
            (root / 'STOP').unlink(missing_ok=True)
    save(setup / 'deploy.json', dict(status='complete', at=time.time(), replay=dict(freshPerOld=4, seed=20261202),
        source=read(setup / 'release.json'), payloadFiles={name: sha(root / name) for name in names},
        pendingSelectionPreserved=True, modelStatePreserved=True))


if __name__ == '__main__':
    deploy(Path(sys.argv[1]), Path(sys.argv[2]))
