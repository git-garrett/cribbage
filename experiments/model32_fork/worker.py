"""One resumable transaction. Native code owns game, loss and update loops."""
import ctypes as ct
import os
from pathlib import Path
import sys
import time

from common import files, guard, next_cursors, read, save, verify


def dependencies(root):
    sys.path.insert(0, str(root / 'source-32'))
    import campaign
    from native import Backend
    from runner import Player
    return campaign, Backend, Player


def packed(rows):
    import numpy as np
    dtype = np.dtype([('raw', 'u1', 68), ('features', '<f4', 31),
                      ('action', '<i4'), ('role', '<i4'), ('trainable', '<i4')])
    assert dtype.itemsize == 204
    out = np.zeros(len(rows), dtype=dtype)
    for i, row in enumerate(rows):
        out['raw'][i, :len(row['raw'])] = row['raw']
        out['features'][i, :len(row['features'])] = row['features']
        out['action'][i] = row['action']
        out['role'][i] = row['role']
        out['trainable'][i] = len(set(row['legal'])) > 1
    return out


def ace_batch(root, backend, player, rows):
    lib = ct.CDLL(str(root / 'build/libace_batch.dylib'))
    lib.ace_batch.argtypes = [ct.c_void_p, ct.POINTER(ct.c_void_p), ct.c_void_p,
                             ct.c_int, ct.POINTER(ct.c_uint64), ct.POINTER(ct.c_float)]
    lib.ace_batch_error.restype = ct.c_char_p
    backend.lib.m3233_ace.restype = ct.c_int
    models = (ct.c_void_p * 2)(*[n.handle for n in player.networks])
    accepted, loss = ct.c_uint64(), ct.c_float()
    data = packed(rows)
    rc = lib.ace_batch(ct.cast(backend.lib.m3233_ace, ct.c_void_p), models,
                       data.ctypes.data, len(rows), ct.byref(accepted), ct.byref(loss))
    if rc:
        raise RuntimeError(lib.ace_batch_error().decode())
    return accepted.value


def run(root, folder):
    import numpy as np
    c, Backend, Player = dependencies(root)
    manifest = read(folder / 'manifest.json')
    verify(folder / 'input', manifest['inputFiles'])
    verify(folder, manifest.get('selectionFiles', {}))
    for path, digest in read(root / 'config.json')['binaries'].items():
        from common import sha
        assert sha(path) == digest, f'Native binary changed: {path}'
    if read(folder / 'receipt.json'):
        return
    work = folder / 'work'
    work.mkdir(exist_ok=True)
    backend = Backend(root)
    # All generated games use the immutable pre-update policy, even on resume.
    if manifest['kind'] == 'explore':
        from fast import rollout, append_rows
        generator = Player.load(backend, folder / 'input', True)
        try:
            part = folder / 'games'
            guard(root)
            rollout(root, [generator, generator], range(manifest['seed'], manifest['seed'] + manifest['games']),
                    [i % 2 for i in range(manifest['games'])], part,
                    epsilon=manifest['epsilon'], random_seed=manifest['seed'], chunk=64)
            for stage in (0, 1):
                path = folder / f'stage-{stage}.bin'
                if not path.exists():
                    append_rows([part / path.name], path)
        finally:
            generator.close()
    journal = read(work / 'current.json')
    player = Player.load(backend, work / journal['folder'] if journal else folder / 'input', True)
    state = journal or dict(offset=0, stage=0, accepted=0, seconds=0.)
    try:
        if manifest['kind'] == 'ace':
            rows = read(folder / 'labels.json')['rows']
            for offset in range(state['offset'], len(rows), 512):
                guard(root)
                began = time.monotonic()
                accepted = ace_batch(root, backend, player, rows[offset:offset + 512])
                state.update(offset=min(offset + 512, len(rows)), accepted=state['accepted'] + accepted,
                             seconds=state['seconds'] + time.monotonic() - began)
                c.publish(player, work, state)
            player.teacher_cursor = next_cursors(manifest['before']['cursors'],
                [row for row in rows if not row.get('replayed', False)])
        else:
            for stage in range(state['stage'], 2):
                offset = state['offset'] if stage == state['stage'] else 0
                while True:
                    guard(root)
                    began = time.monotonic()
                    loss, end = player.networks[stage].fit_file(folder / f'stage-{stage}.bin', batch=128,
                        seed=manifest['seed'] + stage, offset=offset, blocks=8, split=1)
                    assert np.isfinite(loss).all()
                    if end == offset:
                        break
                    state.update(stage=stage, offset=end, seconds=state['seconds'] + time.monotonic() - began)
                    offset = end
                    c.publish(player, work, state)
                state.update(stage=stage + 1, offset=0)
                c.publish(player, work, state)
        # WP is frozen in both arms; exploration tests neural/data effects only.
        with np.load(folder / 'input/wp.npz', allow_pickle=False) as wp:
            for key in ('prior', 'visits', 'wins'):
                assert np.array_equal(getattr(player, key), wp[key]), 'WP evidence changed'
        output = folder / 'result'
        if output.exists():
            import shutil
            shutil.rmtree(output)
        player.save(output)
        receipt = dict(status='complete', kind=manifest['kind'], arm=manifest['arm'],
            checkpoint=str(output), cursors=player.teacher_cursor, seconds=state['seconds'],
            acceptedUpdates=state['accepted'], games=manifest.get('games', 0), epsilon=manifest.get('epsilon', 0),
            wpFrozen=True, resultFiles=files(output), completedAt=time.time())
        if manifest['kind'] == 'ace':
            receipt.update(freshLabels=sum(not row.get('replayed', False) for row in rows),
                           replayedLabels=sum(bool(row.get('replayed', False)) for row in rows))
        save(folder / 'receipt.json', receipt)
    finally:
        player.close()


if __name__ == '__main__':
    run(Path(sys.argv[1]), Path(sys.argv[2]))
