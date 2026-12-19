//! Determinant Mutual Information (DMI) peer prediction.
//!
//! Kong (STOC 2020 / JACM 2024, arXiv:1910.03779): ground-truth-free,
//! dominant-strategy truthful peer scoring over multi-item categorical ballots.
//!
//! For each pair of voters `(i, j)` who jointly answered at least `2 * C`
//! shared items (with `C >= 2` distinct choices observed), the shared items
//! are partitioned into two disjoint halves `T1` and `T2`. Forming the
//! empirical normalized joint contingency matrices `U1, U2 in R^{C x C}`:
//!
//! `DMI_split(i, j) = det(U1) * det(U2)`
//!
//! Taking the expectation over disjoint splits yields `det(J)^2 >= 0`, which
//! is strictly positive when the voters carry mutually informative signals and
//! identically zero under constant voting, blind guessing, or signal-free
//! coordination. Averaging across deterministic stratified splits reduces
//! finite-sample variance while remaining fully reproducible.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

/// Pairwise DMI reading between two voters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DmiPair {
    pub a: String,
    pub b: String,
    pub shared_items: usize,
    pub categories: usize,
    pub dmi: f64,
}

/// Output of [`dmi_peer_scores`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DmiReport {
    /// Total items supplied.
    pub items: usize,
    /// Number of disjoint splits averaged per pair.
    pub splits: usize,
    /// Mean pairwise DMI per voter across peers with sufficient overlap.
    pub scores: BTreeMap<String, f64>,
    /// Non-negative simplex weights derived from positive DMI scores.
    pub weights: BTreeMap<String, f64>,
    /// Voters whose mean DMI is at or below zero (uninformative / constant / random).
    pub uninformative: Vec<String>,
    /// Every evaluated voter pair with `shared_items >= 2 * categories`.
    pub pairs: Vec<DmiPair>,
}

/// Compute Determinant Mutual Information (DMI) peer scores over multi-item
/// categorical ballots.
///
/// `items` is a slice of tasks, each containing `(agent, choice)` ballots.
/// `num_splits` controls how many deterministic random disjoint half-splits
/// are averaged per pair (clamped to `>= 1`; recommended `32`).
#[must_use]
pub fn dmi_peer_scores(items: &[Vec<(String, String)>], num_splits: usize) -> DmiReport {
    let splits = num_splits.max(1);
    let mut voter_set: BTreeMap<String, BTreeMap<usize, String>> = BTreeMap::new();
    for (task_idx, ballots) in items.iter().enumerate() {
        for (agent, choice) in ballots {
            let a = agent.trim();
            let c = choice.trim();
            if !a.is_empty() && !c.is_empty() {
                // First ballot on a task wins. `insert` would let a replayed
                // row replace the vote the score was computed from.
                voter_set
                    .entry(a.to_string())
                    .or_default()
                    .entry(task_idx)
                    .or_insert(c.to_string());
            }
        }
    }

    let voters: Vec<String> = voter_set.keys().cloned().collect();
    let mut pair_list = Vec::new();
    let mut acc: BTreeMap<String, (f64, usize)> =
        voters.iter().map(|v| (v.clone(), (0.0, 0usize))).collect();

    for i in 0..voters.len() {
        for j in (i + 1)..voters.len() {
            let a = &voters[i];
            let b = &voters[j];
            let map_a = &voter_set[a];
            let map_b = &voter_set[b];
            let mut shared: Vec<(&str, &str)> = Vec::new();
            let mut alphabet: HashMap<&str, usize> = HashMap::new();
            for (task_idx, ca) in map_a {
                if let Some(cb) = map_b.get(task_idx) {
                    let next = alphabet.len();
                    alphabet.entry(ca.as_str()).or_insert(next);
                    let next = alphabet.len();
                    alphabet.entry(cb.as_str()).or_insert(next);
                    shared.push((ca.as_str(), cb.as_str()));
                }
            }
            let c = alphabet.len();
            if c < 2 || shared.len() < 2 * c {
                continue;
            }
            let encoded: Vec<(usize, usize)> = shared
                .iter()
                .map(|(ca, cb)| (alphabet[ca], alphabet[cb]))
                .collect();
            let seed = pair_seed(a, b);
            let dmi = estimate_pair_dmi(&encoded, c, splits, seed);
            pair_list.push(DmiPair {
                a: a.clone(),
                b: b.clone(),
                shared_items: encoded.len(),
                categories: c,
                dmi,
            });
            if let Some((sum, cnt)) = acc.get_mut(a) {
                *sum += dmi;
                *cnt += 1;
            }
            if let Some((sum, cnt)) = acc.get_mut(b) {
                *sum += dmi;
                *cnt += 1;
            }
        }
    }

    let mut scores = BTreeMap::new();
    let mut uninformative = Vec::new();
    let mut pos_sum = 0.0_f64;
    for (voter, (sum, cnt)) in &acc {
        let mean = if *cnt > 0 { *sum / *cnt as f64 } else { 0.0 };
        let mean = if mean.is_finite() { mean } else { 0.0 };
        scores.insert(voter.clone(), mean);
        if mean > 1e-12 {
            pos_sum += mean;
        } else {
            uninformative.push(voter.clone());
        }
    }

    let mut weights = BTreeMap::new();
    for (voter, &score) in &scores {
        let w = if pos_sum > 0.0 {
            let score = if score.is_finite() {
                score.max(0.0)
            } else {
                0.0
            };
            score / pos_sum
        } else if !scores.is_empty() {
            1.0 / scores.len() as f64
        } else {
            0.0
        };
        weights.insert(voter.clone(), w);
    }

    DmiReport {
        items: items.len(),
        splits,
        scores,
        weights,
        uninformative,
        pairs: pair_list,
    }
}

