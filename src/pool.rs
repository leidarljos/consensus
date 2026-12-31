//! Extremized log-odds probability pooling.
//!
//! Satopää et al. (Management Science 2014/2016) and Baron et al. (Judgment
//! and Decision Making 2014): simple linear averages of human or agent
//! probability forecasts are systematically underconfident when forecasters
//! observe partially private evidence. Transforming forecasts to log-odds,
//! taking a weighted average, and scaling by an extremization factor
//! `alpha >= 1.0` recovers calibrated sharpness.
//!
//! For `K` mutually exclusive options, weighted geometric pooling with
//! exponent `alpha`:
//!
//! `p_hat(k) = (prod_i p_{i,k}^{w_i})^alpha / Z`
//!
//! reduces identically to Baron/Satopää binary extremized log-odds
//! `logit(p_hat) = alpha * sum_i w_i * logit(p_i)` when `K = 2`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Default extremization exponent (Satopää et al. empirical sweet spot).
pub const DEFAULT_ALPHA: f64 = 2.0;

/// Floor/ceiling epsilon preventing `ln(0)` infinities on degenerate forecasts.
const PROB_EPS: f64 = 1e-6;

/// One forecaster's probability distribution over options.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Forecast {
    pub agent: String,
    pub probs: BTreeMap<String, f64>,
}

/// Aggregated forecast under extremized log-odds pooling plus linear baseline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolOutcome {
    pub options: Vec<String>,
    pub alpha: f64,
    pub forecasters: usize,
    /// Extremized log-odds pooled probabilities (sum to 1).
    pub pooled: BTreeMap<String, f64>,
    /// Linear-opinion-pool baseline (weighted arithmetic mean, sum to 1).
    pub linear: BTreeMap<String, f64>,
    /// Leading option under extremized pooling, absent on exact tie or empty input.
    pub leader: Option<String>,
    /// Gap between top two pooled probabilities.
    pub margin: f64,
    /// Shannon entropy (bits) of the linear baseline minus the extremized pool.
    pub entropy_reduction_bits: f64,
    /// Effective normalized weights applied to each forecaster.
    pub weights: BTreeMap<String, f64>,
}

