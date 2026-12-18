//! `ljos-consensus settle`: DeGroot here; `seldon` on PATH is the ODE.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Output, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use ljos_consensus::seldon::{parse_opinions_dir, seldon_absent_line, write_seldon_inputs};
use ljos_consensus::wire::{
    decode_settle_request, encode_correlation, encode_outcome, encode_reliability,
    encode_reputation, encode_rounds, encode_surprise, ReliabilityWire, ReputationWire, RoundsWire,
};
use ljos_consensus::{
    anchors_from_json, ballots_from_json, fj_contraction_bound, fj_rounds_to_tol, one_ballot_each,
    settle_energy, settle_exact, settle_with, trust_from_json, Ballot, Opts, SelfTrust,
};

#[derive(Parser)]
#[command(
    name = "ljos-consensus",
    version,
    about = "DeGroot / Friedkin–Johnsen; Seldon ODE when present"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Weigh ballots on a trust graph and print the shares.
    ///
    /// `--ballots` is JSON. `--issue` reads `vissue vote ID --json` when
    /// `--ballots` is absent.
    Settle {
        /// Tracker issue id. Ballots come from `vissue vote ID --json` when `--ballots` is absent.
        #[arg(long)]
        issue: Option<String>,
        /// JSON array of {agent, choice}, or - for stdin
        #[arg(long)]
        ballots: Option<String>,
        /// JSON array of `{from, to, weight}` objects or `[from, to, weight]` tuples.
        #[arg(long)]
        trust: Option<String>,
        /// Write Seldon inputs under `--out` and exec `seldon`. When `seldon`
        /// is not on PATH, the files are still written and the command that
        /// runs them is printed. Without `--out`, nothing is written.
        #[arg(long)]
        seldon: bool,
        /// Directory for the files `--seldon` writes. Required with `--seldon`.
        #[arg(long)]
        out: Option<PathBuf>,
        /// A voter's weight on its own ballot when its row does not say:
        /// the fallback under `--self-trust earned`, every voter's under
        /// `constant`.
        #[arg(long, default_value_t = 0.5)]
        self_weight: f64,
        /// `earned` (the default): a voter weighs itself as the others
        /// weigh it. With no voter anchored and no discount, the rows
        /// `learn` and `calibrate` write then settle as the weighted vote
        /// they describe. `constant`: `--self-weight` for every voter.
        #[arg(long, value_enum, default_value_t = SelfTrustArg::Earned)]
        self_trust: SelfTrustArg,
        /// JSON object of agent to the share of its inbound weight it keeps:
        /// `correlation`'s `discount`, under which exact clones count as one
        /// voice.
        #[arg(long)]
        discount_of: Option<String>,
        /// How far a voter not named in `--susceptibility-of` moves off its ballot, in [0, 1].
        #[arg(long, default_value_t = 1.0)]
        susceptibility: f64,
        /// JSON object of agent to susceptibility: a persona's own anchor.
        #[arg(long)]
        susceptibility_of: Option<String>,
        /// Bounded confidence instead of the trust graph: each voter averages
        /// only voters within this L1 distance of its own opinion.
        #[arg(long)]
        epsilon: Option<f64>,
        /// JSON object of agent to its own confidence bound.
        #[arg(long)]
        epsilon_of: Option<String>,
        #[arg(long, help = per_engine("Rounds before an unconverged settle stops", Opts::default().max_iter, UNBOUNDED_MAX_ITER))]
        max_iter: Option<usize>,
        #[arg(long, help = format!("The distance a settle stops within. Default: {:?}, as Opts::default derives it, for every engine", Opts::default().tol))]
        tol: Option<f64>,
        /// `iterate` (the default): the DeGroot / Friedkin-Johnsen fixed point by iteration, stopped on a bound. `exact`: the closed-form fixed point. `energy`: the minimum of the Friedkin-Johnsen energy under a constant `--self-weight` and no discount, found by rgmin; the influence is symmetrised.
        #[arg(long, value_enum, default_value_t = Engine::Iterate)]
        engine: Engine,
        /// Write the outcome as a binary Cap'n Proto message on stdout.
        #[arg(long)]
        capnp: bool,
        /// Read a Cap'n Proto SettleRequest from stdin instead of JSON flags.
        #[arg(long)]
        capnp_in: bool,
    },
    /// How much the voters share their mistakes.
    ///
    /// The correlation of whether each was right, over a project's history.
    /// Truth is the named outcome, else the Dawid-Skene answer. Prints each
    /// voter's discount for `settle --discount-of`, and the count of
    /// independent voices.
    Correlation {
        /// JSON array of items, each an array of {agent, choice}.
        #[arg(long)]
        items: Option<String>,
        /// JSON array, one per item, of the outcome it named or null.
        #[arg(long)]
        truths: Option<String>,
        /// Read every issue of this tracker project that has two or more
        /// ballots.
        #[arg(long)]
        project: Option<String>,
        /// A pair counts only when Fisher's one-sided exact test of
        /// independence passes it at this level. 1 counts every positive
        /// reading.
        #[arg(long, default_value_t = ljos_consensus::correlation::INDEPENDENCE_LEVEL)]
        gate: f64,
        // Twenty is the budget, not the round where the seeded panels stop.
        // On the panels `examples/synthetic_voters.rs` builds (9 voters, 400
        // questions, 20 seeds, both profiles) the step at round 20 is still
        // as large as 3.8e-3, and an accuracy moves by up to 0.081 between
        // round 20 and the round where the step falls under the unit
        // roundoff, 1052 from the majority vote. CPU only, one pinned core
        // of an 8-core 2.4 GHz Xeon (family 6, model 207), at b353e05.
        // Raising the budget would rewrite the accuracies a board stores.
        /// Dawid-Skene rounds for an item that names no outcome.
        #[arg(long, default_value_t = 20)]
        rounds: usize,
        /// Accepted and ignored, so calls that still pass it run: the exact
        /// test holds its level on any count of shared items.
        #[arg(long, hide = true)]
        min_shared: Option<usize>,
        /// Write the correlation reading as a binary Cap'n Proto message on stdout.
        #[arg(long)]
        capnp: bool,
    },
    /// The surprisingly popular answer.
    ///
    /// Prelec, Seung and McCoy (doi:10.1038/nature21054): ballots plus each
    /// voter's forecast of the others' shares. The answer is the option whose
    /// actual share most exceeds its predicted share.
    Surprising {
        /// Tracker issue id. Ballots come from `vissue vote ID --json` when `--ballots` is absent.
        #[arg(long)]
        issue: Option<String>,
        /// JSON array of {agent, choice}, or - for stdin
        #[arg(long)]
        ballots: Option<String>,
        /// JSON array of {agent, expect}, expect an option or {option: share}
        #[arg(long)]
        predictions: String,
        /// Write the surprise reading as a binary Cap'n Proto message on stdout.
        #[arg(long)]
        capnp: bool,
    },
    /// A global standing per voter from the trust rows.
    ///
    /// EigenTrust (Kamvar, Schlosser and Garcia-Molina, doi:10.1145/775152.775242).
    Reputation {
        /// JSON array of `{from, to, weight}` objects or `[from, to, weight]` tuples.
        #[arg(long)]
        trust: String,
        /// Agents to stand; the rows' names when absent.
        #[arg(long)]
        agents: Option<String>,
        /// Pull toward a uniform pre-trust; the floor a voter nobody weighs keeps.
        #[arg(long, default_value_t = 0.15, value_parser = finite_alpha, allow_hyphen_values = true)]
        alpha: f64,
        /// Write the reputation result as a binary Cap'n Proto message on stdout.
        #[arg(long)]
        capnp: bool,
    },
    /// Estimate each voter's reliability from many items with no known truth.
    ///
    /// Dawid and Skene (doi:10.2307/2346806): EM over the items' hidden
    /// answers and the voters' accuracies. Prints a JSON object of voter to
    /// accuracy, plus the number of items used.
    Reliability {
        /// JSON array of items, each an array of {agent, choice}.
        #[arg(long)]
        items: Option<String>,
        /// Read every issue of this tracker project that has two or more
        /// ballots, through `vissue list --json` and `vissue vote --json`.
        #[arg(long)]
        project: Option<String>,
        // Twenty is the budget, not the round where the seeded panels stop.
        // On the panels `examples/synthetic_voters.rs` builds (9 voters, 400
        // questions, 20 seeds, both profiles) the step at round 20 is still
        // as large as 3.8e-3, and an accuracy moves by up to 0.081 between
        // round 20 and the round where the step falls under the unit
        // roundoff, 1052 from the majority vote. CPU only, one pinned core
        // of an 8-core 2.4 GHz Xeon (family 6, model 207), at b353e05.
        // Raising the budget would rewrite the accuracies a board stores.
        /// EM rounds over the items' hidden answers and the voters' accuracies.
        #[arg(long, default_value_t = 20)]
        rounds: usize,
        /// Write the reliability result as a binary Cap'n Proto message on stdout.
        #[arg(long)]
        capnp: bool,
    },
    /// The contraction bound of an anchored settle, and the round count it guarantees.
    ///
    /// `max s_i` over the voters, and `1 + ceil(ln(tol) / ln(bound))` rounds
    /// to reach `tol`. A pure DeGroot panel reports no count, only the bound
    /// of one: size `--max-iter` by judgement, since convergence there is
    /// asymptotic. See `docs/orgmode/derivation.org`.
    Rounds {
        /// Comma-separated voters the bound covers. This command reads no trust rows, so the names are given here.
        #[arg(long)]
        agents: String,
        /// Susceptibility of a voter not named in `--susceptibility-of`, in [0, 1].
        #[arg(long, default_value_t = 1.0)]
        susceptibility: f64,
        /// JSON object of agent to susceptibility: a persona's own anchor.
        #[arg(long)]
        susceptibility_of: Option<String>,
        /// The distance the predicted round count is guaranteed to reach.
        #[arg(long, default_value_t = Opts::default().tol)]
        tol: f64,
        /// Write the rounds report as a binary Cap'n Proto message on stdout.
        #[arg(long)]
        capnp: bool,
    },
    /// Ground-truth-free peer prediction via Determinant Mutual Information (DMI).
    ///
    /// Kong (STOC 2020 / JACM 2024): scores each voter by the averaged product
    /// of disjoint-split contingency matrix determinants, flagging constant
    /// or signal-free voters at zero.
    PeerScore {
        /// JSON array of items, each an array of {agent, choice}.
        #[arg(long)]
        items: Option<String>,
        /// Read every issue of this tracker project that has two or more ballots.
        #[arg(long)]
        project: Option<String>,
        /// Deterministic disjoint half-splits averaged per voter pair.
        #[arg(long, default_value_t = 32)]
        splits: usize,
    },
    /// Extremized log-odds probability pooling.
    ///
    /// Satopaa et al. (Management Science 2014/2016) / Baron et al. (2014):
    /// aggregates probabilistic forecasts in log-odds space and extremizes by
    /// `--alpha` to correct linear-pool underconfidence.
    Pool {
        /// JSON array of {agent, probs: {option: p}} or binary {agent, prob: p}.
        #[arg(long)]
        forecasts: String,
        /// Optional JSON object of agent to non-negative weight.
        #[arg(long)]
        weights: Option<String>,
        /// Extremization exponent (default 2.0; 1.0 is geometric pool).
        #[arg(long, default_value_t = ljos_consensus::pool::DEFAULT_ALPHA)]
        alpha: f64,
    },
    /// Altafini signed-graph opinion dynamics & Harary structural balance.
    ///
    /// Accepts antagonistic trust weights in [-1, 1], classifies structural
    /// balance (bipartite camps vs frustrated cycles), and settles signed
    /// consensus (bipartite polarization vs neutralization).
    Signed {
        /// Tracker issue id. Ballots come from `vissue vote ID --json` when `--ballots` is absent.
        #[arg(long)]
        issue: Option<String>,
        /// JSON array of {agent, choice}, or - for stdin
        #[arg(long)]
        ballots: Option<String>,
        /// JSON array of signed `{from, to, weight}` or `[from, to, weight]` edges.
        #[arg(long)]
        trust: String,
        /// Aperiodic step size in (0, 1).
        #[arg(long, default_value_t = 0.5)]
        step: f64,
        /// Maximum iterations.
        #[arg(long, default_value_t = 500)]
        max_iter: usize,
        /// Convergence tolerance.
        #[arg(long, default_value_t = 1e-9)]
        tol: f64,
    },
    /// Forecast calibration diagnostics: ECE, ACE, Brier, BSS, Log Loss, Wilson 95% CI.
    CalibrateScores {
        /// JSON array of {agent, prob, outcome} (outcome bool or 0/1).
        #[arg(long)]
        records: String,
        /// Number of bins for ECE and ACE (default 10).
        #[arg(long, default_value_t = 10)]
        bins: usize,
    },
}

