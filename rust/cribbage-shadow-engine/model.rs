#[path = "model284_score_order.rs"]
mod score_order;
#[path = "model283_counting.rs"]
mod score_block_counting;
#[cfg(test)]
#[path = "model284_late_decisions.rs"]
mod late_decision_tests;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::artifacts::{
    CribRankDiscardTables, CribTripolicyTable, EmpiricalDiscardKeepTable, EmpiricalEntry,
    EmpiricalRoleTable, Model131DiscardHistogramTable, Model1322CorrectionTable,
    Model1323CorrectionTable, Model13HoldTable, Model91DiscardEvTable, PairwiseTable,
    TripolicyPolicy,
};
use crate::board::{
    next_perspective_role, next_score_phase, score_phase_average,
    score_phase_distribution_for_phase, BoardModel, Role, ScorePhase,
};
use crate::board_matrix::BoardWinMatrix;
use crate::cards::{
    cards_for_rank_counts, cards_for_rank_counts_for_scoring, cards_from_ids, full_deck,
    legal_peg_ranks, peg_card_for_rank, rank_combination_count, rank_count_key, rank_count_total,
    rank_counts, remaining_rank_counts, score_count, score_flush_and_right_jack, score_hand,
    score_hand_rank_only, Card,
};
use crate::information_set::{
    InfoActor, PegInformationSetKey, PegObservation, PegSeat, PolicyInformationSetKey,
    PolicyRankObservation, PublicPegEvent, RankPegAction, RankPegEvent, RankPegState,
};
use crate::model132::{
    Model1322DeclineFactors, Model132KeepPairTable, Model132Observation, Model911Policy,
};
use crate::model1323::{PolicyAssets as Model1323PolicyAssets, CORRECTION_INPUT_CHECKSUMS};
use crate::model162::Model162ActionScorer;
use crate::model90::Model90DiscardTable;
use crate::model91::{Model91Actor, Model91EmpiricalBeliefs, Model91Observation, Model91Policy};
use crate::model91_discard::model91_schell_crib_ev;
use crate::model_id::{
    MODEL_13_0, MODEL_13_1, MODEL_13_2, MODEL_13_21, MODEL_13_215, MODEL_13_22, MODEL_13_23,
    MODEL_14_3, MODEL_14_8, MODEL_14_8_1, MODEL_15_0, MODEL_15_1, MODEL_15_2, MODEL_16_0,
    MODEL_16_1, MODEL_16_3, MODEL_20_0, MODEL_20_1, MODEL_20_2, MODEL_20_3, MODEL_20_4, MODEL_20_5, MODEL_20_6, MODEL_20_7, MODEL_28_3, MODEL_28_3_FAST, MODEL_28_4, MODEL_20_5_PEGGING, MODEL_20_5_PEGGING2, MODEL_9_0, MODEL_9_1, MODEL_9_11, MYRMIDON_5,
};
use crate::policy::PolicyArtifact;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecisionKind {
    Discard,
    Peg,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PlayerKey {
    Human,
    Ai,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Model16PolicyMode {
    #[default]
    Argmax,
    Sample,
    Fallback,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Model16PolicySource {
    Learned,
    Scorer,
    Fallback,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Model16PolicyDecision {
    pub source: Model16PolicySource,
    pub confidence: Option<u32>,
    pub selected_weight: Option<u16>,
}

#[derive(Clone, Debug)]
pub struct DecisionInput {
    pub kind: DecisionKind,
    pub model: String,
    pub player: PlayerKey,
    pub role: Role,
    /// Public hand-start scores, ordered dealer then pone; required by segmented beliefs.
    pub hand_start_scores: Option<[i32; 2]>,
    /// Internal execution routing, never accepted from serialized decision text.
    pub(crate) model284_segment: Option<usize>,
    pub(crate) use_model284_board: bool,
    pub ai_score: i32,
    pub human_score: i32,
    pub ai_hand: Vec<Card>,
    pub ai_table: Vec<Card>,
    pub human_table: Vec<Card>,
    pub human_hand_count: usize,
    /// The acting player's own two discards. Opponent crib cards are hidden
    /// during pegging and must never enter a decision input.
    pub own_discards: Vec<Card>,
    pub turn_card: Card,
    pub count: u8,
    pub turn: PlayerKey,
    pub go_player: Option<PlayerKey>,
    pub last_player: Option<PlayerKey>,
    pub plays: Vec<Card>,
    /// Ordered public events from the acting player's perspective.  Unlike
    /// `plays`, this preserves completed series and go declarations, which
    /// the Model 16.3 compact scorer uses as public context.
    pub public_history: Vec<PublicPegEvent>,
    pub peg_lead: Option<u8>,
    /// Runner-only policy deployment control. Production decision inputs use
    /// the default argmax mode until sampled deployment passes its gate.
    pub model16_policy_mode: Model16PolicyMode,
    /// A reproducible draw in 0..65,535 supplied by the game runner. It is
    /// independent of the deal RNG so policy experiments preserve paired deals.
    pub model16_policy_sample: u16,
    /// Decision-local randomness for stochastic opponents. The benchmark
    /// runner supplies it directly; the server derives it from game state.
    /// It never advances or changes the deal RNG.
    pub decision_seed: u64,
}

#[derive(Clone, Debug)]
pub enum Decision {
    Discard {
        card_ids: Vec<u8>,
        best_lead: Option<u8>,
        ev: Option<f64>,
        win_probability: Option<f64>,
    },
    Peg {
        action: String,
        card_id: Option<u8>,
        ev: Option<f64>,
        win_probability: Option<f64>,
        model16_policy: Option<Model16PolicyDecision>,
    },
}

/// The selected action and the model's recommendation for the same decision
/// point. Saved reviews are normally produced during play and may be
/// backfilled after the game when a live review did not complete.
#[derive(Clone, Debug)]
pub struct DecisionReview {
    pub selected: Decision,
    pub recommended: Decision,
}

#[derive(Clone)]
struct WeightedEntry {
    key: String,
    ranks: [u8; 13],
    count: u32,
    suited_rate: Option<f64>,
    full_combination_count: f64,
    scoring_cards: Vec<Card>,
    weight: f64,
}

#[derive(Clone)]
struct ScoreOutcomeResult {
    outcomes: Vec<(i32, f64)>,
    average: f64,
}

#[derive(Clone)]
struct CutRankOption {
    rank: u8,
    card: Card,
    cards: Vec<Card>,
    weight: f64,
}

#[derive(Clone)]
struct DiscardCandidateGroup {
    key: String,
    discard: Vec<Card>,
    keep: Vec<Card>,
}

#[derive(Clone)]
struct PeggingOption {
    lead_rank: i8,
    own_pegging: i32,
    opponent_pegging: i32,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct CurrentHandOutcome {
    own_pegging: i32,
    opponent_pegging: i32,
    own_hand: i32,
    opponent_hand: i32,
}

#[derive(Default, Clone)]
struct WeightedCurrentHandOutcomes {
    entries: Vec<(CurrentHandOutcome, f64)>,
    indexes: HashMap<CurrentHandOutcome, usize>,
}

#[derive(Default, Clone)]
struct LeadCutAccumulator {
    total_weight: f64,
    base_outcomes: WeightedPairI32,
    current_hand_outcomes: WeightedCurrentHandOutcomes,
    own_hand_total: f64,
    opponent_hand_total: f64,
    own_pegging_total: f64,
    opponent_pegging_total: f64,
}

#[derive(Default, Clone)]
struct LeadEvaluation {
    total_weight: f64,
    win_probability_outcomes: WeightedPairU8,
    ordered_win_probability_total: f64,
    own_hand_total: f64,
    opponent_hand_total: f64,
    crib_total: f64,
    own_pegging_total: f64,
    opponent_pegging_total: f64,
}

#[derive(Default)]
struct DiscardMemo {
    adjusted_discards: HashMap<String, Vec<WeightedEntry>>,
    adjusted_keeps: HashMap<String, Vec<WeightedEntry>>,
    own_hand_score_outcomes: HashMap<String, ScoreOutcomeResult>,
    crib_score_outcomes: HashMap<String, ScoreOutcomeResult>,
    opponent_hand_score_outcomes: HashMap<String, Vec<(i32, f64)>>,
    pegging_options: HashMap<String, Vec<PeggingOption>>,
}

struct RuntimeTables {
    root: String,
    discard90: OnceLock<Model90DiscardTable>,
    discard91: OnceLock<Model91DiscardEvTable>,
    discard911: OnceLock<Model91DiscardEvTable>,
    discard_hist131: OnceLock<Model131DiscardHistogramTable>,
    discard_pairs132: OnceLock<Model132KeepPairTable>,
    corrections1322: OnceLock<Model1322CorrectionTable>,
    corrections1323: OnceLock<Result<Model1323CorrectionTable, String>>,
    corrections284: OnceLock<Result<Model1323CorrectionTable, String>>,
    policy_assets1323: OnceLock<Model1323PolicyAssets>,
    policy_assets20: OnceLock<Model1323PolicyAssets>,
    policy_assets201: OnceLock<Model1323PolicyAssets>,
    policy_assets202: OnceLock<Model1323PolicyAssets>,
    policy_assets203: OnceLock<Model1323PolicyAssets>,
    policy_assets204: OnceLock<Model1323PolicyAssets>,
    policy_assets205: OnceLock<Model1323PolicyAssets>,
    policy_assets284: OnceLock<Result<Vec<Model1323PolicyAssets>, String>>,
    unsegmented_assets284: OnceLock<Model1323PolicyAssets>,
    verified_board1323: OnceLock<Arc<BoardWinMatrix>>,
    beliefs91: OnceLock<Model91EmpiricalBeliefs>,
    decline_factors1322: OnceLock<Model1322DeclineFactors>,
    empirical: OnceLock<EmpiricalDiscardKeepTable>,
    pairwise: OnceLock<PairwiseTable>,
    board_matrix13215: OnceLock<Arc<BoardWinMatrix>>,
    pairwise14: OnceLock<PairwiseTable>,
    hold: OnceLock<Model13HoldTable>,
    crib_rank: OnceLock<CribRankDiscardTables>,
    crib_rank203: OnceLock<CribRankDiscardTables>,
    crib_ranks284: OnceLock<Result<crate::model284_crib_ranks::RankTable, String>>,
    crib_tripolicy14: OnceLock<CribTripolicyTable>,
    policy16: OnceLock<Option<PolicyArtifact>>,
    scorer163: OnceLock<Option<Model162ActionScorer>>,
}

static RUNTIME_TABLES: OnceLock<RuntimeTables> = OnceLock::new();
thread_local! {
    static MODEL91_WORKER_POLICIES: RefCell<HashMap<String, Model91Policy>> =
        RefCell::new(HashMap::new());
}
static MODEL16_POLICY_LOOKUPS: AtomicU64 = AtomicU64::new(0);
static MODEL16_POLICY_HITS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Model16PolicyStats {
    pub lookups: u64,
    pub hits: u64,
}

/// Ephemeral continuation outcomes for one Model 9.11 actor in one live
/// pegging hand. It stores no observation-to-action mapping and is cleared
/// when pegging ends. A later model turn can therefore reuse exact states
/// below the branch actually selected by the human opponent.
#[derive(Clone, Default)]
pub struct Model911HandCache {
    policy: Arc<Mutex<Option<Model911Policy>>>,
}

impl std::fmt::Debug for Model911HandCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let initialized = self
            .policy
            .lock()
            .map(|policy| policy.is_some())
            .unwrap_or(true);
        formatter
            .debug_struct("Model911HandCache")
            .field("initialized", &initialized)
            .finish()
    }
}

impl Model911HandCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&self) {
        let mut policy = self
            .policy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *policy = None;
    }

    fn with_policy<T>(
        &self,
        empirical: &Model91EmpiricalBeliefs,
        factors: Model1322DeclineFactors,
        use_policy: impl FnOnce(&Model911Policy) -> Result<T, String>,
    ) -> Result<T, String> {
        const ACTION_CACHE_LIMIT: usize = 0;
        const CONTINUATION_CACHE_LIMIT: usize = 1_000_000;

        let mut policy = self
            .policy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if policy.is_none() {
            *policy = Some(Model911Policy::new(
                Some(empirical.clone()),
                factors,
                ACTION_CACHE_LIMIT,
                CONTINUATION_CACHE_LIMIT,
            )?);
        }
        use_policy(
            policy
                .as_ref()
                .ok_or_else(|| "Model 9.11 hand cache was not initialized".to_string())?,
        )
    }
}

/// Ephemeral hidden-world analysis for one Model 13 actor in one pegging hand.
/// Later turns prune the possible opponent hands by the newly public cards,
/// then reweight that subset against the actor's current legal information.
#[derive(Clone, Default)]
pub struct Model13HandCache {
    opponent_worlds: Arc<Mutex<Option<Model13OpponentWorlds>>>,
    model1323: crate::model1323::HandCache,
}

impl std::fmt::Debug for Model13HandCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let worlds = self
            .opponent_worlds
            .lock()
            .map(|worlds| worlds.as_ref().map_or(0, |worlds| worlds.hands.len()))
            .unwrap_or_default();
        formatter
            .debug_struct("Model13HandCache")
            .field("opponent_worlds", &worlds)
            .field("model1323", &self.model1323)
            .finish()
    }
}

impl Model13HandCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&self) {
        self.model1323.clear();
        *self
            .opponent_worlds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

#[derive(Clone)]
struct Model13OpponentWorlds {
    opponent_table: [u8; 13],
    hands: Vec<[u8; 13]>,
}

impl Model13OpponentWorlds {
    fn prune_to_public_table(
        &self,
        current_table: [u8; 13],
        current_hand_size: u8,
    ) -> Option<Vec<[u8; 13]>> {
        let mut newly_public = [0_u8; 13];
        for rank in 0..13 {
            newly_public[rank] = current_table[rank].checked_sub(self.opponent_table[rank])?;
        }
        let newly_public_count = rank_count_total(&newly_public);
        let previous_size = self.hands.first().map(rank_count_total)?;
        if previous_size.checked_sub(newly_public_count)? != current_hand_size {
            return None;
        }
        Some(
            self.hands
                .iter()
                .filter_map(|hand| {
                    let mut remaining = *hand;
                    for rank in 0..13 {
                        remaining[rank] = remaining[rank].checked_sub(newly_public[rank])?;
                    }
                    Some(remaining)
                })
                .collect(),
        )
    }
}

/// A rank-level Model 16 policy result for offline compilers.  The input state
/// contains both players' cards so it can advance a simulated deal, but this
/// function deliberately constructs the decision view from the acting seat's
/// cards and public history only.  It therefore shares the live policy's
/// legal-information boundary instead of treating the state as
/// perfect-information.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Model16RankPolicyAction {
    pub action: RankPegAction,
    pub source: Model16PolicySource,
}

impl Model16PolicyStats {
    pub fn misses(self) -> u64 {
        self.lookups.saturating_sub(self.hits)
    }
}

pub fn model16_policy_stats() -> Model16PolicyStats {
    Model16PolicyStats {
        lookups: MODEL16_POLICY_LOOKUPS.load(Ordering::Relaxed),
        hits: MODEL16_POLICY_HITS.load(Ordering::Relaxed),
    }
}

pub fn reset_model16_policy_stats() {
    MODEL16_POLICY_LOOKUPS.store(0, Ordering::Relaxed);
    MODEL16_POLICY_HITS.store(0, Ordering::Relaxed);
}

#[derive(Clone)]
struct WeightedRankHand {
    ranks: [u8; 13],
    weight: f64,
}

#[derive(Clone, Default)]
struct PeggingOutcomeDistribution {
    outcomes: WeightedPairI32,
    total_weight: f64,
}

#[derive(Clone, Default)]
struct WeightedPairI32 {
    entries: Vec<((i32, i32), f64)>,
    indexes: HashMap<(i32, i32), usize>,
}

#[derive(Clone, Default)]
struct WeightedPairU8 {
    entries: Vec<((u8, u8), f64)>,
    indexes: HashMap<(u8, u8), usize>,
}

#[derive(Clone)]
struct PegSimulationState {
    hands: [[u8; 13]; 2],
    plays: Vec<u8>,
    count: u8,
    current: PlayerKey,
    go_player: Option<PlayerKey>,
    last_player: Option<PlayerKey>,
    perspective: PlayerKey,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct PegSimulationKey {
    hands: [u64; 2],
    plays: u64,
    count: u8,
    current: PlayerKey,
    go_player: Option<PlayerKey>,
    last_player: Option<PlayerKey>,
    perspective: PlayerKey,
}

#[cfg(test)]
#[derive(Clone)]
struct OptimalPegSimulationState {
    hands: [[u8; 13]; 2],
    plays: Vec<u8>,
    count: u8,
    current: PlayerKey,
    go_player: Option<PlayerKey>,
    last_player: Option<PlayerKey>,
    perspective: PlayerKey,
    scores: [i32; 2],
    root_scores: [i32; 2],
    perspective_role: Role,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct OptimalPegSimulationKey {
    hands: [u64; 2],
    plays: u64,
    count: u8,
    current: PlayerKey,
    go_player: Option<PlayerKey>,
    last_player: Option<PlayerKey>,
    perspective: PlayerKey,
    scores: [i32; 2],
    root_scores: [i32; 2],
    perspective_role: Role,
}

#[derive(Clone)]
struct CachedPegState {
    hands: [[u8; 13]; 2],
    plays: Vec<u8>,
    count: u8,
    current: PlayerKey,
    go_player: Option<PlayerKey>,
    last_player: Option<PlayerKey>,
    perspective: PlayerKey,
    scores: [i32; 2],
    perspective_role: Role,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct CachedPegStateKey {
    hands: [u64; 2],
    plays: u64,
    count: u8,
    current: PlayerKey,
    go_player: Option<PlayerKey>,
    last_player: Option<PlayerKey>,
    perspective: PlayerKey,
    scores: [i32; 2],
    perspective_role: Role,
}

#[derive(Clone, Copy)]
enum CachedPegEdge {
    Terminal([i32; 2]),
    State(usize),
}

#[derive(Clone)]
enum CachedPegNode {
    Terminal([i32; 2]),
    Forced(CachedPegEdge),
    Choices(Vec<CachedPegEdge>),
}

#[derive(Clone)]
struct CachedPegRecord {
    key: CachedPegStateKey,
    node: CachedPegNode,
}

#[derive(Default)]
struct OptimalPegAnalysis {
    nodes: Vec<CachedPegRecord>,
    indexes: HashMap<CachedPegStateKey, usize>,
}

#[derive(Clone, Default)]
struct WeightedScore {
    total: f64,
    weight: f64,
}

struct PostPeggingWinContext {
    perspective_role: Role,
    pone_is_perspective: bool,
    dealer_is_perspective: bool,
    pone_hand: Vec<(i32, f64)>,
    dealer_hand: Vec<(i32, f64)>,
    crib: Vec<(i32, f64)>,
    memo: HashMap<(i32, i32), f64>,
    board: BoardModel,
}

enum PeggingWinMode {
    HistoricPhase { board: BoardModel },
    KnownCards(PostPeggingWinContext),
}

struct PeggingWinEvaluator {
    perspective_role: Role,
    mode: PeggingWinMode,
}

pub fn parse_decision_input(input_text: &str) -> Result<DecisionInput, String> {
    let mut fields = HashMap::new();
    for part in input_text.split(';') {
        if part.is_empty() {
            continue;
        }
        let Some((key, value)) = part.split_once('=') else {
            return Err(format!("invalid decision input field: {}", part));
        };
        fields.insert(key, value);
    }
    let kind = match fields.get("kind").copied().unwrap_or("") {
        "discard" => DecisionKind::Discard,
        "peg" => DecisionKind::Peg,
        other => return Err(format!("unsupported decision kind: {}", other)),
    };
    let role = parse_role(fields.get("role").copied().unwrap_or(""))?;
    let ai_hand = parse_cards(fields.get("aiHand").copied().unwrap_or(""))?;
    Ok(DecisionInput {
        kind,
        model: match fields.get("model").copied().unwrap_or("") {
            "20.5.pegging" => MODEL_20_5_PEGGING,
            "20.5.pegging2" => MODEL_20_5_PEGGING2,
            "28.4" => MODEL_28_4,
            model => model,
        }.to_string(),
        player: parse_player(fields.get("player").copied().unwrap_or("ai"))?,
        role,
        hand_start_scores: match (fields.get("dealerStartScore"), fields.get("poneStartScore")) {
            (Some(d), Some(p)) => Some([parse_i32(d)?, parse_i32(p)?]),
            (None, None) => None,
            _ => return Err("both hand-start scores are required".into()),
        },
        model284_segment: None,
        use_model284_board: false,
        ai_score: parse_i32(fields.get("aiScore").copied().unwrap_or("0"))?,
        human_score: parse_i32(fields.get("humanScore").copied().unwrap_or("0"))?,
        ai_hand,
        ai_table: parse_cards(fields.get("aiTable").copied().unwrap_or(""))?,
        human_table: parse_cards(fields.get("humanTable").copied().unwrap_or(""))?,
        human_hand_count: parse_usize(fields.get("humanHandCount").copied().unwrap_or("0"))?,
        own_discards: parse_cards(fields.get("ownDiscards").copied().unwrap_or(""))?,
        turn_card: Card::new(parse_u8(fields.get("turnCard").copied().unwrap_or("0"))?)?,
        count: parse_u8(fields.get("count").copied().unwrap_or("0"))?,
        turn: parse_player(fields.get("turn").copied().unwrap_or("ai"))?,
        go_player: parse_optional_player(fields.get("go").copied().unwrap_or("-"))?,
        last_player: parse_optional_player(fields.get("last").copied().unwrap_or("-"))?,
        plays: parse_cards(fields.get("plays").copied().unwrap_or(""))?,
        public_history: parse_public_peg_history(fields.get("pegHistory").copied().unwrap_or(""))?,
        peg_lead: parse_optional_u8(fields.get("pegLead").copied().unwrap_or("-"))?,
        model16_policy_mode: parse_model16_policy_mode(
            fields.get("model16PolicyMode").copied().unwrap_or("argmax"),
        )?,
        model16_policy_sample: parse_u16(
            fields.get("model16PolicySample").copied().unwrap_or("0"),
        )?,
        decision_seed: fields
            .get("decisionSeed")
            .copied()
            .unwrap_or("0")
            .parse::<u64>()
            .map_err(|error| format!("invalid decision seed: {}", error))?,
    })
}

// Normalize execution only; callers retain their recorded model identity.
// Pegging keeps the 28.3 execution paths with optional segmented beliefs.
fn with_execution_model(input: &DecisionInput) -> Result<Option<DecisionInput>, String> {
    let baseline284 = input.model == MODEL_28_4 && input.kind == DecisionKind::Peg;
    let accelerated283 = input.kind == DecisionKind::Peg && input.model == MODEL_28_3
        && input.model284_segment.is_none()
        && std::env::var_os("CRIBBAGE_283_FAST_ASSET").is_some_and(|p| !p.is_empty());
    if !baseline284 && !accelerated283 {
        return Ok(None);
    }
    let mut accelerated = input.clone();
    accelerated.use_model284_board = baseline284;
    if baseline284 && crate::model284_beliefs::configured_manifest().is_some() {
        accelerated.model284_segment = Some(crate::model284_beliefs::segment(input.hand_start_scores)?);
        // Segmented beliefs use exact tables without the original opening book.
        accelerated.model = MODEL_28_3.into();
    } else {
        accelerated.model = MODEL_28_3_FAST.into();
    }
    Ok(Some(accelerated))
}

pub fn evaluate_decision(input: &DecisionInput, root: &str) -> Result<Decision, String> {
    evaluate_decision_with_caches(input, root, None, None)
}

pub fn evaluate_decision_with_model911_cache(
    input: &DecisionInput,
    root: &str,
    model911_cache: Option<&Model911HandCache>,
) -> Result<Decision, String> {
    evaluate_decision_with_caches(input, root, model911_cache, None)
}

pub fn evaluate_decision_with_caches(
    input: &DecisionInput,
    root: &str,
    model911_cache: Option<&Model911HandCache>,
    model13_cache: Option<&Model13HandCache>,
) -> Result<Decision, String> {
    validate_modern_pegging_input(input)?;
    let accelerated = with_execution_model(input)?;
    let input = accelerated.as_ref().unwrap_or(input);
    match input.kind {
        DecisionKind::Discard => recommend_discard(input, root),
        DecisionKind::Peg => recommend_peg(input, root, model911_cache, model13_cache),
    }
}

/// Evaluate a user's already-selected action against a supported Ace model.
pub fn review_decision(
    input: &DecisionInput,
    selected_card_ids: &[u8],
    root: &str,
) -> Result<DecisionReview, String> {
    validate_modern_pegging_input(input)?;
    let accelerated = with_execution_model(input)?;
    let input = accelerated.as_ref().unwrap_or(input);
    if input.kind == DecisionKind::Peg
        && input.player == PlayerKey::Ai
        && input.turn == PlayerKey::Ai
        && matches!(input.model.as_str(), MODEL_13_23 | MODEL_20_0 | MODEL_20_1 | MODEL_20_2 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2)
    {
        let (selected_card, legal) = selected_peg_for_review(input, selected_card_ids)?;
        if legal.len() > 1 {
            // Without a saved recommendation, value all ranks once and share
            // the posterior, policy caches, histograms, and counting evaluator.
            let tables = runtime_tables(root)?;
            let actions = model1323_observation(input).legal_actions();
            if matches!(input.model.as_str(), MODEL_28_3 | MODEL_28_3_FAST) && input.own_discards.len() == 2 {
                let values = score_block_counting::forecast(input, tables, &actions)?;
                return Ok(DecisionReview {
                    selected: values.select_action(input, selected_card)?,
                    recommended: values.select(input, &legal)?,
                });
            }
            let (forecasts, mut evaluator) = forecast_peg_review(input, tables, &actions)?;
            let selected = select_reviewed_peg(input, selected_card, &forecasts, &mut evaluator)?;
            let recommended = select_peg_model1323(input, &legal, &forecasts, &mut evaluator)?;
            return Ok(DecisionReview { selected, recommended });
        }
    }
    let selected = evaluate_selected_decision(input, selected_card_ids, root)?;
    let recommended = evaluate_decision(input, root)?;
    Ok(DecisionReview {
        selected,
        recommended,
    })
}

pub fn evaluate_selected_decision(
    input: &DecisionInput,
    selected_card_ids: &[u8],
    root: &str,
) -> Result<Decision, String> {
    validate_modern_pegging_input(input)?;
    let accelerated = with_execution_model(input)?;
    let input = accelerated.as_ref().unwrap_or(input);
    if input.model == MODEL_28_4 && input.kind == DecisionKind::Discard {
        return review_discard_model13(input, selected_card_ids, root);
    }
    if !matches!(input.model.as_str(), MODEL_13_0 | MODEL_13_215 | MODEL_13_23 | MODEL_20_0 | MODEL_20_1 | MODEL_20_2 | MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) {
        return Err("saved decision review currently supports Ace models only".to_string());
    }
    let selected = match input.kind {
        DecisionKind::Discard => review_discard_model13(input, selected_card_ids, root)?,
        DecisionKind::Peg => review_peg_model13(input, selected_card_ids, root)?,
    };
    Ok(selected)
}

pub(crate) fn validate_modern_pegging_input(input: &DecisionInput) -> Result<(), String> {
    if input.kind != DecisionKind::Peg
        || !matches!(input.model.as_str(), MODEL_20_3 | MODEL_20_4 | MODEL_20_5
            | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_28_4
            | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2)
    {
        return Ok(());
    }
    if input.own_discards.len() != 2 {
        return Err(format!("{} pegging requires two known own discards (ownDiscards); got {}",
            input.model, input.own_discards.len()));
    }
    if input.own_discards[0] == input.own_discards[1] {
        return Err("ownDiscards must contain two distinct cards".into());
    }
    if input.own_discards.iter().any(|card| {
        input.ai_hand.contains(card) || input.ai_table.contains(card)
            || input.human_table.contains(card) || *card == input.turn_card
    }) {
        return Err("ownDiscards overlap the known hand, played cards, or turn card".into());
    }
    Ok(())
}

fn is_supported_rust_model(model: &str) -> bool {
    if model == MODEL_28_4 { return true; }
    model == MODEL_9_0
        || model == MODEL_9_1
        || model == MODEL_9_11
        || model == MODEL_13_0
        || model == MODEL_13_1
        || model == MODEL_13_2
        || model == MODEL_13_21
        || model == MODEL_13_215
        || model == MODEL_13_22
        || model == MODEL_13_23
        || model == MODEL_14_3
        || model == MODEL_14_8
        || model == MODEL_14_8_1
        || model == MODEL_15_0
        || model == MODEL_15_1
        || model == MODEL_15_2
        || model == MODEL_16_0
        || model == MODEL_16_1
        || model == MODEL_16_3
        || model == MODEL_20_0
        || model == MODEL_20_1
        || model == MODEL_20_2
        || model == MODEL_20_3
        || model == MODEL_20_4
        || model == MODEL_20_5
        || model == MODEL_20_6
        || model == MODEL_20_7
        || model == MODEL_28_3
        || model == MODEL_28_3_FAST
        || model == MODEL_20_5_PEGGING
        || model == MODEL_20_5_PEGGING2
        || model == MYRMIDON_5
}

fn is_strength_model(input: &DecisionInput) -> bool {
    input.model == MODEL_15_0
        || input.model == MODEL_15_1
        || input.model == MODEL_15_2
        || input.model == MODEL_16_0
        || input.model == MODEL_16_1
        || input.model == MODEL_16_3
}

fn uses_joint_future_pegging(input: &DecisionInput) -> bool {
    input.model == MODEL_15_1
}

fn uses_exact_joint_future_pegging(input: &DecisionInput) -> bool {
    input.model == MODEL_15_2
        || input.model == MODEL_16_0
        || input.model == MODEL_16_1
        || input.model == MODEL_16_3
}

fn uses_ordered_current_hand_scoring(input: &DecisionInput) -> bool {
    input.model == MODEL_16_0 || input.model == MODEL_16_1 || input.model == MODEL_16_3
}

fn groups_equivalent_discard_candidates(input: &DecisionInput) -> bool {
    input.model == MODEL_14_8_1 || is_strength_model(input)
}

fn board_model_for_input(input: &DecisionInput) -> BoardModel {
    if uses_exact_joint_future_pegging(input) {
        BoardModel::exact_joint_pegging_without_early_heuristic()
    } else if uses_joint_future_pegging(input) {
        BoardModel::joint_pegging_without_early_heuristic()
    } else if is_strength_model(input) {
        BoardModel::without_early_heuristic()
    } else {
        BoardModel::new()
    }
}

pub fn decision_json(decision: &Decision) -> String {
    match decision {
        Decision::Discard {
            card_ids,
            best_lead,
            ..
        } => {
            let ids = card_ids
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            match best_lead {
                Some(lead) => format!("{{\"cardIds\":[{}],\"bestLead\":{}}}", ids, lead),
                None => format!("{{\"cardIds\":[{}],\"bestLead\":null}}", ids),
            }
        }
        Decision::Peg {
            action,
            card_id,
            ev,
            win_probability: _,
            ..
        } => {
            if action == "go" {
                return "{\"action\":\"go\"}".to_string();
            }
            let mut parts = vec![format!("\"action\":\"{}\"", action)];
            if let Some(id) = card_id {
                parts.push(format!("\"cardId\":{}", id));
            }
            if let Some(value) = ev {
                parts.push(format!("\"ev\":{}", round_ev(*value)));
            }
            format!("{{{}}}", parts.join(","))
        }
    }
}

fn recommend_discard(input: &DecisionInput, root: &str) -> Result<Decision, String> {
    if !is_supported_rust_model(&input.model) {
        return Err(format!(
            "unsupported model for Rust discard: {}",
            input.model
        ));
    }
    if input.player != PlayerKey::Ai {
        return Err("Rust shadow discard currently supports AI decisions only".to_string());
    }
    if input.ai_hand.len() != 6 {
        return Err(format!(
            "discard requires six AI cards, got {}",
            input.ai_hand.len()
        ));
    }
    if input.model == MODEL_28_4 {
        return recommend_discard_model284(input, runtime_tables(root)?, None);
    }
    if input.model == MODEL_13_0 {
        return recommend_discard_model13(input, root);
    }
    if input.model == MODEL_13_1 {
        return recommend_discard_model131(input, root);
    }
    if input.model == MODEL_13_2 {
        return recommend_discard_model132(input, root);
    }
    if input.model == MODEL_13_21 {
        return if model1321_uses_keep_pair_forecast(input.role) {
            recommend_discard_model132(input, root)
        } else {
            recommend_discard_model13(input, root)
        };
    }
    if input.model == MODEL_13_215 {
        return recommend_discard_model13215(input, root);
    }
    if input.model == MODEL_13_22 {
        return recommend_discard_model1322(input, root);
    }
    if matches!(input.model.as_str(), MODEL_13_23 | MODEL_20_0 | MODEL_20_1 | MODEL_20_2 | MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) {
        return recommend_discard_model1323(input, runtime_tables(root)?);
    }
    if input.model == MODEL_9_0 {
        return recommend_discard_model90(input, root);
    }
    if input.model == MODEL_9_1 {
        return recommend_discard_model91(input, root);
    }
    if input.model == MODEL_9_11 {
        return recommend_discard_model911(input, root);
    }
    if input.model == MYRMIDON_5 {
        let cards =
            crate::myrmidon::recommend_discard(&input.ai_hand, input.role, input.decision_seed)?;
        return Ok(Decision::Discard {
            card_ids: cards.to_vec(),
            best_lead: None,
            ev: None,
            win_probability: None,
        });
    }
    if input.model == MODEL_14_3 {
        return recommend_discard_model143(input, root);
    }
    let tables = runtime_tables(root)?;
    let empirical = tables.empirical()?;
    let pairwise = tables.pairwise()?;
    let mut seen_cards = [false; 52];
    for card in &input.ai_hand {
        seen_cards[card.id as usize] = true;
    }
    let deck: Vec<Card> = full_deck()
        .into_iter()
        .filter(|card| !seen_cards[card.id as usize])
        .collect();
    let role = input.role;
    let opponent_role = other_role(role);
    let next_role = other_role(role);
    let cut_options = cut_rank_options(&deck);
    let mut memo = DiscardMemo::default();
    let mut board = board_model_for_input(input);
    let ordered_current_hand_scoring = uses_ordered_current_hand_scoring(input);
    let mut recommended: Option<(Vec<Card>, CandidateEvaluation)> = None;
    let candidate_groups = empirical_discard_candidate_groups(
        &input.ai_hand,
        opponent_role,
        &cut_options,
        &deck,
        empirical,
        &mut memo,
        groups_equivalent_discard_candidates(input),
    );

    for group in candidate_groups {
        let Some(evaluation) = evaluate_discard_candidate(
            &input.ai_hand,
            &group.keep,
            &group.discard,
            role,
            opponent_role,
            next_role,
            empirical,
            pairwise,
            &cut_options,
            &deck,
            input.ai_score,
            input.human_score,
            ordered_current_hand_scoring,
            &mut memo,
            &mut board,
        ) else {
            continue;
        };
        let should_replace = match &recommended {
            None => true,
            Some((_, current)) => {
                evaluation.win_probability > current.win_probability
                    || (evaluation.win_probability == current.win_probability
                        && evaluation.total_ev > current.total_ev)
            }
        };
        if should_replace {
            recommended = Some((group.discard, evaluation));
        }
    }

    let Some((discard, evaluation)) = recommended else {
        return Err("no discard candidate evaluated".to_string());
    };
    Ok(Decision::Discard {
        card_ids: discard.iter().map(|card| card.id).collect(),
        best_lead: if evaluation.best_lead >= 0 {
            Some(evaluation.best_lead as u8)
        } else {
            None
        },
        ev: Some(evaluation.total_ev),
        win_probability: Some(evaluation.win_probability),
    })
}

fn recommend_peg(
    input: &DecisionInput,
    root: &str,
    model911_cache: Option<&Model911HandCache>,
    model13_cache: Option<&Model13HandCache>,
) -> Result<Decision, String> {
    if !is_supported_rust_model(&input.model) {
        return Err(format!(
            "unsupported model for Rust pegging: {}",
            input.model
        ));
    }
    if input.player != PlayerKey::Ai {
        return Err("Rust shadow pegging currently supports AI decisions only".to_string());
    }
    if input.turn != PlayerKey::Ai {
        return Err("Rust shadow pegging input is not an AI turn".to_string());
    }
    let legal: Vec<Card> = input
        .ai_hand
        .iter()
        .copied()
        .filter(|card| input.count + card.value <= 31)
        .collect();
    if legal.is_empty() {
        return Ok(Decision::Peg {
            action: "go".to_string(),
            card_id: None,
            ev: None,
            win_probability: None,
            model16_policy: None,
        });
    }
    if legal.len() == 1 {
        let card = legal[0];
        let mut plays = input.plays.clone();
        plays.push(card);
        return Ok(Decision::Peg {
            action: "play".to_string(),
            card_id: Some(card.id),
            ev: Some(score_count(&plays) as f64),
            win_probability: None,
            model16_policy: None,
        });
    }

    let tables = runtime_tables(root)?;
    if input.model == MODEL_9_0 || input.model == MODEL_9_1 {
        return recommend_peg_model91(input, &legal, tables);
    }
    if input.model == MODEL_9_11 {
        return recommend_peg_model911(input, &legal, tables, model911_cache);
    }
    if input.model == MODEL_13_22 {
        return recommend_peg_model1322(input, &legal, tables, model911_cache);
    }
    if matches!(input.model.as_str(), MODEL_13_23 | MODEL_20_0 | MODEL_20_1 | MODEL_20_2 | MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) {
        return recommend_peg_model1323(input, &legal, tables, model13_cache);
    }
    if input.model == MYRMIDON_5 {
        let card_id = crate::myrmidon::recommend_peg(&input.ai_hand, &input.plays, input.count)?;
        return Ok(Decision::Peg {
            action: "play".to_string(),
            card_id: Some(card_id),
            ev: None,
            win_probability: None,
            model16_policy: None,
        });
    }
    if input.model == MODEL_16_0 {
        return recommend_peg_model16(
            input,
            &legal,
            tables.policy16()?,
            Model16Fallback::Heuristic,
        );
    }
    if input.model == MODEL_16_1 {
        return recommend_peg_model16(
            input,
            &legal,
            tables.policy16()?,
            Model16Fallback::Model13(tables),
        );
    }
    if input.model == MODEL_16_3 {
        return recommend_peg_model163(input, &legal, tables.scorer163()?, tables);
    }
    if input.model == MODEL_13_0
        || input.model == MODEL_13_1
        || input.model == MODEL_13_2
        || input.model == MODEL_13_21
        || input.model == MODEL_13_215
    {
        return recommend_peg_model13(input, tables, model13_cache);
    }
    let hold = tables.hold()?;
    if !is_strength_model(input)
        && input.role == Role::Pone
        && input.count == 0
        && input.plays.is_empty()
        && input.ai_hand.len() == 4
    {
        if let Some(lead_rank) = input.peg_lead {
            if let Some(card) = legal.iter().copied().find(|card| card.rank == lead_rank) {
                let ev = exhaustive_pegging_play_ev(input, card, hold);
                return Ok(Decision::Peg {
                    action: "play".to_string(),
                    card_id: Some(card.id),
                    ev: Some(ev),
                    win_probability: None,
                    model16_policy: None,
                });
            }
        }
    }

    let opponent_role = other_role(input.role);
    let known_cards = known_cards_for_pegging(input);
    let available_ranks = remaining_rank_counts(&known_cards);
    let opponent_hands = opponent_rank_hands_for_engine(
        &available_ranks,
        input.human_hand_count as u8,
        &input.human_table,
        opponent_role,
        hold,
        true,
    );
    let mut evaluator = known_card_pegging_win_evaluator(input, hold);
    let mut best_card = legal[0];
    let mut best_score = f64::NEG_INFINITY;
    let mut best_decision: Option<(f64, f64)> = None;

    for card in &legal {
        let distribution = optimal_pegging_outcome_distribution_for_candidate(
            input,
            *card,
            &opponent_hands,
            &mut evaluator,
        );
        let win_probability =
            expected_win_probability_after_pegging(input, &distribution, &mut evaluator);
        let point_ev = pegging_distribution_point_ev(&distribution);
        let immediate = {
            let mut plays = input.plays.clone();
            plays.push(*card);
            score_count(&plays) as f64
        };
        let key = [win_probability, immediate, (card.rank + 1) as f64];
        let best_key = [
            best_score,
            {
                let mut plays = input.plays.clone();
                plays.push(best_card);
                score_count(&plays) as f64
            },
            (best_card.rank + 1) as f64,
        ];
        if compare_tuple(&key, &best_key) > 0 {
            best_score = win_probability;
            best_card = *card;
            best_decision = Some((point_ev, win_probability));
        }
    }

    let (ev, win_probability) = best_decision.unwrap_or_else(|| {
        let distribution = optimal_pegging_outcome_distribution_for_candidate(
            input,
            best_card,
            &opponent_hands,
            &mut evaluator,
        );
        (
            pegging_distribution_point_ev(&distribution),
            expected_win_probability_after_pegging(input, &distribution, &mut evaluator),
        )
    });
    Ok(Decision::Peg {
        action: "play".to_string(),
        card_id: Some(best_card.id),
        ev: Some(ev),
        win_probability: Some(win_probability),
        model16_policy: None,
    })
}

enum Model16Fallback<'a> {
    Heuristic,
    Model13(&'a RuntimeTables),
}

fn recommend_peg_model16(
    input: &DecisionInput,
    legal: &[Card],
    policy: Option<&PolicyArtifact>,
    fallback: Model16Fallback<'_>,
) -> Result<Decision, String> {
    let key = model16_policy_key(input)?;
    let expected_mask = key.expected_legal_mask();
    let actual_mask = legal
        .iter()
        .fold(0_u16, |mask, card| mask | (1 << card.rank));
    if actual_mask != expected_mask {
        return Err(format!(
            "model16 policy key legal mask {:#x} does not match cards {:#x}",
            expected_mask, actual_mask
        ));
    }

    MODEL16_POLICY_LOOKUPS.fetch_add(1, Ordering::Relaxed);
    let policy_entry = if input.model16_policy_mode == Model16PolicyMode::Fallback {
        None
    } else {
        policy.and_then(|artifact| artifact.lookup(&key))
    };
    if policy_entry.is_some() {
        MODEL16_POLICY_HITS.fetch_add(1, Ordering::Relaxed);
    }
    let available_ranks = remaining_rank_counts(&known_cards_for_pegging(input));
    let selected = match (policy_entry, input.model16_policy_mode) {
        (Some(entry), Model16PolicyMode::Sample) => {
            sample_model16_policy_card(legal, &entry.weights, input.model16_policy_sample)?
        }
        (Some(entry), _) => {
            select_model16_argmax_or_fallback(input, legal, Some(&entry.weights), &available_ranks)?
        }
        (None, _) => match fallback {
            Model16Fallback::Heuristic => {
                select_model16_argmax_or_fallback(input, legal, None, &available_ranks)?
            }
            Model16Fallback::Model13(tables) => {
                // Do not merely borrow Model 13's pegging helper with a 16.1
                // input: its scoring configuration is model-specific. Clone
                // the same observable state and explicitly invoke frozen 13.0
                // so every policy miss is exactly a Model 13 decision.
                let mut model13_input = input.clone();
                model13_input.model = MODEL_13_0.to_string();
                let mut decision = recommend_peg_model13(&model13_input, tables, None)?;
                if let Decision::Peg { model16_policy, .. } = &mut decision {
                    *model16_policy = Some(Model16PolicyDecision {
                        source: Model16PolicySource::Fallback,
                        confidence: None,
                        selected_weight: None,
                    });
                }
                return Ok(decision);
            }
        },
    };
    let model16_policy = Some(Model16PolicyDecision {
        source: if policy_entry.is_some() {
            Model16PolicySource::Learned
        } else {
            Model16PolicySource::Fallback
        },
        confidence: policy_entry.map(|entry| entry.confidence),
        selected_weight: policy_entry.map(|entry| entry.weights[selected.rank as usize]),
    });

    Ok(Decision::Peg {
        action: "play".to_string(),
        card_id: Some(selected.id),
        // Policy probability and the tactical backoff score are not EV or WP.
        ev: None,
        win_probability: None,
        model16_policy,
    })
}

/// Model 16.3 is scorer-only: it uses compact public-information action
/// advantages directly and falls back to frozen Model 13 only when there is
/// no scorer evidence (or an evaluation explicitly requests fallback-only).
fn recommend_peg_model163(
    input: &DecisionInput,
    legal: &[Card],
    scorer: Option<&Model162ActionScorer>,
    tables: &RuntimeTables,
) -> Result<Decision, String> {
    let key = model163_scorer_key(input)?;
    let expected_mask = key.expected_legal_mask();
    let actual_mask = legal
        .iter()
        .fold(0_u16, |mask, card| mask | (1 << card.rank));
    if actual_mask != expected_mask {
        return Err(format!(
            "model16.3 scorer key legal mask {:#x} does not match cards {:#x}",
            expected_mask, actual_mask
        ));
    }

    MODEL16_POLICY_LOOKUPS.fetch_add(1, Ordering::Relaxed);
    let available_ranks = remaining_rank_counts(&known_cards_for_pegging(input));
    if input.model16_policy_mode != Model16PolicyMode::Fallback {
        if let Some(scorer) = scorer {
            let advantages = scorer.action_advantages(&key)?;
            if let Some(selected) =
                select_model162_scorer_action(input, legal, &advantages, &available_ranks)?
            {
                return Ok(Decision::Peg {
                    action: "play".to_string(),
                    card_id: Some(selected.id),
                    ev: None,
                    win_probability: None,
                    model16_policy: Some(Model16PolicyDecision {
                        source: Model16PolicySource::Scorer,
                        confidence: None,
                        selected_weight: None,
                    }),
                });
            }
        }
    }

    let mut model13_input = input.clone();
    model13_input.model = MODEL_13_0.to_string();
    let mut decision = recommend_peg_model13(&model13_input, tables, None)?;
    if let Decision::Peg { model16_policy, .. } = &mut decision {
        *model16_policy = Some(Model16PolicyDecision {
            source: Model16PolicySource::Fallback,
            confidence: None,
            selected_weight: None,
        });
    }
    Ok(decision)
}

fn select_model162_scorer_action(
    input: &DecisionInput,
    legal: &[Card],
    advantages: &[Option<i32>; 14],
    available_ranks: &[u8; 13],
) -> Result<Option<Card>, String> {
    let mut candidates = legal
        .iter()
        .copied()
        .filter_map(|card| advantages[card.rank as usize].map(|advantage| (card, advantage)))
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Ok(None);
    }
    candidates.sort_by(|(left, left_advantage), (right, right_advantage)| {
        left_advantage
            .cmp(right_advantage)
            .then_with(|| {
                compare_model16_heuristic(
                    model16_heuristic_key(input, *left, available_ranks),
                    model16_heuristic_key(input, *right, available_ranks),
                )
            })
            .then_with(|| right.id.cmp(&left.id))
    });
    Ok(candidates.last().map(|(card, _)| *card))
}

/// Select the exact currently deployed Model 16 action for a rank-level
/// simulator.  `RankPegState` necessarily contains both private hands so the
/// simulator can advance the deal; this adapter exposes only the acting
/// player's cards, scores, and public history to `recommend_peg_model16`.
///
/// Keeping this adapter inside the engine is intentional: offline asset
/// generation must not duplicate a subtly different policy/fallback chooser.
pub fn model16_policy_action_from_rank_state(
    state: &RankPegState,
    actor: PegSeat,
    policy: Option<&PolicyArtifact>,
) -> Result<Model16RankPolicyAction, String> {
    if state.complete || state.winner.is_some() {
        return Err("cannot select a Model 16 action for a completed pegging state".to_string());
    }
    if state.current != actor {
        return Err("Model 16 policy actor does not match the current pegging seat".to_string());
    }
    let legal_actions = state.legal_actions();
    if legal_actions == [RankPegAction::Go] {
        return Ok(Model16RankPolicyAction {
            action: RankPegAction::Go,
            source: Model16PolicySource::Fallback,
        });
    }

    let mut own_played = [0_u8; 13];
    let mut opponent_played = [0_u8; 13];
    for event in &state.history {
        let RankPegEvent::Play { seat, rank } = *event else {
            continue;
        };
        let played = if seat == actor {
            &mut own_played
        } else {
            &mut opponent_played
        };
        played[rank as usize] = played[rank as usize].saturating_add(1);
    }
    let relative_player = |seat: PegSeat| {
        if seat == actor {
            PlayerKey::Ai
        } else {
            PlayerKey::Human
        }
    };
    let input = DecisionInput {
        kind: DecisionKind::Peg,
        model: MODEL_16_0.to_string(),
        player: PlayerKey::Ai,
        role: if actor == state.dealer {
            Role::Dealer
        } else {
            Role::Pone
        },
        hand_start_scores: None,
        model284_segment: None,
        use_model284_board: false,
        ai_score: state.scores[actor.index()],
        human_score: state.scores[actor.other().index()],
        ai_hand: cards_for_rank_counts_for_scoring(&state.hands[actor.index()]),
        ai_table: cards_for_rank_counts_for_scoring(&own_played),
        human_table: cards_for_rank_counts_for_scoring(&opponent_played),
        human_hand_count: rank_count_total(&state.hands[actor.other().index()]) as usize,
        own_discards: cards_for_rank_counts_for_scoring(&state.own_discards[actor.index()]),
        turn_card: peg_card_for_rank(state.turn_rank),
        count: state.count,
        turn: PlayerKey::Ai,
        go_player: state.go_player.map(relative_player),
        last_player: state.last_player.map(relative_player),
        plays: state.plays.iter().copied().map(peg_card_for_rank).collect(),
        public_history: state.information_set(actor)?.history()?,
        peg_lead: None,
        model16_policy_mode: Model16PolicyMode::Argmax,
        model16_policy_sample: 0,
        decision_seed: 0,
    };
    let legal = input
        .ai_hand
        .iter()
        .copied()
        .filter(|card| input.count + card.value <= 31)
        .collect::<Vec<_>>();
    let decision = recommend_peg_model16(&input, &legal, policy, Model16Fallback::Heuristic)?;
    match decision {
        Decision::Peg {
            action,
            card_id: Some(card_id),
            model16_policy: Some(policy_decision),
            ..
        } if action == "play" => Ok(Model16RankPolicyAction {
            action: RankPegAction::Play(
                Card::new(card_id)
                    .map_err(|error| format!("Model 16 policy returned invalid card: {}", error))?
                    .rank,
            ),
            source: policy_decision.source,
        }),
        Decision::Peg { action, .. } => Err(format!(
            "Model 16 policy returned unexpected rank-state action {}",
            action
        )),
        Decision::Discard { .. } => {
            Err("Model 16 policy returned a discard during pegging".to_string())
        }
    }
}

fn select_model16_argmax_or_fallback(
    input: &DecisionInput,
    legal: &[Card],
    weights: Option<&[u16; 14]>,
    available_ranks: &[u8; 13],
) -> Result<Card, String> {
    legal
        .iter()
        .copied()
        .max_by(|left, right| {
            let left_weight = weights.map_or(0, |values| values[left.rank as usize]);
            let right_weight = weights.map_or(0, |values| values[right.rank as usize]);
            left_weight
                .cmp(&right_weight)
                .then_with(|| {
                    compare_model16_heuristic(
                        model16_heuristic_key(input, *left, available_ranks),
                        model16_heuristic_key(input, *right, available_ranks),
                    )
                })
                // Cards of the same rank are strategically identical. Pick
                // the lowest id so suit/order cannot make play nondeterministic.
                .then_with(|| right.id.cmp(&left.id))
        })
        .ok_or_else(|| "model16 received no legal pegging cards".to_string())
}

fn sample_model16_policy_card(
    legal: &[Card],
    weights: &[u16; 14],
    sample: u16,
) -> Result<Card, String> {
    let target = u32::from(sample) % crate::policy::POLICY_WEIGHT_TOTAL;
    let mut cumulative = 0_u32;
    let mut last_legal = None;
    for (rank, weight) in weights.iter().copied().enumerate().take(13) {
        let Some(card) = legal
            .iter()
            .copied()
            .filter(|card| card.rank as usize == rank)
            .min_by_key(|card| card.id)
        else {
            continue;
        };
        last_legal = Some(card);
        cumulative += u32::from(weight);
        if target < cumulative {
            return Ok(card);
        }
    }
    last_legal.ok_or_else(|| "model16 sampled policy has no legal card".to_string())
}

fn model16_policy_key(input: &DecisionInput) -> Result<PolicyInformationSetKey, String> {
    let own_hand = rank_counts(&input.ai_hand);
    let own_played = rank_counts(&input.ai_table);
    let opponent_played = rank_counts(&input.human_table);
    let current_series = input.plays.iter().map(|card| card.rank).collect::<Vec<_>>();
    PolicyInformationSetKey::from_rank_observation(PolicyRankObservation {
        role: input.role,
        my_score: input.ai_score,
        opponent_score: input.human_score,
        own_hand: &own_hand,
        own_played: &own_played,
        opponent_played: &opponent_played,
        current_series: &current_series,
        count: input.count,
        go_player: model16_policy_actor(input.go_player),
        last_player: model16_policy_actor(input.last_player),
    })
}

fn model163_scorer_key(input: &DecisionInput) -> Result<PegInformationSetKey, String> {
    PegInformationSetKey::from_observation(PegObservation {
        role: input.role,
        my_score: input.ai_score,
        opponent_score: input.human_score,
        own_hand: &input.ai_hand,
        own_discards: &input.own_discards,
        turn_card: input.turn_card,
        count: input.count,
        current: InfoActor::SelfPlayer,
        go_player: model16_policy_actor(input.go_player),
        last_player: model16_policy_actor(input.last_player),
        history: &input.public_history,
    })
}

fn model16_policy_actor(player: Option<PlayerKey>) -> Option<InfoActor> {
    player.map(|player| match player {
        PlayerKey::Ai => InfoActor::SelfPlayer,
        PlayerKey::Human => InfoActor::Opponent,
    })
}

fn model16_heuristic_key(
    input: &DecisionInput,
    card: Card,
    available_ranks: &[u8; 13],
) -> [f64; 7] {
    let mut plays = input.plays.clone();
    plays.push(card);
    let immediate = f64::from(score_count(&plays));
    let count_after = input.count + card.value;
    let wins_now = f64::from(input.ai_score + immediate as i32 >= 121);
    let mut reply_weight = 0.0;
    let mut reply_point_total = 0.0;
    let mut max_reply: f64 = 0.0;
    let mut winning_reply_weight = 0.0;
    if count_after < 31 {
        for (rank, copies) in available_ranks.iter().copied().enumerate() {
            if copies == 0 {
                continue;
            }
            let reply = peg_card_for_rank(rank as u8);
            if count_after + reply.value > 31 {
                continue;
            }
            plays.push(reply);
            let reply_points = f64::from(score_count(&plays));
            plays.pop();
            let weight = f64::from(copies);
            reply_weight += weight;
            reply_point_total += weight * reply_points;
            max_reply = max_reply.max(reply_points);
            if input.human_score + reply_points as i32 >= 121 {
                winning_reply_weight += weight;
            }
        }
    }
    let expected_reply = if reply_weight > 0.0 {
        reply_point_total / reply_weight
    } else {
        0.0
    };
    let winning_reply_rate = if reply_weight > 0.0 {
        winning_reply_weight / reply_weight
    } else {
        0.0
    };
    let immediate_weight = if input.ai_score >= 117 { 12.0 } else { 6.0 };
    let reply_penalty = if input.human_score >= 117 { 12.0 } else { 4.0 };
    let tactical = immediate * immediate_weight - max_reply * reply_penalty - expected_reply;
    [
        wins_now,
        -winning_reply_rate,
        tactical,
        immediate,
        -max_reply,
        -expected_reply,
        f64::from(card.rank + 1),
    ]
}

fn compare_model16_heuristic(left: [f64; 7], right: [f64; 7]) -> std::cmp::Ordering {
    for (left_value, right_value) in left.into_iter().zip(right) {
        let ordering = left_value.total_cmp(&right_value);
        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
    }
    std::cmp::Ordering::Equal
}

fn recommend_discard_model90(input: &DecisionInput, root: &str) -> Result<Decision, String> {
    let table = runtime_tables(root)?.discard90()?;
    let six = rank_counts(&input.ai_hand);
    let mut deck = full_deck();
    deck.retain(|card| !input.ai_hand.iter().any(|held| held.id == card.id));
    let mut recommended: Option<(Vec<Card>, f64, Option<u8>)> = None;
    for discard_indices in crate::cards::combinations_indices(input.ai_hand.len(), 2) {
        let discard = discard_indices
            .iter()
            .map(|index| input.ai_hand[*index])
            .collect::<Vec<_>>();
        let keep = input
            .ai_hand
            .iter()
            .enumerate()
            .filter_map(|(index, card)| (!discard_indices.contains(&index)).then_some(*card))
            .collect::<Vec<_>>();
        let hand_ev = deck
            .iter()
            .map(|cut| f64::from(score_hand(&keep, *cut, false)))
            .sum::<f64>()
            / deck.len() as f64;
        let crib_ev = model91_schell_crib_ev(&input.ai_hand, &discard, input.role)?;
        let pegging = table
            .get(&six, &rank_counts(&discard), input.role)
            .ok_or_else(|| "historical Model 9.0 discard row is missing".to_string())?;
        let total_ev = hand_ev
            + match input.role {
                Role::Dealer => crib_ev,
                Role::Pone => -crib_ev,
            }
            + pegging.my_ev
            - pegging.opponent_ev;
        if recommended
            .as_ref()
            .is_none_or(|(_, current_ev, _)| total_ev > *current_ev)
        {
            recommended = Some((discard, total_ev, pegging.best_lead));
        }
    }
    let (discard, total_ev, _historical_best_lead) = recommended
        .ok_or_else(|| "no historical Model 9.0 discard candidate evaluated".to_string())?;
    Ok(Decision::Discard {
        card_ids: discard.iter().map(|card| card.id).collect(),
        // The cut is not known until after both discards. Recompute the lead
        // from the complete legal Model 9.x observation at pegging time.
        best_lead: None,
        ev: Some(total_ev),
        win_probability: None,
    })
}

fn recommend_discard_model91(input: &DecisionInput, root: &str) -> Result<Decision, String> {
    let table = runtime_tables(root)?.discard91()?;
    recommend_discard_model9_ev(input, table, "Model 9.1")
}

fn recommend_discard_model911(input: &DecisionInput, root: &str) -> Result<Decision, String> {
    let table = runtime_tables(root)?.discard911()?;
    recommend_discard_model9_ev(input, table, "Model 9.11")
}

fn recommend_discard_model1322(input: &DecisionInput, root: &str) -> Result<Decision, String> {
    let table = runtime_tables(root)?.corrections1322()?;
    let six = rank_counts(&input.ai_hand);
    let mut deck = full_deck();
    deck.retain(|card| !input.ai_hand.iter().any(|held| held.id == card.id));
    let mut recommended: Option<(Vec<Card>, f64)> = None;
    for discard_indices in crate::cards::combinations_indices(input.ai_hand.len(), 2) {
        let discard = discard_indices
            .iter()
            .map(|index| input.ai_hand[*index])
            .collect::<Vec<_>>();
        let keep = input
            .ai_hand
            .iter()
            .enumerate()
            .filter_map(|(index, card)| (!discard_indices.contains(&index)).then_some(*card))
            .collect::<Vec<_>>();
        let hand_ev = deck
            .iter()
            .map(|cut| f64::from(score_hand(&keep, *cut, false)))
            .sum::<f64>()
            / deck.len() as f64;
        let crib_ev = model91_schell_crib_ev(&input.ai_hand, &discard, input.role)?;
        let pegging = table
            .record_for(&six, &rank_counts(&discard), input.role)
            .ok_or_else(|| "Model 13.22 correction row is missing".to_string())?;
        let net_pegging = (pegging.my_weighted_points as f64
            - pegging.opponent_weighted_points as f64)
            / pegging.total_weight as f64;
        let total_ev = hand_ev
            + match input.role {
                Role::Dealer => crib_ev,
                Role::Pone => -crib_ev,
            }
            + net_pegging;
        if recommended
            .as_ref()
            .is_none_or(|(_, current_ev)| total_ev > *current_ev)
        {
            recommended = Some((discard, total_ev));
        }
    }
    let (discard, total_ev) =
        recommended.ok_or_else(|| "no Model 13.22 discard candidate evaluated".to_string())?;
    Ok(Decision::Discard {
        card_ids: discard.iter().map(|card| card.id).collect(),
        best_lead: None,
        ev: Some(total_ev),
        win_probability: None,
    })
}

fn recommend_discard_model9_ev(
    input: &DecisionInput,
    table: &Model91DiscardEvTable,
    model_label: &str,
) -> Result<Decision, String> {
    let six = rank_counts(&input.ai_hand);
    let mut deck = full_deck();
    deck.retain(|card| !input.ai_hand.iter().any(|held| held.id == card.id));
    let mut recommended: Option<(Vec<Card>, f64, Option<u8>)> = None;
    for discard_indices in crate::cards::combinations_indices(input.ai_hand.len(), 2) {
        let discard = discard_indices
            .iter()
            .map(|index| input.ai_hand[*index])
            .collect::<Vec<_>>();
        let keep = input
            .ai_hand
            .iter()
            .enumerate()
            .filter_map(|(index, card)| (!discard_indices.contains(&index)).then_some(*card))
            .collect::<Vec<_>>();
        let hand_ev = deck
            .iter()
            .map(|cut| f64::from(score_hand(&keep, *cut, false)))
            .sum::<f64>()
            / deck.len() as f64;
        let crib_ev = model91_schell_crib_ev(&input.ai_hand, &discard, input.role)?;
        // This row was built by removing all six visible cards, exactly
        // reweighting every compatible opponent four-card keep, and summing
        // the observation-only pair outcomes. Runtime is therefore the
        // requested direct lookup rather than a scan of opponent keeps.
        let pegging = table
            .record_for(&six, &rank_counts(&discard), input.role)
            .ok_or_else(|| format!("{model_label} discard EV row is missing"))?;
        let total_ev = hand_ev
            + match input.role {
                Role::Dealer => crib_ev,
                Role::Pone => -crib_ev,
            }
            + (f64::from(pegging.my_weighted_points) - f64::from(pegging.opponent_weighted_points))
                / f64::from(pegging.total_weight);
        if recommended
            .as_ref()
            .is_none_or(|(_, current_ev, _)| total_ev > *current_ev)
        {
            recommended = Some((discard, total_ev, pegging.best_lead));
        }
    }
    let (discard, total_ev, _precomputed_best_lead) =
        recommended.ok_or_else(|| format!("no {model_label} discard candidate evaluated"))?;
    Ok(Decision::Discard {
        card_ids: discard.iter().map(|card| card.id).collect(),
        // The cut is not known until after both discards. Recompute the lead
        // from the complete legal Model 9.x observation at pegging time.
        best_lead: None,
        ev: Some(total_ev),
        win_probability: None,
    })
}

fn recommend_peg_model91(
    input: &DecisionInput,
    legal: &[Card],
    tables: &RuntimeTables,
) -> Result<Decision, String> {
    let relative_actor = |player: PlayerKey| {
        if player == PlayerKey::Ai {
            Model91Actor::SelfPlayer
        } else {
            Model91Actor::Opponent
        }
    };
    let current_series = input.plays.iter().map(|card| card.rank).collect::<Vec<_>>();
    let observation = Model91Observation::from_public_state(
        input.role,
        rank_counts(&input.ai_hand),
        rank_counts(&input.ai_table),
        rank_counts(&input.human_table),
        rank_counts(&input.own_discards),
        Some(input.turn_card.rank),
        &current_series,
        input.count,
        input.go_player.map(relative_actor),
        input.last_player.map(relative_actor),
    )?;
    let choice = tables.with_policy91(|policy| policy.choose_action_with_net_ev(&observation))?;
    let rank = match choice.action {
        RankPegAction::Play(rank) => rank,
        RankPegAction::Go => {
            return Err("Model 9.1 policy returned go when legal cards exist".to_string())
        }
    };
    let card = legal
        .iter()
        .copied()
        .find(|card| card.rank == rank)
        .ok_or_else(|| "Model 9.1 policy selected an unavailable rank".to_string())?;
    Ok(Decision::Peg {
        action: "play".to_string(),
        card_id: Some(card.id),
        ev: choice.net_ev,
        win_probability: None,
        model16_policy: None,
    })
}

fn recommend_peg_model911(
    input: &DecisionInput,
    legal: &[Card],
    tables: &RuntimeTables,
    hand_cache: Option<&Model911HandCache>,
) -> Result<Decision, String> {
    let relative_actor = |player: PlayerKey| {
        if player == PlayerKey::Ai {
            InfoActor::SelfPlayer
        } else {
            InfoActor::Opponent
        }
    };
    let observation = Model132Observation {
        role: input.role,
        my_score: input.ai_score,
        opponent_score: input.human_score,
        own_remaining: rank_counts(&input.ai_hand),
        own_played: rank_counts(&input.ai_table),
        opponent_played: rank_counts(&input.human_table),
        own_discards: rank_counts(&input.own_discards),
        turn_rank: input.turn_card.rank,
        current_series: input.plays.iter().map(|card| card.rank).collect(),
        count: input.count,
        go_player: input.go_player.map(relative_actor),
        last_player: input.last_player.map(relative_actor),
        public_history: input.public_history.clone(),
    };
    let choice = tables.with_policy911(hand_cache, |policy| {
        policy.choose_action_with_net_ev(&observation)
    })?;
    let rank = match choice.action {
        RankPegAction::Play(rank) => rank,
        RankPegAction::Go => {
            return Err("Model 9.11 policy returned go when legal cards exist".to_string())
        }
    };
    let card = legal
        .iter()
        .copied()
        .find(|card| card.rank == rank)
        .ok_or_else(|| "Model 9.11 policy selected an unavailable rank".to_string())?;
    Ok(Decision::Peg {
        action: "play".to_string(),
        card_id: Some(card.id),
        ev: choice.net_ev,
        win_probability: None,
        model16_policy: None,
    })
}

fn recommend_peg_model1322(
    input: &DecisionInput,
    legal: &[Card],
    tables: &RuntimeTables,
    hand_cache: Option<&Model911HandCache>,
) -> Result<Decision, String> {
    let is_opening_lead = input.role == Role::Pone
        && input.ai_table.is_empty()
        && input.human_table.is_empty()
        && input.plays.is_empty();
    if is_opening_lead {
        let mut six = rank_counts(&input.ai_hand);
        let discard = rank_counts(&input.own_discards);
        for rank in 0..13 {
            six[rank] = six[rank]
                .checked_add(discard[rank])
                .ok_or_else(|| "Model 13.22 opening hand rank count overflow".to_string())?;
        }
        if rank_count_total(&six) != 6 || rank_count_total(&discard) != 2 {
            return Err(
                "Model 13.22 opening lead requires four kept cards and two own discards"
                    .to_string(),
            );
        }
        let rank = tables
            .corrections1322()?
            .pone_lead_for(&six, &discard, input.turn_card.rank)
            .ok_or_else(|| "Model 13.22 opening lead row is missing".to_string())?;
        let card = legal
            .iter()
            .copied()
            .find(|card| card.rank == rank)
            .ok_or_else(|| "Model 13.22 opening lead selected an unavailable rank".to_string())?;
        return Ok(Decision::Peg {
            action: "play".to_string(),
            card_id: Some(card.id),
            ev: None,
            win_probability: None,
            model16_policy: None,
        });
    }
    recommend_peg_model911(input, legal, tables, hand_cache)
}

#[derive(Clone)]
struct Model13PeggingOption {
    my_ev: f64,
    opponent_ev: f64,
    best_lead: i8,
    hist: WeightedPairI32,
    total_weight: f64,
}

fn recommend_discard_model13(input: &DecisionInput, root: &str) -> Result<Decision, String> {
    let tables = runtime_tables(root)?;
    recommend_discard_model13_with_board(input, tables, BoardModel::new(), false)
}

fn recommend_discard_model13215(input: &DecisionInput, root: &str) -> Result<Decision, String> {
    let tables = runtime_tables(root)?;
    let board = BoardModel::from_board_matrix(Arc::clone(tables.board_matrix13215()?));
    recommend_discard_model13_with_board(input, tables, board, true)
}

fn recommend_discard_model1323(
    input: &DecisionInput,
    tables: &RuntimeTables,
) -> Result<Decision, String> {
    let histogram = tables.corrections1323()?;
    let mut board = BoardModel::from_board_matrix(Arc::clone(tables.board_for_model1323(input)?));
    let crib_rank = tables.crib_for_model(input)?;
    let show = model20_discard_context(input, tables)?;
    recommend_discard_model1323_with_assets(
        input,
        histogram,
        crib_rank,
        &mut board,
        None,
        show.as_ref(),
    )
}

fn recommend_discard_model284(
    input: &DecisionInput,
    tables: &RuntimeTables,
    selected_card_ids: Option<&[u8]>,
) -> Result<Decision, String> {
    let histogram = tables.corrections284()?;
    let mut board = BoardModel::from_board_matrix(Arc::clone(tables.board_for_model1323(input)?));
    let show = model20_discard_context(input, tables)?;
    recommend_discard_model1323_with_assets(
        input, histogram, tables.crib_for_model(input)?, &mut board,
        selected_card_ids, show.as_ref(),
    )
}

struct Model20DiscardContext<'a> {
    depleted_cribs: Option<Vec<crate::model203_crib::DiscardCribCut<'a>>>,
    opponent_hands: Vec<Vec<(i32, f64)>>,
    suit_rates: &'a crate::model20_discards::SuitedDiscardRates,
}

struct Model20ShowOutcomes<'a> {
    opponent_hands: &'a [Vec<(i32, f64)>],
    cribs: Vec<Vec<(i32, f64)>>,
}

fn model20_discard_context<'a>(
    input: &DecisionInput,
    tables: &'a RuntimeTables,
) -> Result<Option<Model20DiscardContext<'a>>, String> {
    model20_discard_context_with_scores(input, tables, |ranks, cut| {
        if matches!(input.model.as_str(), MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_28_4 | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) {
            crate::cards::score_four_rank_counts(ranks, cut.rank) as i32
        } else {
            score_hand_rank_only(&cards_for_rank_counts_for_scoring(ranks), cut) as i32
        }
    })
}

fn model20_discard_context_with_scores<'a>(
    input: &DecisionInput,
    tables: &'a RuntimeTables,
    rank_score: impl Fn(&[u8; 13], Card) -> i32,
) -> Result<Option<Model20DiscardContext<'a>>, String> {
    if !matches!(input.model.as_str(), MODEL_20_0 | MODEL_20_1 | MODEL_20_2 | MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_28_4 | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) {
        return Ok(None);
    }
    let policy = tables.pegging_policy_assets(input)?;
    let opponent_role = other_role(input.role);
    let suit_rates = policy.suited_discard_rates(opponent_role)?;
    let crib_table = if input.model == MODEL_28_4 {
        let ranks = tables.crib_ranks284.get_or_init(|| {
            crate::model284_crib_ranks::RankTable::load(&tables.asset_path(crate::model284_crib_ranks::NAME))
        }).as_ref().map_err(Clone::clone)?;
        let scores = tables.crib_for_model(input)?.indexed.as_ref().ok_or("28.4 requires indexed crib scores")?;
        Some((scores, ranks))
    } else {
        None
    };
    let mut depleted_cribs = crib_table.map(|_| Vec::with_capacity(46));
    let deck: Vec<_> = full_deck()
        .into_iter()
        .filter(|card| !input.ai_hand.contains(card))
        .collect();
    // The known six cards are identical for all 15 discard candidates. Score
    // each cut-conditioned opponent distribution once per decision.
    let mut opponent_hands = Vec::with_capacity(deck.len());
    let mut scored_by_cut_rank: [Option<Vec<([u8; 13], f64, i32)>>; 13] =
        std::array::from_fn(|_| None);
    for cut in &deck {
        let available: Vec<_> = deck.iter().copied().filter(|card| card != cut).collect();
        let suit_counts = rank_suit_counts_excluding(&available, *cut);
        let rank_totals = rank_totals_from_suit_counts(&suit_counts);
        if let (Some((scores, ranks)), Some(cribs)) = (crib_table, &mut depleted_cribs) {
            let prior = ranks.row(opponent_role, &rank_totals)?;
            cribs.push(scores.discard_crib_cut(&prior, *cut, &available, suit_rates)?);
        }
        let cached = &mut scored_by_cut_rank[cut.rank as usize];
        if cached.is_none() {
            *cached = Some(
                policy
                    .opening_keep_weights(opponent_role, &rank_totals)?
                    .into_iter()
                    .map(|(ranks, weight)| {
                        let score = rank_score(&ranks, *cut);
                        (ranks, weight, score)
                    })
                    .collect(),
            );
        }
        let mut outcomes = BTreeMap::new();
        let mut total_weight = 0.0;
        for (ranks, weight, rank_score) in cached.as_ref().unwrap() {
            for (bonus, probability) in
                rank_hand_suit_bonus_outcomes(ranks, *cut, &suit_counts, &rank_totals)
            {
                *outcomes.entry(rank_score + bonus).or_insert(0.0) += weight * probability;
            }
            total_weight += weight;
        }
        if total_weight <= 0.0 {
            return Err("Model 20 has no compatible empirical opponent keeps".into());
        }
        opponent_hands.push(normalized_score_outcomes(&outcomes, total_weight));
    }
    Ok(Some(Model20DiscardContext {
        opponent_hands,
        suit_rates,
        depleted_cribs,
    }))
}

fn recommend_discard_model1323_with_assets(
    input: &DecisionInput,
    histogram: &Model1323CorrectionTable,
    crib_rank: &CribRankDiscardTables,
    board: &mut BoardModel,
    selected_card_ids: Option<&[u8]>,
    model20: Option<&Model20DiscardContext<'_>>,
) -> Result<Decision, String> {
    let six = rank_counts(&input.ai_hand);
    let deck: Vec<Card> = full_deck()
        .into_iter()
        .filter(|card| !input.ai_hand.contains(card))
        .collect();
    let score_order = score_order::ScoreOrder::for_discard(input, &deck)?;
    // Modern suited forecasts already include exact crib flush scoring.
    let flush_bonuses = if model20.is_none() {
        crib_flush_bonuses_by_suit(&input.ai_hand)
    } else {
        [0.0; 4]
    };
    let mut best: Option<(Vec<Card>, CandidateEvaluation)> = None;
    for indices in crate::cards::combinations_indices(input.ai_hand.len(), 2) {
        let discard: Vec<Card> = indices.iter().map(|index| input.ai_hand[*index]).collect();
        if selected_card_ids.is_some_and(|ids| !discard.iter().all(|card| ids.contains(&card.id))) {
            continue;
        }
        let keep: Vec<Card> = input
            .ai_hand
            .iter()
            .enumerate()
            .filter_map(|(index, card)| (!indices.contains(&index)).then_some(*card))
            .collect();
        let row = histogram
            .row_for(&six, &rank_counts(&discard), input.role)
            .ok_or("13.23 discard joint-distribution row is missing")?;
        if row.moments.total_weight == 0 {
            return Err("discard pegging forecast has zero probability mass".into());
        }
        let total_weight = row.moments.total_weight as f64;
        let mut hist = WeightedPairI32::default();
        for (own, opponent, weight) in row.bins() {
            add_weight_pair_i32(
                &mut hist,
                (i32::from(own), i32::from(opponent)),
                weight as f64 / total_weight,
            );
        }
        let pegging = Model13PeggingOption {
            my_ev: row.moments.my_weighted_points as f64 / total_weight,
            opponent_ev: row.moments.opponent_weighted_points as f64 / total_weight,
            best_lead: -1,
            hist,
            total_weight: 1.0,
        };
        let show = model20.map(|context| Model20ShowOutcomes {
            opponent_hands: &context.opponent_hands,
            cribs: if let Some(cuts) = &context.depleted_cribs {
                cuts.iter().map(|cut| cut.outcomes(&discard)).collect()
            } else {
                deck
                    .iter()
                    .map(|cut| {
                        let mut seen = input.ai_hand.clone();
                        seen.push(*cut);
                        crib_score_outcomes_for_cut(
                            &discard,
                            *cut,
                            input.role,
                            &seen,
                            crib_rank,
                            Some(context.suit_rates),
                        )
                    })
                    .collect()
            },
        });
        let (hand, crib) = if let Some(show) = &show {
            let hand = deck
                .iter()
                .map(|cut| f64::from(score_hand(&keep, *cut, false)))
                .sum::<f64>();
            let crib = show
                .cribs
                .iter()
                .flatten()
                .map(|(score, weight)| f64::from(*score) * weight)
                .sum::<f64>();
            (hand / deck.len() as f64, crib / deck.len() as f64)
        } else {
            model13_rank_cut_discard_scores(
                &keep,
                &discard,
                &deck,
                input.role,
                &flush_bonuses,
                crib_rank,
            )
        };
        let mut win_probability = model13_discard_candidate_win_probability(
            &input.ai_hand,
            &keep,
            &discard,
            &deck,
            input.role,
            &pegging,
            input.ai_score,
            input.human_score,
            crib_rank,
            board,
            true,
            show.as_ref(),
        )?;
        if let Some(order) = &score_order {
            win_probability = (win_probability + order.adjustment(&pegging, &keep, &input.ai_hand)).clamp(0.0, 1.0);
        }
        let evaluation = CandidateEvaluation {
            win_probability,
            total_ev: hand
                + if input.role == Role::Dealer {
                    crib
                } else {
                    -crib
                }
                + pegging.my_ev
                - pegging.opponent_ev,
            best_lead: -1,
        };
        if best.as_ref().is_none_or(|(_, current)| {
            evaluation.win_probability > current.win_probability
                || (evaluation.win_probability == current.win_probability
                    && evaluation.total_ev > current.total_ev)
        }) {
            best = Some((discard, evaluation));
        }
    }
    let (discard, evaluation) = best.ok_or("no 13.23 discard candidate evaluated")?;
    Ok(Decision::Discard {
        card_ids: discard.iter().map(|card| card.id).collect(),
        best_lead: None,
        ev: Some(evaluation.total_ev),
        win_probability: Some(evaluation.win_probability),
    })
}

pub(crate) fn model1323_observation(input: &DecisionInput) -> Model132Observation {
    let relative = |player| {
        if player == PlayerKey::Ai {
            InfoActor::SelfPlayer
        } else {
            InfoActor::Opponent
        }
    };
    Model132Observation {
        role: input.role,
        my_score: input.ai_score,
        opponent_score: input.human_score,
        own_remaining: rank_counts(&input.ai_hand),
        own_played: rank_counts(&input.ai_table),
        opponent_played: rank_counts(&input.human_table),
        own_discards: rank_counts(&input.own_discards),
        turn_rank: input.turn_card.rank,
        current_series: input.plays.iter().map(|card| card.rank).collect(),
        count: input.count,
        go_player: input.go_player.map(relative),
        last_player: input.last_player.map(relative),
        public_history: input.public_history.clone(),
    }
}

fn recommend_peg_model1323(
    input: &DecisionInput,
    legal: &[Card],
    tables: &RuntimeTables,
    hand_cache: Option<&Model13HandCache>,
) -> Result<Decision, String> {
    if matches!(input.model.as_str(), MODEL_28_3 | MODEL_28_3_FAST) && input.own_discards.len() == 2 {
        return score_block_counting::forecast(input, tables, &model1323_observation(input).legal_actions())?
            .select(input, legal);
    }
    let observation = model1323_observation(input);
    let assets = tables.pegging_policy_assets(input)?;
    let prepared = matches!(input.model.as_str(), MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2)
        .then(|| assets.prepare_decision(&observation)).transpose()?;
    if matches!(input.model.as_str(), MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST) {
        if let Some(prepared) = &prepared {
            prepared.collapse_forced_wp_continuations();
            if matches!(input.model.as_str(), MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST) {
                prepared.use_short_legal_rank_check();
            }
        }
    }
    let mut evaluator = model1323_pegging_win_evaluator(
        input, tables, prepared.as_ref().map(|decision| decision.opponent_hands()),
    )?;
    let mut win_probability = |own, opponent| evaluator.win_probability(
        input.ai_score + i32::from(own),
        input.human_score + i32::from(opponent),
    );
    let cache = hand_cache.map(|cache| &cache.model1323);
    let forecasts = if let Some(prepared) = prepared {
        if matches!(input.model.as_str(), MODEL_28_3 | MODEL_28_3_FAST) {
            prepared.forecast_score_blocks(&observation.legal_actions())?
        } else if matches!(input.model.as_str(), MODEL_20_6 | MODEL_20_7) {
            prepared.forecast_for_choice_model206(cache, &mut win_probability)?
        } else if input.model == MODEL_20_5_PEGGING2 {
            prepared.forecast_symmetric(&observation.legal_actions(), cache)?
        } else if input.model == MODEL_20_5_PEGGING {
            prepared.forecast_bucketed(&observation.legal_actions(), cache, &mut win_probability)?
        } else {
            prepared.forecast_for_choice(cache, &mut win_probability)?
        }
    } else {
        assets.forecast_for_choice(&observation, cache, &mut win_probability)?
    };
    select_peg_model1323(input, legal, &forecasts, &mut evaluator)
}

fn select_peg_model1323(
    input: &DecisionInput,
    legal: &[Card],
    forecasts: &[crate::model1323::PegCandidateForecast],
    evaluator: &mut PeggingWinEvaluator,
) -> Result<Decision, String> {
    select_peg_with_values(input, legal, forecasts, &mut |forecast| {
        forecast.outcomes.iter().map(|(own, opponent, weight)| weight * evaluator.win_probability(
            input.ai_score + i32::from(*own), input.human_score + i32::from(*opponent),
        )).sum()
    })
}

fn select_peg_with_values(
    input: &DecisionInput, legal: &[Card],
    forecasts: &[crate::model1323::PegCandidateForecast],
    value: &mut impl FnMut(&crate::model1323::PegCandidateForecast) -> f64,
) -> Result<Decision, String> {
    let mut best: Option<(Card, f64, f64, f64)> = None;
    for forecast in forecasts {
        let RankPegAction::Play(rank) = forecast.action else {
            continue;
        };
        let card = *legal
            .iter()
            .find(|card| card.rank == rank)
            .ok_or("13.23 forecast selected an illegal rank")?;
        let wp = value(forecast);
        let ev = forecast.outcomes.iter().map(|(own, opponent, weight)|
            weight * (f64::from(*own) - f64::from(*opponent))).sum();
        let mut plays = input.plays.clone();
        plays.push(card);
        let immediate = f64::from(score_count(&plays));
        if best
            .as_ref()
            .is_none_or(|(previous, probability, _, points)| {
                compare_tuple(
                    &[wp, immediate, f64::from(card.rank)],
                    &[*probability, *points, f64::from(previous.rank)],
                ) > 0
            })
        {
            best = Some((card, wp, ev, immediate));
        }
    }
    let (card, wp, ev, _) = best.ok_or("no 13.23 pegging candidate evaluated")?;
    Ok(Decision::Peg {
        action: "play".into(),
        card_id: Some(card.id),
        ev: Some(ev),
        win_probability: Some(wp),
        model16_policy: None,
    })
}

/// Saved-search diagnostics must select and value their root through the same
/// counting-aware path as a live decision, without repeating the search.
#[cfg(test)]
pub(crate) fn select_saved_model1323_forecasts(
    input: &DecisionInput, root: &str,
    forecasts: &[crate::model1323::PegCandidateForecast],
) -> Result<Decision, String> {
    let tables = runtime_tables(root)?;
    let mut evaluator = model1323_pegging_win_evaluator(input, tables, None)?;
    let legal = input.ai_hand.iter().copied()
        .filter(|card| input.count + card.value <= 31).collect::<Vec<_>>();
    select_peg_model1323(input, &legal, forecasts, &mut evaluator)
}

fn recommend_discard_model13_with_board(
    input: &DecisionInput,
    tables: &RuntimeTables,
    mut board: BoardModel,
    preserve_scoring_order: bool,
) -> Result<Decision, String> {
    let crib_rank = tables.crib_rank()?;
    let pairwise = tables.pairwise()?;
    let mut seen_cards = [false; 52];
    for card in &input.ai_hand {
        seen_cards[card.id as usize] = true;
    }
    let deck: Vec<Card> = full_deck()
        .into_iter()
        .filter(|card| !seen_cards[card.id as usize])
        .collect();
    let role = input.role;
    let crib_flush_bonus_by_suit = crib_flush_bonuses_by_suit(&input.ai_hand);
    let mut recommended: Option<(Vec<Card>, CandidateEvaluation)> = None;

    for discard_indices in crate::cards::combinations_indices(input.ai_hand.len(), 2) {
        let mut is_discarded = vec![false; input.ai_hand.len()];
        for index in &discard_indices {
            is_discarded[*index] = true;
        }
        let discard: Vec<Card> = discard_indices
            .iter()
            .map(|index| input.ai_hand[*index])
            .collect();
        let keep: Vec<Card> = input
            .ai_hand
            .iter()
            .enumerate()
            .filter_map(|(index, card)| {
                if is_discarded[index] {
                    None
                } else {
                    Some(*card)
                }
            })
            .collect();
        let Some(evaluation) = evaluate_discard_candidate_model13(
            &input.ai_hand,
            &keep,
            &discard,
            &deck,
            role,
            input.ai_score,
            input.human_score,
            &crib_flush_bonus_by_suit,
            crib_rank,
            pairwise,
            &mut board,
            preserve_scoring_order,
        )? else {
            continue;
        };
        let should_replace = match &recommended {
            None => true,
            Some((_, current)) => {
                evaluation.win_probability > current.win_probability
                    || (evaluation.win_probability == current.win_probability
                        && evaluation.total_ev > current.total_ev)
            }
        };
        if should_replace {
            recommended = Some((discard, evaluation));
        }
    }

    let Some((discard, evaluation)) = recommended else {
        return Err("no 13.0 discard candidate evaluated".to_string());
    };
    Ok(Decision::Discard {
        card_ids: discard.iter().map(|card| card.id).collect(),
        // Preserve Model 13.0's lead-selection logic inside the discard
        // forecast, but recompute the executable lead after the cut.
        best_lead: None,
        ev: Some(evaluation.total_ev),
        win_probability: Some(evaluation.win_probability),
    })
}

/// Model 13.1 is a narrow discard-asset ablation. It keeps the frozen Model
/// 13.0 hand, crib, board, lead-selection, live-pegging, and tie-break logic,
/// while replacing only the pegging distribution used to evaluate discards.
fn recommend_discard_model131(input: &DecisionInput, root: &str) -> Result<Decision, String> {
    let tables = runtime_tables(root)?;
    let crib_rank = tables.crib_rank()?;
    let histogram = tables.discard_hist131()?;
    let mut seen_cards = [false; 52];
    for card in &input.ai_hand {
        seen_cards[card.id as usize] = true;
    }
    let deck: Vec<Card> = full_deck()
        .into_iter()
        .filter(|card| !seen_cards[card.id as usize])
        .collect();
    let role = input.role;
    let mut board = BoardModel::new();
    let crib_flush_bonus_by_suit = crib_flush_bonuses_by_suit(&input.ai_hand);
    let mut recommended: Option<(Vec<Card>, CandidateEvaluation)> = None;

    for discard_indices in crate::cards::combinations_indices(input.ai_hand.len(), 2) {
        let discard = discard_indices
            .iter()
            .map(|index| input.ai_hand[*index])
            .collect::<Vec<_>>();
        let keep = input
            .ai_hand
            .iter()
            .enumerate()
            .filter_map(|(index, card)| (!discard_indices.contains(&index)).then_some(*card))
            .collect::<Vec<_>>();
        let Some(evaluation) = evaluate_discard_candidate_model131(
            &input.ai_hand,
            &keep,
            &discard,
            &deck,
            role,
            input.ai_score,
            input.human_score,
            &crib_flush_bonus_by_suit,
            crib_rank,
            histogram,
            &mut board,
        )? else {
            continue;
        };
        let should_replace = match &recommended {
            None => true,
            Some((_, current)) => {
                evaluation.win_probability > current.win_probability
                    || (evaluation.win_probability == current.win_probability
                        && evaluation.total_ev > current.total_ev)
            }
        };
        if should_replace {
            recommended = Some((discard, evaluation));
        }
    }

    let Some((discard, evaluation)) = recommended else {
        return Err("no 13.1 discard candidate evaluated".to_string());
    };
    Ok(Decision::Discard {
        card_ids: discard.iter().map(|card| card.id).collect(),
        // Preserve Model 13.0's lead-selection logic inside the discard
        // forecast, but recompute the executable lead after the cut.
        best_lead: None,
        ev: Some(evaluation.total_ev),
        win_probability: Some(evaluation.win_probability),
    })
}

/// Model 13.2 is the clean keep-pair-asset comparison against frozen 13.0.
/// The only decision change is the discard-time pegging distribution below;
/// hand/crib scoring, board evaluation, tie-breaking, and live pegging all
/// continue through the exact Model 13.0 implementation.
fn recommend_discard_model132(input: &DecisionInput, root: &str) -> Result<Decision, String> {
    let tables = runtime_tables(root)?;
    let crib_rank = tables.crib_rank()?;
    let keep_pairs = tables.discard_pairs132()?;
    if !keep_pairs.is_exhaustive() {
        return Err("Model 13.2 requires an exhaustive keep-pair asset".to_string());
    }
    let mut seen_cards = [false; 52];
    for card in &input.ai_hand {
        seen_cards[card.id as usize] = true;
    }
    let deck = full_deck()
        .into_iter()
        .filter(|card| !seen_cards[card.id as usize])
        .collect::<Vec<_>>();
    let role = input.role;
    let mut board = BoardModel::new();
    let crib_flush_bonus_by_suit = crib_flush_bonuses_by_suit(&input.ai_hand);
    let mut recommended: Option<(Vec<Card>, CandidateEvaluation)> = None;

    for discard_indices in crate::cards::combinations_indices(input.ai_hand.len(), 2) {
        let discard = discard_indices
            .iter()
            .map(|index| input.ai_hand[*index])
            .collect::<Vec<_>>();
        let keep = input
            .ai_hand
            .iter()
            .enumerate()
            .filter_map(|(index, card)| (!discard_indices.contains(&index)).then_some(*card))
            .collect::<Vec<_>>();
        let evaluation = evaluate_discard_candidate_model132(
            &input.ai_hand,
            &keep,
            &discard,
            &deck,
            role,
            input.ai_score,
            input.human_score,
            &crib_flush_bonus_by_suit,
            crib_rank,
            keep_pairs,
            &mut board,
        )?;
        let should_replace = match &recommended {
            None => true,
            Some((_, current)) => {
                evaluation.win_probability > current.win_probability
                    || (evaluation.win_probability == current.win_probability
                        && evaluation.total_ev > current.total_ev)
            }
        };
        if should_replace {
            recommended = Some((discard, evaluation));
        }
    }

    let Some((discard, evaluation)) = recommended else {
        return Err("no 13.2 discard candidate evaluated".to_string());
    };
    Ok(Decision::Discard {
        card_ids: discard.iter().map(|card| card.id).collect(),
        best_lead: None,
        ev: Some(evaluation.total_ev),
        win_probability: Some(evaluation.win_probability),
    })
}

fn model1321_uses_keep_pair_forecast(role: Role) -> bool {
    role == Role::Dealer
}

fn review_discard_model13(
    input: &DecisionInput,
    selected_card_ids: &[u8],
    root: &str,
) -> Result<Decision, String> {
    if input.ai_hand.len() != 6 {
        return Err(format!(
            "discard review requires six cards, got {}",
            input.ai_hand.len()
        ));
    }
    if selected_card_ids.len() != 2 || selected_card_ids[0] == selected_card_ids[1] {
        return Err("discard review requires two distinct selected cards".to_string());
    }
    let selected = selected_card_ids
        .iter()
        .map(|id| {
            input
                .ai_hand
                .iter()
                .copied()
                .find(|card| card.id == *id)
                .ok_or_else(|| "selected discard is not in the original hand".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if input.model == MODEL_28_4 {
        return recommend_discard_model284(input, runtime_tables(root)?, Some(selected_card_ids));
    }
    if matches!(input.model.as_str(), MODEL_13_23 | MODEL_20_0 | MODEL_20_1 | MODEL_20_2 | MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) {
        let tables = runtime_tables(root)?;
        let mut board = BoardModel::from_board_matrix(Arc::clone(tables.board_for_model1323(input)?));
        let show = model20_discard_context(input, tables)?;
        return recommend_discard_model1323_with_assets(
            input,
            tables.corrections1323()?,
            tables.crib_for_model(input)?,
            &mut board,
            Some(selected_card_ids),
            show.as_ref(),
        );
    }
    let keep = input
        .ai_hand
        .iter()
        .copied()
        .filter(|card| !selected_card_ids.contains(&card.id))
        .collect::<Vec<_>>();
    let tables = runtime_tables(root)?;
    let crib_rank = tables.crib_rank()?;
    let pairwise = tables.pairwise()?;
    let mut seen_cards = [false; 52];
    for card in &input.ai_hand {
        seen_cards[card.id as usize] = true;
    }
    let deck = full_deck()
        .into_iter()
        .filter(|card| !seen_cards[card.id as usize])
        .collect::<Vec<_>>();
    let crib_flush_bonus_by_suit = crib_flush_bonuses_by_suit(&input.ai_hand);
    let (mut board, preserve_scoring_order) = if input.model == MODEL_13_215 {
        (
            BoardModel::from_board_matrix(Arc::clone(tables.board_matrix13215()?)),
            true,
        )
    } else {
        (BoardModel::new(), false)
    };
    let evaluation = evaluate_discard_candidate_model13(
        &input.ai_hand,
        &keep,
        &selected,
        &deck,
        input.role,
        input.ai_score,
        input.human_score,
        &crib_flush_bonus_by_suit,
        crib_rank,
        pairwise,
        &mut board,
        preserve_scoring_order,
    )?
    .ok_or_else(|| "selected discard could not be evaluated".to_string())?;
    Ok(Decision::Discard {
        card_ids: selected_card_ids.to_vec(),
        best_lead: if evaluation.best_lead >= 0 {
            Some(evaluation.best_lead as u8)
        } else {
            None
        },
        ev: Some(evaluation.total_ev),
        win_probability: Some(evaluation.win_probability),
    })
}

#[allow(clippy::too_many_arguments)]
fn evaluate_discard_candidate_model13(
    full_hand: &[Card],
    keep: &[Card],
    discard: &[Card],
    deck: &[Card],
    role: Role,
    player_score: i32,
    opponent_score: i32,
    crib_flush_bonus_by_suit: &[f64; 4],
    crib_rank: &CribRankDiscardTables,
    pairwise: &PairwiseTable,
    board: &mut BoardModel,
    preserve_scoring_order: bool,
) -> Result<Option<CandidateEvaluation>, String> {
    let (hand_score, crib_score) = model13_rank_cut_discard_scores(
        keep,
        discard,
        deck,
        role,
        crib_flush_bonus_by_suit,
        crib_rank,
    );
    let pegging_options = model13_pegging_discard_options(keep, role, full_hand, pairwise);
    if pegging_options.is_empty() {
        return Ok(None);
    }
    let mut best: Option<CandidateEvaluation> = None;
    for pegging in pegging_options {
        let net_pegging = pegging.my_ev - pegging.opponent_ev;
        let total_ev = (if role == Role::Dealer {
            hand_score + crib_score
        } else {
            hand_score - crib_score
        }) + net_pegging;
        let win_probability = model13_discard_candidate_win_probability(
            full_hand,
            keep,
            discard,
            deck,
            role,
            &pegging,
            player_score,
            opponent_score,
            crib_rank,
            board,
            preserve_scoring_order,
            None,
        )?;
        let candidate = CandidateEvaluation {
            win_probability,
            total_ev,
            best_lead: pegging.best_lead,
        };
        let should_replace = match &best {
            None => true,
            Some(current) => {
                candidate.win_probability > current.win_probability
                    || (candidate.win_probability == current.win_probability
                        && candidate.total_ev > current.total_ev)
            }
        };
        if should_replace {
            best = Some(candidate);
        }
    }
    Ok(best)
}

#[allow(clippy::too_many_arguments)]
fn evaluate_discard_candidate_model131(
    full_hand: &[Card],
    keep: &[Card],
    discard: &[Card],
    deck: &[Card],
    role: Role,
    player_score: i32,
    opponent_score: i32,
    crib_flush_bonus_by_suit: &[f64; 4],
    crib_rank: &CribRankDiscardTables,
    histogram: &Model131DiscardHistogramTable,
    board: &mut BoardModel,
) -> Result<Option<CandidateEvaluation>, String> {
    let (hand_score, crib_score) = model13_rank_cut_discard_scores(
        keep,
        discard,
        deck,
        role,
        crib_flush_bonus_by_suit,
        crib_rank,
    );
    let Some(pegging) = model131_pegging_discard_option(full_hand, discard, role, histogram) else {
        return Ok(None);
    };
    let net_pegging = pegging.my_ev - pegging.opponent_ev;
    let total_ev = (if role == Role::Dealer {
        hand_score + crib_score
    } else {
        hand_score - crib_score
    }) + net_pegging;
    let win_probability = model13_discard_candidate_win_probability(
        full_hand,
        keep,
        discard,
        deck,
        role,
        &pegging,
        player_score,
        opponent_score,
        crib_rank,
        board,
        false,
        None,
    )?;
    Ok(Some(CandidateEvaluation {
        win_probability,
        total_ev,
        best_lead: pegging.best_lead,
    }))
}

#[allow(clippy::too_many_arguments)]
fn evaluate_discard_candidate_model132(
    full_hand: &[Card],
    keep: &[Card],
    discard: &[Card],
    deck: &[Card],
    role: Role,
    player_score: i32,
    opponent_score: i32,
    crib_flush_bonus_by_suit: &[f64; 4],
    crib_rank: &CribRankDiscardTables,
    keep_pairs: &Model132KeepPairTable,
    board: &mut BoardModel,
) -> Result<CandidateEvaluation, String> {
    let (hand_score, crib_score) = model13_rank_cut_discard_scores(
        keep,
        discard,
        deck,
        role,
        crib_flush_bonus_by_suit,
        crib_rank,
    );
    let pegging = model132_pegging_discard_option(keep, discard, role, keep_pairs)?;
    let net_pegging = pegging.my_ev - pegging.opponent_ev;
    let total_ev = (if role == Role::Dealer {
        hand_score + crib_score
    } else {
        hand_score - crib_score
    }) + net_pegging;
    let win_probability = model13_discard_candidate_win_probability(
        full_hand,
        keep,
        discard,
        deck,
        role,
        &pegging,
        player_score,
        opponent_score,
        crib_rank,
        board,
        false,
        None,
    )?;
    Ok(CandidateEvaluation {
        win_probability,
        total_ev,
        best_lead: pegging.best_lead,
    })
}

fn model131_pegging_discard_option(
    full_hand: &[Card],
    discard: &[Card],
    role: Role,
    histogram: &Model131DiscardHistogramTable,
) -> Option<Model13PeggingOption> {
    let six = rank_counts(full_hand);
    let discard_ranks = rank_counts(discard);
    let row = histogram.row_for(&six, &discard_ranks, role)?;
    let mut hist = WeightedPairI32::default();
    let mut my_total = 0_u64;
    let mut opponent_total = 0_u64;
    for bin in row.bins() {
        add_weight_pair_i32(
            &mut hist,
            (i32::from(bin.my_points), i32::from(bin.opponent_points)),
            f64::from(bin.weight),
        );
        my_total += u64::from(bin.my_points) * u64::from(bin.weight);
        opponent_total += u64::from(bin.opponent_points) * u64::from(bin.weight);
    }
    let total_weight = f64::from(row.total_weight());
    Some(Model13PeggingOption {
        my_ev: my_total as f64 / total_weight,
        opponent_ev: opponent_total as f64 / total_weight,
        // Discard recommendations no longer return a pre-cut executable lead.
        // The live Model 13 evaluator chooses the actual pone lead after the
        // cut, so scanning the pairwise table here cannot affect the decision.
        best_lead: -1,
        hist,
        total_weight,
    })
}

fn model132_pegging_discard_option(
    keep: &[Card],
    discard: &[Card],
    role: Role,
    keep_pairs: &Model132KeepPairTable,
) -> Result<Model13PeggingOption, String> {
    let summary =
        keep_pairs.aggregate_discard_forecast(&rank_counts(keep), &rank_counts(discard), role)?;
    let mut hist = WeightedPairI32::default();
    for bin in summary.histogram {
        add_weight_pair_i32(
            &mut hist,
            (i32::from(bin.my_points), i32::from(bin.opponent_points)),
            bin.weight as f64,
        );
    }
    Ok(Model13PeggingOption {
        my_ev: summary.my_ev,
        opponent_ev: summary.opponent_ev,
        best_lead: -1,
        hist,
        total_weight: summary.total_weight as f64,
    })
}

fn recommend_peg_model13(
    input: &DecisionInput,
    tables: &RuntimeTables,
    hand_cache: Option<&Model13HandCache>,
) -> Result<Decision, String> {
    let hold = tables.hold()?;
    let legal: Vec<Card> = input
        .ai_hand
        .iter()
        .copied()
        .filter(|card| input.count + card.value <= 31)
        .collect();
    let opponent_role = other_role(input.role);
    let use_hand_cache = input.model == MODEL_13_0 || input.model == MODEL_13_215;
    let opponent_hands = model13_opponent_hands(
        input,
        opponent_role,
        hold,
        use_hand_cache.then_some(hand_cache).flatten(),
    );
    let mut evaluator = if input.model == MODEL_13_215 {
        known_card_pegging_win_evaluator_with_board(
            input,
            hold,
            BoardModel::from_board_matrix(Arc::clone(tables.board_matrix13215()?)),
            Some(tables.crib_rank()?),
        )
    } else {
        historic_phase_pegging_win_evaluator(input, BoardModel::new())
    };
    let mut analysis = OptimalPegAnalysis::default();
    Ok(recommend_peg_model13_with_analysis(
        input,
        &legal,
        &opponent_hands,
        &mut evaluator,
        &mut analysis,
    ))
}

fn recommend_peg_model13_with_analysis(
    input: &DecisionInput,
    legal: &[Card],
    opponent_hands: &[WeightedRankHand],
    evaluator: &mut PeggingWinEvaluator,
    analysis: &mut OptimalPegAnalysis,
) -> Decision {
    let mut evaluation_memo = Vec::new();
    let mut best_card = legal[0];
    let mut best_score = f64::NEG_INFINITY;
    let mut best_decision: Option<(f64, f64)> = None;

    for card in legal {
        let distribution = optimal_pegging_outcome_distribution_for_candidate_with_analysis(
            input,
            *card,
            opponent_hands,
            evaluator,
            analysis,
            &mut evaluation_memo,
        );
        let win_probability =
            expected_win_probability_after_pegging(input, &distribution, evaluator);
        let point_ev = pegging_distribution_point_ev(&distribution);
        let immediate = {
            let mut plays = input.plays.clone();
            plays.push(*card);
            score_count(&plays) as f64
        };
        let key = [win_probability, immediate, (card.rank + 1) as f64];
        let best_key = [
            best_score,
            {
                let mut plays = input.plays.clone();
                plays.push(best_card);
                score_count(&plays) as f64
            },
            (best_card.rank + 1) as f64,
        ];
        if compare_tuple(&key, &best_key) > 0 {
            best_score = win_probability;
            best_card = *card;
            best_decision = Some((point_ev, win_probability));
        }
    }

    let (ev, win_probability) = best_decision.unwrap_or_else(|| {
        let distribution = optimal_pegging_outcome_distribution_for_candidate_with_analysis(
            input,
            best_card,
            opponent_hands,
            evaluator,
            analysis,
            &mut evaluation_memo,
        );
        (
            pegging_distribution_point_ev(&distribution),
            expected_win_probability_after_pegging(input, &distribution, evaluator),
        )
    });
    Decision::Peg {
        action: "play".to_string(),
        card_id: Some(best_card.id),
        ev: Some(ev),
        win_probability: Some(win_probability),
        model16_policy: None,
    }
}

fn selected_peg_for_review(
    input: &DecisionInput,
    selected_card_ids: &[u8],
) -> Result<(Card, Vec<Card>), String> {
    if selected_card_ids.len() != 1 {
        return Err("pegging review requires one selected card".to_string());
    }
    let selected_id = selected_card_ids[0];
    let legal = input
        .ai_hand
        .iter()
        .copied()
        .filter(|card| input.count + card.value <= 31)
        .collect::<Vec<_>>();
    let selected = legal
        .iter()
        .copied()
        .find(|card| card.id == selected_id)
        .ok_or_else(|| "selected peg is not legal in the saved position".to_string())?;
    Ok((selected, legal))
}

fn forecast_peg_review(
    input: &DecisionInput,
    tables: &RuntimeTables,
    actions: &[RankPegAction],
) -> Result<(Vec<crate::model1323::PegCandidateForecast>, PeggingWinEvaluator), String> {
    let observation = model1323_observation(input);
    let assets = tables.pegging_policy_assets(input)?;
    let prepared = matches!(input.model.as_str(), MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2)
        .then(|| assets.prepare_decision(&observation)).transpose()?;
    if matches!(input.model.as_str(), MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST) {
        if let Some(prepared) = &prepared {
            prepared.collapse_forced_wp_continuations();
            if matches!(input.model.as_str(), MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST) {
                prepared.use_short_legal_rank_check();
            }
        }
    }
    let mut evaluator = model1323_pegging_win_evaluator(
        input, tables, prepared.as_ref().map(|decision| decision.opponent_hands()),
    )?;
    let forecasts = if let Some(prepared) = &prepared {
        if matches!(input.model.as_str(), MODEL_28_3 | MODEL_28_3_FAST) {
            prepared.forecast_score_blocks(actions)?
        } else if input.model == MODEL_20_5_PEGGING2 {
            prepared.forecast_symmetric(actions, None)?
        } else if input.model == MODEL_20_5_PEGGING {
            prepared.forecast_bucketed(actions, None, &mut |own, other| evaluator.win_probability(
                input.ai_score + i32::from(own), input.human_score + i32::from(other),
            ))?
        } else {
            prepared.forecast_actions(actions)?
        }
    } else {
        assets.forecast_actions(&observation, actions)?
    };
    Ok((forecasts, evaluator))
}

fn select_reviewed_peg(
    input: &DecisionInput,
    selected: Card,
    forecasts: &[crate::model1323::PegCandidateForecast],
    evaluator: &mut PeggingWinEvaluator,
) -> Result<Decision, String> {
    let forecast = forecasts.iter()
        .find(|forecast| forecast.action == RankPegAction::Play(selected.rank))
        .ok_or("selected peg has no forecast")?;
    select_peg_model1323(input, &[selected], std::slice::from_ref(forecast), evaluator)
}

fn review_peg_model13(
    input: &DecisionInput,
    selected_card_ids: &[u8],
    root: &str,
) -> Result<Decision, String> {
    let (selected, legal) = selected_peg_for_review(input, selected_card_ids)?;
    if legal.len() == 1 {
        let mut plays = input.plays.clone();
        plays.push(selected);
        return Ok(Decision::Peg {
            action: "play".to_string(),
            card_id: Some(selected.id),
            ev: Some(score_count(&plays) as f64),
            win_probability: None,
            model16_policy: None,
        });
    }
    let tables = runtime_tables(root)?;
    if matches!(input.model.as_str(), MODEL_28_3 | MODEL_28_3_FAST) && input.own_discards.len() == 2 {
        return score_block_counting::forecast(input, tables, &[RankPegAction::Play(selected.rank)])?
            .select_action(input, selected);
    }
    if matches!(input.model.as_str(), MODEL_13_23 | MODEL_20_0 | MODEL_20_1 | MODEL_20_2 | MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) {
        let actions = if input.model == MODEL_20_3 {
            model1323_observation(input).legal_actions()
        } else {
            vec![RankPegAction::Play(selected.rank)]
        };
        let (forecasts, mut evaluator) = forecast_peg_review(input, tables, &actions)?;
        return select_reviewed_peg(input, selected, &forecasts, &mut evaluator);
    }
    let hold = tables.hold()?;
    let opponent_role = other_role(input.role);
    let known_cards = known_cards_for_pegging(input);
    let available_ranks = remaining_rank_counts(&known_cards);
    let opponent_hands = opponent_rank_hands_for_engine(
        &available_ranks,
        input.human_hand_count as u8,
        &input.human_table,
        opponent_role,
        hold,
        false,
    );
    let mut evaluator = if input.model == MODEL_13_215 {
        known_card_pegging_win_evaluator_with_board(
            input,
            hold,
            BoardModel::from_board_matrix(Arc::clone(tables.board_matrix13215()?)),
            Some(tables.crib_rank()?),
        )
    } else {
        historic_phase_pegging_win_evaluator(input, BoardModel::new())
    };
    let distribution = optimal_pegging_outcome_distribution_for_candidate(
        input,
        selected,
        &opponent_hands,
        &mut evaluator,
    );
    let win_probability =
        expected_win_probability_after_pegging(input, &distribution, &mut evaluator);
    let ev = pegging_distribution_point_ev(&distribution);
    Ok(Decision::Peg {
        action: "play".to_string(),
        card_id: Some(selected.id),
        ev: Some(ev),
        win_probability: Some(win_probability),
        model16_policy: None,
    })
}

fn model13_rank_cut_discard_scores(
    keep: &[Card],
    discard: &[Card],
    deck: &[Card],
    role: Role,
    crib_flush_bonus_by_suit: &[f64; 4],
    crib_rank: &CribRankDiscardTables,
) -> (f64, f64) {
    let mut hand_total = 0.0;
    let mut crib_total = 0.0;
    for cut in deck {
        hand_total += score_hand_rank_only(keep, *cut) as f64
            + score_flush_and_right_jack(keep, *cut, false) as f64;
        crib_total += model13_rank_cut_crib_score(discard, role, *cut, crib_rank);
    }
    let count = deck.len().max(1) as f64;
    (
        hand_total / count,
        (crib_total / count) + expected_crib_flush_bonus(discard, crib_flush_bonus_by_suit),
    )
}

fn model13_rank_cut_crib_score(
    discard: &[Card],
    role: Role,
    cut: Card,
    crib_rank: &CribRankDiscardTables,
) -> f64 {
    let discard_key = rank_count_key(&rank_counts(discard));
    crib_rank
        .rank_score(role_index(role), &discard_key, cut.rank)
        .unwrap_or(0.0)
}

#[allow(clippy::too_many_arguments)]
fn model13_discard_candidate_win_probability(
    full_hand: &[Card],
    keep: &[Card],
    discard: &[Card],
    deck: &[Card],
    role: Role,
    pegging: &Model13PeggingOption,
    player_score: i32,
    opponent_score: i32,
    crib_rank: &CribRankDiscardTables,
    board: &mut BoardModel,
    preserve_scoring_order: bool,
    model20: Option<&Model20ShowOutcomes<'_>>,
) -> Result<f64, String> {
    validate_forecast_mass(pegging.hist.entries.iter().map(|(_, weight)| *weight), "discard pegging")?;
    if !pegging.total_weight.is_finite() || pegging.total_weight <= 0.0 {
        return Err("discard pegging forecast has no positive finite total weight".into());
    }
    if let Some(show) = model20 {
        if show.cribs.len() != deck.len() || show.opponent_hands.len() != deck.len() {
            return Err("discard counting forecasts do not cover every cut".into());
        }
        for outcomes in &show.cribs {
            validate_forecast_mass(outcomes.iter().map(|(_, weight)| *weight), "discard crib")?;
        }
        for outcomes in show.opponent_hands {
            validate_forecast_mass(outcomes.iter().map(|(_, weight)| *weight), "discard opponent hand")?;
        }
    }
    let opponent_role = other_role(role);
    let next_role = other_role(role);
    // Card-conditioned forecasts replace the legacy normal prior entirely.
    let opponent_hand_distribution = if model20.is_none() {
        score_phase_distribution_for_phase(if opponent_role == Role::Dealer {
            ScorePhase::HandDealer
        } else {
            ScorePhase::HandPone
        })
    } else {
        Vec::new()
    };
    let pegging_weight_total = pegging.total_weight.max(1.0);
    let mut base_outcomes = WeightedPairI32::default();
    let mut ordered_outcomes: BTreeMap<(i32, i32, i32, i32), f64> = BTreeMap::new();
    for (cut_index, cut) in deck.iter().enumerate() {
        let own_hand_score = score_hand_rank_only(keep, *cut) as i32
            + score_flush_and_right_jack(keep, *cut, false) as i32;
        let dealer_heels = if cut.rank == 10 { 2 } else { 0 };
        let historical_crib;
        let (crib_outcomes, opponent_hand_distribution) = if let Some(show) = model20 {
            (&show.cribs[cut_index], &show.opponent_hands[cut_index])
        } else {
            let mut seen_cards = full_hand.to_vec();
            seen_cards.push(*cut);
            historical_crib =
                model13_crib_score_outcomes_for_cut(discard, *cut, role, &seen_cards, crib_rank);
            (&historical_crib, &opponent_hand_distribution)
        };
        let cut_weight = 1.0 / deck.len().max(1) as f64;
        for (crib_score, crib_weight) in crib_outcomes {
            for (opponent_hand_score, opponent_hand_weight) in opponent_hand_distribution {
                let weight = cut_weight * *crib_weight * *opponent_hand_weight;
                if preserve_scoring_order {
                    *ordered_outcomes
                        .entry((
                            own_hand_score,
                            *opponent_hand_score,
                            *crib_score,
                            dealer_heels,
                        ))
                        .or_insert(0.0) += weight;
                    continue;
                }
                let my_base = own_hand_score + if role == Role::Dealer { *crib_score } else { 0 };
                let opponent_base =
                    *opponent_hand_score + if role == Role::Dealer { 0 } else { *crib_score };
                add_weight_pair_i32(&mut base_outcomes, (my_base, opponent_base), weight);
            }
        }
    }

    let mut total = 0.0;
    let mut total_weight = 0.0;
    for ((my_pegging, opponent_pegging), pegging_weight) in &pegging.hist.entries {
        let normalized_pegging_weight = *pegging_weight / pegging_weight_total;
        if preserve_scoring_order {
            for ((own_hand, opponent_hand, crib_score, dealer_heels), outcome_weight) in
                &ordered_outcomes
            {
                let weight = normalized_pegging_weight * *outcome_weight;
                total += weight
                    * model13_ordered_current_hand_win_probability(
                        board,
                        player_score,
                        opponent_score,
                        role,
                        next_role,
                        *dealer_heels,
                        CurrentHandOutcome {
                            own_pegging: *my_pegging,
                            opponent_pegging: *opponent_pegging,
                            own_hand: *own_hand,
                            opponent_hand: *opponent_hand,
                        },
                        *crib_score,
                    );
                total_weight += weight;
            }
            continue;
        }
        for ((my_base, opponent_base), base_weight) in &base_outcomes.entries {
            let weight = normalized_pegging_weight * *base_weight;
            total += weight
                * board.future_win_probability_from_scores(
                    player_score + *my_pegging + *my_base,
                    opponent_score + *opponent_pegging + *opponent_base,
                    next_role,
                    ScorePhase::PeggingPone,
                );
            total_weight += weight;
        }
    }
    if !total_weight.is_finite() || total_weight <= 0.0 {
        return Err("discard forecast has no positive finite probability mass".into());
    }
    let probability = total / total_weight;
    if !probability.is_finite() || !(0.0..=1.0).contains(&probability) {
        return Err("discard forecast produced an invalid win probability".into());
    }
    Ok(probability)
}

fn validate_forecast_mass(weights: impl Iterator<Item = f64>, context: &str) -> Result<(), String> {
    let mut total = 0.0;
    for weight in weights {
        if !weight.is_finite() || weight < 0.0 {
            return Err(format!("{context} forecast contains an invalid probability weight"));
        }
        total += weight;
    }
    if !total.is_finite() || total <= 0.0 {
        return Err(format!("{context} forecast has no positive finite probability mass"));
    }
    Ok(())
}

fn model13_crib_score_outcomes_for_cut(
    discard: &[Card],
    cut: Card,
    role: Role,
    seen_cards: &[Card],
    crib_rank: &CribRankDiscardTables,
) -> Vec<(i32, f64)> {
    crib_score_outcomes_for_cut(discard, cut, role, seen_cards, crib_rank, None)
}

fn crib_score_outcomes_for_cut(
    discard: &[Card],
    cut: Card,
    role: Role,
    seen_cards: &[Card],
    crib_rank: &CribRankDiscardTables,
    suit_rates: Option<&crate::model20_discards::SuitedDiscardRates>,
) -> Vec<(i32, f64)> {
    if let Some(table) = &crib_rank.indexed {
        return table.outcomes(discard, cut, role, seen_cards, suit_rates);
    }
    let discard_key = rank_count_key(&rank_counts(discard));
    let Some(entry) = crib_rank.histogram(role_index(role), &discard_key, cut.rank) else {
        let fallback = model13_rank_cut_crib_score(discard, role, cut, crib_rank) as i32
            + score_flush_and_right_jack(discard, cut, true) as i32;
        return vec![(fallback, 1.0)];
    };
    let seen = card_id_set(seen_cards);
    let available = full_deck()
        .into_iter()
        .filter(|card| !seen[card.id as usize])
        .collect::<Vec<_>>();
    let mut outcomes: BTreeMap<i32, f64> = BTreeMap::new();
    let mut total_weight = 0.0;
    for opponent_discard in &entry.opponent_discards {
        let suited_discards = cards_for_rank_counts(&available, &opponent_discard.ranks);
        if suited_discards.is_empty() {
            continue;
        }
        if let Some(rates) = suit_rates {
            let suited_count = suited_discards
                .iter()
                .filter(|pair| pair[0].suit == pair[1].suit)
                .count();
            let unsuited_count = suited_discards.len() - suited_count;
            let (suited_weight, unsuited_weight) = model20_discard_suit_weights(
                &opponent_discard.ranks,
                opponent_discard.weight,
                rates,
                suited_count,
                unsuited_count,
            );
            for pair in suited_discards {
                let weight = if pair[0].suit == pair[1].suit {
                    suited_weight / suited_count as f64
                } else {
                    unsuited_weight / unsuited_count as f64
                };
                let score = opponent_discard.rank_score + crib_suit_bonus(discard, &pair, cut);
                if weight <= 0.0 {
                    continue;
                }
                *outcomes.entry(score).or_insert(0.0) += weight;
                total_weight += weight;
            }
            continue;
        }
        let suited_weight = opponent_discard.weight / suited_discards.len() as f64;
        for suited_discard in suited_discards {
            let score =
                opponent_discard.rank_score + crib_suit_bonus(discard, &suited_discard, cut);
            *outcomes.entry(score).or_insert(0.0) += suited_weight;
            total_weight += suited_weight;
        }
    }
    if total_weight == 0.0 {
        let fallback = model13_rank_cut_crib_score(discard, role, cut, crib_rank) as i32
            + score_flush_and_right_jack(discard, cut, true) as i32;
        return vec![(fallback, 1.0)];
    }
    normalized_score_outcomes(&outcomes, total_weight)
}

fn recommend_discard_model143(input: &DecisionInput, root: &str) -> Result<Decision, String> {
    let tables = runtime_tables(root)?;
    let pairwise14 = tables.pairwise14()?;
    let hold = tables.hold()?;
    let crib_rank = tables.crib_rank()?;
    let crib_tripolicy14 = tables.crib_tripolicy14()?;
    let mut seen_cards = [false; 52];
    for card in &input.ai_hand {
        seen_cards[card.id as usize] = true;
    }
    let deck: Vec<Card> = full_deck()
        .into_iter()
        .filter(|card| !seen_cards[card.id as usize])
        .collect();
    let role = input.role;
    let opponent_role = other_role(role);
    let next_role = other_role(role);
    let cut_options = cut_rank_options(&deck);
    let crib_flush_bonus_by_suit = crib_flush_bonuses_by_suit(&input.ai_hand);
    let mut board = BoardModel::new();
    let mut memo = DiscardMemo::default();
    let mut recommended: Option<(Vec<Card>, CandidateEvaluation)> = None;

    for discard_indices in crate::cards::combinations_indices(input.ai_hand.len(), 2) {
        let mut is_discarded = vec![false; input.ai_hand.len()];
        for index in &discard_indices {
            is_discarded[*index] = true;
        }
        let discard: Vec<Card> = discard_indices
            .iter()
            .map(|index| input.ai_hand[*index])
            .collect();
        let keep: Vec<Card> = input
            .ai_hand
            .iter()
            .enumerate()
            .filter_map(|(index, card)| {
                if is_discarded[index] {
                    None
                } else {
                    Some(*card)
                }
            })
            .collect();
        let Some(evaluation) = evaluate_discard_candidate_model143(
            &input.ai_hand,
            &keep,
            &discard,
            &deck,
            &cut_options,
            role,
            opponent_role,
            next_role,
            input.ai_score,
            input.human_score,
            &crib_flush_bonus_by_suit,
            pairwise14,
            hold,
            crib_tripolicy14,
            crib_rank,
            &mut memo,
            &mut board,
        ) else {
            continue;
        };
        let should_replace = match &recommended {
            None => true,
            Some((_, current)) => {
                evaluation.win_probability > current.win_probability
                    || (evaluation.win_probability == current.win_probability
                        && evaluation.total_ev > current.total_ev)
            }
        };
        if should_replace {
            recommended = Some((discard, evaluation));
        }
    }

    let Some((discard, evaluation)) = recommended else {
        return Err("no 14.3 discard candidate evaluated".to_string());
    };
    Ok(Decision::Discard {
        card_ids: discard.iter().map(|card| card.id).collect(),
        best_lead: if evaluation.best_lead >= 0 {
            Some(evaluation.best_lead as u8)
        } else {
            None
        },
        ev: Some(evaluation.total_ev),
        win_probability: Some(evaluation.win_probability),
    })
}

#[allow(clippy::too_many_arguments)]
fn evaluate_discard_candidate_model143(
    full_hand: &[Card],
    keep: &[Card],
    discard: &[Card],
    deck: &[Card],
    cut_options: &[CutRankOption],
    role: Role,
    opponent_role: Role,
    next_role: Role,
    player_score: i32,
    opponent_score: i32,
    crib_flush_bonus_by_suit: &[f64; 4],
    pairwise14: &PairwiseTable,
    hold: &Model13HoldTable,
    crib_tripolicy14: &CribTripolicyTable,
    crib_rank: &CribRankDiscardTables,
    memo: &mut DiscardMemo,
    board: &mut BoardModel,
) -> Option<CandidateEvaluation> {
    let pegging_options = model143_pegging_discard_options(keep, role, full_hand, pairwise14);
    if pegging_options.is_empty() {
        return None;
    }
    let mut best: Option<CandidateEvaluation> = None;
    for crib_policy in [
        TripolicyPolicy::Ev,
        TripolicyPolicy::On,
        TripolicyPolicy::Off,
    ] {
        let (hand_score, crib_score) = model143_rank_cut_discard_scores(
            keep,
            discard,
            deck,
            role,
            crib_policy,
            crib_flush_bonus_by_suit,
            crib_tripolicy14,
            crib_rank,
        );
        for pegging in &pegging_options {
            let net_pegging = pegging.my_ev - pegging.opponent_ev;
            let total_ev = (if role == Role::Dealer {
                hand_score + crib_score
            } else {
                hand_score - crib_score
            }) + net_pegging;
            let win_probability = model143_discard_candidate_win_probability(
                full_hand,
                keep,
                discard,
                cut_options,
                role,
                opponent_role,
                next_role,
                pegging,
                crib_policy,
                player_score,
                opponent_score,
                hold,
                crib_tripolicy14,
                crib_rank,
                memo,
                board,
            );
            let candidate = CandidateEvaluation {
                win_probability,
                total_ev,
                best_lead: pegging.best_lead,
            };
            let should_replace = match &best {
                None => true,
                Some(current) => {
                    candidate.win_probability > current.win_probability
                        || (candidate.win_probability == current.win_probability
                            && candidate.total_ev > current.total_ev)
                        || (candidate.win_probability == current.win_probability
                            && candidate.total_ev == current.total_ev
                            && lead_tie_value(candidate.best_lead)
                                < lead_tie_value(current.best_lead))
                }
            };
            if should_replace {
                best = Some(candidate);
            }
        }
    }
    best
}

fn model143_rank_cut_discard_scores(
    keep: &[Card],
    discard: &[Card],
    deck: &[Card],
    role: Role,
    crib_policy: TripolicyPolicy,
    crib_flush_bonus_by_suit: &[f64; 4],
    crib_tripolicy: &CribTripolicyTable,
    crib_rank: &CribRankDiscardTables,
) -> (f64, f64) {
    let mut hand_total = 0.0;
    let mut crib_total = 0.0;
    for cut in deck {
        hand_total += score_hand_rank_only(keep, *cut) as f64
            + score_flush_and_right_jack(keep, *cut, false) as f64;
        crib_total += model143_rank_cut_crib_score(
            discard,
            role,
            *cut,
            crib_policy,
            crib_tripolicy,
            crib_rank,
        );
    }
    let count = deck.len().max(1) as f64;
    (
        hand_total / count,
        (crib_total / count) + expected_crib_flush_bonus(discard, crib_flush_bonus_by_suit),
    )
}

fn model143_rank_cut_crib_score(
    discard: &[Card],
    role: Role,
    cut: Card,
    crib_policy: TripolicyPolicy,
    crib_tripolicy: &CribTripolicyTable,
    crib_rank: &CribRankDiscardTables,
) -> f64 {
    let discard_key = rank_count_key(&rank_counts(discard));
    crib_tripolicy
        .entry(role_index(role), &discard_key, cut.rank, crib_policy)
        .map(|entry| entry.average as f64)
        .or_else(|| crib_rank.rank_score(role_index(role), &discard_key, cut.rank))
        .unwrap_or(0.0)
}

fn model143_pegging_discard_options(
    keep: &[Card],
    role: Role,
    known_cards: &[Card],
    pairwise: &PairwiseTable,
) -> Vec<Model13PeggingOption> {
    let mut options = Vec::new();
    for policy in [
        TripolicyPolicy::Ev,
        TripolicyPolicy::On,
        TripolicyPolicy::Off,
    ] {
        if role == Role::Dealer {
            if let Some(summary) = aggregate_pairwise_pegging_summary_policy(
                keep,
                role,
                known_cards,
                None,
                pairwise,
                policy,
            ) {
                options.push(summary);
            }
            continue;
        }
        let keep_ranks = rank_counts(keep);
        for lead_rank in legal_peg_ranks(&keep_ranks, 0) {
            if let Some(summary) = aggregate_pairwise_pegging_summary_policy(
                keep,
                role,
                known_cards,
                Some(lead_rank),
                pairwise,
                policy,
            ) {
                options.push(summary);
            }
        }
    }
    options
}

#[allow(clippy::too_many_arguments)]
fn model143_discard_candidate_win_probability(
    full_hand: &[Card],
    keep: &[Card],
    discard: &[Card],
    cut_options: &[CutRankOption],
    role: Role,
    opponent_role: Role,
    next_role: Role,
    pegging: &Model13PeggingOption,
    crib_policy: TripolicyPolicy,
    player_score: i32,
    opponent_score: i32,
    hold: &Model13HoldTable,
    crib_tripolicy14: &CribTripolicyTable,
    crib_rank: &CribRankDiscardTables,
    memo: &mut DiscardMemo,
    board: &mut BoardModel,
) -> f64 {
    let pegging_weight_total = pegging.total_weight.max(1.0);
    let mut base_outcomes = WeightedPairI32::default();
    let available_cards = full_deck()
        .into_iter()
        .filter(|card| !full_hand.iter().any(|held| held.id == card.id))
        .collect::<Vec<_>>();
    for cut in cut_options {
        let own_hand_score = (score_hand_rank_only(keep, cut.card) as f64
            + expected_known_hand_suit_bonus_for_cut_rank(keep, cut, false))
        .round() as i32;
        let opponent_distribution = model143_opponent_hand_distribution_for_cut_rank(
            full_hand,
            cut,
            opponent_role,
            &available_cards,
            hold,
            memo,
        );
        let crib_outcomes = model143_crib_score_outcomes_for_cut_rank(
            discard,
            role,
            cut,
            full_hand,
            crib_tripolicy14,
            crib_rank,
            crib_policy,
        );
        for (crib_score, crib_weight) in &crib_outcomes {
            for (opponent_hand_score, opponent_hand_weight) in &opponent_distribution {
                let my_base = own_hand_score + if role == Role::Dealer { *crib_score } else { 0 };
                let opponent_base =
                    *opponent_hand_score + if role == Role::Dealer { 0 } else { *crib_score };
                add_weight_pair_i32(
                    &mut base_outcomes,
                    (my_base, opponent_base),
                    cut.weight * *crib_weight * *opponent_hand_weight,
                );
            }
        }
    }

    let mut total = 0.0;
    let mut total_weight = 0.0;
    for ((my_pegging, opponent_pegging), pegging_weight) in &pegging.hist.entries {
        let normalized_pegging_weight = *pegging_weight / pegging_weight_total;
        for ((my_base, opponent_base), base_weight) in &base_outcomes.entries {
            let weight = normalized_pegging_weight * *base_weight;
            total += weight
                * board.future_win_probability_from_scores(
                    player_score + *my_pegging + *my_base,
                    opponent_score + *opponent_pegging + *opponent_base,
                    next_role,
                    ScorePhase::PeggingPone,
                );
            total_weight += weight;
        }
    }
    if total_weight > 0.0 {
        total / total_weight
    } else {
        0.5
    }
}

fn model143_opponent_hand_distribution_for_cut_rank(
    full_hand: &[Card],
    cut: &CutRankOption,
    opponent_role: Role,
    available_cards: &[Card],
    hold: &Model13HoldTable,
    memo: &mut DiscardMemo,
) -> Vec<(i32, f64)> {
    let cache_key = format!(
        "14.3:{}:{}:{}:{}",
        role_name(opponent_role),
        card_set_key(full_hand),
        cut.rank,
        cut.cards
            .iter()
            .map(|card| card.id.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    if let Some(cached) = memo.opponent_hand_score_outcomes.get(&cache_key) {
        return cached.clone();
    }
    let mut available_ranks = remaining_rank_counts(full_hand);
    available_ranks[cut.rank as usize] = available_ranks[cut.rank as usize].saturating_sub(1);
    let opponent_hands =
        opponent_rank_hands_for_engine(&available_ranks, 4, &[], opponent_role, hold, true);
    let mut outcomes: BTreeMap<i32, f64> = BTreeMap::new();
    let mut total_weight = 0.0;
    for hand in opponent_hands {
        let rank_only_hand = cards_for_rank_counts_for_scoring(&hand.ranks);
        let score = score_hand_rank_only(&rank_only_hand, cut.card) as f64
            + expected_rank_hand_suit_bonus_for_cut_rank(&hand.ranks, cut, available_cards);
        *outcomes.entry(score.round() as i32).or_insert(0.0) += hand.weight;
        total_weight += hand.weight;
    }
    let result = if total_weight > 0.0 {
        normalized_score_outcomes(&outcomes, total_weight)
    } else {
        vec![(
            score_phase_average(if opponent_role == Role::Dealer {
                ScorePhase::HandDealer
            } else {
                ScorePhase::HandPone
            })
            .round() as i32,
            1.0,
        )]
    };
    memo.opponent_hand_score_outcomes
        .insert(cache_key, result.clone());
    result
}

#[allow(clippy::too_many_arguments)]
fn model143_crib_score_outcomes_for_cut_rank(
    discard: &[Card],
    role: Role,
    cut: &CutRankOption,
    seen_cards: &[Card],
    crib_tripolicy: &CribTripolicyTable,
    crib_rank: &CribRankDiscardTables,
    policy: TripolicyPolicy,
) -> Vec<(i32, f64)> {
    let discard_key = rank_count_key(&rank_counts(discard));
    let Some(entry) = crib_tripolicy.entry(role_index(role), &discard_key, cut.rank, policy) else {
        let fallback = model143_rank_cut_crib_score(
            discard,
            role,
            cut.card,
            policy,
            crib_tripolicy,
            crib_rank,
        ) + expected_known_hand_suit_bonus_for_cut_rank(discard, cut, true);
        return vec![(fallback.round() as i32, 1.0)];
    };
    let mut available_ranks = remaining_rank_counts(seen_cards);
    available_ranks[cut.rank as usize] = available_ranks[cut.rank as usize].saturating_sub(1);
    let available_cards = full_deck()
        .into_iter()
        .filter(|card| !seen_cards.iter().any(|seen| seen.id == card.id))
        .collect::<Vec<_>>();
    let mut outcomes: BTreeMap<i32, f64> = BTreeMap::new();
    let mut total_weight = 0.0;
    for opponent_discard in &entry.opponent_discards {
        let availability_scale = rank_combination_count(&opponent_discard.ranks, &available_ranks)
            / rank_combination_count(&opponent_discard.ranks, &[4u8; 13]).max(1.0);
        let adjusted_weight = opponent_discard.weight as f64 * availability_scale;
        if adjusted_weight <= 0.0 {
            continue;
        }
        let score = opponent_discard.rank_score as f64
            + expected_crib_suit_bonus_for_cut_rank(
                discard,
                &opponent_discard.ranks,
                cut,
                &available_cards,
            );
        *outcomes.entry(score.round() as i32).or_insert(0.0) += adjusted_weight;
        total_weight += adjusted_weight;
    }
    if total_weight == 0.0 {
        let fallback = model143_rank_cut_crib_score(
            discard,
            role,
            cut.card,
            policy,
            crib_tripolicy,
            crib_rank,
        ) + expected_known_hand_suit_bonus_for_cut_rank(discard, cut, true);
        return vec![(fallback.round() as i32, 1.0)];
    }
    normalized_score_outcomes(&outcomes, total_weight)
}

fn model13_pegging_discard_options(
    keep: &[Card],
    role: Role,
    known_cards: &[Card],
    pairwise: &PairwiseTable,
) -> Vec<Model13PeggingOption> {
    if role == Role::Dealer {
        return aggregate_pairwise_pegging_summary(keep, role, known_cards, None, pairwise)
            .into_iter()
            .collect();
    }
    let keep_ranks = rank_counts(keep);
    let mut best: Option<Model13PeggingOption> = None;
    for lead_rank in legal_peg_ranks(&keep_ranks, 0) {
        let Some(summary) =
            aggregate_pairwise_pegging_summary(keep, role, known_cards, Some(lead_rank), pairwise)
        else {
            continue;
        };
        let should_replace = match &best {
            None => true,
            Some(current) => compare_model13_lead_summary(&summary, current) > 0,
        };
        if should_replace {
            best = Some(summary);
        }
    }
    best.into_iter().collect()
}

fn aggregate_pairwise_pegging_summary(
    keep: &[Card],
    role: Role,
    known_cards: &[Card],
    lead_rank: Option<u8>,
    pairwise: &PairwiseTable,
) -> Option<Model13PeggingOption> {
    let keep_key = rank_count_key(&rank_counts(keep));
    let keep_id = pairwise.keep_id_by_key.get(&keep_key).copied()?;
    let available = remaining_rank_counts(known_cards);
    let range = if role == Role::Dealer {
        pairwise.dealer_record_range(keep_id)?
    } else {
        pairwise.pone_record_range(keep_id, lead_rank? as usize)?
    };
    let mut hist = WeightedPairI32::default();
    let mut total_weight = 0.0;
    let mut my_total = 0.0;
    let mut opponent_total = 0.0;
    for index in range {
        let record = if role == Role::Dealer {
            pairwise.dealer_record(index)?
        } else {
            pairwise.pone_record(index)?
        };
        let weight = pairwise.opponent_keep_weight(&available, record.opponent_keep_id as usize);
        if weight <= 0.0 {
            continue;
        }
        let my_pegging = record.my_pegging as i32;
        let opponent_pegging = record.opponent_pegging as i32;
        add_weight_pair_i32(&mut hist, (my_pegging, opponent_pegging), weight);
        total_weight += weight;
        my_total += my_pegging as f64 * weight;
        opponent_total += opponent_pegging as f64 * weight;
    }
    if total_weight == 0.0 {
        return None;
    }
    Some(Model13PeggingOption {
        my_ev: my_total / total_weight,
        opponent_ev: opponent_total / total_weight,
        best_lead: lead_rank.map(|rank| rank as i8).unwrap_or(-1),
        hist,
        total_weight,
    })
}

fn aggregate_pairwise_pegging_summary_policy(
    keep: &[Card],
    role: Role,
    known_cards: &[Card],
    lead_rank: Option<u8>,
    pairwise: &PairwiseTable,
    policy: TripolicyPolicy,
) -> Option<Model13PeggingOption> {
    let keep_key = rank_count_key(&rank_counts(keep));
    let keep_id = pairwise.keep_id_by_key.get(&keep_key).copied()?;
    let available = remaining_rank_counts(known_cards);
    let range = if role == Role::Dealer {
        pairwise.dealer_record_range(keep_id)?
    } else {
        pairwise.pone_record_range(keep_id, lead_rank? as usize)?
    };
    let mut hist = WeightedPairI32::default();
    let mut total_weight = 0.0;
    let mut my_total = 0.0;
    let mut opponent_total = 0.0;
    for index in range {
        let record = if role == Role::Dealer {
            pairwise.dealer_record_for_policy(index, policy)?
        } else {
            pairwise.pone_record_for_policy(index, policy)?
        };
        let weight = pairwise.opponent_keep_weight(&available, record.opponent_keep_id as usize);
        if weight <= 0.0 {
            continue;
        }
        let my_pegging = record.my_pegging as i32;
        let opponent_pegging = record.opponent_pegging as i32;
        add_weight_pair_i32(&mut hist, (my_pegging, opponent_pegging), weight);
        total_weight += weight;
        my_total += my_pegging as f64 * weight;
        opponent_total += opponent_pegging as f64 * weight;
    }
    if total_weight == 0.0 {
        return None;
    }
    Some(Model13PeggingOption {
        my_ev: my_total / total_weight,
        opponent_ev: opponent_total / total_weight,
        best_lead: lead_rank.map(|rank| rank as i8).unwrap_or(-1),
        hist,
        total_weight,
    })
}

fn compare_model13_lead_summary(
    candidate: &Model13PeggingOption,
    current: &Model13PeggingOption,
) -> i32 {
    let candidate_net = candidate.my_ev - candidate.opponent_ev;
    let current_net = current.my_ev - current.opponent_ev;
    if candidate_net > current_net {
        return 1;
    }
    if candidate_net < current_net {
        return -1;
    }
    if candidate.my_ev > current.my_ev {
        return 1;
    }
    if candidate.my_ev < current.my_ev {
        return -1;
    }
    let candidate_value = if candidate.best_lead >= 0 {
        peg_card_for_rank(candidate.best_lead as u8).value
    } else {
        0
    };
    let current_value = if current.best_lead >= 0 {
        peg_card_for_rank(current.best_lead as u8).value
    } else {
        0
    };
    current_value.cmp(&candidate_value) as i32
}

fn crib_flush_bonuses_by_suit(hand: &[Card]) -> [f64; 4] {
    const CRIB_FLUSH_BONUS_BY_SUIT_COUNT: [f64; 7] = [
        0.094202898551,
        0.072463768116,
        0.054347826087,
        0.0395256917,
        0.02766798419,
        0.018445322793,
        0.011528326746,
    ];
    let mut suit_counts = [0usize; 4];
    for card in hand {
        suit_counts[card.suit as usize] += 1;
    }
    let mut bonuses = [0.0; 4];
    for suit in 0..4 {
        bonuses[suit] = *CRIB_FLUSH_BONUS_BY_SUIT_COUNT
            .get(suit_counts[suit])
            .unwrap_or(&0.0);
    }
    bonuses
}

fn expected_crib_flush_bonus(discard: &[Card], crib_flush_bonus_by_suit: &[f64; 4]) -> f64 {
    if discard.len() != 2 || discard[0].suit != discard[1].suit {
        return 0.0;
    }
    crib_flush_bonus_by_suit[discard[0].suit as usize]
}

fn card_id_set(cards: &[Card]) -> [bool; 52] {
    let mut seen = [false; 52];
    for card in cards {
        seen[card.id as usize] = true;
    }
    seen
}

#[derive(Clone)]
struct CandidateEvaluation {
    win_probability: f64,
    total_ev: f64,
    best_lead: i8,
}

fn empirical_discard_candidate_groups(
    hand: &[Card],
    opponent_role: Role,
    cut_options: &[CutRankOption],
    deck: &[Card],
    table: &EmpiricalDiscardKeepTable,
    memo: &mut DiscardMemo,
    group_equivalent_candidates: bool,
) -> Vec<DiscardCandidateGroup> {
    let mut groups: Vec<DiscardCandidateGroup> = Vec::new();
    let base_available_ranks = remaining_rank_counts(hand);
    for discard_indices in crate::cards::combinations_indices(hand.len(), 2) {
        let mut is_discarded = vec![false; hand.len()];
        for index in &discard_indices {
            is_discarded[*index] = true;
        }
        let discard: Vec<Card> = discard_indices.iter().map(|index| hand[*index]).collect();
        let keep: Vec<Card> = hand
            .iter()
            .enumerate()
            .filter_map(|(index, card)| {
                if is_discarded[index] {
                    None
                } else {
                    Some(*card)
                }
            })
            .collect();
        let key = if group_equivalent_candidates {
            empirical_discard_candidate_equivalence_key(
                &keep,
                &discard,
                opponent_role,
                cut_options,
                deck,
                &base_available_ranks,
                table,
                memo,
            )
        } else {
            card_set_key(&discard)
        };
        if !groups.iter().any(|group| group.key == key) {
            groups.push(DiscardCandidateGroup { key, discard, keep });
        }
    }
    groups
}

#[allow(clippy::too_many_arguments)]
fn empirical_discard_candidate_equivalence_key(
    keep: &[Card],
    discard: &[Card],
    opponent_role: Role,
    cut_options: &[CutRankOption],
    deck: &[Card],
    base_available_ranks: &[u8; 13],
    table: &EmpiricalDiscardKeepTable,
    memo: &mut DiscardMemo,
) -> String {
    let keep_ranks = rank_counts(keep);
    let keep_key = rank_count_key(&keep_ranks);
    let discard_key = rank_count_key(&rank_counts(discard));
    let mut parts = vec![
        format!("keep={}", keep_key),
        format!("discard={}", discard_key),
    ];
    for cut in cut_options {
        if base_available_ranks[cut.rank as usize] == 0 {
            continue;
        }
        let mut available_ranks = *base_available_ranks;
        available_ranks[cut.rank as usize] = available_ranks[cut.rank as usize].saturating_sub(1);
        let own_hand = empirical_own_hand_score_outcomes_for_cut_rank(keep, &keep_key, cut, memo);
        let crib = empirical_crib_score_outcomes_for_cut_rank(
            discard,
            opponent_role,
            cut,
            &available_ranks,
            deck,
            table,
            memo,
        );
        parts.push(format!(
            "{}:own={};crib={}",
            cut.rank,
            empirical_score_outcome_signature(&own_hand.outcomes),
            empirical_score_outcome_signature(&crib.outcomes),
        ));
    }
    parts.join("|")
}

fn empirical_score_outcome_signature(outcomes: &[(i32, f64)]) -> String {
    outcomes
        .iter()
        .map(|(score, weight)| format!("{}:{}", score, weight))
        .collect::<Vec<_>>()
        .join(",")
}

#[allow(clippy::too_many_arguments)]
fn evaluate_discard_candidate(
    full_hand: &[Card],
    keep: &[Card],
    discard: &[Card],
    role: Role,
    opponent_role: Role,
    next_role: Role,
    empirical: &EmpiricalDiscardKeepTable,
    pairwise: &PairwiseTable,
    cut_options: &[CutRankOption],
    deck: &[Card],
    player_score: i32,
    opponent_score: i32,
    ordered_current_hand_scoring: bool,
    memo: &mut DiscardMemo,
    board: &mut BoardModel,
) -> Option<CandidateEvaluation> {
    let keep_ranks = rank_counts(keep);
    let keep_key = rank_count_key(&keep_ranks);
    let base_available_ranks = remaining_rank_counts(full_hand);
    let mut lead_evaluations: BTreeMap<i8, LeadEvaluation> = BTreeMap::new();

    for cut in cut_options {
        if base_available_ranks[cut.rank as usize] == 0 {
            continue;
        }
        let mut available_ranks = base_available_ranks;
        available_ranks[cut.rank as usize] = available_ranks[cut.rank as usize].saturating_sub(1);
        let own_hand = empirical_own_hand_score_outcomes_for_cut_rank(keep, &keep_key, cut, memo);
        if own_hand.outcomes.is_empty() {
            continue;
        }
        let crib = empirical_crib_score_outcomes_for_cut_rank(
            discard,
            opponent_role,
            cut,
            &available_ranks,
            deck,
            empirical,
            memo,
        );
        if crib.outcomes.is_empty() {
            continue;
        }
        let lead_cut_outcomes = empirical_keep_lead_outcomes_for_cut_rank(
            &keep_ranks,
            &keep_key,
            role,
            opponent_role,
            cut,
            &available_ranks,
            deck,
            &own_hand.outcomes,
            pairwise,
            empirical,
            memo,
            ordered_current_hand_scoring,
        );
        for (lead_rank, lead_cut) in lead_cut_outcomes {
            if lead_cut.total_weight == 0.0 {
                continue;
            }
            let accumulator = lead_evaluations.entry(lead_rank).or_default();
            accumulator.total_weight += lead_cut.total_weight * cut.weight;
            accumulator.own_hand_total += lead_cut.own_hand_total * cut.weight;
            accumulator.opponent_hand_total += lead_cut.opponent_hand_total * cut.weight;
            accumulator.crib_total += crib.average * lead_cut.total_weight * cut.weight;
            accumulator.own_pegging_total += lead_cut.own_pegging_total * cut.weight;
            accumulator.opponent_pegging_total += lead_cut.opponent_pegging_total * cut.weight;
            if ordered_current_hand_scoring {
                for (outcome, outcome_weight) in lead_cut.current_hand_outcomes.entries {
                    for (crib_score, crib_weight) in &crib.outcomes {
                        let scenario_weight = outcome_weight * *crib_weight * cut.weight;
                        accumulator.ordered_win_probability_total += scenario_weight
                            * ordered_current_hand_win_probability(
                                board,
                                player_score,
                                opponent_score,
                                role,
                                next_role,
                                outcome,
                                *crib_score,
                            );
                    }
                }
            } else {
                for ((own_base, opponent_base), base_weight) in lead_cut.base_outcomes.entries {
                    for (crib_score, crib_weight) in &crib.outcomes {
                        let own_round_score =
                            own_base + if role == Role::Dealer { *crib_score } else { 0 };
                        let opponent_round_score =
                            opponent_base + if role == Role::Dealer { 0 } else { *crib_score };
                        let scenario_weight = base_weight * *crib_weight * cut.weight;
                        let key = score_pair_i32(
                            player_score + own_round_score,
                            opponent_score + opponent_round_score,
                        );
                        add_weight_pair_u8(
                            &mut accumulator.win_probability_outcomes,
                            key,
                            scenario_weight,
                        );
                    }
                }
            }
        }
    }

    let mut best: Option<CandidateEvaluation> = None;
    for (lead_rank, accumulator) in lead_evaluations {
        if accumulator.total_weight == 0.0 {
            continue;
        }
        let hand_score = accumulator.own_hand_total / accumulator.total_weight;
        let crib_score = accumulator.crib_total / accumulator.total_weight;
        let net_pegging = (accumulator.own_pegging_total - accumulator.opponent_pegging_total)
            / accumulator.total_weight;
        let total_ev = (if role == Role::Dealer {
            hand_score + crib_score
        } else {
            hand_score - crib_score
        }) + net_pegging;
        let win_probability_total = if ordered_current_hand_scoring {
            accumulator.ordered_win_probability_total
        } else {
            accumulator
                .win_probability_outcomes
                .entries
                .iter()
                .map(|((my_score, future_opponent_score), weight)| {
                    *weight
                        * board.future_win_probability_from_scores(
                            i32::from(*my_score),
                            i32::from(*future_opponent_score),
                            next_role,
                            ScorePhase::PeggingPone,
                        )
                })
                .sum()
        };
        let win_probability = win_probability_total / accumulator.total_weight;
        let candidate = CandidateEvaluation {
            win_probability,
            total_ev,
            best_lead: lead_rank,
        };
        let should_replace = match &best {
            None => true,
            Some(current) => {
                candidate.win_probability > current.win_probability
                    || (candidate.win_probability == current.win_probability
                        && candidate.total_ev > current.total_ev)
                    || (candidate.win_probability == current.win_probability
                        && candidate.total_ev == current.total_ev
                        && lead_tie_value(candidate.best_lead) < lead_tie_value(current.best_lead))
            }
        };
        if should_replace {
            best = Some(candidate);
        }
    }
    best
}

#[allow(clippy::too_many_arguments)]
fn model13_ordered_current_hand_win_probability(
    board: &mut BoardModel,
    player_score: i32,
    opponent_score: i32,
    role: Role,
    next_role: Role,
    dealer_heels: i32,
    outcome: CurrentHandOutcome,
    crib_score: i32,
) -> f64 {
    let after_heels_my = player_score
        + if role == Role::Dealer {
            dealer_heels
        } else {
            0
        };
    let after_heels_opponent = opponent_score
        + if role == Role::Dealer {
            0
        } else {
            dealer_heels
        };
    if after_heels_my >= 121 {
        return 1.0;
    }
    if after_heels_opponent >= 121 {
        return 0.0;
    }
    ordered_current_hand_win_probability(
        board,
        after_heels_my,
        after_heels_opponent,
        role,
        next_role,
        outcome,
        crib_score,
    )
}

#[allow(clippy::too_many_arguments)]
fn ordered_current_hand_win_probability(
    board: &mut BoardModel,
    player_score: i32,
    opponent_score: i32,
    role: Role,
    next_role: Role,
    outcome: CurrentHandOutcome,
    crib_score: i32,
) -> f64 {
    if player_score >= 121 {
        return 1.0;
    }
    if opponent_score >= 121 {
        return 0.0;
    }

    // The pairwise table retains only aggregate pegging totals, not the
    // card-by-card scoring chronology. A one-sided count-out is exact; when
    // both aggregates cross 121, retain 15.2's neutral joint ambiguity rule.
    let mut my_score = player_score + outcome.own_pegging;
    let mut their_score = opponent_score + outcome.opponent_pegging;
    match (my_score >= 121, their_score >= 121) {
        (true, false) => return 1.0,
        (false, true) => return 0.0,
        (true, true) => return 0.5,
        (false, false) => {}
    }

    // Pone counts first, regardless of which side is the model perspective.
    if role == Role::Pone {
        my_score += outcome.own_hand;
        if my_score >= 121 {
            return 1.0;
        }
    } else {
        their_score += outcome.opponent_hand;
        if their_score >= 121 {
            return 0.0;
        }
    }

    // Dealer counts only if pone did not go out.
    if role == Role::Dealer {
        my_score += outcome.own_hand;
        if my_score >= 121 {
            return 1.0;
        }
    } else {
        their_score += outcome.opponent_hand;
        if their_score >= 121 {
            return 0.0;
        }
    }

    // The dealer's crib is the final scoring event in the current hand.
    if role == Role::Dealer {
        my_score += crib_score;
        if my_score >= 121 {
            return 1.0;
        }
    } else {
        their_score += crib_score;
        if their_score >= 121 {
            return 0.0;
        }
    }

    board.future_win_probability_from_scores(
        my_score,
        their_score,
        next_role,
        ScorePhase::PeggingPone,
    )
}

#[allow(clippy::too_many_arguments)]
fn empirical_keep_lead_outcomes_for_cut_rank(
    keep_ranks: &[u8; 13],
    keep_key: &str,
    role: Role,
    opponent_role: Role,
    cut: &CutRankOption,
    available_ranks: &[u8; 13],
    available_cards: &[Card],
    own_hand_outcomes: &[(i32, f64)],
    pairwise: &PairwiseTable,
    table: &EmpiricalDiscardKeepTable,
    memo: &mut DiscardMemo,
    ordered_current_hand_scoring: bool,
) -> BTreeMap<i8, LeadCutAccumulator> {
    let role_table = empirical_role(table, opponent_role);
    let cache_key = format!(
        "{}:{}",
        role_name(opponent_role),
        rank_count_key(available_ranks)
    );
    let entries = adjusted_empirical_entries(
        &role_table.keeps,
        available_ranks,
        &mut memo.adjusted_keeps,
        &cache_key,
        4,
        0.0,
    );
    let mut lead_outcomes: BTreeMap<i8, LeadCutAccumulator> = BTreeMap::new();
    for entry in entries {
        let opponent_hand_outcomes =
            empirical_opponent_hand_score_outcomes_for_cut_rank(&entry, cut, available_cards, memo);
        if opponent_hand_outcomes.is_empty() {
            continue;
        }
        let pegging_options_key = format!("{}:{}:{}", role_name(role), keep_key, entry.key);
        let pegging_options = if let Some(cached) = memo.pegging_options.get(&pegging_options_key) {
            cached.clone()
        } else {
            let options =
                pairwise_pegging_options_for_keeps(pairwise, keep_ranks, role, &entry.ranks);
            memo.pegging_options
                .insert(pegging_options_key, options.clone());
            options
        };
        if pegging_options.is_empty() {
            continue;
        }
        for pegging in pegging_options {
            let accumulator = lead_outcomes.entry(pegging.lead_rank).or_default();
            for (opponent_hand_score, opponent_hand_weight) in &opponent_hand_outcomes {
                for (own_hand_score, own_hand_weight) in own_hand_outcomes {
                    let weight = entry.weight * *opponent_hand_weight * *own_hand_weight;
                    if ordered_current_hand_scoring {
                        add_weight_current_hand_outcome(
                            &mut accumulator.current_hand_outcomes,
                            CurrentHandOutcome {
                                own_pegging: pegging.own_pegging,
                                opponent_pegging: pegging.opponent_pegging,
                                own_hand: *own_hand_score,
                                opponent_hand: *opponent_hand_score,
                            },
                            weight,
                        );
                    } else {
                        add_weight_pair_i32(
                            &mut accumulator.base_outcomes,
                            (
                                *own_hand_score + pegging.own_pegging,
                                *opponent_hand_score + pegging.opponent_pegging,
                            ),
                            weight,
                        );
                    }
                    accumulator.total_weight += weight;
                    accumulator.own_hand_total += *own_hand_score as f64 * weight;
                    accumulator.opponent_hand_total += *opponent_hand_score as f64 * weight;
                    accumulator.own_pegging_total += pegging.own_pegging as f64 * weight;
                    accumulator.opponent_pegging_total += pegging.opponent_pegging as f64 * weight;
                }
            }
        }
    }
    lead_outcomes
}

fn empirical_opponent_hand_score_outcomes_for_cut_rank(
    entry: &WeightedEntry,
    cut: &CutRankOption,
    available_cards: &[Card],
    memo: &mut DiscardMemo,
) -> Vec<(i32, f64)> {
    let cache_key = format!(
        "{}:rank:{}:{}:{}",
        entry.key,
        cut.rank,
        cut.cards
            .iter()
            .map(|card| card.id.to_string())
            .collect::<Vec<_>>()
            .join(","),
        ids_key(available_cards)
    );
    if let Some(cached) = memo.opponent_hand_score_outcomes.get(&cache_key) {
        return cached.clone();
    }
    let mut outcomes: BTreeMap<i32, f64> = BTreeMap::new();
    let cut_card_weight = 1.0 / cut.cards.len().max(1) as f64;
    let mut total_weight = 0.0;
    for cut_card in &cut.cards {
        let filtered: Vec<Card> = available_cards
            .iter()
            .copied()
            .filter(|card| card.id != cut_card.id)
            .collect();
        let card_outcomes =
            empirical_opponent_hand_score_outcomes(entry, *cut_card, &filtered, memo);
        for (score, weight) in card_outcomes {
            let adjusted_weight = weight * cut_card_weight;
            *outcomes.entry(score).or_insert(0.0) += adjusted_weight;
            total_weight += adjusted_weight;
        }
    }
    let result = if total_weight > 0.0 {
        normalized_score_outcomes(&outcomes, total_weight)
    } else {
        Vec::new()
    };
    memo.opponent_hand_score_outcomes
        .insert(cache_key, result.clone());
    result
}

fn empirical_opponent_hand_score_outcomes(
    entry: &WeightedEntry,
    cut_card: Card,
    available_cards: &[Card],
    memo: &mut DiscardMemo,
) -> Vec<(i32, f64)> {
    let cache_key = format!("{}:{}:{}", entry.key, cut_card.id, ids_key(available_cards));
    if let Some(cached) = memo.opponent_hand_score_outcomes.get(&cache_key) {
        return cached.clone();
    }
    let rank_score = score_hand_rank_only(&entry.scoring_cards, cut_card) as i32;
    let suit_bonuses =
        rank_hand_suit_bonus_outcomes_for_cut_card(&entry.ranks, cut_card, available_cards);
    let mut outcomes: BTreeMap<i32, f64> = BTreeMap::new();
    for (bonus, weight) in &suit_bonuses {
        *outcomes.entry(rank_score + *bonus).or_insert(0.0) += *weight;
    }
    let result = if suit_bonuses.is_empty() {
        Vec::new()
    } else {
        normalized_score_outcomes(&outcomes, 1.0)
    };
    memo.opponent_hand_score_outcomes
        .insert(cache_key, result.clone());
    result
}

fn empirical_own_hand_score_outcomes_for_cut_rank(
    keep: &[Card],
    keep_key: &str,
    cut: &CutRankOption,
    memo: &mut DiscardMemo,
) -> ScoreOutcomeResult {
    let cache_key = format!(
        "{}:{}:{}",
        keep_key,
        cut.rank,
        cut.cards
            .iter()
            .map(|card| card.id.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    if let Some(cached) = memo.own_hand_score_outcomes.get(&cache_key) {
        return cached.clone();
    }
    let mut outcomes: BTreeMap<i32, f64> = BTreeMap::new();
    for cut_card in &cut.cards {
        let score = score_hand_rank_only(keep, *cut_card)
            + score_flush_and_right_jack(keep, *cut_card, false);
        *outcomes.entry(score as i32).or_insert(0.0) += 1.0;
    }
    let result = score_outcome_result(&outcomes, cut.cards.len().max(1) as f64);
    memo.own_hand_score_outcomes
        .insert(cache_key, result.clone());
    result
}

#[allow(clippy::too_many_arguments)]
fn empirical_crib_score_outcomes_for_cut_rank(
    discard: &[Card],
    opponent_role: Role,
    cut: &CutRankOption,
    available_ranks: &[u8; 13],
    available_cards: &[Card],
    table: &EmpiricalDiscardKeepTable,
    memo: &mut DiscardMemo,
) -> ScoreOutcomeResult {
    let cache_key = format!(
        "{}:{}:rank:{}:{}:{}:{}",
        role_name(opponent_role),
        card_set_key(discard),
        cut.rank,
        cut.cards
            .iter()
            .map(|card| card.id.to_string())
            .collect::<Vec<_>>()
            .join(","),
        rank_count_key(available_ranks),
        ids_key(available_cards)
    );
    if let Some(cached) = memo.crib_score_outcomes.get(&cache_key) {
        return cached.clone();
    }
    let mut outcomes: BTreeMap<i32, f64> = BTreeMap::new();
    let cut_card_weight = 1.0 / cut.cards.len().max(1) as f64;
    let mut total_weight = 0.0;
    for cut_card in &cut.cards {
        let filtered: Vec<Card> = available_cards
            .iter()
            .copied()
            .filter(|card| card.id != cut_card.id)
            .collect();
        let card_result = empirical_crib_score_outcomes_for_cut_card(
            discard,
            opponent_role,
            *cut_card,
            available_ranks,
            &filtered,
            table,
            memo,
        );
        for (score, weight) in card_result.outcomes {
            let adjusted_weight = weight * cut_card_weight;
            *outcomes.entry(score).or_insert(0.0) += adjusted_weight;
            total_weight += adjusted_weight;
        }
    }
    let result = score_outcome_result(&outcomes, total_weight);
    memo.crib_score_outcomes.insert(cache_key, result.clone());
    result
}

#[allow(clippy::too_many_arguments)]
fn empirical_crib_score_outcomes_for_cut_card(
    discard: &[Card],
    opponent_role: Role,
    cut_card: Card,
    available_ranks: &[u8; 13],
    available_cards: &[Card],
    table: &EmpiricalDiscardKeepTable,
    memo: &mut DiscardMemo,
) -> ScoreOutcomeResult {
    let cache_key = format!(
        "{}:{}:{}:{}",
        role_name(opponent_role),
        card_set_key(discard),
        cut_card.id,
        ids_key(available_cards)
    );
    if let Some(cached) = memo.crib_score_outcomes.get(&cache_key) {
        return cached.clone();
    }
    let role_table = empirical_role(table, opponent_role);
    let entries = adjusted_empirical_entries(
        &role_table.discards,
        available_ranks,
        &mut memo.adjusted_discards,
        &format!(
            "{}:{}",
            role_name(opponent_role),
            rank_count_key(available_ranks)
        ),
        2,
        if role_table.distinct_suited_discard_rate != 0.0 {
            role_table.distinct_suited_discard_rate
        } else {
            role_table.suited_discard_rate
        },
    );
    let mut outcomes: BTreeMap<i32, f64> = BTreeMap::new();
    let mut total_weight = 0.0;
    let mut total = 0.0;
    for entry in entries {
        let mut crib_rank_cards = discard.to_vec();
        crib_rank_cards.extend(entry.scoring_cards.iter().copied());
        let rank_score = score_hand_rank_only(&crib_rank_cards, cut_card) as i32;
        let suited_discards = cards_for_rank_counts(available_cards, &entry.ranks);
        if suited_discards.is_empty() {
            continue;
        }
        let mut suited = Vec::new();
        let mut unsuited = Vec::new();
        for opponent_discard in suited_discards {
            if rank_pair_can_be_suited(&entry.ranks)
                && opponent_discard[0].suit == opponent_discard[1].suit
            {
                suited.push(opponent_discard);
            } else {
                unsuited.push(opponent_discard);
            }
        }
        let (suited_weight, unsuited_weight) =
            empirical_suited_split_weights(&entry, role_table, suited.len(), unsuited.len());
        for (group, group_weight) in [(&suited, suited_weight), (&unsuited, unsuited_weight)] {
            if group.is_empty() || group_weight <= 0.0 {
                continue;
            }
            let per_combo_weight = group_weight / group.len() as f64;
            for opponent_discard in group {
                let score = rank_score + crib_suit_bonus(discard, opponent_discard, cut_card);
                *outcomes.entry(score).or_insert(0.0) += per_combo_weight;
                total += score as f64 * per_combo_weight;
                total_weight += per_combo_weight;
            }
        }
    }
    let result = if total_weight > 0.0 {
        ScoreOutcomeResult {
            outcomes: normalized_score_outcomes(&outcomes, total_weight),
            average: total / total_weight,
        }
    } else {
        ScoreOutcomeResult {
            outcomes: Vec::new(),
            average: 0.0,
        }
    };
    memo.crib_score_outcomes.insert(cache_key, result.clone());
    result
}

fn adjusted_empirical_entries(
    entries: &[EmpiricalEntry],
    available_ranks: &[u8; 13],
    cache: &mut HashMap<String, Vec<WeightedEntry>>,
    cache_key: &str,
    fallback_size: u8,
    fallback_suited_rate: f64,
) -> Vec<WeightedEntry> {
    if let Some(cached) = cache.get(cache_key) {
        return cached.clone();
    }
    let mut adjusted: Vec<WeightedEntry> = entries
        .iter()
        .filter_map(|entry| {
            let available_combinations = rank_combination_count(&entry.ranks, available_ranks);
            let weight =
                entry.count as f64 * (available_combinations / entry.full_combination_count);
            if weight <= 0.0 {
                return None;
            }
            Some(WeightedEntry {
                key: entry.key.clone(),
                ranks: entry.ranks,
                count: entry.count,
                suited_rate: Some(entry.suited_rate),
                full_combination_count: entry.full_combination_count,
                scoring_cards: cards_for_rank_counts_for_scoring(&entry.ranks),
                weight,
            })
        })
        .collect();
    if adjusted.is_empty() {
        adjusted = crate::cards::enumerate_rank_hands(available_ranks, fallback_size)
            .into_iter()
            .filter_map(|(ranks, weight)| {
                if weight <= 0.0 {
                    return None;
                }
                Some(WeightedEntry {
                    key: rank_count_key(&ranks),
                    ranks,
                    count: 0,
                    suited_rate: if fallback_size == 2 {
                        Some(fallback_suited_rate)
                    } else {
                        None
                    },
                    full_combination_count: rank_combination_count(&ranks, &[4u8; 13]).max(1.0),
                    scoring_cards: cards_for_rank_counts_for_scoring(&ranks),
                    weight,
                })
            })
            .collect();
    }
    cache.insert(cache_key.to_string(), adjusted.clone());
    adjusted
}

fn pairwise_pegging_options_for_keeps(
    table: &PairwiseTable,
    own_keep: &[u8; 13],
    role: Role,
    opponent_keep: &[u8; 13],
) -> Vec<PeggingOption> {
    let own_key = rank_count_key(own_keep);
    let opponent_key = rank_count_key(opponent_keep);
    let Some(own_keep_id) = table.keep_id_by_key.get(&own_key).copied() else {
        return Vec::new();
    };
    let Some(opponent_keep_id) = table.keep_id_by_key.get(&opponent_key).copied() else {
        return Vec::new();
    };
    if role == Role::Dealer {
        let Some(range) = table.dealer_record_range(own_keep_id) else {
            return Vec::new();
        };
        if let Some(record) = find_pairwise_record(table, true, range, opponent_keep_id) {
            return vec![PeggingOption {
                lead_rank: -1,
                own_pegging: record.my_pegging as i32,
                opponent_pegging: record.opponent_pegging as i32,
            }];
        }
        return Vec::new();
    }
    let mut options = Vec::new();
    for lead_rank in legal_peg_ranks(own_keep, 0) {
        let Some(range) = table.pone_record_range(own_keep_id, lead_rank as usize) else {
            continue;
        };
        if let Some(record) = find_pairwise_record(table, false, range, opponent_keep_id) {
            options.push(PeggingOption {
                lead_rank: lead_rank as i8,
                own_pegging: record.my_pegging as i32,
                opponent_pegging: record.opponent_pegging as i32,
            });
        }
    }
    options
}

fn find_pairwise_record(
    table: &PairwiseTable,
    dealer: bool,
    range: std::ops::Range<usize>,
    opponent_keep_id: usize,
) -> Option<crate::artifacts::PairwiseRecord> {
    for index in range {
        let record = if dealer {
            table.dealer_record(index)
        } else {
            table.pone_record(index)
        }?;
        let id = record.opponent_keep_id as usize;
        if id == opponent_keep_id {
            return Some(record);
        }
        if id > opponent_keep_id {
            break;
        }
    }
    None
}

fn rank_hand_suit_bonus_outcomes_for_cut_card(
    ranks: &[u8; 13],
    cut_card: Card,
    available_cards: &[Card],
) -> Vec<(i32, f64)> {
    let suit_counts = rank_suit_counts_excluding(available_cards, cut_card);
    let rank_totals = rank_totals_from_suit_counts(&suit_counts);
    rank_hand_suit_bonus_outcomes(ranks, cut_card, &suit_counts, &rank_totals)
}

fn rank_hand_suit_bonus_outcomes(
    ranks: &[u8; 13],
    cut_card: Card,
    suit_counts: &[[u8; 4]; 13],
    rank_totals: &[u8; 13],
) -> Vec<(i32, f64)> {
    let total_hand_combinations = rank_combination_count(ranks, &rank_totals);
    if total_hand_combinations == 0.0 {
        return Vec::new();
    }

    let jack_count = ranks[10];
    let mut knob_probability = 0.0;
    if jack_count > 0 {
        let total_jacks = rank_totals[10];
        let cut_suit_jack_available = suit_counts[10][cut_card.suit as usize];
        let jack_denominator = crate::cards::choose(total_jacks, jack_count);
        if cut_suit_jack_available > 0 && jack_denominator != 0.0 {
            knob_probability =
                crate::cards::choose(total_jacks - 1, jack_count - 1) / jack_denominator;
        }
    }

    let mut flush_by_suit = [0.0f64; 4];
    if ranks.iter().sum::<u8>() == 4 && ranks.iter().all(|count| *count <= 1) {
        for suit in 0..4 {
            flush_by_suit[suit] =
                same_suit_rank_hand_probability(ranks, suit, &suit_counts, &rank_totals);
        }
    }
    let flush_cut_probability = flush_by_suit[cut_card.suit as usize];
    let flush_other_probability = flush_by_suit
        .iter()
        .enumerate()
        .filter_map(|(suit, probability)| {
            if suit == cut_card.suit as usize {
                None
            } else {
                Some(*probability)
            }
        })
        .sum::<f64>();
    let flush_cut_includes_knob = if jack_count > 0 {
        flush_cut_probability
    } else {
        0.0
    };
    let knob_only_probability = (knob_probability - flush_cut_includes_knob).max(0.0);
    let no_bonus_probability =
        (1.0 - flush_cut_probability - flush_other_probability - knob_only_probability).max(0.0);

    let mut outcomes: BTreeMap<i32, f64> = BTreeMap::new();
    if no_bonus_probability > 0.0 {
        outcomes.insert(0, no_bonus_probability);
    }
    if knob_only_probability > 0.0 {
        *outcomes.entry(1).or_insert(0.0) += knob_only_probability;
    }
    if flush_other_probability > 0.0 {
        *outcomes.entry(4).or_insert(0.0) += flush_other_probability;
    }
    if flush_cut_probability > 0.0 {
        let bonus = 5 + if jack_count > 0 { 1 } else { 0 };
        *outcomes.entry(bonus).or_insert(0.0) += flush_cut_probability;
    }
    let total_weight = outcomes.values().sum::<f64>();
    if total_weight > 0.0 {
        normalized_score_outcomes(&outcomes, total_weight)
    } else {
        Vec::new()
    }
}

fn rank_suit_counts_excluding(available_cards: &[Card], excluded: Card) -> [[u8; 4]; 13] {
    let mut counts = [[0u8; 4]; 13];
    for card in available_cards {
        if card.id == excluded.id {
            continue;
        }
        counts[card.rank as usize][card.suit as usize] += 1;
    }
    counts
}

fn suit_probability(cards: &[Card], suit: u8) -> f64 {
    if cards.is_empty() {
        return 0.0;
    }
    cards.iter().filter(|card| card.suit == suit).count() as f64 / cards.len() as f64
}

fn expected_known_hand_suit_bonus_for_cut_rank(
    hand: &[Card],
    cut: &CutRankOption,
    crib: bool,
) -> f64 {
    let mut points = 0.0;
    for card in hand {
        if card.rank == 10 {
            points += suit_probability(&cut.cards, card.suit);
        }
    }
    if !hand.is_empty() && hand.iter().all(|card| card.suit == hand[0].suit) {
        let match_probability = suit_probability(&cut.cards, hand[0].suit);
        if crib {
            points += 5.0 * match_probability;
        } else {
            points += 4.0 + match_probability;
        }
    }
    points
}

fn expected_rank_hand_suit_bonus_for_cut_rank(
    ranks: &[u8; 13],
    cut: &CutRankOption,
    available_cards: &[Card],
) -> f64 {
    let mut total = 0.0;
    for cut_card in &cut.cards {
        let suit_counts = rank_suit_counts_excluding(available_cards, *cut_card);
        let rank_totals = rank_totals_from_suit_counts(&suit_counts);
        let mut points = 0.0;
        let jack_count = ranks[10];
        if jack_count > 0 {
            points += jack_count as f64 * suit_counts[10][cut_card.suit as usize] as f64
                / rank_totals[10].max(1) as f64;
        }
        for suit in 0..4 {
            let flush_probability =
                same_suit_rank_hand_probability(ranks, suit, &suit_counts, &rank_totals);
            points += flush_probability
                * if suit == cut_card.suit as usize {
                    5.0
                } else {
                    4.0
                };
        }
        total += points;
    }
    total / cut.cards.len().max(1) as f64
}

fn expected_crib_suit_bonus_for_cut_rank(
    discard: &[Card],
    opponent_ranks: &[u8; 13],
    cut: &CutRankOption,
    available_cards: &[Card],
) -> f64 {
    let mut total = 0.0;
    for cut_card in &cut.cards {
        let suit_counts = rank_suit_counts_excluding(available_cards, *cut_card);
        let rank_totals = rank_totals_from_suit_counts(&suit_counts);
        let mut points = 0.0;
        for card in discard {
            if card.rank == 10 && card.suit == cut_card.suit {
                points += 1.0;
            }
        }
        let opponent_jack_count = opponent_ranks[10];
        if opponent_jack_count > 0 {
            points += opponent_jack_count as f64 * suit_counts[10][cut_card.suit as usize] as f64
                / rank_totals[10].max(1) as f64;
        }
        if discard.len() == 2
            && discard[0].suit == cut_card.suit
            && discard[1].suit == cut_card.suit
        {
            points += 5.0
                * same_suit_rank_hand_probability(
                    opponent_ranks,
                    cut_card.suit as usize,
                    &suit_counts,
                    &rank_totals,
                );
        }
        total += points;
    }
    total / cut.cards.len().max(1) as f64
}

fn rank_totals_from_suit_counts(counts: &[[u8; 4]; 13]) -> [u8; 13] {
    let mut totals = [0u8; 13];
    for rank in 0..13 {
        totals[rank] = counts[rank].iter().sum();
    }
    totals
}

fn same_suit_rank_hand_probability(
    ranks: &[u8; 13],
    suit: usize,
    suit_counts: &[[u8; 4]; 13],
    rank_totals: &[u8; 13],
) -> f64 {
    let mut probability = 1.0;
    for rank in 0..13 {
        let count = ranks[rank];
        if count == 0 {
            continue;
        }
        if count > 1 {
            return 0.0;
        }
        let total = rank_totals[rank];
        if total == 0 {
            return 0.0;
        }
        probability *= suit_counts[rank][suit] as f64 / total as f64;
    }
    probability
}

fn empirical_suited_split_weights(
    entry: &WeightedEntry,
    role_table: &EmpiricalRoleTable,
    suited_len: usize,
    unsuited_len: usize,
) -> (f64, f64) {
    if !rank_pair_can_be_suited(&entry.ranks) || suited_len == 0 {
        return (0.0, entry.weight);
    }
    if unsuited_len == 0 {
        return (entry.weight, 0.0);
    }
    let rate = if let Some(rate) = entry.suited_rate {
        rate
    } else if role_table.distinct_suited_discard_rate != 0.0 {
        role_table.distinct_suited_discard_rate
    } else {
        role_table.suited_discard_rate
    }
    .clamp(0.0, 1.0);
    (entry.weight * rate, entry.weight * (1.0 - rate))
}

fn model20_discard_suit_weights(
    ranks: &[u8; 13],
    weight: f64,
    role_table: &crate::model20_discards::SuitedDiscardRates,
    suited_len: usize,
    unsuited_len: usize,
) -> (f64, f64) {
    if !rank_pair_can_be_suited(ranks) || suited_len == 0 {
        return (0.0, weight);
    }
    if unsuited_len == 0 {
        return (weight, 0.0);
    }
    let rate = role_table.rate(ranks);
    (weight * rate, weight * (1.0 - rate))
}

fn rank_pair_can_be_suited(ranks: &[u8; 13]) -> bool {
    ranks.iter().sum::<u8>() == 2 && ranks.iter().all(|count| *count <= 1)
}

fn crib_suit_bonus(discard: &[Card], opponent_discard: &[Card], cut: Card) -> i32 {
    let mut crib = discard.to_vec();
    crib.extend(opponent_discard.iter().copied());
    let mut points = 0;
    for card in &crib {
        if card.rank == 10 && card.suit == cut.suit {
            points += 1;
        }
    }
    if crib.iter().all(|card| card.suit == cut.suit) {
        points += 5;
    }
    points
}

fn cut_rank_options(deck: &[Card]) -> Vec<CutRankOption> {
    let mut by_rank: Vec<Vec<Card>> = (0..13).map(|_| Vec::new()).collect();
    for card in deck {
        by_rank[card.rank as usize].push(*card);
    }
    let total = deck.len().max(1) as f64;
    let mut options = Vec::new();
    for (rank, cards) in by_rank.into_iter().enumerate() {
        if cards.is_empty() {
            continue;
        }
        options.push(CutRankOption {
            rank: rank as u8,
            card: Card::new(rank as u8).expect("rank card id in range"),
            weight: cards.len() as f64 / total,
            cards,
        });
    }
    options
}

fn score_outcome_result(outcomes: &BTreeMap<i32, f64>, total_weight: f64) -> ScoreOutcomeResult {
    if total_weight == 0.0 {
        return ScoreOutcomeResult {
            outcomes: Vec::new(),
            average: 0.0,
        };
    }
    let mut total = 0.0;
    for (score, weight) in outcomes {
        total += *score as f64 * *weight;
    }
    ScoreOutcomeResult {
        outcomes: normalized_score_outcomes(outcomes, total_weight),
        average: total / total_weight,
    }
}

fn normalized_score_outcomes(outcomes: &BTreeMap<i32, f64>, total_weight: f64) -> Vec<(i32, f64)> {
    outcomes
        .iter()
        .map(|(score, weight)| (*score, *weight / total_weight))
        .collect()
}

fn score_pair_i32(my_score: i32, opponent_score: i32) -> (u8, u8) {
    (
        my_score.clamp(0, 121) as u8,
        opponent_score.clamp(0, 121) as u8,
    )
}

fn add_weight_pair_i32(outcomes: &mut WeightedPairI32, key: (i32, i32), weight: f64) {
    if let Some(index) = outcomes.indexes.get(&key).copied() {
        outcomes.entries[index].1 += weight;
        return;
    }
    outcomes.indexes.insert(key, outcomes.entries.len());
    outcomes.entries.push((key, weight));
}

fn add_weight_current_hand_outcome(
    outcomes: &mut WeightedCurrentHandOutcomes,
    key: CurrentHandOutcome,
    weight: f64,
) {
    if let Some(index) = outcomes.indexes.get(&key).copied() {
        outcomes.entries[index].1 += weight;
        return;
    }
    outcomes.indexes.insert(key, outcomes.entries.len());
    outcomes.entries.push((key, weight));
}

fn add_weight_pair_u8(outcomes: &mut WeightedPairU8, key: (u8, u8), weight: f64) {
    if let Some(index) = outcomes.indexes.get(&key).copied() {
        outcomes.entries[index].1 += weight;
        return;
    }
    outcomes.indexes.insert(key, outcomes.entries.len());
    outcomes.entries.push((key, weight));
}

fn known_cards_for_pegging(input: &DecisionInput) -> Vec<Card> {
    let mut known = Vec::new();
    known.extend(input.ai_hand.iter().copied());
    known.extend(input.ai_table.iter().copied());
    known.extend(input.human_table.iter().copied());
    known.extend(input.own_discards.iter().copied());
    known.push(input.turn_card);
    known
}

fn opponent_rank_hands_for_engine(
    available: &[u8; 13],
    size: u8,
    opponent_table: &[Card],
    opponent_role: Role,
    hold: &Model13HoldTable,
    corrected_availability_weighting: bool,
) -> Vec<WeightedRankHand> {
    let hands = crate::cards::enumerate_rank_hands(available, size)
        .into_iter()
        .map(|(ranks, _)| ranks)
        .collect::<Vec<_>>();
    weight_opponent_rank_hands(
        hands,
        available,
        opponent_table,
        opponent_role,
        hold,
        corrected_availability_weighting,
    )
}

fn weight_opponent_rank_hands(
    hands: Vec<[u8; 13]>,
    available: &[u8; 13],
    opponent_table: &[Card],
    opponent_role: Role,
    hold: &Model13HoldTable,
    corrected_availability_weighting: bool,
) -> Vec<WeightedRankHand> {
    if hands.is_empty() {
        return Vec::new();
    }
    let prefix_ranks = opponent_table
        .iter()
        .take(3)
        .map(|card| card.rank)
        .collect::<Vec<_>>();
    let prefix_key = rank_prefix_key(&prefix_ranks);
    let Some(context_records) = hold.context_records(
        role_index(opponent_role),
        &prefix_key,
        prefix_ranks.len() as u8,
    ) else {
        return hands
            .into_iter()
            .filter_map(|ranks| {
                let weight = rank_combination_count(&ranks, available);
                (weight > 0.0).then_some(WeightedRankHand { ranks, weight })
            })
            .collect();
    };
    let context_weights = context_records
        .iter()
        .copied()
        .collect::<HashMap<usize, u32>>();
    hands
        .into_iter()
        .filter_map(|ranks| {
            let key = rank_count_key(&ranks);
            let hand_id = *hold.hand_id_by_key.get(&key)?;
            let count = *context_weights.get(&hand_id)? as f64;
            let weight = if corrected_availability_weighting {
                count
                    * (rank_combination_count(&ranks, available)
                        / rank_combination_count(&ranks, &[4u8; 13]).max(1.0))
            } else {
                count
            };
            if weight > 0.0 {
                Some(WeightedRankHand { ranks, weight })
            } else {
                None
            }
        })
        .collect()
}

fn model13_opponent_hands(
    input: &DecisionInput,
    opponent_role: Role,
    hold: &Model13HoldTable,
    hand_cache: Option<&Model13HandCache>,
) -> Vec<WeightedRankHand> {
    let known_cards = known_cards_for_pegging(input);
    let available = remaining_rank_counts(&known_cards);
    let fresh = || {
        crate::cards::enumerate_rank_hands(&available, input.human_hand_count as u8)
            .into_iter()
            .map(|(ranks, _)| ranks)
            .collect::<Vec<_>>()
    };
    let Some(hand_cache) = hand_cache else {
        return weight_opponent_rank_hands(
            fresh(),
            &available,
            &input.human_table,
            opponent_role,
            hold,
            false,
        );
    };
    let current_table = rank_counts(&input.human_table);
    let mut cached = hand_cache
        .opponent_worlds
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let pruned = cached.as_ref().and_then(|previous| {
        previous.prune_to_public_table(current_table, input.human_hand_count as u8)
    });
    let candidate_hands = pruned.unwrap_or_else(fresh);
    let weighted = weight_opponent_rank_hands(
        candidate_hands.clone(),
        &available,
        &input.human_table,
        opponent_role,
        hold,
        false,
    );
    *cached = Some(Model13OpponentWorlds {
        opponent_table: current_table,
        hands: candidate_hands,
    });
    weighted
}

fn exhaustive_pegging_play_ev(input: &DecisionInput, card: Card, hold: &Model13HoldTable) -> f64 {
    exhaustive_pegging_play_ev_with_weighting(input, card, hold, true)
}

fn exhaustive_pegging_play_ev_with_weighting(
    input: &DecisionInput,
    card: Card,
    hold: &Model13HoldTable,
    corrected_availability_weighting: bool,
) -> f64 {
    let opponent_role = other_role(input.role);
    let known_cards = known_cards_for_pegging(input);
    let available = remaining_rank_counts(&known_cards);
    let opponent_hands = opponent_rank_hands_for_engine(
        &available,
        input.human_hand_count as u8,
        &input.human_table,
        opponent_role,
        hold,
        corrected_availability_weighting,
    );
    exhaustive_pegging_point_ev(input, card, &opponent_hands)
}

fn exhaustive_pegging_point_ev(
    input: &DecisionInput,
    card: Card,
    opponent_hands: &[WeightedRankHand],
) -> f64 {
    let own_ranks = ranks_after_playing(&input.ai_hand, card);
    let mut weighted_total = 0.0;
    let mut total_weight = 0.0;
    let immediate_score = {
        let mut plays = input.plays.clone();
        plays.push(card);
        score_count(&plays) as f64
    };
    let count_after_play = input.count + card.value;
    for possible_opponent_hand in opponent_hands {
        let state = PegSimulationState {
            hands: hands_for_perspective(own_ranks, possible_opponent_hand.ranks),
            plays: if count_after_play == 31 {
                Vec::new()
            } else {
                ranks_for_cards_with_extra(&input.plays, card)
            },
            count: if count_after_play == 31 {
                0
            } else {
                count_after_play
            },
            current: PlayerKey::Human,
            go_player: None,
            last_player: if count_after_play == 31 {
                None
            } else {
                Some(PlayerKey::Ai)
            },
            perspective: PlayerKey::Ai,
        };
        let mut memo = HashMap::new();
        let result = simulate_pegging_future(state, &mut memo);
        weighted_total +=
            ((immediate_score * result.weight) + result.total) * possible_opponent_hand.weight;
        total_weight += result.weight * possible_opponent_hand.weight;
    }
    if total_weight > 0.0 {
        weighted_total / total_weight
    } else {
        immediate_score
    }
}

fn simulate_pegging_future(
    state: PegSimulationState,
    memo: &mut HashMap<PegSimulationKey, WeightedScore>,
) -> WeightedScore {
    let key = peg_simulation_key(&state);
    if let Some(cached) = memo.get(&key) {
        return cached.clone();
    }
    let remaining_cards = rank_count_total(&state.hands[0]) + rank_count_total(&state.hands[1]);
    if remaining_cards == 0 {
        let last_point = if state.last_player.is_some() && state.count != 0 {
            perspective_score(
                state.perspective,
                state.last_player.expect("checked last player"),
                1,
            ) as f64
        } else {
            0.0
        };
        let terminal = WeightedScore {
            total: last_point,
            weight: 1.0,
        };
        memo.insert(key, terminal.clone());
        return terminal;
    }
    let current_index = player_index(state.current);
    let legal = legal_peg_ranks(&state.hands[current_index], state.count);
    if legal.is_empty() {
        if state.go_player.is_some() {
            let go_point = if state.last_player.is_some() && state.count != 31 {
                perspective_score(
                    state.perspective,
                    state.last_player.expect("checked last player"),
                    1,
                ) as f64
            } else {
                0.0
            };
            let future = simulate_pegging_future(
                PegSimulationState {
                    plays: Vec::new(),
                    count: 0,
                    current: other_player(state.current),
                    go_player: None,
                    last_player: None,
                    ..state.clone()
                },
                memo,
            );
            let result = WeightedScore {
                total: (go_point * future.weight) + future.total,
                weight: future.weight,
            };
            memo.insert(key, result.clone());
            return result;
        }
        let result = simulate_pegging_future(
            PegSimulationState {
                current: other_player(state.current),
                go_player: Some(state.current),
                ..state.clone()
            },
            memo,
        );
        memo.insert(key, result.clone());
        return result;
    }

    let mut total = 0.0;
    let mut weight = 0.0;
    for rank in legal {
        let branch_weight = state.hands[current_index][rank as usize] as f64;
        let mut hands = state.hands;
        hands[current_index][rank as usize] -= 1;
        let mut plays = state.plays.clone();
        plays.push(rank);
        let play_cards = plays
            .iter()
            .map(|played_rank| peg_card_for_rank(*played_rank))
            .collect::<Vec<_>>();
        let points = score_count(&play_cards) as f64;
        let next_count = state.count + peg_card_for_rank(rank).value;
        let next_state = if next_count == 31 {
            PegSimulationState {
                hands,
                plays: Vec::new(),
                count: 0,
                current: other_player(state.current),
                go_player: None,
                last_player: None,
                perspective: state.perspective,
            }
        } else {
            PegSimulationState {
                hands,
                plays,
                count: next_count,
                current: other_player(state.current),
                go_player: None,
                last_player: Some(state.current),
                perspective: state.perspective,
            }
        };
        let future = simulate_pegging_future(next_state, memo);
        let signed_points =
            perspective_score(state.perspective, state.current, points as i32) as f64;
        total += branch_weight * ((signed_points * future.weight) + future.total);
        weight += branch_weight * future.weight;
    }
    let result = WeightedScore { total, weight };
    memo.insert(key, result.clone());
    result
}

fn cached_peg_state_key(state: &CachedPegState) -> CachedPegStateKey {
    CachedPegStateKey {
        hands: pack_hands(&state.hands),
        plays: pack_play_ranks(&state.plays),
        count: state.count,
        current: state.current,
        go_player: state.go_player,
        last_player: state.last_player,
        perspective: state.perspective,
        scores: state.scores,
        perspective_role: state.perspective_role,
    }
}

impl OptimalPegAnalysis {
    fn ensure_state(&mut self, state: CachedPegState) -> usize {
        let key = cached_peg_state_key(&state);
        if let Some(index) = self.indexes.get(&key).copied() {
            return index;
        }

        let remaining_cards = rank_count_total(&state.hands[0]) + rank_count_total(&state.hands[1]);
        let node = if remaining_cards == 0 {
            let mut scores = state.scores;
            if let Some(last_player) = state.last_player {
                if state.count != 0 {
                    scores[player_index(last_player)] += 1;
                }
            }
            CachedPegNode::Terminal(scores)
        } else {
            let current_index = player_index(state.current);
            let legal = legal_peg_ranks(&state.hands[current_index], state.count);
            if legal.is_empty() {
                let edge = if state.go_player.is_some() {
                    let mut scores = state.scores;
                    if let Some(last_player) = state.last_player {
                        if state.count != 31 {
                            scores[player_index(last_player)] += 1;
                            if scores[player_index(last_player)] >= 121 {
                                return self.insert(key, CachedPegNode::Terminal(scores));
                            }
                        }
                    }
                    let child = CachedPegState {
                        scores,
                        plays: Vec::new(),
                        count: 0,
                        current: other_player(state.current),
                        go_player: None,
                        last_player: None,
                        ..state.clone()
                    };
                    CachedPegEdge::State(self.ensure_state(child))
                } else {
                    let child = CachedPegState {
                        current: other_player(state.current),
                        go_player: Some(state.current),
                        ..state.clone()
                    };
                    CachedPegEdge::State(self.ensure_state(child))
                };
                CachedPegNode::Forced(edge)
            } else {
                let mut choices = Vec::with_capacity(legal.len());
                for rank in legal {
                    let mut hands = state.hands;
                    hands[current_index][rank as usize] -= 1;
                    let mut plays = state.plays.clone();
                    plays.push(rank);
                    let play_cards = plays
                        .iter()
                        .map(|played_rank| peg_card_for_rank(*played_rank))
                        .collect::<Vec<_>>();
                    let points = score_count(&play_cards) as i32;
                    let next_count = state.count + peg_card_for_rank(rank).value;
                    let mut scores = state.scores;
                    scores[current_index] += points;
                    if scores[current_index] >= 121 {
                        choices.push(CachedPegEdge::Terminal(scores));
                        continue;
                    }
                    let child = if next_count == 31 {
                        CachedPegState {
                            hands,
                            scores,
                            plays: Vec::new(),
                            count: 0,
                            current: other_player(state.current),
                            go_player: None,
                            last_player: None,
                            perspective: state.perspective,
                            perspective_role: state.perspective_role,
                        }
                    } else {
                        CachedPegState {
                            hands,
                            scores,
                            plays,
                            count: next_count,
                            current: other_player(state.current),
                            go_player: None,
                            last_player: Some(state.current),
                            perspective: state.perspective,
                            perspective_role: state.perspective_role,
                        }
                    };
                    choices.push(CachedPegEdge::State(self.ensure_state(child)));
                }
                CachedPegNode::Choices(choices)
            }
        };
        self.insert(key, node)
    }

    fn insert(&mut self, key: CachedPegStateKey, node: CachedPegNode) -> usize {
        let index = self.nodes.len();
        self.nodes.push(CachedPegRecord { key, node });
        self.indexes.insert(key, index);
        index
    }

    fn evaluate_state(
        &mut self,
        index: usize,
        evaluator: &mut PeggingWinEvaluator,
        memo: &mut Vec<Option<[i32; 2]>>,
    ) -> [i32; 2] {
        if let Some(scores) = memo.get(index).copied().flatten() {
            return scores;
        }
        let record = self
            .nodes
            .get(index)
            .cloned()
            .expect("cached pegging state was built before evaluation");
        let scores = match record.node {
            CachedPegNode::Terminal(scores) => scores,
            CachedPegNode::Forced(edge) => self.evaluate_edge(edge, evaluator, memo),
            CachedPegNode::Choices(edges) => {
                let maximize = record.key.current == record.key.perspective;
                let mut best: Option<([i32; 2], f64, i32)> = None;
                for edge in edges {
                    let candidate = self.evaluate_edge(edge, evaluator, memo);
                    let opponent = other_player(record.key.perspective);
                    let win_probability = evaluator.win_probability(
                        candidate[player_index(record.key.perspective)],
                        candidate[player_index(opponent)],
                    );
                    let point_difference = candidate[player_index(record.key.perspective)]
                        - candidate[player_index(opponent)];
                    let replace = match best {
                        None => true,
                        Some((_, best_probability, best_difference)) if maximize => {
                            win_probability > best_probability
                                || (win_probability == best_probability
                                    && point_difference > best_difference)
                        }
                        Some((_, best_probability, best_difference)) => {
                            win_probability < best_probability
                                || (win_probability == best_probability
                                    && point_difference < best_difference)
                        }
                    };
                    if replace {
                        best = Some((candidate, win_probability, point_difference));
                    }
                }
                best.expect("legal pegging choices are non-empty").0
            }
        };
        if memo.len() <= index {
            memo.resize(index + 1, None);
        }
        memo[index] = Some(scores);
        scores
    }

    fn evaluate_edge(
        &mut self,
        edge: CachedPegEdge,
        evaluator: &mut PeggingWinEvaluator,
        memo: &mut Vec<Option<[i32; 2]>>,
    ) -> [i32; 2] {
        match edge {
            CachedPegEdge::Terminal(scores) => scores,
            CachedPegEdge::State(index) => self.evaluate_state(index, evaluator, memo),
        }
    }
}

fn optimal_pegging_outcome_distribution_for_candidate(
    input: &DecisionInput,
    card: Card,
    opponent_hands: &[WeightedRankHand],
    evaluator: &mut PeggingWinEvaluator,
) -> PeggingOutcomeDistribution {
    let mut analysis = OptimalPegAnalysis::default();
    let mut evaluation_memo = Vec::new();
    optimal_pegging_outcome_distribution_for_candidate_with_analysis(
        input,
        card,
        opponent_hands,
        evaluator,
        &mut analysis,
        &mut evaluation_memo,
    )
}

fn optimal_pegging_outcome_distribution_for_candidate_with_analysis(
    input: &DecisionInput,
    card: Card,
    opponent_hands: &[WeightedRankHand],
    evaluator: &mut PeggingWinEvaluator,
    analysis: &mut OptimalPegAnalysis,
    evaluation_memo: &mut Vec<Option<[i32; 2]>>,
) -> PeggingOutcomeDistribution {
    let own_ranks = ranks_after_playing(&input.ai_hand, card);
    let immediate_score = {
        let mut plays = input.plays.clone();
        plays.push(card);
        score_count(&plays) as i32
    };
    let count_after_play = input.count + card.value;
    let root_scores = scores_from_input(input);
    let mut outcomes = PeggingOutcomeDistribution::default();
    if root_scores[player_index(PlayerKey::Ai)] + immediate_score >= 121 {
        add_outcome_for_player(
            &mut outcomes,
            PlayerKey::Ai,
            PlayerKey::Ai,
            immediate_score,
            1.0,
        );
        outcomes.total_weight = 1.0;
        return outcomes;
    }
    for possible_opponent_hand in opponent_hands {
        let mut scores = root_scores;
        scores[player_index(PlayerKey::Ai)] += immediate_score;
        let state = CachedPegState {
            hands: hands_for_perspective(own_ranks, possible_opponent_hand.ranks),
            plays: if count_after_play == 31 {
                Vec::new()
            } else {
                ranks_for_cards_with_extra(&input.plays, card)
            },
            count: if count_after_play == 31 {
                0
            } else {
                count_after_play
            },
            current: PlayerKey::Human,
            go_player: None,
            last_player: if count_after_play == 31 {
                None
            } else {
                Some(PlayerKey::Ai)
            },
            perspective: PlayerKey::Ai,
            scores,
            perspective_role: input.role,
        };
        let key = analysis.ensure_state(state);
        let terminal_scores = analysis.evaluate_state(key, evaluator, evaluation_memo);
        let result = outcome_from_scores(root_scores, terminal_scores, PlayerKey::Ai);
        for (key, weight) in result.outcomes.entries {
            add_weight_pair_i32(
                &mut outcomes.outcomes,
                key,
                weight * possible_opponent_hand.weight,
            );
        }
        outcomes.total_weight += result.total_weight * possible_opponent_hand.weight;
    }
    outcomes
}

#[cfg(test)]
fn simulate_optimal_pegging_distribution(
    state: OptimalPegSimulationState,
    memo: &mut HashMap<OptimalPegSimulationKey, PeggingOutcomeDistribution>,
    evaluator: &mut PeggingWinEvaluator,
) -> PeggingOutcomeDistribution {
    let key = optimal_peg_simulation_key(&state);
    if let Some(cached) = memo.get(&key) {
        return cached.clone();
    }
    let remaining_cards = rank_count_total(&state.hands[0]) + rank_count_total(&state.hands[1]);
    if remaining_cards == 0 {
        let mut scores = state.scores;
        if let Some(last_player) = state.last_player {
            if state.count != 0 {
                scores[player_index(last_player)] += 1;
            }
        }
        let result = outcome_from_scores(state.root_scores, scores, state.perspective);
        memo.insert(key, result.clone());
        return result;
    }

    let current_index = player_index(state.current);
    let legal = legal_peg_ranks(&state.hands[current_index], state.count);
    if legal.is_empty() {
        if state.go_player.is_some() {
            let mut scores = state.scores;
            if let Some(last_player) = state.last_player {
                if state.count != 31 {
                    scores[player_index(last_player)] += 1;
                    if scores[player_index(last_player)] >= 121 {
                        let result =
                            outcome_from_scores(state.root_scores, scores, state.perspective);
                        memo.insert(key, result.clone());
                        return result;
                    }
                }
            }
            let result = simulate_optimal_pegging_distribution(
                OptimalPegSimulationState {
                    scores,
                    plays: Vec::new(),
                    count: 0,
                    current: other_player(state.current),
                    go_player: None,
                    last_player: None,
                    ..state.clone()
                },
                memo,
                evaluator,
            );
            memo.insert(key, result.clone());
            return result;
        }
        let result = simulate_optimal_pegging_distribution(
            OptimalPegSimulationState {
                current: other_player(state.current),
                go_player: Some(state.current),
                ..state.clone()
            },
            memo,
            evaluator,
        );
        memo.insert(key, result.clone());
        return result;
    }

    let mut best: Option<PeggingOutcomeDistribution> = None;
    let mut best_score = if state.current == state.perspective {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    };
    let mut best_point_ev = f64::NEG_INFINITY;
    for rank in legal {
        let candidate = optimal_pegging_branch(&state, rank, memo, evaluator);
        let score = expected_win_probability_for_distribution(
            state.root_scores,
            state.perspective,
            &candidate,
            evaluator,
        );
        let point_ev = pegging_distribution_point_ev(&candidate);
        let is_better = if state.current == state.perspective {
            score > best_score || (score == best_score && point_ev > best_point_ev)
        } else {
            score < best_score || (score == best_score && point_ev < best_point_ev)
        };
        if best.is_none() || is_better {
            best = Some(candidate);
            best_score = score;
            best_point_ev = point_ev;
        }
    }
    let result = best.unwrap_or_else(|| {
        let mut fallback = PeggingOutcomeDistribution::default();
        add_weight_pair_i32(&mut fallback.outcomes, (0, 0), 1.0);
        fallback.total_weight = 1.0;
        fallback
    });
    memo.insert(key, result.clone());
    result
}

#[cfg(test)]
fn optimal_pegging_branch(
    state: &OptimalPegSimulationState,
    rank: u8,
    memo: &mut HashMap<OptimalPegSimulationKey, PeggingOutcomeDistribution>,
    evaluator: &mut PeggingWinEvaluator,
) -> PeggingOutcomeDistribution {
    let current_index = player_index(state.current);
    let mut hands = state.hands;
    hands[current_index][rank as usize] -= 1;
    let mut plays = state.plays.clone();
    plays.push(rank);
    let play_cards = plays
        .iter()
        .map(|played_rank| peg_card_for_rank(*played_rank))
        .collect::<Vec<_>>();
    let points = score_count(&play_cards) as i32;
    let next_count = state.count + peg_card_for_rank(rank).value;
    let mut scores = state.scores;
    scores[current_index] += points;
    if scores[current_index] >= 121 {
        return outcome_from_scores(state.root_scores, scores, state.perspective);
    }
    let next_state = if next_count == 31 {
        OptimalPegSimulationState {
            hands,
            scores,
            plays: Vec::new(),
            count: 0,
            current: other_player(state.current),
            go_player: None,
            last_player: None,
            perspective: state.perspective,
            root_scores: state.root_scores,
            perspective_role: state.perspective_role,
        }
    } else {
        OptimalPegSimulationState {
            hands,
            scores,
            plays,
            count: next_count,
            current: other_player(state.current),
            go_player: None,
            last_player: Some(state.current),
            perspective: state.perspective,
            root_scores: state.root_scores,
            perspective_role: state.perspective_role,
        }
    };
    simulate_optimal_pegging_distribution(next_state, memo, evaluator)
}

fn expected_win_probability_after_pegging(
    input: &DecisionInput,
    distribution: &PeggingOutcomeDistribution,
    evaluator: &mut PeggingWinEvaluator,
) -> f64 {
    if distribution.total_weight == 0.0 {
        return 0.0;
    }
    let root_scores = scores_from_input(input);
    expected_win_probability_for_distribution(root_scores, PlayerKey::Ai, distribution, evaluator)
}

fn expected_win_probability_for_distribution(
    root_scores: [i32; 2],
    perspective: PlayerKey,
    distribution: &PeggingOutcomeDistribution,
    evaluator: &mut PeggingWinEvaluator,
) -> f64 {
    if distribution.total_weight == 0.0 {
        return 0.0;
    }
    let opponent = other_player(perspective);
    let mut total = 0.0;
    for ((my_pegging, opponent_pegging), weight) in &distribution.outcomes.entries {
        let my_score = root_scores[player_index(perspective)] + *my_pegging;
        let opponent_score = root_scores[player_index(opponent)] + *opponent_pegging;
        total += *weight * evaluator.win_probability(my_score, opponent_score);
    }
    total / distribution.total_weight
}

fn historic_phase_pegging_win_evaluator(
    input: &DecisionInput,
    board: BoardModel,
) -> PeggingWinEvaluator {
    PeggingWinEvaluator {
        perspective_role: input.role,
        mode: PeggingWinMode::HistoricPhase { board },
    }
}

fn known_card_pegging_win_evaluator(
    input: &DecisionInput,
    hold: &Model13HoldTable,
) -> PeggingWinEvaluator {
    known_card_pegging_win_evaluator_with_board(input, hold, board_model_for_input(input), None)
}

fn model1323_pegging_win_evaluator(
    input: &DecisionInput,
    tables: &RuntimeTables,
    opponent_hands: Option<&[([u8; 13], f64)]>,
) -> Result<PeggingWinEvaluator, String> {
    validate_modern_pegging_input(input)?;
    let board = BoardModel::from_board_matrix(Arc::clone(tables.board_for_model1323(input)?));
    let crib_rank = tables.crib_for_model(input)?;
    let mut context = if matches!(input.model.as_str(), MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) {
        let fresh;
        let hands = if let Some(hands) = opponent_hands { hands } else {
            fresh = tables.pegging_policy_assets(input)?
                .opponent_keep_weights(&model1323_observation(input))?;
            &fresh
        };
        let known = known_cards_for_pegging(input);
        let available: Vec<_> = full_deck().into_iter().filter(|c| !known.contains(c)).collect();
        let opponent = opponent_show_score_outcomes(input, &available,
            hands.iter().map(|&(ranks, weight)| WeightedRankHand { ranks, weight }));
        if opponent.is_empty() {
            return Err("Model 20.3 has no legal opponent counting support".into());
        }
        let mut own_cards = input.ai_table.clone();
        own_cards.extend(input.ai_hand.iter().copied());
        let own = vec![(score_hand(&own_cards, input.turn_card, false) as i32, 1.0)];
        let (pone_hand, dealer_hand) = if input.role == Role::Pone { (own, opponent) } else { (opponent, own) };
        PostPeggingWinContext {
            perspective_role: input.role,
            pone_is_perspective: input.role == Role::Pone,
            dealer_is_perspective: input.role == Role::Dealer,
            pone_hand, dealer_hand,
            crib: {
                let assets = tables.pegging_policy_assets(input)?;
                let rates = Some(assets.suited_discard_rates(other_role(input.role))?);
                let outcomes = if matches!(input.model.as_str(), MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST) {
                    let weights = assets.opponent_discard_weights(&model1323_observation(input), hands)?;
                    let table = crib_rank.indexed.as_ref().ok_or("Model 20.7 requires indexed crib scores")?;
                    let outcomes = table.outcomes_with_weights(
                        &input.own_discards, input.turn_card, &known, &weights, rates);
                    outcomes
                } else {
                    crib_score_outcomes_for_cut(
                        &input.own_discards, input.turn_card, input.role, &known, crib_rank, rates,
                    )
                };
                validate_forecast_mass(outcomes.iter().map(|(_, weight)| *weight), "pegging crib")?;
                outcomes
            },
            memo: HashMap::new(), board,
        }
    } else {
        post_pegging_win_context(input, tables.hold()?, board, Some(crib_rank))
    };
    if matches!(input.model.as_str(), MODEL_20_0 | MODEL_20_1 | MODEL_20_2) && input.own_discards.len() == 2 {
        let known = known_cards_for_pegging(input);
        context.crib = crib_score_outcomes_for_cut(
            &input.own_discards,
            input.turn_card,
            input.role,
            &known,
            crib_rank,
            Some(
                tables
                    .pegging_policy_assets(input)?
                    .suited_discard_rates(other_role(input.role))?,
            ),
        );
    }
    Ok(PeggingWinEvaluator {
        perspective_role: input.role,
        mode: PeggingWinMode::KnownCards(context),
    })
}

fn known_card_pegging_win_evaluator_with_board(
    input: &DecisionInput,
    hold: &Model13HoldTable,
    board: BoardModel,
    crib_rank: Option<&CribRankDiscardTables>,
) -> PeggingWinEvaluator {
    PeggingWinEvaluator {
        perspective_role: input.role,
        mode: PeggingWinMode::KnownCards(post_pegging_win_context(input, hold, board, crib_rank)),
    }
}

fn post_pegging_win_context(
    input: &DecisionInput,
    hold: &Model13HoldTable,
    board: BoardModel,
    crib_rank: Option<&CribRankDiscardTables>,
) -> PostPeggingWinContext {
    let perspective_role = input.role;
    let pone_is_perspective = input.role == Role::Pone;
    let dealer_is_perspective = input.role == Role::Dealer;
    PostPeggingWinContext {
        perspective_role,
        pone_is_perspective,
        dealer_is_perspective,
        pone_hand: upcoming_hand_score_distribution(input, Role::Pone, hold),
        dealer_hand: upcoming_hand_score_distribution(input, Role::Dealer, hold),
        crib: upcoming_crib_score_distribution(input, crib_rank),
        memo: HashMap::new(),
        board,
    }
}

impl PeggingWinEvaluator {
    fn win_probability(&mut self, my_score: i32, opponent_score: i32) -> f64 {
        match &mut self.mode {
            PeggingWinMode::HistoricPhase { board } => board.future_win_probability_from_scores(
                my_score,
                opponent_score,
                self.perspective_role,
                ScorePhase::HandPone,
            ),
            PeggingWinMode::KnownCards(context) => {
                post_pegging_win_probability(context, my_score, opponent_score)
            }
        }
    }
}

fn upcoming_hand_score_distribution(
    input: &DecisionInput,
    scorer_role: Role,
    hold: &Model13HoldTable,
) -> Vec<(i32, f64)> {
    let ai_is_scorer = input.role == scorer_role;
    if ai_is_scorer {
        let mut cards = input.ai_table.clone();
        cards.extend(input.ai_hand.iter().copied());
        return vec![(score_hand(&cards, input.turn_card, false) as i32, 1.0)];
    }
    let mut known_cards = Vec::new();
    known_cards.extend(input.ai_hand.iter().copied());
    known_cards.extend(input.ai_table.iter().copied());
    known_cards.extend(input.human_table.iter().copied());
    known_cards.extend(input.own_discards.iter().copied());
    known_cards.push(input.turn_card);
    let mut known_ids = [false; 52];
    for card in &known_cards {
        known_ids[card.id as usize] = true;
    }
    let available_cards = full_deck()
        .into_iter()
        .filter(|card| !known_ids[card.id as usize])
        .collect::<Vec<_>>();
    let available_ranks = remaining_rank_counts(&known_cards);
    let opponent_hands = opponent_rank_hands_for_engine(
        &available_ranks,
        input.human_hand_count as u8,
        &input.human_table,
        scorer_role,
        hold,
        true,
    );
    let outcomes = opponent_show_score_outcomes(input, &available_cards, opponent_hands);
    if outcomes.is_empty() {
        return vec![(
            score_phase_average(if scorer_role == Role::Dealer {
                ScorePhase::HandDealer
            } else {
                ScorePhase::HandPone
            })
            .round() as i32,
            1.0,
        )];
    }
    outcomes
}

fn opponent_show_score_outcomes(
    input: &DecisionInput,
    available_cards: &[Card],
    opponent_hands: impl IntoIterator<Item = WeightedRankHand>,
) -> Vec<(i32, f64)> {
    if matches!(input.model.as_str(), MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST) {
        return opponent_show_score_outcomes_classes(input, available_cards, opponent_hands);
    }
    opponent_show_score_outcomes_with_scores(input, available_cards, opponent_hands, matches!(input.model.as_str(), MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2))
}

// Only integer combinatorics are changed. Each bin receives exactly the same
// sequence of floating-point additions as physical enumeration, including its
// order across rank hands. Do not replace the inner loop by count * weight.
fn opponent_show_score_outcomes_classes(
    input: &DecisionInput,
    available: &[Card],
    hands: impl IntoIterator<Item = WeightedRankHand>,
) -> Vec<(i32, f64)> {
    let mut masks = [0u8; 13];
    for card in available { masks[card.rank as usize] |= 1 << card.suit; }
    let mut outcomes = BTreeMap::new();
    let mut total_weight = 0.0;
    for hand in hands {
        let bins = show_suit_class_counts(&masks, &hand.ranks, &input.human_table, input.turn_card);
        let count: u16 = bins.iter().sum();
        if count == 0 { continue; }
        let mut full = hand.ranks;
        for card in &input.human_table { full[card.rank as usize] += 1; }
        let rank_score = crate::cards::score_four_rank_counts(&full, input.turn_card.rank) as i32;
        let weight = hand.weight / count as f64;
        for (bonus, count) in bins.into_iter().enumerate() {
            if count == 0 { continue; }
            let bin = outcomes.entry(rank_score + bonus as i32).or_insert(0.0);
            for _ in 0..count {
                *bin += weight;
                total_weight += weight;
            }
        }
    }
    if total_weight <= 0.0 { return Vec::new(); }
    normalized_score_outcomes(&outcomes, total_weight)
}

/// Counts physical realizations of a four-card show hand by flush/nobs bonus.
/// `known` is the public opponent prefix; masks contain only legally available
/// cards, excluding that prefix, the cut, own cards and own discards.
fn show_suit_class_counts(masks: &[u8; 13], ranks: &[u8; 13], known: &[Card], cut: Card) -> [u16; 7] {
    const CHOOSE: [[u16; 5]; 5] = [
        [1, 0, 0, 0, 0], [1, 1, 0, 0, 0], [1, 2, 1, 0, 0],
        [1, 3, 3, 1, 0], [1, 4, 6, 4, 1],
    ];
    debug_assert_eq!(known.len() + ranks.iter().map(|&n| n as usize).sum::<usize>(), 4);
    let mut total = 1u16;
    let mut with_jack = 1u16;
    let mut flush = 15u8;
    for card in known { flush &= 1 << card.suit; }
    for (rank, &count) in ranks.iter().enumerate() {
        let n = masks[rank].count_ones() as usize;
        if count > 4 || count as usize > n { return [0; 7]; }
        let combinations = CHOOSE[n][count as usize];
        total *= combinations;
        if rank == 10 {
            with_jack *= if count > 0 && masks[rank] & (1 << cut.suit) != 0 {
                CHOOSE[n - 1][count as usize - 1]
            } else { 0 };
        } else { with_jack *= combinations; }
        if count > 1 { flush = 0; }
        else if count == 1 { flush &= masks[rank]; }
    }
    let known_jack = known.iter().any(|c| c.rank == 10 && c.suit == cut.suit);
    if known_jack { with_jack = total; }
    let mut bins = [0; 7];
    bins[0] = total - with_jack;
    bins[1] = with_jack;
    let includes_jack = ranks[10] > 0 || known.iter().any(|c| c.rank == 10);
    for suit in 0..4 {
        if flush & (1 << suit) == 0 { continue; }
        let nobs = usize::from(suit == cut.suit && includes_jack);
        bins[nobs] -= 1;
        bins[nobs + if suit == cut.suit { 5 } else { 4 }] += 1;
    }
    bins
}

fn opponent_show_score_outcomes_with_scores(
    input: &DecisionInput,
    available_cards: &[Card],
    opponent_hands: impl IntoIterator<Item = WeightedRankHand>,
    precomputed: bool,
) -> Vec<(i32, f64)> {
    let mut outcomes: BTreeMap<i32, f64> = BTreeMap::new();
    let mut total_weight = 0.0;
    for hand in opponent_hands {
        let suited_hands = cards_for_rank_counts(available_cards, &hand.ranks);
        if suited_hands.is_empty() {
            continue;
        }
        let rank_score = if precomputed {
            let mut full = hand.ranks;
            for card in &input.human_table { full[card.rank as usize] += 1; }
            Some(crate::cards::score_four_rank_counts(&full, input.turn_card.rank))
        } else { None };
        let suited_weight = hand.weight / suited_hands.len() as f64;
        for suited_hand in suited_hands {
            let mut cards = input.human_table.clone();
            cards.extend(suited_hand);
            let score = match rank_score {
                Some(rank_score) => rank_score + crate::cards::score_flush_and_right_jack(&cards, input.turn_card, false),
                None => score_hand(&cards, input.turn_card, false),
            } as i32;
            *outcomes.entry(score).or_insert(0.0) += suited_weight;
            total_weight += suited_weight;
        }
    }
    if total_weight <= 0.0 { return Vec::new(); }
    normalized_score_outcomes(&outcomes, total_weight)
}

fn upcoming_crib_score_distribution(
    input: &DecisionInput,
    crib_rank: Option<&CribRankDiscardTables>,
) -> Vec<(i32, f64)> {
    if let Some(crib_rank) = crib_rank {
        if input.own_discards.len() == 2 {
            let mut seen_cards = input.ai_hand.clone();
            seen_cards.extend(input.ai_table.iter().copied());
            seen_cards.extend(input.human_table.iter().copied());
            seen_cards.extend(input.own_discards.iter().copied());
            seen_cards.push(input.turn_card);
            return model13_crib_score_outcomes_for_cut(
                &input.own_discards,
                input.turn_card,
                input.role,
                &seen_cards,
                crib_rank,
            );
        }
    }
    // The acting player knows only their own two discards. The other two crib
    // cards remain hidden until scoring, so treating the complete crib as an
    // exact future score would leak opponent information. Models without the
    // conditional Model 13 crib asset retain the legal global prior.
    vec![(score_phase_average(ScorePhase::Crib).round() as i32, 1.0)]
}

fn post_pegging_win_probability(
    context: &mut PostPeggingWinContext,
    my_score: i32,
    opponent_score: i32,
) -> f64 {
    if my_score >= 121 {
        return 1.0;
    }
    if opponent_score >= 121 {
        return 0.0;
    }
    let key = (my_score, opponent_score);
    if let Some(cached) = context.memo.get(&key) {
        return *cached;
    }
    let mut total = 0.0;
    let mut total_weight = 0.0;
    for (pone_score, pone_weight) in &context.pone_hand {
        let after_pone_my = my_score
            + if context.pone_is_perspective {
                *pone_score
            } else {
                0
            };
        let after_pone_opponent = opponent_score
            + if context.pone_is_perspective {
                0
            } else {
                *pone_score
            };
        if after_pone_my >= 121 {
            total += *pone_weight;
            total_weight += *pone_weight;
            continue;
        }
        if after_pone_opponent >= 121 {
            total_weight += *pone_weight;
            continue;
        }
        for (dealer_score, dealer_weight) in &context.dealer_hand {
            let after_dealer_my = after_pone_my
                + if context.dealer_is_perspective {
                    *dealer_score
                } else {
                    0
                };
            let after_dealer_opponent = after_pone_opponent
                + if context.dealer_is_perspective {
                    0
                } else {
                    *dealer_score
                };
            if after_dealer_my >= 121 {
                total += *pone_weight * *dealer_weight;
                total_weight += *pone_weight * *dealer_weight;
                continue;
            }
            if after_dealer_opponent >= 121 {
                total_weight += *pone_weight * *dealer_weight;
                continue;
            }
            for (crib_score, crib_weight) in &context.crib {
                let after_crib_my = after_dealer_my
                    + if context.dealer_is_perspective {
                        *crib_score
                    } else {
                        0
                    };
                let after_crib_opponent = after_dealer_opponent
                    + if context.dealer_is_perspective {
                        0
                    } else {
                        *crib_score
                    };
                let weight = *pone_weight * *dealer_weight * *crib_weight;
                if after_crib_my >= 121 {
                    total += weight;
                } else if after_crib_opponent < 121 {
                    total += weight
                        * context.board.future_win_probability_from_scores(
                            after_crib_my,
                            after_crib_opponent,
                            next_perspective_role(context.perspective_role, ScorePhase::Crib),
                            next_score_phase(ScorePhase::Crib),
                        );
                }
                total_weight += weight;
            }
        }
    }
    let probability = if total_weight > 0.0 {
        total / total_weight
    } else {
        context.board.future_win_probability_from_scores(
            my_score,
            opponent_score,
            context.perspective_role,
            ScorePhase::HandPone,
        )
    };
    context.memo.insert(key, probability);
    probability
}

fn pegging_distribution_point_ev(distribution: &PeggingOutcomeDistribution) -> f64 {
    if distribution.total_weight == 0.0 {
        return 0.0;
    }
    let mut total = 0.0;
    for ((my, opponent), weight) in &distribution.outcomes.entries {
        total += (*my as f64 - *opponent as f64) * *weight;
    }
    total / distribution.total_weight
}

fn outcome_from_scores(
    root_scores: [i32; 2],
    scores: [i32; 2],
    perspective: PlayerKey,
) -> PeggingOutcomeDistribution {
    let opponent = other_player(perspective);
    let mut distribution = PeggingOutcomeDistribution::default();
    add_weight_pair_i32(
        &mut distribution.outcomes,
        (
            (scores[player_index(perspective)] - root_scores[player_index(perspective)]).max(0),
            (scores[player_index(opponent)] - root_scores[player_index(opponent)]).max(0),
        ),
        1.0,
    );
    distribution.total_weight = 1.0;
    distribution
}

fn add_outcome_for_player(
    distribution: &mut PeggingOutcomeDistribution,
    perspective: PlayerKey,
    player: PlayerKey,
    points: i32,
    weight: f64,
) {
    let my = if player == perspective { points } else { 0 };
    let opponent = if player == perspective { 0 } else { points };
    add_weight_pair_i32(&mut distribution.outcomes, (my, opponent), weight);
}

fn ranks_after_playing(hand: &[Card], played: Card) -> [u8; 13] {
    let mut ranks = rank_counts(hand);
    ranks[played.rank as usize] = ranks[played.rank as usize].saturating_sub(1);
    ranks
}

fn ranks_for_cards_with_extra(cards: &[Card], extra: Card) -> Vec<u8> {
    let mut ranks = cards.iter().map(|card| card.rank).collect::<Vec<_>>();
    ranks.push(extra.rank);
    ranks
}

fn hands_for_perspective(ai_ranks: [u8; 13], human_ranks: [u8; 13]) -> [[u8; 13]; 2] {
    [human_ranks, ai_ranks]
}

fn scores_from_input(input: &DecisionInput) -> [i32; 2] {
    [input.human_score, input.ai_score]
}

fn player_index(player: PlayerKey) -> usize {
    match player {
        PlayerKey::Human => 0,
        PlayerKey::Ai => 1,
    }
}

fn other_player(player: PlayerKey) -> PlayerKey {
    match player {
        PlayerKey::Human => PlayerKey::Ai,
        PlayerKey::Ai => PlayerKey::Human,
    }
}

fn perspective_score(perspective: PlayerKey, scorer: PlayerKey, points: i32) -> i32 {
    if perspective == scorer {
        points
    } else {
        -points
    }
}

fn role_index(role: Role) -> u8 {
    match role {
        Role::Dealer => 0,
        Role::Pone => 1,
    }
}

fn rank_prefix_key(ranks: &[u8]) -> String {
    let mut sorted = ranks.to_vec();
    sorted.sort_unstable();
    sorted
        .iter()
        .map(|rank| crate::cards::RANKS[*rank as usize])
        .collect::<Vec<_>>()
        .join(",")
}

fn peg_simulation_key(state: &PegSimulationState) -> PegSimulationKey {
    PegSimulationKey {
        hands: pack_hands(&state.hands),
        plays: pack_play_ranks(&state.plays),
        count: state.count,
        current: state.current,
        go_player: state.go_player,
        last_player: state.last_player,
        perspective: state.perspective,
    }
}

#[cfg(test)]
fn optimal_peg_simulation_key(state: &OptimalPegSimulationState) -> OptimalPegSimulationKey {
    OptimalPegSimulationKey {
        hands: pack_hands(&state.hands),
        plays: pack_play_ranks(&state.plays),
        count: state.count,
        current: state.current,
        go_player: state.go_player,
        last_player: state.last_player,
        perspective: state.perspective,
        scores: state.scores,
        root_scores: state.root_scores,
        perspective_role: state.perspective_role,
    }
}

fn pack_hands(hands: &[[u8; 13]; 2]) -> [u64; 2] {
    [pack_rank_counts(&hands[0]), pack_rank_counts(&hands[1])]
}

fn pack_rank_counts(ranks: &[u8; 13]) -> u64 {
    let mut packed = 0_u64;
    for (index, count) in ranks.iter().enumerate() {
        debug_assert!(*count <= 4);
        packed |= u64::from(*count) << (index * 3);
    }
    packed
}

fn pack_play_ranks(plays: &[u8]) -> u64 {
    debug_assert!(plays.len() <= 14);
    let mut packed = plays.len() as u64;
    for (index, rank) in plays.iter().enumerate() {
        debug_assert!(*rank < 13);
        packed |= u64::from(*rank + 1) << (4 + index * 4);
    }
    packed
}

fn compare_tuple(a: &[f64], b: &[f64]) -> i32 {
    for index in 0..a.len().min(b.len()) {
        if a[index] > b[index] {
            return 1;
        }
        if a[index] < b[index] {
            return -1;
        }
    }
    0
}

fn runtime_tables(root: &str) -> Result<&'static RuntimeTables, String> {
    if let Some(tables) = RUNTIME_TABLES.get() {
        return Ok(tables);
    }
    let tables = RuntimeTables::new(root);
    let _ = RUNTIME_TABLES.set(tables);
    RUNTIME_TABLES
        .get()
        .ok_or_else(|| "RuntimeTables cache was not initialized".to_string())
}

impl RuntimeTables {
    fn new(root: &str) -> RuntimeTables {
        RuntimeTables {
            root: root.to_string(),
            discard90: OnceLock::new(),
            discard91: OnceLock::new(),
            discard911: OnceLock::new(),
            discard_hist131: OnceLock::new(),
            discard_pairs132: OnceLock::new(),
            corrections1322: OnceLock::new(),
            corrections1323: OnceLock::new(),
            corrections284: OnceLock::new(),
            policy_assets1323: OnceLock::new(),
            policy_assets20: OnceLock::new(),
            policy_assets201: OnceLock::new(),
            policy_assets202: OnceLock::new(),
            policy_assets203: OnceLock::new(),
            policy_assets204: OnceLock::new(),
            policy_assets205: OnceLock::new(),
            policy_assets284: OnceLock::new(),
            unsegmented_assets284: OnceLock::new(),
            verified_board1323: OnceLock::new(),
            beliefs91: OnceLock::new(),
            decline_factors1322: OnceLock::new(),
            empirical: OnceLock::new(),
            pairwise: OnceLock::new(),
            board_matrix13215: OnceLock::new(),
            pairwise14: OnceLock::new(),
            hold: OnceLock::new(),
            crib_rank: OnceLock::new(),
            crib_rank203: OnceLock::new(),
            crib_ranks284: OnceLock::new(),
            crib_tripolicy14: OnceLock::new(),
            policy16: OnceLock::new(),
            scorer163: OnceLock::new(),
        }
    }

    fn discard90(&self) -> Result<&Model90DiscardTable, String> {
        load_cached(&self.discard90, "discard90", || {
            Model90DiscardTable::load(self.asset_path("model90-discard-ev.bin"))
        })
    }

    fn discard91(&self) -> Result<&Model91DiscardEvTable, String> {
        load_cached(&self.discard91, "discard91", || {
            Model91DiscardEvTable::load(self.asset_path("model91-discard-ev.bin"))
        })
    }

    fn discard911(&self) -> Result<&Model91DiscardEvTable, String> {
        load_cached(&self.discard911, "discard911", || {
            Model91DiscardEvTable::load(self.asset_path("model911-discard-ev.bin"))
        })
    }

    fn discard_hist131(&self) -> Result<&Model131DiscardHistogramTable, String> {
        load_cached(&self.discard_hist131, "discard_hist131", || {
            Model131DiscardHistogramTable::load(self.asset_path("model131-discard-histograms.bin"))
        })
    }

    fn discard_pairs132(&self) -> Result<&Model132KeepPairTable, String> {
        load_cached(&self.discard_pairs132, "discard_pairs132", || {
            Model132KeepPairTable::load(self.asset_path("model132-keep-pairs.bin"))
        })
    }

    fn corrections1322(&self) -> Result<&Model1322CorrectionTable, String> {
        load_cached(&self.corrections1322, "corrections1322", || {
            Model1322CorrectionTable::load(self.asset_path("model1322-corrections.bin"))
        })
    }

    fn corrections1323(&self) -> Result<&Model1323CorrectionTable, String> {
        // Serialize the first load: concurrent requests must not allocate
        // multiple copies of the 499 MiB production asset.
        self.corrections1323
            .get_or_init(|| {
                let table =
                    Model1323CorrectionTable::load(self.asset_path("model1323-corrections.bin"))?;
                if table.input_checksums() != CORRECTION_INPUT_CHECKSUMS {
                    return Err(
                        "13.23 correction asset has incompatible policy/input provenance".into(),
                    );
                }
                Ok(table)
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn policy_assets1323(&self) -> Result<&Model1323PolicyAssets, String> {
        load_cached(&self.policy_assets1323, "policy_assets1323", || {
            Model1323PolicyAssets::load(&self.asset_path(""))
        })
    }

    fn corrections284(&self) -> Result<&Model1323CorrectionTable, String> {
        let Some(path) = crate::model284_corrections::configured_manifest() else {
            return self.corrections1323();
        };
        self.corrections284.get_or_init(|| {
            crate::model284_corrections::load(&path)
        }).as_ref().map_err(Clone::clone)
    }

    fn pegging_policy_assets(&self, input: &DecisionInput) -> Result<&Model1323PolicyAssets, String> {
        if let Some(index) = input.model284_segment {
            let assets = self.policy_assets284.get_or_init(|| {
                crate::model284_beliefs::load(&self.asset_path(""))
            }).as_ref().map_err(Clone::clone)?;
            return assets.get(index).ok_or_else(|| "invalid 28.4 belief segment".into());
        }
        if input.model == MODEL_28_4 || input.use_model284_board {
            return load_cached(&self.unsegmented_assets284, "unsegmented_assets284", || {
                crate::model284_beliefs::with_candidate_board(Model1323PolicyAssets::load_model205(&self.asset_path(""))?)
            });
        }
        if matches!(input.model.as_str(), MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) {
            load_cached(&self.policy_assets205, "policy_assets205", || {
                Model1323PolicyAssets::load_model205(&self.asset_path(""))
            })
        } else if input.model == MODEL_20_4 {
            load_cached(&self.policy_assets204, "policy_assets204", || {
                Model1323PolicyAssets::load_model204(&self.asset_path(""))
            })
        } else if input.model == MODEL_20_3 {
            load_cached(&self.policy_assets203, "policy_assets203", || {
                Model1323PolicyAssets::load_model203(&self.asset_path(""))
            })
        } else if input.model == MODEL_20_2 {
            load_cached(&self.policy_assets202, "policy_assets202", || {
                Model1323PolicyAssets::load_model202(&self.asset_path(""))
            })
        } else if input.model == MODEL_20_1 {
            load_cached(&self.policy_assets201, "policy_assets201", || {
                Model1323PolicyAssets::load_model201(&self.asset_path(""))
            })
        } else if input.model == MODEL_20_0 {
            load_cached(&self.policy_assets20, "policy_assets20", || {
                Model1323PolicyAssets::load_model20(&self.asset_path(""))
            })
        } else {
            self.policy_assets1323()
        }
    }

    fn board_for_model1323(&self, input: &DecisionInput) -> Result<&Arc<BoardWinMatrix>, String> {
        if matches!(input.model.as_str(), MODEL_20_2 | MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_28_4 | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) {
            self.pegging_policy_assets(input)?
                .wp_board
                .as_ref()
                .ok_or_else(|| "Model 20.2 board is missing".into())
        } else {
            self.verified_board1323()
        }
    }

    fn verified_board1323(&self) -> Result<&Arc<BoardWinMatrix>, String> {
        load_cached(&self.verified_board1323, "verified_board1323", || {
            BoardWinMatrix::load_verified_model13215(self.asset_path("board-win-matrix.bin"))
                .map(Arc::new)
        })
    }

    fn beliefs91(&self) -> Result<&Model91EmpiricalBeliefs, String> {
        load_cached(&self.beliefs91, "beliefs91", || {
            Model91EmpiricalBeliefs::load(self.asset_path("model91-pegging-beliefs.bin"))
        })
    }

    fn decline_factors1322(&self) -> Result<&Model1322DeclineFactors, String> {
        load_cached(&self.decline_factors1322, "decline_factors1322", || {
            Model1322DeclineFactors::load(self.asset_path("model1322-decline-factors.json"))
        })
    }

    fn with_policy91<T>(
        &self,
        use_policy: impl FnOnce(&mut Model91Policy) -> Result<T, String>,
    ) -> Result<T, String> {
        let beliefs = self.beliefs91()?;
        MODEL91_WORKER_POLICIES.with(|policies| {
            let mut policies = policies.borrow_mut();
            let policy = policies
                .entry(self.root.clone())
                .or_insert_with(|| Model91Policy::new(Some(beliefs.clone()), 100_000));
            use_policy(policy)
        })
    }

    fn with_policy911<T>(
        &self,
        hand_cache: Option<&Model911HandCache>,
        use_policy: impl FnOnce(&Model911Policy) -> Result<T, String>,
    ) -> Result<T, String> {
        const ACTION_CACHE_LIMIT: usize = 0;
        const CONTINUATION_CACHE_LIMIT: usize = 1_000_000;

        let beliefs = self.beliefs91()?;
        let factors = *self.decline_factors1322()?;
        if let Some(hand_cache) = hand_cache {
            return hand_cache.with_policy(beliefs, factors, use_policy);
        }
        let policy = Model911Policy::new(
            Some(beliefs.clone()),
            factors,
            ACTION_CACHE_LIMIT,
            CONTINUATION_CACHE_LIMIT,
        )?;
        use_policy(&policy)
    }

    fn empirical(&self) -> Result<&EmpiricalDiscardKeepTable, String> {
        load_cached(&self.empirical, "empirical", || {
            EmpiricalDiscardKeepTable::load_edk1(self.asset_path("empirical-discard-keep-14.8.bin"))
        })
    }

    fn pairwise(&self) -> Result<&PairwiseTable, String> {
        load_cached(&self.pairwise, "pairwise", || {
            PairwiseTable::load_p12p(self.asset_path("model13-pairwise.bin"))
        })
    }

    fn board_matrix13215(&self) -> Result<&Arc<BoardWinMatrix>, String> {
        load_cached(&self.board_matrix13215, "board_matrix13215", || {
            BoardWinMatrix::load(self.asset_path("board-win-matrix.bin")).map(Arc::new)
        })
    }

    fn pairwise14(&self) -> Result<&PairwiseTable, String> {
        load_cached(&self.pairwise14, "pairwise14", || {
            PairwiseTable::load_p12p(self.asset_path("model143-pairwise.bin"))
        })
    }

    fn hold(&self) -> Result<&Model13HoldTable, String> {
        load_cached(&self.hold, "hold", || {
            Model13HoldTable::load_p13h(self.asset_path("model13-hold.bin"))
        })
    }

    fn crib_for_model(&self, input: &DecisionInput) -> Result<&CribRankDiscardTables, String> {
        if matches!(input.model.as_str(), MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_28_4 | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) {
            load_cached(&self.crib_rank203, "crib_rank203", || {
                CribRankDiscardTables::load_model203(
                    self.asset_path(crate::model203_crib::ASSET_NAME),
                )
            })
        } else {
            self.crib_rank()
        }
    }

    fn crib_rank(&self) -> Result<&CribRankDiscardTables, String> {
        load_cached(&self.crib_rank, "crib_rank", || {
            CribRankDiscardTables::load(
                self.asset_path("crib-rank-score-by-discard-cut.json"),
                self.asset_path("crib-score-histogram-by-discard-cut.json"),
            )
        })
    }

    fn crib_tripolicy14(&self) -> Result<&CribTripolicyTable, String> {
        load_cached(&self.crib_tripolicy14, "crib_tripolicy14", || {
            CribTripolicyTable::load_c14b(self.asset_path("model143-crib.bin"))
        })
    }

    fn policy16(&self) -> Result<Option<&PolicyArtifact>, String> {
        if let Some(policy) = self.policy16.get() {
            return Ok(policy.as_ref());
        }
        let path = self.asset_path("model16-pegging-policy.bin");
        let policy = match fs::metadata(&path) {
            Ok(_) => Some(PolicyArtifact::load(&path)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("stat {} failed: {}", path.display(), error)),
        };
        let _ = self.policy16.set(policy);
        self.policy16
            .get()
            .map(Option::as_ref)
            .ok_or_else(|| "RuntimeTables policy16 cache was not initialized".to_string())
    }

    fn scorer163(&self) -> Result<Option<&Model162ActionScorer>, String> {
        if let Some(scorer) = self.scorer163.get() {
            return Ok(scorer.as_ref());
        }
        let path = self.asset_path("model163-action-scorer.bin");
        let scorer = match fs::metadata(&path) {
            Ok(_) => Some(Model162ActionScorer::load(&path)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("stat {} failed: {}", path.display(), error)),
        };
        let _ = self.scorer163.set(scorer);
        self.scorer163
            .get()
            .map(Option::as_ref)
            .ok_or_else(|| "RuntimeTables scorer163 cache was not initialized".to_string())
    }

    fn asset_path(&self, filename: &str) -> PathBuf {
        let mut path = PathBuf::from(&self.root);
        path.push("rust");
        path.push("cribbage-shadow-engine");
        path.push("assets");
        path.push(filename);
        path
    }
}

fn load_cached<'a, T>(
    lock: &'a OnceLock<T>,
    name: &str,
    load: impl FnOnce() -> Result<T, String>,
) -> Result<&'a T, String> {
    if let Some(value) = lock.get() {
        return Ok(value);
    }
    let value = load()?;
    let _ = lock.set(value);
    lock.get()
        .ok_or_else(|| format!("RuntimeTables {} cache was not initialized", name))
}

fn empirical_role(table: &EmpiricalDiscardKeepTable, role: Role) -> &EmpiricalRoleTable {
    match role {
        Role::Dealer => &table.dealer,
        Role::Pone => &table.pone,
    }
}

fn other_role(role: Role) -> Role {
    match role {
        Role::Dealer => Role::Pone,
        Role::Pone => Role::Dealer,
    }
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Dealer => "dealer",
        Role::Pone => "pone",
    }
}

fn parse_role(value: &str) -> Result<Role, String> {
    match value {
        "dealer" => Ok(Role::Dealer),
        "pone" => Ok(Role::Pone),
        other => Err(format!("invalid role: {}", other)),
    }
}

fn parse_player(value: &str) -> Result<PlayerKey, String> {
    match value {
        "human" => Ok(PlayerKey::Human),
        "ai" => Ok(PlayerKey::Ai),
        other => Err(format!("invalid player: {}", other)),
    }
}

fn parse_optional_player(value: &str) -> Result<Option<PlayerKey>, String> {
    if value == "-" || value.is_empty() {
        return Ok(None);
    }
    parse_player(value).map(Some)
}

fn parse_cards(value: &str) -> Result<Vec<Card>, String> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids = Vec::new();
    for part in value.split(',') {
        if part.is_empty() {
            continue;
        }
        ids.push(parse_u8(part)?);
    }
    cards_from_ids(&ids)
}

fn parse_i32(value: &str) -> Result<i32, String> {
    value
        .parse::<i32>()
        .map_err(|error| format!("invalid i32 {}: {}", value, error))
}

fn parse_usize(value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|error| format!("invalid usize {}: {}", value, error))
}

fn parse_u8(value: &str) -> Result<u8, String> {
    value
        .parse::<u8>()
        .map_err(|error| format!("invalid u8 {}: {}", value, error))
}

fn parse_u16(value: &str) -> Result<u16, String> {
    value
        .parse::<u16>()
        .map_err(|error| format!("invalid u16 {}: {}", value, error))
}

fn parse_model16_policy_mode(value: &str) -> Result<Model16PolicyMode, String> {
    match value {
        "argmax" => Ok(Model16PolicyMode::Argmax),
        "sample" => Ok(Model16PolicyMode::Sample),
        "fallback" => Ok(Model16PolicyMode::Fallback),
        other => Err(format!("invalid Model 16 policy mode: {}", other)),
    }
}

/// Parse the compact, public-only history used by the standalone decision
/// interface: `s4,o8,sg,og,r` means self played rank 4, opponent played rank
/// 8, self go, opponent go, reset.  Normal game and playout code supplies the
/// same data directly from the authoritative game history.
fn parse_public_peg_history(value: &str) -> Result<Vec<PublicPegEvent>, String> {
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut history = Vec::new();
    for event in value.split(',') {
        let event = event.trim();
        let parsed = if event == "sg" {
            PublicPegEvent::SelfGo
        } else if event == "og" {
            PublicPegEvent::OpponentGo
        } else if event == "r" {
            PublicPegEvent::Reset
        } else if let Some(rank) = event.strip_prefix('s') {
            let rank = parse_u8(rank)?;
            if rank >= 13 {
                return Err(format!("invalid self public pegging rank {}", rank));
            }
            PublicPegEvent::SelfPlay(rank)
        } else if let Some(rank) = event.strip_prefix('o') {
            let rank = parse_u8(rank)?;
            if rank >= 13 {
                return Err(format!("invalid opponent public pegging rank {}", rank));
            }
            PublicPegEvent::OpponentPlay(rank)
        } else {
            return Err(format!("invalid public pegging history event {}", event));
        };
        history.push(parsed);
    }
    if history.len() > 32 {
        return Err("public pegging history has more than 32 events".to_string());
    }
    Ok(history)
}

fn parse_optional_u8(value: &str) -> Result<Option<u8>, String> {
    if value == "-" || value.is_empty() {
        return Ok(None);
    }
    parse_u8(value).map(Some)
}

fn ids_key(cards: &[Card]) -> String {
    let mut ids: Vec<u8> = cards.iter().map(|card| card.id).collect();
    ids.sort_unstable();
    ids.iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn card_set_key(cards: &[Card]) -> String {
    ids_key(cards)
}

fn lead_tie_value(lead_rank: i8) -> i32 {
    if lead_rank >= 0 {
        crate::cards::VALUES[lead_rank as usize] as i32
    } else {
        -1
    }
}

fn round_ev(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    #[test]
    fn segmented_execution_never_reenters_production_opening_acceleration() {
        let mut input = super::parse_decision_input(
            "kind=peg;model=schell_table-peg_table-28.3;role=dealer;aiHand=0,4"
        ).unwrap();
        input.model284_segment = Some(0);
        assert!(super::with_execution_model(&input).unwrap().is_none());
    }

    #[test]
    #[ignore = "requires pinned segmented belief manifest"]
    fn model284_segmented_profiles_route_both_roles_and_value_legal_choices() {
        use super::*;
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let mut different = 0;
        for (index, scores) in [[109, 111], [110, 111], [109, 112], [110, 112]].into_iter().enumerate() {
            for role in ["dealer", "pone"] {
                let (own, other) = if role == "dealer" { (scores[0], scores[1]) } else { (scores[1], scores[0]) };
                let history = if role == "dealer" {
                    "aiHand=0,4;aiTable=3,9;humanTable=2,5,13;humanHandCount=1;plays=2,3,5,9,13;count=24;last=human;pegHistory=o2,s3,o5,s9,o0"
                } else {
                    "aiHand=4,9;aiTable=0,3;humanTable=2,5;humanHandCount=2;plays=0,2,3,5;count=14;last=human;pegHistory=s0,o2,s3,o5"
                };
                let input = parse_decision_input(&format!(
                    "model=28.4;kind=peg;role={role};ownDiscards=1,6;turnCard=11;dealerStartScore={};poneStartScore={};aiScore={};humanScore={};{history}",
                    scores[0], scores[1], own+1, other+1,
                )).unwrap();
                let routed = with_execution_model(&input).unwrap().unwrap();
                assert_eq!(routed.model284_segment, Some(index));
                assert!(Arc::ptr_eq(tables.board_for_model1323(&routed).unwrap(), &BoardWinMatrix::model284().unwrap()));
                assert_eq!(routed.model, MODEL_28_3);
                let mut reference = routed.clone();
                reference.model284_segment = None;
                let candidate = recommend_peg_model1323(&routed, &routed.ai_hand, &tables, None).unwrap();
                let baseline = recommend_peg_model1323(&reference, &reference.ai_hand, &tables, None).unwrap();
                if format!("{candidate:?}") != format!("{baseline:?}") { different += 1; }
                match candidate {
                    Decision::Peg { card_id: Some(card), win_probability: Some(wp), ev: Some(ev), .. } => {
                        assert!(routed.ai_hand.iter().any(|c| c.id == card && routed.count+c.value <= 31));
                        assert!((0.0..=1.0).contains(&wp) && ev.is_finite());
                    }
                    _ => panic!("expected a valued legal choice"),
                }
            }
        }
        assert!(different > 0, "segmented priors must reach the native forecast");
    }

    #[test]
    fn model284_default_discard_and_selected_review_use_the_pinned_corrections() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = super::RuntimeTables::new(root.to_str().unwrap());
        let input = super::parse_decision_input("model=28.4;kind=discard;role=dealer;aiHand=0,4,8,12,16,20;aiScore=119;humanScore=118").unwrap();
        let six = crate::cards::rank_counts(&input.ai_hand);
        let discard = crate::cards::rank_counts(&input.ai_hand[..2]);
        let table = super::Model1323CorrectionTable::fixture(&[(six, discard, crate::board::Role::Dealer, vec![(2, 0, 1)])]);
        assert!(tables.corrections1323.set(Ok(table)).is_ok());
        let chosen = super::recommend_discard_model284(&input, &tables, None).unwrap();
        let selected = super::recommend_discard_model284(&input, &tables, Some(&[0, 4])).unwrap();
        let super::Decision::Discard { card_ids, .. } = &chosen else { panic!("discard expected") };
        assert_eq!(card_ids, &[0, 4]);
        assert_eq!(format!("{chosen:?}"), format!("{selected:?}"));
        assert!(tables.corrections284.get().is_none());
    }
    use super::*;
    use crate::model132::Model132PeggingPolicy;
    use crate::model162::Model162ActionAdvantageEntry;
    use crate::policy::{PolicyArtifactMetadata, QuantizedPolicyEntry, POLICY_WEIGHT_TOTAL};
    use std::path::Path;

    #[test]
    #[ignore = "release-mode exhaustive native WP/pruning equivalence"]
    fn model1323_exhaustive_native_reference_equivalence() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let tables = runtime_tables(root.to_str().unwrap()).unwrap();
        let mut report = Vec::new();
        for (fixture, fields) in [
            ("opening", "role=pone;ownDiscards=1,6;aiHand=0,3,4,9;humanHandCount=4;aiScore=0;humanScore=0"),
            ("dealer-reply", "role=dealer;ownDiscards=7,11;aiHand=2,5,8,12;humanTable=0;humanHandCount=3;aiScore=0;humanScore=0;plays=0;count=1;last=human;pegHistory=o0"),
            ("late", "role=pone;ownDiscards=1,6;aiHand=4,9;aiTable=0,3;humanTable=2,5;humanHandCount=2;aiScore=0;humanScore=0;plays=0,2,3,5;count=14;last=human;pegHistory=s0,o2,s3,o5"),
            ("count-out", "role=pone;ownDiscards=1,6;aiHand=0,3,4,9;humanTable=12;humanHandCount=3;aiScore=119;humanScore=120;plays=12;count=10;last=human;pegHistory=o12"),
            ("close-race", "role=pone;ownDiscards=1,6;aiHand=0,3,4,9;humanHandCount=4;aiScore=116;humanScore=118"),
        ] {
            let input = parse_decision_input(&format!("kind=peg;model={MODEL_13_23};turnCard=10;{fields}")).unwrap();
            let observation = model1323_observation(&input);
            let mut evaluator = known_card_pegging_win_evaluator_with_board(
                &input, tables.hold().unwrap(),
                BoardModel::from_board_matrix(Arc::clone(tables.verified_board1323().unwrap())),
                Some(tables.crib_rank().unwrap()),
            );
            let start = std::time::Instant::now();
            let full = tables.policy_assets1323().unwrap().forecast(&observation, usize::MAX).unwrap();
            assert!(full.iter().all(|f| f.evaluated_worlds == f.posterior_worlds));
            let expected = select_peg_model1323(&input, &input.ai_hand, &full, &mut evaluator).unwrap();
            let full_seconds = start.elapsed().as_secs_f64();
            let start = std::time::Instant::now();
            let actual = evaluate_decision(&input, root.to_str().unwrap()).unwrap();
            let bounded_seconds = start.elapsed().as_secs_f64();
            let bits = |decision: &Decision| match decision {
                Decision::Peg {action, card_id, ev, win_probability, ..} =>
                    (action.clone(), *card_id, ev.map(f64::to_bits), win_probability.map(f64::to_bits)),
                _ => panic!("expected pegging decision"),
            };
            assert_eq!(bits(&actual), bits(&expected), "{fixture}");
            report.push(serde_json::json!({"fixture":fixture, "fullSeconds":full_seconds,
                "boundedSeconds":bounded_seconds,"posteriorWorlds":full[0].posterior_worlds,
                "bitExactDecision":true}));
        }
        fs::write(
            std::env::temp_dir().join("model1323-exhaustive-native-equivalence.json"),
            serde_json::to_vec_pretty(&report).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn shared_pegging_reviews_preserve_selected_and_recommended_values() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let root = root.to_str().unwrap();
        let bits = |decision: &Decision| match decision {
            Decision::Peg { action, card_id, ev, win_probability, .. } =>
                (action.clone(), *card_id, ev.map(f64::to_bits), win_probability.map(f64::to_bits)),
            _ => panic!("expected pegging decision"),
        };
        for model in [MODEL_13_23, MODEL_20_3, MODEL_20_4, MODEL_20_5] {
            for (role, hand, own_score, opponent_score) in [
                ("pone", "4,9", 95, 96),
                ("dealer", "4,9", 119, 120),
                ("pone", "17,4", 95, 96), // One legal rank; preserve physical card identity.
            ] {
                let input = parse_decision_input(&format!(
                    "kind=peg;model={model};turnCard=10;role={role};ownDiscards=1,6;aiHand={hand};aiTable=0,3;humanTable=2,5;humanHandCount=2;aiScore={own_score};humanScore={opponent_score};plays=0,2,3,5;count=14;last=human;pegHistory=s0,o2,s3,o5"
                )).unwrap();
                let recommended = evaluate_decision(&input, root).unwrap();
                // The original review valued every rank, then filtered to the
                // selected one. Keep that independent reference here.
                let observation = model1323_observation(&input);
                let tables = runtime_tables(root).unwrap();
                let forecasts = tables.pegging_policy_assets(&input).unwrap()
                    .forecast(&observation, usize::MAX).unwrap();
                let mut evaluator = model1323_pegging_win_evaluator(&input, tables, None).unwrap();
                for card in &input.ai_hand {
                    let expected = select_reviewed_peg(&input, *card, &forecasts, &mut evaluator).unwrap();
                    let selected = evaluate_selected_decision(&input, &[card.id], root).unwrap();
                    let review = review_decision(&input, &[card.id], root).unwrap();
                    assert_eq!(bits(&selected), bits(&expected));
                    assert_eq!(bits(&review.selected), bits(&expected));
                    assert_eq!(bits(&review.recommended), bits(&recommended));
                }
                for selected in [vec![], vec![51], vec![4, 9]] {
                    assert_eq!(
                        review_decision(&input, &selected, root).unwrap_err(),
                        evaluate_selected_decision(&input, &selected, root).unwrap_err(),
                    );
                }
                if matches!(model, MODEL_20_3 | MODEL_20_4 | MODEL_20_5 | MODEL_20_6 | MODEL_20_7 | MODEL_28_3 | MODEL_28_3_FAST | MODEL_20_5_PEGGING | MODEL_20_5_PEGGING2) && role == "dealer" {
                    for (player, turn) in [
                        (PlayerKey::Human, PlayerKey::Ai),
                        (PlayerKey::Ai, PlayerKey::Human),
                    ] {
                        let mut invalid = input.clone();
                        invalid.player = player;
                        invalid.turn = turn;
                        assert_eq!(
                            review_decision(&invalid, &[4], root).unwrap_err(),
                            evaluate_decision(&invalid, root).unwrap_err(),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn model1323_saved_pegging_review_matches_live_values() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let input = parse_decision_input(&format!(
            "kind=peg;model={MODEL_13_23};turnCard=10;role=pone;ownDiscards=1,6;aiHand=4,9;aiTable=0,3;humanTable=2,5;humanHandCount=2;aiScore=95;humanScore=96;plays=0,2,3,5;count=14;last=human;pegHistory=s0,o2,s3,o5"
        )).unwrap();
        let live = evaluate_decision(&input, root.to_str().unwrap()).unwrap();
        let Decision::Peg {
            card_id: Some(id),
            ev,
            win_probability,
            ..
        } = live
        else {
            panic!("expected play")
        };
        let reviewed = evaluate_selected_decision(&input, &[id], root.to_str().unwrap()).unwrap();
        let Decision::Peg {
            ev: reviewed_ev,
            win_probability: reviewed_wp,
            ..
        } = reviewed
        else {
            panic!("expected review")
        };
        assert_eq!(ev, reviewed_ev);
        assert_eq!(win_probability, reviewed_wp);
        let other = input.ai_hand.iter().find(|card| card.id != id).unwrap();
        let reviewed_other =
            evaluate_selected_decision(&input, &[other.id], root.to_str().unwrap()).unwrap();
        let Decision::Peg {
            card_id,
            win_probability: other_wp,
            ..
        } = reviewed_other
        else {
            panic!("expected alternate review")
        };
        assert_eq!(card_id, Some(other.id));
        assert!(other_wp.unwrap() <= win_probability.unwrap());
        assert!(evaluate_selected_decision(&input, &[51], root.to_str().unwrap()).is_err());
    }

    #[test]
    fn model1323_peg_selects_wp_even_when_net_points_prefer_another_play() {
        let mut input = model16_peg_input();
        input.model = MODEL_13_23.into();
        input.ai_score = 119;
        input.human_score = 120;
        input.ai_hand = cards_from_ids(&[0, 4]).unwrap();
        let board = BoardWinMatrix::load_verified_model13215(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/board-win-matrix.bin"),
        )
        .unwrap();
        let mut evaluator = PeggingWinEvaluator {
            perspective_role: Role::Pone,
            mode: PeggingWinMode::KnownCards(PostPeggingWinContext {
                perspective_role: Role::Pone,
                pone_is_perspective: true,
                dealer_is_perspective: false,
                pone_hand: vec![(1, 1.0)],
                dealer_hand: vec![(1, 1.0)],
                crib: vec![(0, 1.0)],
                memo: HashMap::new(),
                board: BoardModel::from_board_matrix(Arc::new(board)),
            }),
        };
        let forecasts = [
            crate::model1323::PegCandidateForecast {
                action: RankPegAction::Play(0),
                outcomes: vec![(1, 0, 1.0)],
                posterior_worlds: 4,
                evaluated_worlds: 4,
            },
            crate::model1323::PegCandidateForecast {
                action: RankPegAction::Play(4),
                outcomes: vec![(0, 0, 0.25), (2, 0, 0.75)],
                posterior_worlds: 4,
                evaluated_worlds: 4,
            },
        ];
        let choice =
            select_peg_model1323(&input, &input.ai_hand, &forecasts, &mut evaluator).unwrap();
        let Decision::Peg {
            card_id,
            ev,
            win_probability,
            ..
        } = choice
        else {
            panic!("expected pegging choice")
        };
        assert_eq!(card_id, Some(0));
        assert_eq!(ev, Some(1.0));
        assert_eq!(win_probability, Some(1.0));
    }

    #[test]
    fn modern_pegging_rejects_missing_private_discards_before_assets_or_shortcuts() {
        for model in [MODEL_20_3, MODEL_20_4, MODEL_20_5, MODEL_20_6, MODEL_20_7,
            MODEL_28_3, MODEL_28_3_FAST, MODEL_28_4, MODEL_20_5_PEGGING, MODEL_20_5_PEGGING2]
        {
            // Exercise a choice, a forced play, and a forced go. None may
            // conceal malformed input, even when no asset would be needed.
            for (hand, count) in [("4,5", 10), ("4", 10), ("4", 31)] {
                for discards in ["", "0", "0,1,3"] {
                    let input = parse_decision_input(&format!(
                        "kind=peg;model={model};role=pone;aiHand={hand};ownDiscards={discards};turnCard=2;count={count}"
                    )).unwrap();
                    for error in [
                        evaluate_decision(&input, "unused-assets").unwrap_err(),
                        evaluate_selected_decision(&input, &[4], "unused-assets").unwrap_err(),
                        review_decision(&input, &[4], "unused-assets").unwrap_err(),
                    ] {
                        assert!(error.contains("requires two known own discards"), "{model}: {error}");
                    }
                }
            }
        }
    }

    #[test]
    fn modern_pegging_rejects_duplicate_or_conflicting_private_discards() {
        for (discards, expected) in [
            ("0,0", "distinct"), ("0,4", "overlap"), ("0,8", "overlap"),
            ("0,9", "overlap"), ("0,2", "overlap"),
        ] {
            let input = parse_decision_input(&format!(
                "kind=peg;model={MODEL_28_4};role=pone;aiHand=4;aiTable=8;humanTable=9;ownDiscards={discards};turnCard=2"
            )).unwrap();
            let error = evaluate_decision(&input, "unused-assets").unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn modern_valid_forced_actions_and_reviews_still_need_no_assets() {
        for (count, action, selected) in [(10, "play", vec![4]), (31, "go", vec![])] {
            let input = parse_decision_input(&format!(
                "kind=peg;model={MODEL_28_4};role=pone;aiHand=4;ownDiscards=0,1;turnCard=2;count={count}"
            )).unwrap();
            let decision = evaluate_decision(&input, "unused-assets").unwrap();
            assert!(matches!(&decision, Decision::Peg { action: actual, win_probability: None, .. } if actual == action));
            // Saved review supports selected plays; live go remains valid.
            if !selected.is_empty() {
                let review = review_decision(&input, &selected, "unused-assets").unwrap();
                assert_eq!(format!("{decision:?}"), format!("{:?}", review.selected));
                assert_eq!(format!("{decision:?}"), format!("{:?}", review.recommended));
            }
        }
    }

    #[test]
    fn discard_probability_rejects_empty_or_invalid_support_instead_of_half_wp() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let crib_rank = tables.crib_rank().unwrap();
        let full_hand = cards_from_ids(&[0, 4, 8, 12, 16, 20]).unwrap();
        let cuts = cards_from_ids(&[24, 25]).unwrap();
        let mut pegging = Model13PeggingOption {
            my_ev: 0.0, opponent_ev: 0.0, best_lead: -1,
            hist: WeightedPairI32::default(), total_weight: 1.0,
        };
        add_weight_pair_i32(&mut pegging.hist, (0, 0), 1.0);
        for ordered in [false, true] {
            for (hands, cribs, peg_weight, expected) in [
                (vec![vec![], vec![]], vec![vec![(0, 1.0)]; 2], 1.0, "opponent hand"),
                (vec![vec![(0, 1.0)]; 2], vec![vec![], vec![(0, 1.0)]], 1.0, "crib"),
                (vec![vec![(0, 1.0)]; 2], vec![vec![(0, f64::NAN)]; 2], 1.0, "invalid probability weight"),
                (vec![vec![(0, 1.0)]; 2], vec![vec![(0, -1.0)]; 2], 1.0, "invalid probability weight"),
                (vec![vec![(0, 1.0)]; 2], vec![vec![(0, 1.0)]; 2], 0.0, "pegging"),
            ] {
                pegging.hist.entries[0].1 = peg_weight;
                let show = Model20ShowOutcomes { opponent_hands: &hands, cribs };
                let error = model13_discard_candidate_win_probability(
                    &full_hand, &full_hand[2..], &full_hand[..2], &cuts, Role::Dealer,
                    &pegging, 0, 0, crib_rank, &mut BoardModel::new(), ordered, Some(&show),
                ).unwrap_err();
                assert!(error.contains(expected), "{error}");
            }
        }
    }

    #[test]
    fn model1323_native_discard_uses_joint_asset_and_has_no_lead_mask_policy() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let mut input = model16_peg_input();
        input.kind = DecisionKind::Discard;
        input.model = MODEL_13_23.into();
        input.role = Role::Dealer;
        input.ai_score = 100;
        input.human_score = 110;
        input.ai_hand = cards_from_ids(&[0, 4, 8, 12, 16, 20]).unwrap();
        let discard = &input.ai_hand[..2];
        let asset = Model1323CorrectionTable::fixture(&[(
            rank_counts(&input.ai_hand),
            rank_counts(discard),
            Role::Dealer,
            vec![(21, 0, 1)],
        )]);
        let mut board =
            BoardModel::from_board_matrix(Arc::clone(tables.verified_board1323().unwrap()));
        let choice = recommend_discard_model1323_with_assets(
            &input,
            &asset,
            tables.crib_rank().unwrap(),
            &mut board,
            None,
            None,
        )
        .unwrap();
        let Decision::Discard {
            card_ids,
            best_lead,
            win_probability,
            ..
        } = choice
        else {
            panic!("expected discard choice")
        };
        assert_eq!(card_ids, vec![0, 4]);
        assert_eq!(best_lead, None);
        assert_eq!(win_probability, Some(1.0));
    }

    #[test]
    fn model284_discard_and_pegging_share_the_tested_board() {
        use crate::board_matrix::BoardMatrixSeam::Discard;
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let mut input = parse_decision_input("model=28.4;kind=discard;role=dealer;aiHand=0,4,8,12,16,20").unwrap();
        let candidate = tables.board_for_model1323(&input).unwrap();
        assert_eq!(candidate.dealer_win_probability(Discard, 110, 112), 0.3659759586140923);
        input.kind = DecisionKind::Peg;
        input.hand_start_scores = Some([110,112]);
        let routed = with_execution_model(&input).unwrap().unwrap();
        assert!(Arc::ptr_eq(candidate, tables.board_for_model1323(&routed).unwrap()));
        assert!(Arc::ptr_eq(candidate, tables.pegging_policy_assets(&routed).unwrap().wp_board.as_ref().unwrap()));
        input.model = MODEL_28_3_FAST.into();
        assert_eq!(tables.board_for_model1323(&input).unwrap().dealer_win_probability(Discard, 110, 112), 0.3546790664294365);
    }

    #[test]
    fn model202_root_and_continuation_share_the_rebuilt_board() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let input = parse_decision_input(&format!("kind=discard;model={MODEL_20_2};role=dealer;aiHand=0,4,8,12,16,20;aiScore=0;humanScore=0")).unwrap();
        let root_board = tables.board_for_model1323(&input).unwrap();
        let inner_board = tables.pegging_policy_assets(&input).unwrap().wp_board.as_ref().unwrap();
        assert!(Arc::ptr_eq(root_board, inner_board));
        assert!(!Arc::ptr_eq(root_board, tables.verified_board1323().unwrap()));
    }

    #[test]
    fn model203_crib_loads_without_either_json_asset() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        let root = std::env::temp_dir().join(format!("cribbage-model203-binary-{}", std::process::id()));
        let isolated_assets = root.join("rust/cribbage-shadow-engine/assets");
        std::fs::create_dir_all(&isolated_assets).unwrap();
        let name = crate::model203_crib::ASSET_NAME;
        std::fs::copy(assets.join(name), isolated_assets.join(name)).unwrap();
        assert!(!isolated_assets.join("crib-rank-score-by-discard-cut.json").exists());
        assert!(!isolated_assets.join("crib-score-histogram-by-discard-cut.json").exists());
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let mut input = model16_peg_input();
        input.model = MODEL_20_3.into();
        let actual = tables.crib_for_model(&input).unwrap();
        assert!(actual.indexed.is_some());
        assert!(actual.histograms.is_empty());
        assert!(actual.rank_scores.is_empty());
        assert!(tables.crib_rank.get().is_none());
        input.model = MODEL_20_2.into();
        assert!(tables.crib_for_model(&input).is_err(), "20.2 retains its original dependencies");
        std::fs::remove_dir_all(root).unwrap();
    }

    fn model203_crib_comparison_cases() -> Vec<(Vec<Card>, Card)> {
        let mut seed = 73519u64;
        (0..40).map(|_| {
            let mut deck = full_deck();
            for i in (1..52).rev() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                deck.swap(i, (seed >> 32) as usize % (i + 1));
            }
            (deck[..10].to_vec(), deck[10])
        }).collect()
    }

    #[test]
    fn model203_indexed_crib_matches_legacy_when_given_same_frequencies() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let legacy = tables.crib_rank().unwrap();
        let mut indexed = crate::model203_crib::Model203CribTable::load(
            &tables.asset_path(crate::model203_crib::ASSET_NAME)).unwrap();
        crate::model203_crib::use_legacy_weights(&mut indexed, legacy);
        let mut input = model16_peg_input();
        input.model = MODEL_20_3.into();
        let policy = tables.pegging_policy_assets(&input).unwrap();
        for (known, cut) in model203_crib_comparison_cases() {
            let mut seen = known.clone();
            seen.push(cut);
            for role in [Role::Dealer, Role::Pone] {
                for rates in [None, Some(policy.suited_discard_rates(other_role(role)).unwrap())] {
                    let expected = crib_score_outcomes_for_cut(&known[..2], cut, role, &seen, legacy, rates);
                    let actual = indexed.outcomes(&known[..2], cut, role, &seen, rates);
                    assert_eq!(expected.len(), actual.len());
                    for ((es, ew), (s, w)) in expected.iter().zip(&actual) {
                        assert_eq!(es, s);
                        assert!((ew - w).abs() < 1e-12, "{es}: {ew} != {w}");
                    }
                    assert!((actual.iter().map(|(_, w)| w).sum::<f64>() - 1.0).abs() < 1e-12);
                }
            }
        }
    }

    #[test]
    #[ignore = "foreground microbenchmark; run optimized with --nocapture"]
    fn model203_crib_timing() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let legacy = tables.crib_rank().unwrap();
        let mut input = model16_peg_input();
        input.model = MODEL_20_3.into();
        let indexed = tables.crib_for_model(&input).unwrap();
        let policy = tables.pegging_policy_assets(&input).unwrap();
        let cases = model203_crib_comparison_cases();
        let mut times = [Vec::new(), Vec::new()];
        for round in 0..6 {
            for step in 0..2 {
                let mode = (round + step) % 2;
                let start = std::time::Instant::now();
                for (known, cut) in &cases {
                    let mut seen = known.clone();
                    seen.push(*cut);
                    for role in [Role::Dealer, Role::Pone] {
                        std::hint::black_box(crib_score_outcomes_for_cut(
                            &known[..2], *cut, role, &seen, if mode == 0 { legacy } else { indexed },
                            Some(policy.suited_discard_rates(other_role(role)).unwrap()),
                        ));
                    }
                }
                times[mode].push(start.elapsed().as_secs_f64());
            }
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let report = format!("{{\"forecastsPerSample\":{},\"samples\":6,\"legacyMilliseconds\":{},\"indexedMilliseconds\":{},\"speedup\":{}}}",
            cases.len()*2, mean(&times[0])*1000.0, mean(&times[1])*1000.0, mean(&times[0])/mean(&times[1]));
        println!("{report}");
        std::fs::write(std::env::temp_dir().join("model203-crib-timing.json"), report).unwrap();
    }

    fn suit_test_ranks(left: u8) -> Vec<[u8; 13]> {
        fn visit(rank: usize, left: u8, row: &mut [u8; 13], out: &mut Vec<[u8; 13]>) {
            if rank == 13 {
                if left == 0 { out.push(*row); }
                return;
            }
            for count in 0..=left.min(4) {
                row[rank] = count;
                visit(rank + 1, left - count, row, out);
            }
        }
        let mut out = Vec::new();
        visit(0, left, &mut [0; 13], &mut out);
        out
    }

    #[test]
    fn show_suit_classes_match_physical_counts_and_exact_histogram_bits() {
        let mut state = 2061003u64;
        let mut comparisons = 0;
        for case in 0..24 {
            let mut deck = full_deck();
            if case >= 4 {
                for i in (1..deck.len()).rev() {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    deck.swap(i, (state >> 32) as usize % (i + 1));
                }
            } else {
                // All four possible cut suits, same-suit prefixes, and jacks.
                deck.rotate_left(case * 13);
                deck.swap(0, 10);
            }
            let cut = deck[4];
            for public in 0..=4 {
                let known = &deck[..public];
                let available: Vec<_> = deck[public..].iter().copied()
                    .filter(|c| *c != cut && !deck[5..11].contains(c)).collect();
                let mut masks = [0u8; 13];
                for c in &available { masks[c.rank as usize] |= 1 << c.suit; }
                let ranks = suit_test_ranks(4 - public as u8);
                for row in &ranks {
                    let mut expected = [0u16; 7];
                    for remainder in cards_for_rank_counts(&available, row) {
                        let mut cards = known.to_vec();
                        cards.extend(remainder);
                        expected[score_flush_and_right_jack(&cards, cut, false) as usize] += 1;
                    }
                    assert_eq!(show_suit_class_counts(&masks, row, known, cut), expected,
                        "case={case} public={public} ranks={row:?}");
                    comparisons += 1;
                }
                let mut input = parse_decision_input("model=schell_table-peg_table-20.6;kind=peg;role=pone;aiHand=0,1,2,3;turnCard=4;aiScore=0;humanScore=0;humanHandCount=4").unwrap();
                input.human_table = known.to_vec();
                input.turn_card = cut;
                let hands = || ranks.iter().enumerate().map(|(i, &ranks)| WeightedRankHand {
                    ranks, weight: if i % 17 == 0 { 0.0 } else { ((i * 113 + 7) % 997) as f64 / 997.0 },
                });
                let bits = |v: Vec<(i32, f64)>| v.into_iter().map(|(s, w)| (s, w.to_bits())).collect::<Vec<_>>();
                let expected = bits(opponent_show_score_outcomes_with_scores(&input, &available, hands(), true));
                assert_eq!(bits(opponent_show_score_outcomes_classes(&input, &available, hands())), expected);
                assert_eq!(bits(opponent_show_score_outcomes(&input, &available, hands())), expected);
                input.model = MODEL_20_5.to_string();
                assert_eq!(bits(opponent_show_score_outcomes(&input, &available, hands())), expected);
            }
        }
        assert!(comparisons > 50_000);
    }


    #[test]
    fn model203_precomputed_scores_preserve_suited_pegging_show_histograms() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        for state in [
            "aiHand=0,3,4,9;humanHandCount=4",
            "aiHand=4,9;aiTable=0,3;humanTable=2,5;humanHandCount=2;plays=0,2,3,5;count=14;last=human;pegHistory=s0,o2,s3,o5",
            "aiHand=9;aiTable=0,3,4;humanTable=2,5,7;humanHandCount=1;plays=0,2,3,5,4,7;count=27;last=human;pegHistory=s0,o2,s3,o5,s4,o7",
        ] {
            let input = parse_decision_input(&format!("model={MODEL_20_3};kind=peg;role=pone;ownDiscards=1,6;turnCard=10;aiScore=95;humanScore=96;{state}")).unwrap();
            let hands = tables.pegging_policy_assets(&input).unwrap().opponent_keep_weights(&model1323_observation(&input)).unwrap();
            let known = known_cards_for_pegging(&input);
            let available = full_deck().into_iter().filter(|c| !known.contains(c)).collect::<Vec<_>>();
            let forecast = |cached| opponent_show_score_outcomes_with_scores(&input,&available,
                hands.iter().map(|&(ranks,weight)| WeightedRankHand { ranks,weight }),cached);
            let reference = forecast(false);
            assert!(!reference.is_empty());
            assert_eq!(reference,forecast(true));
        }
    }

    #[test]
    fn model203_precomputed_rank_scores_preserve_all_cut_histograms() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        for role in ["dealer", "pone"] {
            for cards in ["0,4,8,12,16,20", "4,17,30,43,0,12", "0,1,2,3,4,5", "8,9,10,11,12,25"] {
                let input = parse_decision_input(&format!("kind=discard;model={MODEL_20_3};role={role};aiHand={cards};aiScore=0;humanScore=0")).unwrap();
                let reference = model20_discard_context_with_scores(&input, &tables, |r,c|
                    score_hand_rank_only(&cards_for_rank_counts_for_scoring(r),c) as i32).unwrap().unwrap();
                let cached = model20_discard_context(&input, &tables).unwrap().unwrap();
                assert_eq!(reference.opponent_hands, cached.opponent_hands);
                assert_eq!(cached.opponent_hands.len(),46);
            }
        }
    }

    #[test]
    #[ignore = "release-only paired timing of complete discard-time hand forecasts"]
    fn model203_precomputed_rank_scores_timing() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let inputs = ["0,4,8,12,16,20", "4,17,30,43,0,12", "0,1,2,3,4,5", "8,9,10,11,12,25"].iter().map(|cards|
            parse_decision_input(&format!("kind=discard;model={MODEL_20_3};role=dealer;aiHand={cards};aiScore=0;humanScore=0")).unwrap()).collect::<Vec<_>>();
        for input in &inputs { model20_discard_context(input,&tables).unwrap(); }
        let mut runs = Vec::new();
        for repeat in 0..8 {
            for mode in [repeat%2,1-repeat%2] {
                let start = std::time::Instant::now();
                for input in &inputs {
                    std::hint::black_box(model20_discard_context_with_scores(input,&tables, |r,c| {
                        if mode==0 { score_hand_rank_only(&cards_for_rank_counts_for_scoring(r),c) as i32 }
                        else { crate::cards::score_four_rank_counts(r,c.rank) as i32 }
                    }).unwrap());
                }
                runs.push(serde_json::json!({"repeat":repeat,"precomputed":mode==1,"seconds":start.elapsed().as_secs_f64()}));
            }
        }
        std::fs::write(std::env::temp_dir().join("model203-hand-score-timing.json"),serde_json::to_vec(&runs).unwrap()).unwrap();
    }

    #[test]
    fn model203_discard_uses_histogram_only_crib_loader() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let input = parse_decision_input(&format!(
            "kind=discard;model={MODEL_20_3};role=dealer;aiHand=0,4,8,12,16,20;aiScore=119;humanScore=118"
        )).unwrap();
        let rows = crate::cards::combinations_indices(6, 2).into_iter().map(|indices| {
            let discard = vec![input.ai_hand[indices[0]], input.ai_hand[indices[1]]];
            (rank_counts(&input.ai_hand), rank_counts(&discard), input.role, vec![(1, 1, 1)])
        }).collect::<Vec<_>>();
        assert!(tables.corrections1323.set(Ok(Model1323CorrectionTable::fixture(&rows))).is_ok());
        assert!(matches!(recommend_discard_model1323(&input, &tables).unwrap(), Decision::Discard { .. }));
        assert!(tables.crib_rank203.get().is_some());
        assert!(tables.crib_rank.get().is_none());
    }

    #[test]
    fn model203_reused_posterior_preserves_show_forecasts_and_live_choice() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let mut input = parse_decision_input(&format!(
            "model={MODEL_20_3};kind=peg;role=pone;aiHand=4,9;aiTable=0,3;ownDiscards=1,6;turnCard=10;humanTable=2,5;humanHandCount=2;aiScore=95;humanScore=96;plays=0,2,3,5;count=14;last=human;pegHistory=s0,o2,s3,o5"
        )).unwrap();
        for scores in [(95, 96), (119, 120)] {
            (input.ai_score, input.human_score) = scores;
            let observation = model1323_observation(&input);
            let assets = tables.pegging_policy_assets(&input).unwrap();
            let prepared = assets.prepare_decision(&observation).unwrap();
            let mut expected = model1323_pegging_win_evaluator(&input, &tables, None).unwrap();
            let mut actual = model1323_pegging_win_evaluator(
                &input, &tables, Some(prepared.opponent_hands()),
            ).unwrap();
            let (PeggingWinMode::KnownCards(a), PeggingWinMode::KnownCards(b)) =
                (&actual.mode, &expected.mode) else { panic!("expected counting forecasts") };
            assert_eq!(a.pone_hand, b.pone_hand);
            assert_eq!(a.dealer_hand, b.dealer_hand);
            assert_eq!(a.crib, b.crib);
            for (own, opponent) in [(0, 0), (3, 2), (5, 7)] {
                assert_eq!(actual.win_probability(scores.0 + own, scores.1 + opponent).to_bits(),
                    expected.win_probability(scores.0 + own, scores.1 + opponent).to_bits());
            }
            let forecasts = assets.forecast_for_choice(&observation, None, &mut |own, opponent| {
                expected.win_probability(scores.0 + i32::from(own), scores.1 + i32::from(opponent))
            }).unwrap();
            let reference = select_peg_model1323(&input, &input.ai_hand, &forecasts, &mut expected).unwrap();
            let optimized = recommend_peg_model1323(&input, &input.ai_hand, &tables, None).unwrap();
            let values = |decision| match decision {
                Decision::Peg { card_id, ev, win_probability, .. } =>
                    (card_id, ev.map(f64::to_bits), win_probability.map(f64::to_bits)),
                _ => panic!("expected pegging decision"),
            };
            assert_eq!(values(optimized), values(reference));
        }
    }

    #[test]
    fn model205_pegging2_preserves_baseline_counting_valuation_exactly() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        for role in ["dealer", "pone"] {
            let input = parse_decision_input(&format!(
                "model={MODEL_20_5};kind=peg;role={role};aiHand=4,9;aiTable=0,3;ownDiscards=1,6;turnCard=10;humanTable=2,5;humanHandCount=2;aiScore=95;humanScore=96;plays=0,2,3,5;count=14;last=human;pegHistory=s0,o2,s3,o5"
            )).unwrap();
            let mut expected = model1323_pegging_win_evaluator(&input, &tables, None).unwrap();
            for model in [MODEL_20_5_PEGGING, MODEL_20_5_PEGGING2] {
                let mut changed = input.clone(); changed.model = model.into();
                let observation = model1323_observation(&changed);
                let prepared = tables.pegging_policy_assets(&changed).unwrap()
                    .prepare_decision(&observation).unwrap();
                let mut actual = model1323_pegging_win_evaluator(
                    &changed, &tables, Some(prepared.opponent_hands()),
                ).unwrap();
                let (PeggingWinMode::KnownCards(a), PeggingWinMode::KnownCards(b)) =
                    (&actual.mode, &expected.mode) else { panic!("must retain counting-aware valuation"); };
                assert_eq!(a.pone_hand, b.pone_hand);
                assert_eq!(a.dealer_hand, b.dealer_hand);
                assert_eq!(a.crib, b.crib);
                // Same score outcomes must retain bit-identical utilities,
                // including show/crib scoreouts and immediate pegging wins.
                for own in 95..=121 {
                    for other in 96..=121 {
                        assert_eq!(actual.win_probability(own, other).to_bits(),
                            expected.win_probability(own, other).to_bits(), "{model} {role} {own} {other}");
                    }
                }
                let forecasts = [
                    crate::model1323::PegCandidateForecast { action: RankPegAction::Play(4),
                        outcomes: vec![(0, 0, 0.25), (2, 1, 0.75)], posterior_worlds: 2, evaluated_worlds: 2 },
                    crate::model1323::PegCandidateForecast { action: RankPegAction::Play(9),
                        outcomes: vec![(1, 2, 0.5), (3, 0, 0.5)], posterior_worlds: 2, evaluated_worlds: 2 },
                ];
                let before = select_peg_model1323(&input, &input.ai_hand, &forecasts, &mut expected).unwrap();
                let after = select_peg_model1323(&changed, &changed.ai_hand, &forecasts, &mut actual).unwrap();
                let diagnostic = select_saved_model1323_forecasts(&changed, root.to_str().unwrap(), &forecasts).unwrap();
                assert_eq!(format!("{before:?}"), format!("{after:?}"));
                assert_eq!(format!("{after:?}"), format!("{diagnostic:?}"));
            }
        }
    }

    #[test]
    #[ignore = "requires the installed production correction asset; mandatory predeploy check"]
    fn model283_discard_policy_matches207_exactly() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        for role in ["pone", "dealer"] {
            let mut input = parse_decision_input(&format!("kind=discard;model={MODEL_20_7};role={role};aiHand=0,4,8,12,16,20;aiScore=75;humanScore=82")).unwrap();
            let expected = evaluate_decision(&input, root.to_str().unwrap()).unwrap();
            for model in [MODEL_28_3, MODEL_28_3_FAST] {
                input.model = model.into();
                let actual = evaluate_decision(&input, root.to_str().unwrap()).unwrap();
                assert_eq!(format!("{expected:?}"), format!("{actual:?}"));
            }
        }
    }

    #[test]
    fn model283_review_and_live_choice_use_the_same_forecast() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let input = parse_decision_input(&format!("model={MODEL_28_3};kind=peg;role=pone;aiHand=4,9;aiTable=0,3;ownDiscards=1,6;turnCard=10;humanTable=2,5;humanHandCount=2;aiScore=95;humanScore=96;plays=0,2,3,5;count=14;last=human;pegHistory=s0,o2,s3,o5")).unwrap();
        let chosen = evaluate_decision(&input, root.to_str().unwrap()).unwrap();
        let Decision::Peg{card_id:Some(card),..} = chosen else {panic!("play expected")};
        let review = review_decision(&input, &[card], root.to_str().unwrap()).unwrap();
        let selected = evaluate_selected_decision(&input, &[card], root.to_str().unwrap()).unwrap();
        assert_eq!(format!("{chosen:?}"), format!("{:?}", review.recommended));
        assert_eq!(format!("{chosen:?}"), format!("{:?}", review.selected));
        assert_eq!(format!("{chosen:?}"), format!("{selected:?}"));
    }

    #[test]
    fn model283_preserves_207_counting_and_crib_valuation_exactly() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        for role in ["dealer", "pone"] {
            let input = parse_decision_input(&format!(
                "model={MODEL_20_7};kind=peg;role={role};aiHand=4,9;aiTable=0,3;ownDiscards=1,6;turnCard=10;humanTable=2,5;humanHandCount=2;aiScore=95;humanScore=96;plays=0,2,3,5;count=14;last=human;pegHistory=s0,o2,s3,o5"
            )).unwrap();
            let mut expected = model1323_pegging_win_evaluator(&input, &tables, None).unwrap();
            for model in [MODEL_28_3, MODEL_28_3_FAST] {
                let mut changed = input.clone(); changed.model = model.into();
                let observation = model1323_observation(&changed);
                let prepared = tables.pegging_policy_assets(&changed).unwrap()
                    .prepare_decision(&observation).unwrap();
                let mut actual = model1323_pegging_win_evaluator(
                    &changed, &tables, Some(prepared.opponent_hands()),
                ).unwrap();
                let (PeggingWinMode::KnownCards(a), PeggingWinMode::KnownCards(b)) =
                    (&actual.mode, &expected.mode) else { panic!("must retain counting-aware valuation"); };
                assert_eq!(a.pone_hand, b.pone_hand);
                assert_eq!(a.dealer_hand, b.dealer_hand);
                assert_eq!(a.crib, b.crib);
                // Same score outcomes must retain bit-identical utilities,
                // including show/crib scoreouts and immediate pegging wins.
                for own in 95..=121 {
                    for other in 96..=121 {
                        assert_eq!(actual.win_probability(own, other).to_bits(),
                            expected.win_probability(own, other).to_bits(), "{model} {role} {own} {other}");
                    }
                }
                let forecasts = [
                    crate::model1323::PegCandidateForecast { action: RankPegAction::Play(4),
                        outcomes: vec![(0, 0, 0.25), (2, 1, 0.75)], posterior_worlds: 2, evaluated_worlds: 2 },
                    crate::model1323::PegCandidateForecast { action: RankPegAction::Play(9),
                        outcomes: vec![(1, 2, 0.5), (3, 0, 0.5)], posterior_worlds: 2, evaluated_worlds: 2 },
                ];
                let before = select_peg_model1323(&input, &input.ai_hand, &forecasts, &mut expected).unwrap();
                let after = select_peg_model1323(&changed, &changed.ai_hand, &forecasts, &mut actual).unwrap();
                let diagnostic = select_saved_model1323_forecasts(&changed, root.to_str().unwrap(), &forecasts).unwrap();
                assert_eq!(format!("{before:?}"), format!("{after:?}"));
                assert_eq!(format!("{after:?}"), format!("{diagnostic:?}"));
            }
        }
    }

    #[test]
    fn model207_crib_changes_with_go_evidence_without_changing_historical_cribs() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        for role in ["pone", "dealer"] {
            for model in [MODEL_20_6, MODEL_20_7] {
                let mut input = parse_decision_input(&format!("model={model};kind=peg;role={role};aiHand=2,6;aiTable=9,4;ownDiscards=1,3;turnCard=8;humanTable=10;humanHandCount=3;aiScore=95;humanScore=96;plays=9,10,4;count=25;last=ai;pegHistory=s9,o10,s4")).unwrap();
                let before = model1323_pegging_win_evaluator(&input, &tables, None).unwrap();
                input.public_history.push(PublicPegEvent::OpponentGo);
                let after = model1323_pegging_win_evaluator(&input, &tables, None).unwrap();
                let PeggingWinMode::KnownCards(before) = before.mode else { panic!("show histogram") };
                let PeggingWinMode::KnownCards(after) = after.mode else { panic!("show histogram") };
                if model == MODEL_20_7 { assert_ne!(before.crib, after.crib); }
                else { assert_eq!(before.crib, after.crib); }
                for distribution in [&before.crib, &after.crib] {
                    assert!((distribution.iter().map(|(_,p)| p).sum::<f64>() - 1.0).abs() < 1e-12);
                    assert!(distribution.iter().all(|(s,p)| (0..=29).contains(s) && p.is_finite() && *p > 0.0));
                }
                let observation = model1323_observation(&input);
                let prepared = tables.pegging_policy_assets(&input).unwrap().prepare_decision(&observation).unwrap();
                let reused = model1323_pegging_win_evaluator(&input, &tables, Some(prepared.opponent_hands())).unwrap();
                let PeggingWinMode::KnownCards(reused) = reused.mode else { panic!("show histogram") };
                assert_eq!(reused.crib, after.crib);
            }
        }
    }

    #[test]
    fn model203_show_forecast_uses_go_evidence_and_does_not_load_legacy_hold() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let mut input = parse_decision_input(&format!("model={MODEL_20_3};kind=peg;role=pone;aiHand=2,6;aiTable=9,4;ownDiscards=1,3;turnCard=8;humanTable=10;humanHandCount=3;aiScore=95;humanScore=96;plays=9,10,4;count=25;last=ai;pegHistory=s9,o10,s4")).unwrap();
        let before = model1323_pegging_win_evaluator(&input, &tables, None).unwrap();
        input.public_history.push(PublicPegEvent::OpponentGo);
        let after = model1323_pegging_win_evaluator(&input, &tables, None).unwrap();
        let PeggingWinMode::KnownCards(before) = before.mode else { panic!("expected show histogram") };
        let PeggingWinMode::KnownCards(after) = after.mode else { panic!("expected show histogram") };
        assert_ne!(before.dealer_hand, after.dealer_hand);
        assert_eq!(before.pone_hand, after.pone_hand);
        assert!((after.dealer_hand.iter().map(|(_, w)| w).sum::<f64>() - 1.0).abs() < 1e-12);
        assert!(tables.hold.get().is_none());
        assert!(tables.crib_rank.get().is_none());
        assert!(tables.crib_rank203.get().is_some());
        let posterior = tables.pegging_policy_assets(&input).unwrap()
            .opponent_keep_weights(&model1323_observation(&input)).unwrap();
        assert!(posterior.iter().all(|(h, _)| h[..6].iter().all(|n| *n == 0)));
        assert!(Arc::ptr_eq(tables.board_for_model1323(&input).unwrap(),
            tables.pegging_policy_assets(&input).unwrap().wp_board.as_ref().unwrap()));
    }

    #[test]
    fn model20_empirical_suit_rates_preserve_mass_and_legal_support() {
        use crate::model20_discards::{SuitEvidence, SuitedDiscardRates};
        let ranks = rank_counts(&cards_from_ids(&[0, 4]).unwrap());
        let mut rates = SuitedDiscardRates {
            overall_rate: 0.2,
            distinct_rate: 0.3,
            pairs: [SuitEvidence {
                observations: 100,
                same_suit: 80,
                rate: 0.8,
            }; 91],
        };
        let check = |rates: &SuitedDiscardRates, suited, unsuited, expected: (f64, f64)| {
            let actual = model20_discard_suit_weights(&ranks, 100.0, rates, suited, unsuited);
            assert!((actual.0 - expected.0).abs() < 1e-12);
            assert!((actual.1 - expected.1).abs() < 1e-12);
            assert!((actual.0 + actual.1 - 100.0).abs() < 1e-12);
        };
        check(&rates, 4, 12, (80.0, 20.0));
        check(&rates, 1, 3, (80.0, 20.0));
        check(&rates, 0, 3, (0.0, 100.0));
        check(&rates, 1, 0, (100.0, 0.0));
        for entry in &mut rates.pairs {
            entry.rate = 0.0;
        }
        check(&rates, 4, 12, (0.0, 100.0));
        rates.pairs = [SuitEvidence::default(); 91];
        check(&rates, 4, 12, (30.0, 70.0));
    }

    #[test]
    fn model20_conditioned_hand_scores_match_explicit_suit_enumeration() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        for role in ["dealer", "pone"] {
            let input = parse_decision_input(&format!(
                "kind=discard;model={MODEL_20_0};role={role};aiHand=0,4,8,12,40,41;aiScore=95;humanScore=105"
            )).unwrap();
            let context = model20_discard_context(&input, &tables).unwrap().unwrap();
            let deck: Vec<_> = full_deck()
                .into_iter()
                .filter(|c| !input.ai_hand.contains(c))
                .collect();
            assert_eq!(context.opponent_hands.len(), 46);
            for distribution in &context.opponent_hands {
                assert!((distribution.iter().map(|(_, w)| w).sum::<f64>() - 1.0).abs() < 1e-12);
            }
            let cut = deck[0];
            let available = &deck[1..];
            let ranks = tables
                .pegging_policy_assets(&input)
                .unwrap()
                .opening_keep_weights(other_role(input.role), &rank_counts(available))
                .unwrap();
            let mut expected = BTreeMap::new();
            let mut total = 0.0;
            for (ranks, weight) in ranks {
                let hands = cards_for_rank_counts(available, &ranks);
                let each = weight / hands.len() as f64;
                for hand in hands {
                    *expected
                        .entry(score_hand(&hand, cut, false) as i32)
                        .or_insert(0.0) += each;
                    total += each;
                }
            }
            let expected = normalized_score_outcomes(&expected, total);
            assert_eq!(expected.len(), context.opponent_hands[0].len());
            for ((score, weight), (actual_score, actual_weight)) in
                expected.iter().zip(&context.opponent_hands[0])
            {
                assert_eq!(score, actual_score);
                assert!((weight - actual_weight).abs() < 1e-11);
            }
            assert_ne!(context.opponent_hands[0], context.opponent_hands[1]);
        }
    }

    #[test]
    fn model20_live_crib_uses_opponent_suit_rates_and_preserves_frozen_ace() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        for role in ["dealer", "pone"] {
            let mut input = parse_decision_input(&format!(
                "kind=peg;model={MODEL_20_0};role={role};aiHand=16,20,24,28;ownDiscards=0,4;turnCard=8;humanHandCount=4;aiScore=95;humanScore=105"
            )).unwrap();
            let known = known_cards_for_pegging(&input);
            let expected = crib_score_outcomes_for_cut(
                &input.own_discards,
                input.turn_card,
                input.role,
                &known,
                tables.crib_rank().unwrap(),
                Some(
                    tables
                        .pegging_policy_assets(&input)
                        .unwrap()
                        .suited_discard_rates(other_role(input.role))
                        .unwrap(),
                ),
            );
            let frozen = model13_crib_score_outcomes_for_cut(
                &input.own_discards,
                input.turn_card,
                input.role,
                &known,
                tables.crib_rank().unwrap(),
            );
            assert_ne!(expected, frozen);
            assert!((expected.iter().map(|(_, w)| w).sum::<f64>() - 1.0).abs() < 1e-12);
            let PeggingWinMode::KnownCards(context) =
                model1323_pegging_win_evaluator(&input, &tables, None)
                    .unwrap()
                    .mode
            else {
                panic!("known-card evaluator required")
            };
            assert_eq!(context.crib, expected);
            assert!(
                tables.empirical.get().is_none(),
                "Model 20 must not load the 14.8 asset"
            );
            input.model = MODEL_13_23.into();
            let PeggingWinMode::KnownCards(context) =
                model1323_pegging_win_evaluator(&input, &tables, None)
                    .unwrap()
                    .mode
            else {
                panic!("known-card evaluator required")
            };
            assert_eq!(context.crib, frozen);
        }
    }

    #[test]
    #[ignore = "release timing check; requires the installed production correction asset"]
    fn model20_discard_timing() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let asset = tables.corrections1323().unwrap();
        let crib = tables.crib_rank().unwrap();
        let matrix = tables.verified_board1323().unwrap();
        let mut report = Vec::new();
        for (cards, own, opponent) in [
            ("0,4,8,12,16,20", 0, 0),
            ("16,17,18,36,40,44", 95, 105),
            ("0,1,2,3,48,49", 118, 117),
        ] {
            for role in ["dealer", "pone"] {
                let input = parse_decision_input(&format!(
                    "kind=discard;model={MODEL_20_0};role={role};aiHand={cards};aiScore={own};humanScore={opponent}"
                )).unwrap();
                let mut times = [Vec::new(), Vec::new(), Vec::new()];
                for repetition in 0..4 {
                    for index in 0..3 {
                        let mode = (index + repetition) % 3;
                        let mut board = BoardModel::from_board_matrix(Arc::clone(matrix));
                        let start = std::time::Instant::now();
                        let show = match mode {
                            0 => None,
                            1 => Some(Model20DiscardContext {
                                depleted_cribs: None,
                                opponent_hands: vec![
                                    score_phase_distribution_for_phase(
                                        if input.role == Role::Dealer {
                                            ScorePhase::HandPone
                                        } else {
                                            ScorePhase::HandDealer
                                        }
                                    );
                                    46
                                ],
                                suit_rates: tables
                                    .pegging_policy_assets(&input)
                                    .unwrap()
                                    .suited_discard_rates(other_role(input.role))
                                    .unwrap(),
                            }),
                            _ => model20_discard_context(&input, &tables).unwrap(),
                        };
                        let decision = recommend_discard_model1323_with_assets(
                            &input,
                            asset,
                            crib,
                            &mut board,
                            None,
                            show.as_ref(),
                        )
                        .unwrap();
                        std::hint::black_box(decision);
                        if repetition > 0 {
                            times[mode].push(start.elapsed().as_secs_f64() * 1000.0);
                        }
                    }
                }
                for values in &mut times {
                    values.sort_by(f64::total_cmp);
                }
                report.push(serde_json::json!({
                    "cards": cards, "role": role, "scores": [own, opponent],
                    "baselineMs": times[0], "suitedOnlyMs": times[1], "conditionedHandsMs": times[2],
                }));
            }
        }
        fs::write(
            std::env::temp_dir().join("model20-discard-timing.json"),
            serde_json::to_vec_pretty(&report).unwrap(),
        )
        .unwrap();
    }

    #[test]
    #[ignore = "requires the separately installed, verified 499 MiB correction asset"]
    fn model1323_full_asset_native_integration() {
        use sha2::{Digest, Sha256};
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let bytes =
            fs::read(root.join("rust/cribbage-shadow-engine/assets/model1323-corrections.bin"))
                .expect("install the completed correction asset before running this test");
        assert_eq!(bytes.len(), 522_911_094);
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            "ff0894471867cd80c636a46bb4c8c148b7300090a9b536dd61d991fea6fe293a"
        );
        drop(bytes);
        // Loading validates every joint row and its exact moments, as well as
        // the full-build header and frozen builder input identities.
        let tables = runtime_tables(root.to_str().unwrap()).unwrap();
        let asset = tables.corrections1323().unwrap();
        tables.policy_assets1323().unwrap();
        for ids in [
            [0, 4, 8, 12, 16, 20],
            [16, 17, 18, 36, 40, 44],
            [0, 1, 2, 3, 48, 49],
        ] {
            for role in [Role::Dealer, Role::Pone] {
                let mut input = model16_peg_input();
                input.kind = DecisionKind::Discard;
                input.model = MODEL_13_23.into();
                input.role = role;
                input.ai_hand = cards_from_ids(&ids).unwrap();
                for pair in crate::cards::combinations_indices(6, 2) {
                    let discard = [input.ai_hand[pair[0]], input.ai_hand[pair[1]]];
                    let row = asset
                        .row_for(&rank_counts(&input.ai_hand), &rank_counts(&discard), role)
                        .unwrap();
                    assert!(row.moments.total_weight > 0);
                    assert_eq!(
                        row.bins().map(|(_, _, weight)| weight).sum::<u128>(),
                        row.moments.total_weight
                    );
                }
                for (own, opponent) in [(0, 0), (95, 105), (118, 117)] {
                    input.ai_score = own;
                    input.human_score = opponent;
                    let Decision::Discard {
                        card_ids,
                        best_lead,
                        ev,
                        win_probability,
                    } = evaluate_decision(&input, root.to_str().unwrap()).unwrap()
                    else {
                        panic!("expected a native discard decision")
                    };
                    assert_eq!(card_ids.len(), 2);
                    assert_ne!(card_ids[0], card_ids[1]);
                    assert!(card_ids.iter().all(|id| ids.contains(id)));
                    let reviewed =
                        evaluate_selected_decision(&input, &card_ids, root.to_str().unwrap())
                            .unwrap();
                    let Decision::Discard {
                        ev: reviewed_ev,
                        win_probability: reviewed_wp,
                        ..
                    } = reviewed
                    else {
                        panic!("expected a reviewed discard")
                    };
                    assert_eq!(reviewed_ev, ev);
                    assert_eq!(reviewed_wp, win_probability);
                    assert_eq!(best_lead, None);
                    assert!(ev.unwrap().is_finite());
                    assert!((0.0..=1.0).contains(&win_probability.unwrap()));
                }
            }
        }
    }

    fn model16_peg_input() -> DecisionInput {
        DecisionInput {
            kind: DecisionKind::Peg,
            model: MODEL_16_0.to_string(),
            player: PlayerKey::Ai,
            role: Role::Pone,
            hand_start_scores: None,
            model284_segment: None,
            use_model284_board: false,
            ai_score: 120,
            human_score: 116,
            ai_hand: cards_from_ids(&[4, 5]).unwrap(),
            ai_table: Vec::new(),
            human_table: cards_from_ids(&[9]).unwrap(),
            human_hand_count: 3,
            own_discards: cards_from_ids(&[0, 1]).unwrap(),
            turn_card: Card::new(2).unwrap(),
            count: 10,
            turn: PlayerKey::Ai,
            go_player: None,
            last_player: Some(PlayerKey::Human),
            plays: cards_from_ids(&[9]).unwrap(),
            public_history: vec![PublicPegEvent::OpponentPlay(2)],
            peg_lead: None,
            model16_policy_mode: Model16PolicyMode::Argmax,
            model16_policy_sample: 0,
            decision_seed: 0,
        }
    }

    fn model16_artifact(input: &DecisionInput, selected_rank: u8) -> PolicyArtifact {
        let key = model16_policy_key(input).unwrap();
        let mut weights = [0_u16; 14];
        weights[selected_rank as usize] = POLICY_WEIGHT_TOTAL as u16;
        PolicyArtifact::new(
            PolicyArtifactMetadata {
                training_seed: 16,
                training_iterations: 100,
                checkpoint_checksum: 7,
                source_nodes: 1,
                source_singletons: 0,
                included_entries: 0,
                minimum_visits: 1,
                provenance: "model16-runtime-test".to_string(),
                backoff: "legal-information heuristic".to_string(),
            },
            vec![QuantizedPolicyEntry {
                key,
                legal_mask: key.expected_legal_mask(),
                confidence: 10,
                weights,
            }],
        )
        .unwrap()
    }

    fn model16_rank_state() -> RankPegState {
        let mut ai_hand = [0_u8; 13];
        ai_hand[4] = 1;
        ai_hand[5] = 1;
        let mut human_hand = [0_u8; 13];
        human_hand[0] = 1;
        human_hand[1] = 1;
        human_hand[2] = 1;
        let mut ai_discards = [0_u8; 13];
        ai_discards[0] = 1;
        ai_discards[1] = 1;
        RankPegState {
            hands: [ai_hand, human_hand],
            own_discards: [ai_discards, [0_u8; 13]],
            turn_rank: 2,
            scores: [120, 116],
            dealer: PegSeat::One,
            current: PegSeat::Zero,
            plays: vec![9],
            count: 10,
            go_player: None,
            last_player: Some(PegSeat::One),
            history: vec![RankPegEvent::Play {
                seat: PegSeat::One,
                rank: 9,
            }],
            winner: None,
            complete: false,
        }
    }

    #[test]
    fn model91_policy_access_allows_concurrent_workers() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::{Arc, Barrier};
        use std::time::Duration;

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("workspace root")
            .to_path_buf();
        let tables = Arc::new(RuntimeTables::new(
            root.to_str().expect("workspace root utf-8"),
        ));
        let start = Arc::new(Barrier::new(3));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut workers = Vec::new();
        for _ in 0..2 {
            let tables = Arc::clone(&tables);
            let start = Arc::clone(&start);
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            workers.push(std::thread::spawn(move || {
                start.wait();
                tables
                    .with_policy91(|_| {
                        let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(current, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(250));
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap();
            }));
        }
        start.wait();
        for worker in workers {
            worker.join().unwrap();
        }

        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }

    fn current_hand_outcome(
        own_pegging: i32,
        opponent_pegging: i32,
        own_hand: i32,
        opponent_hand: i32,
    ) -> CurrentHandOutcome {
        CurrentHandOutcome {
            own_pegging,
            opponent_pegging,
            own_hand,
            opponent_hand,
        }
    }

    #[test]
    fn current_hand_outcomes_preserve_scoring_components() {
        let mut outcomes = WeightedCurrentHandOutcomes::default();
        add_weight_current_hand_outcome(&mut outcomes, current_hand_outcome(0, 0, 6, 6), 1.0);
        add_weight_current_hand_outcome(&mut outcomes, current_hand_outcome(6, 6, 0, 0), 1.0);

        assert_eq!(outcomes.entries.len(), 2);
    }

    #[test]
    fn matrix_continuation_is_looked_up_after_known_current_hand_scores() {
        let matrix = Arc::new(BoardWinMatrix::from_function(|_, dealer, pone| {
            ((dealer as usize * 121) + pone as usize) as f64 / 14_640.0
        }));
        let mut context = PostPeggingWinContext {
            perspective_role: Role::Dealer,
            pone_is_perspective: false,
            dealer_is_perspective: true,
            pone_hand: vec![(3, 1.0)],
            dealer_hand: vec![(5, 1.0)],
            crib: vec![(7, 1.0)],
            memo: HashMap::new(),
            board: BoardModel::from_board_matrix(matrix),
        };

        let probability = post_pegging_win_probability(&mut context, 10, 20);
        let expected = 1.0 - (((23 * 121) + 22) as f64 / 14_640.0);
        assert!((probability - expected).abs() < 1e-12);
    }

    #[test]
    fn model13_ordered_current_hand_applies_heels_before_pegging() {
        let mut board = BoardModel::exact_joint_pegging_without_early_heuristic();
        let perspective_would_score_in_pegging = current_hand_outcome(1, 0, 0, 0);
        assert_eq!(
            model13_ordered_current_hand_win_probability(
                &mut board,
                120,
                119,
                Role::Pone,
                Role::Dealer,
                2,
                perspective_would_score_in_pegging,
                0,
            ),
            0.0
        );

        let opponent_would_score_in_pegging = current_hand_outcome(0, 1, 0, 0);
        assert_eq!(
            model13_ordered_current_hand_win_probability(
                &mut board,
                119,
                120,
                Role::Dealer,
                Role::Pone,
                2,
                opponent_would_score_in_pegging,
                0,
            ),
            1.0
        );
    }

    #[test]
    fn ordered_current_hand_awards_pone_hand_first() {
        let outcome = current_hand_outcome(0, 0, 6, 6);
        let mut collapsed_board = BoardModel::exact_joint_pegging_without_early_heuristic();
        let mut dealer_board = BoardModel::exact_joint_pegging_without_early_heuristic();
        let mut pone_board = BoardModel::exact_joint_pegging_without_early_heuristic();

        // This is the 15.2 failure mode: collapsing both hands before the
        // board call produces 121-121, and the perspective-first terminal
        // check incorrectly awards the dealer the game.
        assert_eq!(
            collapsed_board.future_win_probability_from_scores(
                121,
                121,
                Role::Pone,
                ScorePhase::PeggingPone,
            ),
            1.0
        );
        assert_eq!(
            ordered_current_hand_win_probability(
                &mut dealer_board,
                115,
                115,
                Role::Dealer,
                Role::Pone,
                outcome,
                12,
            ),
            0.0
        );
        assert_eq!(
            ordered_current_hand_win_probability(
                &mut pone_board,
                115,
                115,
                Role::Pone,
                Role::Dealer,
                outcome,
                12,
            ),
            1.0
        );
    }

    #[test]
    fn ordered_current_hand_resolves_pegging_before_hands() {
        let outcome = current_hand_outcome(1, 0, 0, 1);
        let mut board = BoardModel::exact_joint_pegging_without_early_heuristic();

        assert_eq!(
            ordered_current_hand_win_probability(
                &mut board,
                120,
                120,
                Role::Dealer,
                Role::Pone,
                outcome,
                0,
            ),
            1.0
        );
    }

    #[test]
    fn ordered_current_hand_resolves_dealer_hand_before_crib() {
        let outcome = current_hand_outcome(0, 0, 1, 0);
        let mut board = BoardModel::exact_joint_pegging_without_early_heuristic();

        assert_eq!(
            ordered_current_hand_win_probability(
                &mut board,
                120,
                100,
                Role::Dealer,
                Role::Pone,
                outcome,
                0,
            ),
            1.0
        );
    }

    #[test]
    fn ordered_current_hand_delays_dealer_crib_until_after_pone_hand() {
        let outcome = current_hand_outcome(0, 0, 0, 1);
        let mut board = BoardModel::exact_joint_pegging_without_early_heuristic();

        assert_eq!(
            ordered_current_hand_win_probability(
                &mut board,
                120,
                120,
                Role::Dealer,
                Role::Pone,
                outcome,
                1,
            ),
            0.0
        );
    }

    #[test]
    fn ordered_current_hand_keeps_joint_pegging_double_out_indeterminate() {
        let outcome = current_hand_outcome(1, 1, 0, 0);
        let mut board = BoardModel::exact_joint_pegging_without_early_heuristic();

        assert_eq!(
            ordered_current_hand_win_probability(
                &mut board,
                120,
                120,
                Role::Dealer,
                Role::Pone,
                outcome,
                0,
            ),
            0.5
        );
    }

    #[test]
    fn packed_rank_counts_preserve_distinct_counts() {
        let mut ranks_a = [0_u8; 13];
        let mut ranks_b = [0_u8; 13];
        ranks_a[0] = 1;
        ranks_a[12] = 4;
        ranks_b[0] = 2;
        ranks_b[12] = 3;

        assert_ne!(pack_rank_counts(&ranks_a), pack_rank_counts(&ranks_b));
        assert_eq!(pack_rank_counts(&ranks_a), (1_u64 << 0) | (4_u64 << 36));
    }

    #[test]
    fn packed_play_ranks_preserve_order_and_length() {
        assert_ne!(pack_play_ranks(&[6, 7]), pack_play_ranks(&[7, 6]));
        assert_ne!(pack_play_ranks(&[6]), pack_play_ranks(&[6, 0]));
        assert_eq!(pack_play_ranks(&[]), 0);
    }

    #[test]
    fn packed_pegging_keys_distinguish_state_fields() {
        let mut hands = [[0_u8; 13]; 2];
        hands[player_index(PlayerKey::Ai)][4] = 1;
        hands[player_index(PlayerKey::Human)][7] = 1;
        let base = PegSimulationState {
            hands,
            plays: vec![4, 7],
            count: 13,
            current: PlayerKey::Ai,
            go_player: None,
            last_player: Some(PlayerKey::Human),
            perspective: PlayerKey::Ai,
        };
        let mut reordered = base.clone();
        reordered.plays = vec![7, 4];
        let mut changed_hand = base.clone();
        changed_hand.hands[player_index(PlayerKey::Ai)][4] = 0;
        changed_hand.hands[player_index(PlayerKey::Ai)][5] = 1;

        assert_ne!(peg_simulation_key(&base), peg_simulation_key(&reordered));
        assert_ne!(peg_simulation_key(&base), peg_simulation_key(&changed_hand));
    }

    #[test]
    fn model16_policy_overrides_backoff_without_hidden_hand_search() {
        let input = model16_peg_input();
        let fallback =
            recommend_peg_model16(&input, &input.ai_hand, None, Model16Fallback::Heuristic)
                .unwrap();
        let artifact = model16_artifact(&input, 5);
        let learned = recommend_peg_model16(
            &input,
            &input.ai_hand,
            Some(&artifact),
            Model16Fallback::Heuristic,
        )
        .unwrap();

        assert!(matches!(
            fallback,
            Decision::Peg {
                card_id: Some(4),
                model16_policy: Some(Model16PolicyDecision {
                    source: Model16PolicySource::Fallback,
                    ..
                }),
                ..
            }
        ));
        assert!(matches!(
            learned,
            Decision::Peg {
                card_id: Some(5),
                ev: None,
                win_probability: None,
                model16_policy: Some(Model16PolicyDecision {
                    source: Model16PolicySource::Learned,
                    confidence: Some(10),
                    selected_weight: Some(65535),
                }),
                ..
            }
        ));
    }

    #[test]
    fn rank_state_policy_adapter_matches_live_model16_and_hides_opponent_cards() {
        let input = model16_peg_input();
        let artifact = model16_artifact(&input, 5);
        let first = model16_rank_state();
        let mut second = first.clone();
        second.hands[PegSeat::One.index()] = [0_u8; 13];
        second.hands[PegSeat::One.index()][7] = 3;

        let first_action =
            model16_policy_action_from_rank_state(&first, PegSeat::Zero, Some(&artifact)).unwrap();
        let second_action =
            model16_policy_action_from_rank_state(&second, PegSeat::Zero, Some(&artifact)).unwrap();

        assert_eq!(
            first_action,
            Model16RankPolicyAction {
                action: RankPegAction::Play(5),
                source: Model16PolicySource::Learned,
            }
        );
        assert_eq!(first_action, second_action);
    }

    #[test]
    fn model16_sampled_average_policy_respects_weight_boundaries() {
        let mut input = model16_peg_input();
        input.model16_policy_mode = Model16PolicyMode::Sample;
        let mut artifact = model16_artifact(&input, 5);
        artifact.entries[0].weights = [0; 14];
        artifact.entries[0].weights[4] = 32_767;
        artifact.entries[0].weights[5] = 32_768;

        input.model16_policy_sample = 0;
        assert!(matches!(
            recommend_peg_model16(
                &input,
                &input.ai_hand,
                Some(&artifact),
                Model16Fallback::Heuristic,
            )
            .unwrap(),
            Decision::Peg {
                card_id: Some(4),
                ..
            }
        ));
        input.model16_policy_sample = 32_766;
        assert!(matches!(
            recommend_peg_model16(
                &input,
                &input.ai_hand,
                Some(&artifact),
                Model16Fallback::Heuristic,
            )
            .unwrap(),
            Decision::Peg {
                card_id: Some(4),
                ..
            }
        ));
        input.model16_policy_sample = 32_767;
        assert!(matches!(
            recommend_peg_model16(
                &input,
                &input.ai_hand,
                Some(&artifact),
                Model16Fallback::Heuristic,
            )
            .unwrap(),
            Decision::Peg {
                card_id: Some(5),
                ..
            }
        ));
        input.model16_policy_sample = 65_534;
        assert!(matches!(
            recommend_peg_model16(
                &input,
                &input.ai_hand,
                Some(&artifact),
                Model16Fallback::Heuristic,
            )
            .unwrap(),
            Decision::Peg {
                card_id: Some(5),
                ..
            }
        ));
    }

    #[test]
    fn model16_fallback_override_bypasses_present_policy() {
        let mut input = model16_peg_input();
        input.model16_policy_mode = Model16PolicyMode::Fallback;
        let artifact = model16_artifact(&input, 5);
        assert!(matches!(
            recommend_peg_model16(
                &input,
                &input.ai_hand,
                Some(&artifact),
                Model16Fallback::Heuristic,
            )
            .unwrap(),
            Decision::Peg {
                card_id: Some(4),
                model16_policy: Some(Model16PolicyDecision {
                    source: Model16PolicySource::Fallback,
                    confidence: None,
                    selected_weight: None,
                }),
                ..
            }
        ));
    }

    #[test]
    fn model16_shared_policy_key_has_one_deterministic_action() {
        let input = model16_peg_input();
        let artifact = model16_artifact(&input, 5);
        let mut alternate_world = input.clone();
        // These legal/public cards affected the legacy opponent-world
        // enumerator but are intentionally outside the learned abstraction.
        // An actual hidden opponent hand is not present in DecisionInput at all.
        alternate_world.own_discards = cards_from_ids(&[13, 14]).unwrap();
        alternate_world.turn_card = Card::new(15).unwrap();
        alternate_world.peg_lead = Some(4);
        assert_eq!(
            model16_policy_key(&input).unwrap(),
            model16_policy_key(&alternate_world).unwrap()
        );

        let first = recommend_peg_model16(
            &input,
            &input.ai_hand,
            Some(&artifact),
            Model16Fallback::Heuristic,
        )
        .unwrap();
        let second = recommend_peg_model16(
            &alternate_world,
            &alternate_world.ai_hand,
            Some(&artifact),
            Model16Fallback::Heuristic,
        )
        .unwrap();
        assert_eq!(decision_json(&first), decision_json(&second));
    }

    #[test]
    fn model16_policy_file_is_loaded_once_and_reused() {
        let input = model16_peg_input();
        let artifact = model16_artifact(&input, 5);
        let root =
            std::env::temp_dir().join(format!("cribbage-model16-runtime-{}", std::process::id()));
        let path = root
            .join("rust")
            .join("cribbage-shadow-engine")
            .join("assets")
            .join("model16-pegging-policy.bin");
        artifact.save(&path).unwrap();
        let tables = RuntimeTables::new(root.to_str().unwrap());
        let first = tables.policy16().unwrap().unwrap();
        let second = tables.policy16().unwrap().unwrap();
        assert!(std::ptr::eq(first, second));
        assert_eq!(first, &artifact);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn model161_policy_miss_delegates_to_the_frozen_model13_pegging_path() {
        let mut input = model16_peg_input();
        input.model = MODEL_16_1.to_string();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("workspace root")
            .to_path_buf();
        let tables = RuntimeTables::new(root.to_str().expect("workspace root utf-8"));
        let mut expected_input = input.clone();
        expected_input.model = MODEL_13_0.to_string();
        let expected = recommend_peg_model13(&expected_input, &tables, None).unwrap();
        let actual = recommend_peg_model16(
            &input,
            &input.ai_hand,
            None,
            Model16Fallback::Model13(&tables),
        )
        .unwrap();

        match (expected, actual) {
            (
                Decision::Peg {
                    action: expected_action,
                    card_id: expected_card_id,
                    ev: expected_ev,
                    win_probability: expected_win_probability,
                    ..
                },
                Decision::Peg {
                    action,
                    card_id,
                    ev,
                    win_probability,
                    model16_policy:
                        Some(Model16PolicyDecision {
                            source: Model16PolicySource::Fallback,
                            confidence: None,
                            selected_weight: None,
                        }),
                },
            ) => {
                assert_eq!(action, expected_action);
                assert_eq!(card_id, expected_card_id);
                assert_eq!(ev, expected_ev);
                assert_eq!(win_probability, expected_win_probability);
            }
            other => panic!("expected Model 13 fallback parity, got {other:?}"),
        }
    }

    #[test]
    fn model131_live_pegging_is_exactly_model13() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("workspace root")
            .to_path_buf();
        let mut model13_input = model16_peg_input();
        model13_input.model = MODEL_13_0.to_string();
        let expected = recommend_peg(
            &model13_input,
            root.to_str().expect("workspace root utf-8"),
            None,
            None,
        )
        .unwrap();
        let mut model131_input = model13_input.clone();
        model131_input.model = MODEL_13_1.to_string();
        let actual = recommend_peg(
            &model131_input,
            root.to_str().expect("workspace root utf-8"),
            None,
            None,
        )
        .unwrap();

        match (expected, actual) {
            (
                Decision::Peg {
                    action: expected_action,
                    card_id: expected_card_id,
                    ev: expected_ev,
                    win_probability: expected_win_probability,
                    ..
                },
                Decision::Peg {
                    action,
                    card_id,
                    ev,
                    win_probability,
                    ..
                },
            ) => {
                assert_eq!(action, expected_action);
                assert_eq!(card_id, expected_card_id);
                assert_eq!(ev, expected_ev);
                assert_eq!(win_probability, expected_win_probability);
            }
            other => panic!("expected identical Model 13 pegging decisions, got {other:?}"),
        }
    }

    #[test]
    fn model131_discard_histogram_does_not_require_model13_pairwise_scan() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("workspace root")
            .to_path_buf();
        let tables = RuntimeTables::new(root.to_str().expect("workspace root utf-8"));
        let full_hand = cards_from_ids(&[0, 5, 10, 15, 20, 25]).unwrap();
        let discard = full_hand[..2].to_vec();
        let actual = model131_pegging_discard_option(
            &full_hand,
            &discard,
            Role::Pone,
            tables.discard_hist131().unwrap(),
        )
        .expect("Model 13.1 discard pegging option");

        assert_eq!(actual.best_lead, -1);
        assert!(actual.total_weight > 0.0);
        assert!(!actual.hist.entries.is_empty());
    }

    #[test]
    fn model163_scorer_uses_public_history_without_an_exact_lookup() {
        let mut input = model16_peg_input();
        input.model = MODEL_16_3.to_string();
        input.public_history = vec![
            PublicPegEvent::OpponentPlay(2),
            PublicPegEvent::OpponentGo,
            PublicPegEvent::Reset,
        ];
        let key = model163_scorer_key(&input).unwrap();
        let mut advantages = [0_i16; 14];
        advantages[4] = -100;
        advantages[5] = 100;
        let scorer = Model162ActionScorer::build_from_action_advantages(
            163,
            &[Model162ActionAdvantageEntry {
                key,
                legal_mask: model163_scorer_key(&input).unwrap().expected_legal_mask(),
                confidence: 1,
                advantages,
            }],
            64,
            1,
            "model163-runtime-test".to_string(),
        )
        .unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("workspace root")
            .to_path_buf();
        let tables = RuntimeTables::new(root.to_str().expect("workspace root utf-8"));
        let decision =
            recommend_peg_model163(&input, &input.ai_hand, Some(&scorer), &tables).unwrap();
        assert!(matches!(
            decision,
            Decision::Peg {
                card_id: Some(5),
                model16_policy: Some(Model16PolicyDecision {
                    source: Model16PolicySource::Scorer,
                    confidence: None,
                    ..
                }),
                ..
            }
        ));
    }

    #[test]
    fn model163_without_a_scorer_is_exactly_model13() {
        let mut input = model16_peg_input();
        input.model = MODEL_16_3.to_string();
        input.public_history = vec![
            PublicPegEvent::OpponentPlay(2),
            PublicPegEvent::OpponentGo,
            PublicPegEvent::Reset,
        ];
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("workspace root")
            .to_path_buf();
        let tables = RuntimeTables::new(root.to_str().expect("workspace root utf-8"));
        let mut model13_input = input.clone();
        model13_input.model = MODEL_13_0.to_string();
        let expected = recommend_peg_model13(&model13_input, &tables, None).unwrap();
        let actual = recommend_peg_model163(&input, &input.ai_hand, None, &tables).unwrap();
        match (expected, actual) {
            (
                Decision::Peg {
                    action: expected_action,
                    card_id: expected_card_id,
                    ev: expected_ev,
                    win_probability: expected_win_probability,
                    ..
                },
                Decision::Peg {
                    action,
                    card_id,
                    ev,
                    win_probability,
                    model16_policy:
                        Some(Model16PolicyDecision {
                            source: Model16PolicySource::Fallback,
                            confidence: None,
                            selected_weight: None,
                        }),
                },
            ) => {
                assert_eq!(action, expected_action);
                assert_eq!(card_id, expected_card_id);
                assert_eq!(ev, expected_ev);
                assert_eq!(win_probability, expected_win_probability);
            }
            other => panic!("expected Model 13 fallback parity, got {other:?}"),
        }
    }

    #[test]
    fn decision_parser_ignores_legacy_full_crib_and_uses_own_discards() {
        let input = parse_decision_input(
            "kind=peg;model=15.2;role=dealer;aiHand=0,1;aiTable=;humanTable=;humanHandCount=4;crib=4,5,6,7;ownDiscards=2,3;turnCard=8;count=0;turn=ai;go=-;last=-;plays=;pegLead=-",
        )
        .unwrap();

        assert_eq!(
            input
                .own_discards
                .iter()
                .map(|card| card.id)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );
        let mut known = known_cards_for_pegging(&input)
            .iter()
            .map(|card| card.id)
            .collect::<Vec<_>>();
        known.sort_unstable();
        assert_eq!(known, vec![0, 1, 2, 3, 8]);
        assert_eq!(
            upcoming_crib_score_distribution(&input, None),
            vec![(score_phase_average(ScorePhase::Crib).round() as i32, 1.0)]
        );

        let mut model16 = input.clone();
        model16.model = MODEL_16_0.to_string();
        assert!(!uses_ordered_current_hand_scoring(&input));
        assert!(uses_ordered_current_hand_scoring(&model16));
        model16.model = MODEL_16_1.to_string();
        assert!(uses_ordered_current_hand_scoring(&model16));
    }

    #[test]
    fn model911_hand_cache_follows_a_session_across_request_threads() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("workspace root")
            .to_path_buf();
        let beliefs = Model91EmpiricalBeliefs::load(
            root.join("rust/cribbage-shadow-engine/assets/model91-pegging-beliefs.bin"),
        )
        .unwrap();
        let factors = Model1322DeclineFactors::load(
            root.join("rust/cribbage-shadow-engine/assets/model1322-decline-factors.json"),
        )
        .unwrap();
        let cache = Model911HandCache::new();
        let mut first = Model132Observation {
            role: Role::Dealer,
            my_score: 20,
            opponent_score: 18,
            own_remaining: [0, 0, 0, 0, 1, 1, 0, 0, 0, 1, 1, 0, 0],
            own_played: [0; 13],
            opponent_played: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            own_discards: [0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            turn_rank: 12,
            current_series: vec![0],
            count: 1,
            go_player: None,
            last_player: Some(InfoActor::Opponent),
            public_history: vec![PublicPegEvent::OpponentPlay(0)],
        };
        let first_cache = cache.clone();
        let first_beliefs = beliefs.clone();
        let first_observation = first.clone();
        let first_action = std::thread::spawn(move || {
            first_cache.with_policy(&first_beliefs, factors, |policy| {
                policy.choose_action(&first_observation)
            })
        })
        .join()
        .unwrap()
        .unwrap();
        let RankPegAction::Play(first_rank) = first_action else {
            panic!("Model 9.11 returned go with four legal cards");
        };
        let before = cache.policy.lock().unwrap().as_ref().unwrap().stats();

        first.own_remaining[first_rank as usize] -= 1;
        first.own_played[first_rank as usize] += 1;
        first.opponent_played[1] += 1;
        first.current_series.extend([first_rank, 1]);
        first.count += crate::cards::VALUES[first_rank as usize] + crate::cards::VALUES[1];
        first.last_player = Some(InfoActor::Opponent);
        first.public_history.extend([
            PublicPegEvent::SelfPlay(first_rank),
            PublicPegEvent::OpponentPlay(1),
        ]);

        let second_cache = cache.clone();
        std::thread::spawn(move || {
            second_cache.with_policy(&beliefs, factors, |policy| policy.choose_action(&first))
        })
        .join()
        .unwrap()
        .unwrap();
        let after = cache.policy.lock().unwrap().as_ref().unwrap().stats();
        assert!(before.future_cache_entries > 0);
        assert!(after.future_cache_hits > before.future_cache_hits);
        assert_eq!(after.decision_cache_peak_entries, 0);

        cache.clear();
        assert!(cache.policy.lock().unwrap().is_none());
    }

    #[test]
    fn model13_decision_local_arena_matches_the_original_solver() {
        let mut own = [0_u8; 13];
        own[0] = 1;
        own[4] = 1;
        own[9] = 1;
        let mut opponent = [0_u8; 13];
        opponent[1] = 1;
        opponent[5] = 1;
        opponent[10] = 1;
        let root_scores = [37, 42];
        let old_state = OptimalPegSimulationState {
            hands: hands_for_perspective(own, opponent),
            plays: vec![2],
            count: 3,
            current: PlayerKey::Ai,
            go_player: None,
            last_player: Some(PlayerKey::Human),
            perspective: PlayerKey::Ai,
            scores: root_scores,
            root_scores,
            perspective_role: Role::Pone,
        };
        let mut old_evaluator = PeggingWinEvaluator {
            perspective_role: Role::Pone,
            mode: PeggingWinMode::HistoricPhase {
                board: BoardModel::new(),
            },
        };
        let old = simulate_optimal_pegging_distribution(
            old_state.clone(),
            &mut HashMap::new(),
            &mut old_evaluator,
        );

        let mut analysis = OptimalPegAnalysis::default();
        let key = analysis.ensure_state(CachedPegState {
            hands: old_state.hands,
            plays: old_state.plays,
            count: old_state.count,
            current: old_state.current,
            go_player: old_state.go_player,
            last_player: old_state.last_player,
            perspective: old_state.perspective,
            scores: old_state.scores,
            perspective_role: old_state.perspective_role,
        });
        let mut new_evaluator = PeggingWinEvaluator {
            perspective_role: Role::Pone,
            mode: PeggingWinMode::HistoricPhase {
                board: BoardModel::new(),
            },
        };
        let terminal = analysis.evaluate_state(key, &mut new_evaluator, &mut Vec::new());
        let new = outcome_from_scores(root_scores, terminal, PlayerKey::Ai);

        assert_eq!(new.outcomes.entries, old.outcomes.entries);
        assert_eq!(new.total_weight, old.total_weight);
    }

    #[test]
    fn model13_hand_cache_prunes_opponent_worlds_after_a_public_play() {
        let mut matching = [0_u8; 13];
        matching[1] = 1;
        matching[5] = 1;
        matching[10] = 1;
        let mut impossible = [0_u8; 13];
        impossible[1] = 1;
        impossible[6] = 1;
        impossible[11] = 1;
        let worlds = Model13OpponentWorlds {
            opponent_table: [0_u8; 13],
            hands: vec![matching, impossible],
        };
        let mut current_table = [0_u8; 13];
        current_table[5] = 1;

        let pruned = worlds.prune_to_public_table(current_table, 2).unwrap();

        assert_eq!(pruned.len(), 1);
        assert_eq!(pruned[0][1], 1);
        assert_eq!(pruned[0][5], 0);
        assert_eq!(pruned[0][10], 1);
    }

    #[test]
    fn model1323_hand_cache_survives_request_threads_and_clears_at_hand_end() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let mut input = model16_peg_input();
        input.model = MODEL_13_23.to_string();
        input.ai_score = 20;
        input.human_score = 18;
        input.ai_hand = cards_from_ids(&[4, 9]).unwrap();
        input.ai_table = cards_from_ids(&[0, 3]).unwrap();
        input.human_table = cards_from_ids(&[2, 5]).unwrap();
        input.human_hand_count = 2;
        input.own_discards = cards_from_ids(&[1, 6]).unwrap();
        input.turn_card = Card::new(10).unwrap();
        input.count = 14;
        input.plays = cards_from_ids(&[0, 2, 3, 5]).unwrap();
        input.public_history = vec![
            PublicPegEvent::SelfPlay(0),
            PublicPegEvent::OpponentPlay(2),
            PublicPegEvent::SelfPlay(3),
            PublicPegEvent::OpponentPlay(5),
        ];
        let cache = Model13HandCache::new();
        for _ in 0..2 {
            let input = input.clone();
            let cache = cache.clone();
            let root = root.clone();
            std::thread::spawn(move || {
                let expected = evaluate_decision(&input, &root).unwrap();
                let actual =
                    evaluate_decision_with_caches(&input, &root, None, Some(&cache)).unwrap();
                assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
                assert!(cache.model1323.is_populated());
            })
            .join()
            .unwrap();
        }
        assert!(cache.model1323.is_populated());
        cache.clear();
        assert!(!cache.model1323.is_populated());
    }

    #[test]
    fn model13_and_model13215_both_use_the_hand_cache() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("workspace root")
            .to_path_buf();
        for model in [MODEL_13_0, MODEL_13_215] {
            let mut input = model16_peg_input();
            input.model = model.to_string();
            input.ai_score = 20;
            input.human_score = 18;
            let cache = Model13HandCache::new();

            evaluate_decision_with_caches(
                &input,
                root.to_str().expect("workspace root utf-8"),
                None,
                Some(&cache),
            )
            .unwrap();

            assert!(cache.opponent_worlds.lock().unwrap().is_some(), "{model}");
            cache.clear();
            assert!(cache.opponent_worlds.lock().unwrap().is_none(), "{model}");
        }
    }
}