fn pair_seed(a: &str, b: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in a.bytes().chain(std::iter::once(0xff)).chain(b.bytes()) {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn estimate_pair_dmi(encoded: &[(usize, usize)], c: usize, splits: usize, seed: u64) -> f64 {
    let m = encoded.len();
    let half = m / 2;
    let rest = m - half;
    let mut order: Vec<usize> = (0..m).collect();
    let mut rng = seed;
    let mut u1 = vec![0.0_f64; c * c];
    let mut u2 = vec![0.0_f64; c * c];
    let mut total = 0.0_f64;

    for s in 0..splits {
        if s > 0 {
            for k in (1..m).rev() {
                let r = (splitmix64(&mut rng) as usize) % (k + 1);
                order.swap(k, r);
            }
        }
        u1.fill(0.0);
        u2.fill(0.0);
        let inv1 = 1.0 / half as f64;
        let inv2 = 1.0 / rest as f64;
        for &idx in &order[..half] {
            let (ra, rb) = encoded[idx];
            u1[ra * c + rb] += inv1;
        }
        for &idx in &order[half..] {
            let (ra, rb) = encoded[idx];
            u2[ra * c + rb] += inv2;
        }
        total += det_lu(&u1, c) * det_lu(&u2, c);
    }
    total / splits as f64
}

/// Exact matrix determinant via partial-pivoting Gaussian elimination.
fn det_lu(mat: &[f64], n: usize) -> f64 {
    if n == 0 {
        return 1.0;
    }
    if n == 1 {
        return if mat.first().copied().is_some_and(f64::is_finite) {
            mat[0]
        } else {
            0.0
        };
    }
    if n == 2 {
        let det = mat[0] * mat[3] - mat[1] * mat[2];
        return if det.is_finite() { det } else { 0.0 };
    }
    let mut a = mat.to_vec();
    let mut sign = 1.0_f64;
    for k in 0..n {
        let mut pivot_row = k;
        let mut pivot_val = a[k * n + k].abs();
        for r in (k + 1)..n {
            let v = a[r * n + k].abs();
            if v > pivot_val {
                pivot_val = v;
                pivot_row = r;
            }
        }
        if !pivot_val.is_finite() || pivot_val <= 1e-15 {
            return 0.0;
        }
        if pivot_row != k {
            for col in k..n {
                a.swap(k * n + col, pivot_row * n + col);
            }
            sign = -sign;
        }
        let diag = a[k * n + k];
        for r in (k + 1)..n {
            let factor = a[r * n + k] / diag;
            for col in (k + 1)..n {
                a[r * n + col] -= factor * a[k * n + col];
            }
        }
    }
    let mut det = sign;
    for k in 0..n {
        det *= a[k * n + k];
    }
    if det.is_finite() {
        det
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truthful_voters_get_positive_dmi_while_constant_and_random_collapse_to_zero() {
        // 40 binary tasks: alice and bob accurately track truth (with slight noise);
        // lazy always votes "yes"; flipper flips deterministically unrelated to truth.
        let mut items = Vec::new();
        for t in 0..40 {
            let truth = if t % 2 == 0 { "yes" } else { "no" };
            let alice = if t == 7 { "no" } else { truth };
            let bob = if t == 13 { "yes" } else { truth };
            let lazy = "yes";
            let noise = if (t / 2) % 2 == 0 { "yes" } else { "no" };
            items.push(vec![
                ("alice".into(), alice.into()),
                ("bob".into(), bob.into()),
                ("lazy".into(), lazy.into()),
                ("noise".into(), noise.into()),
            ]);
        }
        let report = dmi_peer_scores(&items, 64);
        let pair_ab = report
            .pairs
            .iter()
            .find(|p| p.a == "alice" && p.b == "bob")
            .expect("alice-bob pair");
        assert!(
            pair_ab.dmi > 0.04,
            "expected strong positive DMI, got {}",
            pair_ab.dmi
        );

        // Constant voter `lazy` yields exact 0 determinant against every peer.
        for p in report
            .pairs
            .iter()
            .filter(|p| p.a == "lazy" || p.b == "lazy")
        {
            assert!(p.dmi.abs() < 1e-12, "lazy pair must be 0: {p:?}");
        }
        assert!(report.uninformative.contains(&"lazy".to_string()));
        assert!(report.scores["alice"] > report.scores["noise"] + 0.01);
        assert!(report.scores["bob"] > report.scores["noise"] + 0.01);
        assert!(report.weights["alice"] > report.weights["lazy"]);
    }

    #[test]
    fn multiclass_det_lu_handles_three_by_three_and_singular() {
        let id3 = [
            1.0 / 3.0,
            0.0,
            0.0,
            0.0,
            1.0 / 3.0,
            0.0,
            0.0,
            0.0,
            1.0 / 3.0,
        ];
        assert!((det_lu(&id3, 3) - 1.0 / 27.0).abs() < 1e-12);
        let singular = [1.0, 2.0, 3.0, 2.0, 4.0, 6.0, 0.0, 1.0, 1.0];
        assert!(det_lu(&singular, 3).abs() < 1e-12);
        assert_eq!(det_lu(&[f64::NAN], 1), 0.0);
        assert_eq!(det_lu(&[f64::NAN, 0.0, 0.0, 1.0], 2), 0.0);
    }

    #[test]
    fn a_replayed_ballot_does_not_replace_the_first_vote() {
        let mut items = Vec::new();
        for t in 0..16 {
            let truth = if t % 2 == 0 { "yes" } else { "no" };
            items.push(vec![
                ("a".into(), truth.into()),
                ("a".into(), "yes".into()),
                ("b".into(), truth.into()),
            ]);
        }
        let report = dmi_peer_scores(&items, 8);
        let dmi = report
            .pairs
            .iter()
            .find(|p| p.a == "a" && p.b == "b")
            .map(|p| p.dmi)
            .unwrap_or(0.0);
        assert!(dmi > 0.01, "first vote should still track b, dmi={dmi}");
        assert!(report.scores.values().all(|s| s.is_finite()));
        assert!(report.weights.values().all(|w| w.is_finite()));
    }
}
