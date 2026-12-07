//! Cap'n Proto wire encoding and decoding for `ljos-consensus`.
//!
//! Covers every CLI output (`Outcome`, `Surprise`, `Correlation`, reputation,
//! reliability, rounds) and `SettleRequest` input so callers (`ljos` and
//! sibling crates) can exchange binary Cap'n Proto messages instead of JSON.

use std::collections::BTreeMap;
use std::io::Cursor;

use capnp::message::{Builder, ReaderOptions};
use capnp::serialize;

use crate::consensus_capnp;
use crate::correlation::Correlation;
use crate::{Ballot, Cluster, Outcome, Prediction, Surprise};

/// Wire representation of `ljos-consensus reputation`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReputationWire {
    pub alpha: f64,
    pub converged: bool,
    pub rounds: usize,
    pub standing: BTreeMap<String, f64>,
    pub unrated: Vec<String>,
}

/// Wire representation of `ljos-consensus reliability`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReliabilityWire {
    pub items: usize,
    pub rounds: usize,
    pub accuracy: BTreeMap<String, f64>,
}

/// Wire representation of `ljos-consensus rounds`.
#[derive(Debug, Clone, PartialEq)]
pub struct RoundsWire {
    pub agents: usize,
    pub bound: f64,
    pub tol: f64,
    pub predicted_rounds: Option<usize>,
    pub note: Option<String>,
}

/// Wire representation of a `settle` request sent over Cap'n Proto.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettleRequestWire {
    pub ballots: Vec<Ballot>,
    pub trust: Vec<(String, String, f64)>,
    pub self_weight: f64,
    pub constant_self_trust: bool,
    pub susceptibility: f64,
    pub anchors: BTreeMap<String, f64>,
    pub discount: BTreeMap<String, f64>,
    pub epsilon: Option<f64>,
    pub epsilons: BTreeMap<String, f64>,
    pub max_iter: Option<usize>,
    pub tol: Option<f64>,
    pub engine: String,
}

fn message_bytes(builder: &Builder<capnp::message::HeapAllocator>) -> capnp::Result<Vec<u8>> {
    let mut buf = Vec::new();
    serialize::write_message(&mut buf, builder)?;
    Ok(buf)
}

fn write_named_floats(
    mut list: capnp::struct_list::Builder<'_, consensus_capnp::named_float::Owned>,
    map: &BTreeMap<String, f64>,
) {
    for (i, (k, v)) in map.iter().enumerate() {
        let mut entry = list.reborrow().get(i as u32);
        entry.set_name(k);
        entry.set_value(*v);
    }
}

fn read_named_floats(
    list: capnp::struct_list::Reader<'_, consensus_capnp::named_float::Owned>,
) -> capnp::Result<BTreeMap<String, f64>> {
    let mut out = BTreeMap::new();
    for entry in list.iter() {
        out.insert(entry.get_name()?.to_str()?.to_string(), entry.get_value());
    }
    Ok(out)
}

/// Encode a settled [`Outcome`] as a Cap'n Proto message.
pub fn encode_outcome(outcome: &Outcome) -> capnp::Result<Vec<u8>> {
    let mut message = Builder::new_default();
    {
        let mut out = message.init_root::<consensus_capnp::outcome::Builder<'_>>();
        {
            let mut opts = out.reborrow().init_options(outcome.options.len() as u32);
            for (i, o) in outcome.options.iter().enumerate() {
                opts.set(i as u32, o);
            }
        }
        {
            let mut shares = out.reborrow().init_shares(outcome.shares.len() as u32);
            for (i, s) in outcome.shares.iter().enumerate() {
                shares.set(i as u32, *s);
            }
        }
        out.set_rounds(outcome.rounds as u64);
        out.set_settled(outcome.settled);
        out.set_converged(outcome.converged);
        out.set_residual(outcome.residual);
        out.set_engine(&outcome.engine);
        out.set_polarization(outcome.polarization);
        out.set_disagreement(outcome.disagreement);
        {
            let mut agents = out.reborrow().init_agents(outcome.agents.len() as u32);
            for (i, a) in outcome.agents.iter().enumerate() {
                agents.set(i as u32, a);
            }
        }
        {
            let mut infl = out
                .reborrow()
                .init_influence(outcome.influence.len() as u32);
            for (i, w) in outcome.influence.iter().enumerate() {
                infl.set(i as u32, *w);
            }
        }
        out.set_effective_voters(outcome.effective_voters);
        out.set_margin(outcome.margin);
        out.set_tie(outcome.tie);
        {
            let mut clusters = out.reborrow().init_clusters(outcome.clusters.len() as u32);
            for (i, c) in outcome.clusters.iter().enumerate() {
                let mut cb = clusters.reborrow().get(i as u32);
                {
                    let mut ca = cb.reborrow().init_agents(c.agents.len() as u32);
                    for (j, a) in c.agents.iter().enumerate() {
                        ca.set(j as u32, a);
                    }
                }
                {
                    let mut cp = cb.reborrow().init_position(c.position.len() as u32);
                    for (j, p) in c.position.iter().enumerate() {
                        cp.set(j as u32, *p);
                    }
                }
            }
        }
        if let Some(note) = &outcome.note {
            out.set_has_note(true);
            out.set_note(note);
        }
    }
    message_bytes(&message)
}

