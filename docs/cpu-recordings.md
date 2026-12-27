# CPU hardware recordings

The optional [Rust test reader](../crates/vektor-cpu/src/protected/recordings.rs) replays [Daniel Balsom’s 386EX captures](https://github.com/SingleStepTests/80386/tree/96d4dca7dca4111928391204e0bec7b15ebae757). Vektor boots these cases directly in real mode. XBE boot uses its own protected-mode entry point. No recording is linked into the emulator.

The [workflow](../.github/workflows/ci.yml) selects 20 compressed files by exact path. To reproduce the run with a separate checkout, set `SST` to that repository's root and run these commands from Vektor.

```sh
git -C "$SST" rev-parse HEAD
# Expected 96d4dca7dca4111928391204e0bec7b15ebae757
export VEKTOR_386="$(mktemp -d)"
for stem in 00 01 11 19 29 39 0FA3 0FA4 0FAC 0FAF F6.1 6601 66F7.1 66F7.6 66F7.7 6701 67F7.3 6766C1.4 67660FBC 67660FBD
do
  gzip -dc "$SST/v1_ex_real_mode/$stem.MOO.gz" > "$VEKTOR_386/$stem.MOO" || exit 1
done
cargo test --locked -p vektor-cpu --lib recorded_real_mode -- --ignored --nocapture
```

The reader parses the [MOO binary format](https://github.com/dbalsom/moo/blob/main/doc/moo_format_v1.md) using Rust's standard library. It loads initial registers, flags and bytes into a 16 MiB test bus, then runs the interpreter through the captured HLT. The extra instruction matters if fetching it crosses the end of CS and vectors through the guest IVT. Final registers are deltas from the initial state. Compare the eight general registers, six segment selectors, EIP, defined low flags and captured final bytes. The decoder cache uses a new mapping generation per recording.

## Interpretation

- The 386EX has a documented test-suite quirk for a scaled SIB with the no-index encoding. It can scale the base. Later processors ignore that scale. The reader counts and reports these cases separately.
- Undefined arithmetic flag bits are masked per operation. On a divide error or a fault fetching the next instruction, the capture also contains a stacked FLAGS word. Apply the same mask to its arithmetic bits, retaining every other bit.
- A 16-bit SHLD or SHRD with a count over 16 has an architecturally undefined result. Vektor repeats the source word, matching the tested 386EX and AMD EPYC examples. This behavior is a regression check for those examples.
- The suite checks shared instruction semantics. Bus timing, pipeline effects, P6-specific behavior, x87, MMX and SSE1 need separate evidence. The adapter is scoped to the selected integer and addressing families. The entire upstream corpus contains other test conventions and CPU-specific cases.

## Extended replay

Group 3 `/1` is an alternate TEST encoding. The `F6.1` and `F7.1` captures supplied 14,919 comparable cases and 81 undefined SIB forms across six files. A separate AMD EPYC 7763 check compared defined flags from `/0` and `/1` with 65,536 inputs at each of three operand widths. All 196,608 comparisons matched.

A local run of 182 archives at the pinned revision above compared 430,511 cases with zero mismatches and reported 2,489 no-index scaled SIB forms separately. To repeat it with a full checkout, use a fresh directory for the expanded selection.

```sh
export VEKTOR_386="$(mktemp -d)"
git -C "$SST" ls-tree -r --name-only HEAD |
  grep -E '^v1_ex_real_mode/(66|67|6766)?(0F(A3|AB|B3|BB|AF|B6|BE|A4|AC|BC|BD)|0[0189]|1[0189]|2[0189]|3[0189]|4[08]|69|6B|8[5BD]|9[89]|A[0189]|C1\.[01457]|F6\.1|F7\.[0-7])\.MOO.gz$' |
  while read -r path
  do
    gzip -dc "$SST/$path" > "$VEKTOR_386/$(basename "$path" .gz)" || exit 1
  done
cargo test --locked --release -p vektor-cpu --lib recorded_real_mode -- --ignored --nocapture
```
