//! The compute-scoring authority set lives in storage: seeded by migration with the account the
//! runtime used to hardcode, and rotatable by root.

use frame_support::{assert_noop, assert_ok, traits::{OnRuntimeUpgrade, SortedMembers}};
use hippius_mainnet_runtime::{
	migrations::{SeedComputeScoringAuthorities, LEGACY_COMPUTE_SCORING_AUTHORITY},
	AccountId, ComputeScoringAuthorityMembers, Runtime, RuntimeOrigin, System,
};
use sp_core::crypto::Ss58Codec;
use sp_runtime::{AccountId32, BuildStorage, DispatchError};

type Utils = pallet_utils::Pallet<Runtime>;

fn new_test_ext() -> sp_io::TestExternalities {
	let t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(t);
	ext.execute_with(|| System::set_block_number(1));
	ext
}

fn legacy() -> AccountId {
	LEGACY_COMPUTE_SCORING_AUTHORITY.into()
}

#[test]
fn legacy_key_is_the_previously_hardcoded_account() {
	assert_eq!(legacy().to_ss58check(), "5CP9wzk9G3kMdJmNyAsWGWVWDQE7Goe1dUvKtMv51EoXs563");
}

#[test]
fn migration_seeds_the_legacy_account_once() {
	new_test_ext().execute_with(|| {
		assert!(!ComputeScoringAuthorityMembers::contains(&legacy()));
		SeedComputeScoringAuthorities::<Runtime>::on_runtime_upgrade();
		assert_eq!(ComputeScoringAuthorityMembers::sorted_members(), vec![legacy()]);

		// A rotated set is left alone by a later run.
		let new = AccountId32::new([7; 32]);
		assert_ok!(Utils::set_compute_scoring_authorities(RuntimeOrigin::root(), vec![new.clone()]));
		SeedComputeScoringAuthorities::<Runtime>::on_runtime_upgrade();
		assert_eq!(ComputeScoringAuthorityMembers::sorted_members(), vec![new.clone()]);
		assert!(!ComputeScoringAuthorityMembers::contains(&legacy()));
	});
}

#[test]
fn only_root_sets_a_bounded_non_empty_set() {
	new_test_ext().execute_with(|| {
		let a = AccountId32::new([1; 32]);
		let b = AccountId32::new([2; 32]);
		assert_noop!(
			Utils::set_compute_scoring_authorities(RuntimeOrigin::signed(a.clone()), vec![a.clone()]),
			DispatchError::BadOrigin
		);
		assert_noop!(
			Utils::set_compute_scoring_authorities(RuntimeOrigin::root(), vec![]),
			pallet_utils::Error::<Runtime>::EmptyComputeScoringAuthorities
		);
		let too_many: Vec<AccountId> = (0..=pallet_utils::MAX_COMPUTE_SCORING_AUTHORITIES)
			.map(|i| AccountId32::new([i as u8 + 10; 32]))
			.collect();
		assert_noop!(
			Utils::set_compute_scoring_authorities(RuntimeOrigin::root(), too_many),
			pallet_utils::Error::<Runtime>::TooManyComputeScoringAuthorities
		);
		// Stored sorted and deduplicated.
		assert_ok!(Utils::set_compute_scoring_authorities(
			RuntimeOrigin::root(),
			vec![b.clone(), a.clone(), b.clone()]
		));
		assert_eq!(ComputeScoringAuthorityMembers::sorted_members(), vec![a, b]);
	});
}
