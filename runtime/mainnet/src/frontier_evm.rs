// This file is part of The Brain.

// Copyright (C) 2022-2024 The Nerve Lab
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// 	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use crate::{
	precompiles::{HipiusPrecompiles, PrecompileName, ASSET_PRECOMPILE_ADDRESS_PREFIX},
	*,
};
use frame_support::{pallet_prelude::*, parameter_types, traits::FindAuthor, weights::Weight};
use sp_core::{crypto::ByteArray, H160, U256};
use sp_runtime::{traits::BlakeTwo256, ConsensusEngineId, Permill};
use sp_std::{marker::PhantomData, prelude::*};
// Frontier
use hippius_primitives::evm::WEIGHT_PER_GAS;
use pallet_ethereum::PostLogContent;
use pallet_evm::HashedAddressMapping;
use pallet_evm_precompileset_assets_erc20::AddressToAssetId;
// use precompile_utils::prelude::Address;
impl pallet_evm_chain_id::Config for Runtime {}

const ASSET_ID_SIZE: usize = core::mem::size_of::<AssetId>();

impl AddressToAssetId<AssetId> for Runtime {
	fn address_to_asset_id(address: H160) -> Option<AssetId> {
		let mut data = [0u8; ASSET_ID_SIZE];
		let address_bytes: [u8; 20] = address.into();
		if ASSET_PRECOMPILE_ADDRESS_PREFIX.eq(&address_bytes[0..4]) {
			data.copy_from_slice(&address_bytes[4..ASSET_ID_SIZE + 4]);
			Some(AssetId::from_be_bytes(data))
		} else {
			None
		}
	}

	fn asset_id_to_address(asset_id: AssetId) -> H160 {
		let mut data = [0u8; 20];
		data[0..4].copy_from_slice(ASSET_PRECOMPILE_ADDRESS_PREFIX);
		data[4..ASSET_ID_SIZE + 4].copy_from_slice(&asset_id.to_be_bytes());
		H160::from(data)
	}
}

pub struct FindAuthorTruncated<F>(PhantomData<F>);
impl<F: FindAuthor<u32>> FindAuthor<H160> for FindAuthorTruncated<F> {
	fn find_author<'a, I>(digests: I) -> Option<H160>
	where
		I: 'a + IntoIterator<Item = (ConsensusEngineId, &'a [u8])>,
	{
		if let Some(author_index) = F::find_author(digests) {
			let authority_id = Babe::authorities()[author_index as usize].clone();
			return Some(H160::from_slice(&authority_id.0.to_raw_vec()[4..24]));
		}
		None
	}
}

parameter_types! {
	/// EVM gas limit: the most gas one Normal extrinsic can carry. An Ethereum transaction's
	/// weight is its gas limit times `WeightPerGas`, and `CheckWeight` refuses anything above
	/// the Normal `max_extrinsic`, so a transaction at the full block gas limit must fit in it.
	pub BlockGasLimit: U256 = U256::from(
		BlockWeights::get()
			.get(frame_support::dispatch::DispatchClass::Normal)
			.max_extrinsic
			.expect("Normal extrinsics have a weight limit configured; qed")
			.ref_time() / WEIGHT_PER_GAS
	);
	/// No proof-size (PoV) metering for EVM execution. Block proof size is unbounded on this
	/// solochain, and with a ratio > 0 every EVM transaction would pay
	/// `max(gas, proof_bytes * ratio)` and fail once its proof passes `gas_limit / ratio`.
	pub const GasLimitPovSizeRatio: u64 = 0;
	pub WeightPerGas: Weight = Weight::from_parts(WEIGHT_PER_GAS, 0);
	pub PrecompilesValue: HipiusPrecompiles<Runtime> = HipiusPrecompiles::<_>::new();
}

/// EVM fee handling — routes all gas fees to the hippocampus bank pallet.
pub type CustomEVMCurrencyAdapter =
	pallet_evm::EVMCurrencyAdapter<Balances, impls::HippocampusFees<Runtime>>;

impl pallet_evm::Config for Runtime {
	type FeeCalculator = BaseFee;
	/// Gas and weight convert at `WeightPerGas` (25,000 ps per gas), the same rate `BlockGasLimit`
	/// is derived from, with no proof size (see `GasLimitPovSizeRatio`). EVM execution is
	/// therefore counted in block weight at its real cost.
	type GasWeightMapping = pallet_evm::FixedGasWeightMapping<Self>;
	type WeightPerGas = WeightPerGas;
	type BlockHashMapping = pallet_ethereum::EthereumBlockHashMapping<Self>;
	type CallOrigin = pallet_evm::EnsureAddressRoot<AccountId>;
	// `withdraw` is off for good. EnsureAddressTruncated let any account whose first 20 bytes
	// equal an H160 take that address's balance, which isn't tied to holding its key. EVM funds
	// leave through an EVM transfer instead.
	type WithdrawOrigin = pallet_evm::EnsureAddressNever<AccountId>;
	type AddressMapping = HashedAddressMapping<BlakeTwo256>;
	type Currency = Balances;
	type RuntimeEvent = RuntimeEvent;
	type PrecompilesType = HipiusPrecompiles<Runtime>;
	type PrecompilesValue = PrecompilesValue;
	type ChainId = EVMChainId;
	type BlockGasLimit = BlockGasLimit;
	type Runner = pallet_evm::runner::stack::Runner<Self>;
	type OnChargeTransaction = CustomEVMCurrencyAdapter;
	type OnCreate = ();
	type SuicideQuickClearLimit = ConstU32<0>;
	type FindAuthor = FindAuthorTruncated<Babe>;
	type GasLimitPovSizeRatio = GasLimitPovSizeRatio;
	type Timestamp = Timestamp;
	type WeightInfo = pallet_evm::weights::SubstrateWeight<Self>;
}

parameter_types! {
	pub const PostBlockAndTxnHashes: PostLogContent = PostLogContent::BlockAndTxnHashes;
}

impl pallet_ethereum::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type StateRoot = pallet_ethereum::IntermediateStateRoot<Self>;
	type PostLogContent = PostBlockAndTxnHashes;
	type ExtraDataLength = ConstU32<30>;
}

parameter_types! {
	pub BoundDivision: U256 = U256::from(1024);
}

impl pallet_dynamic_fee::Config for Runtime {
	type MinGasPriceBoundDivisor = BoundDivision;
}

parameter_types! {
	pub DefaultBaseFeePerGas: U256 = U256::from(1_000_000);
	pub DefaultElasticity: Permill = Permill::from_parts(125_000);
}

/// Sets the ideal block fullness to 50%.
/// If the block weight is between:
/// - 0-50% the gas fee will decrease
/// - 50-100% the gas fee will increase
pub struct BaseFeeThreshold;
impl pallet_base_fee::BaseFeeThreshold for BaseFeeThreshold {
	fn lower() -> Permill {
		Permill::zero()
	}
	fn ideal() -> Permill {
		Permill::from_parts(500_000)
	}
	fn upper() -> Permill {
		Permill::from_parts(1_000_000)
	}
}

impl pallet_base_fee::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type Threshold = BaseFeeThreshold;
	type DefaultBaseFeePerGas = DefaultBaseFeePerGas;
	type DefaultElasticity = DefaultElasticity;
}

impl pallet_hotfix_sufficients::Config for Runtime {
	type AddressMapping = HashedAddressMapping<BlakeTwo256>;
	type WeightInfo = pallet_hotfix_sufficients::weights::SubstrateWeight<Runtime>;
}
