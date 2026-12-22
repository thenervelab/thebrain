//! Replay-protection bookkeeping in pallet-account-profile, against the real runtime (the
//! pallet's own mock no longer compiles).

use crate::*;
use frame_support::traits::{GetStorageVersion, OnRuntimeUpgrade, StorageVersion};
use pallet_account_profile::{
	migrations::InitUsedChallengeCount, UsedChallengeCount, UsedChallenges, MAX_USED_CHALLENGES,
};
use sp_core::H256;
use sp_runtime::BuildStorage;

fn ext() -> sp_io::TestExternalities {
	frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap().into()
}

fn h(i: u32) -> H256 {
	H256::from_low_u64_be(i as u64 + 1)
}

#[test]
fn used_challenges_are_counted_and_capped() {
	ext().execute_with(|| {
		for i in 0..MAX_USED_CHALLENGES + 5 {
			AccountProfile::record_used_challenge(h(i), 100);
		}
		assert_eq!(UsedChallengeCount::<Runtime>::get(), MAX_USED_CHALLENGES);
		assert_eq!(UsedChallenges::<Runtime>::iter_keys().count() as u32, MAX_USED_CHALLENGES);
		// The newest challenge is always kept.
		assert!(UsedChallenges::<Runtime>::contains_key(h(MAX_USED_CHALLENGES + 4)));
	});
}

#[test]
fn migration_initialises_the_count_once() {
	ext().execute_with(|| {
		StorageVersion::new(0).put::<AccountProfile>();
		for i in 0..7 {
			UsedChallenges::<Runtime>::insert(h(i), 100u64);
		}
		InitUsedChallengeCount::<Runtime>::on_runtime_upgrade();
		assert_eq!(UsedChallengeCount::<Runtime>::get(), 7);
		assert_eq!(AccountProfile::on_chain_storage_version(), 1);
		assert_eq!(AccountProfile::on_chain_storage_version(), AccountProfile::in_code_storage_version());

		// Already at v1: a second run does nothing.
		UsedChallenges::<Runtime>::insert(h(99), 100u64);
		InitUsedChallengeCount::<Runtime>::on_runtime_upgrade();
		assert_eq!(UsedChallengeCount::<Runtime>::get(), 7);
	});
}