/// `--engine`, spelled the way clap checks it on every path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum Engine {
    Iterate,
    Exact,
    Energy,
}

/// `--self-trust`, spelled the way clap checks it on every path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum SelfTrustArg {
    Earned,
    Constant,
}

/// The round cap of `--epsilon`, `--seldon` and `--engine energy`.
///
/// Their tolerance is [`Opts::default`]'s, about 2^-26, for every engine stops on a binary64 quantity whose floor is near that.
/// A step of bounded confidence or of Seldon's DeGroot is a weighted mean of at most `n` opinions in `[0, 1]`, less the last one.
/// Once no opinion moves, the step left is rounding, at most `gamma(n + 2)` (Higham, section 3.1).
/// That is 3.7e-9 at [`ljos_consensus::SUPPORTED_VOTERS`], and the default tolerance, `4 gamma(2^25 + 1)`, clears it fourfold, so a still panel always stops.
/// The energy counts as settled at a gradient of `sqrt(EPSILON (1 + |E|))`, at least 2^-26, so a smaller `gtol` adds rounds without settling any more points.
///
/// None of the three has a convergence bound that sets a round count, so this cap is a measured budget: past it a settle reports `converged: false`.
/// That bounded confidence with one bound per voter stops at all is a conjecture (Mirtabatabaei and Bullo, doi:10.1137/11082751X).
/// Wedin and Hegarty (doi:10.1007/s00454-014-9657-7) show that the one-dimensional model with one shared bound can take rounds quadratic in `n`.
/// That count is a lower bound for that model.
/// This engine gives each voter its own bound and measures L1 distance over the options.
/// Seldon's DeGroot runs at susceptibility one, so the step is not a contraction.
/// A legal weight matrix can mix arbitrarily slowly, and a periodic class never reaches the tolerance (Berger, doi:10.1080/01621459.1981.10477662).
/// The energy is L-BFGS under rgmin.
/// The anchor weight `(1 - s) / s` runs over the whole positive line as susceptibility runs over `(0, 1)`, so the condition of the energy has no uniform bound and neither does the number of steps.
/// rgmin stops on its own gradient test, which can stay out of reach after the point already counts as settled on the rounding floor.
///
/// `examples/settle_budget.rs` measures the budget and `measurements/settle_budget.txt` records the sweep.
/// It runs all three engines at the default tolerance on 200 random panels at each of 2, 4, 8, 16, 32, 64 and 128 voters, 1400 panels an engine.
/// Panel `k` of `n` voters draws from the generator at state `n 2^32 + k`.
/// The most rounds any panel took before its point counted as settled is [`MOST_MEASURED_ROUNDS`], the fewest L-BFGS steps after which one 16-voter energy panel counts as settled.
/// The budget is that count rounded up to a power of two.
/// The column `run to the cap` counts panels that still take the whole budget: 2 of the 1400 energy panels, both of 128 voters.
/// Bounded confidence and DeGroot contribute none.
const UNBOUNDED_MAX_ITER: usize = MOST_MEASURED_ROUNDS.next_power_of_two();