/// Decode a Cap'n Proto [`Outcome`].
pub fn decode_outcome(bytes: &[u8]) -> capnp::Result<Outcome> {
    let reader = serialize::read_message(&mut Cursor::new(bytes), ReaderOptions::new())?;
    let root = reader.get_root::<consensus_capnp::outcome::Reader<'_>>()?;
    let mut options = Vec::new();
    for o in root.get_options()?.iter() {
        options.push(o?.to_str()?.to_string());
    }
    let shares: Vec<f64> = root.get_shares()?.iter().collect();
    let mut agents = Vec::new();
    for a in root.get_agents()?.iter() {
        agents.push(a?.to_str()?.to_string());
    }
    let influence: Vec<f64> = root.get_influence()?.iter().collect();
    let mut clusters = Vec::new();
    for c in root.get_clusters()?.iter() {
        let mut c_agents = Vec::new();
        for a in c.get_agents()?.iter() {
            c_agents.push(a?.to_str()?.to_string());
        }
        let position: Vec<f64> = c.get_position()?.iter().collect();
        clusters.push(Cluster {
            agents: c_agents,
            position,
        });
    }
    let note = if root.get_has_note() {
        Some(root.get_note()?.to_str()?.to_string())
    } else {
        None
    };
    Ok(Outcome {
        options,
        shares,
        rounds: root.get_rounds() as usize,
        settled: root.get_settled(),
        converged: root.get_converged(),
        residual: root.get_residual(),
        engine: root.get_engine()?.to_str()?.to_string(),
        polarization: root.get_polarization(),
        disagreement: root.get_disagreement(),
        agents,
        influence,
        effective_voters: root.get_effective_voters(),
        margin: root.get_margin(),
        tie: root.get_tie(),
        clusters,
        note,
    })
}

/// Encode a [`Surprise`] report as a Cap'n Proto message.
pub fn encode_surprise(s: &Surprise) -> capnp::Result<Vec<u8>> {
    let mut message = Builder::new_default();
    {
        let mut out = message.init_root::<consensus_capnp::surprise::Builder<'_>>();
        {
            let mut opts = out.reborrow().init_options(s.options.len() as u32);
            for (i, o) in s.options.iter().enumerate() {
                opts.set(i as u32, o);
            }
        }
        {
            let mut actual = out.reborrow().init_actual(s.actual.len() as u32);
            for (i, v) in s.actual.iter().enumerate() {
                actual.set(i as u32, *v);
            }
        }
        {
            let mut pred = out.reborrow().init_predicted(s.predicted.len() as u32);
            for (i, v) in s.predicted.iter().enumerate() {
                pred.set(i as u32, *v);
            }
        }
        {
            let mut surp = out.reborrow().init_surprise(s.surprise.len() as u32);
            for (i, v) in s.surprise.iter().enumerate() {
                surp.set(i as u32, *v);
            }
        }
        out.set_margin(s.margin);
        out.set_tie(s.tie);
        if let Some(ans) = &s.answer {
            out.set_has_answer(true);
            out.set_answer(ans);
        }
        out.set_predictors(s.predictors as u64);
        {
            let mut ignored = out.reborrow().init_ignored(s.ignored.len() as u32);
            for (i, line) in s.ignored.iter().enumerate() {
                ignored.set(i as u32, line);
            }
        }
    }
    message_bytes(&message)
}

