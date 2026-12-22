//! Calls that used to be declared `Pays::No` now charge up front (`Pays::Yes`).
//! - Root-only calls stay free through sudo.
//! - Calls restricted to authorized callers (services, trusted validators, admins) refund on
//!   success, so a failing call pays and a successful one by its intended caller does not.
//! - Calls gated only on a `Validator` node refund only for the trusted validators: since HIP-01
//!   anyone with an SN75 permit can register one.
//! - Calls any user can make always pay.

use super::*;
use frame_support::dispatch::{GetDispatchInfo, Pays};
use sp_runtime::traits::Dispatchable;

fn acc(b: u8) -> AccountId {
	AccountId::from([b; 32])
}

fn ext() -> sp_io::TestExternalities {
	let mut ext = sp_io::TestExternalities::default();
	ext.execute_with(|| System::set_block_number(1));
	ext
}

fn calls() -> Vec<RuntimeCall> {
	vec![
		// root-only
		RuntimeCall::Credits(pallet_credits::Call::add_authority { authority: acc(1) }),
		RuntimeCall::Registration(pallet_registration::Call::set_fee_charging { enabled: true }),
		// signed
		RuntimeCall::Credits(pallet_credits::Call::set_alpha_price { price: 1 }),
		RuntimeCall::Credits(pallet_credits::Call::create_referral_code {}),
		RuntimeCall::AccountProfile(pallet_account_profile::Call::set_public_item {
			item: b"x".to_vec(),
		}),
		RuntimeCall::Registration(pallet_registration::Call::set_node_type_fee_floor {
			node_type: pallet_registration::NodeType::StorageMiner,
			fee: 1,
		}),
		// batch 2: root, admin, service, user
		RuntimeCall::Marketplace(pallet_marketplace::Call::set_charge_cap_admins {
			admins: vec![],
		}),
		RuntimeCall::Marketplace(pallet_marketplace::Call::set_account_charge_cap {
			who: acc(1),
			cap: None,
		}),
		RuntimeCall::RankingStorage(pallet_rankings::Call::update_rankings {
			weights: vec![],
			all_nodes_ss58: vec![],
			node_ids: vec![],
			node_types: vec![],
		}),
		RuntimeCall::Arion(pallet_arion::Call::claim_unbonded { child: acc(1) }),
	]
}

#[test]
fn calls_charge_up_front_and_have_weight() {
	for call in calls() {
		let info = call.get_dispatch_info();
		assert_eq!(info.pays_fee, Pays::Yes, "{call:?}");
		assert!(info.weight.ref_time() > 0, "{call:?}");
	}
}

#[test]
fn failing_call_pays() {
	ext().execute_with(|| {
		// Not an authority, so this fails, and the fee is kept.
		let call = RuntimeCall::Credits(pallet_credits::Call::set_alpha_price { price: 1 });
		let info = call.get_dispatch_info();
		let err = call.dispatch(RuntimeOrigin::signed(acc(2))).unwrap_err();
		assert_eq!(err.post_info.pays_fee(&info), Pays::Yes);

		// A root-only call sent directly by a signed account fails and pays too.
		let call = RuntimeCall::Credits(pallet_credits::Call::add_authority { authority: acc(2) });
		let info = call.get_dispatch_info();
		let err = call.dispatch(RuntimeOrigin::signed(acc(2))).unwrap_err();
		assert_eq!(err.post_info.pays_fee(&info), Pays::Yes);
	});
}

#[test]
fn successful_call_is_refunded() {
	ext().execute_with(|| {
		pallet_credits::Pallet::<Runtime>::add_authority(RuntimeOrigin::root(), acc(1)).unwrap();

		let call = RuntimeCall::Credits(pallet_credits::Call::set_alpha_price { price: 1 });
		let info = call.get_dispatch_info();
		let post = call.dispatch(RuntimeOrigin::signed(acc(1))).unwrap();
		assert_eq!(post.pays_fee(&info), Pays::No);

		let call = RuntimeCall::Registration(pallet_registration::Call::set_node_type_fee_floor {
			node_type: pallet_registration::NodeType::StorageMiner,
			fee: 1,
		});
		let info = call.get_dispatch_info();
		let post = call.dispatch(RuntimeOrigin::signed(acc(1))).unwrap();
		assert_eq!(post.pays_fee(&info), Pays::No);
	});
}

#[test]
fn root_calls_via_sudo_stay_free() {
	ext().execute_with(|| {
		// `pallet_sudo::Key` is private; write the storage item directly.
		frame_support::storage::unhashed::put(
			&frame_support::storage::storage_prefix(b"Sudo", b"Key"),
			&acc(9),
		);
		let inner = RuntimeCall::Credits(pallet_credits::Call::add_authority { authority: acc(3) });
		let call = RuntimeCall::Sudo(pallet_sudo::Call::sudo { call: Box::new(inner) });
		let info = call.get_dispatch_info();
		let post = call.dispatch(RuntimeOrigin::signed(acc(9))).unwrap();
		assert_eq!(post.pays_fee(&info), Pays::No);
	});
}

#[test]
fn admin_call_is_refunded_and_non_admin_pays() {
	ext().execute_with(|| {
		pallet_marketplace::Pallet::<Runtime>::set_charge_cap_admins(
			RuntimeOrigin::root(),
			vec![acc(4)],
		)
		.unwrap();
		let call = RuntimeCall::Marketplace(pallet_marketplace::Call::set_account_charge_cap {
			who: acc(1),
			cap: None,
		});
		let info = call.get_dispatch_info();
		let post = call.clone().dispatch(RuntimeOrigin::signed(acc(4))).unwrap();
		assert_eq!(post.pays_fee(&info), Pays::No);
		let err = call.dispatch(RuntimeOrigin::signed(acc(5))).unwrap_err();
		assert_eq!(err.post_info.pays_fee(&info), Pays::Yes);
	});
}

