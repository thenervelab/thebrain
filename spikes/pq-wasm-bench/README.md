# Spike: ML-DSA-65 verification cost in Wasm

Phase 0 of the post-quantum migration plan asks whether ML-DSA verification is cheap enough to run inside the runtime (Wasm), or whether we need a host function and a node release. This spike answers that for ML-DSA-65.

It's a standalone workspace, outside the chain build.

## Result

Measured 2026-12-08 on an Apple M-series laptop (aarch64), wasmtime 8.0.1 (the node's version) with cranelift `Speed` and no SIMD. That's the same engine settings the runtime runs under. Results are averaged over 10,000 verifications and stable to about 2% across runs.

| Scheme | Crate | µs per verify | vs ed25519 |
|---|---|---|---|
| ed25519 (baseline) | `ed25519-zebra` 4.0.3 (what the node uses) | 48 | 1.0x |
| ML-DSA-65 | `fips204` 0.5.0 | 82 | 1.7x |
| ML-DSA-65 | RustCrypto `ml-dsa` 0.1.2 | 145 | 3.0x |

## What it means

- **No host function is needed for ML-DSA-65.** Verifying in Wasm costs 1.7x an ed25519 verify with `fips204`. A hybrid ML-DSA-65 + Ed25519 signature is about 130 µs, still well within one extrinsic's budget. Staying in Wasm also avoids the CPU-dependent native code paths behind RUSTSEC-2026-0125.
- **`fips204` is the stronger candidate on these criteria:**
  - It's 1.8x faster than `ml-dsa` in Wasm.
  - Its MSRV is Rust 1.85, which matches our pinned toolchain. `ml-dsa` 0.1.2 (via `module-lattice` 0.2.4) needs Rust 1.87, so adopting it means a toolchain bump.
  - It builds `no_std` without `alloc`. (The allocator in the guest is only for the `ed25519-zebra` baseline.)
- **Not covered yet:**
  - Neither crate is audited.
  - The Wycheproof/ACVP/CCTV test-vector gate still needs building.
  - SLH-DSA-128s isn't measured. It's expected to be much slower and is the case that most needs a number.
  - x86_64 validator hardware: absolute numbers will differ, though the ratios should broadly hold.

## Reproduce

```sh
rustup target add wasm32-unknown-unknown --toolchain stable
rustup run stable cargo build -p pq-bench-guest --release --target wasm32-unknown-unknown
rustup run stable cargo run -p pq-bench-runner --release -- \
  target/wasm32-unknown-unknown/release/pq_bench_guest.wasm 10000
```

`stable` is used because `ml-dsa` needs Rust 1.87. The repo pins 1.85.
