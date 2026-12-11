//! Weights for pallet-pq-keys.
//!
//! Measured by `benchmarking.rs` (2026-12-11, steps 50, repeat 20, compiled Wasm,
//! `--chain benchmark`) on an Apple M-series laptop, then multiplied by 6.4: the ratio of
//! ML-DSA-65 verify time on the testnet validator (x86_64) to the same laptop in the #93
//! benchmark (519.9 / 81.4 µs). The calls are dominated by that one verification. Storage
//! counts and proof sizes are the benchmark's own.
//!
//! TODO before mainnet: re-run the benchmark on validator hardware and replace these.

#![allow(unused_imports)]

use frame_support::{
	traits::Get,
	weights::{constants::RocksDbWeight, Weight},
};
use sp_std::marker::PhantomData;

pub trait WeightInfo {
	fn bind_pq_key() -> Weight;
	fn rotate_pq_key() -> Weight;
	fn force_set_pq_key() -> Weight;
	fn set_classical_frozen() -> Weight;
}

/// Weights using runtime `DbWeight`.
pub struct SubstrateWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
	/// Measured 194 µs on Apple M-series; x6.4 = 1242 µs. Storage: PqKeyOf (r:1 w:1), System::BlockHash (r:1).
	fn bind_pq_key() -> Weight {
		Weight::from_parts(1242_000_000, 7000)
			.saturating_add(T::DbWeight::get().reads(2_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}

	/// Measured 180 µs on Apple M-series; x6.4 = 1152 µs. Storage: PqKeyOf (r:1 w:1), System::BlockHash (r:1).
	fn rotate_pq_key() -> Weight {
		Weight::from_parts(1152_000_000, 7000)
			.saturating_add(T::DbWeight::get().reads(2_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}

	/// Measured 189 µs on Apple M-series; x6.4 = 1210 µs. Storage: System::BlockHash (r:1), PqKeyOf (w:1).
	fn force_set_pq_key() -> Weight {
		Weight::from_parts(1210_000_000, 2523)
			.saturating_add(T::DbWeight::get().reads(1_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}

	/// Measured 4 µs on Apple M-series; x6.4 = 26 µs. Storage: ClassicalFrozen (w:1).
	fn set_classical_frozen() -> Weight {
		Weight::from_parts(26_000_000, 0)
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
}

impl WeightInfo for () {
	/// Measured 194 µs on Apple M-series; x6.4 = 1242 µs. Storage: PqKeyOf (r:1 w:1), System::BlockHash (r:1).
	fn bind_pq_key() -> Weight {
		Weight::from_parts(1242_000_000, 7000)
			.saturating_add(RocksDbWeight::get().reads(2_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}

	/// Measured 180 µs on Apple M-series; x6.4 = 1152 µs. Storage: PqKeyOf (r:1 w:1), System::BlockHash (r:1).
	fn rotate_pq_key() -> Weight {
		Weight::from_parts(1152_000_000, 7000)
			.saturating_add(RocksDbWeight::get().reads(2_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}

	/// Measured 189 µs on Apple M-series; x6.4 = 1210 µs. Storage: System::BlockHash (r:1), PqKeyOf (w:1).
	fn force_set_pq_key() -> Weight {
		Weight::from_parts(1210_000_000, 2523)
			.saturating_add(RocksDbWeight::get().reads(1_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}

	/// Measured 4 µs on Apple M-series; x6.4 = 26 µs. Storage: ClassicalFrozen (w:1).
	fn set_classical_frozen() -> Weight {
		Weight::from_parts(26_000_000, 0)
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
}
