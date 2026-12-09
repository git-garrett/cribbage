# Ace 28.4: changes from production 28.3.fast

28.4 began as a behavior-preserving copy of production Ace at
`d68457dd9b3fd4afd8f8cc9537b3a9fb3143d869`. It has a separate experimental
model identity (`schell_table-peg_table-28.4`, CLI alias `28.4`), explicit API
selection and saved-game/review support. Production Ace and Dynamic delegates
retain their existing model defaults. 28.4 uses its own discard-time crib forecast by default. Pegging uses baseline
beliefs unless a candidate belief manifest is active.

## Implemented correctness changes

- Modern recommendation and review paths reject missing, duplicate or
  conflicting private discards, including native forced-play/go shortcuts.
- Empty, non-finite or invalid probability calculations return explicit errors
  instead of a fabricated certain four-point crib or a default 50% win probability.
- Complete cut support and finite, nonnegative, positive-mass distributions are
  checked consistently. Valid inputs retain their intended behavior.

## Discard-time crib forecast

Before play, the builder averages the opponent’s discard probabilities over all
compatible four-rank keeps, separately for dealer and pone. It takes opening
keep weights from `model203-hold.bin` and conditional discard probabilities
from `model203-opponent-discards.bin`, the pinned inputs used by the discard
evaluator. For each keep it removes known ranks, normalizes its legal discards,
then mixes those probabilities using the keep’s depleted opening weight.

The key is the rank multiset of our six cards plus the hypothetical cut.
Removing the cut first is equivalent to weighting each possible discard by
the number of cut-rank cards left afterward. The proportionality factor is
constant within a keep and cancels on normalization. All 49,205 legal
seven-card rank multisets fit in one 35,821,248-byte asset covering both
opponent roles and 91 discard pairs. The binary stores IEEE little-endian
float32 probabilities, with the `M284CR01` header, lexicographic rank-count
order, dealer first and pone second. Its SHA-256 is
`abb9f3d08c546e3ed3fc47d0d9dcada917109bb1ba3777f3d705d45a73ff9c6d`.

At decision time, the evaluator spreads each rank-pair probability over its
remaining physical pairs. For distinct ranks it weights each suited pair by
the empirical suited rate divided by 1/4, and each mixed pair by the
empirical mixed rate divided by 3/4. Normalizing across the remaining pairs
conditions on the exact known suits without applying rank depletion twice.
The resulting forecast, including flushes and nobs, is shared across the 15
discard candidates and used by selected-discard reviews. The segmented
pegging profiles have a separate activation path. Historical match results
below predate this discard forecast.

Rebuild with `cargo run --release --manifest-path rust/Cargo.toml -p cribbage-shadow-engine --example build_model284_crib_ranks -- rust/cribbage-shadow-engine/assets /tmp/model284-crib-ranks.bin`.
The builder checks the pinned source assets and support and normalization of
every output row. Regression tests compare stored probabilities to direct
keep-by-keep forecasts and independently score the physical crib outcomes.

## Experimental belief refresh

The opt-in candidate refreshes the hold and keep-conditioned rank-discard
beliefs used during pegging and its joint counting valuation. Production already
separated dealer and pone; this work verifies that division, refreshes the tables
and adds score regimes, rather than introducing role separation from scratch.

| Role | Early hand-start score | Late hand-start score |
| --- | --- | --- |
| Dealer | 0–109 | 110–120 |
| Pone | 0–111 | 112–120 |

The hand tables and dealer discard tables use qualified early evidence and
update the early prior with late observations. Pone discard estimates use
qualified training hands from all scores as their base. From 112 onward,
only discard pairs observed with that keep in late training share the late
adjustment. Every other pair retains its broad probability before known-card
conditioning. An entire keep with no late evidence uses its full broad row.
See the [revised package and validation](research/model284-pone-all-data.md).
Scores are public start-of-hand scores, before heels/pegging, and each regime
stays fixed for the hand and hypothetical continuations. Both roles have their
own probabilities in all four early/late combinations.

Source qualification, seed-separated fitting/tuning/selection, profile checksums
and exact integer-weight preservation bind the assets. Matched controls support
separate early role tables. A 100–120 cutoff search selected the dealer/pone
boundaries above on predictive loss; it did not establish unique win-rate optima.
See [the cutoff experiment](research/model284-score-segments.md) and
[the matched role assessment](research/model284-role-benchmark.md).

## Execution correction

