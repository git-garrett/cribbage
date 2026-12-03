# Ace 28.4: restore exact solver acceleration

The role-segmented 28.4 experiment selected the generic 28.3 solver to prevent
old opening books from entering a changed belief model. That also disabled the
independent exact legal-rank masks and pegging-scoring acceleration used by
28.3.fast. The controls were unnecessarily coupled.

The frozen-worker diagnosis replayed two identical early-game positions twice,
with warmed workers and reversed order. With unchanged old beliefs, generic
execution was 11.3–12.4% slower than fast execution, with exactly equal actions,
EVs and win probabilities. New beliefs on the generic path differed by −1.0%
to +1.8% from the old-belief generic path in this small panel. This reproduces
execution overhead; it does not attribute the full-game difference exactly.
Original evidence is retained under
`benchmarks/model284/roles-vs-ace-10k-20261127-v1/diagnostics/speed-path-20261202`.

The corrected route enables those exact tables for segmented beliefs without
permission to load opening books. Production 28.3.fast retains its prior table
and book behavior; the generic reference path retains its old behavior. No
belief probabilities, smoothing, role cutoffs, discard correction, objectives,
tie rules or production defaults change.

The selector regression failed before the routing fix (`Reference` instead of
`ExactTables`) and passes after it. Native parity compares complete conditioned
forecasts, marginal outcomes, posterior/evaluated counts, root probabilities
and selected decisions across four early/late combinations and both roles.
Optional solver diagnostics expose table flags and opening-book permission.
The timing validation must show the exact-table flags enabled and book
permission false; the completed 10,000-game data and its frozen binaries remain
unchanged.

Validation builds a new PGO binary with fixed inputs, exact baseline/instrumented/
optimized decision-value parity, then compares old and corrected candidate
workers on identical inputs using the same belief assets. Both role openings
and all four regime combinations receive action/EV/WP parity checks. Warm,
reversed-order opening timings isolate the execution correction. This is a
bounded parity/performance check, not another playing-strength experiment.

The one-shot build/validation job and artifacts use persistent internal storage;
archive verification is a separate final stage. No recurring AI monitor or
confidence-check heartbeat is involved.
