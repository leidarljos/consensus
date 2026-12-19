//! The geometric median of the ballots, as points of the simplex.
//!
//! The median minimises the sum of Euclidean distances to the ballots
//! (Vardi and Zhang, doi:10.1073/pnas.97.4.1423). Weiszfeld's iteration
//! finds it. A point more than half the ballots already share is that
//! median, so a minority voting the other way does not move the shares.
//! The mean does. Minsker (doi:10.3150/14-BEJ645) gives the breakdown
//! point as one half.

use std::collections::HashMap;

use crate::{margin_of, roster, Ballot, Outcome};

fn identical(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y)
}

fn dist(a: &[f64], b: &[f64]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| {
            let d = x - y;
            d * d
        })
        .sum::<f64>()
        .sqrt()
}

/// A point shared by more than half the rows, if there is one.
fn point_key(p: &[f64]) -> Vec<u64> {
    p.iter()
        .map(|x| if *x == 0.0 { 0 } else { x.to_bits() })
        .collect()
}

fn strict_majority(points: &[Vec<f64>]) -> Option<Vec<f64>> {
    let n = points.len();
    // NaN is not equal to itself. The scan below uses `==`.
    if points.iter().any(|p| p.iter().any(|x| !x.is_finite())) {
        for (i, p) in points.iter().enumerate() {
            if points.iter().skip(i).filter(|q| identical(q, p)).count() * 2 > n {
                return Some(p.clone());
            }
        }
        return None;
    }
    let mut counts: HashMap<Vec<u64>, (usize, usize)> = HashMap::with_capacity(n);
    for (i, p) in points.iter().enumerate() {
        let slot = counts.entry(point_key(p)).or_insert((i, 0));
        slot.1 += 1;
        if slot.1 * 2 > n {
            return Some(points[slot.0].clone());
        }
    }
    None
}

/// `true` when `points[at]` minimises the sum of distances.
///
/// The subgradient test: with `m` copies of the point, the sum of the unit
/// vectors toward the other points has norm at most `m`.
fn is_minimizer(points: &[Vec<f64>], at: usize) -> bool {
    let p = &points[at];
    let m = points.iter().filter(|q| identical(q, p)).count() as f64;
    let mut acc = vec![0.0; p.len()];
    for q in points {
        if identical(q, p) {
            continue;
        }
        let d = dist(q, p);
        if d == 0.0 {
            continue;
        }
        for (slot, (qj, pj)) in acc.iter_mut().zip(q.iter().zip(p.iter())) {
            *slot += (qj - pj) / d;
        }
    }
    let norm = acc.iter().map(|x| x * x).sum::<f64>().sqrt();
    norm <= m + 1e-8
}

fn mean(points: &[Vec<f64>]) -> Vec<f64> {
    let dim = points[0].len();
    let mut acc = vec![0.0; dim];
    for p in points {
        for (a, x) in acc.iter_mut().zip(p) {
            *a += x;
        }
    }
    let n = points.len() as f64;
    for a in &mut acc {
        *a /= n;
    }
    acc
}

/// Move off a data point that is not the median, toward the mean of the rest.
fn nudge_into(points: &[Vec<f64>], at: usize, out: &mut [f64]) {
    let p = &points[at];
    out.fill(0.0);
    let mut n = 0.0;
    for (j, q) in points.iter().enumerate() {
        if j == at || identical(q, p) {
            continue;
        }
        for (a, x) in out.iter_mut().zip(q) {
            *a += x;
        }
        n += 1.0;
    }
    if n == 0.0 {
        for (slot, &pk) in out.iter_mut().zip(p) {
            *slot = pk;
        }
        return;
    }
    for (slot, &pk) in out.iter_mut().zip(p) {
        *slot = 0.5 * pk + 0.5 * *slot / n;
    }
}