/// The most rounds any settle in `measurements/settle_budget.txt` took before its point counted as settled.
/// The sweep behind the file is `examples/settle_budget.rs`: 200 random panels at each size from 2 to 128 voters, for all three engines.
/// A test holds the cap to the table.
const MOST_MEASURED_ROUNDS: usize = 1345;

/// Why [`finite_alpha`] refused a token.
#[derive(Debug)]
struct AlphaParse(String);

impl std::fmt::Display for AlphaParse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AlphaParse {}

/// `--alpha` when the token is a finite float.
///
/// Rust parses `NaN` and both infinities as `f64`. Left to `clamp`, a NaN
/// stays NaN, the contraction test is false, and the standing is NaN.
/// An infinity would clamp into `[0, 1]` and still run. Both are a usage
/// error here, before that clamp. A finite value outside `[0, 1]` still
/// parses. The command clamps it and names it on stderr.
fn finite_alpha(raw: &str) -> Result<f64, AlphaParse> {
    let alpha = raw
        .parse::<f64>()
        .map_err(|err| AlphaParse(err.to_string()))?;
    if alpha.is_finite() {
        Ok(alpha)
    } else {
        Err(AlphaParse("not a finite number".to_string()))
    }
}

/// The help line of the round cap, whose default depends on the engine.
fn per_engine(
    what: &str,
    derived: impl std::fmt::Debug,
    unbounded: impl std::fmt::Debug,
) -> String {
    format!(
        "{what}. Default: {derived:?}, as Opts::default derives it, for --engine iterate and \
         exact; {unbounded:?} for --epsilon, --seldon and --engine energy"
    )
}

fn main() -> ExitCode {
    // A closed pipe ends the run quietly: `ljos-consensus settle | head` and
    // a seat that reads only the first lines are not a panic.
    // SAFETY: resetting a signal disposition before any thread is spawned.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if let Some(read) = err.downcast_ref::<IssueRead>() {
                eprintln!("{}", read.line);
                ExitCode::from(read.code)
            } else if let Some(missing) = err.downcast_ref::<MissingInput>() {
                let args: Vec<String> = std::env::args().collect();
                eprintln!("error: {missing}\n{}", usage_line(&args));
                ExitCode::from(2)
            } else {
                // One line for a usage error. `Debug` would append a stack
                // when `RUST_BACKTRACE` is set, which buries the reason.
                eprintln!("Error: {err}");
                let mut cause = err.source();
                if cause.is_some() {
                    eprintln!("Caused by:");
                }
                while let Some(src) = cause {
                    eprintln!("    {src}");
                    cause = src.source();
                }
                ExitCode::FAILURE
            }
        }
    }
}

/// The command line, with each subcommand taking a negative number as a
/// value. Clap otherwise reads `--self-weight -1` as a flag named `-1`, and
/// the range check that says what is wrong with the number never runs.
fn command() -> clap::Command {
    Cli::command().mut_subcommands(|sub| sub.allow_negative_numbers(true))
}

/// A usage error this program raises itself.
///
/// Printed and exited as clap's are: [`usage_exit`].
#[derive(Debug)]
struct MissingInput(&'static str);

impl std::fmt::Display for MissingInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for MissingInput {}

/// A usage clap refused: one `error:` line, then one usage line, exit 2.
///
/// Clap's own text adds a hint line, a suggestion paragraph and, for a
/// required flag, a list under the message. [`usage_message`] folds those
/// into the one line, and [`usage_line`] names the command the seat typed.
/// Help and version are not errors and print as clap prints them, and so
/// does the page a bare `ljos-consensus` prints.
fn usage_exit(err: clap::Error, args: &[String]) -> ! {
    use clap::error::ErrorKind;
    if !err.use_stderr() || err.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand {
        err.exit()
    }
    eprintln!("{}\n{}", usage_message(&err.to_string()), usage_line(args));
    std::process::exit(2)
}

/// The first paragraph of clap's text as one line, with the first
/// suggestion appended. The hint paragraph is dropped.
fn usage_message(rendered: &str) -> String {
    let mut paragraphs = rendered.trim().split("\n\n");
    let mut lines = paragraphs
        .next()
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let mut message = lines
        .next()
        .unwrap_or("error: the arguments were not understood")
        .to_string();
    let rest: Vec<&str> = lines.collect();
    if !rest.is_empty() {
        let sep = if message.ends_with(':') { ", " } else { " " };
        message = format!("{message} {}", rest.join(sep));
    }
    let tip = paragraphs.find_map(|paragraph| {
        paragraph
            .trim()
            .lines()
            .next()
            .and_then(|line| line.trim().strip_prefix("tip: "))
    });
    if let Some(tip) = tip {
        message = format!("{message}; {tip}");
    }
    message
}

/// The usage line of the command the seat typed, from the command itself.
/// Clap's own line follows the error: for a near miss it lists the flag it
/// guessed, and for a bad value it has none.
fn usage_line(args: &[String]) -> String {
    let mut root = command();
    root.build();
    let named = args
        .iter()
        .skip(1)
        .find(|arg| !arg.starts_with('-'))
        .and_then(|name| root.find_subcommand_mut(name));
    let usage = match named {
        Some(sub) => sub.render_usage(),
        None => root.render_usage(),
    };
    let text = usage.to_string();
    text.lines().next().unwrap_or("").to_string()
}

/// `prog --help settle` and `prog -h settle` ask for that command's page.
/// Clap treats the flag as the page for whatever it has parsed so far, which
/// at that point is the top-level list, so the command name moves in front
/// of the flag before clap sees the arguments.
fn command_help_argv(mut args: Vec<String>) -> Vec<String> {
    if args.len() >= 3 && (args[1] == "--help" || args[1] == "-h") && !args[2].starts_with('-') {
        let cmd = args.remove(2);
        args.insert(1, cmd);
    }
    args
}

fn write_stdout_bytes(bytes: &[u8]) -> Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(bytes)?;
    out.flush()?;
    Ok(())
}

fn emit_outcome(outcome: &ljos_consensus::Outcome, capnp: bool) -> Result<()> {
    if capnp {
        write_stdout_bytes(&encode_outcome(outcome)?)?;
    } else {
        println!("{}", serde_json::to_string_pretty(outcome)?);
    }
    Ok(())
}

