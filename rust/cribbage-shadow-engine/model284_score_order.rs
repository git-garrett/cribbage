//! First-to-121 probabilities for ambiguous discard-time pegging outcomes.
use super::{Card, DecisionInput, Model13PeggingOption, Role, MODEL_28_4};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

const ASSET: &[u8] = include_bytes!("assets/model284-pegging-score-order.bin");
const SHA256: &str = "609ddc2f1c2e20d96a1a53c495b28d85bc5136863b8194e1643d1c638bdd4cd1";
const MAX_GAP: usize = 10;
const GAP_PAIRS: usize = MAX_GAP * MAX_GAP;
const DEALER_TOTALS: usize = 22;
const PONE_TOTALS: usize = 18;
const PRIOR_WEIGHT: f64 = 20.0;

struct Table {
    detailed: Vec<f64>,
    pooled: [f64; GAP_PAIRS],
}

fn gap_index(dealer: usize, pone: usize) -> usize {
    (dealer - 1) * MAX_GAP + pone - 1
}

impl Table {
    fn load() -> Result<Self, String> {
        if format!("{:x}", Sha256::digest(ASSET)) != SHA256 {
            return Err("28.4 pegging score-order asset checksum mismatch".into());
        }
        if format!("{:x}", Sha256::digest(RANK_ASSET))
            != "166e7569e208ee8ef204194121370211dd01536a627f1ac92995ee75f21127a6"
        {
            return Err("Dealer keep asset checksum mismatch".into());
        }
        // The pinned file contains sorted, unique 12-byte records:
        // dealer/pone totals, dealer/pone gaps, supporting hands, dealer-first hands.
        let mut counts = vec![(0u32, 0u32); DEALER_TOTALS * PONE_TOTALS * GAP_PAIRS];
        let mut pools = [(0u64, 0u64); GAP_PAIRS];
        for row in ASSET.chunks_exact(12) {
            let gap = gap_index(row[2] as usize, row[3] as usize);
            let totals = row[0] as usize * PONE_TOTALS + row[1] as usize;
            let hands = u32::from_le_bytes(row[4..8].try_into().unwrap());
            let first = u32::from_le_bytes(row[8..12].try_into().unwrap());
            counts[totals * GAP_PAIRS + gap] = (hands, first);
            pools[gap].0 += u64::from(hands);
            pools[gap].1 += u64::from(first);
        }
        let rate = |hands: u64, first: u64| (first as f64 + 0.5) / (hands as f64 + 1.0);
        let pooled = pools.map(|(hands, first)| rate(hands, first));
        let detailed = counts
            .into_iter()
            .enumerate()
            .map(|(index, (hands, first))| {
                let gap = index % GAP_PAIRS;
                if hands == 0 {
                    return pooled[gap];
                }
                // Exclude this cell from its parent so its observations enter only once.
                let (all_hands, all_first) = pools[gap];
                let parent = rate(all_hands - u64::from(hands), all_first - u64::from(first));
                (f64::from(first) + PRIOR_WEIGHT * parent) / (f64::from(hands) + PRIOR_WEIGHT)
            })
            .collect();
        Ok(Self { detailed, pooled })
    }

    fn dealer_first(&self, dealer: i32, pone: i32, gap: usize) -> f64 {
        if dealer < DEALER_TOTALS as i32 && pone < PONE_TOTALS as i32 {
            self.detailed[(dealer as usize * PONE_TOTALS + pone as usize) * GAP_PAIRS + gap]
        } else {
            self.pooled[gap]
        }
    }
}

pub(super) struct ScoreOrder {
    table: &'static Table,
    dealer: bool,
    dealer_gap: i32,
    pone_gap: i32,
    jack_probability: f64,
}

impl ScoreOrder {
    pub(super) fn for_discard(
        input: &DecisionInput,
        deck: &[Card],
    ) -> Result<Option<Self>, String> {
        if input.model != MODEL_28_4 {
            return Ok(None);
        }
        let dealer = input.role == Role::Dealer;
        let (d, p) = if dealer {
            (input.ai_score, input.human_score)
        } else {
            (input.human_score, input.ai_score)
        };
        let (dealer_gap, pone_gap) = (121 - d, 121 - p);
        if !(1..=MAX_GAP as i32 + 2).contains(&dealer_gap)
            || !(1..=MAX_GAP as i32).contains(&pone_gap)
        {
            return Ok(None);
        }
        static TABLE: OnceLock<Result<Table, String>> = OnceLock::new();
        let table = TABLE
            .get_or_init(Table::load)
            .as_ref()
            .map_err(Clone::clone)?;
        let jack_probability =
            deck.iter().filter(|c| c.rank == 10).count() as f64 / deck.len() as f64;
        Ok(Some(Self {
            table,
            dealer,
            dealer_gap,
            pone_gap,
            jack_probability,
        }))
    }

