# Ace 28.4: changes from production 28.3.fast

28.4 began as a behavior-preserving copy of production Ace at
`d68457dd9b3fd4afd8f8cc9537b3a9fb3143d869`. It has a separate experimental
model identity (`schell_table-peg_table-28.4`, CLI alias `28.4`), explicit API
selection and saved-game/review support. Production Ace and Dynamic delegates
retain their existing model defaults. Without an opt-in candidate manifest,
28.4 continues to delegate to the baseline.

## Implemented correctness changes

- Modern recommendation and review paths reject missing, duplicate or
  conflicting private discards, including native forced-play/go shortcuts.
- Empty, non-finite or invalid probability calculations return explicit errors
  instead of a fabricated certain four-point crib or a default 50% win probability.
- Complete cut support and finite, nonnegative, positive-mass distributions are
  checked consistently. Valid inputs retain their intended behavior.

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
been built or activated.** The candidate still uses the historical
`model1323-corrections.bin` for discard forecasts. Its old continuation-policy,
discard-time correlation, score-out and conditioning limitations remain.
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