/// Decode a Cap'n Proto [`Surprise`] report.
pub fn decode_surprise(bytes: &[u8]) -> capnp::Result<Surprise> {
    let reader = serialize::read_message(&mut Cursor::new(bytes), ReaderOptions::new())?;
    let root = reader.get_root::<consensus_capnp::surprise::Reader<'_>>()?;
    let mut options = Vec::new();
    for o in root.get_options()?.iter() {
        options.push(o?.to_str()?.to_string());
    }
    let actual: Vec<f64> = root.get_actual()?.iter().collect();
    let predicted: Vec<f64> = root.get_predicted()?.iter().collect();
    let surprise: Vec<f64> = root.get_surprise()?.iter().collect();
    let answer = if root.get_has_answer() {
        Some(root.get_answer()?.to_str()?.to_string())
    } else {
        None
    };
    let mut ignored = Vec::new();
    for line in root.get_ignored()?.iter() {
        ignored.push(line?.to_str()?.to_string());
    }
    Ok(Surprise {
        options,
        actual,
        predicted,
        surprise,
        margin: root.get_margin(),
        tie: root.get_tie(),
        answer,
        predictors: root.get_predictors() as usize,
        ignored,
    })
}

/// Encode a [`Correlation`] reading as a Cap'n Proto message.
pub fn encode_correlation(c: &Correlation) -> capnp::Result<Vec<u8>> {
    let mut message = Builder::new_default();
    {
        let mut out = message.init_root::<consensus_capnp::correlation::Builder<'_>>();
        {
            let mut agents = out.reborrow().init_agents(c.agents.len() as u32);
            for (i, a) in c.agents.iter().enumerate() {
                agents.set(i as u32, a);
            }
        }
        {
            let mut rows = out.reborrow().init_rho(c.rho.len() as u32);
            for (i, row) in c.rho.iter().enumerate() {
                let mut rb = rows.reborrow().get(i as u32).init_values(row.len() as u32);
                for (j, v) in row.iter().enumerate() {
                    rb.set(j as u32, *v);
                }
            }
        }
        {
            let mut rows = out.reborrow().init_shared(c.shared.len() as u32);
            for (i, row) in c.shared.iter().enumerate() {
                let mut rb = rows.reborrow().get(i as u32).init_values(row.len() as u32);
                for (j, v) in row.iter().enumerate() {
                    rb.set(j as u32, *v as u64);
                }
            }
        }
        out.set_gate(c.gate);
        write_named_floats(
            out.reborrow().init_discount(c.discount.len() as u32),
            &c.discount,
        );
        out.set_effective_voters(c.effective_voters);
        out.set_independent_voters(c.independent_voters);
        out.set_items(c.items as u64);
        out.set_named(c.named as u64);
    }
    message_bytes(&message)
}

/// Decode a Cap'n Proto [`Correlation`] reading.
pub fn decode_correlation(bytes: &[u8]) -> capnp::Result<Correlation> {
    let reader = serialize::read_message(&mut Cursor::new(bytes), ReaderOptions::new())?;
    let root = reader.get_root::<consensus_capnp::correlation::Reader<'_>>()?;
    let mut agents = Vec::new();
    for a in root.get_agents()?.iter() {
        agents.push(a?.to_str()?.to_string());
    }
    let mut rho = Vec::new();
    for row in root.get_rho()?.iter() {
        rho.push(row.get_values()?.iter().collect());
    }
    let mut shared = Vec::new();
    for row in root.get_shared()?.iter() {
        shared.push(row.get_values()?.iter().map(|v| v as usize).collect());
    }
    Ok(Correlation {
        agents,
        rho,
        shared,
        gate: root.get_gate(),
        discount: read_named_floats(root.get_discount()?)?,
        effective_voters: root.get_effective_voters(),
        independent_voters: root.get_independent_voters(),
        items: root.get_items() as usize,
        named: root.get_named() as usize,
    })
}

