//! EVM gas is counted in block weight at the same rate the block gas limit is derived from, and
//! the signature-verify precompiles charge for the work they do.

use crate::*;
use frame_support::traits::Get;
use pallet_evm::GasWeightMapping;
use sp_runtime::{BuildStorage, DigestItem};

type Mapping = <Runtime as pallet_evm::Config>::GasWeightMapping;

fn ext() -> sp_io::TestExternalities {
	frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap().into()
}

fn per_gas() -> u64 {
	<Runtime as pallet_evm::Config>::WeightPerGas::get().ref_time()
}

#[test]
fn gas_converts_at_weight_per_gas() {
	ext().execute_with(|| {
		assert_eq!(per_gas(), 25_000);
		let w = Mapping::gas_to_weight(1_000_000, false);
		assert_eq!(w.ref_time(), 1_000_000 * 25_000);
		assert_eq!(w.proof_size(), 1_000_000 / hippius_primitives::evm::GAS_LIMIT_POV_SIZE_RATIO);
		assert_eq!(Mapping::weight_to_gas(w), 1_000_000);
	});
}

#[test]
fn a_full_block_of_gas_fits_the_normal_weight_budget() {
	let gas = <Runtime as pallet_evm::Config>::BlockGasLimit::get().low_u64();
	let normal = <Runtime as frame_system::Config>::BlockWeights::get()
		.get(frame_support::dispatch::DispatchClass::Normal)
		.max_total
		.unwrap();
	let w = Mapping::gas_to_weight(gas, true);
	assert!(w.ref_time() <= normal.ref_time(), "{w:?} > {normal:?}");
	// And it is most of it, so EVM execution is not underweighted.
	assert!(w.ref_time() * 10 >= normal.ref_time() * 9, "{w:?} vs {normal:?}");
}

#[test]
fn no_digest_makes_evm_gas_weightless() {
	ext().execute_with(|| {
		let mut data = b"evm".to_vec();
		data.extend_from_slice(sp_core::H160::from_low_u64_be(2086).as_bytes());
		System::deposit_log(DigestItem::PreRuntime(*b"test", data));
		assert_eq!(Mapping::gas_to_weight(1_000, false).ref_time(), 1_000 * 25_000);
	});
}

#[test]
fn verify_precompiles_are_priced_from_measured_cost() {
	use pallet_evm_precompile_verify_bls381_signature as bls;
	use pallet_evm_precompile_verify_ecdsa_secp256k1_signature as k1;
	use pallet_evm_precompile_verify_ecdsa_secp256r1_signature as r1;
	use pallet_evm_precompile_verify_ecdsa_stark_signature as stark;

	assert_eq!(k1::verify_gas::<Runtime>(0), 25_576);
	assert_eq!(r1::verify_gas::<Runtime>(0), 163_000);
	assert_eq!(stark::verify_gas::<Runtime>(0), 890_068);
	assert_eq!(bls::verify_gas::<Runtime>(0), 2_748_748);
	// Longer messages cost more where the scheme hashes or reduces them.
	assert!(bls::verify_gas::<Runtime>(10_000) > bls::verify_gas::<Runtime>(0) + 100_000);

	// Even the most expensive (BLS) takes under 5% of a block's gas.
	let block_gas = <Runtime as pallet_evm::Config>::BlockGasLimit::get().low_u64();
	assert!(bls::verify_gas::<Runtime>(0) * 20 < block_gas, "block gas {block_gas}");
}
