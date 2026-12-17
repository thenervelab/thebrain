// This file is part of The Brain.
// Copyright (C) 2022-2026 The Nerve Lab
//
// Hippius is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// Hippius is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with Hippius.  If not, see <http://www.gnu.org/licenses/>.

//! Verify ML-DSA-65 (FIPS 204) post-quantum signatures from the EVM.
//!
//! Uses the same implementation the runtime uses for post-quantum
//! extrinsic signatures (`pallet-pq-keys`), so a contract and the chain
//! agree on what a valid signature is.

#![cfg_attr(not(feature = "std"), no_std)]

use fp_evm::PrecompileHandle;
use precompile_utils::prelude::*;
use sp_core::ConstU32;
use sp_std::{marker::PhantomData, prelude::*};

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;

/// ML-DSA-65 public key length.
pub const PUBLIC_KEY_LEN: u32 = 1952;
/// ML-DSA-65 signature length.
pub const SIGNATURE_LEN: u32 = 3309;
/// FIPS 204 allows a context string of at most 255 bytes.
pub const MAX_CONTEXT_LEN: u32 = 255;

/// Longest message accepted (128 KiB); longer reverts.
pub const MAX_MESSAGE_LEN: u32 = 128 * 1024;

/// How much gas `gas_to_weight` is sampled at to find the ref time of one gas.
const GAS_PROBE: u64 = 1_000_000;

/// Ref time one gas is worth under the runtime's `GasWeightMapping`: the slope
/// between two samples, so a fixed base weight it adds or subtracts cancels out.
pub fn ref_time_per_gas<Runtime: pallet_evm::Config>() -> u64 {
	use pallet_evm::GasWeightMapping;
	let at = |gas: u64| Runtime::GasWeightMapping::gas_to_weight(gas, true).ref_time();
	(at(2 * GAS_PROBE).saturating_sub(at(GAS_PROBE)) / GAS_PROBE).max(1)
}

/// Gas for one call with `input_len` bytes of calldata.
///
/// The verify cost measured for the slowest validator
/// (`pallet_pq_keys::VERIFY_BASE_PS` + `VERIFY_PER_BYTE_PS` per byte), charged
/// per byte of the whole input (message, context, key, signature and ABI
/// encoding), converted to gas through the runtime's own `GasWeightMapping`,
/// rounded up. With a mapping that undercounts gas (1 gas = 1 ps, as before
/// #103), a call costs more gas than a block has, so the precompile can't be
/// used to do verifies the block weight doesn't count.
///
/// Charged before the input is decoded, so a call that runs out of gas does no
/// work and allocates nothing.
pub fn verify_gas<Runtime: pallet_evm::Config>(input_len: usize) -> u64 {
	let ps = pallet_pq_keys::VERIFY_BASE_PS
		.saturating_add(pallet_pq_keys::VERIFY_PER_BYTE_PS.saturating_mul(input_len as u64));
	ps.div_ceil(ref_time_per_gas::<Runtime>())
}

/// A precompile to verify ML-DSA-65 signatures.
pub struct MlDsa65Precompile<Runtime>(PhantomData<Runtime>);

#[precompile_utils::precompile]
impl<Runtime: pallet_evm::Config> MlDsa65Precompile<Runtime> {
	/// Charges the whole call (see [`verify_gas`]) from the raw input, before
	/// any argument is decoded or copied.
	#[precompile::pre_check]
	fn pre_check(handle: &mut impl PrecompileHandle) -> EvmResult {
		let input_len = handle.input().len();
		handle.record_cost(verify_gas::<Runtime>(input_len))?;
		Ok(())
	}

	/// True if `signature` is a valid ML-DSA-65 signature by `public_key`
	/// over `message` with the FIPS 204 `context` (empty for none).
	/// A wrong-length key or signature returns false. A key over 1952 bytes,
	/// a signature over 3309 bytes, a context over 255 bytes or a message
	/// over 128 KiB reverts.
	#[precompile::public("verify(bytes,bytes,bytes,bytes)")]
	#[precompile::view]
	fn verify(
		_handle: &mut impl PrecompileHandle,
		public_key: BoundedBytes<ConstU32<PUBLIC_KEY_LEN>>,
		signature: BoundedBytes<ConstU32<SIGNATURE_LEN>>,
		message: BoundedBytes<ConstU32<MAX_MESSAGE_LEN>>,
		context: BoundedBytes<ConstU32<MAX_CONTEXT_LEN>>,
	) -> EvmResult<bool> {
		let message: Vec<u8> = message.into();
		let context: Vec<u8> = context.into();
		let public_key: Vec<u8> = public_key.into();
		let signature: Vec<u8> = signature.into();
		let valid = pallet_pq_keys::verify_ml_dsa_65(&public_key, &signature, &message, &context);

		log::trace!(
			target: "MlDsa65-Precompile",
			"verify: message {} bytes, context {} bytes, valid {}",
			message.len(), context.len(), valid,
		);
		Ok(valid)
	}
}