Segmented 28.4 now has a separate exact-table execution route: the existing
legal-rank masks and exact pegging-scoring speedups are enabled while old
opening books remain disabled. This corrects the avoidable slowdown caused by
coupling those two controls. Beliefs, scoring rules, strategy, tie handling,
cutoffs and discard choices are unchanged by the speed fix. Production's
existing fast/book route and the generic reference route retain their behavior.
Warm opening checks measured 8.62% less time for pone and 10.83% less for dealer,
with exactly equal forecasts/decision values across both roles and all four
regimes. These are bounded measurements, not a full-game speed estimate.
See [the speed-fix validation](research/model284-execution-speed-fix.md).

## Correction asset preparation, not activation

Clean, smoothed correction-builder inputs, source-qualified decline evidence,
the normalization-capable builder and a separate checksum-gated 28.4 reader and
dispatch are prepared. **The full replacement discard-correction asset has not
been built or activated.** The candidate uses historical
`model1323-corrections.bin` for the pegging component of its discard forecasts.
Joint hand/crib/pegging outcomes and pegging score-out order remain open for
discard evaluation.
See [the correction preparation record](research/model284-correction-preparation.md).

## Validation and current status

- Probability/support checks, hypothetical decisions and both role/regime
  routing checks preceded gameplay. Same-position parity checks guard the
  execution correction; the speed fix is not a new strategy experiment.
- The first paired pilot completed 1,024 games: 519 wins versus 505 for Ace,
  without a statistically established gain.
- The independent confirmation of the earlier, early-prior discard profiles
  completed all 10,000 games and archive checks:
  **4,990 wins versus 5,010**, or **49.90%**. Its anytime-valid 95% paired
  confidence sequence was **48.96%–50.84%**; no early-stop boundary was reached.
  It establishes neither improvement nor regression. The frozen pre-fix run
  remains unchanged; its slower timings should not be attributed solely to the
  refreshed probability tables.
- Confidence checks, early stopping, final reporting and archive verification
  run programmatically. The recurring AI monitor was removed at the user's request.
- Production remains on Ace 28.3.fast. The candidate profiles remain opt-in;
  this work does not promote them or activate new discard corrections.

These changes do not complete the broader behavioral-likelihood mathematics,
ordered/personalized conditioning, opponent-private-discard expansion,
counting-aware future valuation, board-WP refresh or coherent ongoing-learning
items from the original improvement list.

### First-to-121 scoring order at discard time

28.4 now uses the observed order of pegging awards when both forecast totals would reach 121. The lookup uses dealer and pone pegging totals and their respective distances to 121 after heels (1–10 points each). Jack and non-jack cuts are weighted by their frequency among the 46 unseen cards. The discard's existing pegging distribution supplies the probabilities for the totals. A detailed cell is smoothed with a prior weight of 20 toward hands with the same gaps and different totals. Missing cells use the gap-only pool. Uncovered double crossings retain the existing 50% estimate.

The embedded asset contains 11,277 rows from 34,473 complete pegging hands. Rebuild it with `python3 scripts/build_model284_score_order.py <ace284-crib-ranks-vs-ace-10k-v1/output/benchmark/28.4-left/games.db> <output.bin>`. The builder and runtime both verify its pinned SHA-256.

On independent game seeds the lookup changed 264 of 1,852 eligible discards. Matched replays against 28.3.fast gained 24 wins and lost 10, for a net +14. Dealer broke even and pone gained 14. The combined win-rate change across eligible decisions was +0.76 percentage points (paired 95% interval +0.16 to +1.38). The test isolated one discard per replay. Median eligible discard latency was 23.88 ms before and 23.67 ms after.

For dealer discards, 28.4 further adjusts the odds of pegging out first using
the four kept ranks and the suits of the six dealt cards. The embedded
`dealer-ranks.bin` holds one little-endian 64-bit odds adjustment for each of
the 1,820 sorted four-rank combinations. The runtime verifies its SHA-256.
The suit formula accounts for expected flush points, nobs probability and the
number of same-suit pairs in the keep.

The rank fit used recorded pegging awards from
`ace284-crib-ranks-vs-ace-10k-v1` for 1,551 combinations. All combinations
received 256 simulated hands from the Ace-trained Model 32 checkpoint 27,
with simulation evidence capped at five equivalent observations per keep.
The asset took 208 seconds to build and occupies 14,560 bytes. The suit
coefficients add 24 bytes and the formula took 0.48 microseconds across
all 15 discard options in an isolated timing test.

On the same 10,000 fresh eligible dealer endgames against Ace 28.3.fast,
exact ranks alone gained 32 wins and lost 30 relative to the previous 28.4.
With the suit adjustment, the combined change gained 30 wins and lost 29,
or +0.01 percentage points (conservative 95% interval −0.22 to +0.25).
The test established no playing-strength gain. In all 941 cases where the
suit formula changed only the suits kept, the winner stayed the same.
