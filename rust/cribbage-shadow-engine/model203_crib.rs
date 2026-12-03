//! Indexed crib rank scores and smoothed, role-specific opponent discard priors.
use crate::board::Role;
use crate::cards::Card;
use crate::model20_discards::SuitedDiscardRates;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

pub(crate) const ASSET_NAME: &str = "model203-crib.bin";
const PAIRS: usize = 91;
const SCORES: usize = PAIRS * 13 * PAIRS;

pub struct Model203CribTable {
    probabilities: [[f64; PAIRS]; 2],
    scores: Box<[u8]>,
    pairs: [[u8; 2]; PAIRS],
}

struct CribPairGroup {
    rank_pair: usize,
    nobs: usize,
    both_in_cut_suit: bool,
    probability: f64,
}

/// All 15 candidate discards share these opponent probabilities for this cut.
pub(crate) struct DiscardCribCut<'a> {
    table: &'a Model203CribTable,
    cut: Card,
    groups: Vec<CribPairGroup>,
}

impl DiscardCribCut<'_> {
    pub(crate) fn outcomes(&self, discard: &[Card]) -> Vec<(i32, f64)> {
        let own = pair_index(discard[0].rank, discard[1].rank);
        let own_nobs = usize::from(discard.iter().any(|c| c.rank == 10 && c.suit == self.cut.suit));
        let can_flush = discard.iter().all(|c| c.suit == self.cut.suit);
        let mut scores = [0.0; 30];
        for group in &self.groups {
            let rank_score = self.table.rank_score(own, self.cut.rank, group.rank_pair);
            let flush = if can_flush && group.both_in_cut_suit { 5 } else { 0 };
            scores[usize::from(rank_score) + own_nobs + group.nobs + flush] += group.probability;
        }
        scores.into_iter().enumerate()
            .filter_map(|(score, p)| (p > 0.0).then_some((score as i32, p))).collect()
    }
}

pub(crate) fn pair_index(a: u8, b: u8) -> usize {
    let (first, second) = (usize::from(a.min(b)), usize::from(a.max(b)));
    (12 - first) * (13 - first) / 2 + 12 - second
}

impl Model203CribTable {
    pub(crate) fn rank_score(&self, own: usize, cut: u8, other: usize) -> u8 {
        self.scores[(own * 13 + cut as usize) * PAIRS + other]
    }
    pub(crate) fn load(path: &Path) -> Result<Self, String> {
        Self::decode(&fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?)
    }

    fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 64 || &bytes[..8] != b"M203CR01" {
            return Err("invalid Model 20.3 crib header".into());
        }
        let field =
            |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        let (version, roles, pairs, ranks, metadata_len, payload_len) = (
            field(8),
            field(12),
            field(16),
            field(20),
            field(24),
            field(28),
        );
        if (version, roles, pairs, ranks) != (1, 2, PAIRS, 13)
            || bytes.len() - 64 != payload_len
            || metadata_len.checked_add(2 * PAIRS * 16 + SCORES) != Some(payload_len)
            || Sha256::digest(&bytes[64..]).as_slice() != &bytes[32..64]
        {
            return Err("Model 20.3 crib dimensions/length/checksum mismatch".into());
        }
        let metadata: serde_json::Value = serde_json::from_slice(&bytes[64..64 + metadata_len])
            .map_err(|e| format!("Model 20.3 crib provenance: {e}"))?;
        if metadata["schemaVersion"].as_u64() != Some(1)
            || metadata["modelVersion"].as_str() != Some("20.3")
        {
            return Err("invalid Model 20.3 crib provenance".into());
        }
        let mut probabilities = [[0.0; PAIRS]; 2];
        let mut offset = 64 + metadata_len;
        for (role, row) in probabilities.iter_mut().enumerate() {
            let mut count = 0u64;
            for p in row.iter_mut() {
                count = count
                    .checked_add(u64::from_le_bytes(
                        bytes[offset..offset + 8].try_into().unwrap(),
                    ))
                    .ok_or("Model 20.3 crib count overflow")?;
                *p = f64::from_le_bytes(bytes[offset + 8..offset + 16].try_into().unwrap());
                if !p.is_finite() || *p <= 0.0 || *p > 1.0 {
                    return Err("invalid Model 20.3 crib probability".into());
                }
                offset += 16;
            }
            let name = ["dealer", "pone"][role];
            if (row.iter().sum::<f64>() - 1.0).abs() > 1e-12
                || metadata["observationsByRole"][name].as_u64() != Some(count)
            {
                return Err("Model 20.3 crib mass/count mismatch".into());
            }
        }
        let mut pair_ranks = [[0; 2]; PAIRS];
        for first in 0..13u8 {
            for second in first..13u8 {
                pair_ranks[pair_index(first, second)] = [first, second];
            }
        }
        let scores = bytes[offset..].to_vec().into_boxed_slice();
        for (own, [a, b]) in pair_ranks.iter().copied().enumerate() {
            for cut in 0..13u8 {
                for (other, [c, d]) in pair_ranks.iter().copied().enumerate() {
                    let impossible = a == b && a == cut && a == c && a == d;
                    let score = scores[(own * 13 + usize::from(cut)) * PAIRS + other];
                    if (score == 255) != impossible || (!impossible && score > 28) {
                        return Err("invalid Model 20.3 crib score/support".into());
                    }
                }
            }
        }
        Ok(Self {
            probabilities,
            scores,
            pairs: pair_ranks,
        })
    }

    pub(crate) fn rank_mean(&self, role: u8, ranks: &[u8; 13], cut: u8) -> Option<f64> {
        if role > 1 || cut >= 13 || ranks.iter().sum::<u8>() != 2 {
            return None;
        }
        let mut cards = ranks
            .iter()
            .enumerate()
            .flat_map(|(r, n)| std::iter::repeat(r as u8).take(*n as usize));
        let own = pair_index(cards.next()?, cards.next()?);
        let row = &self.scores[(own * 13 + cut as usize) * PAIRS..][..PAIRS];
        let mut total = 0.0;
        let mut points = 0.0;
        for (score, weight) in row.iter().zip(&self.probabilities[1 - role as usize]) {
            if *score != 255 {
                total += weight;
                points += f64::from(*score) * weight;
            }
        }
        Some((points / total * 100_000.0).round() / 100_000.0)
    }

    /// Available cards exclude our six cards and this hypothetical cut.
    pub(crate) fn discard_crib_cut(
        &self, prior: &[f64; PAIRS], cut: Card, available: &[Card], rates: &SuitedDiscardRates,
    ) -> Result<DiscardCribCut<'_>, String> {
        // The lookup already conditions on rank depletion. Split that mass over
        // surviving physical pairs, then apply the likelihood of their exact suits.
        let counts = crate::cards::rank_counts(available);
        let per_pair: [f64; PAIRS] = std::array::from_fn(|i| {
            let [a, b] = self.pairs[i];
            let n = counts[a as usize];
            let count = if a == b { n * n.saturating_sub(1) / 2 } else { n * counts[b as usize] };
            if count == 0 { 0.0 } else { prior[i] / f64::from(count) }
        });
        let mut mass = [[[0.0; 2]; 2]; PAIRS];
        let mut total = 0.0;
        for (i, a) in available.iter().enumerate() {
            for b in &available[i + 1..] {
                let pair = pair_index(a.rank, b.rank);
                // For distinct ranks uniform suits give 1/4 suited and 3/4 mixed.
                let likelihood = if a.rank == b.rank {
                    1.0
                } else if a.suit == b.suit {
                    rates.rate_at(pair) / 0.25
                } else {
                    (1.0 - rates.rate_at(pair)) / 0.75
                };
                let weight = per_pair[pair] * likelihood;
                let nobs = usize::from((a.rank == 10 && a.suit == cut.suit)
                    || (b.rank == 10 && b.suit == cut.suit));
                let flush = usize::from(a.suit == cut.suit && b.suit == cut.suit);
                mass[pair][nobs][flush] += weight;
                total += weight;
            }
        }
        if !total.is_finite() || total <= 0.0 {
            return Err("discard-time crib has no finite positive probability mass".into());
        }
        let mut groups = Vec::with_capacity(PAIRS * 2);
        for (rank_pair, by_nobs) in mass.into_iter().enumerate() {
            for (nobs, by_flush) in by_nobs.into_iter().enumerate() {
                for (flush, weight) in by_flush.into_iter().enumerate() {
                    if weight > 0.0 {
                        groups.push(CribPairGroup {
                            rank_pair, nobs, both_in_cut_suit: flush == 1, probability: weight / total,
                        });
                    }
                }
            }
        }
        Ok(DiscardCribCut { table: self, cut, groups })
    }

    pub(crate) fn outcomes(
        &self,
        discard: &[Card],
        cut: Card,
        role: Role,
        known: &[Card],
        rates: Option<&SuitedDiscardRates>,
    ) -> Vec<(i32, f64)> {
        self.outcomes_with_weights(discard, cut, known,
            &self.probabilities[if role == Role::Dealer { 1 } else { 0 }], rates)
    }

    /// Score an already-conditioned rank-pair distribution. Its mass must not
    /// be depleted again here. Physical suits still exclude all public cards.
    pub(crate) fn outcomes_with_weights(
        &self,
        discard: &[Card],
        cut: Card,
        known: &[Card],
        weights: &[f64; PAIRS],
        rates: Option<&SuitedDiscardRates>,
    ) -> Vec<(i32, f64)> {
        debug_assert_eq!(discard.len(), 2);
        let own = pair_index(discard[0].rank, discard[1].rank);
        let scores = &self.scores[(own * 13 + cut.rank as usize) * PAIRS..][..PAIRS];
        let mut suits = [15u8; 13];
        for card in known.iter().chain(discard).chain(std::iter::once(&cut)) {
            suits[card.rank as usize] &= !(1 << card.suit);
        }
        let own_jack = discard
            .iter()
            .filter(|c| c.rank == 10 && c.suit == cut.suit)
            .count();
        let can_flush = discard.iter().all(|c| c.suit == cut.suit);
        let mut outcomes = [0.0; 30];
        for (index, [a, b]) in self.pairs.iter().copied().enumerate() {
            let score = scores[index];
            if score == 255 {
                continue;
            }
            let (sa, sb) = (suits[a as usize], suits[b as usize]);
            let (na, nb) = (sa.count_ones() as usize, sb.count_ones() as usize);
            let total = if a == b {
                na * na.saturating_sub(1) / 2
            } else {
                na * nb
            };
            if total == 0 {
                continue;
            }
            let suited = if a == b {
                0
            } else {
                (sa & sb).count_ones() as usize
            };
            let unsuited = total - suited;
            // Preserve the existing rank/suit conditioning semantics. A separate
            // versioned change can adjust rank mass for partial card depletion.
            let (per_suited, per_unsuited) = if let Some(rates) = rates {
                if suited == 0 {
                    (0.0, weights[index] / unsuited as f64)
                } else if unsuited == 0 {
                    (weights[index] / suited as f64, 0.0)
                } else {
                    let p = rates.rate_at(index);
                    (
                        weights[index] * p / suited as f64,
                        weights[index] * (1.0 - p) / unsuited as f64,
                    )
                }
            } else {
                (weights[index] / total as f64, weights[index] / total as f64)
            };
            for s in 0..4u8 {
                if sa & (1 << s) == 0 {
                    continue;
                }
                for t in 0..4u8 {
                    if sb & (1 << t) == 0 || (a == b && t <= s) {
                        continue;
                    }
                    let weight = if s == t { per_suited } else { per_unsuited };
                    let jack = usize::from(a == 10 && s == cut.suit)
                        + usize::from(b == 10 && t == cut.suit);
                    let flush = if can_flush && s == cut.suit && t == cut.suit {
                        5
                    } else {
                        0
                    };
                    outcomes[score as usize + own_jack + jack + flush] += weight;
                }
            }
        }
        let total = outcomes.iter().sum::<f64>();
        debug_assert!(total > 0.0, "no physically possible crib pair");
        outcomes
            .iter()
            .enumerate()
            .filter_map(|(score, w)| (*w > 0.0).then_some((score as i32, w / total)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cards::{score_hand_rank_only, Card};

    #[test]
    fn model284_depleted_crib_matches_full_deck_conditioning() {
        use crate::cards::{cards_from_ids, full_deck, score_hand};
        use crate::model20_discards::SuitEvidence;

        let table = Model203CribTable::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("assets").join(ASSET_NAME)).unwrap();
        let rates = SuitedDiscardRates {
            overall_rate: 0.4, distinct_rate: 0.4,
            pairs: std::array::from_fn(|i| SuitEvidence {
                observations: 100, same_suit: i as u64, rate: i as f64 / 100.0,
            }),
        };
        let deck = full_deck();
        let mut classes = vec![Vec::new(); 2 * PAIRS];
        for (i, a) in deck.iter().enumerate() {
            for b in &deck[i + 1..] {
                classes[2 * pair_index(a.rank, b.rank) + usize::from(a.suit == b.suit)].push([*a, *b]);
            }
        }
        // A pair of fives, three queens, and a jack. Changing the cut can
        // eliminate a rank, remove the last suited realization, or allow nobs.
        let hand = cards_from_ids(&[4, 17, 11, 24, 37, 10]).unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets").join(crate::model284_crib_ranks::NAME);
        let lookup = crate::model284_crib_ranks::RankTable::load(&path).unwrap();
        for cut in cards_from_ids(&[50, 5, 31]).unwrap() {
            let available: Vec<_> = deck.iter().copied().filter(|c| *c != cut && !hand.contains(c)).collect();
            for opponent in [Role::Dealer, Role::Pone] {
                let prior = lookup.row(opponent, &crate::cards::rank_counts(&available)).unwrap();
                let forecast = table.discard_crib_cut(&prior, cut, &available, &rates).unwrap();
                assert!(table.discard_crib_cut(&prior, cut, &[], &rates).is_err());
                for (i, a) in hand.iter().enumerate() {
                    for b in &hand[i + 1..] {
                        let mut expected = [0.0; 30];
                        for pairs in classes.iter().filter(|group| !group.is_empty()) {
                            let [x, y] = pairs[0];
                            let index = pair_index(x.rank, y.rank);
                            let class_share = if x.rank == y.rank { 1.0 }
                                else if x.suit == y.suit { rates.rate_at(index) }
                                else { 1.0 - rates.rate_at(index) };
                            let legal = classes[2*index..2*index+2].iter().flatten()
                                .filter(|[c,d]| available.contains(c) && available.contains(d)).count();
                            if legal == 0 { continue; }
                            let all = classes[2*index].len() + classes[2*index+1].len();
                            let weight = prior[index] * all as f64 / legal as f64 * class_share / pairs.len() as f64;
                            for [x, y] in pairs {
                                if !available.contains(x) || !available.contains(y) { continue; }
                                let points = score_hand(&[*a, *b, *x, *y], cut, true);
                                expected[points as usize] += weight;
                            }
                        }
                        let total: f64 = expected.iter().sum();
                        let mut actual = [0.0; 30];
                        for (score, p) in forecast.outcomes(&[*a, *b]) { actual[score as usize] = p; }
                        assert!((actual.iter().sum::<f64>() - 1.0).abs() < 1e-12);
                        for (p, mass) in actual.iter().zip(expected) {
                            assert!((p - mass / total).abs() < 1e-12);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn model207_weighted_crib_matches_independent_physical_scoring() {
        use crate::cards::{full_deck, rank_count_key, rank_counts, score_hand, enumerate_rank_count_keys};
        use crate::model20_discards::SuitEvidence;
        use std::collections::BTreeMap;
        let table = Model203CribTable::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("assets").join(ASSET_NAME)).unwrap();
        let keys = enumerate_rank_count_keys(2);
        let rates = SuitedDiscardRates { overall_rate: 0.4, distinct_rate: 0.4,
            pairs: std::array::from_fn(|i| SuitEvidence { observations: 100,
                same_suit: (i % 90) as u64, rate: (i % 90) as f64 / 100.0 }) };
        let mut seed = 2095847661u64;
        for case in 0..24 {
            let mut deck = full_deck();
            for i in (1..52).rev() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                deck.swap(i, (seed >> 32) as usize % (i+1));
            }
            // Explicit same-suit J/Q + K cut also exercises nobs and crib flush.
            if case == 0 {
                deck = [10, 11, 0, 1, 24, 37, 12].into_iter().map(|id| Card::new(id).unwrap())
                    .chain(full_deck().into_iter().filter(|c| ![10,11,0,1,24,37,12].contains(&c.id))).collect();
            }
            let discard = &deck[..2]; let cut = deck[6];
            let known: Vec<_> = deck[..7 + case % 5].to_vec();
            let available: Vec<_> = full_deck().into_iter().filter(|c| !known.contains(c)).collect();
            let mut groups: BTreeMap<String, Vec<[Card; 2]>> = BTreeMap::new();
            for i in 0..available.len() { for j in i+1..available.len() {
                let pair = [available[i], available[j]];
                groups.entry(rank_count_key(&rank_counts(&pair))).or_default().push(pair);
            }}
            let mut weights = [0.0; 91];
            for (i,key) in keys.iter().enumerate() {
                if groups.contains_key(key) && i % 3 != 0 { weights[i] = (i+1) as f64; }
            }
            for suited_rates in [None, Some(&rates)] {
                let mut expected = [0.0; 30];
                for (i,key) in keys.iter().enumerate() {
                    let Some(pairs) = groups.get(key) else { continue; };
                    let suited = pairs.iter().filter(|p| p[0].suit == p[1].suit).count();
                    let unsuited = pairs.len() - suited;
                    for pair in pairs {
                        let fraction = if let Some(rates) = suited_rates {
                            if suited == 0 || unsuited == 0 { 1.0 / pairs.len() as f64 }
                            else if pair[0].suit == pair[1].suit { rates.rate(&rank_counts(pair)) / suited as f64 }
                            else { (1.0 - rates.rate(&rank_counts(pair))) / unsuited as f64 }
                        } else { 1.0 / pairs.len() as f64 };
                        let crib = [discard[0], discard[1], pair[0], pair[1]];
                        expected[score_hand(&crib, cut, true) as usize] += weights[i] * fraction;
                    }
                }
                let total = expected.iter().sum::<f64>();
                let actual = table.outcomes_with_weights(discard, cut, &known, &weights, suited_rates);
                let mut bins = [0.0; 30];
                for (score,p) in actual { bins[score as usize] = p; }
                for i in 0..30 { assert!((bins[i] - expected[i]/total).abs() < 1e-12, "case {case}, bin {i}"); }
                assert!((bins.iter().sum::<f64>() - 1.0).abs() < 1e-12);
            }
            for role in [Role::Dealer, Role::Pone] {
                let old = table.outcomes(discard, cut, role, &known, Some(&rates));
                let same = table.outcomes_with_weights(discard, cut, &known,
                    &table.probabilities[if role == Role::Dealer {1} else {0}], Some(&rates));
                assert_eq!(old, same, "historical weights preserve exact accumulation");
            }
        }
    }

    #[test]
    fn model203_crib_binary_scores_every_legal_rank_combination_exactly() {
        let table = Model203CribTable::load(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets")
                .join(ASSET_NAME),
        )
        .unwrap();
        let mut legal = 0;
        for (own, [a, b]) in table.pairs.iter().copied().enumerate() {
            for cut in 0..13u8 {
                for (other, [c, d]) in table.pairs.iter().copied().enumerate() {
                    let score = table.scores[(own * 13 + cut as usize) * PAIRS + other];
                    if score == 255 {
                        continue;
                    }
                    let hand: Vec<_> = [a, b, c, d]
                        .iter()
                        .map(|r| Card::new(*r).unwrap())
                        .collect();
                    assert_eq!(score, score_hand_rank_only(&hand, Card::new(cut).unwrap()));
                    legal += 1;
                }
            }
        }
        assert_eq!(legal, 107640);
    }

    #[test]
    fn model203_crib_binary_rejects_corrupt_truncated_and_wrong_dimensions() {
        let bytes = fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets")
                .join(ASSET_NAME),
        )
        .unwrap();
        for length in [0, 63, bytes.len() - 1] {
            assert!(Model203CribTable::decode(&bytes[..length]).is_err());
        }
        let mut corrupt = bytes.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(Model203CribTable::decode(&corrupt).is_err());
        let mut wrong = bytes;
        wrong[16] = 90;
        assert!(Model203CribTable::decode(&wrong).is_err());
    }

    pub(crate) fn use_legacy_weights(
        table: &mut Model203CribTable,
        legacy: &crate::artifacts::CribRankDiscardTables,
    ) {
        for role in 0..2u8 {
            let mut counts = [0.0; PAIRS];
            for ((own_role, _, _), entry) in &legacy.histograms {
                if *own_role != role {
                    continue;
                }
                for d in &entry.opponent_discards {
                    let mut ranks = d
                        .ranks
                        .iter()
                        .enumerate()
                        .flat_map(|(r, n)| std::iter::repeat(r as u8).take(*n as usize));
                    counts[pair_index(ranks.next().unwrap(), ranks.next().unwrap())] = d.weight;
                }
            }
            // Keep raw weights in this parity fixture: production probabilities
            // are normalized, but common scaling cancels in the final histogram.
            table.probabilities[1 - role as usize] = counts;
        }
    }
}

#[cfg(test)]
pub(crate) use tests::use_legacy_weights;
