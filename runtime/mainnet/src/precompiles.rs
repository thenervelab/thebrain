// This file is part of The Brain.
// Copyright (C) 2022-2024 The Nerve Lab
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use pallet_evm_precompile_balances_erc20::{Erc20BalancesPrecompile, Erc20Metadata};
use pallet_evm_precompile_batch::BatchPrecompile;
use pallet_evm_precompile_blake2::Blake2F;
use pallet_evm_precompile_bn128::{Bn128Add, Bn128Mul, Bn128Pairing};
use pallet_evm_precompile_call_permit::CallPermitPrecompile;
use pallet_evm_precompile_curve25519::{Curve25519Add, Curve25519ScalarMul};
use pallet_evm_precompile_democracy::DemocracyPrecompile;
use pallet_evm_precompile_ed25519::Ed25519Verify;
use pallet_evm_precompile_modexp::Modexp;
use pallet_evm_precompile_preimage::PreimagePrecompile;
use pallet_evm_precompile_registry::PrecompileRegistry;
// use pallet_evm_precompile_services::ServicesPrecompile;
use pallet_evm_precompile_sha3fips::Sha3FIPS256;
use pallet_evm_precompile_simple::{ECRecover, ECRecoverPublicKey, Identity, Ripemd160, Sha256};
use pallet_evm_precompile_staking::StakingPrecompile;
use pallet_evm_precompile_verify_bls381_signature::Bls381Precompile;
use pallet_evm_precompile_verify_ecdsa_secp256k1_signature::EcdsaSecp256k1Precompile;
use pallet_evm_precompile_verify_ecdsa_secp256r1_signature::EcdsaSecp256r1Precompile;
use pallet_evm_precompile_verify_ecdsa_stark_signature::EcdsaStarkPrecompile;
use pallet_evm_precompile_verify_mldsa65_signature::MlDsa65Precompile;
// use pallet_evm_precompile_verify_schnorr_signatures::*;
use pallet_evm_precompile_vesting::VestingPrecompile;
use pallet_evm_precompileset_assets_erc20::Erc20AssetsPrecompileSet;
// use pallet_marketplace_precompile::MarketPlacePrecompile;
use pallet_account_profile_precompile::AccountProfilePrecompile;
// use pallet_notifications_precompile::NotificationsPrecompile;
// use pallet_sub_account_precompile::SubAccountsPrecompile;
// use crate::{Balance, RuntimeCall, Runtime};
// use crate::Balance;
// use Balance::{BalanceTransferPrecompile, BALANCE_TRANSFER_INDEX};

use frame_support::parameter_types;
use precompile_utils::precompile_set::*;

type EthereumPrecompilesChecks = (AcceptDelegateCall, CallableByContract, CallableByPrecompile);

/// Runs precompile `P` after charging `PS` picoseconds of validator time as gas, at
/// `WEIGHT_PER_GAS`. For Frontier precompiles whose own gas schedule is far below what they
/// cost in the Wasm runtime. `P` still charges its own (small) linear cost on top.
pub struct ChargeValidatorTime<P, const PS: u64>(core::marker::PhantomData<P>);

impl<P: fp_evm::Precompile, const PS: u64> ChargeValidatorTime<P, PS> {
	pub const GAS: u64 = PS.div_ceil(hippius_primitives::evm::WEIGHT_PER_GAS);
}

impl<P: fp_evm::Precompile, const PS: u64> fp_evm::Precompile for ChargeValidatorTime<P, PS> {
	fn execute(handle: &mut impl fp_evm::PrecompileHandle) -> fp_evm::PrecompileResult {
		handle.record_cost(Self::GAS)?;
		P::execute(handle)
	}
}