/// Pool categorical or binary probability forecasts with extremization factor `alpha`.
///
/// `weights` maps agent name to non-negative weight; absent agents receive `1.0`
/// before simplex normalization. `alpha` is clamped to `[0.0, 20.0]`.
#[must_use]
pub fn extremized_log_odds_pool(
    forecasts: &[Forecast],
    weights: &BTreeMap<String, f64>,
    alpha: f64,
) -> PoolOutcome {
    let alpha = if alpha.is_finite() {
        alpha.clamp(0.0, 20.0)
    } else {
        DEFAULT_ALPHA
    };
    let mut opt_set = BTreeSet::new();
    let mut kept: Vec<(&Forecast, f64)> = Vec::new();
    for f in forecasts {
        let total: f64 = f
            .probs
            .values()
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .sum();
        if !total.is_finite() || total <= 0.0 {
            continue;
        }
        let w = match weights.get(&f.agent) {
            Some(&w) if w.is_finite() && w >= 0.0 => w,
            Some(_) => 0.0,
            None => 1.0,
        };
        if w > 0.0 {
            for (k, &v) in &f.probs {
                if v.is_finite() && v >= 0.0 {
                    opt_set.insert(k.clone());
                }
            }
            kept.push((f, w));
        }
    }

    let options: Vec<String> = opt_set.into_iter().collect();
    if kept.is_empty() || options.is_empty() {
        return PoolOutcome {
            options,
            alpha,
            forecasters: 0,
            pooled: BTreeMap::new(),
            linear: BTreeMap::new(),
            leader: None,
            margin: 0.0,
            entropy_reduction_bits: 0.0,
            weights: BTreeMap::new(),
        };
    }

    let norm_w: Vec<f64> = {
        let raw_w: Vec<f64> = kept.iter().map(|(_, w)| *w).collect();
        let w_sum = rgsafemath_core::repro_sum(&raw_w);
        if w_sum.is_finite() {
            raw_w.iter().map(|&w| w / w_sum).collect()
        } else {
            let max_w = raw_w.iter().copied().fold(0.0_f64, f64::max);
            let scaled: Vec<f64> = raw_w.iter().map(|&w| w / max_w).collect();
            let scaled_sum = rgsafemath_core::repro_sum(&scaled);
            scaled.iter().map(|&sw| sw / scaled_sum).collect()
        }
    };
    let mut norm_weights = BTreeMap::new();
    let mut linear_accs = vec![rgsafemath_core::ReproAcc::new(); options.len()];
    let mut log_accs = vec![rgsafemath_core::ReproAcc::new(); options.len()];

    for ((f, _), w) in kept.iter().zip(norm_w) {
        let mut row_acc = rgsafemath_core::ReproAcc::new();
        for o in &options {
            let v = f
                .probs
                .get(o)
                .copied()
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(0.0);
            row_acc.add(v);
        }
        let row_sum = row_acc.finalize();
        if !(row_sum.is_finite() && row_sum > 0.0) {
            continue;
        }
        *norm_weights.entry(f.agent.clone()).or_insert(0.0) += w;
        for (idx, opt) in options.iter().enumerate() {
            let p = f
                .probs
                .get(opt)
                .copied()
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(0.0)
                / row_sum;
            linear_accs[idx].add_prod(w, p);
            let clamped = p.clamp(PROB_EPS, 1.0 - PROB_EPS);
            log_accs[idx].add_prod(w, rgsafemath_core::ln_certified(clamped));
        }
    }
    let linear_vec: Vec<f64> = linear_accs.into_iter().map(|a| a.finalize()).collect();
    let log_vec: Vec<f64> = log_accs.into_iter().map(|a| a.finalize()).collect();

    // Certified softmax over `alpha * log_vec` via `log_sum_exp_certified`.
    let scaled: Vec<f64> = log_vec.iter().map(|&l| alpha * l).collect();
    let lse = rgsafemath_core::log_sum_exp_certified(&scaled);
    let mut exp_vec: Vec<f64> = scaled
        .iter()
        .map(|&s| rgsafemath_core::exp_certified(s - lse))
        .collect();
    let z = rgsafemath_core::repro_sum(&exp_vec);
    for v in &mut exp_vec {
        *v /= z;
    }

    let mut ranked: Vec<(&String, f64)> = options.iter().zip(exp_vec.iter().copied()).collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let (leader, margin) = if ranked.len() >= 2 {
        let gap = ranked[0].1 - ranked[1].1;
        (
            if gap > 1e-12 {
                Some(ranked[0].0.clone())
            } else {
                None
            },
            gap,
        )
    } else {
        (Some(ranked[0].0.clone()), ranked[0].1)
    };

    let h_lin = shannon_bits(&linear_vec);
    let h_pool = shannon_bits(&exp_vec);

    let pooled = options.iter().cloned().zip(exp_vec).collect();
    let linear = options.iter().cloned().zip(linear_vec).collect();

    PoolOutcome {
        options,
        alpha,
        forecasters: kept.len(),
        pooled,
        linear,
        leader,
        margin,
        entropy_reduction_bits: h_lin - h_pool,
        weights: norm_weights,
    }
}

fn shannon_bits(probs: &[f64]) -> f64 {
    rgsafemath_core::entropy_bits_certified(probs, false)
}

