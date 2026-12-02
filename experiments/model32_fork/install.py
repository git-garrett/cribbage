"""Freeze dependencies and retired weights, then install a persistent one-shot job."""
import argparse
import fcntl
import os
from pathlib import Path
import shutil
import subprocess
import time

from common import ARMS, files, freeze, read, save, sha, verify


def setup(root, old, repo):
    root.mkdir(parents=True, exist_ok=True)
    assert read(old / 'ace-gpu-training-supervisor/status.json')['state'] == 'complete'
    assert (old / 'gpu-stopped.json').exists() and (old / 'STOP-TRAIN').exists()
    state = read(old / 'gpu-state.json')
    initial = Path(read(old / 'hybrid-model32.json')['checkpoint'])
    assert read(initial / 'checkpoint.json')['teacherCursor'] == state['32']['cursors']
    if (root / 'config.json').exists():
        raise RuntimeError('Setup already exists; inspect it before changing frozen inputs')
    for name in ('model31', 'model32'):
        with (old / name / 'writer.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    package = Path(__file__).resolve().parent
    for item in package.iterdir():
        if item.suffix in ('.py', '.cpp', '.md'):
            shutil.copy2(item, root / item.name)
    for source, target in [(old / 'model32/source', root / 'source-32'),
                            (old / 'model31/source', root / 'seed-tools')]:
        shutil.copytree(source, target, ignore=shutil.ignore_patterns('__pycache__'))
    # Actual dylibs, never archive-volume or temporary-directory symlinks.
    for source, target in [(old / 'model32/build/libmodel32_33.dylib', root / 'build/libmodel32_33.dylib'),
                          (old / 'model32/cargo-target/release/libmodel3233_env.dylib', root / 'cargo-target/release/libmodel3233_env.dylib')]:
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target)
        assert sha(source) == sha(target)
    shutil.copy2(repo / 'scripts/cribbage_job_queue.py', root / 'cribbage_job_queue.py')
    # CPU allocator source used by the running collector stays identical.
    shutil.copy2(old / 'hybrid.py', root / 'hybrid.py')
    cfg32 = read(old / 'model32/campaign-config.json')
    baseline = Path(cfg32['references'][0]['checkpoint'])
    shutil.copytree(baseline, root / 'baseline')
    initial_files = freeze(initial, root / 'initial-model32')
    current31 = read(old / 'model31/data/current.json')
    retired_source = old / 'model31/data' / current31['folder']
    retired_files = freeze(retired_source, root / 'retired-model31/checkpoint')
    for name in ('config.json', 'data/current.json'):
        dest = root / 'retired-model31' / Path(name).name
        shutil.copy2(old / 'model31' / name, dest)
    save(root / 'retired-model31/retirement.json', dict(status='complete', retiredAt=time.time(),
        round=state['31']['round'], source=str(retired_source), weightsOptimizerWpAndCursors=retired_files,
        teacherState=state['31'], resumePolicy='Retained for reference; no training or scheduled comparisons'))
    archive = Path(read(old / 'config.json')['archive']).parent / root.name
    archive.mkdir(parents=True, exist_ok=True)
    shutil.copytree(root / 'retired-model31', archive / 'retired-model31', dirs_exist_ok=True)
    verify(archive / 'retired-model31/checkpoint', retired_files)
    exploration_root = old.parent / 'model31-exploration-20261024-v2'
    shutil.copy2(exploration_root / 'search/state.json', root / 'randomness-calibration.json')
    policy = read(exploration_root / 'config.json')['explorationTaper']
    assert policy['start'] == .1875
    frozen_seeds = root / 'seed-exclusions/training'
    frozen_seeds.mkdir(parents=True)
    original_repo = Path(read(old / 'checkpoint-config.json')['repo'])
    for item in (original_repo / 'training').glob('*reserved*seeds.json'):
        shutil.copy2(item, frozen_seeds / item.name)
    shutil.copy2(exploration_root / 'historical-seeds.json', root / 'historical-seeds.json')
    cfg = dict(schemaVersion=1, oldRuntime=str(old), database=str(old / 'teacher/labels.sqlite'),
        teacherIdentity=read(old / 'config.json')['teacherIdentity'], labelsPerRole=4096, minimumLabels=4096,
        epsilon=.1875, explorationGames=32, wpLearning=False, oldModel31Retired=True,
        replay=dict(freshPerOld=4, seed=20261202),
        epsilonMeaning='Uniform legal-action sampling probability; may reselect the greedy action',
        randomnessSource=str(root / 'randomness-calibration.json'), historicalTaper=policy,
        python=read(old / 'checkpoint-config.json')['python'], archive=str(archive),
        cpuLedger=str(old.parent / 'coordination/model30-reserved-cpus.json'),
        seedTools=str(root / 'seed-tools'), repo=str(root / 'seed-exclusions'),
        historicalSeeds=str(root / 'historical-seeds.json'),
        intervalSeconds=21600, pairs=5000, baselineFiles=files(root / 'baseline'),
        binaries={str(root / rel): sha(root / rel) for rel in
                  ('build/libmodel32_33.dylib', 'cargo-target/release/libmodel3233_env.dylib')},
        initialFiles=initial_files, originAceRound=state['32']['round'])
    save(root / 'config.json', cfg)
    # Campaign pressure checks are used by the unchanged native evaluation adapter.
    save(root / 'campaign-config.json', dict(minibatch=128))
    arms = {arm: dict(aceRound=state['32']['round'], cursors=state['32']['cursors'],
                     checkpoint=str(root / 'initial-model32'), transactions=0,
                     explorationRounds=0, explorationGames=0, gpuSeconds=0.) for arm in ARMS}
    previous = read(old / 'checkpoint-state.json')
    save(root / 'state.json', dict(arms=arms, active=None, checkpointActive=None,
        checkpointSequence=previous['sequence'], nextCheckpointAt=time.time() + 21600,
        createdAt=time.time()))
    save(old / 'model31/RETIRED.json', read(root / 'retired-model31/retirement.json'))
    save(old / 'successor.json', dict(runtime=str(root), config=str(root / 'config.json'),
        state=str(root / 'state.json'), retiredModel31=True))
    save(root / 'setup.json', dict(status='complete', retired31Round=state['31']['round'],
        initial32Round=state['32']['round'], initial32Files=initial_files))


