//! Discrete DeGroot / Friedkin–Johnsen. Seldon is the ODE engine
//! (`seldon` on PATH). This crate does not link GPL Seldon.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

pub mod calibration;
pub mod correlation;
pub mod dmi;
pub mod exact;
pub mod median;
pub mod pool;
pub mod record;
pub mod seldon;
pub mod signed;
pub mod wire;

#[rustfmt::skip]
#[allow(dead_code, clippy::all, clippy::pedantic)]
pub mod consensus_capnp;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ballot {
    pub agent: String,
    pub choice: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Outcome {
    pub options: Vec<String>,
    pub shares: Vec<f64>,
    pub rounds: usize,
    /// The settle names one option: the engine converged and the leading
    /// two shares are not a tie. A tie converges and decides nothing, so it
    /// is never settled. `converged` keeps the engine's own state.
    pub settled: bool,
    /// The engine stopped on its bound rather than its round cap, whether or
    /// not one option leads.
    #[serde(default)]
    pub converged: bool,
    /// How far from settled the engine stopped: for the energy engine the
    /// largest component of the energy's gradient at the point returned.
    /// Zero when an engine does not measure it.
    #[serde(default)]
    pub residual: f64,
    pub engine: String,
    /// Sum over agents of the squared distance from the mean final opinion
    /// (Musco, Musco and Tsourakakis, doi:10.1145/3178876.3186103).
    #[serde(default)]
    pub polarization: f64,
    /// Sum over trust edges of weight times the squared distance between the
    /// two ends' final opinions, the same source's disagreement.
    #[serde(default)]
    pub disagreement: f64,
    /// The voters, in the order `influence` reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// Each voter's social power: the weight its ballot carries in the
    /// shares, `c = (1/n) P^T 1` for the fixed point `x* = P x0` (Friedkin,
    /// doi:10.1086/229694). They sum to one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub influence: Vec<f64>,
    /// `1 / sum c_i^2`: how many equal voices the settle is worth. One when
    /// one voter carries it (Golub and Jackson, doi:10.1257/mic.2.1.112).
    #[serde(default)]
    pub effective_voters: f64,
    /// The leading share less the next.
    #[serde(default)]
    pub margin: f64,
    /// The margin is inside what the residual and rounding leave open: two
    /// options the settle cannot order.
    #[serde(default)]
    pub tie: bool,
    /// Where bounded confidence left the voters, in the order of each
    /// cluster's first voter. Only that engine fills it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clusters: Vec<Cluster>,
    /// Set when the iteration ran out of rounds with its contraction
    /// `q = max s_i` above [`CONTRACTION_BOUND`], past which the default
    /// round cap guarantees nothing. It says how many rounds `q` needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Outcome {
    /// Read the decision off the shares: `converged` keeps what the engine
    /// reported in `settled`, `margin` and `tie` come from the leading two
    /// shares (a tie when they are no farther apart than twice `residual`
    /// plus a rounding allowance), and `settled` holds only when the engine
    /// converged on an option that leads.
    #[must_use]
    pub fn sealed(mut self) -> Self {
        self.converged = self.settled;
        // A non-finite share is not an ordering. `total_cmp` sorts NaN above
        // every finite value, and `NaN <= open` is false, so a NaN leader
        // used to come back settled.
        if self.shares.iter().any(|s| !s.is_finite()) {
            self.margin = 0.0;
            self.tie = true;
            self.settled = false;
            self.converged = false;
            return self;
        }
        let mut ranked = self.shares.clone();
        ranked.sort_by(|a, b| b.total_cmp(a));
        if ranked.len() >= 2 {
            let n = self.agents.len().max(self.shares.len()).max(1);
            // A non-finite residual is not a distance. Using it raw makes
            // `margin <= NaN` false, so an exact tie is reported as a win.
            let residual = if self.residual.is_finite() {
                self.residual
            } else {
                0.0
            };
            let open = 2.0 * residual + 4.0 * n as f64 * f64::EPSILON;
            self.margin = ranked[0] - ranked[1];
            if !self.margin.is_finite() {
                self.margin = 0.0;
                self.tie = true;
            } else {
                self.tie = self.tie || self.margin <= open;
            }
        } else {
            self.margin = ranked.first().copied().unwrap_or(0.0);
        }
        self.settled = self.converged && !self.tie && !self.shares.is_empty();
        self
    }
}

/// Distinct agents and choices, each sorted.
pub fn roster(ballots: &[Ballot]) -> (Vec<String>, Vec<String>) {
    let mut agents: Vec<String> = ballots.iter().map(|b| b.agent.clone()).collect();
    agents.sort();
    agents.dedup();
    let mut options: Vec<String> = ballots.iter().map(|b| b.choice.clone()).collect();
    options.sort();
    options.dedup();
    (agents, options)
}

/// Each voter's seat in `agents` by name, so a trust row is looked up rather
/// than scanned for. A name listed twice keeps its first seat.
fn seats(agents: &[String]) -> std::collections::HashMap<&str, usize> {
    let mut seat = std::collections::HashMap::with_capacity(agents.len());
    for (i, a) in agents.iter().enumerate() {
        seat.entry(a.as_str()).or_insert(i);
    }
    seat
}

/// Row-stochastic trust. Missing self-weight is filled with `self_weight`.
pub fn influence_matrix(
    agents: &[String],
    trust: &[(String, String, f64)],
    self_weight: f64,
) -> Vec<Vec<f64>> {
    influence_matrix_with(
        agents,
        trust,
        SelfTrust::Constant(self_weight),
        &std::collections::BTreeMap::new(),
    )
}

/// Parse a vote dump: an array of `{agent, choice}`, or an object with
/// `ballots` / `votes`, or a vissue consensus row with `agents[].voted`.
pub fn ballots_from_json(raw: &str) -> Result<Vec<Ballot>, String> {
    let v: serde_json::Value = serde_json::from_str(raw).map_err(|e| format!("vote json: {e}"))?;
    let arr = if let Some(a) = v.as_array() {
        a.clone()
    } else if let Some(a) = v.get("ballots").and_then(|x| x.as_array()) {
        a.clone()
    } else if let Some(a) = v.get("votes").and_then(|x| x.as_array()) {
        a.clone()
    } else if let Some(a) = v.get("agents").and_then(|x| x.as_array()) {
        a.clone()
    } else if v.get("agent").is_some() {
        vec![v]
    } else {
        return Err("vote json: expected an array of {agent, choice}".into());
    };
    let mut out = Vec::new();
    for item in arr {
        let agent = item
            .get("agent")
            .and_then(|x| x.as_str())
            .ok_or("vote json: missing agent")?
            .to_string();
        let choice = item
            .get("choice")
            .or_else(|| item.get("voted"))
            .and_then(|x| x.as_str())
            .ok_or("vote json: missing choice")?
            .to_string();
        out.push(Ballot { agent, choice });
    }
    one_ballot_each(out)
}

/// The ballots with names trimmed, one per voter. A voter named twice with
/// the same choice counts once; a voter named with two choices, or a blank
/// name or choice, is an error. vissue keeps one ballot per identity and a
/// recast replaces it, so a dump that breaks this was edited by hand.
pub fn one_ballot_each(ballots: Vec<Ballot>) -> Result<Vec<Ballot>, String> {
    let mut seen: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    let mut out = Vec::new();
    for b in ballots {
        let agent = b.agent.trim().to_string();
        let choice = b.choice.trim().to_string();
        if agent.is_empty() {
            return Err("vote json: a ballot has a blank agent".into());
        }
        if choice.is_empty() {
            return Err(format!("vote json: {agent} has a blank choice"));
        }
        match seen.get(&agent) {
            Some(prior) if *prior == choice => continue,
            Some(prior) => {
                return Err(format!(
                    "vote json: {agent} voted twice, for {prior:?} and {choice:?}; one ballot per voter"
                ));
            }
            None => {}
        }
        seen.insert(agent.clone(), choice.clone());
        out.push(Ballot { agent, choice });
    }
    Ok(out)
}

/// Each voter's opening opinion: its ballot as one unit of mass. A voter
/// with several ballots splits that unit across them rather than casting
/// one unit per ballot, so naming a voter twice adds no weight.
fn opening(agents: &[String], options: &[String], ballots: &[Ballot]) -> Vec<Vec<f64>> {
    let mut x0 = vec![vec![0.0; options.len()]; agents.len()];
    for b in ballots {
        let i = match agents.binary_search(&b.agent) {
            Ok(i) => i,
            Err(_) => match agents.iter().position(|a| *a == b.agent) {
                Some(i) => i,
                None => continue,
            },
        };
        let k = match options.binary_search(&b.choice) {
            Ok(k) => k,
            Err(_) => match options.iter().position(|o| *o == b.choice) {
                Some(k) => k,
                None => continue,
            },
        };
        x0[i][k] = 1.0;
    }
    for row in &mut x0 {
        let s: f64 = row.iter().sum();
        if s > 1.0 {
            for x in row.iter_mut() {
                *x /= s;
            }
        }
    }
    x0
}

/// The leading share less the next, and whether that gap is within `open`.
fn margin_of(shares: &[f64], open: f64) -> (f64, bool) {
    let mut ranked = shares.to_vec();
    ranked.sort_by(|a, b| b.total_cmp(a));
    let margin = if ranked.len() >= 2 {
        ranked[0] - ranked[1]
    } else {
        ranked.first().copied().unwrap_or(0.0)
    };
    (margin, ranked.len() >= 2 && margin <= open)
}

/// Polarization and disagreement of a final opinion profile over the trust
/// matrix (Musco, Musco and Tsourakakis, doi:10.1145/3178876.3186103).
fn spread(x: &[Vec<f64>], w: &[Vec<f64>]) -> (f64, f64) {
    let n = x.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    let m = x[0].len();
    let inv_n = n as f64;
    let mean: Vec<f64> = (0..m)
        .map(|k| {
            let mut acc = rgsafemath_core::ReproAcc::new();
            for r in x {
                acc.add(r[k]);
            }
            acc.finalize() / inv_n
        })
        .collect();
    let mut pol_acc = rgsafemath_core::ReproAcc::new();
    for r in x {
        for (&a, &b) in r.iter().zip(&mean) {
            let d = a - b;
            pol_acc.add(d * d);
        }
    }
    let polarization = pol_acc.finalize();
    let mut dis_acc = rgsafemath_core::ReproAcc::new();
    for (i, row) in w.iter().enumerate() {
        let xi = &x[i];
        for (j, &wij) in row.iter().enumerate() {
            if i != j && wij > 0.0 {
                let mut d_acc = rgsafemath_core::ReproAcc::new();
                for (&a, &b) in xi.iter().zip(&x[j]) {
                    let diff = a - b;
                    d_acc.add(diff * diff);
                }
                dis_acc.add(wij * d_acc.finalize());
            }
        }
    }
    (polarization, dis_acc.finalize())
}

/// Voters bounded confidence leaves together: joined by a chain of pairs
/// each within the other's bound on the last step.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Cluster {
    /// The members, sorted.
    pub agents: Vec<String>,
    /// The members' mean final opinion, one entry per option. Under one
    /// bound for every voter a fixed point puts each member on it.
    pub position: Vec<f64>,
}

/// Bounded confidence, Hegselmann and Krause's step (BC)
/// (https://www.jasss.org/5/3/2.html): each round every voter moves to the
/// plain mean of the voters whose opinion lies within its bound of its own,
/// in L1 over the options, itself included. The bound includes its edge, as
/// their confidence set (2.3) does. Clusters form where the trust graph
/// alone would converge; a persona with a narrow bound listens only to those
/// near it. Returns the outcome with `engine` set to `bounded-confidence`
/// and `clusters` filled.
#[must_use]
pub fn settle_bounded(
    ballots: &[Ballot],
    epsilon: f64,
    epsilons: &std::collections::BTreeMap<String, f64>,
    max_iter: usize,
    tol: f64,
) -> Outcome {
    let (agents, options) = roster(ballots);
    let (n, m) = (agents.len(), options.len());
    if n == 0 || m == 0 {
        return Outcome {
            options,
            shares: vec![],
            rounds: 0,
            settled: false,
            residual: 0.0,
            engine: "empty".into(),
            polarization: 0.0,
            disagreement: 0.0,
            ..Outcome::default()
        };
    }
    let bound: Vec<f64> = agents
        .iter()
        .map(|a| epsilons.get(a).copied().unwrap_or(epsilon).max(0.0))
        .collect();
    let mut x = opening(&agents, &options, ballots);
    let mut nxt = vec![vec![0.0; m]; n];
    let mut rounds = 0;
    let mut settled = false;
    let mut last_w = vec![vec![0.0; n]; n];
    let mut w = vec![vec![0.0; n]; n];
    let mut near: Vec<usize> = Vec::with_capacity(n);
    let mut last_step = f64::INFINITY;
    for r in 1..=max_iter {
        let mut err = 0.0_f64;
        for i in 0..n {
            near.clear();
            let xi = &x[i];
            let bi = bound[i];
            for (j, xj) in x.iter().enumerate() {
                if j == i || rgsafemath_core::l1_distance_certified(xi, xj) <= bi {
                    near.push(j);
                }
            }
            let w_row = &mut w[i];
            w_row.fill(0.0);
            let nxt_row = &mut nxt[i];
            nxt_row.fill(0.0);
            let share = 1.0 / near.len() as f64;
            for &j in &near {
                w_row[j] = share;
                for (dst, &src) in nxt_row.iter_mut().zip(&x[j]) {
                    *dst += share * src;
                }
            }
            for (&a, &b) in nxt_row.iter().zip(xi) {
                err = err.max((a - b).abs());
            }
        }
        std::mem::swap(&mut x, &mut nxt);
        std::mem::swap(&mut last_w, &mut w);
        last_step = err;
        rounds = r;
        if err < tol {
            settled = true;
            break;
        }
    }
    let mut shares: Vec<f64> = (0..m)
        .map(|k| {
            let mut acc = rgsafemath_core::ReproAcc::new();
            for row in &x {
                acc.add(row[k]);
            }
            acc.finalize()
        })
        .collect();
    let total = rgsafemath_core::repro_sum(&shares);
    if total > 0.0 {
        for share in &mut shares {
            *share /= total;
        }
    }
    let (polarization, disagreement) = spread(&x, &last_w);
    // The last step moved each opinion by at most `last_step`, which is what
    // the shares are known to; no step at all orders nothing.
    let (margin, tie) = margin_of(&shares, 2.0 * last_step + 4.0 * n as f64 * f64::EPSILON);
    Outcome {
        options,
        shares,
        rounds,
        settled,
        residual: 0.0,
        engine: "bounded-confidence".into(),
        polarization,
        disagreement,
        margin,
        tie,
        clusters: clusters_of(&agents, &x, &last_w),
        ..Outcome::default()
    }
    .sealed()
}

/// The components of the graph joining two voters when each heard the
/// other under `w`, each with its members' mean opinion in `x`.
fn clusters_of(agents: &[String], x: &[Vec<f64>], w: &[Vec<f64>]) -> Vec<Cluster> {
    let n = agents.len();
    let mut placed = vec![false; n];
    let mut out = Vec::new();
    for first in 0..n {
        if placed[first] {
            continue;
        }
        placed[first] = true;
        let mut members = vec![first];
        let mut next = 0;
        while let Some(&i) = members.get(next) {
            for j in 0..n {
                if !placed[j] && w[i][j] > 0.0 && w[j][i] > 0.0 {
                    placed[j] = true;
                    members.push(j);
                }
            }
            next += 1;
        }
        members.sort_unstable();
        let size = members.len() as f64;
        let position = (0..x[first].len())
            .map(|k| {
                let mut acc = rgsafemath_core::ReproAcc::new();
                for &i in &members {
                    acc.add(x[i][k]);
                }
                acc.finalize() / size
            })
            .collect();
        out.push(Cluster {
            agents: members.iter().map(|&i| agents[i].clone()).collect(),
            position,
        });
    }
    out
}

/// Accuracy the M step gives a voter who cast no ballot.
///
/// The M step is Laplace's rule of succession, `(hits + 1) / (seen + 2)`.
/// With nothing seen that is one half: one pseudo-count on a match and one
/// on a miss. Dawid and Skene start from the majority vote, not from a
/// numeric accuracy (doi:10.2307/2346806, section 3), so this is not the
/// initial guess. It is the value used for a voter the estimate does not
/// contain, and the correlation reading uses the same value.
pub const UNSEEN_ACCURACY: f64 = 0.5;

