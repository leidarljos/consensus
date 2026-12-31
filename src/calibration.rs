//! Forecast calibration diagnostics.
//!
//! Computes proper scoring rules and calibration metrics over realized binary
//! forecasts:
//! - **Brier Score** (`mean((p - y)^2)`) and **Brier Skill Score**
//!   (`1 - BS / BS_climatology`, Murphy 1973),
//! - **Log Loss** (strictly proper negative log-likelihood),
//! - **ECE** (Expected Calibration Error, uniform-width bins, Guo et al. ICML 2017),
//! - **ACE** (Adaptive Calibration Error, equal-mass quantile bins, Nixon et al. CVPRW 2019),
//! - **Wilson 95% score interval** on empirical accuracy (Wilson 1927).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

const LOG_EPS: f64 = 1e-12;

/// One realized probability forecast.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibrationRecord {
    pub agent: String,
    /// Predicted probability of the positive event (`[0, 1]`).
    pub prob: f64,
    /// Whether the positive event occurred (`true` = 1, `false` = 0).
    pub outcome: bool,
}

/// Calibration diagnostics for one voter or an overall cohort.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibrationSummary {
    pub count: usize,
    pub base_rate: f64,
    pub accuracy: f64,
    pub wilson_95: (f64, f64),
    pub brier: f64,
    pub brier_skill: f64,
    pub log_loss: f64,
    pub ece: f64,
    pub ace: f64,
}

/// Full calibration report: overall metrics plus per-agent breakdowns.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibrationReport {
    pub bins: usize,
    pub overall: CalibrationSummary,
    pub by_agent: BTreeMap<String, CalibrationSummary>,
}

/// Wilson 95% score confidence interval for `successes / total`.
#[must_use]
pub fn wilson_interval_95(successes: usize, total: usize) -> (f64, f64) {
    if total == 0 {
        return (0.0, 1.0);
    }
    let z_95 = rgsafemath_core::normal_quantile_certified(0.975);
    let n = total as f64;
    let p = (successes as f64 / n).clamp(0.0, 1.0);
    let z2 = z_95 * z_95;
    let denom = 1.0 + z2 / n;
    let center = (p + z2 / (2.0 * n)) / denom;
    let half = (z_95 * ((p * (1.0 - p) + z2 / (4.0 * n)) / n).sqrt()) / denom;
    (
        (center - half).clamp(0.0, 1.0),
        (center + half).clamp(0.0, 1.0),
    )
}

