#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)"

cd "$ROOT_DIR"
PYTHON_BIN="${PYTHON_BIN:-${ROOT_DIR}/.venv/bin/python}"

if [[ ! -x "$PYTHON_BIN" ]] || ! "$PYTHON_BIN" -c 'import flake8, pytest' 2>/dev/null; then
  echo "Python QA dependencies are missing. Run: python3 -m venv .venv && .venv/bin/pip install -e '.[dev]'" >&2
  exit 1
fi

scripts/run-quiet.sh "Python lint" "$PYTHON_BIN" -m flake8 src tests scripts webapp.py --count --select=E9,F63,F7,F82 --show-source --statistics
scripts/run-quiet.sh "Python tests" "$PYTHON_BIN" -m pytest
npm run --silent test:quiet-wrapper
npm run --silent test:history
npm run --silent test:release-build
npm run --silent test:opening-assets
npm run --silent test:correction-inputs
npm run --silent test:late-beliefs
npm run --silent test:early-ablation
npm run --silent test:score-segments
npm run --silent test:role-benchmark
npm run --silent test:sequential-benchmark
npm run --silent typecheck
npm run --silent test:web
npm test --silent
scripts/run-quiet.sh --show-warnings "Production Ace integration" cargo test --manifest-path rust/Cargo.toml -p cribbage-api --release -- --ignored
scripts/run-quiet.sh --show-warnings "Full Ace asset integration" cargo test --manifest-path rust/Cargo.toml -p cribbage-shadow-engine --release model1323_full_asset_native_integration -- --ignored
scripts/run-quiet.sh --show-warnings "Ace discard policy parity" cargo test --manifest-path rust/Cargo.toml -p cribbage-shadow-engine --release model283_discard_policy_matches207_exactly -- --ignored
scripts/run-quiet.sh --show-warnings "Ace 28.4 discard and review" cargo test --manifest-path rust/Cargo.toml -p cribbage-shadow-engine --release --test model284 -- --ignored
scripts/run-quiet.sh --show-warnings "Legacy discard/cache/review parity" cargo test --manifest-path rust/Cargo.toml -p cribbage-shadow-engine --release --test model20 -- --ignored
npm run --silent build:deploy
scripts/run-quiet.sh "Browser regressions" node scripts/test-browser-regressions.cjs
scripts/run-quiet.sh "PvP browser regressions" node scripts/test-pvp-browser.cjs
npm run --silent package:server
