# Python reference CLI (frozen)

`w1mer.py` is the original single-file implementation. It is **frozen**:

- The shipped CLI is the Rust binary in `cli/`.
- The Python suite in `../tests/` is the black-box parity harness; run it with
  `W1MER_CLI=<path-to-w1mer>` to drive the Rust binary.
- The Python script no longer tracks newer commands (`next`, `gate`,
  `commits`, `archive`, `delta`, `require`, `show --files/--lines`, ...) or the
  concurrency/dirty-tree fixes. Do not present it as a feature-complete
  fallback.

Keep it only for historical comparison and for bootstrapping environments that
cannot run a compiled binary.
