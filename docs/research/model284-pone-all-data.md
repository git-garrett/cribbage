# 28.4 pone discard probabilities

The experimental pegging reader uses the revised profile package at
`benchmarks/model284/pone-all-data-20261202/beliefs/manifest.json`.
Pin its SHA-256 `fd77c8193dcc37978c0a213ed21d266973024f8aaa64557d99e497e9f6c6b26b`.
The [manifest](model284-pone-all-data-manifest.json) binds all eight files.
To reproduce, run `scripts/prepare_model284_role_benchmark.py` on the frozen
segmentation sweep with fits 109, 111 and 120 and the prepared training and
smoothing counts. Use a new output directory to preserve historical benchmarks.

The pone discard table starts with the role-specific all-score fit. The late
update uses observed keep/discard pairs from hand-start scores 112–120 with
prior strength 300, selected on the smoothing fold. Each unseen pair retains
its original probability. The observed pairs share their original combined mass
in proportion to their updated probabilities. Physical card depletion and
normalization still take place at decision time.

All 1,820 keep rows in each of four packaged profiles passed support,
normalization and fallback checks. The late table inherited 569 full rows and
preserved the exact broad probabilities of 161,530 unseen legal pairs across
all rows. The dealer discard probabilities, suit evidence and hold assets
matched the benchmarked package. The gameplay reader passed the native test
across both roles and all regime combinations. On 623 held-out late pone hands
the packaged table reduced log loss by 0.01815 against the previous package.
The 10,000-game result in the earlier reports applies to the old manifest.

## Opening-only diagnostic

The 10,000-game diagnosis identified a mismatch between the opening policy and
the historical relationship between pone's lead and remaining cards. The
candidate's leads performed differently against Ace and 28.4 dealers on the
same deals. The candidate never played the games used to fit the table.
The evidence concerns opponent assumptions during search and the way a changed
policy alters the information conveyed by its actions.

For a separate check, sample 64 first hands uniformly from the earlier
512-pair pilot using seed 28412021. Include positions where the two benchmark
models agreed. Give both trial arms the revised discard package. In one arm,
only while choosing pone's opening card, substitute the Ace probabilities for
pone's three remaining ranks given its one played rank. Finish both branches
with the same 28.4 pone, once against Ace and once against 28.4 as dealer.
This measures the effect of the substitution with each dealer on identical
hidden-information positions. The two dealers share an engine lineage.

The substitution changed 25 of 64 leads. Across all 64, its net pegging
difference averaged −0.203 points against Ace (approximate paired 95% interval
−0.527 to +0.121) and −0.484 against 28.4 (−0.942 to −0.027). The resulting
next-deal win-probability differences were −0.431 and −0.929 percentage
points. This small diagnostic gives no basis to install the opening override.

The next discriminating test is to score predicted dealer replies against
actual replies from multiple independent opponent policies on the same legal
post-lead positions. Split by opponent policy as well as deal seed. A candidate
can then value its leads under each executable reply policy using public
information and marginalize over the unknown dealer policy. Evaluate the
resulting lead choice against opponents held out from fitting and model
selection, including the existing Ace control.

## Isolated discard-table playing test

Replay 768 hands against Ace from the independent 10,000-game archive with
28.4 as dealer, one hand per seed. Sample 512 where pone starts at 112–120 and
256 below 112. Preserve both deals, discards, cut, board and Ace's observed
opening lead. Reproduce each original action trace and validate pegging totals
and end scores against the database. Then use the new manifest for dealer
decisions and Ace for pone, through normal pegging, counting and score-out.
The opening diagnostic override is excluded.

The early sample had identical play in all 256 hands. Play changed in three
of 512 late hands. All three still ended in a pone win. Two kept the same net
pegging margin and one cost the dealer five points. Every hand had the same
winner or next-deal win-probability estimate under both packages. These replays
verify improved discard prediction reaches an evaluator that can change play,
but establish no gain in playing strength. For a more sensitive follow-up,
screen more recorded dealer decisions for action disagreements and replay those
with matched continuations, preserving the disagreement rate when estimating
the population effect.

[Verified result records](model284-pone-all-data-results.json).
