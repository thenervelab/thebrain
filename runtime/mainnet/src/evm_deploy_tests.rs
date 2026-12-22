//! Ethereum transactions can deploy contracts only from `EVM::WhitelistedCreators`.

use crate::{deploy_not_whitelisted, EthereumTransaction, Runtime, RuntimeCall};
use fp_self_contained::SelfContainedCall;
use frame_support::dispatch::DispatchInfo;
use pallet_ethereum::TransactionAction;
use sp_core::{H160, H256, U256};

fn legacy(action: TransactionAction) -> pallet_ethereum::Call<Runtime> {
	let tx = ethereum::LegacyTransaction {
		nonce: U256::zero(),
		gas_price: U256::from(1_000_000_000u64),
		gas_limit: U256::from(1_000_000u64),
		action,
		value: U256::zero(),
		input: vec![0x60, 0x00],
		signature: ethereum::TransactionSignature::new(
			27,
			H256::from_low_u64_be(1),
			H256::from_low_u64_be(1),
		)
		.unwrap(),
	};
	pallet_ethereum::Call::transact { transaction: EthereumTransaction::Legacy(tx) }
}

#[test]
fn deploys_need_a_whitelisted_creator() {
	sp_io::TestExternalities::default().execute_with(|| {
		let deployer = H160::repeat_byte(7);
		let create = legacy(TransactionAction::Create);
		assert!(deploy_not_whitelisted(&create, &deployer));

		pallet_evm::WhitelistedCreators::<Runtime>::put(vec![deployer]);
		assert!(!deploy_not_whitelisted(&create, &deployer));
		assert!(deploy_not_whitelisted(&create, &H160::repeat_byte(8)));
	});
}

#[test]
fn calls_to_contracts_are_not_affected() {
	sp_io::TestExternalities::default().execute_with(|| {
		let call = legacy(TransactionAction::Call(H160::repeat_byte(1)));
		assert!(!deploy_not_whitelisted(&call, &H160::repeat_byte(7)));
	});
}

#[test]
fn a_deploy_from_outside_the_whitelist_is_invalid() {
	sp_io::TestExternalities::default().execute_with(|| {
		let call = RuntimeCall::Ethereum(legacy(TransactionAction::Create));
		let info = DispatchInfo::default();
		let source = H160::repeat_byte(7);
		assert!(matches!(call.validate_self_contained(&source, &info, 0), Some(Err(_))));
		assert!(matches!(call.pre_dispatch_self_contained(&source, &info, 0), Some(Err(_))));
	});
}