fn run() -> Result<()> {
    let args = command_help_argv(std::env::args().collect());
    let parsed = command()
        .try_get_matches_from(&args)
        .and_then(|matches| Cli::from_arg_matches(&matches));
    let cli = match parsed {
        Ok(cli) => cli,
        Err(err) => usage_exit(err, &args),
    };
    match cli.cmd {
        Cmd::Surprising {
            issue,
            ballots,
            predictions,
            capnp,
        } => {
            let ballots = if let (Some(id), None) = (issue.as_deref(), ballots.as_deref()) {
                issue_ballots(id)?
            } else {
                load_ballots(ballots.as_deref())?
            };
            let predictions = ljos_consensus::predictions_from_json(&predictions)
                .map_err(|e| flag_json("--predictions", PREDICTIONS_SHAPE, &e))?;
            let out = ljos_consensus::surprisingly_popular(&ballots, &predictions);
            for line in &out.ignored {
                eprintln!("{line}");
            }
            if capnp {
                write_stdout_bytes(&encode_surprise(&out)?)?;
            } else {
                println!("{}", serde_json::to_string_pretty(&out)?);
            }
        }
        Cmd::Reputation {
            trust,
            agents,
            alpha,
            capnp,
        } => {
            let rows =
                trust_from_json(&trust).map_err(|e| flag_json("--trust", TRUST_SHAPE, &e))?;
            let names: Vec<String> = match agents {
                Some(raw) => raw
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
                None => {
                    let mut names: Vec<String> = rows
                        .iter()
                        .flat_map(|(f, t, _)| [f.clone(), t.clone()])
                        .collect();
                    names.sort();
                    names.dedup();
                    names
                }
            };
            // Clamping stays in the library. The printed alpha is the one
            // the standing was computed with; a finite out-of-range flag is
            // named and still run. A non-finite flag never reaches this
            // point: `finite_alpha` rejects it while parsing.
            let flagged = alpha;
            let alpha = flagged.clamp(0.0, 1.0);
            if !(0.0..=1.0).contains(&flagged) {
                eprintln!("alpha {flagged} is outside [0, 1]; using {alpha}");
            }
            let tol = Opts::default().tol;
            let run_every_round = 0.0;
            let contraction_rounds = if alpha > 0.0 {
                fj_rounds_to_tol(1.0 - alpha, tol)
            } else {
                None
            };
            let (max_iter, stop_tol, by_contraction) = if let Some(rounds) = contraction_rounds {
                (rounds, run_every_round, true)
            } else {
                (UNBOUNDED_MAX_ITER, tol, false)
            };
            let run = ljos_consensus::eigentrust(&names, &rows, alpha, max_iter, stop_tol);
            let converged = if by_contraction { true } else { run.converged };
            let mentioned: std::collections::BTreeSet<&str> = rows
                .iter()
                .flat_map(|(from, to, _)| [from.as_str(), to.as_str()])
                .collect();
            let unrated: Vec<&str> = names
                .iter()
                .map(String::as_str)
                .filter(|name| !mentioned.contains(name))
                .collect();
            let map: std::collections::BTreeMap<&str, f64> = names
                .iter()
                .map(String::as_str)
                .zip(run.values.iter().copied())
                .collect();
            if capnp {
                let wire = ReputationWire {
                    alpha,
                    converged,
                    rounds: run.rounds,
                    standing: map.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                    unrated: unrated.into_iter().map(str::to_string).collect(),
                };
                write_stdout_bytes(&encode_reputation(&wire)?)?;
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "alpha": alpha,
                        "converged": converged,
                        "rounds": run.rounds,
                        "standing": map,
                        "unrated": unrated,
                    }))?
                );
            }
        }
        Cmd::Reliability {
            items,
            project,
            rounds,
            capnp,
        } => {
            let items = load_items("reliability", items.as_deref(), project.as_deref())?;
            let (accuracy, ran) = ljos_consensus::dawid_skene_with_rounds(&items, rounds);
            if capnp {
                let wire = ReliabilityWire {
                    items: items.len(),
                    rounds: ran,
                    accuracy,
                };
                write_stdout_bytes(&encode_reliability(&wire)?)?;
            } else {
                let out = serde_json::json!({
                    "items": items.len(),
                    "rounds": ran,
                    "accuracy": accuracy,
                });
                println!("{}", serde_json::to_string_pretty(&out)?);
            }
        }
        Cmd::Correlation {
            items,
            truths,
            project,
            gate,
            rounds,
            min_shared: _,
            capnp,
        } => {
            // `--items` wins, as `load_items` does. `--truths` lines up with
            // the positions `items_from_json` kept. What `--project` returns
            // is already the list to score.
            let (items, truths) = match items.as_deref() {
                Some(raw) => {
                    let read = items_from_json(raw)?;
                    let truths = align_truths(truths.as_deref(), read.len, &read.kept)?;
                    (read.items, truths)
                }
                None => {
                    let items = load_items("correlation", None, project.as_deref())?;
                    let kept: Vec<usize> = (0..items.len()).collect();
                    let truths = align_truths(truths.as_deref(), items.len(), &kept)?;
                    (items, truths)
                }
            };
            let reading = ljos_consensus::correlation::correlation(&items, &truths, rounds, gate);
            if capnp {
                write_stdout_bytes(&encode_correlation(&reading)?)?;
            } else {
                println!("{}", serde_json::to_string_pretty(&reading)?);
            }
        }
        Cmd::Rounds {
            agents,
            susceptibility,
            susceptibility_of,
            tol,
            capnp,
        } => {
            let names: Vec<String> = agents
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if names.is_empty() {
                bail!("rounds: --agents names no voter");
            }
            if !(0.0..=1.0).contains(&susceptibility) {
                bail!("--susceptibility must be in [0, 1], got {susceptibility}");
            }
            if !tol.is_finite() {
                bail!("--tol must be a finite number, got {tol}");
            }
            let anchors = match susceptibility_of.as_deref() {
                Some(raw) => anchors_from_json(raw)
                    .map_err(|e| flag_json("--susceptibility-of", ANCHORS_SHAPE, &e))?,
                None => std::collections::BTreeMap::new(),
            };
            let out = rounds_report(&names, susceptibility, &anchors, tol);
            if capnp {
                let bound = fj_contraction_bound(&names, susceptibility, &anchors);
                let predicted_rounds = fj_rounds_to_tol(bound, tol);
                let note = predicted_rounds.is_none().then(|| {
                    "no contraction: every susceptibility is 1 (or tol is outside (0, 1)); \
                     convergence is asymptotic under Berger's closed-group conditions"
                        .to_string()
                });
                let wire = RoundsWire {
                    agents: names.len(),
                    bound,
                    tol,
                    predicted_rounds,
                    note,
                };
                write_stdout_bytes(&encode_rounds(&wire)?)?;
            } else {
                println!("{}", serde_json::to_string_pretty(&out)?);
            }
        }
        Cmd::Settle {
            issue,
            ballots,
            trust,
            seldon: use_seldon,
            out,
            mut self_weight,
            mut self_trust,
            discount_of,
            mut susceptibility,
            susceptibility_of,
            mut epsilon,
            epsilon_of,
            mut max_iter,
            mut tol,
            mut engine,
            capnp,
            capnp_in,
        } => {
            // `--capnp-in` reads stdin and does not call `load_ballots`.
            if let Some(line) = stdin_conflict_line(ballots.as_deref(), capnp_in) {
                return Err(MissingInput(line).into());
            }
            let (ballots, trust, anchors, discount, epsilons_map) = if capnp_in {
                let mut buf = Vec::new();
                std::io::stdin()
                    .read_to_end(&mut buf)
                    .context("read capnp SettleRequest from stdin")?;
                let req = decode_settle_request(&buf).context("decode capnp SettleRequest")?;
                let ballots =
                    one_ballot_each(req.ballots).map_err(|e| anyhow::anyhow!("--capnp-in: {e}"))?;
                if let Some((from, to, w)) = req
                    .trust
                    .iter()
                    .find(|(_, _, w)| !w.is_finite() || *w < 0.0)
                {
                    bail!("--capnp-in trust {from}->{to}: weight must be finite and not negative, got {w}");
                }
                if let Some((a, s)) = req.anchors.iter().find(|(_, s)| !(0.0..=1.0).contains(*s)) {
                    bail!("--capnp-in anchors: {a} must be in [0, 1], got {s}");
                }
                self_weight = req.self_weight;
                self_trust = if req.constant_self_trust {
                    SelfTrustArg::Constant
                } else {
                    SelfTrustArg::Earned
                };
                susceptibility = req.susceptibility;
                epsilon = req.epsilon;
                max_iter = req.max_iter;
                tol = req.tol;
                engine = match req.engine.as_str() {
                    "" | "iterate" => Engine::Iterate,
                    "exact" => Engine::Exact,
                    "energy" => Engine::Energy,
                    other => bail!("--capnp-in: unknown engine {other:?}"),
                };
                (
                    ballots,
                    req.trust,
                    req.anchors,
                    req.discount,
                    Some(req.epsilons),
                )
            } else {
                let ballots = if let (Some(id), None) = (issue.as_deref(), ballots.as_deref()) {
                    issue_ballots(id)?
                } else {
                    load_ballots(ballots.as_deref())?
                };
                let anchors = match susceptibility_of.as_deref() {
                    Some(raw) => anchors_from_json(raw)
                        .map_err(|e| flag_json("--susceptibility-of", ANCHORS_SHAPE, &e))?,
                    None => std::collections::BTreeMap::new(),
                };
                let trust = match trust.as_deref() {
                    Some(raw) => {
                        trust_from_json(raw).map_err(|e| flag_json("--trust", TRUST_SHAPE, &e))?
                    }
                    None => Vec::new(),
                };
                let discount = match discount_of.as_deref() {
                    Some(raw) => discount_from_json(raw)?,
                    None => std::collections::BTreeMap::new(),
                };
                (ballots, trust, anchors, discount, None)
            };
            if ballots.is_empty() {
                bail!("settle: no ballots, so nothing to settle");
            }
            let derived = Opts::default();
            let cap = if epsilon.is_some() || use_seldon || engine == Engine::Energy {
                UNBOUNDED_MAX_ITER
            } else {
                derived.max_iter
            };
            let (max_iter, tol) = (max_iter.unwrap_or(cap), tol.unwrap_or(derived.tol));
            check_settle_args(self_weight, susceptibility, epsilon, tol)?;
            if let Some(eps) = epsilon {
                // `--epsilon` reads neither flag. Name the ones the seat typed.
                note_ignored(
                    "--epsilon",
                    &ignored_spellings(Some(&engine), Some(&self_trust)),
                );
                let bounds = match epsilons_map {
                    Some(map) => {
                        if let Some((a, e)) = map.iter().find(|(_, e)| !(0.0..=2.0).contains(*e)) {
                            bail!("--capnp-in epsilons: {a} must be in [0, 2], got {e}");
                        }
                        map
                    }
                    None => match epsilon_of.as_deref() {
                        Some(raw) => bounds_from_json(raw)?,
                        None => std::collections::BTreeMap::new(),
                    },
                };
                let outcome = ljos_consensus::settle_bounded(&ballots, eps, &bounds, max_iter, tol);
                emit_outcome(&outcome, capnp)?;
                return Ok(());
            }
            if use_seldon && !anchors.is_empty() {
                bail!(
                    "seldon DeGroot has no per-agent anchor; omit --seldon or --susceptibility-of"
                );
            }
            if use_seldon {
                let Some(dir) = out else {
                    bail!(
                        "pass --out DIR; --seldon writes config.toml, network.txt and opinions.txt there"
                    );
                };
                // Seldon writes its own DeGroot files from `--self-weight`.
                note_ignored(
                    "--seldon",
                    &ignored_spellings(Some(&engine), Some(&self_trust)),
                );
                if let Some(outcome) = settle_seldon(
                    &ballots,
                    &trust,
                    self_weight,
                    susceptibility,
                    max_iter,
                    tol,
                    &dir,
                )? {
                    emit_outcome(&outcome, capnp)?;
                }
            } else if engine == Engine::Energy {
                let any_anchor = ballots
                    .iter()
                    .any(|b| anchors.get(&b.agent).copied().unwrap_or(susceptibility) < 1.0);
                if !any_anchor {
                    bail!(
                        "--engine energy needs a voter below susceptibility 1: with none the \
                         energy is flat along every consensus and names no settle; use \
                         --engine iterate or exact, or pass --susceptibility"
                    );
                }
                // The energy uses a constant `--self-weight` and no earned row.
                note_ignored(
                    "--engine energy",
                    &ignored_spellings(None, Some(&self_trust)),
                );
                let outcome = settle_energy(
                    &ballots,
                    &trust,
                    self_weight,
                    susceptibility,
                    &anchors,
                    max_iter,
                    tol,
                );
                emit_outcome(&outcome, capnp)?;
            } else {
                let self_trust = match self_trust {
                    SelfTrustArg::Earned => SelfTrust::Earned(self_weight),
                    SelfTrustArg::Constant => SelfTrust::Constant(self_weight),
                };
                if let Some((a, d)) = discount.iter().find(|(_, d)| !(0.0..=1.0).contains(*d)) {
                    bail!("discount: {a} must be in [0, 1], got {d}");
                }
                let opts = Opts {
                    self_trust,
                    susceptibility,
                    anchors,
                    discount,
                    max_iter,
                    tol,
                };
                let outcome = match engine {
                    Engine::Exact => settle_exact(&ballots, &trust, &opts),
                    Engine::Iterate => settle_with(&ballots, &trust, &opts),
                    Engine::Energy => unreachable!("energy is settled above"),
                };
                emit_outcome(&outcome, capnp)?;
            }
        }
        Cmd::PeerScore {
            items,
            project,
            splits,
        } => {
            let items = load_items("peer-score", items.as_deref(), project.as_deref())?;
            let report = ljos_consensus::dmi::dmi_peer_scores(&items, splits);
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Cmd::Pool {
            forecasts,
            weights,
            alpha,
        } => {
            let parsed = ljos_consensus::pool::forecasts_from_json(&forecasts)
                .map_err(|e| flag_json("--forecasts", "a JSON array of {agent, probs}", &e))?;
            let wmap: std::collections::BTreeMap<String, f64> = match weights.as_deref() {
                Some(raw) => serde_json::from_str(raw).map_err(|e| {
                    flag_json(
                        "--weights",
                        "a JSON object of agent to weight",
                        &e.to_string(),
                    )
                })?,
                None => std::collections::BTreeMap::new(),
            };
            if let Some((a, w)) = wmap.iter().find(|(_, w)| !w.is_finite() || **w < 0.0) {
                bail!("--weights: {a} must be finite and not negative, got {w}");
            }
            let out = ljos_consensus::pool::extremized_log_odds_pool(&parsed, &wmap, alpha);
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Cmd::Signed {
            issue,
            ballots,
            trust,
            step,
            max_iter,
            tol,
        } => {
            let ballots = if let (Some(id), None) = (issue.as_deref(), ballots.as_deref()) {
                issue_ballots(id)?
            } else {
                load_ballots(ballots.as_deref())?
            };
            let edges = ljos_consensus::signed::signed_trust_from_json(&trust)
                .map_err(|e| flag_json("--trust", TRUST_SHAPE, &e))?;
            let out = ljos_consensus::signed::settle_signed(&ballots, &edges, step, max_iter, tol);
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        Cmd::CalibrateScores { records, bins } => {
            let parsed = ljos_consensus::calibration::records_from_json(&records).map_err(|e| {
                flag_json("--records", "a JSON array of {agent, prob, outcome}", &e)
            })?;
            let report = ljos_consensus::calibration::evaluate_calibration(&parsed, bins);
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
    }
    Ok(())
}

/// The clap spelling of a value enum, the same token `--help` lists.
fn spelling(value: &impl ValueEnum) -> String {
    let possible = value
        .to_possible_value()
        .expect("settle flags spell every variant");
    possible.get_name().to_string()
}

/// Whether the seat typed `--name` or `--name=...`.
///
/// Clap fills `--engine` and `--self-trust` from their defaults, so the
/// parsed value cannot say the flag was typed. A default the seat did not
/// pass is not an ignored flag: every `--seldon` would otherwise name
/// `--engine iterate`.
fn long_opt_given(name: &str) -> bool {
    let flag = format!("--{name}");
    let prefix = format!("--{name}=");
    std::env::args()
        .skip(1)
        .take_while(|arg| arg != "--")
        .any(|arg| arg == flag || arg.starts_with(&prefix))
}

/// Flags this path does not read, limited to the ones the seat typed.
///
/// `None` means the path does read that flag, so it is not named even
/// when it was typed.
fn ignored_spellings(engine: Option<&Engine>, trust: Option<&SelfTrustArg>) -> Vec<String> {
    let mut ignored = Vec::new();
    if long_opt_given("engine") {
        if let Some(engine) = engine {
            ignored.push(format!("--engine {}", spelling(engine)));
        }
    }
    if long_opt_given("self-trust") {
        if let Some(trust) = trust {
            ignored.push(format!("--self-trust {}", spelling(trust)));
        }
    }
    ignored
}

/// One stderr line when a flag the seat passed is not read, because
/// `because` chose the path. Nothing is printed when the seat passed none
/// of them, and the settle is not refused.
fn note_ignored(because: &str, ignored: &[String]) {
    match ignored {
        [] => {}
        [one] => eprintln!("{one} is ignored because {because} was given"),
        [one, two] => eprintln!("{one} and {two} are ignored because {because} was given"),
        many => eprintln!(
            "{} are ignored because {because} was given",
            many.join(" and ")
        ),
    }
}

/// The settle's numbers, refused when out of range rather than clamped
/// where the reader cannot see it.
fn check_settle_args(
    self_weight: f64,
    susceptibility: f64,
    epsilon: Option<f64>,
    tol: f64,
) -> Result<()> {
    if !(self_weight.is_finite() && self_weight >= 0.0) {
        bail!("--self-weight must be finite and not negative, got {self_weight}");
    }
    if !(0.0..=1.0).contains(&susceptibility) {
        bail!("--susceptibility must be in [0, 1], got {susceptibility}");
    }
    if let Some(eps) = epsilon {
        if !(0.0..=2.0).contains(&eps) {
            bail!("--epsilon is an L1 distance between opinions, in [0, 2], got {eps}");
        }
    }
    if !(tol.is_finite() && tol > 0.0) {
        bail!("--tol must be positive, got {tol}");
    }
    Ok(())
}

/// A confidence bound per agent, each an L1 distance in `[0, 2]`: two
/// opposite ballots are 2 apart.
fn bounds_from_json(raw: &str) -> Result<std::collections::BTreeMap<String, f64>> {
    let map: std::collections::BTreeMap<String, f64> = serde_json::from_str(raw)
        .map_err(|e| flag_json("--epsilon-of", BOUNDS_SHAPE, &e.to_string()))?;
    if let Some((a, e)) = map.iter().find(|(_, e)| !(0.0..=2.0).contains(*e)) {
        bail!("--epsilon-of: {a} must be in [0, 2], got {e}");
    }
    Ok(map)
}

/// A discount per agent, each a share in `[0, 1]`.
fn discount_from_json(raw: &str) -> Result<std::collections::BTreeMap<String, f64>> {
    let map: std::collections::BTreeMap<String, f64> = serde_json::from_str(raw)
        .map_err(|e| flag_json("--discount-of", DISCOUNT_SHAPE, &e.to_string()))?;
    if let Some((a, d)) = map.iter().find(|(_, d)| !(0.0..=1.0).contains(*d)) {
        bail!("--discount-of: {a} must be in [0, 1], got {d}");
    }
    Ok(map)
}

/// `--ballots` JSON. The value `-` reads that JSON from stdin.
/// An `--issue` id is read by [`issue_ballots`], which
/// reports the sysexits status documented for that read.
fn load_ballots(ballots: Option<&str>) -> Result<Vec<Ballot>> {
    let Some(raw) = ballots else {
        return Err(MissingInput("pass --ballots JSON or --issue").into());
    };
    let parsed = if raw == "-" {
        ballots_from_json(&read_ballots_stdin()?)
    } else {
        ballots_from_json(raw)
    };
    parsed.map_err(|e| anyhow::anyhow!(ballot_flag_line(&e)))
}

/// `--ballots -` and `--capnp-in` both read stdin, so the pair is refused.
///
/// No other flag reads stdin.
fn stdin_conflict_line(ballots: Option<&str>, capnp_in: bool) -> Option<&'static str> {
    if capnp_in && ballots == Some("-") {
        Some("--ballots -: stdin is the request of --capnp-in")
    } else {
        None
    }
}

/// The stdin bytes `--ballots -` parses.
///
/// Bytes that are not UTF-8 are not a JSON array, so they use that line.
fn read_ballots_stdin() -> Result<String> {
    let mut buf = Vec::new();
    std::io::stdin()
        .read_to_end(&mut buf)
        .context("read --ballots from stdin")?;
    String::from_utf8(buf).map_err(|_| anyhow::anyhow!(ballot_flag_line("at line 1 column 0")))
}

/// `--ballots` on stderr. A byte the JSON parser refused is not the
/// message: the line names the flag and the array it expects.
fn ballot_flag_line(err: &str) -> String {
    flag_json_line("--ballots", BALLOTS_SHAPE, err)
}

const BALLOTS_SHAPE: &str = "a JSON array of {\"agent\", \"choice\"}";
const TRUST_SHAPE: &str = "a JSON array of {from, to, weight} objects or [from, to, weight] tuples";
const ANCHORS_SHAPE: &str = "a JSON object of agent to susceptibility";
const BOUNDS_SHAPE: &str = "a JSON object of agent to bound";
const DISCOUNT_SHAPE: &str = "a JSON object of agent to share";
const PREDICTIONS_SHAPE: &str = "a JSON array of {agent, expect}";
const ITEMS_SHAPE: &str = "a JSON array of ballot arrays";
const TRUTHS_SHAPE: &str = "a JSON array of strings or nulls";

/// One stderr line for a flag whose value is not the JSON it takes.
///
/// A parser message carries a line and column of the value, which says
/// nothing about the flag. When `err` has one, the line says what the flag
/// expects. Any other reason, such as a weight out of range, is kept
/// without the library's `trust json:` style prefix.
fn flag_json_line(flag: &str, shape: &str, err: &str) -> String {
    if err.contains("at line ") {
        return format!("{flag}: expected {shape}");
    }
    let reason = err.split_once(": ").map_or(err, |(_, rest)| rest);
    format!("{flag}: {reason}")
}

fn flag_json(flag: &str, shape: &str, err: &str) -> anyhow::Error {
    anyhow::anyhow!(flag_json_line(flag, shape, err))
}

/// An `--issue` read that did not yield ballots. `code` is the `sysexits.h`
/// status documented in `docs/orgmode/reference.org`. `line` is the whole
/// of stderr.
#[derive(Debug)]
struct IssueRead {
    code: u8,
    line: String,
}

impl std::fmt::Display for IssueRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.line)
    }
}

