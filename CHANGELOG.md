# Changelog

## 0.2.0

- New `--max-p99` and `--max-error-rate` limits for CI: the process exits with code 3 and
  says why on stderr when one is not met. (#3)
- Ctrl-C and `q` stop at once. Before, the tool waited for every request in flight, up to
  the full `-t` timeout. Aborted requests are not counted. (#1)
- Exit with code 1 when the `-o` report could not be written; it was 0. (#2)
- Open model: measure **dispatcher lag** per request (how late its task started running
  compared with `start + i/rate`) in its own HDR histogram, and report its p50, p99 and
  max in the text report, the JSON (`dispatch_lag_ms`) and the live TUI.
- Warn when the generator could not keep up: if the lag p99 exceeds the limit (default
  the larger of 10 ms (35 ms on Windows, #4) and 5% of `1/rate`, set with the new `--max-dispatch-lag` flag),
  the report prints a WARNING that the latency tail includes client time and suggests a
  lower rate or another machine, and the JSON sets `client_saturated: true`. With
  `--json` the warning goes to stderr.
- Report the generator's own CPU time (`getrusage`, Unix only) as `Client CPU` and
  `client_cpu_secs` / `client_cpu_percent`.
- Tests: unit tests for the lag histogram, CPU time, limit and warning; a new
  `tests/saturation.rs` that blocks the generator's runtime and checks the warning, and
  checks that a normal run does not warn.

## 0.1.0

- First release: closed and open models, HDR latency histograms, live TUI, JSON output.
