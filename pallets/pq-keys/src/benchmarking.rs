//! Benchmarks for pallet-pq-keys.
//!
//! The three key-setting calls are dominated by one ML-DSA-65 verification (the proof of
//! possession over the 64-byte [`Pallet::bind_message`]). Each is posed at its most expensive
//! path: `bind_pq_key` holds the deposit, `force_set_pq_key` replaces an existing key.
//!
//! Run:
//!
//! ```text
//! cargo build --release --features runtime-benchmarks
//! ./target/release/hippius benchmark pallet \
//!     --chain benchmark \
//!     --pallet pallet_pq_keys \
//!     --extrinsic '*' \
//!     --steps 50 --repeat 20
//! ```

#![cfg(feature = "runtime-benchmarks")]

use super::*;
use crate::pallet::{ClassicalFrozen, Pallet as PqKeys, PqKeyOf};
use fips204::ml_dsa_65;
use fips204::traits::{KeyGen, SerDes, Signer};
use frame_benchmarking::v2::*;
use frame_support::traits::{
	fungible::{Inspect, InspectHold, Mutate},
	Get,
};
use frame_system::RawOrigin;
use sp_runtime::traits::Saturating;

/// A deterministic ML-DSA-65 key and its proof of possession for `who`.
fn key_and_proof<T: Config>(seed: u8, who: &T::AccountId) -> (PqPublicKey, PqSignature) {
	key_and_proof_for::<T>(seed, who, ProofOf::Bind)
}

/// The same, with the proof for `op` (against the key bound now).
fn key_and_proof_for<T: Config>(seed: u8, who: &T::AccountId, op: ProofOf) -> (PqPublicKey, PqSignature) {
	let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(&[seed; 32]);
	let (msg, ctx) = PqKeys::<T>::proof_message(who, op);
	let proof = sk.try_sign_with_seed(&[7; 32], &msg, ctx).expect("ML-DSA signing");
	(pk.into_bytes().to_vec().try_into().unwrap(), proof.to_vec().try_into().unwrap())
}

#[benchmarks]
mod benchmarks {
	use super::*;

	#[benchmark]
	fn bind_pq_key() {
		let who: T::AccountId = whitelisted_caller();
		let deposit = T::BindDeposit::get();
		T::Currency::set_balance(&who, deposit.saturating_mul(10u32.into()).saturating_add(T::Currency::minimum_balance()));
		let (pk, proof) = key_and_proof::<T>(1, &who);
		ExtrinsicSigner::<T>::put(&who);

		#[extrinsic_call]
		_(RawOrigin::Signed(who.clone()), pk, proof);

		assert!(PqKeys::<T>::is_bound(&who));
		assert_eq!(T::Currency::balance_on_hold(&HoldReason::BindDeposit.into(), &who), deposit);
	}

	#[benchmark]
	fn rotate_pq_key() {
		let who: T::AccountId = whitelisted_caller();
		let (old, _) = key_and_proof::<T>(1, &who);
		PqKeyOf::<T>::insert(&who, old.clone());
		let (pk, proof) = key_and_proof_for::<T>(2, &who, ProofOf::Rotate);
		ExtrinsicSigner::<T>::put(&who);

		#[extrinsic_call]
		_(RawOrigin::Signed(who.clone()), pk.clone(), proof);

		assert_eq!(PqKeyOf::<T>::get(&who), Some(pk));
	}

	#[benchmark]
	fn force_set_pq_key() {
		let who: T::AccountId = account("who", 0, 0);
		let (old, _) = key_and_proof::<T>(1, &who);
		PqKeyOf::<T>::insert(&who, old);
		let (pk, proof) = key_and_proof_for::<T>(2, &who, ProofOf::ForceSet);

		#[extrinsic_call]
		_(RawOrigin::Root, who.clone(), pk.clone(), proof);

		assert_eq!(PqKeyOf::<T>::get(&who), Some(pk));
	}

	#[benchmark]
	fn seal_accounts(n: Linear<1, MAX_SEAL_BATCH>) {
		let accounts: sp_std::vec::Vec<T::AccountId> = (0..n).map(|i| account("keyless", i, 0)).collect();
		let bounded: frame_support::BoundedVec<_, _> = accounts.clone().try_into().unwrap();

		#[extrinsic_call]
		_(RawOrigin::Root, bounded);

		assert!(accounts.iter().all(PqKeys::<T>::is_sealed));
	}

	#[benchmark]
	fn unseal_accounts(n: Linear<1, MAX_SEAL_BATCH>) {
		let accounts: sp_std::vec::Vec<T::AccountId> = (0..n).map(|i| account("keyless", i, 0)).collect();
		for who in &accounts {
			PqKeys::<T>::seal(who);
		}
		let bounded: frame_support::BoundedVec<_, _> = accounts.clone().try_into().unwrap();

		#[extrinsic_call]
		_(RawOrigin::Root, bounded);

		assert!(!accounts.iter().any(PqKeys::<T>::is_sealed));
	}

	#[benchmark]
	fn set_classical_frozen() {
		// The freeze needs the Root key bound (its two reads are the costly path).
		if let Some(root_key) = T::RootKey::get() {
			PqKeyOf::<T>::insert(&root_key, key_and_proof::<T>(3, &root_key).0);
		}

		#[extrinsic_call]
		_(RawOrigin::Root, true);

		assert!(ClassicalFrozen::<T>::get());
	}
}
