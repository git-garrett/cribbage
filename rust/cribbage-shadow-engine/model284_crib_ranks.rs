//! Discard-time opponent rank-pair probabilities indexed by the seven unavailable ranks.
use crate::board::Role;
use crate::cards::{enumerate_rank_count_keys, rank_counts_from_key};
use crate::model203_discards::Model203DiscardAsset;
use crate::model91::Model91EmpiricalBeliefs;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

pub(crate) const NAME: &str = "model284-crib-ranks.bin";
const SHA: &str = "abb9f3d08c546e3ed3fc47d0d9dcada917109bb1ba3777f3d705d45a73ff9c6d";
const MAGIC: &[u8; 8] = b"M284CR01";
const STATES: usize = 49_205;
const PAIRS: usize = 91;
const ROW_BYTES: usize = 2 * PAIRS * 4;

fn key(ranks: &[u8; 13]) -> u32 {
    ranks
        .iter()
        .fold(0, |value, &rank| value * 5 + u32::from(rank))
}

pub(crate) struct RankTable {
    keys: Vec<u32>,
    bytes: Vec<u8>,
}

impl RankTable {
    pub(crate) fn load(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        if bytes.len() != MAGIC.len() + STATES * ROW_BYTES
            || !bytes.starts_with(MAGIC)
            || format!("{:x}", Sha256::digest(&bytes)) != SHA
        {
            return Err("28.4 crib rank asset dimensions, version or checksum mismatch".into());
        }
        let keys = enumerate_rank_count_keys(7)
            .iter()
            .map(|s| rank_counts_from_key(s).map(|r| key(&r)))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { keys, bytes })
    }

    pub(crate) fn row(&self, role: Role, available: &[u8; 13]) -> Result<[f64; PAIRS], String> {
        if available.iter().any(|&n| n > 4) {
            return Err("invalid 28.4 crib availability".into());
        }
        let blocked = available.map(|n| 4 - n);
        let index = self
            .keys
            .binary_search(&key(&blocked))
            .map_err(|_| "28.4 crib requires seven known cards")?;
        let role_offset = if role == Role::Dealer { 0 } else { PAIRS * 4 };
        let offset = MAGIC.len() + index * ROW_BYTES + role_offset;
        Ok(std::array::from_fn(|i| {
            let p = offset + 4 * i;
            f64::from(f32::from_le_bytes(self.bytes[p..p + 4].try_into().unwrap()))
        }))
    }
}

fn write_role_row(
    beliefs: &Model91EmpiricalBeliefs,
    discards: &Model203DiscardAsset,
    pairs: &[(usize, usize)],
    role: Role,
    available: &[u8; 13],
    output: &mut [u8],
) -> Result<(), String> {
    let mut mixture = [0.0; PAIRS];
    let mut keep_total = 0.0;
    for (keep, keep_weight) in beliefs.opening_hands(role, available)? {
        let remaining: [u8; 13] = std::array::from_fn(|i| available[i] - keep[i]);
        let prior = discards.per_physical_pair(role, &keep)?;
        let mut conditional = [0.0; PAIRS];
        for (i, &(a, b)) in pairs.iter().enumerate() {
            let n = remaining[a];
            let count = if a == b {
                n * n.saturating_sub(1) / 2
            } else {
                n * remaining[b]
            };
            conditional[i] = f64::from(count) * prior[i];
        }
        let total: f64 = conditional.iter().sum();
        if total <= 0.0 || !total.is_finite() {
            return Err("invalid conditional discard support".into());
        }
        let scale = keep_weight / total;
        for (p, c) in mixture.iter_mut().zip(conditional) {
            *p += c * scale;
        }
        keep_total += keep_weight;
    }
    let mut sum = 0.0;
    for (i, dest) in output.chunks_exact_mut(4).enumerate() {
        let (a, b) = pairs[i];
        let legal = available[a] > 0 && available[b] > u8::from(a == b);
        let p = (mixture[i] / keep_total) as f32;
        if !p.is_finite() || p < 0.0 || (p > 0.0) != legal {
            return Err("invalid rank-pair mass/support".into());
        }
        dest.copy_from_slice(&p.to_le_bytes());
        sum += f64::from(p);
    }
    if (sum - 1.0).abs() > 1e-7 {
        return Err("unnormalized rank-pair row".into());
    }
    Ok(())
}

/// Rebuild the immutable lookup from the exact opening keep and conditional
/// discard assets used by the discard evaluator. Output is published atomically.
pub fn build(directory: &Path, output: &Path) -> Result<(), String> {
    let hold = directory.join("model203-hold.bin");
    let bytes = fs::read(&hold).map_err(|e| e.to_string())?;
    if format!("{:x}", Sha256::digest(&bytes)) != crate::model1323::MODEL203_HOLD_SHA256 {
        return Err("unexpected 28.4 discard-time keep prior".into());
    }
    let beliefs = Model91EmpiricalBeliefs::load_model203(&hold)?;
    let discards =
        Model203DiscardAsset::load(&directory.join(crate::model203_discards::ASSET_NAME))?;
    let keys = enumerate_rank_count_keys(7);
    assert_eq!(keys.len(), STATES);
    let mut payload = vec![0; MAGIC.len() + STATES * ROW_BYTES];
    payload[..MAGIC.len()].copy_from_slice(MAGIC);
    let pairs: Vec<_> = (0..13)
        .rev()
        .flat_map(|a| (a..13).rev().map(move |b| (a, b)))
        .collect();
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        let chunk_size = STATES.div_ceil(4);
        for (chunk, rows) in keys
            .chunks(chunk_size)
            .zip(payload[MAGIC.len()..].chunks_mut(chunk_size * ROW_BYTES))
        {
            let (beliefs, discards, pairs) = (&beliefs, &discards, &pairs);
            workers.push(scope.spawn(move || -> Result<(), String> {
                for (key, row) in chunk.iter().zip(rows.chunks_exact_mut(ROW_BYTES)) {
                    let available = rank_counts_from_key(key)?.map(|n| 4 - n);
                    for (role, output) in [Role::Dealer, Role::Pone]
                        .into_iter()
                        .zip(row.chunks_exact_mut(4 * PAIRS))
                    {
                        write_role_row(beliefs, discards, pairs, role, &available, output)?;
                    }
                }
                Ok(())
            }));
        }
        for worker in workers {
            worker.join().map_err(|_| "rank builder worker failed")??;
        }
        Ok::<(), String>(())
    })?;
    let tmp = output.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, &payload)
        .and_then(|_| fs::rename(&tmp, output))
        .map_err(|e| e.to_string())?;
    println!("{} rows, SHA-256 {:x}", STATES * 2, Sha256::digest(payload));
    Ok(())
}
