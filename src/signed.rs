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

/// One directed row after parallel edges have been summed.
///
/// Duplicate `(from, to)` weights add in input order. A sum that overflows
/// stays at the top finite magnitude of that sign instead of being dropped,
/// and a sum that cancels is removed. The dynamics and Harary's projection
/// both read this list, so a replayed opposite edge cannot change one and
/// not the other.
fn directed_rows(agents: &[String], trust: &[(String, String, f64)]) -> Vec<Vec<(usize, f64)>> {
    let n = agents.len();
    let idx: HashMap<&str, usize> = agents
        .iter()
        .enumerate()
        .map(|(i, a)| (a.as_str(), i))
        .collect();
    let mut acc: Vec<BTreeMap<usize, f64>> = (0..n).map(|_| BTreeMap::new()).collect();
    for (from, to, weight) in trust {
        if !weight.is_finite() || *weight == 0.0 {
            continue;
        }
        let (Some(&i), Some(&j)) = (idx.get(from.as_str()), idx.get(to.as_str())) else {
            continue;
        };
        let row = &mut acc[i];
        let cur = row.get(&j).copied().unwrap_or(0.0);
        let sum = cur + *weight;
        if sum == 0.0 {
            row.remove(&j);
        } else if sum.is_finite() {
            row.insert(j, sum);
        } else {
            row.insert(j, f64::copysign(f64::MAX, sum));
        }
    }
    acc.into_iter()
        .map(|row| row.into_iter().collect())
        .collect()
}

struct UndirectedSign {
    sign: i8,
    /// The two directions disagree, so no 2-coloring can satisfy both.
    conflict: bool,
}

fn undirected_signs(
    rows: &[Vec<(usize, f64)>],
) -> (BTreeMap<(usize, usize), UndirectedSign>, usize) {
    let mut undirected: BTreeMap<(usize, usize), UndirectedSign> = BTreeMap::new();
    let mut self_frustrated = 0usize;
    for (i, row) in rows.iter().enumerate() {
        for &(j, w) in row {
            if !w.is_finite() || w == 0.0 {
                continue;
            }
            let sign: i8 = if w > 0.0 { 1 } else { -1 };
            if i == j {
                if sign < 0 {
                    self_frustrated += 1;
                }
                continue;
            }
            let key = (i.min(j), i.max(j));
            match undirected.get_mut(&key) {
                None => {
                    undirected.insert(
                        key,
                        UndirectedSign {
                            sign,
                            conflict: false,
                        },
                    );
                }
                Some(edge) => {
                    if edge.sign != sign {
                        edge.conflict = true;
                    }
                }
            }
        }
    }
    (undirected, self_frustrated)
}

