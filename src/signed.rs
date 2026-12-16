//! Altafini signed-graph opinion dynamics & Harary structural balance.
//!
//! Altafini (IEEE Trans. Automatic Control 2013,
//! doi:10.1109/TAC.2012.2224251): trust graphs with antagonistic (negative)
//! edges `w_{ij} in [-1, 1]` exhibit a sharp dichotomy governed by Harary
//! structural balance (Harary 1953):
//!
//! - On a **structurally balanced** connected graph (every cycle has an even
//!   number of negative edges, partitioning agents into two antagonistic camps
//!   where intra-camp edges are positive and inter-camp edges are negative),
//!   signed consensus converges to **bipartite consensus** (camps settle at
//!   equal magnitude and opposite sign).
//! - On a **structurally unbalanced** connected graph (frustrated signed
//!   cycles exist), signed consensus converges to **neutralization** (zero
//!   consensus across the component).

use std::collections::{BTreeMap, HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::{roster, Ballot};

/// Harary structural balance report over a signed trust graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructuralBalance {
    /// True iff no edge frustrates a 2-coloring of the signed graph.
    pub balanced: bool,
    /// Number of signed edges whose sign disagrees with the BFS 2-coloring.
    pub frustrated_edges: usize,
    /// Two camps per connected component (`+1` camp and `-1` camp when balanced).
    pub camps: Vec<Vec<String>>,
}

/// Outcome of Altafini signed-graph opinion dynamics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedOutcome {
    pub options: Vec<String>,
    pub agents: Vec<String>,
    /// Final signed opinion vector per agent over options (entries in `[-1, 1]`).
    pub opinions: BTreeMap<String, Vec<f64>>,
    /// Structural balance analysis of the underlying signed graph.
    pub balance: StructuralBalance,
    /// Qualitative regime: `"bipartite-consensus"`, `"neutralized"`, or `"unconverged"`.
    pub regime: String,
    pub rounds: usize,
    pub converged: bool,
    pub residual: f64,
}

/// Parse signed trust edges `[{from, to, weight}]` or `[[from, to, weight]]`
/// allowing negative weights in `[-1, 1]` (or any finite weight, normalized per row).
pub fn signed_trust_from_json(raw: &str) -> Result<Vec<(String, String, f64)>, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("signed trust json: {e}"))?;
    let arr = v.as_array().ok_or("signed trust json: expected an array")?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if let Some(row) = item.as_array() {
            if row.len() != 3 {
                return Err("signed trust json: tuple must be [from, to, weight]".into());
            }
            let from = row[0]
                .as_str()
                .ok_or("signed trust json: from must be a string")?
                .trim()
                .to_string();
            let to = row[1]
                .as_str()
                .ok_or("signed trust json: to must be a string")?
                .trim()
                .to_string();
            let w = row[2]
                .as_f64()
                .ok_or("signed trust json: weight must be a number")?;
            if !w.is_finite() {
                return Err(format!("signed trust json: weight must be finite, got {w}"));
            }
            out.push((from, to, w));
            continue;
        }
        let from = item
            .get("from")
            .and_then(|x| x.as_str())
            .ok_or("signed trust json: missing from")?
            .trim()
            .to_string();
        let to = item
            .get("to")
            .and_then(|x| x.as_str())
            .ok_or("signed trust json: missing to")?
            .trim()
            .to_string();
        let w = item
            .get("weight")
            .and_then(|x| x.as_f64())
            .ok_or("signed trust json: missing weight")?;
        if !w.is_finite() {
            return Err(format!("signed trust json: weight must be finite, got {w}"));
        }
        out.push((from, to, w));
    }
    Ok(out)
}

