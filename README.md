# consensus

**Who agrees, weighted by who listens to whom?** A tally counts ballots. A
settle weighs them: each voter moves toward the voters it trusts, and where
that stops is the group's position. `ljos-consensus` reads ballots and trust
rows as JSON and prints the shares. The model is DeGroot's, or Friedkin and
Johnsen's when voters stay anchored to their own ballots.

Docs: https://leidarljos.github.io/consensus/

| Page | What it answers |
|---|---|
| [Getting started](https://leidarljos.github.io/consensus/getting-started.html) | Three voters, then trust, then an anchor |
| [How-to](https://leidarljos.github.io/consensus/howto.html) | Issue ballots, Seldon, scripts |
| [Reference](https://leidarljos.github.io/consensus/reference.html) | Flags, the step, the library |
| [Explanation](https://leidarljos.github.io/consensus/explanation.html) | Why weigh, and when a count is wrong |
| [Derivation](https://leidarljos.github.io/consensus/derivation.html) | Where the tolerance and the round cap come from |

`ljos`, the command that settles the votes on a ticket with this program: https://leidarljos.github.io.

## Install

```console
$ cargo install --locked cargo-binstall
$ cargo binstall --locked ljos-consensus
```

`cargo install --locked --path .` installs a checkout, which can be newer than
the crates.io release.

## First minute

The sample uses `jq` to print the answer on one line.

<!-- [[[cog cog.out(cog_samples.markdown_sample("readme_first")) ]]] -->
```console
$ ljos-consensus settle --ballots '[{"agent":"alice","choice":"ship"},{"agent":"bob","choice":"hold"}]' | jq -c
{"options":["hold","ship"],"shares":[0.5,0.5],"rounds":1,"settled":false,"converged":true,"residual":0.0,"engine":"degroot-fj","polarization":0.0,"disagreement":0.0,"agents":["alice","bob"],"influence":[0.5,0.5],"effective_voters":2.0,"margin":0.0,"tie":true}
```
<!-- [[[end]]] -->

Two equal votes are a tie, so nothing is settled. The
[tutorial](https://leidarljos.github.io/consensus/getting-started.html) adds
trust, then an anchor.

## Commands

| Command | What it answers |
|---|---|
| `settle` | The share of each option, and each voter's weight in it |
| `reliability` | How often each voter is right, with no known answers |
| `correlation` | Which voters share their mistakes, and the discount for it |
| `surprising` | Which option is more popular than the voters forecast |
| `reputation` | One standing per voter, from the trust rows |
| `rounds` | How many rounds an anchored panel needs at most |

`settle` takes `--ballots JSON`, or `--issue ID` to read them from the tracker.

## What holds

- One ballot per voter. Two choices under one name, a blank name and a setting
  out of range are refused, not clamped.
- A ballot is only as true as the tracker it comes from. This crate does not
  authenticate voters.
- `tie` says that the leading options cannot be ordered. `settled` is then false.
- `settle --seldon --out DIR` writes the inputs of the
  [Seldon](https://github.com/seldon-code/seldon) engine and runs it. When
  `seldon` is not on PATH, the files are still written and the command is
  printed. Without `--out`, nothing is written.

## License

MIT.