// Wasm (wasmtime 8.0.1) times, measured on a laptop and scaled 6x. ed25519 verification ran
// 5.1-5.4x slower on the testnet validator than on the same laptop (254.2 µs there).
/// 1027: decompress and add up to 10 Ristretto points (44.3 µs for 10 on the laptop).
pub const CURVE25519_ADD_PS: u64 = 270_000_000;
/// 1028: decompress one Ristretto point and multiply by a scalar (55.7 µs on the laptop).
pub const CURVE25519_SCALAR_MUL_PS: u64 = 340_000_000;
/// 1029: ed25519-dalek 2.1.1 verify of a 32-byte message (47.8 µs on the laptop).
pub const ED25519_VERIFY_PS: u64 = 300_000_000;

pub type PricedCurve25519Add = ChargeValidatorTime<Curve25519Add, CURVE25519_ADD_PS>;
pub type PricedCurve25519ScalarMul =
	ChargeValidatorTime<Curve25519ScalarMul, CURVE25519_SCALAR_MUL_PS>;
pub type PricedEd25519Verify = ChargeValidatorTime<Ed25519Verify, ED25519_VERIFY_PS>;

/// Runs precompile `P` with every gas charge it makes multiplied by `FACTOR` (and the gas it
/// sees as available divided by it). For Frontier's Ethereum precompiles, whose gas schedules
/// assume native speed but run in the Wasm runtime here.
pub struct ScaleGas<P, const FACTOR: u64>(core::marker::PhantomData<P>);

impl<P: fp_evm::Precompile, const FACTOR: u64> fp_evm::Precompile for ScaleGas<P, FACTOR> {
	fn execute(handle: &mut impl fp_evm::PrecompileHandle) -> fp_evm::PrecompileResult {
		P::execute(&mut ScaledHandle { inner: handle, factor: FACTOR })
	}
}

struct ScaledHandle<'a, H> {
	inner: &'a mut H,
	factor: u64,
}

impl<H: fp_evm::PrecompileHandle> fp_evm::PrecompileHandle for ScaledHandle<'_, H> {
	/// Refused: the wrapped precompiles (5-9) never call out, and a nested call's gas would
	/// not be scaled. Wrapping a precompile that does call out has to handle that first.
	fn call(
		&mut self,
		_to: sp_core::H160,
		_transfer: Option<fp_evm::Transfer>,
		_input: sp_std::vec::Vec<u8>,
		_gas_limit: Option<u64>,
		_is_static: bool,
		_context: &fp_evm::Context,
	) -> (fp_evm::ExitReason, sp_std::vec::Vec<u8>) {
		(
			fp_evm::ExitReason::Error(fp_evm::ExitError::Other("ScaleGas: nested calls are not supported".into())),
			sp_std::vec::Vec::new(),
		)
	}
	fn record_cost(&mut self, cost: u64) -> Result<(), fp_evm::ExitError> {
		self.inner.record_cost(cost.saturating_mul(self.factor))
	}
	fn record_external_cost(
		&mut self,
		ref_time: Option<u64>,
		proof_size: Option<u64>,
		storage_growth: Option<u64>,
	) -> Result<(), fp_evm::ExitError> {
		self.inner.record_external_cost(ref_time, proof_size, storage_growth)
	}
	fn refund_external_cost(&mut self, ref_time: Option<u64>, proof_size: Option<u64>) {
		self.inner.refund_external_cost(ref_time, proof_size)
	}
	fn remaining_gas(&self) -> u64 {
		self.inner.remaining_gas() / self.factor
	}
	fn log(
		&mut self,
		address: sp_core::H160,
		topics: sp_std::vec::Vec<sp_core::H256>,
		data: sp_std::vec::Vec<u8>,
	) -> Result<(), fp_evm::ExitError> {
		self.inner.log(address, topics, data)
	}
	fn code_address(&self) -> sp_core::H160 {
		self.inner.code_address()
	}
	fn input(&self) -> &[u8] {
		self.inner.input()
	}
	fn context(&self) -> &fp_evm::Context {
		self.inner.context()
	}
	fn is_static(&self) -> bool {
		self.inner.is_static()
	}
	fn gas_limit(&self) -> Option<u64> {
		self.inner.gas_limit().map(|g| g / self.factor)
	}
}