/// The geometric median of `points`, Weiszfeld's iteration from their mean.
///
/// Returns the point, the iterations used, the last step, and whether that
/// step fell under `tol` (a strict majority returns at once, with a zero
/// step). Points must share a dimension. An empty slice returns an empty
/// point. A non-positive `tol` is read as `1e-12`.
#[must_use]
pub fn geometric_median(
    points: &[Vec<f64>],
    tol: f64,
    max_iter: usize,
) -> (Vec<f64>, usize, f64, bool) {
    if points.is_empty() {
        return (Vec::new(), 0, 0.0, true);
    }
    if let Some(p) = strict_majority(points) {
        return (p, 0, 0.0, true);
    }
    let tol = if tol.is_finite() && tol > 0.0 {
        tol
    } else {
        1e-12
    };
    let mut y = mean(points);
    let mut next = vec![0.0; y.len()];
    let mut last = f64::INFINITY;
    let mut used = 0;
    for r in 1..=max_iter.max(1) {
        used = r;
        let mut nearest: Option<(usize, f64)> = None;
        next.fill(0.0);
        let mut den = 0.0;
        for (i, p) in points.iter().enumerate() {
            let d = dist(p, &y);
            if nearest.is_none_or(|(_, best)| d.total_cmp(&best).is_lt()) {
                nearest = Some((i, d));
            }
            // A distance smaller than a reciprocal can represent used to
            // push `den` to infinity and abort the whole step.
            let weight = if d.is_finite() && d > tol {
                1.0 / d
            } else {
                0.0
            };
            if weight.is_finite() && weight > 0.0 {
                den += weight;
                for (slot, x) in next.iter_mut().zip(p) {
                    *slot += weight * x;
                }
            }
        }
        if let Some((i, d)) = nearest {
            let too_close = d <= tol || (d.is_finite() && d > 0.0 && !(1.0 / d).is_finite());
            if too_close {
                if is_minimizer(points, i) {
                    return (points[i].clone(), r, 0.0, true);
                }
                nudge_into(points, i, &mut next);
                last = dist(&next, &y);
                if !last.is_finite() {
                    break;
                }
                std::mem::swap(&mut y, &mut next);
                continue;
            }
        }
        if den == 0.0 || !den.is_finite() {
            break;
        }
        for slot in &mut next {
            *slot /= den;
        }
        last = dist(&next, &y);
        std::mem::swap(&mut y, &mut next);
        if last <= tol {
            return (y, r, last, true);
        }
    }
    (y, used, last, false)
}

fn one_hots(agents: &[String], options: &[String], ballots: &[Ballot]) -> Vec<Vec<f64>> {
    let mut agent_idx: HashMap<&str, usize> = HashMap::with_capacity(agents.len());
    for (i, a) in agents.iter().enumerate() {
        agent_idx.entry(a.as_str()).or_insert(i);
    }
    let mut option_idx: HashMap<&str, usize> = HashMap::with_capacity(options.len());
    for (k, o) in options.iter().enumerate() {
        option_idx.entry(o.as_str()).or_insert(k);
    }
    let mut x0 = vec![vec![0.0; options.len()]; agents.len()];
    for b in ballots {
        let Some(&i) = agent_idx.get(b.agent.as_str()) else {
            continue;
        };
        let Some(&k) = option_idx.get(b.choice.as_str()) else {
            continue;
        };
        x0[i][k] += 1.0;
    }
    for row in &mut x0 {
        let s: f64 = row.iter().sum();
        if s > 1.0 {
            for x in row.iter_mut() {
                *x /= s;
            }
        } else if s == 0.0 && !options.is_empty() {
            let share = 1.0 / options.len() as f64;
            row.fill(share);
        }
    }
    x0
}