impl std::error::Error for IssueRead {}

/// `sysexits.h` `EX_UNAVAILABLE`: the support program is not on `PATH`.
const EXIT_VISSUE_ABSENT: u8 = 69;
/// `sysexits.h` `EX_IOERR`: `vissue` could not be started, or it did not
/// exit zero. The seat passes `--ballots` rather than retrying the read.
const EXIT_VISSUE_FAILED: u8 = 74;
/// `sysexits.h` `EX_DATAERR`: stdout is not ballot JSON this program accepts.
const EXIT_VISSUE_DATA: u8 = 65;
/// `sysexits.h` `EX_NOINPUT`: the read succeeded and held no ballots.
/// `sysexits` gives this code to an empty "No message" input.
const EXIT_VISSUE_EMPTY: u8 = 66;

/// Default wall-clock limit for external `vissue` and `seldon` subprocesses.
const DEFAULT_SUBPROCESS_TIMEOUT_SECS: u64 = 30;
/// Optional override (seconds, positive finite float) for external subprocess calls.
const SUBPROCESS_TIMEOUT_ENV: &str = "LJOS_CONSENSUS_SUBPROCESS_TIMEOUT_SECS";

fn subprocess_timeout() -> Duration {
    std::env::var(SUBPROCESS_TIMEOUT_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|secs| secs.is_finite() && *secs > 0.0)
        .map(|secs| Duration::from_secs_f64(secs.min(86_400.0)))
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_SUBPROCESS_TIMEOUT_SECS))
}

