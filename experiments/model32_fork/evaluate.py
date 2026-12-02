"""Matched, greedy evaluations of two frozen Model 32 continuations."""
from pathlib import Path
import shutil
import sys
import time

from common import ARMS, files, guard, read, save, sha, verify


def outcomes(folder, arm, manifest):
    values = []
    for offset in range(0, manifest['pairs'], 32):
        games = (folder / f'evaluation-{arm}' / f'batch-{offset:06d}' / 'games.jsonl').read_text().splitlines()
        import json
        assert len(games) == min(32, manifest['pairs'] - offset) * 2
        for i, line in enumerate(games):
            game = json.loads(line)
            assert (game['seed'], game['orientation']) == (manifest['seed'] + offset + i // 2, i % 2)
            assert game['winner'] in (0, 1) and game['scores'][game['winner']] == 121
            values.append(int(game['winner'] == i % 2))
    assert len(values) == manifest['pairs'] * 2
    return values


def run(root, folder, stage):
    cfg, manifest = read(root / 'config.json'), read(folder / 'manifest.json')
    verify(folder, manifest['files'])
    verify(root / 'baseline', cfg['baselineFiles'])
    for path, digest in cfg['binaries'].items():
        assert sha(path) == digest, f'Native binary changed: {path}'
    if stage == 'verify-inputs':
        pass
    elif stage.startswith('compare-'):
        arm = stage.removeprefix('compare-')
        assert arm in ARMS
        sys.path.insert(0, str(root / 'source-32'))
        from native import Backend
        from runner import Player, Model31
        import campaign
        campaign.pressure = lambda _root: guard(root)
        backend = Backend(root)
        player = Player.load(backend, folder / arm, True)
        opponent = None
        try:
            guard(root)
            opponent = Model31(root, root / 'baseline', root / 'baseline/libmodel31_inference.dylib', True)
            result = campaign.evaluate(root, player, opponent, folder / f'evaluation-{arm}',
                                      manifest['pairs'], manifest['seed'], backend)
            outcomes(folder, arm, manifest)
            result.update(arm=arm, aceRound=manifest['arms'][arm]['aceRound'],
                          explorationRounds=manifest['arms'][arm]['explorationRounds'],
                          games=manifest['pairs'] * 2, completedAt=time.time())
            save(folder / f'{stage}.json', result)
            return
        finally:
            player.close()
            if opponent is not None:
                opponent.close()
    elif stage == 'verify-results':
        for arm in ARMS:
            result = read(folder / f'compare-{arm}.json')
            wins = outcomes(folder, arm, manifest)
            assert abs(sum(wins) / len(wins) - result['winRate']) < 1e-12
            assert result['aceRound'] == manifest['arms'][arm]['aceRound']
    elif stage == 'report':
        lines = [f"Checkpoint {manifest['sequence']}: Model 32 continuations versus original Model 31", '',
                 '| Arm | Ace round | Exploration games | Games | Win rate | Paired 95% interval |',
                 '|---|---:|---:|---:|---:|---:|']
        data = {}
        for arm in ARMS:
            result = data[arm] = read(folder / f'compare-{arm}.json')
            lo, hi = result['paired95']
            lines.append(f"| {arm} | {result['aceRound']} | {manifest['arms'][arm]['explorationGames']:,} | "
                         f"{result['games']:,} | {result['winRate']:.2%} | {lo:.2%}–{hi:.2%} |")
        lines += ['', 'Same fresh deals and both seat orientations. Random moves disabled for evaluation.',
                  'Ace-only control versus Ace plus exploratory self-play; WP frozen in both arms.',
                  'Intervals are descriptive; repeated checks do not establish simultaneous confidence.']
        (folder / 'report.txt').write_text('\n'.join(lines) + '\n')
        save(folder / 'report.json', dict(status='complete', manifest=manifest, results=data))
        return
    elif stage == 'archive':
        target = Path(manifest['archive'])
        assert Path('/Volumes/TerraMasterWDBlue').is_mount(), 'Archive volume unavailable'
        target.mkdir(parents=True, exist_ok=True)
        shutil.copytree(folder, target, dirs_exist_ok=True, ignore=shutil.ignore_patterns('supervisor'))
        verify(target, manifest['files'])
        retained = {name: digest for name, digest in files(folder).items() if name.split('/')[0] != 'supervisor'}
        verify(target, retained)
    else:
        raise ValueError(stage)
    save(folder / f'{stage}.json', dict(status='complete'))


if __name__ == '__main__':
    run(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3])