/// The shares are the geometric median of the ballots.
///
/// The panel is read as having adopted that one position, so polarization
/// and disagreement are zero. `residual` is the last Weiszfeld step, and
/// zero when a strict majority made the median exact. `rounds` is zero in
/// that case too.
#[must_use]
pub fn settle_geometric_median(ballots: &[Ballot], max_iter: usize, tol: f64) -> Outcome {
    let (agents, options) = roster(ballots);
    if agents.is_empty() || options.is_empty() {
        return Outcome {
            options,
            settled: true,
            converged: true,
            engine: "empty".into(),
            ..Outcome::default()
        };
    }
    let points = one_hots(&agents, &options, ballots);
    let (mut median, rounds, residual, converged) = geometric_median(&points, tol, max_iter);
    let sum: f64 = median.iter().sum();
    if sum > 0.0 {
        for x in &mut median {
            *x /= sum;
        }
    }
    let (margin, tie) = margin_of(&median, 4.0 * agents.len() as f64 * f64::EPSILON);
    Outcome {
        options,
        shares: median,
        rounds,
        settled: converged && !tie,
        converged,
        residual,
        engine: "geometric-median".into(),
        polarization: 0.0,
        disagreement: 0.0,
        agents,
        margin,
        tie,
        ..Outcome::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ballot(agent: &str, choice: &str) -> Ballot {
        Ballot {
            agent: agent.into(),
            choice: choice.into(),
        }
    }

    #[test]
    fn a_strict_majority_is_the_median_and_a_tie_is_the_midpoint() {
        let mut ballots = Vec::new();
        for i in 0..5 {
            ballots.push(ballot(&format!("h{i}"), "yes"));
        }
        ballots.push(ballot("outlier", "no"));
        let out = settle_geometric_median(&ballots, 50, 1e-9);
        assert!(out.converged, "{out:?}");
        assert_eq!(out.rounds, 0, "five of six is exact");
        let yes = out.shares[out.options.iter().position(|o| o == "yes").unwrap()];
        let no = out.shares[out.options.iter().position(|o| o == "no").unwrap()];
        assert!((yes - 1.0).abs() < 1e-12 && no.abs() < 1e-12, "{out:?}");
        let mean_no = 1.0 / 6.0;
        assert!(no < mean_no);

        let tied = vec![
            ballot("a", "yes"),
            ballot("b", "yes"),
            ballot("c", "no"),
            ballot("d", "no"),
        ];
        let out = settle_geometric_median(&tied, 50, 1e-9);
        assert!(out.converged && out.tie, "{out:?}");
        for share in &out.shares {
            assert!((share - 0.5).abs() < 1e-8, "{out:?}");
        }
    }

    /// Four ballots on the outcome and three colluding on the other. The
    /// median stays on the four. The mean gives the three a share of 3/7.
    #[test]
    fn a_colluding_minority_does_not_move_the_median() {
        let mut ballots = Vec::new();
        for i in 0..4 {
            ballots.push(ballot(&format!("h{i}"), "right"));
        }
        for i in 0..3 {
            ballots.push(ballot(&format!("c{i}"), "wrong"));
        }
        let out = settle_geometric_median(&ballots, 80, 1e-10);
        let right = out.shares[out.options.iter().position(|o| o == "right").unwrap()];
        let wrong = out.shares[out.options.iter().position(|o| o == "wrong").unwrap()];
        assert!((right - 1.0).abs() < 1e-12, "{out:?}");
        assert!(wrong.abs() < 1e-12);
        assert!(wrong < 3.0 / 7.0);
        assert!(out.settled, "{out:?}");
    }

    #[test]
    fn one_ballot_and_an_empty_panel() {
        let out = settle_geometric_median(&[ballot("a", "yes")], 20, 1e-9);
        assert!((out.shares[0] - 1.0).abs() < 1e-12);
        assert_eq!(out.engine, "geometric-median");
        let empty = settle_geometric_median(&[], 20, 1e-9);
        assert_eq!(empty.engine, "empty");
        assert!(empty.shares.is_empty());
    }

    #[test]
    fn weiszfeld_converges_on_general_points() {
        let triangle = vec![vec![0.0, 0.0], vec![1.0, 0.0], vec![0.0, 2.0]];
        let (med, rounds, _, converged) = geometric_median(&triangle, 1e-10, 200);
        assert!(converged && rounds > 1, "rounds={rounds}, med={med:?}");
        let mut grad = [0.0_f64; 2];
        for p in &triangle {
            let d = dist(p, &med);
            grad[0] += (p[0] - med[0]) / d;
            grad[1] += (p[1] - med[1]) / d;
        }
        let gnorm = (grad[0] * grad[0] + grad[1] * grad[1]).sqrt();
        assert!(gnorm < 1e-7, "med={med:?}, gnorm={gnorm}");
    }

    #[test]
    fn a_subnormal_gap_does_not_make_the_median_non_finite() {
        let points = vec![vec![0.0, 0.0], vec![1e-320, 0.0], vec![0.0, 1e-320]];
        let (med, _, _, _) = geometric_median(&points, 1e-323, 30);
        assert!(med.iter().all(|x| x.is_finite()), "{med:?}");
    }
}