/// Parse forecasts from JSON: `[{"agent": "a", "probs": {"yes": 0.7, "no": 0.3}}]`
/// or shorthand binary `[{"agent": "a", "prob": 0.7}]` (expands to `yes`/`no`).
pub fn forecasts_from_json(raw: &str) -> Result<Vec<Forecast>, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("forecasts json: {e}"))?;
    let arr = v
        .as_array()
        .ok_or("forecasts json: expected an array of {agent, probs}")?;
    let mut out = Vec::with_capacity(arr.len());
    for row in arr {
        let agent = row
            .get("agent")
            .and_then(|x| x.as_str())
            .ok_or("forecasts json: missing agent")?
            .trim()
            .to_string();
        if agent.is_empty() {
            return Err("forecasts json: blank agent".into());
        }
        let probs = if let Some(obj) = row.get("probs").and_then(|x| x.as_object()) {
            let mut map = BTreeMap::new();
            for (k, val) in obj {
                let p = val
                    .as_f64()
                    .ok_or_else(|| format!("forecasts json: {agent}.{k} must be a number"))?;
                if !p.is_finite() || p < 0.0 {
                    return Err(format!("forecasts json: {agent}.{k} must be >= 0, got {p}"));
                }
                map.insert(k.clone(), p);
            }
            map
        } else if let Some(p) = row.get("prob").and_then(|x| x.as_f64()) {
            if !(0.0..=1.0).contains(&p) {
                return Err(format!(
                    "forecasts json: {agent}.prob must be in [0, 1], got {p}"
                ));
            }
            let mut map = BTreeMap::new();
            map.insert("yes".to_string(), p);
            map.insert("no".to_string(), 1.0 - p);
            map
        } else {
            return Err(format!("forecasts json: {agent} needs probs or prob"));
        };
        out.push(Forecast { agent, probs });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_bin(agent: &str, p_yes: f64) -> Forecast {
        let mut probs = BTreeMap::new();
        probs.insert("yes".into(), p_yes);
        probs.insert("no".into(), 1.0 - p_yes);
        Forecast {
            agent: agent.into(),
            probs,
        }
    }

    #[test]
    fn binary_extremization_matches_exact_satopaa_logit_formula() {
        let forecasts = vec![mk_bin("a", 0.7), mk_bin("b", 0.6), mk_bin("c", 0.65)];
        let alpha = 2.0;
        let out = extremized_log_odds_pool(&forecasts, &BTreeMap::new(), alpha);
        let logit = |p: f64| (p / (1.0 - p)).ln();
        let mean_logit = (logit(0.7) + logit(0.6) + logit(0.65)) / 3.0;
        let expected_yes = 1.0 / (1.0 + (-alpha * mean_logit).exp());
        assert!((out.pooled["yes"] - expected_yes).abs() < 1e-9);
        assert!(out.pooled["yes"] > out.linear["yes"]);
        assert!(out.entropy_reduction_bits > 0.0);
        assert_eq!(out.leader.as_deref(), Some("yes"));
    }

    #[test]
    fn multiclass_and_weights_behave_consistently() {
        let raw = r#"[
            {"agent": "expert", "probs": {"a": 0.8, "b": 0.1, "c": 0.1}},
            {"agent": "novice", "probs": {"a": 0.2, "b": 0.6, "c": 0.2}}
        ]"#;
        let forecasts = forecasts_from_json(raw).unwrap();
        let mut weights = BTreeMap::new();
        weights.insert("expert".into(), 3.0);
        weights.insert("novice".into(), 1.0);
        let out = extremized_log_odds_pool(&forecasts, &weights, 1.5);
        assert_eq!(out.leader.as_deref(), Some("a"));
        let sum: f64 = out.pooled.values().sum();
        assert!((sum - 1.0).abs() < 1e-12);
    }

    #[test]
    fn non_finite_and_huge_weights_stay_finite() {
        let forecasts = vec![mk_bin("a", 0.7), mk_bin("b", 0.6), mk_bin("c", 0.2)];
        let mut weights = BTreeMap::new();
        weights.insert("a".into(), 1e308);
        weights.insert("b".into(), 1e308);
        weights.insert("c".into(), f64::NAN);
        let out = extremized_log_odds_pool(&forecasts, &weights, 2.0);
        assert_eq!(out.forecasters, 2);
        assert!(!out.weights.contains_key("c"));
        assert!(out.pooled.values().all(|v| v.is_finite()));
        let sum: f64 = out.pooled.values().sum();
        assert!((sum - 1.0).abs() < 1e-12, "{out:?}");
    }
}