/// Evaluate Harary structural balance on the undirected sign projection of `trust`.
#[must_use]
pub fn structural_balance(agents: &[String], trust: &[(String, String, f64)]) -> StructuralBalance {
    let n = agents.len();
    let idx: BTreeMap<&str, usize> = agents
        .iter()
        .enumerate()
        .map(|(i, a)| (a.as_str(), i))
        .collect();
    let mut adj: Vec<Vec<(usize, i8)>> = vec![Vec::new(); n];
    let mut undirected_edges: Vec<(usize, usize, i8)> = Vec::new();
    for (from, to, w) in trust {
        if *w == 0.0 || !w.is_finite() {
            continue;
        }
        let (Some(&i), Some(&j)) = (idx.get(from.as_str()), idx.get(to.as_str())) else {
            continue;
        };
        let sign: i8 = if *w > 0.0 { 1 } else { -1 };
        undirected_edges.push((i, j, sign));
        if i != j {
            adj[i].push((j, sign));
            adj[j].push((i, sign));
        }
    }

    let mut color: Vec<i8> = vec![0; n];
    let mut camps: Vec<Vec<String>> = Vec::new();
    for start in 0..n {
        if color[start] != 0 {
            continue;
        }
        color[start] = 1;
        let mut q = VecDeque::new();
        q.push_back(start);
        let mut pos_camp = Vec::new();
        let mut neg_camp = Vec::new();
        while let Some(u) = q.pop_front() {
            if color[u] > 0 {
                pos_camp.push(agents[u].clone());
            } else {
                neg_camp.push(agents[u].clone());
            }
            for &(v, sign) in &adj[u] {
                let want = color[u] * sign;
                if color[v] == 0 {
                    color[v] = want;
                    q.push_back(v);
                }
            }
        }
        pos_camp.sort();
        neg_camp.sort();
        if !pos_camp.is_empty() {
            camps.push(pos_camp);
        }
        if !neg_camp.is_empty() {
            camps.push(neg_camp);
        }
    }

    let frustrated_edges = undirected_edges
        .iter()
        .filter(|&&(i, j, sign)| color[i] * color[j] != sign)
        .count();

    StructuralBalance {
        balanced: frustrated_edges == 0,
        frustrated_edges,
        camps,
    }
}