fn format_timeout(timeout: Duration) -> String {
    if timeout.subsec_nanos() == 0 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{:.3}s", timeout.as_secs_f64())
    }
}

#[derive(Debug)]
enum SubprocessError {
    Spawn(std::io::Error),
    Wait(std::io::Error),
    TimedOut(Duration),
}

/// Run an external command with piped stdout/stderr drained by background
/// threads and a bounded `try_wait` loop using exponential backoff
/// (`1ms -> 2ms -> 4ms -> 8ms -> 20ms`). Kills and reaps the child on timeout.
fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Result<Output, SubprocessError> {
    const BACKOFF_MS: [u64; 5] = [1, 2, 4, 8, 20];
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(SubprocessError::Spawn)?;

    let stdout_handle = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let mut backoff_idx = 0usize;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(SubprocessError::TimedOut(timeout));
                }
                let remaining = deadline.saturating_duration_since(now);
                let sleep_dur = Duration::from_millis(BACKOFF_MS[backoff_idx]).min(remaining);
                std::thread::sleep(sleep_dur);
                if backoff_idx + 1 < BACKOFF_MS.len() {
                    backoff_idx += 1;
                }
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SubprocessError::Wait(err));
            }
        }
    };

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Ballots for every `--issue` reader. Each failure is an [`IssueRead`].
fn issue_ballots(id: &str) -> Result<Vec<Ballot>, IssueRead> {
    if !which_ok("vissue") {
        return Err(IssueRead {
            code: EXIT_VISSUE_ABSENT,
            line: "vissue not on PATH; pass --ballots JSON".to_string(),
        });
    }
    // Drop the OS text: it can run to several sentences, and the next
    // step is `--ballots` whatever the kernel said.
    let mut cmd = Command::new("vissue");
    cmd.args(["vote", id, "--json"]);
    let out = match run_command_with_timeout(&mut cmd, subprocess_timeout()) {
        Ok(out) => out,
        Err(SubprocessError::TimedOut(limit)) => {
            return Err(IssueRead {
                code: EXIT_VISSUE_FAILED,
                line: format!(
                    "vissue vote {id} --json timed out after {}; pass --ballots JSON",
                    format_timeout(limit)
                ),
            });
        }
        Err(SubprocessError::Spawn(_) | SubprocessError::Wait(_)) => {
            return Err(IssueRead {
                code: EXIT_VISSUE_FAILED,
                line: format!("vissue vote {id} --json could not run; pass --ballots JSON"),
            });
        }
    };
    if !out.status.success() {
        let line = match out.status.code() {
            Some(code) => format!("vissue vote {id} --json exited {code}; pass --ballots JSON"),
            None => format!("vissue vote {id} --json exited on a signal; pass --ballots JSON"),
        };
        return Err(IssueRead {
            code: EXIT_VISSUE_FAILED,
            line,
        });
    }
    // One stable line for every unusable body: bytes that are not UTF-8,
    // JSON the parser refuses, or a ballot it will not take. The parser's
    // own text stays off stderr so the instruction is the whole line.
    let Ok(raw) = String::from_utf8(out.stdout) else {
        return Err(not_ballot_json(id));
    };
    match ballots_from_json(&raw) {
        Ok(ballots) if !ballots.is_empty() => Ok(ballots),
        Ok(_) => Err(IssueRead {
            code: EXIT_VISSUE_EMPTY,
            line: format!("vissue vote {id} --json returned no ballots; pass --ballots JSON"),
        }),
        Err(_) => Err(not_ballot_json(id)),
    }
}

