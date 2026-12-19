# Security

`consensus` (the `ljos-consensus` crate) settles weighted ballots on a trust
graph. The native path is DeGroot and Friedkin-Johnsen iteration, with
bounded-confidence clustering and log-odds pooling. The crate does not
authenticate voters. A ballot is only as honest as the process that wrote it.

## Supported versions

| Version | Supported |
| --- | --- |
| 0.12.x | Yes |
| 0.11.x | Yes |
| main | Yes |
| older | No |

## Trust boundaries

- Ballot and trust-weight inputs are untrusted. They feed the Friedkin-Johnsen settle, the bounded-confidence ODE settle, and the pooling solvers. Negative, non-finite, or out-of-range weights are refused rather than clamped.
- The C FFI and the cbindgen header are a build-time boundary. cbindgen writes the header when that path is enabled; the generated header is not linked into the default build.
- Cap'n Proto frames the wire codec. A caller that can write a frame can supply ballots, edges, and numeric fields the solvers then consume.
- Numeric results stay inside deterministic bounds. Non-finite values (NaN, Inf) and divergence are rejected so a settle does not publish a non-finite outcome.

## Reporting a vulnerability

Report privately to [rgoswami@ieee.org](mailto:rgoswami@ieee.org).
Include the affected version or git SHA, a reproducer, and the impact.
Do not open a public GitHub issue.