/// Run discrete-time Altafini signed opinion dynamics over `ballots` and signed `trust`.
///
/// Each voter starts with a centered one-hot opinion vector `x_0(i)` (or `+1`
/// on its chosen option and `0` on others; centered per option when two
/// choices exist so bipartite opposition has clear sign). Update step:
///
/// `x_i(t+1) = (1 - step) * x_i(t) + step * (sum_j w_{ij} * x_j(t)) / (sum_j |w_{ij}|)`
///
/// with `step in (0, 1)` (default `0.5`, guaranteeing aperiodicity).
#[must_use]
pub fn settle_signed(
    ballots: &[Ballot],
    trust: &[(String, String, f64)],
    step: f64,
    max_iter: usize,
    tol: f64,
) -> SignedOutcome {
    let (agents, options) = roster(ballots);
    let n = agents.len();
    let m = options.len();
    let balance = structural_balance(&agents, trust);
    if n == 0 || m == 0 {
        return SignedOutcome {
            options,
            agents,
            opinions: BTreeMap::new(),
            balance,
            regime: "empty".into(),
            rounds: 0,
            converged: true,
            residual: 0.0,
        };
    }

    let step = if step.is_finite() {
        step.clamp(0.05, 0.95)
    } else {
        0.5
    };
    let tol = if tol.is_finite() && tol > 0.0 {
        tol
    } else {
        1e-9
    };

    let idx: HashMap<&str, usize> = agents
        .iter()
        .enumerate()
        .map(|(i, a)| (a.as_str(), i))
        .collect();
    let mut rows: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
    for (from, to, weight) in trust {
        if !weight.is_finite() || *weight == 0.0 {
            continue;
        }
        if let (Some(&i), Some(&j)) = (idx.get(from.as_str()), idx.get(to.as_str())) {
            rows[i].push((j, *weight));
        }
    }
    // Compact CSR of nonzero coalesced entries in exact ascending neighbor order `0..n`.
    let edge_count: usize = rows.iter().map(Vec::len).sum();
    let mut row_ptr = Vec::with_capacity(n + 1);
    let mut col_idx = Vec::with_capacity(edge_count);
    let mut val = Vec::with_capacity(edge_count);
    let mut row_abs = Vec::with_capacity(n);
    row_ptr.push(0);
    for mut row in rows {
        row.sort_by_key(|&(j, _)| j);
        let row_start = col_idx.len();
        let mut abs_sum = 0.0_f64;
        let mut acc_entry: Option<(usize, f64)> = None;
        for (j, wt) in row {
            match acc_entry {
                Some((prev_j, acc)) if prev_j == j => {
                    acc_entry = Some((prev_j, acc + wt));
                }
                Some((prev_j, acc)) => {
                    if acc.is_finite() && acc != 0.0 {
                        abs_sum += acc.abs();
                        col_idx.push(prev_j);
                        val.push(acc);
                    }
                    acc_entry = Some((j, wt));
                }
                None => {
                    acc_entry = Some((j, wt));
                }
            }
        }
        if let Some((prev_j, acc)) = acc_entry {
            if acc.is_finite() && acc != 0.0 {
                abs_sum += acc.abs();
                col_idx.push(prev_j);
                val.push(acc);
            }
        }
        if !abs_sum.is_finite() {
            let max_w = val[row_start..]
                .iter()
                .map(|v| v.abs())
                .fold(0.0_f64, f64::max);
            if max_w.is_finite() && max_w > 0.0 {
                abs_sum = 0.0;
                for v in &mut val[row_start..] {
                    *v /= max_w;
                    abs_sum += v.abs();
                }
            }
        }
        row_abs.push(abs_sum);
        row_ptr.push(col_idx.len());
    }

    // Initial opinions: +1 on voted option, -1/(m-1) on others so zero is
    // genuine neutrality (for binary choices, +1 on chosen and -1 on other).
    let neg_init = if m > 1 { -1.0 / (m - 1) as f64 } else { 0.0 };
    let mut cur = vec![neg_init; n * m];
    for b in ballots {
        if let (Some(&i), Ok(k)) = (idx.get(b.agent.as_str()), options.binary_search(&b.choice)) {
            cur[i * m + k] = 1.0;
        }
    }

    let mut next = vec![0.0_f64; n * m];
    let one_minus_step = 1.0 - step;
    let mut rounds = 0usize;
    let mut converged = false;
    let mut residual = 0.0_f64;

    for r in 1..=max_iter.max(1) {
        let mut max_diff = 0.0_f64;
        for i in 0..n {
            let row_off = i * m;
            let prev = &cur[row_off..row_off + m];
            let dst_row = &mut next[row_off..row_off + m];
            let norm = row_abs[i];
            if !norm.is_finite() || norm <= 0.0 {
                dst_row.copy_from_slice(prev);
                continue;
            }
            dst_row.fill(0.0);
            let start = row_ptr[i];
            let end = row_ptr[i + 1];
            for (&j, &wij) in col_idx[start..end].iter().zip(&val[start..end]) {
                let x_j = &cur[j * m..(j + 1) * m];
                for (agg, &v) in dst_row.iter_mut().zip(x_j) {
                    *agg += wij * v;
                }
            }
            for (cell, &old) in dst_row.iter_mut().zip(prev) {
                let updated = one_minus_step * old + step * (*cell / norm);
                max_diff = max_diff.max((updated - old).abs());
                *cell = updated;
            }
        }
        std::mem::swap(&mut cur, &mut next);
        rounds = r;
        residual = max_diff;
        if max_diff < tol {
            converged = true;
            break;
        }
    }

    let max_abs = cur.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);

    let regime = if !converged {
        "unconverged"
    } else if max_abs < 1e-4 {
        "neutralized"
    } else if balance.balanced && balance.camps.len() > 1 {
        "bipartite-consensus"
    } else {
        "consensus"
    }
    .to_string();

    let opinions = agents
        .iter()
        .cloned()
        .zip(cur.chunks_exact(m).map(<[f64]>::to_vec))
        .collect();

    SignedOutcome {
        options,
        agents,
        opinions,
        balance,
        regime,
        rounds,
        converged,
        residual,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structurally_balanced_signed_graph_reaches_bipartite_consensus() {
        // Two camps: {a, b} positively trust each other; {c, d} positively trust
        // each other; cross-camp edges are negative (-1.0).
        let ballots = vec![
            Ballot {
                agent: "a".into(),
                choice: "x".into(),
            },
            Ballot {
                agent: "b".into(),
                choice: "x".into(),
            },
            Ballot {
                agent: "c".into(),
                choice: "y".into(),
            },
            Ballot {
                agent: "d".into(),
                choice: "y".into(),
            },
        ];
        let trust = vec![
            ("a".into(), "b".into(), 1.0),
            ("b".into(), "a".into(), 1.0),
            ("c".into(), "d".into(), 1.0),
            ("d".into(), "c".into(), 1.0),
            ("a".into(), "c".into(), -1.0),
            ("c".into(), "a".into(), -1.0),
            ("b".into(), "d".into(), -1.0),
            ("d".into(), "b".into(), -1.0),
        ];
        let out = settle_signed(&ballots, &trust, 0.5, 500, 1e-9);
        assert!(out.balance.balanced);
        assert_eq!(out.balance.frustrated_edges, 0);
        assert_eq!(out.balance.camps.len(), 2);
        assert!(out.converged);
        assert_eq!(out.regime, "bipartite-consensus");
        // Opposite camps settle at exact opposite signs with equal magnitude.
        assert!((out.opinions["a"][0] - out.opinions["b"][0]).abs() < 1e-6);
        assert!((out.opinions["a"][0] + out.opinions["c"][0]).abs() < 1e-6);
        assert!(out.opinions["a"][0].abs() > 0.5);
    }

    #[test]
    fn structurally_unbalanced_triangle_neutralizes_to_zero() {
        // Frustrated triangle: a->b (+1), b->c (+1), c->a (-1) (symmetric).
        let ballots = vec![
            Ballot {
                agent: "a".into(),
                choice: "x".into(),
            },
            Ballot {
                agent: "b".into(),
                choice: "x".into(),
            },
            Ballot {
                agent: "c".into(),
                choice: "y".into(),
            },
        ];
        let trust = vec![
            ("a".into(), "b".into(), 1.0),
            ("b".into(), "a".into(), 1.0),
            ("b".into(), "c".into(), 1.0),
            ("c".into(), "b".into(), 1.0),
            ("a".into(), "c".into(), -1.0),
            ("c".into(), "a".into(), -1.0),
        ];
        let out = settle_signed(&ballots, &trust, 0.5, 500, 1e-9);
        assert!(!out.balance.balanced);
        assert!(out.balance.frustrated_edges > 0);
        assert!(out.converged);
        assert_eq!(out.regime, "neutralized");
        for vec in out.opinions.values() {
            for &v in vec {
                assert!(v.abs() < 1e-5, "expected neutralization, got {v}");
            }
        }
    }

    #[test]
    fn signed_ignores_non_finite_and_coalesces_duplicate_edges() {
        let ballots = vec![
            Ballot {
                agent: "a".into(),
                choice: "x".into(),
            },
            Ballot {
                agent: "b".into(),
                choice: "y".into(),
            },
            Ballot {
                agent: "c".into(),
                choice: "y".into(),
            },
        ];
        let trust = vec![
            ("a".into(), "b".into(), f64::NAN),
            ("a".into(), "b".into(), f64::INFINITY),
            ("a".into(), "b".into(), 0.4),
            ("a".into(), "b".into(), 0.6),
            ("b".into(), "a".into(), 1.0),
            ("c".into(), "a".into(), 1.0),
            ("c".into(), "a".into(), -1.0),
        ];
        let out = settle_signed(&ballots, &trust, 0.5, 500, 1e-9);
        assert!(out.converged, "{out:?}");
        for vec in out.opinions.values() {
            assert!(vec.iter().all(|v| v.is_finite()), "{out:?}");
        }
        assert!((out.opinions["c"][0] + 1.0).abs() < 1e-12, "{out:?}");
        assert!((out.opinions["c"][1] - 1.0).abs() < 1e-12, "{out:?}");

        let huge_trust = vec![
            ("a".into(), "b".into(), 1e308),
            ("a".into(), "c".into(), 1e308),
            ("b".into(), "a".into(), 1.0),
            ("c".into(), "a".into(), 1.0),
        ];
        let huge = settle_signed(&ballots, &huge_trust, 0.5, 500, 1e-9);
        assert!(huge.converged, "{huge:?}");
        for vec in huge.opinions.values() {
            assert!(vec.iter().all(|v| v.is_finite()), "{huge:?}");
        }
    }
}