    pub(super) fn adjustment(
        &self,
        pegging: &Model13PeggingOption,
        keep: &[Card],
        dealt: &[Card],
    ) -> f64 {
        let shift = if self.dealer {
            suit_aware_shift(keep, dealt)
        } else {
            0.0
        };
        self.adjustment_with_shift(pegging, shift)
    }

    fn adjustment_with_shift(&self, pegging: &Model13PeggingOption, shift: f64) -> f64 {
        // Counting points cannot affect a race already won during pegging.
        let mut delta = 0.0;
        for ((own, opponent), weight) in &pegging.hist.entries {
            let (dt, pt) = if self.dealer {
                (*own, *opponent)
            } else {
                (*opponent, *own)
            };
            if pt < self.pone_gap || dt < self.dealer_gap - 2 {
                continue;
            }
            for (gap, cut_weight) in [
                (self.dealer_gap, 1.0 - self.jack_probability),
                (self.dealer_gap - 2, self.jack_probability),
            ] {
                if !(1..=MAX_GAP as i32).contains(&gap) || dt < gap {
                    continue;
                }
                let key = gap_index(gap as usize, self.pone_gap as usize);
                let q = self.table.dealer_first(dt, pt, key);
                let conditional = (1.0 + shift) * q / (1.0 + shift * q);
                delta += weight * cut_weight * (conditional - 0.5);
            }
        }
        if self.dealer {
            delta / pegging.total_weight
        } else {
            -delta / pegging.total_weight
        }
    }
}

const RANK_ASSET: &[u8; 1820 * 8] = include_bytes!("assets/dealer-ranks.bin");
const INDEX: [[usize; 13]; 4] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
    [0, 1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 66, 78],
    [0, 1, 4, 10, 20, 35, 56, 84, 120, 165, 220, 286, 364],
    [0, 1, 5, 15, 35, 70, 126, 210, 330, 495, 715, 1001, 1365],
];

fn keep_index(mut ranks: [u8; 4]) -> usize {
    ranks.sort_unstable();
    ranks
        .iter()
        .enumerate()
        .map(|(i, &r)| INDEX[i][r as usize])
        .sum()
}

fn dealer_odds_shift(keep: &[Card]) -> f64 {
    let index = keep_index([keep[0].rank, keep[1].rank, keep[2].rank, keep[3].rank]);
    f64::from_le_bytes(RANK_ASSET[8 * index..8 * index + 8].try_into().unwrap())
}

const SUIT_BETA: [f64; 3] = [
    0.022736522788579946,
    0.009276880339579402,
    -0.01970528935923439,
];
// Discard-time features, centered over random suits for the same six ranks.
fn suit_features(keep: &[Card], dealt: &[Card]) -> [f64; 3] {
    let mut seen = [0u8; 4];
    let mut dealt_jacks = 0;
    for c in dealt {
        seen[c.suit as usize] += 1;
        dealt_jacks += usize::from(c.rank == 10);
    }
    let mut distinct_pairs = 0;
    let mut suited_pairs = 0;
    let mut nobs = 0.0;
    for (i, c) in keep.iter().enumerate() {
        if c.rank == 10 {
            nobs += f64::from(13 - seen[c.suit as usize]) - (12.0 - (6 - dealt_jacks) as f64 / 4.0);
        }
        for other in &keep[..i] {
            distinct_pairs += usize::from(c.rank != other.rank);
            suited_pairs += usize::from(c.suit == other.suit);
        }
    }
    let mut flush = 0.0;
    if distinct_pairs == 6 {
        let new_ranks = dealt
            .iter()
            .filter(|d| keep.iter().all(|k| k.rank != d.rank))
            .count();
        let mean = (4.0 + (9.0 - new_ranks as f64 / 4.0) / 46.0) / 64.0;
        let known = if suited_pairs == 6 {
            4.0 + f64::from(13 - seen[keep[0].suit as usize]) / 46.0
        } else {
            0.0
        };
        flush = (known - mean) / 4.0;
    }
    [
        flush,
        nobs,
        (suited_pairs as f64 - distinct_pairs as f64 / 4.0) / 2.0,
    ]
}

