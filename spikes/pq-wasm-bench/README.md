# Spike: PQ signature verification cost in Wasm (ML-DSA-65, SLH-DSA)

Phase 0 of the post-quantum migration plan asks whether ML-DSA verification is cheap enough to run inside the runtime (Wasm), or whether we need a host function and a node release. This spike answers that for ML-DSA-65 and SLH-DSA (128s, 128f).

It's a standalone workspace, outside the chain build.

## Result

Measured 2026-12-08 on an Apple M-series laptop (aarch64), wasmtime 8.0.1 (the node's version) with cranelift `Speed` and no SIMD. That's the same engine settings the runtime runs under. Results are averaged over 10,000 verifications and stable to about 2% across runs.

| Scheme | Crate | µs per verify | vs ed25519 | Signature | Public key |
|---|---|---|---|---|---|
| ed25519 (baseline) | `ed25519-zebra` 4.0.3 (what the node uses) | 48 | 1.0x | 64 B | 32 B |
| ML-DSA-65 | `fips204` 0.5.0 | 82 | 1.7x | 3,309 B | 1,952 B |
| ML-DSA-65 | RustCrypto `ml-dsa` 0.1.2 | 146 | 3.0x | 3,309 B | 1,952 B |
| SLH-DSA-SHA2-128s | `fips205` 0.5.0 | 658 | 13.6x | 7,856 B | 32 B |
| SLH-DSA-SHAKE-128s | `fips205` 0.5.0 | 942 | 19.5x | 7,856 B | 32 B |
| SLH-DSA-SHA2-128f | `fips205` 0.5.0 | 1,811 | 37.5x | 17,088 B | 32 B |

The SLH-DSA rows were added 2026-12-09, on the same machine and settings, averaged over 1,000 verifications. Two runs agreed within 2%.

### ML-DSA-65 by message length

Added 2026-12-11, same machine and settings. Transactions sign the full payload (no 256-byte hashing), so verification cost grows with transaction size:

| Signed bytes | µs per verify |
|---|---|
| 100 | 81.3 |
| 1,000 | 82.4 |
| 10,000 | 94.8 |
| 100,000 | 215.7 |
| 1,000,000 | 1,439.8 |
| 3,932,160 (largest normal extrinsic) | 5,440.1 |

Linear fit: **80.1 µs + 1.36 ns per byte**.

### Testnet validator (x86_64), 2026-12-11

Same benchmark, same engine settings, on the testnet validator. Everything is about 6x slower than the laptop, ed25519 included, so the ratios hold:

| Scheme | µs per verify | vs ed25519 |
|---|---|---|
| ed25519 (ed25519-zebra) | 245.9 | 1.0x |
| ML-DSA-65 (fips204) | 519.9 | 2.1x |
| ML-DSA-65 (ml-dsa) | 952.2 | 3.9x |
| SLH-DSA-SHA2-128s | 3,829.4 | 15.6x |
| SLH-DSA-SHAKE-128s | 6,983.0 | 28.4x |
| SLH-DSA-SHA2-128f | 10,605.5 | 43.1x |

| Signed bytes | µs per verify |
|---|---|
| 100 | 535.6 |
| 1,000 | 548.7 |
| 10,000 | 641.6 |
| 100,000 | 1,562.0 |
| 1,000,000 | 10,905.7 |
| 3,932,160 | 41,805.2 |

Linear fit: **511.6 µs + 10.49 ns per byte**. This is the PQ verify weight in #96 (`pallet_pq_keys::pq_verify_weight`), because weight must cover the slowest validator.

## What it means

- **No host function is needed for ML-DSA-65.** Verifying in Wasm costs 1.7x an ed25519 verify with `fips204`. A hybrid ML-DSA-65 + Ed25519 signature is about 130 µs, still well within one extrinsic's budget. Staying in Wasm also avoids the CPU-dependent native code paths behind RUSTSEC-2026-0125.
- **`fips204` is the stronger candidate on these criteria:**
  - It's 1.8x faster than `ml-dsa` in Wasm.
  - Its MSRV is Rust 1.85, which matches our pinned toolchain. `ml-dsa` 0.1.2 (via `module-lattice` 0.2.4) needs Rust 1.87, so adopting it means a toolchain bump.
  - It builds `no_std` without `alloc`. (The allocator in the guest is only for the `ed25519-zebra` baseline.)
- **Not covered yet:**
  - Neither crate is audited.
  - Test vectors: the NIST ACVP gate exists (`primitives/pq/tests/acvp.rs`, run in CI) for `fips204` and `fips205`. Wycheproof and CCTV vectors are still open.
  - x86_64 validator hardware: absolute numbers will differ, though the ratios should broadly hold.

### SLH-DSA

- **It fits in Wasm as well, so no host function is needed.** SHA2-128s verifies in about 0.66 ms, so a 2-second block's compute budget still holds roughly 3,000 verifies, far above our transaction volume.
- **Size, not CPU, is the real cost.** A 128s signature is 7,856 B, 2.4x ML-DSA-65's 3,309 B. With the Step 1 byte fee (`MILLIUNIT / 2` per byte), the signature alone adds about 3.9 HIPPIUS per transaction, against about 1.65 for ML-DSA-65. It also cuts the number of transactions per block, by size, to about 40% of ML-DSA's.
- **The tiny public key (32 B) is its advantage.** An SLH-DSA key fits where an AccountId does today, while ML-DSA-65 needs 1,952 B on chain per registered key.
- **SHA2 beats SHAKE by 1.4x in Wasm, and "f" is the wrong choice for us.** The 128f set signs faster but verifies 2.7x slower and doubles the signature size, and we verify far more often than we sign.
- **The likely role is a backup scheme.** Its security rests only on hash functions, which makes it a hedge if lattice schemes break. It suits rare, high-value operations (sudo/multisig keys, recovery keys), with ML-DSA-65 for everyday accounts.

## Reproduce

```sh
rustup target add wasm32-unknown-unknown --toolchain stable
rustup run stable cargo build -p pq-bench-guest --release --target wasm32-unknown-unknown
rustup run stable cargo run -p pq-bench-runner --release -- \
  target/wasm32-unknown-unknown/release/pq_bench_guest.wasm 10000
```

`stable` is used because `ml-dsa` needs Rust 1.87. The repo pins 1.85.
