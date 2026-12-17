//! `submit_hot_keys_info` takes a whitelisted validator or one of its proxies, resolved
//! through the whitelist's own proxy lists.

use frame_support::{assert_noop, assert_ok, BoundedVec};
use hippius_mainnet_runtime::{AccountId, ProxyType, Runtime, RuntimeOrigin, System};
use pallet_registration::{ColdkeyNodeInfoLite, ColdkeyNodeRegistrationV2, NodeType, OwnerToNode, Status};
use sp_runtime::{AccountId32, BuildStorage};

type Metagraph = pallet_metagraph::Pallet<Runtime>;

fn account(seed: u8) -> AccountId {
	AccountId32::new([seed; 32])
}

fn new_test_ext() -> sp_io::TestExternalities {
	let t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(t);
	ext.execute_with(|| System::set_block_number(1));
	ext
}

fn register_validator(owner: &AccountId, node_id: &[u8]) {
	ColdkeyNodeRegistrationV2::<Runtime>::insert(
		node_id.to_vec(),
		Some(ColdkeyNodeInfoLite {
			node_id: node_id.to_vec(),
			node_type: NodeType::Validator,
			status: Status::Online,
			registered_at: 1,
			owner: owner.clone(),
		}),
	);
	OwnerToNode::<Runtime>::insert(owner, vec![node_id.to_vec()]);
}

fn add_proxy(delegator: &AccountId, delegate: &AccountId) {
	let defs: BoundedVec<_, _> = vec![pallet_proxy::ProxyDefinition {
		delegate: delegate.clone(),
		proxy_type: ProxyType::NonTransfer,
		delay: 0u64,
	}]
	.try_into()
	.unwrap();
	pallet_proxy::Proxies::<Runtime>::insert(delegator, (defs, 0u128));
}

fn submit(who: &AccountId) -> sp_runtime::DispatchResultWithInfo<frame_support::dispatch::PostDispatchInfo> {
	Metagraph::submit_hot_keys_info(RuntimeOrigin::signed(who.clone()), vec![], vec![])
}

#[test]
fn whitelisted_validator_and_its_proxy_can_submit() {
	new_test_ext().execute_with(|| {
		let validator = account(1);
		let proxy = account(2);
		register_validator(&validator, b"validator-node");
		pallet_metagraph::WhitelistedValidators::<Runtime>::put(vec![validator.clone()]);
		add_proxy(&validator, &proxy);

		assert_ok!(submit(&validator));
		assert_ok!(submit(&proxy));
	});
}

#[test]
fn others_are_refused_even_with_a_validator_node() {
	new_test_ext().execute_with(|| {
		let validator = account(1);
		let outsider = account(3);
		register_validator(&validator, b"validator-node");
		register_validator(&outsider, b"outsider-node");
		pallet_metagraph::WhitelistedValidators::<Runtime>::put(vec![validator.clone()]);

		assert_noop!(submit(&outsider), pallet_metagraph::Error::<Runtime>::NotWhitelistedValidator);
		// A proxy of a non-whitelisted node owner is refused too.
		let outsiders_proxy = account(4);
		add_proxy(&outsider, &outsiders_proxy);
		assert_noop!(
			submit(&outsiders_proxy),
			pallet_metagraph::Error::<Runtime>::NotWhitelistedValidator
		);
	});
}