/// An EM step smaller than this has stopped moving the accuracies.
///
/// An accuracy is a binary64 number in `(0, 1)`. [`f64::EPSILON`] is the
/// spacing of those numbers at one, and half of it is the unit roundoff:
/// `1 + EPSILON / 2` rounds back to one. A step below that cannot move an
/// accuracy by a full spacing at one.
pub const EM_STEP_TOL: f64 = f64::EPSILON / 2.0;

/// The accuracy the correlation reading scores `voter` with.
///
/// The estimate when it contains the voter, otherwise [`UNSEEN_ACCURACY`].
#[must_use]
pub(crate) fn voter_accuracy(
    accuracy: &std::collections::BTreeMap<String, f64>,
    voter: &str,
) -> f64 {
    accuracy.get(voter).copied().unwrap_or(UNSEEN_ACCURACY)
}

/// Log weight of one vote for or against a candidate answer.
///
/// `accuracy` is in `(0, 1)`. The M step writes `(hits + 1) / (seen + 2)`,
/// which lies in `[1 / (n + 2), (n + 1) / (n + 2)]`, and a voter with no
/// estimate is [`UNSEEN_ACCURACY`]. `ln` of either is finite. A clamp at
/// `1e-3` would bind only once a voter is seen on 999 items, pulling a
/// perfect record down from `(n + 1) / (n + 2)` to `0.999`. That is not the
/// estimator, so nothing is clamped.
pub(crate) fn class_log(accuracy: f64, matched: bool, classes: f64) -> f64 {
    // Laplace accuracies sit in `(0, 1)` and `classes` is at least 2, so
    // those inputs take the same `ln` as before. Anything else (NaN, a
    // certainty, a one-class row) would make `ln` non-finite and the E step
    // divide by a zero partition.
    let classes = if classes.is_finite() && classes > 1.0 {
        classes
    } else {
        2.0
    };
    let accuracy = if accuracy.is_finite() && accuracy > 0.0 && accuracy < 1.0 {
        accuracy
    } else {
        UNSEEN_ACCURACY
    };
    if matched {
        rgsafemath_core::ln_certified(accuracy)
    } else {
        rgsafemath_core::ln_certified((1.0 - accuracy) / (classes - 1.0))
    }
}

/// Dawid and Skene's one-coin estimate of each voter's reliability from
/// many settled items with no known truth (doi:10.2307/2346806): EM over the
/// items' hidden answers and the voters' accuracies. `items` holds, per
/// item, each voter's choice. Returns each voter's estimated accuracy in
/// `(0, 1)`; a voter seen on no item is absent.
///
/// The start is the majority vote (section 3). The initial posterior on an
/// item is 1 on its unique majority choice, and a tie splits that mass
/// evenly, the uniform distribution on the tied choices. One M step of that
/// posterior is the initial accuracy. `rounds` is a cap on the E-M steps
/// after that start; a request for none still runs one, because the
/// estimate is the update and not the bare majority. The loop stops earlier
/// when a step moves every accuracy by less than [`EM_STEP_TOL`].
/// [`dawid_skene_with_rounds`] returns that count.
#[must_use]
pub fn dawid_skene(
    items: &[Vec<(String, String)>],
    rounds: usize,
) -> std::collections::BTreeMap<String, f64> {
    dawid_skene_with_rounds(items, rounds).0
}

/// [`dawid_skene`] and the E-M rounds that were actually run.
#[must_use]
pub fn dawid_skene_with_rounds(
    items: &[Vec<(String, String)>],
    rounds: usize,
) -> (std::collections::BTreeMap<String, f64>, usize) {
    use std::collections::{BTreeMap, HashMap, HashSet};
    let mut voter_names: Vec<&str> = Vec::new();
    let mut voter_id: HashMap<&str, usize> = HashMap::new();
    let mut seen_counts: Vec<f64> = Vec::new();

    struct IndexedItem {
        /// `(voter_index, local_option_index)` for each ballot on this item.
        votes: Vec<(usize, usize)>,
        /// Number of distinct observed options on this item.
        n_options: usize,
    }

    let mut indexed_items: Vec<IndexedItem> = Vec::with_capacity(items.len());
    let mut posteriors: Vec<Vec<f64>> = Vec::with_capacity(items.len());
    let mut opt_map: HashMap<&str, usize> = HashMap::new();
    let mut counts: Vec<usize> = Vec::new();

    for item in items {
        opt_map.clear();
        counts.clear();
        let mut votes = Vec::with_capacity(item.len());
        // First ballot on this item wins. A later row for the same voter is
        // a replay: counting it would let a duplicated choice move the
        // majority and the accuracy.
        let mut seen_voter = HashSet::new();
        for (voter, choice) in item {
            let v_idx = match voter_id.get(voter.as_str()) {
                Some(&idx) => idx,
                None => {
                    let idx = voter_names.len();
                    voter_names.push(voter.as_str());
                    voter_id.insert(voter.as_str(), idx);
                    seen_counts.push(0.0);
                    idx
                }
            };
            if !seen_voter.insert(v_idx) {
                continue;
            }
            seen_counts[v_idx] += 1.0;
            let o_idx = match opt_map.get(choice.as_str()) {
                Some(&idx) => idx,
                None => {
                    let idx = counts.len();
                    opt_map.insert(choice.as_str(), idx);
                    counts.push(0);
                    idx
                }
            };
            counts[o_idx] += 1;
            votes.push((v_idx, o_idx));
        }
        let n_options = counts.len();
        let mut post = vec![0.0; n_options];
        if n_options > 0 {
            let best = counts.iter().copied().max().unwrap();
            let tied = counts.iter().filter(|&&c| c == best).count();
            let share = 1.0 / tied as f64;
            for (p, &c) in post.iter_mut().zip(&counts) {
                if c == best {
                    *p = share;
                }
            }
        }
        indexed_items.push(IndexedItem { votes, n_options });
        posteriors.push(post);
    }

    let n_voters = voter_names.len();
    let mut hits = vec![0.0; n_voters];
    let mut accuracy = vec![UNSEEN_ACCURACY; n_voters];
    let mut next_acc = vec![UNSEEN_ACCURACY; n_voters];

    // Initial M step from majority posteriors.
    for (item, post) in indexed_items.iter().zip(&posteriors) {
        for &(v_idx, o_idx) in &item.votes {
            hits[v_idx] += post[o_idx];
        }
    }
    for v in 0..n_voters {
        accuracy[v] = (hits[v] + 1.0) / (seen_counts[v] + 2.0);
    }

    let cap = rounds.max(1);
    let mut ran = 0;
    for round in 1..=cap {
        // E step: compute posteriors in-place per item.
        hits.fill(0.0);
        for (item, post) in indexed_items.iter().zip(&mut posteriors) {
            if item.n_options == 0 {
                continue;
            }
            let classes = item.n_options.max(2) as f64;
            let mut top = f64::NEG_INFINITY;
            for (opt, slot) in post.iter_mut().enumerate() {
                let mut log = 0.0;
                for &(v_idx, o_idx) in &item.votes {
                    log += class_log(accuracy[v_idx], o_idx == opt, classes);
                }
                *slot = log;
                if log > top {
                    top = log;
                }
            }
            let mut part_acc = rgsafemath_core::ReproAcc::new();
            for slot in post.iter_mut() {
                let w = rgsafemath_core::exp_certified(*slot - top);
                *slot = w;
                part_acc.add(w);
            }
            let partition = part_acc.finalize();
            for slot in post.iter_mut() {
                *slot /= partition;
            }
            // Fuse M step accumulation into the same item pass.
            for &(v_idx, o_idx) in &item.votes {
                hits[v_idx] += post[o_idx];
            }
        }
        let mut step = 0.0_f64;
        for v in 0..n_voters {
            let val = (hits[v] + 1.0) / (seen_counts[v] + 2.0);
            next_acc[v] = val;
            step = step.max((val - accuracy[v]).abs());
        }
        std::mem::swap(&mut accuracy, &mut next_acc);
        ran = round;
        if step < EM_STEP_TOL {
            break;
        }
    }

    let mut out = BTreeMap::new();
    for (name, acc) in voter_names.into_iter().zip(accuracy) {
        out.insert(name.to_string(), acc);
    }
    (out, ran)
}

/// One voter's forecast of how the others will vote: a share per option.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prediction {
    pub agent: String,
    pub expect: std::collections::BTreeMap<String, f64>,
}

/// What the surprisingly popular rule found.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Surprise {
    pub options: Vec<String>,
    /// The share of ballots each option got.
    pub actual: Vec<f64>,
    /// The mean share each option was predicted to get.
    pub predicted: Vec<f64>,
    /// Actual minus predicted; the answer is the largest.
    pub surprise: Vec<f64>,
    /// The largest surprise less the next.
    #[serde(default)]
    pub margin: f64,
    /// The margin is inside what rounding leaves open: two options the
    /// rule cannot order.
    #[serde(default)]
    pub tie: bool,
    /// Absent on a tie, and below two predictors.
    pub answer: Option<String>,
    /// How many voters also predicted; below two the rule says nothing.
    pub predictors: usize,
    /// Rows left out of the mean, in the order they were read. Each entry
    /// names the agent and the reason: a share that is negative or not
    /// finite, shares that sum to zero, a row a later prediction from the
    /// same agent replaced, an agent that cast no ballot, or a blank name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
}

/// Why `expect` is not a distribution the mean can take.
///
/// A forecast is a share of a ballot. A negative share, or one that is not
/// finite, is already outside that range, and a row of them cannot be
/// scaled into one: the mean divides by the sum of the row, so a sum of
/// zero is not a distribution either.
fn share_problem(expect: &std::collections::BTreeMap<String, f64>) -> Option<&'static str> {
    if expect.values().any(|share| !share.is_finite()) {
        return Some("a share is not a finite number");
    }
    if expect.values().any(|share| *share < 0.0) {
        return Some("a share is negative");
    }
    // Zero is the sum that cannot be scaled. Every share is finite and
    // non-negative by the checks above, so the sum is zero only when the
    // row has no weight, including a row that named no option.
    if expect.values().sum::<f64>() == 0.0 {
        return Some("shares sum to zero");
    }
    None
}

/// The surprisingly popular answer (Prelec, Seung and McCoy,
/// doi:10.1038/nature21054): each voter casts a ballot and predicts the
/// share the others will give each option; the answer is the option whose
/// actual share most exceeds its predicted share. A minority that knows
/// the majority is wrong predicts that majority and votes against it, and
/// that is what the rule reads. The mean takes one forecast from each
/// voter who cast a ballot, the last row when that voter sent several, and
/// only a row whose shares are a distribution. Every other row is named in
/// [`Surprise::ignored`]. With fewer than two such voters it returns the
/// shares and no answer. A tie does the same: the leading surprises are no
/// farther apart than rounding can swap, `tie` is set and `answer` is
/// absent. `margin` is the largest surprise less the next.
#[must_use]
pub fn surprisingly_popular(ballots: &[Ballot], predictions: &[Prediction]) -> Surprise {
    let (agents, options) = roster(ballots);
    let n = agents.len().max(1) as f64;
    let actual: Vec<f64> = options
        .iter()
        .map(|o| ballots.iter().filter(|b| b.choice == *o).count() as f64 / n)
        .collect();
    // Names are compared trimmed, as `one_ballot_each` stores them.
    let voters: std::collections::BTreeSet<&str> = ballots.iter().map(|b| b.agent.trim()).collect();
    let mut last_of: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for (i, p) in predictions.iter().enumerate() {
        let agent = p.agent.trim();
        if !agent.is_empty() {
            last_of.insert(agent, i);
        }
    }
    let mut ignored = Vec::new();
    let mut used: Vec<&Prediction> = Vec::new();
    for (i, p) in predictions.iter().enumerate() {
        let agent = p.agent.trim();
        if agent.is_empty() {
            ignored.push("a row has a blank agent".to_string());
            continue;
        }
        let problem = share_problem(&p.expect);
        if let Some(reason) = problem {
            ignored.push(format!("{agent}: {reason}"));
        }
        // A later row replaces this one, usable or not. Both faults are
        // named when a row is unfit and is also not the voter's last word.
        if last_of.get(agent) != Some(&i) {
            ignored.push(format!("{agent}: replaced by a later prediction"));
            continue;
        }
        if problem.is_some() {
            continue;
        }
        if !voters.contains(agent) {
            ignored.push(format!("{agent}: cast no ballot"));
            continue;
        }
        used.push(p);
    }
    // Each kept row is scaled by its own sum first, so the mean is a mean
    // of distributions even when a voter wrote shares in some other proportion.
    let predicted: Vec<f64> = if used.is_empty() {
        vec![0.0; options.len()]
    } else {
        let rows = used.len() as f64;
        options
            .iter()
            .map(|o| {
                used.iter()
                    .map(|p| {
                        let total: f64 = p.expect.values().sum();
                        p.expect.get(o).copied().unwrap_or(0.0) / total
                    })
                    .sum::<f64>()
                    / rows
            })
            .collect()
    };
    let surprise: Vec<f64> = actual.iter().zip(&predicted).map(|(a, p)| a - p).collect();
    let p = used.len();
    // `actual` is `count / n`, one division. `predicted` is the mean of `p`
    // normalised shares: normalising a share is a sum and a division, the
    // mean adds `p - 1` additions and a division, and Higham's Lemma 3.1
    // adds the indices, so an entry carries at most `p + 2` roundings
    // (section 3.1). Subtracting from `actual` makes `p + 3`. Both shares
    // lie in [0, 1], so each surprise is off by at most `gamma(p + 3)`.
    // The margin is one surprise less the next, and that difference can
    // move by twice the bound.
    let open = 2.0 * gamma(p + 3);
    let (margin, tie) = margin_of(&surprise, open);
    let answer = if p >= 2 && !tie {
        surprise
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(i, _)| options[i].clone())
    } else {
        None
    };
    Surprise {
        options,
        actual,
        predicted,
        surprise,
        margin,
        tie,
        answer,
        predictors: used.len(),
        ignored,
    }
}

/// Parse predictions as `[{"agent": a, "expect": {"option": share, ...}}]`
/// or `[{"agent": a, "expect": "option"}]`, the latter a whole share on one
/// option. Names are trimmed, as ballots are. A share that is not a number
/// is kept as a non-finite value so the mean can name the row instead of
/// dropping it.
pub fn predictions_from_json(raw: &str) -> Result<Vec<Prediction>, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("predictions json: {e}"))?;
    let arr = v.as_array().ok_or("predictions: expected an array")?;
    arr.iter()
        .map(|row| {
            let agent = row
                .get("agent")
                .and_then(|a| a.as_str())
                .ok_or("predictions: a row without agent")?
                .trim()
                .to_string();
            let expect = match row.get("expect") {
                Some(serde_json::Value::String(o)) => std::iter::once((o.clone(), 1.0)).collect(),
                Some(serde_json::Value::Object(map)) => map
                    .iter()
                    .map(|(k, val)| {
                        // `as_f64` is empty for a string, a null, or a number
                        // too big for binary64. NaN keeps the key, which a
                        // filter would have deleted and then averaged past.
                        (k.clone(), val.as_f64().unwrap_or(f64::NAN))
                    })
                    .collect(),
                _ => return Err("predictions: a row without expect".to_string()),
            };
            Ok(Prediction { agent, expect })
        })
        .collect()
}

/// The standing [`eigentrust`] computed, in the order of `agents`.
#[derive(Debug, Clone)]
pub struct EigenTrust {
    /// Share of one per agent. The values sum to one.
    pub values: Vec<f64>,
    /// Steps the iteration ran. `max_iter` when no step fell under `tol`.
    pub rounds: usize,
    /// A step fell under `tol` before `max_iter` ran out.
    pub converged: bool,
}

impl std::ops::Deref for EigenTrust {
    type Target = [f64];

    fn deref(&self) -> &Self::Target {
        &self.values
    }
}