// Frontier's Ethereum precompiles (5-9), timed in Wasm (wasmtime 8.0.1, Frontier's own crates and
// test vectors) on a laptop and scaled 8x: field and big-number code ran up to 8.3x slower on the
// testnet validator than on the same laptop. Each factor brings the worst measured vector's time
// per gas charged to at most 25,000 ps (WeightPerGas). Harness: pq-patches/evm-verify-bench
// (stdguest/stdrunner).
/// 6: worst 30,046 ps per gas charged on the laptop.
pub type PricedBn128Add = ScaleGas<Bn128Add, 10>;
/// 7: worst 50,500 ps per gas.
pub type PricedBn128Mul = ScaleGas<Bn128Mul, 17>;
/// 8: worst 52,720 ps per gas.
pub type PricedBn128Pairing = ScaleGas<Bn128Pairing, 17>;
/// 9: worst 30,533 ps per gas.
pub type PricedBlake2F = ScaleGas<Blake2F, 10>;

/// Modexp's gas is mult_complexity x iterations / 3, but its Wasm time has a setup term in
/// mult_complexity alone that the formula all but ignores (a 1024-byte modulus with exponent 2
/// took 6.2 ms on the laptop for 5,461 gas). Laptop fit: 0.369 µs x mc + 0.0081 µs x mc x
/// iterations. Scaled 8x: 118 gas per mc up front, and the iteration term at 8x Frontier's charge.
pub const MODEXP_GAS_PER_MULT_COMPLEXITY: u64 = 118;
pub const MODEXP_FACTOR: u64 = 8;

pub struct PricedModexp;

impl PricedModexp {
	/// EIP-2565 mult_complexity from the input's base and modulus lengths, if both are within
	/// Frontier's 1024-byte limit (otherwise Modexp itself rejects the input).
	pub fn mult_complexity(input: &[u8]) -> Option<u64> {
		let len_at = |at: usize| -> Option<u64> {
			let mut word = [0u8; 32];
			let end = input.len().min(at + 32);
			if at < end {
				word[..end - at].copy_from_slice(&input[at..end]);
			}
			let len = sp_core::U256::from_big_endian(&word);
			(len <= sp_core::U256::from(1024u64)).then(|| len.low_u64())
		};
		let max_len = len_at(0)?.max(len_at(64)?);
		let words = max_len.div_ceil(8);
		Some(words * words)
	}
}

impl fp_evm::Precompile for PricedModexp {
	fn execute(handle: &mut impl fp_evm::PrecompileHandle) -> fp_evm::PrecompileResult {
		if let Some(mc) = Self::mult_complexity(handle.input()) {
			handle.record_cost(mc.saturating_mul(MODEXP_GAS_PER_MULT_COMPLEXITY))?;
		}
		<ScaleGas<Modexp, MODEXP_FACTOR> as fp_evm::Precompile>::execute(handle)
	}
}

pub struct NativeErc20Metadata;

/// ERC20 metadata for the native token.
impl Erc20Metadata for NativeErc20Metadata {
	/// Returns the name of the token.
	fn name() -> &'static str {
		"Hippius Mainnet Network Token"
	}

	/// Returns the symbol of the token.
	fn symbol() -> &'static str {
		"hAlpha"
	}

	/// Returns the decimals places of the token.
	fn decimals() -> u8 {
		18
	}

	/// Must return `true` only if it represents the main native currency of
	/// the network. It must be the currency used in `pallet_evm`.
	fn is_native_currency() -> bool {
		true
	}
}

/// The asset precompile address prefix. Addresses that match against this prefix will be routed
/// to Erc20AssetsPrecompileSet being marked as foreign
pub const ASSET_PRECOMPILE_ADDRESS_PREFIX: &[u8] = &[255u8; 4];

parameter_types! {
	pub ForeignAssetPrefix: &'static [u8] = ASSET_PRECOMPILE_ADDRESS_PREFIX;
}