/// Encode a [`ReputationWire`] result as a Cap'n Proto message.
pub fn encode_reputation(r: &ReputationWire) -> capnp::Result<Vec<u8>> {
    let mut message = Builder::new_default();
    {
        let mut out = message.init_root::<consensus_capnp::reputation_result::Builder<'_>>();
        out.set_alpha(r.alpha);
        out.set_converged(r.converged);
        out.set_rounds(r.rounds as u64);
        write_named_floats(
            out.reborrow().init_standing(r.standing.len() as u32),
            &r.standing,
        );
        {
            let mut unrated = out.reborrow().init_unrated(r.unrated.len() as u32);
            for (i, u) in r.unrated.iter().enumerate() {
                unrated.set(i as u32, u);
            }
        }
    }
    message_bytes(&message)
}

/// Decode a Cap'n Proto [`ReputationWire`] result.
pub fn decode_reputation(bytes: &[u8]) -> capnp::Result<ReputationWire> {
    let reader = serialize::read_message(&mut Cursor::new(bytes), ReaderOptions::new())?;
    let root = reader.get_root::<consensus_capnp::reputation_result::Reader<'_>>()?;
    let mut unrated = Vec::new();
    for u in root.get_unrated()?.iter() {
        unrated.push(u?.to_str()?.to_string());
    }
    Ok(ReputationWire {
        alpha: root.get_alpha(),
        converged: root.get_converged(),
        rounds: root.get_rounds() as usize,
        standing: read_named_floats(root.get_standing()?)?,
        unrated,
    })
}

/// Encode a [`ReliabilityWire`] result as a Cap'n Proto message.
pub fn encode_reliability(r: &ReliabilityWire) -> capnp::Result<Vec<u8>> {
    let mut message = Builder::new_default();
    {
        let mut out = message.init_root::<consensus_capnp::reliability_result::Builder<'_>>();
        out.set_items(r.items as u64);
        out.set_rounds(r.rounds as u64);
        write_named_floats(
            out.reborrow().init_accuracy(r.accuracy.len() as u32),
            &r.accuracy,
        );
    }
    message_bytes(&message)
}

/// Decode a Cap'n Proto [`ReliabilityWire`] result.
pub fn decode_reliability(bytes: &[u8]) -> capnp::Result<ReliabilityWire> {
    let reader = serialize::read_message(&mut Cursor::new(bytes), ReaderOptions::new())?;
    let root = reader.get_root::<consensus_capnp::reliability_result::Reader<'_>>()?;
    Ok(ReliabilityWire {
        items: root.get_items() as usize,
        rounds: root.get_rounds() as usize,
        accuracy: read_named_floats(root.get_accuracy()?)?,
    })
}

/// Encode a [`RoundsWire`] report as a Cap'n Proto message.
pub fn encode_rounds(r: &RoundsWire) -> capnp::Result<Vec<u8>> {
    let mut message = Builder::new_default();
    {
        let mut out = message.init_root::<consensus_capnp::rounds_report::Builder<'_>>();
        out.set_agents(r.agents as u64);
        out.set_bound(r.bound);
        out.set_tol(r.tol);
        if let Some(p) = r.predicted_rounds {
            out.set_has_predicted_rounds(true);
            out.set_predicted_rounds(p as u64);
        }
        if let Some(note) = &r.note {
            out.set_has_note(true);
            out.set_note(note);
        }
    }
    message_bytes(&message)
}

/// Decode a Cap'n Proto [`RoundsWire`] report.
pub fn decode_rounds(bytes: &[u8]) -> capnp::Result<RoundsWire> {
    let reader = serialize::read_message(&mut Cursor::new(bytes), ReaderOptions::new())?;
    let root = reader.get_root::<consensus_capnp::rounds_report::Reader<'_>>()?;
    let predicted_rounds = root
        .get_has_predicted_rounds()
        .then_some(root.get_predicted_rounds() as usize);
    let note = if root.get_has_note() {
        Some(root.get_note()?.to_str()?.to_string())
    } else {
        None
    };
    Ok(RoundsWire {
        agents: root.get_agents() as usize,
        bound: root.get_bound(),
        tol: root.get_tol(),
        predicted_rounds,
        note,
    })
}