/// Compute calibration metrics for a cohort of `(prob, outcome)` pairs.
#[must_use]
pub fn summarize_calibration(pairs: &[(f64, bool)], bins: usize) -> CalibrationSummary {
    let n = pairs.len();
    if n == 0 {
        return CalibrationSummary {
            count: 0,
            base_rate: 0.0,
            accuracy: 0.0,
            wilson_95: (0.0, 1.0),
            brier: 0.0,
            brier_skill: 0.0,
            log_loss: 0.0,
            ece: 0.0,
            ace: 0.0,
        };
    }
    let bins = bins.max(1);
    let mut pos_count = 0usize;
    let mut correct = 0usize;

    let mut clean: Vec<(f64, f64)> = Vec::with_capacity(n);
    let mut probs: Vec<f64> = Vec::with_capacity(n);
    let mut outcomes: Vec<f64> = Vec::with_capacity(n);
    for &(raw_p, y_bool) in pairs {
        let p = if raw_p.is_finite() {
            raw_p.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let y = if y_bool { 1.0 } else { 0.0 };
        if y_bool {
            pos_count += 1;
        }
        if (p >= 0.5) == y_bool {
            correct += 1;
        }
        probs.push(p);
        outcomes.push(y);
        clean.push((p, y));
    }

    let nf = n as f64;
    let base_rate = pos_count as f64 / nf;
    let brier = rgsafemath_core::brier_score_certified(&probs, &outcomes);
    let clim_brier = base_rate * (1.0 - base_rate);
    let brier_skill = if clim_brier > 1e-12 {
        1.0 - brier / clim_brier
    } else if brier == 0.0 {
        1.0
    } else {
        0.0
    };
    let log_loss = rgsafemath_core::log_loss_certified(&probs, &outcomes, LOG_EPS);

    // ECE: equal-width bins over [0, 1].
    let mut bin_cnt = vec![0usize; bins];
    let mut bin_p = vec![rgsafemath_core::ReproAcc::new(); bins];
    let mut bin_y = vec![rgsafemath_core::ReproAcc::new(); bins];
    for &(p, y) in &clean {
        let idx = ((p * bins as f64).floor() as usize).min(bins - 1);
        bin_cnt[idx] += 1;
        bin_p[idx].add(p);
        bin_y[idx].add(y);
    }
    let mut ece_acc = rgsafemath_core::ReproAcc::new();
    for b in 0..bins {
        if bin_cnt[b] > 0 {
            let c = bin_cnt[b] as f64;
            ece_acc.add((c / nf) * (bin_p[b].finalize() / c - bin_y[b].finalize() / c).abs());
        }
    }
    let ece = ece_acc.finalize();

    // ACE: tie-safe equal-mass quantile bins (Nixon et al. CVPRW 2019).
    // Identical predicted probabilities are never split across bins so ACE is
    // strictly invariant to row permutation.
    clean.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut runs: Vec<(f64, rgsafemath_core::ReproAcc, usize)> = Vec::new();
    for &(p, y) in &clean {
        if let Some(last) = runs.last_mut() {
            if last.0.to_bits() == p.to_bits() {
                last.1.add(y);
                last.2 += 1;
                continue;
            }
        }
        let mut y_acc = rgsafemath_core::ReproAcc::new();
        y_acc.add(y);
        runs.push((p, y_acc, 1));
    }
    let actual_bins = bins.min(runs.len()).max(1);
    let mut ace_acc = rgsafemath_core::ReproAcc::new();
    let mut processed = 0usize;
    let mut bin_idx = 0usize;
    let mut cur_cnt = 0usize;
    let mut cur_p = rgsafemath_core::ReproAcc::new();
    let mut cur_y = rgsafemath_core::ReproAcc::new();
    for (p, sum_y, cnt) in runs {
        cur_cnt += cnt;
        cur_p.add_prod(p, cnt as f64);
        cur_y.merge(&sum_y);
        processed += cnt;
        let threshold = ((bin_idx + 1) * n).div_ceil(actual_bins);
        if processed >= threshold {
            let c = cur_cnt as f64;
            ace_acc.add((c / nf) * (cur_p.finalize() / c - cur_y.finalize() / c).abs());
            cur_cnt = 0;
            cur_p = rgsafemath_core::ReproAcc::new();
            cur_y = rgsafemath_core::ReproAcc::new();
            while bin_idx + 1 < actual_bins
                && processed >= ((bin_idx + 1) * n).div_ceil(actual_bins)
            {
                bin_idx += 1;
            }
        }
    }
    if cur_cnt > 0 {
        let c = cur_cnt as f64;
        ace_acc.add((c / nf) * (cur_p.finalize() / c - cur_y.finalize() / c).abs());
    }
    let ace = ace_acc.finalize();

    CalibrationSummary {
        count: n,
        base_rate,
        accuracy: correct as f64 / nf,
        wilson_95: wilson_interval_95(correct, n),
        brier,
        brier_skill,
        log_loss,
        ece,
        ace,
    }
}

/// Evaluate calibration overall and per agent.
#[must_use]
pub fn evaluate_calibration(records: &[CalibrationRecord], bins: usize) -> CalibrationReport {
    let bins = bins.max(1);
    let all: Vec<(f64, bool)> = records.iter().map(|r| (r.prob, r.outcome)).collect();
    let mut grouped: BTreeMap<String, Vec<(f64, bool)>> = BTreeMap::new();
    for r in records {
        grouped
            .entry(r.agent.clone())
            .or_default()
            .push((r.prob, r.outcome));
    }
    let by_agent = grouped
        .into_iter()
        .map(|(agent, rows)| (agent, summarize_calibration(&rows, bins)))
        .collect();
    CalibrationReport {
        bins,
        overall: summarize_calibration(&all, bins),
        by_agent,
    }
}

/// Parse calibration records from JSON: `[{"agent": "a", "prob": 0.8, "outcome": true}]`
/// (`outcome` accepts bool or 0/1 integer).
pub fn records_from_json(raw: &str) -> Result<Vec<CalibrationRecord>, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("calibration json: {e}"))?;
    let arr = v
        .as_array()
        .ok_or("calibration json: expected an array of {agent, prob, outcome}")?;
    let mut out = Vec::with_capacity(arr.len());
    for row in arr {
        let agent = row
            .get("agent")
            .and_then(|x| x.as_str())
            .ok_or("calibration json: missing agent")?
            .trim()
            .to_string();
        if agent.is_empty() {
            return Err("calibration json: blank agent".into());
        }
        let prob = row
            .get("prob")
            .and_then(|x| x.as_f64())
            .ok_or_else(|| format!("calibration json: {agent} missing numeric prob"))?;
        if !(0.0..=1.0).contains(&prob) {
            return Err(format!(
                "calibration json: {agent} prob must be in [0, 1], got {prob}"
            ));
        }
        let outcome = match row.get("outcome") {
            Some(serde_json::Value::Bool(b)) => *b,
            Some(serde_json::Value::Number(n)) if n.as_i64() == Some(1) => true,
            Some(serde_json::Value::Number(n)) if n.as_i64() == Some(0) => false,
            _ => {
                return Err(format!(
                    "calibration json: {agent} outcome must be bool or 0/1"
                ))
            }
        };
        out.push(CalibrationRecord {
            agent,
            prob,
            outcome,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibrated_forecaster_beats_overconfident_on_ece_ace_and_brier() {
        // 10 outcomes at true rate 0.8, 10 outcomes at true rate 0.2.
        let mut good = Vec::new();
        let mut over = Vec::new();
        for i in 0..10 {
            let y_hi = i < 8;
            let y_lo = i < 2;
            good.push((0.8, y_hi));
            good.push((0.2, y_lo));
            over.push((0.99, y_hi));
            over.push((0.01, y_lo));
        }
        let s_good = summarize_calibration(&good, 5);
        let s_over = summarize_calibration(&over, 5);
        assert!(
            s_good.ece < 1e-12,
            "perfect calibration should have ECE ~ 0, got {}",
            s_good.ece
        );
        assert!(
            s_good.ace < 1e-12,
            "perfect calibration should have ACE ~ 0, got {}",
            s_good.ace
        );
        // Reversed input order must yield identical ACE/ECE.
        let good_rev: Vec<(f64, bool)> = good.iter().copied().rev().collect();
        let s_rev = summarize_calibration(&good_rev, 5);
        assert!((s_good.ace - s_rev.ace).abs() < 1e-12);
        assert!((s_good.ece - s_rev.ece).abs() < 1e-12);
        assert!(s_over.ece > 0.15);
        assert!(s_over.ace > 0.15);
        assert!(s_good.brier < s_over.brier);
        assert!(s_good.log_loss < s_over.log_loss);
        assert!(s_good.brier_skill > 0.3);
        assert!(s_good.wilson_95.0 < s_good.accuracy && s_good.accuracy < s_good.wilson_95.1);
    }

    #[test]
    fn non_finite_probabilities_do_not_poison_the_summary() {
        let summary =
            summarize_calibration(&[(f64::NAN, true), (f64::INFINITY, false), (0.0, false)], 4);
        assert!(summary.brier.is_finite(), "{summary:?}");
        assert!(summary.log_loss.is_finite(), "{summary:?}");
        assert!(summary.ece.is_finite() && summary.ace.is_finite());
        assert!(summary.wilson_95.0.is_finite() && summary.wilson_95.1.is_finite());
        let (lo, hi) = wilson_interval_95(3, 0);
        assert_eq!((lo, hi), (0.0, 1.0));
    }
}
