//! Arion admin set is storage-backed and rotatable by root without an upgrade.

use parity_scale_codec::{Decode, Encode};
use frame_support::{assert_noop, assert_ok, traits::{ConstU32, OnRuntimeUpgrade}, BoundedVec};
use hippius_mainnet_runtime::{
	migrations, AccountId, Arion, Runtime, RuntimeGenesisConfig, RuntimeOrigin, System,
};
use pallet_arion::{AdminAccounts, Error};
use sp_core::crypto::Ss58Codec;
use sp_runtime::{AccountId32, BuildStorage, DispatchError};

fn legacy() -> AccountId {
	AccountId32::from_ss58check("5CVXqxb7mhFTtZVw5BJ8M2ujND9PFymSDxF8bkod6Sm4XJTW").unwrap()
}

fn account(seed: u8) -> AccountId {
	AccountId32::new([seed; 32])
}

type AdminList = BoundedVec<AccountId, ConstU32<{ pallet_arion::MAX_ADMIN_ACCOUNTS }>>;

fn bounded(v: Vec<AccountId>) -> AdminList {
	v.try_into().unwrap()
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
		assert_ok!(Arion::set_admin_accounts(RuntimeOrigin::root(), bounded(vec![account(7)])));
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
			bounded(vec![account(3), account(1), account(3)])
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
			Arion::set_admin_accounts(RuntimeOrigin::signed(legacy()), bounded(vec![account(1)])),
			DispatchError::BadOrigin
		);
		assert_noop!(
			Arion::set_admin_accounts(RuntimeOrigin::root(), bounded(vec![])),
			Error::<Runtime>::EmptyAdminAccounts
		);
		// Oversized input can't even be built/decoded as the call argument.
		let too_many: Vec<AccountId> =
			(0..=pallet_arion::MAX_ADMIN_ACCOUNTS as u8).map(account).collect();
		assert!(AdminList::try_from(too_many.clone()).is_err());
		assert!(AdminList::decode(&mut &too_many.encode()[..]).is_err());
		assert!(matches!(
			pallet_arion::Pallet::<Runtime>::normalize_admins(too_many),
			Err(Error::<Runtime>::TooManyAdminAccounts)
		));
	});
}

/// Fresh chains get admins from the chain-spec genesis patch (the upgrade migration
/// never runs at genesis). Goes through the same `build_state` path the node uses for
/// `"arion": { "adminAccounts": [...] }`, so the JSON key name is checked too.
#[test]
fn genesis_patch_seeds_admins() {
	// The node merges the chain-spec patch onto the default config; do the same.
	let mut genesis = serde_json::to_value(RuntimeGenesisConfig::default()).unwrap();
	genesis["arion"]["adminAccounts"] = serde_json::json!([account(9), legacy(), account(9)]);
	let mut ext = sp_io::TestExternalities::new(Default::default());
	ext.execute_with(|| {
		frame_support::genesis_builder_helper::build_state::<RuntimeGenesisConfig>(
			serde_json::to_vec(&genesis).unwrap(),
		)
		.unwrap();
	});
	ext.execute_with(|| {
		let mut want = vec![account(9), legacy()];
		want.sort();
		assert_eq!(AdminAccounts::<Runtime>::get().into_inner(), want);
		System::set_block_number(1);
		assert_ok!(Arion::set_lockup_enabled(RuntimeOrigin::signed(legacy()), true));
	});
}
