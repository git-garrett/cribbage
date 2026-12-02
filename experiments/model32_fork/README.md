# Two Model 32 continuations

Retire Model 31 at its committed boundary and preserve its weights, Adam state,
WP and Ace cursors internally and in the archive. Fork the current Model 32
weights, optimizer and WP into two independent continuations:

- `ace`: unchanged fresh-Ace preference learning.
- `explore`: the same fresh-Ace learning, plus bounded native self-play with
  18.75% uniform legal-action sampling. The historical calibration selected
  this starting rate; it is not a newly measured optimum for Model 32.

Random sampling can choose the greedy move again. WP stays frozen in both
branches; the challenger tests the combined addition of exploratory self-play,
not an isolated effect of epsilon. It does not corrupt Ace targets. Evaluation
always uses greedy actions.

Each arm has its own Ace cursor and transactional checkpoints. No held-out Ace
labels or held-out seed groups enter fitting. New labels have priority every
cycle. Each fresh batch adds up to one previously consumed, train-only Ace label
per four fresh labels, with matching teacher identity and role proportions.
Replay is sampled without replacement within a batch and interleaved with fresh
labels. Old labels never advance fresh-label cursors or trigger training without
a qualifying fresh batch. Selection, counts and policy are frozen in each
transaction and survive configuration changes or interruption. Retired Model 31 receives
no compute. The shared CPU Ace collector keeps its existing adaptive allocation.

Every six hours, freeze both arms and compare each with unchanged original
Model 31 over 5,000 fresh paired deals / 10,000 games. Verify complete game
indices, report, archive, then resume. Failed stages block the job. The separate
Ace benchmark stays held. Failure monitoring uses the existing programmatic
email watcher and no model inference.

All long-lived code, native libraries, baseline inputs and job state live on
persistent internal storage. Scientific games and rows are verified into the
external archive. Retain two recent local transactions/checkpoints plus the
immutable starting model and retired reference. C++ owns exploration, games,
losses, Adam and label/minibatch loops; Python owns selection and durable
orchestration. Rust retains the game rules.

Install `setup`, then use the one-shot supervisor to run `build`, `pilot.py`,
and `activate`. Activation requires the real native pilot receipt. Do not
re-run setup against an existing runtime. Stop cooperatively with `ROOT/STOP`;
interrupted transactions resume from their committed learning cursors.

Validate orchestration with `python3 -m unittest discover -s
experiments/model32_fork -p 'test_*.py'`. The native pilot compares the new
C++ label loop with the former per-label API, including every weight and Adam
array within GPU numerical tolerance, then checks exploratory learning, frozen
WP, interrupted publication and the actual baseline reporter/archive path.