/// A global standing per voter from the pairwise rows, by EigenTrust
/// (Kamvar, Schlosser and Garcia-Molina, doi:10.1145/775152.775242): the
/// rows are normalised into a row-stochastic matrix and the standing is
/// its principal left eigenvector, pulled toward a uniform pre-trust by
/// `alpha` so a voter nobody weighs keeps a floor and the iteration
/// converges. A voter trusted by trusted voters stands high; a row from a
/// voter nobody trusts counts for little. The values sum to one.
/// `rounds` counts the steps that ran, and `converged` says a step fell
/// under `tol` before `max_iter` ran out.
#[must_use]
pub fn eigentrust(
    agents: &[String],
    trust: &[(String, String, f64)],
    alpha: f64,
    max_iter: usize,
    tol: f64,
) -> EigenTrust {
    let n = agents.len();
    if n == 0 {
        return EigenTrust {
            values: Vec::new(),
            rounds: 0,
            converged: true,
        };
    }
    let alpha = alpha.clamp(0.0, 1.0);
    // c[i][j]: how much i trusts j, rows normalised; a voter with no rows
    // trusts everyone equally, as the settle's default does.
    let seat = seats(agents);
    let mut c = vec![vec![0.0; n]; n];
    let mut last_from: Option<(&str, Option<usize>)> = None;
    for (from, to, w) in trust {
        let i = match last_from {
            Some((k, v)) if k == from.as_str() => v,
            _ => {
                let v = seat.get(from.as_str()).copied();
                last_from = Some((from.as_str(), v));
                v
            }
        };
        let (Some(i), Some(&j)) = (i, seat.get(to.as_str())) else {
            continue;
        };
        if i != j && *w > 0.0 {
            c[i][j] += *w;
        }
    }
    for row in c.iter_mut() {
        let s: f64 = row.iter().sum();
        if s > 0.0 {
            for x in row.iter_mut() {
                *x /= s;
            }
        } else {
            row.fill(1.0 / n as f64);
        }
    }
    let uniform = 1.0 / n as f64;
    let mut t = vec![uniform; n];
    let mut next = vec![0.0; n];
    let mut rounds = 0;
    let mut converged = false;
    let one_minus_alpha = 1.0 - alpha;
    let floor = alpha * uniform;
    for _ in 0..max_iter {
        next.fill(0.0);
        for (row, &ti) in c.iter().zip(&t) {
            for (dst, &cij) in next.iter_mut().zip(row) {
                *dst += cij * ti;
            }
        }
        let mut diff = 0.0_f64;
        for (nxt, &old) in next.iter_mut().zip(&t) {
            *nxt = one_minus_alpha * *nxt + floor;
            diff = diff.max((*nxt - old).abs());
        }
        std::mem::swap(&mut t, &mut next);
        rounds += 1;
        if diff < tol {
            converged = true;
            break;
        }
    }
    EigenTrust {
        values: t,
        rounds,
        converged,
    }
}

/// Parse anchors as `{"agent": susceptibility, ...}`, each in `[0, 1]`.
pub fn anchors_from_json(raw: &str) -> Result<std::collections::BTreeMap<String, f64>, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("anchors json: {e}"))?;
    let obj = v
        .as_object()
        .ok_or("anchors json: expected an object of agent to susceptibility")?;
    let mut out = std::collections::BTreeMap::new();
    for (agent, value) in obj {
        let s = value
            .as_f64()
            .ok_or_else(|| format!("anchors json: {agent} must be a number"))?;
        if !(0.0..=1.0).contains(&s) {
            return Err(format!("anchors json: {agent} must be in [0, 1], got {s}"));
        }
        out.insert(agent.clone(), s);
    }
    Ok(out)
}

/// Parse trust as `[{from,to,weight}]` or `[[from,to,weight], ...]`.
pub fn trust_from_json(raw: &str) -> Result<Vec<(String, String, f64)>, String> {
    let v: serde_json::Value = serde_json::from_str(raw).map_err(|e| format!("trust json: {e}"))?;
    let arr = v.as_array().ok_or("trust json: expected an array")?.clone();
    let mut out = Vec::new();
    for item in arr {
        if let Some(row) = item.as_array() {
            if row.len() != 3 {
                return Err("trust json: tuple must be [from, to, weight]".into());
            }
            let from = row[0]
                .as_str()
                .ok_or("trust json: from must be a string")?
                .to_string();
            let to = row[1]
                .as_str()
                .ok_or("trust json: to must be a string")?
                .to_string();
            let weight = row[2]
                .as_f64()
                .ok_or("trust json: weight must be a number")?;
            out.push((from, to, usable_weight(weight)?));
            continue;
        }
        let from = item
            .get("from")
            .and_then(|x| x.as_str())
            .ok_or("trust json: missing from")?
            .to_string();
        let to = item
            .get("to")
            .and_then(|x| x.as_str())
            .ok_or("trust json: missing to")?
            .to_string();
        let weight = item
            .get("weight")
            .and_then(|x| x.as_f64())
            .ok_or("trust json: missing weight")?;
        out.push((from, to, usable_weight(weight)?));
    }
    Ok(out)
}

/// A trust weight is how much one voter listens to another: finite and not
/// negative. A negative weight would push opinions outside `[0, 1]` and
/// shares below zero.
fn usable_weight(w: f64) -> Result<f64, String> {
    if w.is_finite() && w >= 0.0 {
        Ok(w)
    } else {
        Err(format!(
            "trust json: a weight must be finite and not negative, got {w}"
        ))
    }
}

/// Row-stochastic trust. Missing self-weight is filled with `self_weight`.
pub fn settle(
    ballots: &[Ballot],
    trust: &[(String, String, f64)],
    self_weight: f64,
    susceptibility: f64,
    max_iter: usize,
    tol: f64,
) -> Outcome {
    settle_anchored(
        ballots,
        trust,
        self_weight,
        susceptibility,
        &std::collections::BTreeMap::new(),
        max_iter,
        tol,
    )
}

/// [`settle`] with a susceptibility per named agent: how far each moves off
/// its own ballot (Friedkin-Johnsen). An agent not named uses
/// `susceptibility`. A persona is an agent with an anchor of its own.
#[allow(clippy::too_many_arguments)]
pub fn settle_anchored(
    ballots: &[Ballot],
    trust: &[(String, String, f64)],
    self_weight: f64,
    susceptibility: f64,
    anchors: &std::collections::BTreeMap<String, f64>,
    max_iter: usize,
    tol: f64,
) -> Outcome {
    settle_with(
        ballots,
        trust,
        &Opts {
            self_trust: SelfTrust::Constant(self_weight),
            susceptibility,
            anchors: anchors.clone(),
            discount: std::collections::BTreeMap::new(),
            max_iter,
            tol,
        },
    )
}

/// How a voter weighs its own ballot when its row does not say.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SelfTrust {
    /// The same weight for every voter; the tracker's default is 0.5.
    Constant(f64),
    /// What the others give it: the mean weight the rows that name the voter
    /// put on it, else the fallback. `learn` and `calibrate` write rows in
    /// which every voter gives voter j the same weight `w_j`, and this fill
    /// gives `w_j` to the diagonal too, so every row is `w / S` with `S` the
    /// sum of the weights. With every voter listening fully (`s_i = 1`, the
    /// default) and no discount, the settle is then the weighted vote with
    /// weights `w` in one round (derive/sympy/fj.py, identity 4). That vote
    /// is Nitzan and Paroush's optimum (doi:10.2307/2526438) for log-odds
    /// rows from independent voters, all better than chance, on a two-way
    /// choice. A constant self-weight `sw` weighs voter j by
    /// `w_j (S + sw - w_j)` instead (identity 3).
    Earned(f64),
}

/// [`influence_matrix`] with the self-weight rule named, and each voter's
/// inbound weight scaled by its discount. A voter absent from `discount`
/// keeps its whole weight. Exact clones count as one voice; a looser
/// cluster counts as more than one ([`correlation`]).
#[must_use]
pub fn influence_matrix_with(
    agents: &[String],
    trust: &[(String, String, f64)],
    self_trust: SelfTrust,
    discount: &std::collections::BTreeMap<String, f64>,
) -> Vec<Vec<f64>> {
    let n = agents.len();
    let d: Vec<f64> = agents
        .iter()
        .map(|a| discount.get(a).copied().unwrap_or(1.0).max(0.0))
        .collect();
    let seat = seats(agents);
    let mut w = vec![vec![0.0; n]; n];
    let mut last_from: Option<(&str, Option<usize>)> = None;
    for (from, to, wt) in trust {
        let i = match last_from {
            Some((k, v)) if k == from.as_str() => v,
            _ => {
                let v = seat.get(from.as_str()).copied();
                last_from = Some((from.as_str(), v));
                v
            }
        };
        let (Some(i), Some(&j)) = (i, seat.get(to.as_str())) else {
            continue;
        };
        // A weight that is negative or not finite listens to nobody.
        // A finite sum keeps the bits of `+=`. Past the overflow, saturating
        // at the top finite value leaves a finite ratio for the row normaliser
        // instead of an infinity that divides through to NaN.
        if wt.is_finite() && *wt > 0.0 {
            let sum = w[i][j] + *wt;
            w[i][j] = if sum.is_finite() { sum } else { f64::MAX };
        }
    }
    let inbound: Vec<Option<f64>> = match self_trust {
        SelfTrust::Constant(_) => Vec::new(),
        SelfTrust::Earned(_) => {
            let mut sums = vec![0.0; n];
            let mut counts = vec![0usize; n];
            for (i, row) in w.iter().enumerate() {
                for (j, &val) in row.iter().enumerate() {
                    if i != j && val > 0.0 && val.is_finite() {
                        let sum = sums[j] + val;
                        sums[j] = if sum.is_finite() { sum } else { f64::MAX };
                        counts[j] += 1;
                    }
                }
            }
            sums.into_iter()
                .zip(counts)
                .map(|(s, c)| (c > 0).then(|| s / c as f64))
                .collect()
        }
    };
    for (i, row) in w.iter_mut().enumerate() {
        // A voter with no row of its own listens to everyone, itself
        // included, each in proportion to its discount, so equally when
        // there is none. Listening to nobody would make a settle with no
        // rows a count, and the tracker's default listens to everyone; the
        // two settles have to agree when neither has been told anything.
        if row.iter().all(|x| *x == 0.0) {
            row.clone_from(&d);
        } else {
            if row[i] == 0.0 {
                let own = match self_trust {
                    SelfTrust::Constant(sw) => sw,
                    SelfTrust::Earned(fallback) => inbound[i].unwrap_or(fallback),
                };
                row[i] = if own.is_finite() { own.max(0.0) } else { 0.0 };
            }
            for (x, dj) in row.iter_mut().zip(&d) {
                let prod = *x * dj;
                // Non-finite factors keep the old product, including NaN.
                // Two finite factors whose product overflows would be an
                // infinity; keep the top finite magnitude so the row still
                // has a ratio.
                *x = if prod.is_finite() || !x.is_finite() || !dj.is_finite() {
                    prod
                } else {
                    f64::MAX
                };
            }
        }
        normalize_trust_row(row);
    }
    w
}

/// Divide `row` by its sum. A finite positive sum takes the plain division,
/// so a row that never overflows is bit-for-bit the old one. A sum of finite
/// weights that overflowed to `+inf` is scaled by the largest weight first:
/// dividing by the infinity itself would turn the row into zeros and NaNs.
fn normalize_trust_row(row: &mut [f64]) {
    let n = row.len();
    let s: f64 = row.iter().sum();
    if s.is_finite() && s > 0.0 {
        for x in row.iter_mut() {
            *x /= s;
        }
        return;
    }
    if s.is_infinite() && s.is_sign_positive() && row.iter().all(|x| x.is_finite()) {
        let max_w = row.iter().copied().fold(0.0_f64, f64::max);
        if max_w > 0.0 {
            let mut t = 0.0_f64;
            for x in row.iter_mut() {
                if *x > 0.0 {
                    *x /= max_w;
                } else {
                    *x = 0.0;
                }
                t += *x;
            }
            if t.is_finite() && t > 0.0 {
                for x in row.iter_mut() {
                    *x /= t;
                }
                return;
            }
        }
    } else if s > 0.0 {
        for x in row.iter_mut() {
            *x /= s;
        }
        return;
    }
    if n > 0 {
        row.fill(1.0 / n as f64);
    }
}

/// The largest contraction `q = max s_i` the default round cap and
/// tolerance are derived for.
///
/// Nothing in the code bounds `q`. It is the susceptibility, which defaults
/// to one, a DeGroot step that does not contract at all. Nor does the
/// influence matrix force a self share that would bound the rounds another
/// way. The self weight is a raw entry before its row is normalised, so the
/// trust a row gives others thins it, down to zero. Even a lazy half (Levin,
/// Peres and Wilmer, section 1.3) only makes `W` aperiodic, so DeGroot
/// converges, and leaves the spectral gap that sets its rounds unbounded.
///
/// The bound is a half because Banach's factor `q / (1 - q)` is one there.
/// At or under it the last step bounds the distance to the fixed point by
/// itself, so after `t` rounds the bound [`settle_with`] stops on is at most
/// `q^t` plus rounding. A settle above it that runs out of rounds says so in
/// [`Outcome::note`] (derive/sympy/constants.py).
pub const CONTRACTION_BOUND: f64 = 0.5;

/// The largest panel the default tolerance is derived for.
///
/// Nothing caps a panel, but the tie test does. [`Outcome::sealed`] reads two
/// shares within `4 n EPSILON` of each other as a tie before any residual,
/// and a one-ballot margin `1 / n` clears that only while
/// `n^2 < 1 / (4 EPSILON) = 2^50`. Past `2^25 - 1` voters no settle names a
/// one-ballot winner (derive/sympy/constants.py).
pub const SUPPORTED_VOTERS: usize = (1 << 25) - 1;

/// What a settle is asked beyond the ballots and the rows.
#[derive(Debug, Clone)]
pub struct Opts {
    pub self_trust: SelfTrust,
    /// How far a voter not in `anchors` moves off its ballot, in `[0, 1]`.
    pub susceptibility: f64,
    pub anchors: std::collections::BTreeMap<String, f64>,
    /// Each voter's inbound weight multiplier ([`influence_matrix_with`]).
    pub discount: std::collections::BTreeMap<String, f64>,
    pub max_iter: usize,
    pub tol: f64,
}

impl Default for Opts {
    fn default() -> Self {
        // Binary64 adds gamma(n + 2) / (1 - q) to the bound settle_with
        // stops on (derive/sollya/rounding.sollya). The tolerance is twice
        // that at SUPPORTED_VOTERS and CONTRACTION_BOUND, 4 gamma(2^25 + 1),
        // about 1.49e-8. Rounding then takes at most half of it, up to the
        // one rounding of tol itself, on any panel the tie test can decide,
        // and truncation has the other half (derive/sympy/constants.py).
        let tol = 2.0 * gamma(SUPPORTED_VOTERS + 2) / (1.0 - CONTRACTION_BOUND);
        Self {
            self_trust: SelfTrust::Constant(0.5),
            susceptibility: 1.0,
            anchors: std::collections::BTreeMap::new(),
            discount: std::collections::BTreeMap::new(),
            // At or under CONTRACTION_BOUND the truncation is at most q^t
            // after t rounds. fj_rounds_to_tol(CONTRACTION_BOUND, tol), that is
            // 1 + ceil(log2(1 / tol)) = 27, is the first count that puts it
            // under the half of tol rounding leaves
            // (derive/sympy/constants.py), and derive/sollya/rounding.sollya
            // certifies the bound is then under tol on every such panel.
            max_iter: fj_rounds_to_tol(CONTRACTION_BOUND, tol)
                .expect("a half contracts and tol is below one"),
            tol,
        }
    }
}

/// The pieces the iterated and the closed-form settle start from.
struct Setup {
    agents: Vec<String>,
    options: Vec<String>,
    w: Vec<Vec<f64>>,
    pull: Vec<f64>,
    x0: Vec<Vec<f64>>,
}

fn sanitize_pull(raw: Option<f64>, fallback: f64) -> f64 {
    let fallback = if fallback.is_finite() { fallback } else { 1.0 };
    raw.filter(|v| v.is_finite())
        .unwrap_or(fallback)
        .clamp(0.0, 1.0)
}

fn sanitize_stochastic_rows(w: &mut [Vec<f64>]) {
    let n = w.len();
    if n == 0 {
        return;
    }
    let uniform = 1.0 / n as f64;
    for row in w {
        let sum: f64 = row.iter().sum();
        if !sum.is_finite() || sum <= 0.0 || row.iter().any(|v| !v.is_finite() || *v < 0.0) {
            row.fill(uniform);
        }
    }
}

