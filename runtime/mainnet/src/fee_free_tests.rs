//! Calls that used to be declared `Pays::No` now charge up front and refund on success.
//! A failing call pays; a successful call by its intended caller does not.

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
