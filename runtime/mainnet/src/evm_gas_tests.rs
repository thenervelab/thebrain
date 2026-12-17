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
	// pallet-ethereum declares `gas_to_weight(gas, true)`, which has base_extrinsic already
	// subtracted, and CheckWeight adds it back: the total is exactly gas x WeightPerGas, and the
	// limit is max_extrinsic / WeightPerGas, rounded down.
	let w = Mapping::gas_to_weight(gas, true).saturating_add(normal.base_extrinsic);
	assert_eq!(w.ref_time(), gas * per_gas());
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

/// A precompile handle that only records gas, for running precompiles directly.
struct GasHandle {
	input: Vec<u8>,
	gas: u64,
	limit: Option<u64>,
}

impl fp_evm::PrecompileHandle for GasHandle {
	fn call(
		&mut self,
		_: sp_core::H160,
		_: Option<fp_evm::Transfer>,
		_: Vec<u8>,
		_: Option<u64>,
		_: bool,
		_: &fp_evm::Context,
	) -> (fp_evm::ExitReason, Vec<u8>) {
		unreachable!()
	}
	fn record_cost(&mut self, cost: u64) -> Result<(), fp_evm::ExitError> {
		if self.limit.is_some_and(|l| self.gas + cost > l) {
			return Err(fp_evm::ExitError::OutOfGas);
		}
		self.gas += cost;
		Ok(())
	}
	fn record_external_cost(&mut self, _: Option<u64>, _: Option<u64>, _: Option<u64>) -> Result<(), fp_evm::ExitError> {
		Ok(())
	}
	fn refund_external_cost(&mut self, _: Option<u64>, _: Option<u64>) {}
	fn remaining_gas(&self) -> u64 {
		self.limit.map_or(u64::MAX, |l| l - self.gas)
	}
	fn log(&mut self, _: sp_core::H160, _: Vec<sp_core::H256>, _: Vec<u8>) -> Result<(), fp_evm::ExitError> {
		Ok(())
	}
	fn code_address(&self) -> sp_core::H160 {
		Default::default()
	}
	fn input(&self) -> &[u8] {
		&self.input
	}
	fn context(&self) -> &fp_evm::Context {
		unreachable!()
	}
	fn is_static(&self) -> bool {
		true
	}
	fn gas_limit(&self) -> Option<u64> {
		self.limit
	}
}

fn gas_of<P: fp_evm::Precompile>(input: Vec<u8>, limit: Option<u64>) -> Result<u64, ()> {
	let mut h = GasHandle { input, gas: 0, limit };
	P::execute(&mut h).map(|_| h.gas).map_err(|_| ())
}