fn not_ballot_json(id: &str) -> IssueRead {
    IssueRead {
        code: EXIT_VISSUE_DATA,
        line: format!("vissue vote {id} --json was not ballot JSON; pass --ballots JSON"),
    }
}

/// One `--items` array after the per-item reading.
struct ItemRows {
    items: Vec<Vec<(String, String)>>,
    /// How many items the JSON array held, refused ones included.
    len: usize,
    /// Positions that were kept, so `--truths` can drop the same ones.
    kept: Vec<usize>,
}

/// Read `--items`. Each item goes through [`one_ballot_each`], as `settle`
/// reads a ballot: names trimmed, a repeated choice counted once. A refusal
/// skips that item with one stderr line and the run continues, so one bad
/// item does not drop the rest.
fn items_from_json(raw: &str) -> Result<ItemRows> {
    let rows: Vec<Vec<Ballot>> =
        serde_json::from_str(raw).map_err(|e| flag_json("--items", ITEMS_SHAPE, &e.to_string()))?;
    let len = rows.len();
    let mut items = Vec::new();
    let mut kept = Vec::new();
    for (k, item) in rows.into_iter().enumerate() {
        match one_ballot_each(item) {
            Ok(ballots) => {
                kept.push(k);
                items.push(ballots.into_iter().map(|b| (b.agent, b.choice)).collect());
            }
            Err(reason) => eprintln!("items[{k}]: skipped: {reason}"),
        }
    }
    Ok(ItemRows { items, len, kept })
}

/// `--truths[k]` names the outcome of item `k`. Drop the positions `kept`
/// left out, so a later truth stays on its own item. A length other than
/// the item array is reported and does not stop the run: a missing entry is
/// unnamed, and entries past the items are unused. `named` then counts items
/// that have a name, not spare strings.
fn align_truths(
    truths: Option<&str>,
    items_len: usize,
    kept: &[usize],
) -> Result<Vec<Option<String>>> {
    let Some(raw) = truths else {
        return Ok(vec![None; kept.len()]);
    };
    let parsed: Vec<Option<String>> = serde_json::from_str(raw)
        .map_err(|e| flag_json("--truths", TRUTHS_SHAPE, &e.to_string()))?;
    if parsed.len() != items_len {
        eprintln!("{}", truths_length_line(parsed.len(), items_len));
    }
    Ok(kept
        .iter()
        .map(|&k| parsed.get(k).cloned().flatten())
        .collect())
}

/// `truths: N entries for M items`, singular when N or M is one.
fn truths_length_line(entries: usize, items: usize) -> String {
    let entry_word = if entries == 1 { "entry" } else { "entries" };
    let item_word = if items == 1 { "item" } else { "items" };
    format!("truths: {entries} {entry_word} for {items} {item_word}")
}

/// Items for the reliability estimate: `--items` JSON, else every issue of
/// a tracker project with two or more ballots. `command` names the
/// subcommand in every refusal, so a seat that ran one of several can tell
/// which one stopped.
fn load_items(
    command: &str,
    items: Option<&str>,
    project: Option<&str>,
) -> Result<Vec<Vec<(String, String)>>> {
    if let Some(raw) = items {
        return Ok(items_from_json(raw)?.items);
    }
    let Some(project) = project else {
        return Err(MissingInput("pass --items JSON or --project").into());
    };
    let refuse = |what: &str, next: &str, said: &str| {
        anyhow::anyhow!("{command} --project {project}: {what}; {next}{said}")
    };
    if !which_ok("vissue") {
        return Err(refuse(
            "vissue is not on PATH",
            "install vissue or pass --items JSON",
            "",
        ));
    }
    let mut cmd = Command::new("vissue");
    cmd.args(["list", "-p", project, "--json"]);
    let out =
        run_command_with_timeout(&mut cmd, subprocess_timeout()).map_err(|err| match err {
            SubprocessError::TimedOut(limit) => refuse(
                &format!("vissue list timed out after {}", format_timeout(limit)),
                "run vissue list -p by hand, or pass --items JSON",
                "",
            ),
            SubprocessError::Spawn(_) | SubprocessError::Wait(_) => refuse(
                "vissue could not run",
                "check that it starts, or pass --items JSON",
                "",
            ),
        })?;
    if !out.status.success() {
        let said = vissue_said(&out.stderr);
        return Err(if project_not_found(&out.stderr) {
            refuse(
                "vissue has no such project",
                "check the name or pass --items JSON",
                &said,
            )
        } else {
            let what = match out.status.code() {
                Some(code) => format!("vissue list exited {code}"),
                None => "vissue list exited on a signal".to_string(),
            };
            refuse(
                &what,
                "run vissue list -p by hand, or pass --items JSON",
                &said,
            )
        });
    }
    let Ok(rows) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return Err(refuse(
            "vissue list did not print a JSON array",
            "run vissue list -p by hand, or pass --items JSON",
            "",
        ));
    };
    let mut items = Vec::new();
    for row in rows {
        let Some(id) = row.get("id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        // One issue a hand edit broke leaves the rest of the project to read.
        match vote_json(id) {
            Ok(ballots) if ballots.len() >= 2 => {
                items.push(ballots.into_iter().map(|b| (b.agent, b.choice)).collect());
            }
            Ok(_) => {}
            Err(reason) => eprintln!("{project}: skipped {id}: {reason}"),
        }
    }
    if items.is_empty() {
        return Err(refuse(
            "no issue has two or more ballots",
            "check the project or pass --items JSON",
            "",
        ));
    }
    Ok(items)
}