def build(root):
    subprocess.run(['/Library/Developer/CommandLineTools/usr/bin/clang++', '-std=c++17', '-O2',
                    '-isysroot', '/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk',
                    '-isystem', '/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk/usr/include/c++/v1',
                    '-Wall', '-Wextra', '-Werror', '-dynamiclib', str(root / 'ace_batch.cpp'),
                    '-o', str(root / 'build/libace_batch.dylib')], check=True)
    cfg = read(root / 'config.json')
    cfg['binaries'][str(root / 'build/libace_batch.dylib')] = sha(root / 'build/libace_batch.dylib')
    save(root / 'config.json', cfg)
    save(root / 'build.json', dict(status='complete', sha256=sha(root / 'build/libace_batch.dylib')))


def activate(root):
    assert read(root / 'pilot.json')['status'] == 'complete'
    cfg = read(root / 'config.json')
    old = Path(cfg['oldRuntime'])
    # Ensure the retired coordinator never restarts at next login.
    old_spec = read(old / 'ace-gpu-training.json')
    old_label = 'com.strongcribbage.job.' + old_spec['jobId']
    subprocess.run([cfg['python'], str(root / 'cribbage_job_queue.py'), 'stop', str(old / 'ace-gpu-training.json')], check=True)
    (Path.home() / 'Library/LaunchAgents' / (old_label + '.plist')).unlink(missing_ok=True)
    job = dict(schemaVersion=1, jobId='model32-control-exploration-20261202-v1',
        jobRoot=str(root / 'supervisor'), stages=[dict(name='train',
            command=['/usr/bin/caffeinate', '-is', cfg['python'], str(root / 'train.py'), str(root)],
            env=dict(OMP_NUM_THREADS='1', OPENBLAS_NUM_THREADS='1', VECLIB_MAXIMUM_THREADS='1', MLX_NUM_THREADS='1'),
            completionChecks=[dict(type='json_field', path=str(root / 'stopped.json'), field='status', equals='complete')])])
    save(root / 'job.json', job)
    watch = Path(read(old / 'checkpoint-config.json')['watchConfig'])
    config = read(watch)
    old_watch = next(j for j in config['jobs'] if j['spec'] == str(old / 'ace-gpu-training.json'))
    old_watch['paused'] = True
    config['jobs'] = [j for j in config['jobs'] if j['spec'] != str(root / 'job.json')]
    config['jobs'].append(dict(name='Model 32 Ace and calibrated exploration training', spec=str(root / 'job.json'),
        worker=str(root), workerExecutable=old_watch['workerExecutable']))
    save(watch, config)
    subprocess.run([cfg['python'], str(root / 'cribbage_job_queue.py'), 'install', str(root / 'job.json')], check=True)
    label = 'com.strongcribbage.job.' + job['jobId']
    shutil.copy2(root / 'supervisor' / (label + '.plist'), Path.home() / 'Library/LaunchAgents' / (label + '.plist'))
    save(root / 'activate.json', dict(status='complete', job=str(root / 'job.json'), at=time.time()))


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('stage', choices=['setup', 'build', 'activate'])
    parser.add_argument('root', type=Path)
    parser.add_argument('--old', type=Path)
    parser.add_argument('--repo', type=Path)
    args = parser.parse_args()
    if args.stage == 'setup':
        setup(args.root, args.old, args.repo)
    else:
        globals()[args.stage](args.root)