fn suit_aware_shift(keep: &[Card], dealt: &[Card]) -> f64 {
    let f = suit_features(keep, dealt);
    let log_odds = f[0] * SUIT_BETA[0] + f[1] * SUIT_BETA[1] + f[2] * SUIT_BETA[2];
    (1.0 + dealer_odds_shift(keep)) * log_odds.exp() - 1.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{parse_decision_input, WeightedPairI32};

    fn forecast(own: i32, opponent: i32) -> Model13PeggingOption {
        Model13PeggingOption {
            my_ev: own as f64,
            opponent_ev: opponent as f64,
            best_lead: -1,
            hist: WeightedPairI32 {
                entries: vec![((own, opponent), 1.0)],
                ..Default::default()
            },
            total_weight: 1.0,
        }
    }

    fn race(model: &str, role: &str, own: i32, other: i32, cut_rank: u8) -> Option<ScoreOrder> {
        let input = parse_decision_input(&format!("kind=discard;model={model};role={role};aiScore={own};humanScore={other};aiHand=0,1,2,3,4,5")).unwrap();
        ScoreOrder::for_discard(&input, &[Card::new(cut_rank).unwrap()]).unwrap()
    }

    #[test]
    fn observed_cell_preserves_pone_and_dealer_perspectives() {
        let dealer = race("28.4", "dealer", 119, 118, 6).unwrap();
        let pone = race("28.4", "pone", 118, 119, 6).unwrap();
        let parent = (6093.0 - 190.0 + 0.5) / (9364.0 - 685.0 + 1.0);
        let expected = (190.0 + 20.0 * parent) / 705.0 - 0.5;
        assert!((dealer.adjustment_with_shift(&forecast(2, 3), 0.0) - expected).abs() < 1e-12);
        assert!((pone.adjustment_with_shift(&forecast(3, 2), 0.0) + expected).abs() < 1e-12);
        assert_eq!(dealer.adjustment_with_shift(&forecast(1, 3), 0.0), 0.0);
    }

    #[test]
    fn every_rank_keep_has_one_compatible_record() {
        let mut index = 0;
        for d in 0..13 {
            for c in 0..=d {
                for b in 0..=c {
                    for a in 0..=b {
                        assert_eq!(keep_index([d, a, c, b]), index);
                        let shift = f64::from_le_bytes(
                            RANK_ASSET[index * 8..index * 8 + 8].try_into().unwrap(),
                        );
                        assert!(shift.is_finite() && shift > -1.0);
                        index += 1;
                    }
                }
            }
        }
        assert_eq!(index, 1820);
    }

    #[test]
    fn exact_suit_math_matches_deck_enumeration_inputs() {
        for (ids, expected) in [
            ([0, 1, 2, 10, 24, 16], [1.0325662364130437, -1.75, 2.25]),
            ([10, 23, 0, 1, 36, 12], [0.0, -1.5, 0.875]),
            ([39, 40, 41, 42, 43, 44], [1.0216966711956523, 0.0, 2.25]),
            ([0, 13, 23, 2, 40, 5], [0.0, 0.25, 0.375]),
            ([10, 23, 36, 49, 3, 16], [0.0, 0.0, 0.0]),
        ] {
            let cards = ids.map(|id| Card::new(id).unwrap());
            let actual = suit_features(&cards[..4], &cards);
            for i in 0..3 {
                assert!((actual[i] - expected[i]).abs() < 1e-12);
            }
        }
    }
    #[test]
    fn only_dealer_uses_the_four_kept_ranks() {
        let keep = [4, 5, 6, 7].map(|id| Card::new(id).unwrap());
        let dealer = race("28.4", "dealer", 119, 118, 6).unwrap();
        let base = 0.5 + dealer.adjustment_with_shift(&forecast(2, 3), 0.0);
        let dealt = [4, 5, 6, 7, 8, 9].map(|id| Card::new(id).unwrap());
        let shift = suit_aware_shift(&keep, &dealt);
        let expected = (1.0 + shift) * base / (1.0 + shift * base);
        assert!((dealer.adjustment(&forecast(2, 3), &keep, &dealt) + 0.5 - expected).abs() < 1e-12);
        let pone = race("28.4", "pone", 118, 119, 6).unwrap();
        assert_eq!(
            pone.adjustment(&forecast(3, 2), &keep, &dealt),
            pone.adjustment_with_shift(&forecast(3, 2), 0.0)
        );
    }

    #[test]
    fn heels_precede_pegging_and_only_284_uses_the_table() {
        assert!(race("28.3", "dealer", 119, 118, 6).is_none());
        assert!(race("28.4", "pone", 110, 119, 6).is_none());
        assert_eq!(
            race("28.4", "dealer", 119, 118, 10)
                .unwrap()
                .adjustment_with_shift(&forecast(2, 3), 0.0),
            0.0
        );
        assert_eq!(
            race("28.4", "dealer", 109, 118, 6)
                .unwrap()
                .adjustment_with_shift(&forecast(11, 3), 0.0),
            0.0
        );
        assert_eq!(
            race("28.4", "dealer", 109, 118, 10)
                .unwrap()
                .adjustment_with_shift(&forecast(11, 3), 0.0),
            race("28.4", "dealer", 111, 118, 6)
                .unwrap()
                .adjustment_with_shift(&forecast(11, 3), 0.0)
        );
    }
}