#[test]
fn ethereum_precompiles_charge_their_wasm_time() {
	use crate::precompiles::*;
	// bn128 add of two zero points: Istanbul's 150 gas, times 10.
	assert_eq!(gas_of::<PricedBn128Add>(vec![0; 128], None), Ok(1_500));
	// An empty pairing input: 45,000 base, times 17.
	assert_eq!(gas_of::<PricedBn128Pairing>(vec![], None), Ok(765_000));
	// blake2f, 12 rounds: 12 gas, times 10 (input: rounds, h, m, t, final flag).
	let mut b = vec![0u8; 213];
	b[3] = 12;
	b[212] = 1;
	assert_eq!(gas_of::<PricedBlake2F>(b, None), Ok(120));
	// The scaled charge is checked against the real gas limit.
	assert_eq!(gas_of::<PricedBn128Add>(vec![0; 128], Some(1_499)), Err(()));

	// modexp 1^1 mod 1-byte: mc = 1, Frontier's 200 minimum, so 118 + 8 x 200.
	let mut m = vec![0u8; 96];
	for i in [31, 63, 95] {
		m[i] = 1;
	}
	m.extend([2, 3, 5]);
	assert_eq!(gas_of::<PricedModexp>(m, None), Ok(118 + 8 * 200));
	// A 1024-byte modulus with exponent 2 (6.2 ms on the laptop) now costs ~2M gas, not 5,461.
	let mut big = vec![0u8; 96];
	big[30..32].copy_from_slice(&1024u16.to_be_bytes());
	big[63] = 1;
	big[94..96].copy_from_slice(&1024u16.to_be_bytes());
	big.extend(vec![0xff; 1024]);
	big.push(2);
	big.extend(vec![0xff; 1024]);
	let gas = gas_of::<PricedModexp>(big, None).unwrap();
	assert!(gas > 1_900_000, "{gas}");
	// The same with an even modulus (Frontier's non-Montgomery path).
	let mut even = vec![0u8; 96];
	even[30..32].copy_from_slice(&1024u16.to_be_bytes());
	even[63] = 1;
	even[94..96].copy_from_slice(&1024u16.to_be_bytes());
	even.extend(vec![0xff; 1024]);
	even.push(2);
	even.extend(vec![0xfe; 1024]);
	let gas = gas_of::<PricedModexp>(even, None).unwrap();
	assert!(gas > 1_900_000, "{gas}");
	// Over-long lengths get no setup charge, and Modexp itself rejects them.
	let mut bad = vec![0u8; 96];
	bad[30..32].copy_from_slice(&2048u16.to_be_bytes());
	bad[63] = 1;
	bad[95] = 1;
	assert_eq!(PricedModexp::mult_complexity(&bad), None);
	bad.extend(vec![1u8; 2048 + 2]);
	assert_eq!(gas_of::<PricedModexp>(bad, None), Err(()));
}

/// The priced precompiles are the ones wired at their addresses: a call through the runtime's
/// precompile set costs what the priced type charges.
#[test]
fn priced_precompiles_are_wired_at_their_addresses() {
	use crate::precompiles::*;
	use precompile_utils::testing::PrecompileTesterExt;
	ext().execute_with(|| {
		let set = HipiusPrecompiles::<Runtime>::new();
		let from = sp_core::H160::from_low_u64_be(1);
		let at = sp_core::H160::from_low_u64_be;
		// 8: bn128 pairing, empty input.
		let cost = gas_of::<PricedBn128Pairing>(vec![], None).unwrap();
		assert_eq!(cost, 765_000);
		set.prepare_test(from, at(8), vec![]).expect_cost(cost).execute_some();
		// 5: modexp 1^1 mod 1-byte.
		let mut m = vec![0u8; 96];
		for i in [31, 63, 95] {
			m[i] = 1;
		}
		m.extend([2, 3, 5]);
		let cost = gas_of::<PricedModexp>(m.clone(), None).unwrap();
		set.prepare_test(from, at(5), m).expect_cost(cost).execute_some();
		// 1029: ed25519 verify (an invalid signature still pays).
		let input = vec![0u8; 128];
		let cost = gas_of::<PricedEd25519Verify>(input.clone(), None).unwrap();
		assert!(cost >= PricedEd25519Verify::GAS);
		set.prepare_test(from, at(1029), input).expect_cost(cost).execute_some();
		// 1025 (Dispatch) is not a precompile here.
		use pallet_evm::{IsPrecompileResult, PrecompileSet};
		assert!(matches!(
			set.is_precompile(at(1025), u64::MAX),
			IsPrecompileResult::Answer { is_precompile: false, .. }
		));
	});
}

/// `EVM::withdraw` is refused for every caller.
#[test]
fn evm_withdraw_is_refused() {
	ext().execute_with(|| {
		let who = AccountId::from([7u8; 32]);
		// The H160 that EnsureAddressTruncated would have matched for `who`.
		let address = sp_core::H160::from_slice(&<AccountId as AsRef<[u8]>>::as_ref(&who)[0..20]);
		assert_eq!(
			pallet_evm::Pallet::<Runtime>::withdraw(RuntimeOrigin::signed(who), address, 1),
			Err(sp_runtime::DispatchError::BadOrigin.into())
		);
	});
}
