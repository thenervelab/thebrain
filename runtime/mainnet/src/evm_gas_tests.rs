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
fn gas_converts_at_weight_per_gas_without_proof_size() {
	ext().execute_with(|| {
		assert_eq!(per_gas(), 25_000);
		let w = Mapping::gas_to_weight(1_000_000, false);
		assert_eq!(w.ref_time(), 1_000_000 * 25_000);
		// No PoV metering: pallet-ethereum only meters proof size when this is > 0.
		assert_eq!(w.proof_size(), 0);
		assert_eq!(Mapping::weight_to_gas(w), 1_000_000);
	});
}

#[test]
fn a_transaction_at_the_block_gas_limit_passes_check_weight() {
	let gas = <Runtime as pallet_evm::Config>::BlockGasLimit::get().low_u64();
	let normal = <Runtime as frame_system::Config>::BlockWeights::get()
		.get(frame_support::dispatch::DispatchClass::Normal)
		.clone();
	let max_extrinsic = normal.max_extrinsic.unwrap();
	// What CheckWeight compares: the transaction's weight plus the base extrinsic weight.
	let w = Mapping::gas_to_weight(gas, true).saturating_add(normal.base_extrinsic);
	assert!(w.ref_time() <= max_extrinsic.ref_time(), "{w:?} > {max_extrinsic:?}");
	// One more gas would not fit, so the limit is as high as it can be.
	let over = Mapping::gas_to_weight(gas + 1, true).saturating_add(normal.base_extrinsic);
	assert!(over.ref_time() > max_extrinsic.ref_time());
	// And it is most of the Normal budget, so EVM execution is not underweighted.
	let max_total = normal.max_total.unwrap();
	assert!(w.ref_time() * 10 >= max_total.ref_time() * 8, "{w:?} vs {max_total:?}");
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

	// Even the most expensive (BLS) takes under 6% of a block's gas.
	let block_gas = <Runtime as pallet_evm::Config>::BlockGasLimit::get().low_u64();
	assert!(bls::verify_gas::<Runtime>(0) * 100 < block_gas * 6, "block gas {block_gas}");
}

#[test]
fn frontier_curve25519_and_ed25519_precompiles_charge_validator_time() {
	use crate::precompiles::*;
	assert_eq!(PricedCurve25519Add::GAS, 10_800);
	assert_eq!(PricedCurve25519ScalarMul::GAS, 13_600);
	assert_eq!(PricedEd25519Verify::GAS, 12_000);
}