/// The longest `vissue said:` text kept, in characters.
const VISSUE_SAID_MAX: usize = 120;

/// ` vissue said: ...` with the first line of the tracker's stderr, or
/// nothing when it wrote none. The rest of what it wrote is dropped, so a
/// long trace cannot bury the line that names the next step.
fn vissue_said(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let Some(line) = text.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return String::new();
    };
    let mut kept: String = line.chars().take(VISSUE_SAID_MAX).collect();
    if line.chars().count() > VISSUE_SAID_MAX {
        kept.push_str("...");
    }
    format!(". vissue said: {kept}")
}

/// Whether the tracker's stderr says the project is unknown. Its wording
/// is not fixed, so this reads for the project and a word that denies it.
fn project_not_found(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr).to_lowercase();
    text.contains("project")
        && ["not found", "no such", "unknown", "does not exist"]
            .iter()
            .any(|denial| text.contains(denial))
}

/// The ballots `vissue vote ID --json` prints, or one line saying why
/// there are none. The tracker's stderr is read here, not passed on: its
/// first line follows `vissue said:` when the read fails.
fn vote_json(id: &str) -> Result<Vec<Ballot>, String> {
    let mut cmd = Command::new("vissue");
    cmd.args(["vote", id, "--json"]);
    let out =
        run_command_with_timeout(&mut cmd, subprocess_timeout()).map_err(|err| match err {
            SubprocessError::TimedOut(limit) => format!(
                "vissue vote {id} --json timed out after {}",
                format_timeout(limit)
            ),
            SubprocessError::Spawn(_) | SubprocessError::Wait(_) => {
                format!("vissue vote {id} --json could not run")
            }
        })?;
    if !out.status.success() {
        let said = vissue_said(&out.stderr);
        return Err(match out.status.code() {
            Some(code) => format!("vissue vote {id} --json exited {code}{said}"),
            None => format!("vissue vote {id} --json exited on a signal{said}"),
        });
    }
    let raw = String::from_utf8(out.stdout)
        .map_err(|_| format!("vissue vote {id} --json printed bytes that are not UTF-8"))?;
    ballots_from_json(&raw)
}

fn settle_seldon(
    ballots: &[Ballot],
    trust: &[(String, String, f64)],
    self_weight: f64,
    susceptibility: f64,
    max_iter: usize,
    tol: f64,
    dir: &std::path::Path,
) -> Result<Option<ljos_consensus::Outcome>> {
    if (susceptibility - 1.0).abs() > f64::EPSILON {
        bail!("seldon DeGroot has no Friedkin–Johnsen anchor; omit --seldon or set --susceptibility 1");
    }
    let job = write_seldon_inputs(dir, ballots, trust, self_weight, max_iter, tol)?;
    if !which_ok("seldon") {
        println!("{}", seldon_absent_line(dir));
        return Ok(None);
    }
    let config = dir.join("config.toml");
    let network = dir.join("network.txt");
    let opinions = dir.join("opinions.txt");
    let mut cmd = Command::new("seldon");
    cmd.arg(&config)
        .arg("-o")
        .arg(dir)
        .arg("-n")
        .arg(&network)
        .arg("-a")
        .arg(&opinions);
    let out =
        run_command_with_timeout(&mut cmd, subprocess_timeout()).map_err(|err| match err {
            SubprocessError::TimedOut(limit) => {
                anyhow::anyhow!("seldon timed out after {}", format_timeout(limit))
            }
            SubprocessError::Spawn(e) => anyhow::Error::new(e).context("exec seldon"),
            SubprocessError::Wait(e) => anyhow::Error::new(e).context("wait seldon"),
        })?;
    if !out.status.success() {
        bail!("seldon exited {}", out.status);
    }
    parse_opinions_dir(dir, &job.options, max_iter, tol)
        .map(Some)
        .map_err(Into::into)
}

fn which_ok(bin: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

/// The `rounds` report: the contraction bound over the voters and the
/// round count it guarantees, or a null count with the reason when no
/// contraction holds (pure DeGroot: size `--max-iter` by judgement).
fn rounds_report(
    agents: &[String],
    susceptibility: f64,
    anchors: &std::collections::BTreeMap<String, f64>,
    tol: f64,
) -> serde_json::Value {
    let bound = fj_contraction_bound(agents, susceptibility, anchors);
    let predicted = fj_rounds_to_tol(bound, tol);
    let note = match predicted {
        Some(_) => None,
        None => Some(
            "no contraction: every susceptibility is 1 (or tol is outside (0, 1)); \
             convergence is asymptotic under Berger's closed-group conditions"
                .to_string(),
        ),
    };
    serde_json::json!({
        "agents": agents.len(),
        "bound": bound,
        "tol": tol,
        "predicted_rounds": predicted,
        "note": note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_report_guarantees_an_anchored_panel() {
        let agents: Vec<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
        let out = rounds_report(&agents, 0.5, &std::collections::BTreeMap::new(), 1e-9);
        assert_eq!(out["agents"], 2);
        assert!((out["bound"].as_f64().unwrap() - 0.5).abs() < 1e-12);
        assert_eq!(out["predicted_rounds"], 31);
        assert!(out["note"].is_null());
    }

    #[test]
    fn help_flag_before_a_command_names_that_command() {
        let args: Vec<String> = ["ljos-consensus", "--help", "settle"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(
            command_help_argv(args),
            vec!["ljos-consensus", "settle", "--help"]
        );
        let short: Vec<String> = ["ljos-consensus", "-h", "correlation"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(
            command_help_argv(short),
            vec!["ljos-consensus", "correlation", "-h"]
        );
    }

    #[test]
    fn help_flag_after_a_command_stays_put() {
        let args: Vec<String> = ["ljos-consensus", "settle", "--help"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(command_help_argv(args.clone()), args);
        let alone: Vec<String> = ["ljos-consensus", "--help"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(command_help_argv(alone.clone()), alone);
    }

    #[test]
    fn rounds_report_refuses_a_pure_panel() {
        let agents: Vec<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
        let out = rounds_report(&agents, 1.0, &std::collections::BTreeMap::new(), 1e-9);
        assert!((out["bound"].as_f64().unwrap() - 1.0).abs() < 1e-12);
        assert!(out["predicted_rounds"].is_null());
        assert!(out["note"].as_str().unwrap().contains("asymptotic"));
    }

    #[test]
    fn format_timeout_formats_whole_and_fractional_seconds() {
        assert_eq!(format_timeout(Duration::from_secs(30)), "30s");
        assert_eq!(format_timeout(Duration::from_millis(250)), "0.250s");
    }

    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_captures_output_and_kills_slow_child() {
        let mut ok_cmd = Command::new("sh");
        ok_cmd.args(["-c", "printf 'out'; printf 'err' >&2"]);
        let out = run_command_with_timeout(&mut ok_cmd, Duration::from_secs(5)).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"out");
        assert_eq!(out.stderr, b"err");

        let mut slow_cmd = Command::new("sh");
        slow_cmd.args(["-c", "exec sleep 5"]);
        let err = run_command_with_timeout(&mut slow_cmd, Duration::from_millis(50)).unwrap_err();
        assert!(matches!(err, SubprocessError::TimedOut(_)), "{err:?}");
    }
}
