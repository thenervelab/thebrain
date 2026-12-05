//! Arion admin set is storage-backed and rotatable by root without an upgrade.

use frame_support::{assert_noop, assert_ok, traits::OnRuntimeUpgrade};
use hippius_mainnet_runtime::{migrations, AccountId, Arion, Runtime, RuntimeOrigin, System};
use pallet_arion::{AdminAccounts, Error};
use sp_core::crypto::Ss58Codec;
use sp_runtime::{AccountId32, BuildStorage, DispatchError};

fn legacy() -> AccountId {
	AccountId32::from_ss58check("5CVXqxb7mhFTtZVw5BJ8M2ujND9PFymSDxF8bkod6Sm4XJTW").unwrap()
}

fn account(seed: u8) -> AccountId {
	AccountId32::new([seed; 32])
}

fn new_test_ext() -> sp_io::TestExternalities {
	let t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(t);
	ext.execute_with(|| System::set_block_number(1));
	ext
}

#[test]
fn legacy_constant_matches_old_hardcoded_ss58() {
	let k: AccountId = migrations::LEGACY_ARION_ADMIN.into();
	assert_eq!(k, legacy());
}

#[test]
fn migration_seeds_legacy_admin_once() {
	new_test_ext().execute_with(|| {
		assert!(AdminAccounts::<Runtime>::get().is_empty());
		migrations::SeedArionAdminAccounts::<Runtime>::on_runtime_upgrade();
		assert_eq!(AdminAccounts::<Runtime>::get().into_inner(), vec![legacy()]);

		// Already populated: a rerun must not clobber a rotated set.
		assert_ok!(Arion::set_admin_accounts(RuntimeOrigin::root(), vec![account(7)]));
		migrations::SeedArionAdminAccounts::<Runtime>::on_runtime_upgrade();
		assert_eq!(AdminAccounts::<Runtime>::get().into_inner(), vec![account(7)]);
	});
}

#[test]
fn root_rotates_admin_and_old_key_loses_access() {
	new_test_ext().execute_with(|| {
		migrations::SeedArionAdminAccounts::<Runtime>::on_runtime_upgrade();
		assert_ok!(Arion::set_lockup_enabled(RuntimeOrigin::signed(legacy()), true));

		assert_ok!(Arion::set_admin_accounts(
			RuntimeOrigin::root(),
			vec![account(3), account(1), account(3)]
		));
		// Sorted + deduped.
		assert_eq!(AdminAccounts::<Runtime>::get().into_inner(), vec![account(1), account(3)]);

		assert_noop!(
			Arion::set_lockup_enabled(RuntimeOrigin::signed(legacy()), false),
			DispatchError::BadOrigin
		);
		assert_ok!(Arion::set_lockup_enabled(RuntimeOrigin::signed(account(3)), false));
		assert_ok!(Arion::set_lockup_enabled(RuntimeOrigin::signed(account(1)), true));
	});
}

#[test]
fn only_root_can_rotate_and_set_must_be_valid() {
	new_test_ext().execute_with(|| {
		migrations::SeedArionAdminAccounts::<Runtime>::on_runtime_upgrade();
		// Not even the current admin can rotate.
		assert_noop!(
			Arion::set_admin_accounts(RuntimeOrigin::signed(legacy()), vec![account(1)]),
			DispatchError::BadOrigin
		);
		assert_noop!(
			Arion::set_admin_accounts(RuntimeOrigin::root(), vec![]),
			Error::<Runtime>::EmptyAdminAccounts
		);
		let too_many: Vec<AccountId> =
			(0..=pallet_arion::MAX_ADMIN_ACCOUNTS as u8).map(account).collect();
		assert_noop!(
			Arion::set_admin_accounts(RuntimeOrigin::root(), too_many),
			Error::<Runtime>::TooManyAdminAccounts
		);
	});
}
