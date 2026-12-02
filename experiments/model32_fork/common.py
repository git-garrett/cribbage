"""Durable orchestration boundaries for the two Model 32 continuations."""
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import time

ARMS = ('ace', 'explore')


def read(path, default=None):
    path = Path(path)
    return json.loads(path.read_text()) if path.exists() else default


def save(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_name(path.name + f'.{os.getpid()}.tmp')
    with temp.open('w') as stream:
        json.dump(value, stream, indent=2)
        stream.write('\n')
        stream.flush()
        os.fsync(stream.fileno())
    temp.replace(path)
    directory = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


def sha(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def files(folder):
    folder = Path(folder)
    return {str(p.relative_to(folder)): sha(p) for p in sorted(folder.rglob('*')) if p.is_file()}


def verify(folder, manifest):
    for name, digest in manifest.items():
        assert sha(Path(folder) / name) == digest, f'Input changed: {name}'


def freeze(source, target):
    target = Path(target)
    if target.exists():
        assert files(source) == files(target), 'Existing snapshot differs'
        return files(target)
    target.parent.mkdir(parents=True, exist_ok=True)
    temp = target.with_name(target.name + '.partial')
    if temp.exists():
        shutil.rmtree(temp)
    shutil.copytree(source, temp, copy_function=os.link)
    manifest = files(temp)
    verify(source, manifest)
    temp.rename(target)
    return manifest


def labels(database, cursors, limit, identity, round_number=None):
    """Fresh, train-only labels. Each arm has independent committed cursors."""
    with sqlite3.connect(Path(database).as_uri() + '?mode=ro', uri=True, timeout=30) as db:
        groups = []
        for role, last in enumerate(cursors):
            group = []
            for row_id, payload in db.execute(
                    'SELECT rowid,payload FROM labels WHERE role=? AND split=0 AND rowid>? ORDER BY rowid LIMIT ?',
                    (role, last, limit)):
                row = dict(json.loads(payload), rowId=row_id)
                assert row['role'] == role and row['split'] == 0
                assert row['teacherIdentity'] == identity and row['actor'] == 'Ace 28.3.fast'
                assert row['action'] in row['legal']
                group.append(row)
            if round_number is not None:
                import numpy as np
                np.random.default_rng(811051 + round_number * 13 + role).shuffle(group)
            groups.append(group)
    return [group[i] for i in range(max(map(len, groups), default=0)) for group in groups if i < len(group)]


def next_cursors(cursors, rows):
    return [max([last] + [r['rowId'] for r in rows if r['role'] == role])
            for role, last in enumerate(cursors)]


def guard(root):
    root = Path(root)
    if (root / 'STOP').exists():
        raise InterruptedError('User requested a stop; committed state retained')
    while shutil.disk_usage(root).free < 5 * 2**30 or subprocess.check_output(
            ['/usr/sbin/sysctl', '-n', 'kern.memorystatus_vm_pressure_level'], text=True).strip() == '4':
        save(root / 'live.json', dict(status='waiting for memory or disk headroom', at=time.time()))
        time.sleep(5)
        if (root / 'STOP').exists():
            raise InterruptedError('User requested a stop')


@contextmanager
def gpu_slot(root):
    cfg = read(Path(root) / 'config.json')
    sys.path.insert(0, cfg['oldRuntime'])
    from hybrid import reserve_workers
    prefix = Path(cfg['oldRuntime']).name + '-gpu'
    while True:
        guard(root)
        with reserve_workers(cfg['cpuLedger'], prefix, 1, os.cpu_count() or 12) as count:
            if count:
                yield
                return
        time.sleep(3)


def reserve(root, kind, sequence, count):
    """Pool reservations retain a unique seed slice after any interruption."""
    root = Path(root)
    cfg = read(root / 'config.json')
    blocks = 16 if kind == 'benchmark' else 4096
    pool, offset = divmod(sequence - 1, blocks)
    key = root.parent / f'{root.name}-{kind}-n{count}-b{blocks}-pool{pool:06d}'
    ledger = root.parent / 'coordination/ordered-outcome-seed-reservations.json'
    prior = next((entry['ranges'] for entry in read(ledger, []) if entry['root'] == str(key)), None)
    if prior is None:
        script = ('import sys,json;from pathlib import Path;sys.path.insert(0,sys.argv[1]);'
                  'from prepare_run import reserve_seeds;print(json.dumps(reserve_seeds('
                  'Path(sys.argv[2]),Path(sys.argv[3]),Path(sys.argv[4]),sizes={sys.argv[5]:int(sys.argv[6])})))')
        prior = json.loads(subprocess.check_output([cfg['python'], '-c', script,
            cfg['seedTools'], str(key), cfg['repo'], cfg['historicalSeeds'], kind, str(count * blocks)], text=True))
    assert prior[kind][1] - prior[kind][0] + 1 == count * blocks
    return prior[kind][0] + offset * count
