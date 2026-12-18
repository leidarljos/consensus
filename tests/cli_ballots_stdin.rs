//! `--ballots -` reads the ballot JSON from stdin.

use std::io::{ErrorKind, Write};
use std::process::{Command, Output, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_ljos-consensus")
}

const JSON: &str = r#"[{"agent":"a","choice":"x"},{"agent":"b","choice":"y"}]"#;
const PREDICTIONS: &str = r#"[{"agent":"a","expect":"x"},{"agent":"b","expect":"y"}]"#;
const SIGNED_TRUST: &str = r#"[{"from":"a","to":"b","weight":1},{"from":"b","to":"a","weight":1}]"#;

const BALLOTS_LINE: &str = "Error: --ballots: expected a JSON array of {\"agent\", \"choice\"}\n";

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).expect("utf-8")
}

fn run(args: &[&str], stdin: Option<&[u8]>) -> Output {
    run_env(args, stdin, None)
}

fn run_env(args: &[&str], stdin: Option<&[u8]>, path: Option<&str>) -> Output {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("RUST_BACKTRACE", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = path {
        cmd.env("PATH", path);
    }
    match stdin {
        None => cmd.stdin(Stdio::null()).output().expect("spawn"),
        Some(bytes) => {
            cmd.stdin(Stdio::piped());
            let mut child = cmd.spawn().expect("spawn");
            let mut pipe = child.stdin.take().expect("stdin");
            // A child that refuses before it reads stdin closes the pipe.
            if let Err(err) = pipe.write_all(bytes) {
                assert_eq!(err.kind(), ErrorKind::BrokenPipe, "write stdin: {err}");
            }
            drop(pipe);
            child.wait_with_output().expect("wait")
        }
    }
}

fn assert_same(inline_args: &[&str], dash_args: &[&str], raw: &str) {
    let inline = run(inline_args, None);
    let piped = run(dash_args, Some(raw.as_bytes()));
    assert!(
        inline.status.success(),
        "inline {}\n{}",
        inline_args.join(" "),
        text(&inline.stderr)
    );
    assert_eq!(
        piped.status.code(),
        inline.status.code(),
        "piped {}\n{}",
        dash_args.join(" "),
        text(&piped.stderr)
    );
    assert_eq!(piped.stdout, inline.stdout);
    assert_eq!(text(&piped.stderr), text(&inline.stderr));
}

fn assert_ballots_line(args: &[&str], stdin: &[u8]) {
    let out = run(args, Some(stdin));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert_eq!(text(&out.stderr), BALLOTS_LINE);
}

#[test]
fn dash_matches_inline_on_each_command() {
    assert_same(
        &["settle", "--ballots", JSON, "--trust", "[]"],
        &["settle", "--ballots", "-", "--trust", "[]"],
        JSON,
    );
    assert_same(
        &[
            "surprising",
            "--ballots",
            JSON,
            "--predictions",
            PREDICTIONS,
        ],
        &["surprising", "--ballots", "-", "--predictions", PREDICTIONS],
        JSON,
    );
    assert_same(
        &["signed", "--ballots", JSON, "--trust", SIGNED_TRUST],
        &["signed", "--ballots", "-", "--trust", SIGNED_TRUST],
        JSON,
    );
}

#[test]
fn a_trailing_newline_on_stdin_matches_inline() {
    let mut raw = JSON.to_string();
    raw.push('\n');
    assert_same(
        &["settle", "--ballots", JSON, "--trust", "[]"],
        &["settle", "--ballots", "-", "--trust", "[]"],
        &raw,
    );
}

#[test]
fn the_equals_form_matches_inline() {
    assert_same(
        &["settle", "--ballots", JSON, "--trust", "[]"],
        &["settle", "--ballots=-", "--trust", "[]"],
        JSON,
    );
}

#[test]
fn empty_stdin_matches_empty_inline_json() {
    let cases: [&[&str]; 3] = [
        &["settle", "--ballots", "-"],
        &["surprising", "--ballots", "-", "--predictions", "[]"],
        &["signed", "--ballots", "-", "--trust", "[]"],
    ];
    for args in cases {
        assert_ballots_line(args, b"");
        let inline: Vec<&str> = args
            .iter()
            .map(|arg| if *arg == "-" { "" } else { *arg })
            .collect();
        let left = run(&inline, None);
        assert_eq!(text(&left.stderr), BALLOTS_LINE, "{inline:?}");
        assert_eq!(left.status.code(), Some(1), "{inline:?}");
    }
}

#[test]
fn stdin_that_is_not_json_matches_inline() {
    let raw = "not json";
    let cases: [&[&str]; 3] = [
        &["settle", "--ballots", "-"],
        &["surprising", "--ballots", "-", "--predictions", "[]"],
        &["signed", "--ballots", "-", "--trust", "[]"],
    ];
    for args in cases {
        assert_ballots_line(args, raw.as_bytes());
        let inline: Vec<&str> = args
            .iter()
            .map(|arg| if *arg == "-" { raw } else { *arg })
            .collect();
        let left = run(&inline, None);
        assert_eq!(text(&left.stderr), BALLOTS_LINE, "{inline:?}");
        assert_eq!(left.stdout, run(args, Some(raw.as_bytes())).stdout);
    }
}

#[test]
fn a_non_utf8_byte_inside_a_string_is_refused() {
    let raw = b"[{\"agent\":\"a\",\"choice\":\"x\xff\"}]";
    assert_ballots_line(&["settle", "--ballots", "-"], raw);
}

#[test]
fn dash_with_capnp_in_is_a_usage_error() {
    let out = run(
        &["settle", "--ballots", "-", "--capnp-in"],
        Some(JSON.as_bytes()),
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert_eq!(
        text(&out.stderr),
        "error: --ballots -: stdin is the request of --capnp-in\n\
         Usage: ljos-consensus settle [OPTIONS]\n"
    );
    assert!(!text(&out.stderr).contains("Caused by"));
}

#[test]
fn inline_json_does_not_read_stdin() {
    let args = ["settle", "--ballots", JSON, "--trust", "[]"];
    let inline = run(&args, None);
    assert!(inline.status.success(), "{}", text(&inline.stderr));
    let other = br#"[{"agent":"z","choice":"no"}]"#;
    let piped = run(&args, Some(other));
    assert_eq!(piped.status.code(), inline.status.code());
    assert_eq!(piped.stdout, inline.stdout);
    assert_eq!(piped.stderr, inline.stderr);

    let capnp = run(&["settle", "--capnp-in", "--ballots", JSON], Some(b""));
    assert_eq!(capnp.status.code(), Some(1), "{}", text(&capnp.stderr));
    assert!(
        text(&capnp.stderr).contains("decode capnp SettleRequest"),
        "{}",
        text(&capnp.stderr)
    );
    assert!(!text(&capnp.stderr).contains("stdin is the request"));
}

#[test]
fn an_explicit_dash_wins_over_issue() {
    let inline = run(&["settle", "--ballots", JSON], None);
    assert!(inline.status.success(), "{}", text(&inline.stderr));
    let out = run_env(
        &["settle", "--issue", "proj-1", "--ballots", "-"],
        Some(JSON.as_bytes()),
        Some(""),
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(out.stdout, inline.stdout);
    assert!(!text(&out.stderr).contains("vissue"));
}

#[test]
fn help_names_stdin_on_each_ballots_flag() {
    let phrase = "JSON array of {agent, choice}, or - for stdin";
    for cmd in ["settle", "surprising", "signed"] {
        let out = Command::new(bin())
            .args([cmd, "--help"])
            .env("NO_COLOR", "1")
            .output()
            .expect("spawn");
        assert!(out.status.success(), "{cmd}");
        let page = text(&out.stdout);
        assert!(page.contains(phrase), "{cmd}\n{page}");
    }
}