#[test]
fn user_call_pays_even_on_success() {
	ext().execute_with(|| {
		let call = RuntimeCall::Credits(pallet_credits::Call::create_referral_code {});
		let info = call.get_dispatch_info();
		let post = call.dispatch(RuntimeOrigin::signed(acc(6))).unwrap();
		assert_eq!(post.pays_fee(&info), Pays::Yes);
	});
}

/// Writes an online Validator node for `owner` straight into registration storage.
fn register_validator(owner: &AccountId, node_id: &[u8]) {
	use pallet_registration::{ColdkeyNodeInfoLite, NodeType, Status};
	pallet_registration::ColdkeyNodeRegistrationV2::<Runtime>::insert(
		node_id.to_vec(),
		Some(ColdkeyNodeInfoLite {
			node_id: node_id.to_vec(),
			node_type: NodeType::Validator,
			status: Status::Online,
			registered_at: 1,
			owner: owner.clone(),
		}),
	);
	pallet_registration::OwnerToNode::<Runtime>::insert(owner, vec![node_id.to_vec()]);
}

fn trusted_validator() -> AccountId {
	use sp_core::crypto::Ss58Codec;
	AccountId::from_ss58check(pallet_utils::TRUSTED_VALIDATORS[0]).unwrap()
}

#[test]
fn validator_call_is_refunded_only_for_trusted_validators() {
	ext().execute_with(|| {
		let trusted = trusted_validator();
		let outsider = acc(7);
		register_validator(&trusted, b"trusted-node");
		register_validator(&outsider, b"outsider-node");

		let call = RuntimeCall::AccountProfile(pallet_account_profile::Call::set_public_item {
			item: b"ab".to_vec(),
		});
		let info = call.get_dispatch_info();
		let post = call.clone().dispatch(RuntimeOrigin::signed(trusted.clone())).unwrap();
		assert_eq!(post.pays_fee(&info), Pays::No, "{call:?}");
		// An outsider's validator node passes the node-type check, but the call is not free.
		let post = call.clone().dispatch(RuntimeOrigin::signed(outsider.clone())).unwrap();
		assert_eq!(post.pays_fee(&info), Pays::Yes, "{call:?}");

		// Writing another account's file stats is for trusted validators only, and free for them.
		let call = RuntimeCall::Arion(pallet_arion::Call::update_user_file_size {
			account_id: acc(1),
			file_size: 1,
			file_count: 1,
		});
		let info = call.get_dispatch_info();
		let post = call.clone().dispatch(RuntimeOrigin::signed(trusted.clone())).unwrap();
		assert_eq!(post.pays_fee(&info), Pays::No);
		let err = call.dispatch(RuntimeOrigin::signed(outsider.clone())).unwrap_err();
		assert_eq!(err.error, pallet_arion::Error::<Runtime>::NotTrustedValidator.into());
	});
}

#[test]
fn user_file_size_batch_is_capped_and_weight_scales() {
	ext().execute_with(|| {
		let batch = |n: u32| {
			RuntimeCall::Arion(pallet_arion::Call::update_multiple_user_file_sizes {
				updates: (0..n)
					.map(|i| pallet_arion::UserStorageUsageUpdate {
						account_id: AccountId::from([(i % 256) as u8; 32]),
						file_size: 1,
						file_count: 1,
					})
					.collect(),
			})
		};
		let small = batch(1).get_dispatch_info().weight;
		let large = batch(100).get_dispatch_info().weight;
		assert!(large.ref_time() > small.ref_time());

		let trusted = trusted_validator();
		register_validator(&trusted, b"trusted-node");
		let max = pallet_arion::MAX_USER_FILE_SIZE_UPDATES_PER_CALL;
		assert!(batch(max).dispatch(RuntimeOrigin::signed(trusted.clone())).is_ok());
		let err = batch(max + 1).dispatch(RuntimeOrigin::signed(trusted)).unwrap_err();
		assert_eq!(err.error, pallet_arion::Error::<Runtime>::TooManyUserFileSizeUpdates.into());
	});
}

#[test]
fn only_trusted_validators_force_deregister_other_families_children() {
	ext().execute_with(|| {
		let outsider = acc(7);
		register_validator(&outsider, b"outsider-node");
		let err = RuntimeCall::Arion(pallet_arion::Call::force_deregister_child { child: acc(9) })
			.dispatch(RuntimeOrigin::signed(outsider.clone()))
			.unwrap_err();
		assert_eq!(err.error, pallet_arion::Error::<Runtime>::NotTrustedValidator.into());
		let err = RuntimeCall::ComputeScoring(pallet_compute_scoring::Call::force_deregister_child {
			child: acc(9),
		})
		.dispatch(RuntimeOrigin::signed(outsider))
		.unwrap_err();
		assert_eq!(err.error, pallet_compute_scoring::Error::<Runtime>::NotAValidator.into());

		// A trusted validator gets past the gate (and stops at the unknown child).
		let trusted = trusted_validator();
		register_validator(&trusted, b"trusted-node");
		let err = RuntimeCall::Arion(pallet_arion::Call::force_deregister_child { child: acc(9) })
			.dispatch(RuntimeOrigin::signed(trusted.clone()))
			.unwrap_err();
		assert_eq!(err.error, pallet_arion::Error::<Runtime>::ChildNotRegistered.into());
		let err = RuntimeCall::ComputeScoring(pallet_compute_scoring::Call::force_deregister_child {
			child: acc(9),
		})
		.dispatch(RuntimeOrigin::signed(trusted))
		.unwrap_err();
		assert_eq!(err.error, pallet_compute_scoring::Error::<Runtime>::ChildNotRegistered.into());
	});
}