/// Encode a [`SettleRequestWire`] as a Cap'n Proto message.
pub fn encode_settle_request(req: &SettleRequestWire) -> capnp::Result<Vec<u8>> {
    let mut message = Builder::new_default();
    {
        let mut out = message.init_root::<consensus_capnp::settle_request::Builder<'_>>();
        {
            let mut ballots = out.reborrow().init_ballots(req.ballots.len() as u32);
            for (i, b) in req.ballots.iter().enumerate() {
                let mut bb = ballots.reborrow().get(i as u32);
                bb.set_agent(&b.agent);
                bb.set_choice(&b.choice);
            }
        }
        {
            let mut trust = out.reborrow().init_trust(req.trust.len() as u32);
            for (i, (from, to, weight)) in req.trust.iter().enumerate() {
                let mut tb = trust.reborrow().get(i as u32);
                tb.set_from(from);
                tb.set_to(to);
                tb.set_weight(*weight);
            }
        }
        out.set_self_weight(req.self_weight);
        out.set_constant_self_trust(req.constant_self_trust);
        out.set_susceptibility(req.susceptibility);
        write_named_floats(
            out.reborrow().init_anchors(req.anchors.len() as u32),
            &req.anchors,
        );
        write_named_floats(
            out.reborrow().init_discount(req.discount.len() as u32),
            &req.discount,
        );
        if let Some(eps) = req.epsilon {
            out.set_has_epsilon(true);
            out.set_epsilon(eps);
        }
        write_named_floats(
            out.reborrow().init_epsilons(req.epsilons.len() as u32),
            &req.epsilons,
        );
        if let Some(m) = req.max_iter {
            out.set_has_max_iter(true);
            out.set_max_iter(m as u64);
        }
        if let Some(t) = req.tol {
            out.set_has_tol(true);
            out.set_tol(t);
        }
        out.set_engine(&req.engine);
    }
    message_bytes(&message)
}

/// Decode a Cap'n Proto [`SettleRequestWire`].
pub fn decode_settle_request(bytes: &[u8]) -> capnp::Result<SettleRequestWire> {
    let reader = serialize::read_message(&mut Cursor::new(bytes), ReaderOptions::new())?;
    let root = reader.get_root::<consensus_capnp::settle_request::Reader<'_>>()?;
    let mut ballots = Vec::new();
    for b in root.get_ballots()?.iter() {
        ballots.push(Ballot {
            agent: b.get_agent()?.to_str()?.to_string(),
            choice: b.get_choice()?.to_str()?.to_string(),
        });
    }
    let mut trust = Vec::new();
    for t in root.get_trust()?.iter() {
        trust.push((
            t.get_from()?.to_str()?.to_string(),
            t.get_to()?.to_str()?.to_string(),
            t.get_weight(),
        ));
    }
    Ok(SettleRequestWire {
        ballots,
        trust,
        self_weight: root.get_self_weight(),
        constant_self_trust: root.get_constant_self_trust(),
        susceptibility: root.get_susceptibility(),
        anchors: read_named_floats(root.get_anchors()?)?,
        discount: read_named_floats(root.get_discount()?)?,
        epsilon: root.get_has_epsilon().then_some(root.get_epsilon()),
        epsilons: read_named_floats(root.get_epsilons()?)?,
        max_iter: root
            .get_has_max_iter()
            .then_some(root.get_max_iter() as usize),
        tol: root.get_has_tol().then_some(root.get_tol()),
        engine: root.get_engine()?.to_str()?.to_string(),
    })
}

/// Encode a single [`Prediction`] as a Cap'n Proto message.
pub fn encode_prediction(p: &Prediction) -> capnp::Result<Vec<u8>> {
    let mut message = Builder::new_default();
    {
        let mut out = message.init_root::<consensus_capnp::prediction::Builder<'_>>();
        out.set_agent(&p.agent);
        write_named_floats(
            out.reborrow().init_expect(p.expect.len() as u32),
            &p.expect,
        );
    }
    message_bytes(&message)
}