fn setup(ballots: &[Ballot], trust: &[(String, String, f64)], opts: &Opts) -> Option<Setup> {
    let (agents, options) = roster(ballots);
    if agents.is_empty() || options.is_empty() {
        return None;
    }
    let mut w = if opts.discount.values().any(|v| !v.is_finite()) {
        let clean: std::collections::BTreeMap<String, f64> = opts
            .discount
            .iter()
            .filter(|(_, v)| v.is_finite())
            .map(|(k, &v)| (k.clone(), v))
            .collect();
        influence_matrix_with(&agents, trust, opts.self_trust, &clean)
    } else {
        influence_matrix_with(&agents, trust, opts.self_trust, &opts.discount)
    };
    sanitize_stochastic_rows(&mut w);
    let pull: Vec<f64> = agents
        .iter()
        .map(|a| sanitize_pull(opts.anchors.get(a).copied(), opts.susceptibility))
        .collect();
    let x0 = opening(&agents, &options, ballots);
    Some(Setup {
        agents,
        options,
        w,
        pull,
        x0,
    })
}

fn empty(options: Vec<String>) -> Outcome {
    Outcome {
        options,
        settled: false,
        engine: "empty".into(),
        ..Outcome::default()
    }
}

/// `p x0`: the opinions the fixed point holds.
fn apply(p: &[Vec<f64>], x0: &[Vec<f64>]) -> Vec<Vec<f64>> {
    let m = x0.first().map_or(0, Vec::len);
    p.iter()
        .map(|row| {
            let mut out = vec![0.0; m];
            for (&pij, xj) in row.iter().zip(x0) {
                if pij == 0.0 {
                    continue;
                }
                for (dst, &v) in out.iter_mut().zip(xj) {
                    *dst += pij * v;
                }
            }
            out
        })
        .collect()
}

/// `p x0` in flat row-major layout (`n * m`).
fn apply_flat(p: &[Vec<f64>], x0_flat: &[f64], m: usize) -> Vec<f64> {
    let n = p.len();
    let mut out = vec![0.0_f64; n * m];
    for (i, row) in p.iter().enumerate() {
        let dst_row = &mut out[i * m..(i + 1) * m];
        for (j, &pij) in row.iter().enumerate() {
            if pij == 0.0 {
                continue;
            }
            let xj = &x0_flat[j * m..(j + 1) * m];
            for (dst, &v) in dst_row.iter_mut().zip(xj) {
                *dst += pij * v;
            }
        }
    }
    out
}

fn max_gap_flat(a: &[f64], b: &[f64]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(p, q)| (p - q).abs())
        .fold(0.0_f64, f64::max)
}

/// The outcome of a settle that ended at opinions `x`: the shares, the
/// spread, and the social power from `p` when the fixed point was read off.
/// `tie` says the leading two options are no farther apart than twice
/// `residual` plus a rounding allowance of `4 n eps`.
#[allow(clippy::too_many_arguments)]
fn outcome_of(
    setup: Setup,
    x: &[Vec<f64>],
    p: Option<&[Vec<f64>]>,
    rounds: usize,
    settled: bool,
    residual: f64,
    engine: &str,
) -> Outcome {
    let m = setup.options.len();
    let mut shares = vec![0.0; m];
    for row in x {
        for (share, cell) in shares.iter_mut().zip(row) {
            *share += cell;
        }
    }
    let s: f64 = shares.iter().sum();
    if s > 0.0 {
        for share in &mut shares {
            *share /= s;
        }
    }
    let (polarization, disagreement) = spread(x, &setup.w);
    let influence = p.map(exact::social_power).unwrap_or_default();
    // Where `residual` bounds the distance to the fixed point, every opinion
    // is within it, so every share is too, and the gap between two shares is
    // off by at most twice `residual`. `residual` bounds nothing on the
    // last-step fallback; on the exact path it is one step's defect.
    // Rounding adds a few ulps per voter.
    let open = 2.0 * residual + 4.0 * setup.agents.len() as f64 * f64::EPSILON;
    let (margin, tie) = margin_of(&shares, open);
    Outcome {
        effective_voters: exact::effective_voters(&influence),
        options: setup.options,
        shares,
        rounds,
        settled,
        residual,
        engine: engine.into(),
        polarization,
        disagreement,
        agents: setup.agents,
        influence,
        margin,
        tie,
        ..Outcome::default()
    }
    .sealed()
}

/// The settle by iteration, stopped on a bound rather than a step: `settled`
/// means `residual` fell under `tol`. The step is a `q`-contraction in the
/// sup norm for `q = max s_i < 1`, and Banach's estimate gives
/// `|x_t - x*| <= q / (1 - q) |x_t - x_(t-1)|`
/// (derive/lean/ConsensusProofs/Contraction.lean). Binary64 adds at most
/// `gamma(n + 2) / (1 - q)` to it (derive/sollya/rounding.sollya). Iteration
/// stops once that bound is under `tol`. `residual` is the bound. A voter
/// that listens fully breaks the contraction in that norm, and `residual` is
/// then the distance to the closed-form fixed point
/// ([`exact::fixed_point`]); when there is no closed form, it is the last
/// step, which bounds nothing. When `max_iter` runs out first, the distance
/// to the closed form is reported if it is smaller. If the settle is still
/// unconverged and `q` is above [`CONTRACTION_BOUND`], `note` says how many
/// rounds `q` needs.
#[must_use]
pub fn settle_with(ballots: &[Ballot], trust: &[(String, String, f64)], opts: &Opts) -> Outcome {
    let Some(setup) = setup(ballots, trust, opts) else {
        return empty(roster(ballots).1);
    };
    let p = exact::fixed_point(&setup.w, &setup.pull).ok();
    settle_iterate_with(setup, p, opts)
}

fn settle_iterate_with(setup: Setup, p: Option<Vec<Vec<f64>>>, opts: &Opts) -> Outcome {
    let (n, m) = (setup.agents.len(), setup.options.len());
    let q = setup.pull.iter().copied().fold(0.0_f64, f64::max);

    // Compact CSR representation of nonzero entries in `setup.w`, preserving
    // exact ascending `0..n` neighbor summation order.
    let mut row_ptr = Vec::with_capacity(n + 1);
    let mut col_idx = Vec::with_capacity(n);
    let mut val = Vec::with_capacity(n);
    row_ptr.push(0);
    for row in &setup.w {
        for (j, &wij) in row.iter().enumerate() {
            if wij != 0.0 {
                col_idx.push(j);
                val.push(wij);
            }
        }
        row_ptr.push(col_idx.len());
    }

    // Flat contiguous `n * m` ping-pong buffers hoisted outside the loop.
    let mut x0_flat = Vec::with_capacity(n * m);
    for row in &setup.x0 {
        x0_flat.extend_from_slice(row);
    }
    let mut target = if q >= 1.0 {
        p.as_ref().map(|p| apply_flat(p, &x0_flat, m))
    } else {
        None
    };
    let mut cur = x0_flat.clone();
    let mut next = vec![0.0_f64; n * m];
    let mut rounds = 0;
    let mut settled = false;
    let mut residual = f64::INFINITY;
    for r in 1..=opts.max_iter {
        let mut step = 0.0_f64;
        for i in 0..n {
            let row_off = i * m;
            let row = &mut next[row_off..row_off + m];
            row.fill(0.0);
            let start = row_ptr[i];
            let end = row_ptr[i + 1];
            for (&j, &wij) in col_idx[start..end].iter().zip(&val[start..end]) {
                let x_j = &cur[j * m..(j + 1) * m];
                for (dst, &v) in row.iter_mut().zip(x_j) {
                    *dst += wij * v;
                }
            }
            let s_i = setup.pull[i];
            let one_minus_s = 1.0 - s_i;
            let x0_i = &x0_flat[row_off..row_off + m];
            let prev = &cur[row_off..row_off + m];
            for ((cell, &x0k), &prevk) in row.iter_mut().zip(x0_i).zip(prev) {
                *cell = one_minus_s * x0k + s_i * *cell;
                step = step.max((*cell - prevk).abs());
            }
        }
        std::mem::swap(&mut cur, &mut next);
        rounds = r;
        residual = if q < 1.0 {
            (q * step + gamma(n + 2)) / (1.0 - q)
        } else if let Some(t) = &target {
            max_gap_flat(&cur, t)
        } else {
            step
        };
        if residual < opts.tol {
            settled = true;
            break;
        }
    }
    // A stiff panel can reach its fixed point well before its bound says so,
    // so when the rounds run out the distance to the closed form is read
    // instead.
    if !settled {
        if target.is_none() {
            target = p.as_ref().map(|p| apply_flat(p, &x0_flat, m));
        }
        if let Some(t) = &target {
            let measured = max_gap_flat(&cur, t);
            if measured < residual {
                residual = measured;
                settled = measured < opts.tol;
            }
        }
    }
    let x: Vec<Vec<f64>> = cur.chunks_exact(m).map(<[f64]>::to_vec).collect();
    let mut out = outcome_of(
        setup,
        &x,
        p.as_deref(),
        rounds,
        settled,
        residual,
        "degroot-fj",
    );
    if !settled && q > CONTRACTION_BOUND {
        let need = fj_rounds_to_tol(q, opts.tol).map_or_else(
            || "no round count is guaranteed to reach tol".to_string(),
            |r| format!("it needs {r} rounds to reach tol"),
        );
        out.note = Some(format!(
            "contraction {q} is above {CONTRACTION_BOUND}, the bound the round cap is derived for; {need}"
        ));
    }
    out
}

/// Higham's bound on the relative error of a `k`-term dot product in
/// binary64. One computed step is within `gamma(n + 2)` of the exact one on
/// opinions in `[0, 1]`, which Banach's bound has to absorb
/// (derive/sollya/rounding.sollya).
fn gamma(k: usize) -> f64 {
    let ku = k as f64 * f64::EPSILON / 2.0;
    ku / (1.0 - ku)
}

/// The settle read off in closed form: `x* = P x0` with `P` from
/// [`exact::fixed_point`], no iteration. `residual` is the defect of one
/// more step from `x*`, which only rounding leaves. No fixed point can be
/// read off a periodic DeGroot class or a system too near singular to solve;
/// the iteration's answer then comes back with `settled` false.
#[must_use]
pub fn settle_exact(ballots: &[Ballot], trust: &[(String, String, f64)], opts: &Opts) -> Outcome {
    let Some(setup) = setup(ballots, trust, opts) else {
        return empty(roster(ballots).1);
    };
    let Ok(p) = exact::fixed_point(&setup.w, &setup.pull) else {
        let mut out = settle_iterate_with(setup, None, opts);
        out.settled = false;
        out.converged = false;
        return out;
    };
    let x = apply(&p, &setup.x0);
    let m = setup.options.len();
    let mut residual = 0.0_f64;
    let mut heard = vec![0.0; m];
    for (((w_i, x0_i), xi), &s_i) in setup.w.iter().zip(&setup.x0).zip(&x).zip(&setup.pull) {
        heard.fill(0.0);
        for (&wij, xj) in w_i.iter().zip(&x) {
            if wij == 0.0 {
                continue;
            }
            for (dst, &v) in heard.iter_mut().zip(xj) {
                *dst += wij * v;
            }
        }
        let one_minus_s = 1.0 - s_i;
        for ((&h, &x0k), &xik) in heard.iter().zip(x0_i).zip(xi) {
            let stepped = one_minus_s * x0k + s_i * h;
            residual = residual.max((stepped - xik).abs());
        }
    }
    outcome_of(setup, &x, Some(&p), 0, true, residual, "fj-exact")
}

/// Contraction factor of the Friedkin–Johnsen iteration in the sup norm.
///
/// One step is `x(t+1) = (I - S) x0 + S W x(t)` with row-stochastic `W`,
/// so two trajectories contract by at most `max_i s_i` per round: the
/// closed form is `x* = (I - S W)^{-1} (I - S) x0` (verified symbolically;
/// see `docs/orgmode/derivation.org`), and the iteration is the
/// fixed-point map for it. The bound is below one whenever every voter
/// keeps some anchor, which is why an anchored settle always settles and
/// a pure DeGroot one (`s_i = 1` everywhere) carries no such guarantee —
/// there convergence is asymptotic under Berger's closed-group conditions,
/// and the budget (`max_iter`) decides.
#[must_use]
pub fn fj_contraction_bound(
    agents: &[String],
    susceptibility: f64,
    anchors: &std::collections::BTreeMap<String, f64>,
) -> f64 {
    agents
        .iter()
        .map(|a| sanitize_pull(anchors.get(a).copied(), susceptibility))
        .fold(0.0_f64, f64::max)
}

/// Rounds after which the Friedkin–Johnsen iteration is within `tol` in
/// the sup norm, from the contraction bound.
///
/// Successive differences shrink by the bound each round, and the first
/// step moves no row by more than the bound (both `W x(0)` and `x(0)`
/// are rows of distributions, so their sup distance is at most one):
/// `err(t) <= bound^t`, hence `t >= ln(tol) / ln(bound)` suffices, plus
/// the first step. Returns `None` when the bound is not a contraction
/// (`>= 1`): then no round count is guaranteed and the caller must rely
/// on the iteration budget. `tol` must be positive and below one.
#[must_use]
pub fn fj_rounds_to_tol(bound: f64, tol: f64) -> Option<usize> {
    if !(0.0..1.0).contains(&bound) || !(0.0..1.0).contains(&tol) || bound <= 0.0 {
        return None;
    }
    let raw = (rgsafemath_core::ln_certified(tol) / rgsafemath_core::ln_certified(bound)).ceil();
    if !raw.is_finite() || raw < 0.0 {
        return None;
    }
    // `as usize` saturates. Adding one to that saturation overflows.
    let whole = usize::try_from(raw as u64).ok()?;
    whole.checked_add(1)
}

