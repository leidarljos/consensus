//! CLI integration tests for Cap'n Proto wire output and input, plus NaN/inf hygiene.

use std::collections::BTreeMap;
use std::io::Write;
use std::process::{Command, Stdio};

use ljos_consensus::record::{calibrated_confidence, observe_confidence, ConfidenceBins};
use ljos_consensus::wire::{
    decode_correlation, decode_outcome, decode_reliability, decode_reputation, decode_rounds,
    decode_surprise, encode_settle_request, SettleRequestWire,
};
use ljos_consensus::Ballot;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_ljos-consensus")
}

#[test]
fn cli_capnp_round_trips_every_subcommand() {
    let ballots = r#"[{"agent":"a","choice":"ship"},{"agent":"b","choice":"hold"}]"#;
    let trust = r#"[{"from":"a","to":"b","weight":1},{"from":"b","to":"a","weight":4}]"#;

    let out = Command::new(bin())
        .args(["settle", "--ballots", ballots, "--trust", trust, "--capnp"])
        .output()
        .expect("spawn settle");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let outcome = decode_outcome(&out.stdout).expect("decode outcome");
    assert_eq!(outcome.options, vec!["hold", "ship"]);
    assert_eq!(outcome.shares.len(), 2);

    // --capnp-in + --capnp full binary pipeline
    let req = SettleRequestWire {
        ballots: vec![
            Ballot {
                agent: "a".into(),
                choice: "ship".into(),
            },
            Ballot {
                agent: "b".into(),
                choice: "hold".into(),
            },
        ],
        trust: vec![("a".into(), "b".into(), 1.0), ("b".into(), "a".into(), 4.0)],
        self_weight: 0.5,
        constant_self_trust: false,
        susceptibility: 1.0,
        anchors: BTreeMap::new(),
        discount: BTreeMap::new(),
        epsilon: None,
        epsilons: BTreeMap::new(),
        max_iter: None,
        tol: None,
        engine: "exact".into(),
    };
    let req_bytes = encode_settle_request(&req).expect("encode req");
    let mut child = Command::new(bin())
        .args(["settle", "--capnp-in", "--capnp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn settle --capnp-in");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&req_bytes)
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait settle");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let exact = decode_outcome(&out.stdout).expect("decode exact outcome");
    assert_eq!(exact.engine, "fj-exact");
    assert_eq!(exact.options, vec!["hold", "ship"]);

    // reputation --capnp
    let rep_out = Command::new(bin())
        .args(["reputation", "--trust", trust, "--capnp"])
        .output()
        .expect("spawn reputation");
    assert!(rep_out.status.success());
    let rep = decode_reputation(&rep_out.stdout).expect("decode reputation");
    assert!(rep.converged);
    assert_eq!(rep.standing.len(), 2);

    // reliability --capnp
    let items = r#"[[{"agent":"a","choice":"x"},{"agent":"b","choice":"x"}],[{"agent":"a","choice":"y"},{"agent":"b","choice":"y"}]]"#;
    let rel_out = Command::new(bin())
        .args(["reliability", "--items", items, "--capnp"])
        .output()
        .expect("spawn reliability");
    assert!(rel_out.status.success());
    let rel = decode_reliability(&rel_out.stdout).expect("decode reliability");
    assert_eq!(rel.items, 2);
    assert_eq!(rel.accuracy.len(), 2);

    // correlation --capnp
    let corr_out = Command::new(bin())
        .args(["correlation", "--items", items, "--capnp"])
        .output()
        .expect("spawn correlation");
    assert!(corr_out.status.success());
    let corr = decode_correlation(&corr_out.stdout).expect("decode correlation");
    assert_eq!(corr.items, 2);
    assert_eq!(corr.agents, vec!["a", "b"]);

    // surprising --capnp
    let preds = r#"[{"agent":"a","expect":{"ship":0.8,"hold":0.2}},{"agent":"b","expect":{"ship":0.2,"hold":0.8}}]"#;
    let surp_out = Command::new(bin())
        .args([
            "surprising",
            "--ballots",
            ballots,
            "--predictions",
            preds,
            "--capnp",
        ])
        .output()
        .expect("spawn surprising");
    assert!(surp_out.status.success());
    let surp = decode_surprise(&surp_out.stdout).expect("decode surprise");
    assert_eq!(surp.predictors, 2);

    // rounds --capnp
    let rds_out = Command::new(bin())
        .args([
            "rounds",
            "--agents",
            "a,b",
            "--susceptibility",
            "0.5",
            "--capnp",
        ])
        .output()
        .expect("spawn rounds");
    assert!(rds_out.status.success());
    let rds = decode_rounds(&rds_out.stdout).expect("decode rounds");
    assert_eq!(rds.agents, 2);
    assert!(rds.predicted_rounds.is_some());
}

#[test]
fn non_finite_confidence_does_not_corrupt_bin_zero() {
    let bins = observe_confidence(&ConfidenceBins::default(), 0.0, true);
    let after_nan = observe_confidence(&bins, f64::NAN, false);
    assert_eq!(after_nan.bins, bins.bins);
    assert_eq!(calibrated_confidence(&after_nan, f64::NAN), 0.0);
    assert_eq!(calibrated_confidence(&after_nan, f64::INFINITY), 0.0);
    assert!((calibrated_confidence(&after_nan, 0.0) - 1.0).abs() < 1e-12);
}

#[test]
fn seldon_rejects_non_finite_opinion() {
    let dir =
        std::env::temp_dir().join(format!("ljos-consensus-nan-seldon-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("opinions_1.txt"), "0, NaN\n1, 0.5\n").unwrap();
    let err =
        ljos_consensus::seldon::parse_opinions_dir(&dir, &["hold".into(), "ship".into()], 10, 1e-6)
            .unwrap_err();
    assert!(err.to_string().contains("non-finite"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}
