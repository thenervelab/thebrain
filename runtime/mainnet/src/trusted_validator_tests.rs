//! Calls gated only on a `Validator` node are restricted to the Hippius-operated validators
//! ([`pallet_utils::TRUSTED_VALIDATORS`]): since HIP-01 anyone with an SN75 permit can register one.

use super::*;
use sp_runtime::traits::Dispatchable;

fn acc(b: u8) -> AccountId {
	AccountId::from([b; 32])
}

fn ext() -> sp_io::TestExternalities {
	let mut ext = sp_io::TestExternalities::default();
	ext.execute_with(|| System::set_block_number(1));
	ext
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
fn only_trusted_validators_write_other_accounts_file_stats() {
	ext().execute_with(|| {
		let trusted = trusted_validator();
		let outsider = acc(7);
		register_validator(&trusted, b"trusted-node");
		register_validator(&outsider, b"outsider-node");

		let call = RuntimeCall::Arion(pallet_arion::Call::update_user_file_size {
			account_id: acc(1),
			file_size: 1,
			file_count: 1,
		});
		assert!(call.clone().dispatch(RuntimeOrigin::signed(trusted)).is_ok());
		let err = call.dispatch(RuntimeOrigin::signed(outsider)).unwrap_err();
		assert_eq!(err.error, pallet_arion::Error::<Runtime>::NotTrustedValidator.into());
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
