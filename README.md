# Rust in-process .npc compiler

`npc` compiles typed, sectioned circuit source into a versioned JSON plan and evaluates it using Shamir sharing, Beaver triples, and fixed-point scale-down. The language follows the original .ckt circuit layout. The Rust rebuild adds explicit party declarations, input ownership, public input bounds, and output recipients.

| Crate | Responsibility |
|---|---|
| `circuit` | Prime-field arithmetic, fixed-point encoding, typed bytecode, scheduling, and plan validation |
| `compiler` | .npc source parsing, name resolution, and line-level diagnostics |
| `mpc` | Shamir sharing, distributed Beaver preprocessing, prototype truncation masks, and per-party execution |
| `cli` | `npc compile`, `npc run`, and per-party JSON input and output |

## Run the seven-party example

Run these commands from the Cargo workspace root. Use a new plan path and a new or empty output directory.

```sh
cargo run --locked -p cli -- compile examples/seven_party.npc -o seven_party.plan.json
cargo run --locked -p cli -- run seven_party.plan.json \
  --inputs-dir fixtures/seven_party --outputs-dir results
cat results/p7.json
```

Only `results/p7.json` contains an output. It holds `{"y":73}`. The run uses three Beaver triples, two multiplication batches, and six masked openings. The original hand-authored circuit remains runnable with `cargo run --locked -p mpc --example seven_party`.

## Run the fixed-point example

```sh
cargo run --locked -p cli -- compile examples/fixed_point.npc -o fixed.plan.json
cargo run --locked -p cli -- run fixed.plan.json \
  --inputs-dir fixtures/fixed_point --outputs-dir fixed-results
cat fixed-results/auditor.json
```

The example computes a signed product of `-3.375`, multiplies it by a public fixed coefficient, and adds an integer converted to fixed point. The auditor receives `{"product":"-3.375","result":"-0.6875"}`. The buyer receives its own Boolean output. The supplier has no output.

## Circuit format

- A circuit starts with `circuit <name>` and `version 1`. Sections appear in order: `settings`, `parties`, `inputs`, optional `constants`, `body`, and `outputs`. Comments begin with `#` or `//`.
- Configure `field_prime` and `threshold` in `settings`. The available primes are 97, 257, 65537, and 2305843009213693951. Party slots follow declaration order. Valid committees satisfy `n >= 2t+1` and `n < p`.
- Declare `int count from p1 in -7..7`, `fixed price from p2 in 0.00..100.00`, or `bool approved from p3`. Numeric bounds are inclusive. Supply a JSON object with those inputs in `<party>.json`. Integer and Boolean inputs use their JSON types. Fixed-point values use decimal strings on input and output. Each participant with private inputs needs a file.
- Numeric gates are `add`, `sub`, `neg`, `mul`, and `mul_const`. A `mul_const` scalar must be publicly known. Boolean gates are `and`, `or`, `xor`, and `not`. Explicit conversions are `bool_to_int` and `int_to_fixed`. For example, `let fixed fee = mul_const(price, 0.05)` multiplies by a typed decimal literal.
- A public constant can be declared as `int count = 7`, `fixed fee = 0.05`, or `bool enabled = true`. In a gate call, a bare integer literal has type `int` and a decimal literal has type `fixed`. Computed wire types must match the declared `let` type.
- An output such as `result to p7` reconstructs the corresponding wire for the named recipient. The compiled package carries the authored source, committee settings, typed bytecode, execution layers, and preprocessing counts. Runtime inputs and masks are created or loaded separately.

## Fixed-point behavior and assumptions

Set `fixed_scale_mode = binary`, `fixed_fractional_bits = f` (1–30), and `fixed_rounding = round_to_nearest`. Decimal encoding uses nearest rounding, with exact ties away from zero. Fixed values use one circuit-wide scale `S = 2^f`. After a secret fixed product, the evaluator opens the masked raw product `m = z+r` and returns shares of `floor(m/S)-k`, where `r=kS+rho`. Non-exact products round to one of the two adjacent representable values under this protocol. The compiler checks both the raw product bounds and the full permitted masked-opening bounds.

All parties run inside one trusted process. The simulator generates each Beaver triple by distributed Shamir resharing across logical party slots. Fixed-point masks use the PDF's prototype preprocessing provider. Bounded mask openings and the provider retain the prototype's privacy assumptions.

The four Appendix B circuits are in `examples/historical/`. They preserve the gate equations and use the supplied comparison bits as typed inputs, as in the PDF. The fixtures check these circuits against independent plaintext formulas. Native secret comparison is outside this prototype.

## Verification

```sh
cargo test --locked --workspace
cargo test --locked --workspace --release
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
```

Tests cover the exact Shamir example, multiple committee sizes, signed fixed-point encoding and truncation, Boolean truth tables, plan validation, file-based input and recipient routing, and 48 end-to-end instances of the four historical workloads.