#[precompile_utils::precompile_name_from_address]
pub type HipiusPrecompilesAt<R> = (
	// Ethereum precompiles:
	PrecompileAt<AddressU64<1>, ECRecover, EthereumPrecompilesChecks>,
	PrecompileAt<AddressU64<2>, Sha256, EthereumPrecompilesChecks>,
	PrecompileAt<AddressU64<3>, Ripemd160, EthereumPrecompilesChecks>,
	PrecompileAt<AddressU64<4>, Identity, EthereumPrecompilesChecks>,
	PrecompileAt<AddressU64<5>, PricedModexp, EthereumPrecompilesChecks>,
	PrecompileAt<AddressU64<6>, PricedBn128Add, EthereumPrecompilesChecks>,
	PrecompileAt<AddressU64<7>, PricedBn128Mul, EthereumPrecompilesChecks>,
	PrecompileAt<AddressU64<8>, PricedBn128Pairing, EthereumPrecompilesChecks>,
	PrecompileAt<AddressU64<9>, PricedBlake2F, EthereumPrecompilesChecks>,
	PrecompileAt<AddressU64<1024>, Sha3FIPS256, (CallableByContract, CallableByPrecompile)>,
	// 1025 (Dispatch) is not registered: it would let contracts send any runtime call while
	// paying EVM calldata gas instead of the length fee, and calls refunded to Pays::No would
	// run for free. It was unusable before gas was counted at WeightPerGas (#103).
	PrecompileAt<AddressU64<1026>, ECRecoverPublicKey, (CallableByContract, CallableByPrecompile)>,
	PrecompileAt<AddressU64<1027>, PricedCurve25519Add, (CallableByContract, CallableByPrecompile)>,
	PrecompileAt<AddressU64<1028>, PricedCurve25519ScalarMul, (CallableByContract, CallableByPrecompile)>,
	PrecompileAt<AddressU64<1029>, PricedEd25519Verify, (CallableByContract, CallableByPrecompile)>,
	// Hippius precompiles
	PrecompileAt<
		AddressU64<2048>,
		StakingPrecompile<R>,
		(CallableByContract, CallableByPrecompile),
	>,
	PrecompileAt<
		AddressU64<2049>,
		VestingPrecompile<R>,
		(CallableByContract, CallableByPrecompile),
	>,
	PrecompileAt<
		AddressU64<2050>,
		Erc20BalancesPrecompile<R, NativeErc20Metadata>,
		(CallableByContract, CallableByPrecompile),
	>,
	PrecompileAt<
		AddressU64<2051>,
		DemocracyPrecompile<R>,
		(CallableByContract, CallableByPrecompile),
	>,
	PrecompileAt<
		AddressU64<2052>,
		BatchPrecompile<R>,
		(
			SubcallWithMaxNesting<2>,
			// Batch is the only precompile allowed to call Batch.
			CallableByPrecompile<OnlyFrom<AddressU64<2056>>>,
		),
	>,
	PrecompileAt<
		AddressU64<2053>,
		CallPermitPrecompile<R>,
		(SubcallWithMaxNesting<0>, CallableByContract),
	>,
	PrecompileAt<
		AddressU64<2054>,
		PreimagePrecompile<R>,
		(CallableByContract, CallableByPrecompile),
	>,
	PrecompileAt<
		AddressU64<2055>,
		PrecompileRegistry<R>,
		(CallableByContract, CallableByPrecompile),
	>,
	// Ecdsa-Secp256k1 signature verifier precompile
	PrecompileAt<
		AddressU64<2070>,
		EcdsaSecp256k1Precompile<R>,
		(CallableByContract, CallableByPrecompile),
	>,
	// Ecdsa-Secp256r1 signature verifier precompile
	PrecompileAt<
		AddressU64<2071>,
		EcdsaSecp256r1Precompile<R>,
		(CallableByContract, CallableByPrecompile),
	>,
	// Ecdsa-Stark signature verifier precompile
	PrecompileAt<
		AddressU64<2072>,
		EcdsaStarkPrecompile<R>,
		(CallableByContract, CallableByPrecompile),
	>,
	// // Schnorr-Sr25519 signature verifier precompile
	// PrecompileAt<
	// 	AddressU64<2073>,
	// 	SchnorrSr25519Precompile<R>,
	// 	(CallableByContract, CallableByPrecompile),
	// >,
	// // Schnorr-Secp256k1 signature verifier precompile
	// PrecompileAt<
	// 	AddressU64<2074>,
	// 	SchnorrSecp256k1Precompile<R>,
	// 	(CallableByContract, CallableByPrecompile),
	// >,
	// // Schnorr-Ed25519 signature verifier precompile
	// PrecompileAt<
	// 	AddressU64<2075>,
	// 	SchnorrEd25519Precompile<R>,
	// 	(CallableByContract, CallableByPrecompile),
	// >,
	// Schnorr-Ed448 signature verifier precompile
	// PrecompileAt<
	// 	AddressU64<2076>,
	// 	SchnorrEd448Precompile<R>,
	// 	(CallableByContract, CallableByPrecompile),
	// >,
	// // Schnorr-P256 signature verifier precompile
	// PrecompileAt<
	// 	AddressU64<2077>,
	// 	SchnorrP256Precompile<R>,
	// 	(CallableByContract, CallableByPrecompile),
	// >,
	// Schnorr-P384 signature verifier precompile
	// PrecompileAt<
	// 	AddressU64<2078>,
	// 	SchnorrP384Precompile<R>,
	// 	(CallableByContract, CallableByPrecompile),
	// >,
	// Schnorr-Ristretto255 signature verifier precompile
	// PrecompileAt<
	// 	AddressU64<2079>,
	// 	SchnorrRistretto255Precompile<R>,
	// 	(CallableByContract, CallableByPrecompile),
	// >,
	// Schnorr-Taproot signature verifier precompile
	// PrecompileAt<
	// 	AddressU64<2080>,
	// 	SchnorrTaprootPrecompile<R>,
	// 	(CallableByContract, CallableByPrecompile),
	// >,
	PrecompileAt<AddressU64<2081>, Bls381Precompile<R>, (CallableByContract, CallableByPrecompile)>,
	// MultiAsset Delegation precompile
	// PrecompileAt<
	// 	AddressU64<2082>,
	// 	MultiAssetDelegationPrecompile<R>,
	// 	(CallableByContract, CallableByPrecompile),
	// >,
	// PrecompileAt<
	// AddressU64<2083>,
	// MarketPlacePrecompile<R>,
	// (CallableByContract, CallableByPrecompile)>,
	// PrecompileAt<
	// 	AddressU64<2084>,
	// 	SubAccountsPrecompile<R>,
	// 	(CallableByContract, CallableByPrecompile),
	// >,
	// PrecompileAt<
	// 	AddressU64<2085>,
	// 	NotificationsPrecompile<R>,
	// 	(CallableByContract, CallableByPrecompile),
	// >,
	PrecompileAt<
		AddressU64<2086>,
		AccountProfilePrecompile<R>,
		(CallableByContract, CallableByPrecompile),
	>,
	// Post-quantum signature verification (ML-DSA-65, FIPS 204).
	PrecompileAt<AddressU64<2087>, MlDsa65Precompile<R>, (CallableByContract, CallableByPrecompile)>,
);
pub type HipiusPrecompiles<R> = PrecompileSetBuilder<
	R,
	(
		PrecompilesInRangeInclusive<(AddressU64<1>, AddressU64<2095>), HipiusPrecompilesAt<R>>,
		// Prefixed precompile sets (XC20)
		PrecompileSetStartingWith<
			ForeignAssetPrefix,
			Erc20AssetsPrecompileSet<R>,
			CallableByContract,
		>,
	),
>;
