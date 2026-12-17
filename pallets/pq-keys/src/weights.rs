//! Weights for pallet-pq-keys.
//!
//! Measured by `benchmarking.rs` on the testnet validator (x86_64, the same spec as the
//! mainnet validators) on 2026-12-15: `--chain benchmark`, steps 50, repeat 20, compiled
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
	fn seal_accounts(n: u32) -> Weight;
	fn unseal_accounts(n: u32) -> Weight;
}

/// Weights using runtime `DbWeight`.
pub struct SubstrateWeight<T>(PhantomData<T>);
impl<T: frame_system::Config> WeightInfo for SubstrateWeight<T> {
	/// Measured 1034 µs on the testnet validator (with the bind deposit).
	/// Storage: PqKeyOf (r:1 w:1), Sealed (r:1), System::BlockHash (r:1), Balances::Holds (r:1 w:1).
	fn bind_pq_key() -> Weight {
		Weight::from_parts(1_034_000_000, 9560)
			.saturating_add(T::DbWeight::get().reads(4_u64))
			.saturating_add(T::DbWeight::get().writes(2_u64))
	}

	/// Measured 927.5 µs on the testnet validator. Storage: PqKeyOf (r:1 w:1), System::BlockHash (r:1).
	fn rotate_pq_key() -> Weight {
		Weight::from_parts(927_500_000, 7000)
			.saturating_add(T::DbWeight::get().reads(2_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}

	/// Measured 913 µs on the testnet validator. Storage: System::BlockHash (r:1), PqKeyOf (r:1 w:1),
	/// Sealed (r:1).
	fn force_set_pq_key() -> Weight {
		Weight::from_parts(913_000_000, 2523)
			.saturating_add(T::DbWeight::get().reads(3_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}

	/// Measured 26.82 µs on the testnet validator. Storage: ClassicalFrozen (w:1).
	fn set_classical_frozen() -> Weight {
		Weight::from_parts(26_820_000, 0)
			.saturating_add(T::DbWeight::get().reads(2_u64))
			.saturating_add(T::DbWeight::get().writes(1_u64))
	}

	/// Not measured yet: one Sealed read and write per account, plus a margin. Storage: Sealed
	/// (r:n w:n).
	fn seal_accounts(n: u32) -> Weight {
		Weight::from_parts(10_000_000, 0)
			.saturating_add(Weight::from_parts(5_000_000, 2500).saturating_mul(n.into()))
			.saturating_add(T::DbWeight::get().reads(n.into()))
			.saturating_add(T::DbWeight::get().writes(n.into()))
	}

	/// As `seal_accounts`. Storage: Sealed (r:n w:n).
	fn unseal_accounts(n: u32) -> Weight {
		Self::seal_accounts(n)
	}
}

impl WeightInfo for () {
	/// Measured 1034 µs on the testnet validator (with the bind deposit).
	/// Storage: PqKeyOf (r:1 w:1), Sealed (r:1), System::BlockHash (r:1), Balances::Holds (r:1 w:1).
	fn bind_pq_key() -> Weight {
		Weight::from_parts(1_034_000_000, 9560)
			.saturating_add(RocksDbWeight::get().reads(4_u64))
			.saturating_add(RocksDbWeight::get().writes(2_u64))
	}

	/// Measured 927.5 µs on the testnet validator. Storage: PqKeyOf (r:1 w:1), System::BlockHash (r:1).
	fn rotate_pq_key() -> Weight {
		Weight::from_parts(927_500_000, 7000)
			.saturating_add(RocksDbWeight::get().reads(2_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}

	/// Measured 913 µs on the testnet validator. Storage: System::BlockHash (r:1), PqKeyOf (r:1 w:1),
	/// Sealed (r:1).
	fn force_set_pq_key() -> Weight {
		Weight::from_parts(913_000_000, 2523)
			.saturating_add(RocksDbWeight::get().reads(3_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}

	/// Measured 26.82 µs on the testnet validator. Storage: ClassicalFrozen (w:1).
	fn set_classical_frozen() -> Weight {
		Weight::from_parts(26_820_000, 0)
			.saturating_add(RocksDbWeight::get().reads(2_u64))
			.saturating_add(RocksDbWeight::get().writes(1_u64))
	}

	/// Not measured yet: one Sealed read and write per account, plus a margin. Storage: Sealed
	/// (r:n w:n).
	fn seal_accounts(n: u32) -> Weight {
		Weight::from_parts(10_000_000, 0)
			.saturating_add(Weight::from_parts(5_000_000, 2500).saturating_mul(n.into()))
			.saturating_add(RocksDbWeight::get().reads(n.into()))
			.saturating_add(RocksDbWeight::get().writes(n.into()))
	}

	/// As `seal_accounts`. Storage: Sealed (r:n w:n).
	fn unseal_accounts(n: u32) -> Weight {
		Self::seal_accounts(n)
	}
}