fn structural_balance_from_rows(
    agents: &[String],
    rows: &[Vec<(usize, f64)>],
) -> StructuralBalance {
    let n = agents.len();
    let (undirected, self_frustrated) = undirected_signs(rows);
    let mut adj: Vec<Vec<(usize, i8)>> = vec![Vec::new(); n];
    for (&(i, j), edge) in &undirected {
        if edge.conflict {
            continue;
        }
        adj[i].push((j, edge.sign));
        adj[j].push((i, edge.sign));
    }
    for nbrs in &mut adj {
        nbrs.sort_by_key(|&(v, _)| v);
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

    let mut frustrated_edges = self_frustrated;
    for (&(i, j), edge) in &undirected {
        if edge.conflict || color[i] * color[j] != edge.sign {
            frustrated_edges += 1;
        }
    }

    StructuralBalance {
        balanced: frustrated_edges == 0,
        frustrated_edges,
        camps,
    }
}

/// Evaluate Harary structural balance on the undirected sign projection of `trust`.
///
/// Parallel edges are summed first, and the two directions of a pair must
/// agree. Input order does not change the camps or the frustrated count.
#[must_use]
pub fn structural_balance(agents: &[String], trust: &[(String, String, f64)]) -> StructuralBalance {
    structural_balance_from_rows(agents, &directed_rows(agents, trust))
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
    let rows = directed_rows(&agents, trust);
    let balance = structural_balance_from_rows(&agents, &rows);
    // Two positive components are not a bipartition. Bipartite consensus
    // needs an antagonistic edge that the coalesced rows still carry.
    let opposed = rows
        .iter()
        .enumerate()
        .any(|(i, row)| row.iter().any(|&(j, w)| j != i && w.is_finite() && w < 0.0));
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
    // Compact CSR of the coalesced rows, already in ascending neighbor order.
    let edge_count: usize = rows.iter().map(Vec::len).sum();
    let mut row_ptr = Vec::with_capacity(n + 1);
    let mut col_idx = Vec::with_capacity(edge_count);
    let mut val = Vec::with_capacity(edge_count);
    let mut row_abs = Vec::with_capacity(n);
    row_ptr.push(0);
    for row in &rows {
        let row_start = col_idx.len();
        let mut abs_sum = 0.0_f64;
        for &(j, wt) in row {
            if wt.is_finite() && wt != 0.0 {
                abs_sum += wt.abs();
                col_idx.push(j);
                val.push(wt);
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
                let mixed = *cell / norm;
                let updated = if mixed.is_finite() {
                    one_minus_step * old + step * mixed
                } else {
                    old
                };
                let updated = if updated.is_finite() { updated } else { old };
                let diff = (updated - old).abs();
                if diff.is_finite() {
                    max_diff = max_diff.max(diff);
                }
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
    } else if balance.balanced && opposed && balance.camps.len() > 1 {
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

    #[test]
    fn coalesced_signs_are_order_independent_and_isolated_voters_are_not_bipartite() {
        let agents = vec!["a".into(), "b".into(), "c".into()];
        let forward = vec![
            ("a".into(), "b".into(), 1.0),
            ("a".into(), "b".into(), -0.25),
            ("b".into(), "a".into(), 1.0),
        ];
        let reverse = vec![
            ("a".into(), "b".into(), -0.25),
            ("a".into(), "b".into(), 1.0),
            ("b".into(), "a".into(), 1.0),
        ];
        let left = structural_balance(&agents, &forward);
        let right = structural_balance(&agents, &reverse);
        assert!(left.balanced, "{left:?}");
        assert_eq!(left.frustrated_edges, right.frustrated_edges);
        assert_eq!(left.camps, right.camps);

        let clash_a = vec![
            ("a".into(), "b".into(), 1.0),
            ("b".into(), "a".into(), -1.0),
        ];
        let clash_b = vec![
            ("b".into(), "a".into(), -1.0),
            ("a".into(), "b".into(), 1.0),
        ];
        let a = structural_balance(&agents, &clash_a);
        let b = structural_balance(&agents, &clash_b);
        assert!(!a.balanced && a.frustrated_edges >= 1, "{a:?}");
        assert_eq!(a.frustrated_edges, b.frustrated_edges);
        assert_eq!(a.camps, b.camps);

        let cancel = vec![
            ("a".into(), "b".into(), 1.0),
            ("a".into(), "b".into(), -1.0),
            ("b".into(), "a".into(), 2.0),
            ("b".into(), "a".into(), -2.0),
        ];
        let gone = structural_balance(&agents, &cancel);
        assert!(gone.balanced && gone.frustrated_edges == 0, "{gone:?}");

        let ballots = vec![
            Ballot {
                agent: "a".into(),
                choice: "x".into(),
            },
            Ballot {
                agent: "b".into(),
                choice: "y".into(),
            },
        ];
        let apart = settle_signed(&ballots, &[], 0.5, 20, 1e-9);
        assert_ne!(apart.regime, "bipartite-consensus", "{apart:?}");
        assert!(apart.balance.balanced);

        let dropped = settle_signed(&ballots, &[], 0.5, 30, 1e-9);
        let kept = settle_signed(
            &ballots,
            &[
                ("a".into(), "b".into(), 1e308),
                ("a".into(), "b".into(), 1e308),
            ],
            0.5,
            30,
            1e-9,
        );
        assert!(kept
            .opinions
            .values()
            .all(|v| v.iter().all(|x| x.is_finite())));
        assert!(
            (kept.opinions["a"][0] - dropped.opinions["a"][0]).abs() > 1e-3,
            "overflowed duplicate edge was dropped: {kept:?}"
        );
    }
}
