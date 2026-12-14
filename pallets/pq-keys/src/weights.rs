//! Weights for pallet-pq-keys.
//!
//! Measured by `benchmarking.rs` on the testnet validator (x86_64, the same spec as the
//! mainnet validators) on 2026-12-14: `--chain benchmark`, steps 50, repeat 20, compiled
//! Wasm. The calls are dominated by one ML-DSA-65 proof verification. Proof sizes are the
//! storage items' max encoded lengths (`PqKeyOf` 4477 + `System::BlockHash` 2523).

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
	/// 1053 µs: 861.7 µs measured on the testnet validator before the bind deposit, which added 43 µs
	/// on the laptop (194 -> 237 µs), scaled by the same validator/laptop ratio (4.44). Re-run on the
	/// validator. Storage: PqKeyOf (r:1 w:1), System::BlockHash (r:1), Balances::Holds (r:1 w:1).
	fn bind_pq_key() -> Weight {
		Weight::from_parts(1_053_000_000, 9560)
			.saturating_add(T::DbWeight::get().reads(3_u64))
			.saturating_add(T::DbWeight::get().writes(2_u64))
	}

	/// Measured 873.4 µs on the testnet validator. Storage: PqKeyOf (r:1 w:1), System::BlockHash (r:1).
	fn rotate_pq_key() -> Weight {
		Weight::from_parts(873_400_000, 7000)
			.saturating_add(T::DbWeight::get().reads(2_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}

	/// Measured 858.8 µs on the testnet validator. Storage: System::BlockHash (r:1), PqKeyOf (w:1).
	fn force_set_pq_key() -> Weight {
		Weight::from_parts(858_800_000, 2523)
			.saturating_add(T::DbWeight::get().reads(1_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}

	/// Measured 26.43 µs on the testnet validator. Storage: ClassicalFrozen (w:1).
	fn set_classical_frozen() -> Weight {
		Weight::from_parts(26_430_000, 0)
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}
}

impl WeightInfo for () {
	/// 1053 µs: 861.7 µs measured on the testnet validator before the bind deposit, which added 43 µs
	/// on the laptop (194 -> 237 µs), scaled by the same validator/laptop ratio (4.44). Re-run on the
	/// validator. Storage: PqKeyOf (r:1 w:1), System::BlockHash (r:1), Balances::Holds (r:1 w:1).
	fn bind_pq_key() -> Weight {
		Weight::from_parts(1_053_000_000, 9560)
			.saturating_add(RocksDbWeight::get().reads(3_u64))
			.saturating_add(RocksDbWeight::get().writes(2_u64))
	}

	/// Measured 873.4 µs on the testnet validator. Storage: PqKeyOf (r:1 w:1), System::BlockHash (r:1).
	fn rotate_pq_key() -> Weight {
		Weight::from_parts(873_400_000, 7000)
			.saturating_add(RocksDbWeight::get().reads(2_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}

	/// Measured 858.8 µs on the testnet validator. Storage: System::BlockHash (r:1), PqKeyOf (w:1).
	fn force_set_pq_key() -> Weight {
		Weight::from_parts(858_800_000, 2523)
			.saturating_add(RocksDbWeight::get().reads(1_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}

	/// Measured 26.43 µs on the testnet validator. Storage: ClassicalFrozen (w:1).
	fn set_classical_frozen() -> Weight {
		Weight::from_parts(26_430_000, 0)
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}
}