/// The Friedkin-Johnsen settle as the minimum of an energy, found by
/// rgmin rather than by iteration. Dividing voter i's step
/// `x_i = s_i (W x)_i + (1 - s_i) x0_i` by `s_i` makes the fixed point the
/// stationary point of
/// `(1/2) sum_i ((1 - s_i) / s_i) |x_i - x0_i|^2 + (1/4) sum_ij W_ij |x_i - x_j|^2`
/// when `W` is symmetric (Bindel, Kleinberg and Oren,
/// doi:10.1016/j.geb.2014.06.004, write the same game with an innate
/// weight per voter, which here is `(1 - s_i) / s_i`). The anchor terms
/// hold each voter near its ballot by how little it listens, the pair
/// terms pull voters together. A voter at `s_i = 0` keeps its ballot and
/// is held there, not minimised over. Opinions live on the simplex
/// through a softmax of free logits, and L-BFGS descends the energy. For
/// asymmetric rows this settles the symmetrised influence
/// `(W_ij + W_ji) / 2`, which the iteration does not; the two agree when
/// the rows are symmetric, and a test holds them to it with unequal
/// anchors. With every voter at `s_i = 1` there is no anchor term, every
/// consensus is a minimum, and the point returned would depend on where
/// the descent started; that case comes back unsettled with the plain
/// tally's shares, and the CLI refuses it. What the energy form buys: the
/// settle is a stationary point of a stated function, so a constraint is
/// a term, and two settled states of a polarised group are two minima
/// with a saddle between them that a minimum-mode search can find.
pub fn settle_energy(
    ballots: &[Ballot],
    trust: &[(String, String, f64)],
    self_weight: f64,
    susceptibility: f64,
    anchors: &std::collections::BTreeMap<String, f64>,
    max_iter: usize,
    tol: f64,
) -> Outcome {
    use eindir_core::{Bounds, DifferentiableObjective, Gradient, Objective};
    use ndarray::{Array1, ArrayView1};

    let (agents, options) = roster(ballots);
    let n = agents.len();
    let m = options.len();
    if n == 0 || m == 0 {
        return Outcome {
            options,
            shares: vec![],
            rounds: 0,
            settled: false,
            residual: 0.0,
            engine: "empty".into(),
            polarization: 0.0,
            disagreement: 0.0,
            ..Outcome::default()
        };
    }
    let mut w = influence_matrix(&agents, trust, self_weight);
    sanitize_stochastic_rows(&mut w);
    let pull: Vec<f64> = agents
        .iter()
        .map(|a| sanitize_pull(anchors.get(a).copied(), susceptibility))
        .collect();
    let x0 = opening(&agents, &options, ballots);
    if pull.iter().all(|s| *s >= 1.0) {
        // No anchor term: the energy is flat along every consensus, so
        // its minimum names no settle. Say so rather than return wherever
        // the descent stopped.
        let mut shares = vec![0.0; m];
        for row in &x0 {
            for (share, cell) in shares.iter_mut().zip(row) {
                *share += cell / n as f64;
            }
        }
        return Outcome {
            options,
            shares,
            rounds: 0,
            settled: false,
            residual: f64::NAN,
            engine: "fj-energy".into(),
            ..Outcome::default()
        };
    }
    // Pair weights, symmetrised; the diagonal is not a pair. Each
    // unordered pair enters once as `pair / 2 * |x_i - x_j|^2`, so the
    // gradient on `x_i` is `sum_j pair_ij (x_i - x_j)`: the step divided
    // by `s_i` when the rows are symmetric.
    let mut pair = vec![vec![0.0; n]; n];
    for i in 0..n {
        for j in 0..n {
            if i != j {
                pair[i][j] = 0.5 * (w[i][j] + w[j][i]);
            }
        }
    }
    // A voter that does not listen keeps its ballot: held, not descended.
    let pinned: Vec<bool> = pull.iter().map(|s| *s <= 0.0).collect();

    struct Energy {
        n: usize,
        m: usize,
        x0: Vec<Vec<f64>>,
        anchor: Vec<f64>,
        pair: Vec<Vec<f64>>,
        pinned: Vec<bool>,
        bounds: Bounds<f64>,
    }
    impl Energy {
        fn opinions(&self, z: ArrayView1<f64>) -> Vec<Vec<f64>> {
            (0..self.n)
                .map(|i| {
                    if self.pinned[i] {
                        return self.x0[i].clone();
                    }
                    let row = &z.as_slice().unwrap()[i * self.m..(i + 1) * self.m];
                    let top = row.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                    let e: Vec<f64> = row
                        .iter()
                        .map(|v| rgsafemath_core::exp_certified(v - top))
                        .collect();
                    let s = rgsafemath_core::repro_sum(&e);
                    e.iter().map(|v| v / s).collect()
                })
                .collect()
        }
        fn energy_gradient(&self, z: ArrayView1<f64>) -> (f64, Array1<f64>) {
            let x = self.opinions(z);
            let mut e = 0.0;
            // dE/dx
            let mut gx = vec![vec![0.0; self.m]; self.n];
            for i in 0..self.n {
                for k in 0..self.m {
                    let d = x[i][k] - self.x0[i][k];
                    e += self.anchor[i] * d * d;
                    gx[i][k] += 2.0 * self.anchor[i] * d;
                }
                for j in 0..self.n {
                    if j <= i {
                        continue;
                    }
                    let wij = self.pair[i][j];
                    if wij == 0.0 {
                        continue;
                    }
                    for k in 0..self.m {
                        let d = x[i][k] - x[j][k];
                        e += 0.5 * wij * d * d;
                        gx[i][k] += wij * d;
                        gx[j][k] -= wij * d;
                    }
                }
            }
            // dE/dz through the softmax: J = diag(x) - x x^T. J 1 = 0, so a
            // row's gradient sums to zero, and wherever the box does not clip
            // the descent keeps the row's summed logits where the start puts
            // them, at zero (derive/sympy/constants.py). The Hessian is
            // singular along that sum, which the descent never steps along.
            let mut gz = Array1::<f64>::zeros(self.n * self.m);
            for i in 0..self.n {
                if self.pinned[i] {
                    continue;
                }
                let dot: f64 = (0..self.m).map(|k| gx[i][k] * x[i][k]).sum();
                for k in 0..self.m {
                    gz[i * self.m + k] = x[i][k] * (gx[i][k] - dot);
                }
            }
            (e, gz)
        }
    }
    impl Objective<f64> for Energy {
        fn dim(&self) -> usize {
            self.n * self.m
        }
        fn bounds(&self) -> &Bounds<f64> {
            &self.bounds
        }
        fn eval(&self, z: ArrayView1<f64>) -> f64 {
            self.energy_gradient(z).0
        }
    }
    impl Gradient<f64> for Energy {
        fn grad(&self, z: ArrayView1<f64>) -> Array1<f64> {
            self.energy_gradient(z).1
        }
        fn dim(&self) -> usize {
            self.n * self.m
        }
    }
    impl DifferentiableObjective<f64> for Energy {
        fn value_and_gradient(&self, z: ArrayView1<f64>) -> (f64, Array1<f64>) {
            self.energy_gradient(z)
        }
    }

    let dim = n * m;
    let energy = Energy {
        n,
        m,
        x0: x0.clone(),
        // Half of (1 - s) / s: the code's anchor term is `a d^2`, whose
        // gradient `2 a d` is then `((1 - s) / s) d`. A pinned voter's term
        // is constant and left at zero.
        anchor: pull
            .iter()
            .map(|s| if *s <= 0.0 { 0.0 } else { 0.5 * (1.0 - s) / s })
            .collect(),
        pair,
        pinned,
        // Logits are boxed to [-20, 20]. Two at opposite bounds are 40 apart,
        // and the smaller softmax share is e^{-40} / (1 + e^{-40}). Binary64
        // evaluates that as 4.248e-18, under EPSILON/2 = 2^{-53} and under
        // half an ulp at 1 (2^{-54}), so the complementary share rounds to 1.
        // A wider box buys no representable share.
        bounds: Bounds::new(
            Array1::from_elem(dim, -20.0),
            Array1::from_elem(dim, 20.0),
            0.0,
        ),
    };
    // Start at the ballots, each row summing to zero, which is the gauge the
    // softmax Jacobian kills (derive/sympy/constants.py). The chosen logit is
    // 4(m - 1)/m and the others are -4/m, so the chosen option and each other
    // are four apart: the log of their share ratio. Two options then put
    // 1/(1 + e^{-4}) = 0.982 on the ballot, and the softmax slope on that
    // share is of order e^{-4} = 0.018, a real first gradient. A start on the
    // box is forty apart and its slope is the 4.248e-18 share above, which is
    // not a direction the descent can follow.
    let mut z = Array1::<f64>::zeros(dim);
    let mf = m as f64;
    for i in 0..n {
        for k in 0..m {
            z[i * m + k] = if x0[i][k] > 0.5 {
                4.0 * (mf - 1.0) / mf
            } else {
                -4.0 / mf
            };
        }
    }
    // The quasi-Newton direction carries its own scale, so the first trial
    // step is one. rgmin opens each line search at half the step it last
    // accepted, and a search that can only shrink then collapses the step
    // geometrically; the Wolfe search can grow it again.
    // rgmin stops on `||g||_2 < gtol`. The largest gradient component is at
    // most that norm, so stopping at `bar` stops on a settled point.
    // A decrease of order `||g||^2` falls under the energy's rounding
    // `EPSILON (1 + |E|)` once `||g||` is under the square root. At `|E| = 0`
    // that root is `sqrt(EPSILON) = 2^{-26}`. The energy is not known until
    // the point is in hand, so `bar` is held up to this least floor, and the
    // settled test below applies the root to the energy it finds. A tighter
    // bar spends rounds after the point is as settled as a unit-scale energy
    // allows. `Opts::default().tol` sits just above `2^{-26}`, so the floor
    // does not move that tolerance.
    let bar = (tol * (n as f64).sqrt()).max(f64::EPSILON.sqrt());
    let control = rgmin::Control::default()
        .with_maxiter(max_iter.max(1))
        .with_gtol(bar)
        .with_istep(1.0)
        // rgmin shortens an accepted step to this Euclidean length. Four is
        // the gap the start uses, and a zero-sum row with that gap keeps
        // every logit in (-4, 4). One step can spend the gap on a single
        // logit, and it cannot carry that logit from the start onto a bound
        // at ±20, which is still more than 16 away.
        .with_maxmove(4.0);
    let report = rgmin::minimize_method(
        &energy,
        z.clone(),
        &control,
        // Ten correction pairs. Nocedal and Wright, Numerical Optimization,
        // 2nd ed., p. 177: modest L-BFGS memory, m between 3 and 20, is
        // satisfactory. Their table 7.1 (p. 179) shows the better count
        // depends on the problem, so ten is kept as a value in the range
        // rather than one fitted to these panels.
        rgmin::Method::lbfgs_with_memory(10),
        // c1 = 1e-4 and c2 = 0.9 are the Wolfe constants Nocedal and Wright
        // recommend for a Newton or quasi-Newton direction (2nd ed.,
        // pp. 33-34; the BFGS notes repeat the pair on p. 142). Forty is
        // the trial cap on rgmin's expand-and-zoom form of their algorithms
        // 3.5 and 3.6 (pp. 60-61), the same cap as rgmin's default line
        // search. The expand doubles a unit trial up to its own limit of
        // 64, six doublings, and returns at the first strong Wolfe point.
        rgmin::LineSearch::wolfe(1e-4, 0.9, 40),
    );
    // Settled is judged here, at the point returned: the largest component
    // of the energy's own gradient there, against the tolerance asked for,
    // scaled by the number of voters so a wide panel is not held to a
    // tighter bar per voter than a small one.
    let (coords, rounds) = match report {
        Ok(r) => (r.coords, r.steps),
        Err(_) => (z, 0),
    };
    let (value, grad) = energy.energy_gradient(coords.view());
    let residual = grad.iter().fold(0.0_f64, |m, g| m.max(g.abs()));
    // Settled at the tolerance asked, or at the floor floating point sets:
    // once the decrease a step could buy, of the order of the squared
    // gradient, is below the energy's own rounding, no line search can
    // accept a step, and the point is as settled as the arithmetic allows.
    let floor = (f64::EPSILON * (1.0 + value.abs())).sqrt();
    let settled = residual <= bar.max(floor);
    let x = energy.opinions(coords.view());
    let mut shares = vec![0.0; m];
    for row in &x {
        for (share, cell) in shares.iter_mut().zip(row) {
            *share += cell;
        }
    }
    let s: f64 = shares.iter().sum();
    if s > 0.0 {
        for share in &mut shares {
            *share /= s;
        }
    }
    let (polarization, disagreement) = spread(&x, &w);
    Outcome {
        options,
        shares,
        rounds,
        settled,
        residual,
        engine: "fj-energy".into(),
        polarization,
        disagreement,
        ..Outcome::default()
    }
    .sealed()
}

/// Same DeGroot iteration as `Seldon::DeGrootModel`, via the C API.
#[cfg(seldon_capi)]
pub fn settle_seldon(
    n_in: &[usize],
    neigh: &[usize],
    weight: &[f64],
    opinions: &mut [f64],
    tol: f64,
    max_iter: i32,
) -> Result<i32, i32> {
    extern "C" {
        fn seldon_degroot_settle(
            n: usize,
            n_in: *const usize,
            neigh: *const usize,
            weight: *const f64,
            opinions: *mut f64,
            tol: f64,
            max_iter: i32,
            rounds_out: *mut i32,
        ) -> i32;
    }
    let n = opinions.len();
    if n_in.len() != n {
        return Err(-1);
    }
    let mut rounds = 0i32;
    let rc = unsafe {
        seldon_degroot_settle(
            n,
            n_in.as_ptr(),
            neigh.as_ptr(),
            weight.as_ptr(),
            opinions.as_mut_ptr(),
            tol,
            max_iter,
            &mut rounds,
        )
    };
    if rc == 0 {
        Ok(rounds)
    } else {
        Err(rc)
    }
}

/// Nitzan and Paroush (doi:10.2307/2526438): the optimal weight of an
/// independent binary voter is the log odds of its accuracy. `floor`
/// keeps a voter off the certainties; the calibrated weights pass
/// [`record::TRUST_FLOOR`]. It is held in `[2^-53, 1/2]`. Below the unit
/// roundoff `1 - floor` can round to one, and the log odds are then
/// infinite. Above a half `[floor, 1 - floor]` is empty.
/// Negative when the voter is worse than chance.
#[must_use]
pub fn log_odds(accuracy: f64, floor: f64) -> f64 {
    let floor = if floor.is_finite() {
        floor.clamp(f64::EPSILON / 2.0, 0.5)
    } else {
        f64::EPSILON / 2.0
    };
    // A non-finite accuracy is not a certainty. Clamping `+inf` into
    // `1 - floor` used to hand that voter the largest finite log odds.
    let accuracy = if accuracy.is_finite() { accuracy } else { 0.5 };
    let p = accuracy.clamp(floor, 1.0 - floor);
    if p == 0.5 {
        0.0
    } else if p < 0.5 {
        rgsafemath_core::ln_certified(p) - rgsafemath_core::ln1p_certified(-p)
    } else {
        let q = 1.0 - p;
        -(rgsafemath_core::ln_certified(q) - rgsafemath_core::ln1p_certified(-q))
    }
}

/// One premise in a discursive dilemma: the share that voted yes, and the
/// majority of the yes/no ballots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PremiseVote {
    pub name: String,
    pub yes: f64,
    pub majority: String,
}

/// Premise-wise majority against the majority on the conclusion
/// (Pettit, doi:10.1111/0029-4624.35.s1.11; List and Pettit, Economics
/// and Philosophy 18, 2002). `premise_wise` is the conjunction: yes only
/// when every premise's majority is yes, no when any is no. `paradox` is
/// set when that conjunction and the conclusion are each a yes or a no
/// and they differ. A tie is not a majority, and it is not a paradox.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dilemma {
    pub premises: Vec<PremiseVote>,
    pub premise_wise: String,
    pub conclusion: String,
    pub conclusion_yes: f64,
    pub paradox: bool,
}

fn yes_share(ballots: &[Ballot]) -> (f64, f64) {
    let mut yes = 0.0;
    let mut no = 0.0;
    for b in ballots {
        match b.choice.to_ascii_lowercase().as_str() {
            "yes" => yes += 1.0,
            "no" => no += 1.0,
            _ => {}
        }
    }
    let n = yes + no;
    if n == 0.0 {
        (0.0, 0.0)
    } else {
        (yes / n, no / n)
    }
}

fn binary_majority(yes: f64, no: f64) -> &'static str {
    if (yes - no).abs() <= 1e-12 {
        "tie"
    } else if yes > no {
        "yes"
    } else {
        "no"
    }
}

/// The doctrinal paradox on binary premises whose conclusion is their
/// conjunction. Ballots that are neither `yes` nor `no` are ignored.
#[must_use]
pub fn discursive_dilemma(premises: &[(String, Vec<Ballot>)], conclusion: &[Ballot]) -> Dilemma {
    let premises: Vec<PremiseVote> = premises
        .iter()
        .map(|(name, ballots)| {
            let (yes, no) = yes_share(ballots);
            PremiseVote {
                name: name.clone(),
                yes,
                majority: binary_majority(yes, no).to_string(),
            }
        })
        .collect();
    let premise_wise = if premises.iter().any(|p| p.majority == "no") {
        "no"
    } else if premises.is_empty() || premises.iter().any(|p| p.majority == "tie") {
        "tie"
    } else {
        "yes"
    };
    let (cyes, cno) = yes_share(conclusion);
    let conclusion_m = binary_majority(cyes, cno);
    let paradox = matches!((premise_wise, conclusion_m), ("yes", "no") | ("no", "yes"));
    Dilemma {
        premises,
        premise_wise: premise_wise.to_string(),
        conclusion: conclusion_m.to_string(),
        conclusion_yes: cyes,
        paradox,
    }
}

/// Parse `{"premises":[{"name","ballots":[...]}], "conclusion":[...]}`
/// and run [`discursive_dilemma`].
///
/// # Errors
///
/// The text is not that object, or a ballot list is not ballots.
pub fn dilemma_from_json(raw: &str) -> Result<Dilemma, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("dilemma json: {e}"))?;
    let premises = v
        .get("premises")
        .and_then(|p| p.as_array())
        .ok_or("dilemma json: expected premises")?;
    let mut out = Vec::new();
    for row in premises {
        let name = row
            .get("name")
            .and_then(|n| n.as_str())
            .ok_or("dilemma json: a premise without name")?
            .to_string();
        let ballots = row
            .get("ballots")
            .ok_or("dilemma json: a premise without ballots")?;
        let ballots = ballots_from_json(&ballots.to_string())?;
        out.push((name, ballots));
    }
    let conclusion = v
        .get("conclusion")
        .ok_or("dilemma json: expected conclusion")?;
    let conclusion = ballots_from_json(&conclusion.to_string())?;
    Ok(discursive_dilemma(&out, &conclusion))
}