/// Decode a Cap'n Proto [`Prediction`].
pub fn decode_prediction(bytes: &[u8]) -> capnp::Result<Prediction> {
    let reader = serialize::read_message(&mut Cursor::new(bytes), ReaderOptions::new())?;
    let root = reader.get_root::<consensus_capnp::prediction::Reader<'_>>()?;
    Ok(Prediction {
        agent: root.get_agent()?.to_str()?.to_string(),
        expect: read_named_floats(root.get_expect()?)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{settle_with, Opts};

    #[test]
    fn outcome_and_settle_request_round_trip() {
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
        let trust = vec![("a".into(), "b".into(), 1.0), ("b".into(), "a".into(), 4.0)];
        let outcome = settle_with(&ballots, &trust, &Opts::default());
        let bytes = encode_outcome(&outcome).expect("encode outcome");
        let back = decode_outcome(&bytes).expect("decode outcome");
        assert_eq!(back.options, outcome.options);
        assert_eq!(back.shares, outcome.shares);
        assert_eq!(back.rounds, outcome.rounds);
        assert_eq!(back.settled, outcome.settled);
        assert_eq!(back.converged, outcome.converged);
        assert_eq!(back.engine, outcome.engine);
        assert_eq!(back.agents, outcome.agents);
        assert_eq!(back.influence, outcome.influence);
        assert_eq!(back.tie, outcome.tie);

        let req = SettleRequestWire {
            ballots: ballots.clone(),
            trust: trust.clone(),
            self_weight: 0.5,
            constant_self_trust: false,
            susceptibility: 0.8,
            anchors: BTreeMap::from([("a".into(), 0.25)]),
            discount: BTreeMap::from([("b".into(), 0.5)]),
            epsilon: None,
            epsilons: BTreeMap::new(),
            max_iter: Some(100),
            tol: Some(1e-9),
            engine: "exact".into(),
        };
        let req_bytes = encode_settle_request(&req).expect("encode req");
        let req_back = decode_settle_request(&req_bytes).expect("decode req");
        assert_eq!(req_back, req);
    }

    #[test]
    fn surprise_correlation_reputation_reliability_rounds_round_trip() {
        let surp = Surprise {
            options: vec!["hold".into(), "ship".into()],
            actual: vec![0.4, 0.6],
            predicted: vec![0.5, 0.5],
            surprise: vec![-0.1, 0.1],
            margin: 0.2,
            tie: false,
            answer: Some("ship".into()),
            predictors: 2,
            ignored: vec!["ghost: no ballot".into()],
        };
        let back = decode_surprise(&encode_surprise(&surp).unwrap()).unwrap();
        assert_eq!(back.answer, surp.answer);
        assert_eq!(back.ignored, surp.ignored);
        assert_eq!(back.predictors, 2);

        let corr = Correlation {
            agents: vec!["a".into(), "b".into()],
            rho: vec![vec![1.0, 0.5], vec![0.5, 1.0]],
            shared: vec![vec![4, 4], vec![4, 4]],
            gate: 0.05,
            discount: BTreeMap::from([("a".into(), 0.66), ("b".into(), 0.66)]),
            effective_voters: 1.5,
            independent_voters: 1.32,
            items: 4,
            named: 4,
        };
        let cback = decode_correlation(&encode_correlation(&corr).unwrap()).unwrap();
        assert_eq!(cback.agents, corr.agents);
        assert_eq!(cback.shared, corr.shared);
        assert_eq!(cback.discount, corr.discount);

        let rep = ReputationWire {
            alpha: 0.15,
            converged: true,
            rounds: 12,
            standing: BTreeMap::from([("a".into(), 0.6), ("b".into(), 0.4)]),
            unrated: vec!["c".into()],
        };
        assert_eq!(
            decode_reputation(&encode_reputation(&rep).unwrap()).unwrap(),
            rep
        );

        let rel = ReliabilityWire {
            items: 5,
            rounds: 3,
            accuracy: BTreeMap::from([("a".into(), 0.8)]),
        };
        assert_eq!(
            decode_reliability(&encode_reliability(&rel).unwrap()).unwrap(),
            rel
        );

        let rds = RoundsWire {
            agents: 3,
            bound: 0.5,
            tol: 1e-9,
            predicted_rounds: Some(31),
            note: None,
        };
        assert_eq!(decode_rounds(&encode_rounds(&rds).unwrap()).unwrap(), rds);
    }
}
