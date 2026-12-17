# Refactoring baseline (phase 0)

Safety net for the refactoring and optimization work. Run these before and after any change.

## Checks (same as CI, `.github/workflows/ci.yml`)

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --release --locked --workspace
```

## Golden tests

`crates/curve-core/tests/golden.rs` renders a synthetic negative through five scenarios
(print, linear + tone curve, B&W, slide, print + retouch) and compares an 8x8 sample of
the output with `crates/curve-core/tests/golden/*.txt` (tolerance 2/255).

If a change is *meant* to alter the rendering, review it, then regenerate:

```sh
UPDATE_GOLDEN=1 cargo test --release -p curve-core --test golden
```

and review the diff of the `.txt` files in the commit.

## Benchmarks

```sh
cargo bench -p curve-core --bench pipeline                             # run
cargo bench -p curve-core --bench pipeline -- --save-baseline before   # record
cargo bench -p curve-core --bench pipeline -- --baseline before        # compare
```

Baseline on 2048x1365 (about the GUI preview size), release build, Apple Silicon Mac
(the numbers only compare to runs on the same machine):

| Benchmark | Time |
|---|---|
| `analyze` (film analysis) | 56 ms |
| `print_convert_cached_analysis` (a slider move) | 23.5 ms |
| `print_convert_full` (first render of an image) | 78.6 ms |
| `linear_tone_convert_full` | 83 ms |
| `retouch_apply` (exposure, contrast, clarity, sharpness, grain, vignette) | 105 ms |

`retouch_apply` is the slowest stage per call, ahead of the conversion itself. It is the
first candidate for the optimization phase.

Not covered yet: `render_preview` and the cache live in the `curve-gui` binary, so the
benchmarks measure the same pipeline from `curve-core` rather than the GUI function.