/// A fixed panel over `herdr`, `erlang-plugin` and `go-rewrite`. Seven
/// readings, each anchored, so a later change to the settle has to face
/// the same outcome.
#[must_use]
pub fn runtime_vote() -> Outcome {
    let ballots = [
        ("measurement", "herdr"),
        ("path", "herdr"),
        ("single-writer", "herdr"),
        ("harness", "herdr"),
        ("supervisor", "erlang-plugin"),
        ("panel", "erlang-plugin"),
        ("scheduler", "go-rewrite"),
    ]
    .into_iter()
    .map(|(agent, choice)| Ballot {
        agent: agent.into(),
        choice: choice.into(),
    })
    .collect::<Vec<_>>();
    let trust = [
        ("measurement", "single-writer", 1.0),
        ("measurement", "path", 0.4),
        ("measurement", "scheduler", 0.3),
        ("single-writer", "measurement", 1.0),
        ("path", "measurement", 0.8),
        ("path", "harness", 0.5),
        ("harness", "path", 0.6),
        ("harness", "supervisor", 0.7),
        ("harness", "scheduler", 0.2),
        ("supervisor", "panel", 0.8),
        ("supervisor", "harness", 0.6),
        ("panel", "supervisor", 1.0),
        ("panel", "harness", 0.5),
        ("scheduler", "measurement", 0.9),
        ("scheduler", "supervisor", 0.4),
    ]
    .into_iter()
    .map(|(from, to, weight)| (from.to_string(), to.to_string(), weight))
    .collect::<Vec<_>>();
    let anchors = [
        ("measurement", 0.2),
        ("path", 0.35),
        ("single-writer", 0.25),
        ("harness", 0.45),
        ("supervisor", 0.3),
        ("panel", 0.4),
        ("scheduler", 0.35),
    ]
    .into_iter()
    .map(|(agent, s)| (agent.to_string(), s))
    .collect();
    settle_anchored(&ballots, &trust, 0.5, 1.0, &anchors, 200, 1e-12)
}

#[cfg(test)]
mod tests {
    fn ballot(agent: &str, choice: &str) -> Ballot {
        Ballot {
            agent: agent.into(),
            choice: choice.into(),
        }
    }

    /// One voter, one unit of mass: a dump that names a voter with two
    /// choices is refused, and a caller that hands the library two ballots
    /// for one voter splits that voter's unit instead of doubling it.
    #[test]
    fn a_second_ballot_adds_no_weight() {
        let err = ballots_from_json(
            r#"[{"agent":"a","choice":"x"},{"agent":"a","choice":"y"},{"agent":"b","choice":"y"}]"#,
        )
        .unwrap_err();
        assert!(err.contains("a voted twice"), "{err}");
        let same = ballots_from_json(
            r#"[{"agent":" a ","choice":"x "},{"agent":"a","choice":"x"},{"agent":"b","choice":"y"}]"#,
        )
        .unwrap();
        assert_eq!(same.len(), 2);
        assert!(ballots_from_json(r#"[{"agent":" ","choice":"x"}]"#).is_err());
        assert!(ballots_from_json(r#"[{"agent":"a","choice":""}]"#).is_err());

        let stuffed = [ballot("a", "x"), ballot("a", "y"), ballot("b", "y")];
        let out = settle_with(&stuffed, &[], &Opts::default());
        let y = out.options.iter().position(|o| o == "y").unwrap();
        assert!((out.shares[y] - 0.75).abs() < 1e-9, "{:?}", out.shares);
        let bounded = settle_bounded(&stuffed, 2.0, &BTreeMap::new(), 200, 1e-9);
        assert!(
            (bounded.shares[y] - 0.75).abs() < 1e-9,
            "{:?}",
            bounded.shares
        );
    }

    /// A negative or infinite weight is refused on parse and listens to
    /// nobody in the library, so every row stays stochastic and every share
    /// stays in [0, 1].
    #[test]
    fn a_negative_weight_cannot_push_a_share_outside_the_simplex() {
        assert!(trust_from_json(r#"[{"from":"a","to":"b","weight":-0.2}]"#).is_err());
        assert!(trust_from_json(r#"[["a","b",-1]]"#).is_err());
        let ballots = [ballot("a", "x"), ballot("b", "y"), ballot("c", "y")];
        let rows = vec![("a".to_string(), "b".to_string(), 1.0)];
        let opts = Opts {
            self_trust: SelfTrust::Constant(-0.9),
            ..Opts::default()
        };
        let out = settle_with(&ballots, &rows, &opts);
        assert!(
            out.shares.iter().all(|s| (0.0..=1.0).contains(s)),
            "{:?}",
            out.shares
        );
        let neg = vec![("a".to_string(), "b".to_string(), -0.2)];
        let out = settle_with(&ballots, &neg, &Opts::default());
        assert!(
            out.shares.iter().all(|s| (0.0..=1.0).contains(s)),
            "{:?}",
            out.shares
        );
        for row in influence_matrix(&["a".into(), "b".into()], &neg, -3.0) {
            assert!(row.iter().all(|w| *w >= 0.0), "{row:?}");
            assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        }
    }

    /// Bounded confidence reports the margin and the tie as the other
    /// engines do: an even split is a tie, not a lead of zero.
    #[test]
    fn bounded_confidence_reports_a_tie() {
        let even = [ballot("a", "x"), ballot("b", "y")];
        let out = settle_bounded(&even, 0.5, &BTreeMap::new(), 200, 1e-9);
        assert!(out.tie && out.margin.abs() < 1e-12, "{out:?}");
        let lead = [ballot("a", "x"), ballot("b", "x"), ballot("c", "y")];
        let out = settle_bounded(&lead, 0.5, &BTreeMap::new(), 200, 1e-9);
        assert!(!out.tie && out.margin > 0.3, "{out:?}");
    }

    #[test]
    fn the_energy_settle_agrees_with_the_iteration_on_symmetric_rows() {
        let ballots = vec![
            Ballot {
                agent: "a".into(),
                choice: "ship".into(),
            },
            Ballot {
                agent: "b".into(),
                choice: "ship".into(),
            },
            Ballot {
                agent: "c".into(),
                choice: "hold".into(),
            },
        ];
        // Symmetric rows: every pair weighs each other alike.
        let rows: Vec<(String, String, f64)> = [
            ("a", "b", 0.5),
            ("b", "a", 0.5),
            ("a", "c", 0.5),
            ("c", "a", 0.5),
            ("b", "c", 0.5),
            ("c", "b", 0.5),
        ]
        .iter()
        .map(|(f, t, w)| ((*f).to_string(), (*t).to_string(), *w))
        .collect();
        let anchors = std::collections::BTreeMap::new();
        let iterated = settle_anchored(&ballots, &rows, 0.5, 0.7, &anchors, 500, 1e-10);
        let energy = settle_energy(&ballots, &rows, 0.5, 0.7, &anchors, 500, 1e-8);
        assert_eq!(energy.engine, "fj-energy");
        assert!(energy.settled, "{energy:?}");
        for (a, b) in iterated.shares.iter().zip(&energy.shares) {
            assert!((a - b).abs() < 1e-5, "{iterated:?} vs {energy:?}");
        }
        // Unequal anchors, the case a persona on the ballot makes: the
        // energy's minimum is the closed-form fixed point, not near it.
        for held in [
            [0.5, 0.5, 0.2],
            [0.9, 0.3, 0.6],
            [1.0, 0.5, 0.1],
            [0.5, 1.0, 0.0],
        ] {
            let anchors: std::collections::BTreeMap<String, f64> = ["a", "b", "c"]
                .iter()
                .zip(held)
                .map(|(a, s)| ((*a).to_string(), s))
                .collect();
            let opts = Opts {
                self_trust: SelfTrust::Constant(0.5),
                susceptibility: 1.0,
                anchors: anchors.clone(),
                ..Opts::default()
            };
            let exact = settle_exact(&ballots, &rows, &opts);
            let energy = settle_energy(&ballots, &rows, 0.5, 1.0, &anchors, 500, 1e-10);
            assert!(energy.settled, "{held:?}: {energy:?}");
            for (a, b) in exact.shares.iter().zip(&energy.shares) {
                assert!((a - b).abs() < 1e-5, "{held:?}: {exact:?} vs {energy:?}");
            }
        }
        // A voter anchored at zero does not move: the energy holds it.
        let mut stubborn = std::collections::BTreeMap::new();
        stubborn.insert("c".to_string(), 0.0);
        let held = settle_energy(&ballots, &rows, 0.5, 1.0, &stubborn, 500, 1e-8);
        let hold = held.options.iter().position(|o| o == "hold").unwrap();
        assert!(held.shares[hold] > 0.3, "{held:?}");
    }

    /// With nobody anchored the energy has no anchor term and every
    /// consensus is a minimum. It used to return wherever L-BFGS stopped:
    /// 0.639 for an option two of four voters chose. It now says it did
    /// not settle and gives the plain tally.
    #[test]
    fn the_energy_with_no_anchor_does_not_claim_a_settle() {
        let ballots: Vec<Ballot> = [("a", "x"), ("b", "x"), ("c", "y"), ("d", "z")]
            .iter()
            .map(|(a, c)| Ballot {
                agent: (*a).into(),
                choice: (*c).into(),
            })
            .collect();
        let out = settle_energy(
            &ballots,
            &[],
            0.5,
            1.0,
            &std::collections::BTreeMap::new(),
            500,
            1e-8,
        );
        assert!(!out.settled, "{out:?}");
        assert_eq!(out.options, ["x", "y", "z"]);
        for (a, b) in out.shares.iter().zip([0.5, 0.25, 0.25]) {
            assert!((a - b).abs() < 1e-12, "{out:?}");
        }
    }

    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn highams_gamma_is_the_dot_product_bound() {
        for n in [1_usize, 2, 8, 32] {
            let k = n + 2;
            let ku = k as f64 * f64::EPSILON / 2.0;
            let expect = ku / (1.0 - ku);
            assert!(
                (gamma(k) - expect).abs() <= f64::EPSILON,
                "gamma({k}) {} vs {expect}",
                gamma(k)
            );
        }
    }

    #[test]
    fn a_tie_is_a_margin_within_twice_the_residual_and_four_ulps_a_voter() {
        let ballots = vec![
            Ballot {
                agent: "a".into(),
                choice: "ship".into(),
            },
            Ballot {
                agent: "b".into(),
                choice: "hold".into(),
            },
        ];
        let rows = vec![
            ("a".to_string(), "b".to_string(), 1.0),
            ("b".to_string(), "a".to_string(), 1.0),
        ];
        let out = settle_anchored(&ballots, &rows, 0.5, 0.5, &BTreeMap::new(), 200, 1e-12);
        let open = 2.0 * out.residual + 4.0 * out.agents.len() as f64 * f64::EPSILON;
        assert_eq!(out.tie, out.margin <= open, "{out:?}");
    }

    #[test]
    fn two_agents_who_listen_meet_in_the_middle() {
        let ballots = vec![
            Ballot {
                agent: "a".into(),
                choice: "ship".into(),
            },
            Ballot {
                agent: "b".into(),
                choice: "hold".into(),
            },
        ];
        let trust = vec![("a".into(), "b".into(), 1.0), ("b".into(), "a".into(), 1.0)];
        let out = settle(&ballots, &trust, 0.5, 1.0, 200, 1e-9);
        assert!(
            out.converged && out.tie && !out.settled,
            "a 1-1 split converges and decides nothing: {out:?}"
        );
        assert_eq!(out.engine, "degroot-fj");
        assert!((out.shares[0] - 0.5).abs() < 1e-6);
        assert!((out.shares[1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn anchored_agents_stay_on_their_ballots() {
        let ballots = vec![
            Ballot {
                agent: "a".into(),
                choice: "ship".into(),
            },
            Ballot {
                agent: "b".into(),
                choice: "hold".into(),
            },
        ];
        let trust = vec![("a".into(), "b".into(), 1.0), ("b".into(), "a".into(), 1.0)];
        let out = settle(&ballots, &trust, 0.5, 0.0, 200, 1e-9);
        assert!(out.converged && out.tie && !out.settled, "{out:?}");
        assert_eq!(out.engine, "degroot-fj");
        assert_eq!(out.rounds, 1);
        assert!((out.shares[0] - 0.5).abs() < 1e-12);
        assert!((out.shares[1] - 0.5).abs() < 1e-12);
    }

    #[test]
    fn ballots_from_vote_json_shapes() {
        let a =
            ballots_from_json(r#"[{"agent":"a","choice":"ship"},{"agent":"b","choice":"hold"}]"#)
                .unwrap();
        assert_eq!(a.len(), 2);
        let b = ballots_from_json(r#"{"ballots":[{"agent":"a","choice":"ship"}]}"#).unwrap();
        assert_eq!(b[0].agent, "a");
        let c = ballots_from_json(r#"{"agents":[{"agent":"a","voted":"ship"}]}"#).unwrap();
        assert_eq!(c[0].choice, "ship");
    }

    /// The anchored voter keeps more of its ballot than the movable one under
    /// the same rows.
    #[test]
    fn an_anchor_holds_a_voter_to_its_ballot() {
        let ballots = vec![
            Ballot {
                agent: "a".into(),
                choice: "ship".into(),
            },
            Ballot {
                agent: "b".into(),
                choice: "hold".into(),
            },
            Ballot {
                agent: "c".into(),
                choice: "hold".into(),
            },
        ];
        let trust = vec![
            ("a".into(), "b".into(), 1.0),
            ("a".into(), "c".into(), 1.0),
            ("b".into(), "a".into(), 1.0),
            ("c".into(), "a".into(), 1.0),
        ];
        let loose = settle(&ballots, &trust, 0.5, 1.0, 200, 1e-9);
        let mut anchors = std::collections::BTreeMap::new();
        anchors.insert("a".to_string(), 0.1);
        let firm = settle_anchored(&ballots, &trust, 0.5, 1.0, &anchors, 200, 1e-9);
        let ship = |o: &Outcome| o.shares[o.options.iter().position(|x| x == "ship").unwrap()];
        assert!(
            ship(&firm) > ship(&loose),
            "{:?} vs {:?}",
            firm.shares,
            loose.shares
        );
        assert!(anchors_from_json(r#"{"a": 0.2}"#).unwrap()["a"] - 0.2 < 1e-12);
        assert!(anchors_from_json(r#"{"a": 1.5}"#).is_err());
        assert!(anchors_from_json("[]").is_err());
    }

    /// With no rows every voter listens to everyone equally, so a 2 to 1
    /// vote settles on the majority as a shared position rather than a
    /// frozen count, and a voter that has rows keeps them.
    #[test]
    fn a_voter_with_no_row_listens_to_everyone() {
        let agents = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let w = influence_matrix(&agents, &[], 0.5);
        for row in &w {
            assert!(
                row.iter().all(|x| (*x - 1.0 / 3.0).abs() < 1e-12),
                "{row:?}"
            );
        }
        let rows = vec![("a".to_string(), "b".to_string(), 1.0)];
        let w = influence_matrix(&agents, &rows, 0.5);
        assert!(
            (w[0][0] - 1.0 / 3.0).abs() < 1e-12 && (w[0][1] - 2.0 / 3.0).abs() < 1e-12,
            "{:?}",
            w[0]
        );
        assert!(w[1].iter().all(|x| (*x - 1.0 / 3.0).abs() < 1e-12));
        let ballots: Vec<Ballot> = [("a", "ship"), ("b", "ship"), ("c", "hold")]
            .iter()
            .map(|(agent, choice)| Ballot {
                agent: agent.to_string(),
                choice: choice.to_string(),
            })
            .collect();
        let out = settle(&ballots, &[], 0.5, 1.0, 200, 1e-9);
        assert!(out.settled);
        // A count is everyone listening to itself alone: nobody moves.
        let own: Vec<(String, String, f64)> = ["a", "b", "c"]
            .iter()
            .map(|a| (a.to_string(), a.to_string(), 1.0))
            .collect();
        let count = settle(&ballots, &own, 0.5, 1.0, 200, 1e-9);
        assert!(count.polarization > 0.5, "{}", count.polarization);
        assert!((out.shares[1] - 2.0 / 3.0).abs() < 1e-6, "{:?}", out.shares);
        assert!(
            out.polarization < 1e-9,
            "everyone met in the middle: {}",
            out.polarization
        );
    }

    /// The contraction bound is the largest susceptibility, and the round
    /// count it predicts covers an anchored settle: the derivation page
    /// carries the symbolic closed form this bound comes from.
    #[test]
    fn the_contraction_bound_covers_an_anchored_settle() {
        let agents: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        let mut anchors = std::collections::BTreeMap::new();
        anchors.insert("a".to_string(), 0.1);
        let bound = fj_contraction_bound(&agents, 0.5, &anchors);
        assert!((bound - 0.5).abs() < 1e-12, "{bound}");
        let all_loose = fj_contraction_bound(&agents, 1.0, &std::collections::BTreeMap::new());
        assert!((all_loose - 1.0).abs() < 1e-12, "{all_loose}");
        assert_eq!(fj_rounds_to_tol(1.0, 1e-9), None);
        assert_eq!(fj_rounds_to_tol(0.5, 1.0), None);
        let ballots: Vec<Ballot> = [("a", "ship"), ("b", "ship"), ("c", "hold")]
            .iter()
            .map(|(agent, choice)| Ballot {
                agent: agent.to_string(),
                choice: choice.to_string(),
            })
            .collect();
        let trust = vec![
            ("a".into(), "b".into(), 1.0),
            ("b".into(), "a".into(), 1.0),
            ("c".into(), "a".into(), 1.0),
        ];
        let tol = 1e-9;
        let predicted = fj_rounds_to_tol(bound, tol).unwrap();
        let out = settle_anchored(&ballots, &trust, 0.5, 0.5, &anchors, 500, tol);
        assert!(out.settled);
        assert!(out.rounds <= predicted, "{} vs {predicted}", out.rounds);
    }

    /// A minority that knows the majority is wrong predicts that majority
    /// and votes against it; the rule reads the minority.
    #[test]
    fn the_surprisingly_popular_answer_is_the_informed_minority() {
        let ballots: Vec<Ballot> = [
            ("a", "yes"),
            ("b", "yes"),
            ("c", "yes"),
            ("d", "no"),
            ("e", "no"),
        ]
        .iter()
        .map(|(agent, choice)| Ballot {
            agent: agent.to_string(),
            choice: choice.to_string(),
        })
        .collect();
        // Everyone expects yes to win big; it wins by less than expected.
        let predictions = predictions_from_json(
            r#"[{"agent":"a","expect":{"yes":0.9,"no":0.1}},{"agent":"b","expect":"yes"},
                {"agent":"d","expect":{"yes":0.8,"no":0.2}},{"agent":"e","expect":{"yes":0.7,"no":0.3}}]"#,
        )
        .unwrap();
        let s = surprisingly_popular(&ballots, &predictions);
        assert_eq!(s.options, ["no", "yes"]);
        assert!((s.actual[1] - 0.6).abs() < 1e-9);
        assert!(s.predicted[1] > 0.8, "{:?}", s.predicted);
        assert_eq!(s.answer.as_deref(), Some("no"), "{s:?}");
        assert!(!s.tie, "{s:?}");
        assert_eq!(s.predictors, 4);
        assert!(s.ignored.is_empty(), "{:?}", s.ignored);
        let none = surprisingly_popular(&ballots, &predictions[..1]);
        assert_eq!(none.answer, None, "one predictor says nothing");
        assert!(none.ignored.is_empty(), "{:?}", none.ignored);
    }

    /// The mean is one distribution per voter. A negative share, the row it
    /// replaces, and a forecast from someone who cast no ballot are named
    /// and left out.
    #[test]
    fn a_negative_share_a_recast_and_a_non_voter_are_named() {
        let ballots =
            ballots_from_json(r#"[{"agent":"a","choice":"x"},{"agent":"b","choice":"y"}]"#)
                .unwrap();
        let predictions = predictions_from_json(
            r#"[{"agent":"a","expect":{"x":-5,"y":6}},{"agent":"a","expect":"y"},{"agent":"zed","expect":"y"}]"#,
        )
        .unwrap();
        let s = surprisingly_popular(&ballots, &predictions);
        assert_eq!(s.predictors, 1);
        assert_eq!(s.answer, None, "one voter predicted");
        assert_eq!(s.options, ["x", "y"]);
        assert!(
            s.predicted.iter().all(|p| (0.0..=1.0).contains(p)),
            "{:?}",
            s.predicted
        );
        assert_eq!(s.predicted.iter().sum::<f64>(), 1.0);
        // a's last word is a point mass on y, and that is the whole mean.
        // 0 and 1 are the shares of that one row, which are exact in binary64.
        assert_eq!(s.predicted, [0.0, 1.0]);
        assert_eq!(
            s.ignored,
            [
                "a: a share is negative",
                "a: replaced by a later prediction",
                "zed: cast no ballot",
            ]
        );
    }

    /// A voter's last row is the one that counts, and only when it is a
    /// distribution. An earlier good row does not fill in for a last row
    /// that sums to zero, a share that is not a number is named, and a
    /// blank name is named.
    #[test]
    fn the_last_row_counts_only_when_it_is_a_distribution() {
        let ballots = vec![ballot("a", "x"), ballot("b", "y")];
        let predictions = predictions_from_json(
            r#"[
                {"agent":" ","expect":"x"},
                {"agent":" a ","expect":{"x":1}},
                {"agent":"a","expect":{"x":0,"y":0}},
                {"agent":"b","expect":{"y":"many"}},
                {"agent":"b","expect":{"x":0.25,"y":0.75}}
            ]"#,
        )
        .unwrap();
        let s = surprisingly_popular(&ballots, &predictions);
        assert_eq!(s.predictors, 1);
        assert_eq!(
            s.ignored,
            [
                "a row has a blank agent",
                "a: replaced by a later prediction",
                "a: shares sum to zero",
                "b: a share is not a finite number",
                "b: replaced by a later prediction",
            ]
        );
        // b's last row is already a distribution, so the mean is that row.
        assert_eq!(s.predicted, [0.25, 0.75]);
    }

    /// Two options with the same surprise are a tie. Renaming them does
    /// not change the call: the answer was the spelling, and a tie names
    /// none.
    #[test]
    fn an_even_surprise_is_a_tie() {
        let panel = |left: &str, right: &str| {
            let ballots = vec![ballot("a", left), ballot("b", right)];
            let raw = format!(
                r#"[{{"agent":"a","expect":"{left}"}},{{"agent":"b","expect":"{right}"}}]"#
            );
            surprisingly_popular(&ballots, &predictions_from_json(&raw).unwrap())
        };
        let xy = panel("x", "y");
        assert!(xy.tie, "{xy:?}");
        assert_eq!(xy.answer, None, "{xy:?}");
        assert!(xy.margin.abs() < 1e-12, "{xy:?}");
        assert!(xy.actual.iter().all(|s| (*s - 0.5).abs() < 1e-12), "{xy:?}");
        let renamed = panel("z", "y");
        assert_eq!(renamed.tie, xy.tie, "{renamed:?}");
        assert_eq!(renamed.answer, xy.answer, "{renamed:?}");
    }

    /// Standing flows to whom the trusted trust; a voter nobody weighs keeps
    /// the pre-trust floor and the vector sums to one.
    #[test]
    fn eigentrust_stands_the_trusted_high() {
        let agents: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        let rows = vec![
            ("a".to_string(), "b".to_string(), 1.0),
            ("c".to_string(), "b".to_string(), 1.0),
            ("b".to_string(), "a".to_string(), 0.5),
            ("b".to_string(), "c".to_string(), 0.5),
        ];
        let t = eigentrust(&agents, &rows, 0.15, 200, 1e-12);
        assert!((t.iter().sum::<f64>() - 1.0).abs() < 1e-9);
        assert!(t[1] > t[0] && t[1] > t[2], "{t:?}");
        assert!((t[0] - t[2]).abs() < 1e-9, "a and c are symmetric: {t:?}");
        let flat = eigentrust(&agents, &[], 0.15, 200, 1e-12);
        assert!(
            flat.iter().all(|x| (x - 1.0 / 3.0).abs() < 1e-9),
            "{flat:?}"
        );
    }

    /// Two blocs outside each other's confidence bound stay two clusters;
    /// with a wide bound they meet in the middle.
    #[test]
    fn bounded_confidence_keeps_far_blocs_apart() {
        let ballots: Vec<Ballot> = ["a", "b", "c", "d"]
            .iter()
            .enumerate()
            .map(|(i, a)| Ballot {
                agent: a.to_string(),
                choice: if i < 2 { "ship".into() } else { "hold".into() },
            })
            .collect();
        let narrow = settle_bounded(&ballots, 0.5, &std::collections::BTreeMap::new(), 100, 1e-9);
        assert!((narrow.shares[0] - 0.5).abs() < 1e-9, "{:?}", narrow.shares);
        assert!(narrow.polarization > 0.9, "{}", narrow.polarization);
        let wide = settle_bounded(&ballots, 2.0, &std::collections::BTreeMap::new(), 100, 1e-9);
        assert!(wide.polarization < 1e-6, "{}", wide.polarization);
        assert!(wide.converged && wide.tie && !wide.settled, "{wide:?}");
    }

    /// The voter that agrees with the hidden majority on every item is
    /// estimated more reliable than the one that flips a coin.
    #[test]
    fn dawid_skene_finds_the_reliable_voter() {
        let mut items = Vec::new();
        for i in 0..40 {
            let truth = if i % 2 == 0 { "x" } else { "y" };
            let noisy = if i % 3 == 0 {
                if truth == "x" {
                    "y"
                } else {
                    "x"
                }
            } else {
                truth
            };
            let coin = if i % 2 == 0 {
                "y"
            } else if i % 4 == 1 {
                "x"
            } else {
                "y"
            };
            items.push(vec![
                ("steady".to_string(), truth.to_string()),
                ("noisy".to_string(), noisy.to_string()),
                ("coin".to_string(), coin.to_string()),
            ]);
        }
        let acc = dawid_skene(&items, 20);
        assert!(acc["steady"] > acc["noisy"], "{acc:?}");
        assert!(acc["noisy"] > acc["coin"], "{acc:?}");
        assert!(acc["steady"] > 0.9, "{acc:?}");
    }

    /// Everyone agrees, so the majority start is already the fixed point.
    /// One E-M round does not move it, and the accuracy the correlation
    /// reading scores each voter with is that same number. A voter the
    /// estimate does not contain scores as the empty-record prior.
    #[test]
    fn a_unanimous_panel_has_the_accuracy_both_readers_use() {
        let items = vec![
            vec![("a".into(), "x".into()), ("b".into(), "x".into())],
            vec![("a".into(), "y".into()), ("b".into(), "y".into())],
        ];
        let (acc, ran) = dawid_skene_with_rounds(&items, 20);
        assert_eq!(ran, 1, "the majority start does not move");
        assert_eq!(acc["a"], acc["b"]);
        assert!((acc["a"] - 0.75).abs() < 1e-12, "{acc:?}");
        assert_eq!(voter_accuracy(&acc, "a"), acc["a"]);
        assert_eq!(voter_accuracy(&acc, "b"), acc["b"]);
        assert_eq!(voter_accuracy(&acc, "absent"), UNSEEN_ACCURACY);
        let (one, ran_one) = dawid_skene_with_rounds(&items, 0);
        assert_eq!(ran_one, 1);
        assert_eq!(one, acc);
    }

    /// The exact solver against fixed points SymPy solved in rationals
    /// (derive/sympy/golden.py): P, the social power and the shares.
    #[test]
    fn the_exact_settle_matches_the_rational_fixed_points() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../derive/golden/fj.json")).unwrap();
        let num = |v: &serde_json::Value| -> f64 {
            let t = v.as_str().unwrap();
            match t.split_once('/') {
                Some((a, b)) => a.parse::<f64>().unwrap() / b.parse::<f64>().unwrap(),
                None => t.parse().unwrap(),
            }
        };
        for case in cases.as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let agents: Vec<String> = case["agents"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap().to_string())
                .collect();
            let rows: Vec<(String, String, f64)> = case["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    (
                        r[0].as_str().unwrap().to_string(),
                        r[1].as_str().unwrap().to_string(),
                        num(&r[2]),
                    )
                })
                .collect();
            let fallback = num(&case["fallback"]);
            let self_trust = if case["self_trust"] == "earned" {
                SelfTrust::Earned(fallback)
            } else {
                SelfTrust::Constant(fallback)
            };
            let s: Vec<f64> = case["s"].as_array().unwrap().iter().map(num).collect();
            let w = influence_matrix_with(&agents, &rows, self_trust, &BTreeMap::new());
            let p = exact::fixed_point(&w, &s).unwrap();
            for (i, row) in case["p"].as_array().unwrap().iter().enumerate() {
                for (j, v) in row.as_array().unwrap().iter().enumerate() {
                    assert!((p[i][j] - num(v)).abs() < 1e-12, "{name}: P[{i}][{j}]");
                }
            }
            let ballots: Vec<Ballot> = case["ballots"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(a, c)| Ballot {
                    agent: a.clone(),
                    choice: c.as_str().unwrap().to_string(),
                })
                .collect();
            let anchors: BTreeMap<String, f64> =
                agents.iter().cloned().zip(s.iter().copied()).collect();
            let opts = Opts {
                self_trust,
                anchors,
                ..Opts::default()
            };
            let out = settle_exact(&ballots, &rows, &opts);
            assert_eq!(out.engine, "fj-exact");
            assert!(out.residual < 1e-12, "{name}: {}", out.residual);
            for (k, o) in out.options.iter().enumerate() {
                let want = num(&case["shares"][o]);
                assert!((out.shares[k] - want).abs() < 1e-12, "{name}: share of {o}");
            }
            for (i, c) in case["influence"].as_array().unwrap().iter().enumerate() {
                assert!((out.influence[i] - num(c)).abs() < 1e-12, "{name}: c[{i}]");
            }
            // The iteration lands on the same shares, within 2e-9, twice its
            // tolerance.
            let iterated = settle_with(
                &ballots,
                &rows,
                &Opts {
                    max_iter: 5000,
                    ..opts.clone()
                },
            );
            assert!(iterated.settled, "{name}: {iterated:?}");
            for (a, b) in iterated.shares.iter().zip(&out.shares) {
                assert!((a - b).abs() <= 2e-9, "{name}: {a} vs {b}");
            }
        }
    }

    /// Learned rows, one weight per voter. Earned self-trust makes the
    /// settle the weighted vote with those weights; a constant self-weight
    /// compresses them to w (S + sw - w).
    #[test]
    fn earned_self_trust_makes_learned_rows_the_weighted_vote() {
        let w = [("a", 1.0), ("b", 0.6), ("c", 0.2)];
        let mut rows = Vec::new();
        for (from, _) in &w {
            for (to, x) in &w {
                if from != to {
                    rows.push((from.to_string(), to.to_string(), *x));
                }
            }
        }
        let ballots: Vec<Ballot> = [("a", "ship"), ("b", "hold"), ("c", "hold")]
            .iter()
            .map(|(a, c)| Ballot {
                agent: a.to_string(),
                choice: c.to_string(),
            })
            .collect();
        let s_total: f64 = w.iter().map(|x| x.1).sum();
        let earned = settle_exact(
            &ballots,
            &rows,
            &Opts {
                self_trust: SelfTrust::Earned(0.5),
                ..Opts::default()
            },
        );
        for (i, (_, x)) in w.iter().enumerate() {
            assert!(
                (earned.influence[i] - x / s_total).abs() < 1e-12,
                "{earned:?}"
            );
        }
        // a's weight of 1.0 beats b and c's 0.8 together, so ship takes
        // 1 / 1.8 of the vote.
        let ship = earned.options.iter().position(|o| o == "ship").unwrap();
        assert!((earned.shares[ship] - 1.0 / 1.8).abs() < 1e-12);
        let constant = settle_exact(&ballots, &rows, &Opts::default());
        let compressed: Vec<f64> = w.iter().map(|(_, x)| x * (s_total + 0.5 - x)).collect();
        let z: f64 = compressed.iter().sum();
        for (i, c) in compressed.iter().enumerate() {
            assert!(
                (constant.influence[i] - c / z).abs() < 1e-12,
                "{constant:?}"
            );
        }
        assert!(
            constant.shares[ship] < earned.shares[ship],
            "the constant self-weight hands b and c more than their rows say"
        );
    }

    /// With every voter at susceptibility 0.95, the iteration stops on
    /// Banach's bound. The bound holds: the reported residual is no smaller
    /// than the gap between its shares and the closed form's.
    #[test]
    fn the_residual_bounds_the_gap_in_shares() {
        let ballots: Vec<Ballot> = [("a", "x"), ("b", "y"), ("c", "y"), ("d", "x")]
            .iter()
            .map(|(a, c)| Ballot {
                agent: a.to_string(),
                choice: c.to_string(),
            })
            .collect();
        let rows: Vec<(String, String, f64)> = [
            ("a", "b", 0.9),
            ("b", "c", 0.4),
            ("c", "a", 0.7),
            ("d", "a", 0.2),
            ("d", "c", 0.8),
        ]
        .iter()
        .map(|(f, t, x)| (f.to_string(), t.to_string(), *x))
        .collect();
        for tol in [1e-3, 1e-6, 1e-9] {
            let opts = Opts {
                susceptibility: 0.95,
                tol,
                max_iter: 10_000,
                ..Opts::default()
            };
            let it = settle_with(&ballots, &rows, &opts);
            let ex = settle_exact(&ballots, &rows, &opts);
            assert!(it.settled && it.residual < tol, "{it:?}");
            let true_gap = it
                .shares
                .iter()
                .zip(&ex.shares)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f64::max);
            assert!(
                true_gap <= it.residual + 1e-15,
                "tol {tol}: {true_gap} > {}",
                it.residual
            );
        }
    }

    /// A panel with susceptibility 0.95 contracts faster than its bound
    /// says: opinions are within the default tolerance of the fixed point
    /// from round 30, but the bound, at `q / (1 - q) = 19` times the step,
    /// gets there only at round 36. A run stopped at 33 settles on the
    /// distance to the closed form, with no note.
    #[test]
    fn a_stiff_panel_settles_on_the_measured_distance() {
        let ballots: Vec<Ballot> = [("a", "x"), ("b", "y"), ("c", "y")]
            .iter()
            .map(|(a, c)| Ballot {
                agent: a.to_string(),
                choice: c.to_string(),
            })
            .collect();
        let rows: Vec<(String, String, f64)> = [("a", "b", 1.0), ("b", "c", 1.0), ("c", "a", 1.0)]
            .iter()
            .map(|(f, t, x)| (f.to_string(), t.to_string(), *x))
            .collect();
        let opts = Opts {
            susceptibility: 0.95,
            max_iter: 33,
            ..Opts::default()
        };
        let it = settle_with(&ballots, &rows, &opts);
        assert_eq!(it.rounds, 33, "{it:?}");
        assert!(it.settled && it.residual < opts.tol, "{it:?}");
        assert_eq!(it.note, None, "{it:?}");
        let ex = settle_exact(&ballots, &rows, &opts);
        for (a, b) in it.shares.iter().zip(&ex.shares) {
            assert!((a - b).abs() < opts.tol);
        }
    }

    /// Two even blocs that hear each other alike end level: the settle says
    /// it cannot order them rather than naming the first option.
    #[test]
    fn an_even_split_is_a_tie_and_a_clear_one_is_not() {
        let even: Vec<Ballot> = [("a", "x"), ("b", "x"), ("c", "y"), ("d", "y")]
            .iter()
            .map(|(a, c)| Ballot {
                agent: a.to_string(),
                choice: c.to_string(),
            })
            .collect();
        let out = settle_with(&even, &[], &Opts::default());
        assert!(out.tie, "{out:?}");
        let clear: Vec<Ballot> = [("a", "x"), ("b", "x"), ("c", "x"), ("d", "y")]
            .iter()
            .map(|(a, c)| Ballot {
                agent: a.to_string(),
                choice: c.to_string(),
            })
            .collect();
        let out = settle_with(&clear, &[], &Opts::default());
        assert!(!out.tie && (out.margin - 0.5).abs() < 1e-9, "{out:?}");
    }

    /// Three clones of one judge outvote two independent voters on a count.
    /// A correlation reading gives three exact clones a third each, so they
    /// count as one voice and the independents carry the settle.
    #[test]
    fn a_discount_counts_correlated_clones_once() {
        let ballots: Vec<Ballot> = [
            ("clone1", "wrong"),
            ("clone2", "wrong"),
            ("clone3", "wrong"),
            ("solo1", "right"),
            ("solo2", "right"),
        ]
        .iter()
        .map(|(a, c)| Ballot {
            agent: a.to_string(),
            choice: c.to_string(),
        })
        .collect();
        let count = settle_exact(&ballots, &[], &Opts::default());
        let wrong = count.options.iter().position(|o| o == "wrong").unwrap();
        assert!(count.shares[wrong] > 0.5);
        let discount: BTreeMap<String, f64> = ["clone1", "clone2", "clone3"]
            .iter()
            .map(|a| (a.to_string(), 1.0 / 3.0))
            .collect();
        let fair = settle_exact(
            &ballots,
            &[],
            &Opts {
                discount,
                ..Opts::default()
            },
        );
        assert!((fair.shares[wrong] - 1.0 / 3.0).abs() < 1e-12, "{fair:?}");
        let bloc: f64 = fair.influence[..3].iter().sum();
        assert!((bloc - fair.influence[3]).abs() < 1e-12, "{fair:?}");
    }

    #[test]
    fn trust_from_object_or_tuple() {
        let a = trust_from_json(r#"[{"from":"a","to":"b","weight":1.0}]"#).unwrap();
        assert_eq!(a, vec![("a".into(), "b".into(), 1.0)]);
        let b = trust_from_json(r#"[["a","b",0.5]]"#).unwrap();
        assert_eq!(b, vec![("a".into(), "b".into(), 0.5)]);
    }

    #[cfg(seldon_capi)]
    #[test]
    fn seldon_capi_two_agents_meet() {
        let n_in = [2usize, 2];
        let neigh = [1usize, 0, 0, 1];
        let w = [0.2, 0.8, 0.2, 0.8];
        let mut x = [0.0, 1.0];
        let rounds = settle_seldon(&n_in, &neigh, &w, &mut x, 1e-6, 100).unwrap();
        assert!(rounds > 0);
        assert!((x[0] - 0.5).abs() < 1e-5);
        assert!((x[1] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn log_odds_orders_accuracy_and_is_zero_at_chance() {
        assert!((log_odds(0.5, 0.01)).abs() < 1e-12);
        assert!(log_odds(0.9, 0.01) > log_odds(0.6, 0.01));
        assert!(log_odds(0.2, 0.01) < 0.0);
    }

    /// Three judges, a contract: both premises pass and the conclusion fails.
    #[test]
    fn the_doctrinal_paradox_is_a_split_between_premises_and_conclusion() {
        let raw = r#"{
            "premises": [
                {"name":"offer","ballots":[
                    {"agent":"1","choice":"yes"},
                    {"agent":"2","choice":"yes"},
                    {"agent":"3","choice":"no"}]},
                {"name":"acceptance","ballots":[
                    {"agent":"1","choice":"yes"},
                    {"agent":"2","choice":"no"},
                    {"agent":"3","choice":"yes"}]}
            ],
            "conclusion": [
                {"agent":"1","choice":"yes"},
                {"agent":"2","choice":"no"},
                {"agent":"3","choice":"no"}
            ]
        }"#;
        let d = dilemma_from_json(raw).unwrap();
        assert_eq!(d.premise_wise, "yes");
        assert_eq!(d.conclusion, "no");
        assert!(d.paradox, "{d:?}");
        let tied = discursive_dilemma(
            &[(
                "p".into(),
                vec![
                    Ballot {
                        agent: "1".into(),
                        choice: "yes".into(),
                    },
                    Ballot {
                        agent: "2".into(),
                        choice: "no".into(),
                    },
                ],
            )],
            &[Ballot {
                agent: "1".into(),
                choice: "no".into(),
            }],
        );
        assert!(!tied.paradox, "a tie is not a majority");
    }

    /// The runtime vote settles, names all three options, and keeps a
    /// disagreement: the anchors do not let the minority vanish.
    #[test]
    fn the_runtime_vote_settles_with_the_minority_still_visible() {
        let out = runtime_vote();
        assert!(out.settled, "{out:?}");
        assert_eq!(out.options, ["erlang-plugin", "go-rewrite", "herdr"]);
        let share = |name: &str| out.shares[out.options.iter().position(|o| o == name).unwrap()];
        assert!(share("herdr") > share("erlang-plugin"), "{out:?}");
        assert!(share("erlang-plugin") > share("go-rewrite"), "{out:?}");
        assert!(out.polarization > 0.0, "{}", out.polarization);
    }

    #[test]
    fn settle_exact_periodic_fallback_and_non_finite_opts_stay_finite() {
        let ballots = vec![ballot("a", "x"), ballot("b", "y")];
        let cycle = vec![
            ("a".to_string(), "b".to_string(), 1.0),
            ("b".to_string(), "a".to_string(), 1.0),
        ];
        let opts = Opts {
            self_trust: SelfTrust::Constant(0.0),
            susceptibility: 1.0,
            max_iter: 10,
            ..Opts::default()
        };
        let ex = settle_exact(&ballots, &cycle, &opts);
        let it = settle_with(&ballots, &cycle, &opts);
        assert!(!ex.settled && !ex.converged, "{ex:?}");
        assert_eq!(ex.engine, "degroot-fj");
        assert_eq!(ex.shares, it.shares);

        let bad_trust = vec![
            ("a".to_string(), "b".to_string(), f64::NAN),
            ("b".to_string(), "a".to_string(), f64::INFINITY),
        ];
        let mut anchors = BTreeMap::new();
        anchors.insert("a".to_string(), f64::NAN);
        let mut discount = BTreeMap::new();
        discount.insert("b".to_string(), f64::INFINITY);
        let bad_opts = Opts {
            self_trust: SelfTrust::Constant(f64::NAN),
            susceptibility: f64::NAN,
            anchors,
            discount,
            ..Opts::default()
        };
        let out_it = settle_with(&ballots, &bad_trust, &bad_opts);
        let out_ex = settle_exact(&ballots, &bad_trust, &bad_opts);
        for out in [&out_it, &out_ex] {
            assert!(
                out.shares
                    .iter()
                    .all(|s| s.is_finite() && (0.0..=1.0).contains(s)),
                "{out:?}"
            );
            assert!(out.residual.is_finite(), "{out:?}");
        }

        let three = vec![ballot("a", "x"), ballot("b", "y"), ballot("c", "y")];
        let huge_trust = vec![
            ("a".to_string(), "b".to_string(), 1e308),
            ("a".to_string(), "c".to_string(), 1e308),
        ];
        for out in [
            settle_with(&three, &huge_trust, &Opts::default()),
            settle_exact(&three, &huge_trust, &Opts::default()),
        ] {
            assert!(
                out.shares
                    .iter()
                    .all(|s| s.is_finite() && (0.0..=1.0).contains(s)),
                "{out:?}"
            );
            assert!(
                (out.shares.iter().sum::<f64>() - 1.0).abs() < 1e-12,
                "{out:?}"
            );
        }
    }
}

#[cfg(test)]
mod numerical_rigor {
    use super::*;

    fn ballot(agent: &str, choice: &str) -> Ballot {
        Ballot {
            agent: agent.into(),
            choice: choice.into(),
        }
    }

    #[test]
    fn a_huge_trust_row_keeps_its_ratios() {
        let agents = vec!["a".into(), "b".into(), "c".into()];
        let trust = vec![
            ("a".into(), "b".into(), 1e308),
            ("a".into(), "c".into(), 1e308),
        ];
        let w = influence_matrix(&agents, &trust, 0.5);
        assert!(
            w.iter().all(|row| row.iter().all(|x| x.is_finite())),
            "{w:?}"
        );
        assert!(w[0][0] < 1e-12, "{w:?}");
        assert!((w[0][1] - 0.5).abs() < 1e-9, "{w:?}");
        assert!((w[0][2] - 0.5).abs() < 1e-9, "{w:?}");

        let doubled = vec![
            ("a".into(), "b".into(), 1e308),
            ("a".into(), "b".into(), 1e308),
            ("a".into(), "c".into(), 1e308),
        ];
        let w = influence_matrix(&agents, &doubled, 0.5);
        assert!(w[0].iter().all(|x| x.is_finite()), "{w:?}");
        assert!(w[0][1] > w[0][2], "{w:?}");
        assert!(w[0][2] > w[0][0] * 1e6, "{w:?}");
    }

    #[test]
    fn non_finite_shares_do_not_settle_and_log_odds_stay_finite() {
        let out = Outcome {
            shares: vec![0.7, f64::NAN],
            settled: true,
            residual: 0.0,
            agents: vec!["a".into(), "b".into()],
            ..Outcome::default()
        }
        .sealed();
        assert!(!out.settled && out.tie, "{out:?}");

        let tied = Outcome {
            shares: vec![0.5, 0.5],
            settled: true,
            residual: f64::NAN,
            agents: vec!["a".into(), "b".into()],
            ..Outcome::default()
        }
        .sealed();
        assert!(tied.tie && !tied.settled, "{tied:?}");

        assert!(log_odds(f64::NAN, record::TRUST_FLOOR).is_finite());
        assert!(log_odds(f64::INFINITY, record::TRUST_FLOOR).abs() < 1e-12);
        let weights =
            record::calibration_weights(&[("a".into(), f64::INFINITY), ("b".into(), 0.8)]);
        let of = |who: &str| weights.iter().find(|(n, _)| n == who).unwrap().1;
        assert!(of("b") > of("a"), "{weights:?}");
        assert!(fj_rounds_to_tol(1.0 - f64::EPSILON, 1e-300).is_some());
        assert_eq!(fj_rounds_to_tol(0.5, f64::NAN), None);
    }

    #[test]
    fn a_repeated_ballot_does_not_move_dawid_skene() {
        let once = vec![vec![("a".into(), "yes".into()), ("b".into(), "no".into())]];
        let twice = vec![vec![
            ("a".into(), "yes".into()),
            ("a".into(), "no".into()),
            ("b".into(), "no".into()),
        ]];
        let a1 = dawid_skene(&once, 5);
        let a2 = dawid_skene(&twice, 5);
        assert!((a1["a"] - a2["a"]).abs() < 1e-12, "{a1:?} {a2:?}");
        assert!((a1["b"] - a2["b"]).abs() < 1e-12, "{a1:?} {a2:?}");
    }

    #[test]
    fn one_voter_settles_without_panicking() {
        let out = settle_exact(&[ballot("a", "yes")], &[], &Opts::default());
        assert!(out.shares.iter().all(|s| s.is_finite()), "{out:?}");
        assert!((out.shares.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        let empty = settle_exact(&[], &[], &Opts::default());
        assert!(empty.shares.is_empty());
        assert!(!empty.settled);
    }
}

#[cfg(test)]
mod tie_regression {
    use super::*;

    fn b(agent: &str, choice: &str) -> Ballot {
        Ballot {
            agent: agent.into(),
            choice: choice.into(),
        }
    }

    /// A 1-1 split used to come back `settled: true`, and a reader of the
    /// JSON took a tie for a decision. It converges and settles nothing.
    #[test]
    fn a_tie_is_never_settled() {
        let ballots = vec![b("alice", "yes"), b("bob", "no")];
        let out = settle_exact(&ballots, &[], &Opts::default());
        assert!(out.tie, "{out:?}");
        assert!(out.converged, "{out:?}");
        assert!(!out.settled, "a tie reported as settled: {out:?}");
        let json = serde_json::to_value(&out).unwrap();
        assert_eq!(json["settled"], false);
        assert_eq!(json["converged"], true);
    }

    #[test]
    fn a_majority_still_settles() {
        let ballots = vec![b("a", "ship"), b("b", "ship"), b("c", "hold")];
        let out = settle_exact(&ballots, &[], &Opts::default());
        assert!(out.settled && !out.tie && out.converged, "{out:?}");
    }
}

#[cfg(test)]
mod empty_regression {
    use super::*;

    /// No ballots used to come back `settled: true` with no options, which a
    /// caller read as agreement. Nothing was voted, so nothing settled.
    #[test]
    fn no_ballots_settle_nothing() {
        let out = settle_exact(&[], &[], &Opts::default());
        assert!(!out.settled, "{out:?}");
        let out = settle(&[], &[], 0.5, 1.0, 200, 1e-9);
        assert!(!out.settled, "{out:?}");
    }
}
