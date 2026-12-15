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
use frame_support::traits::Get;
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

/// Gas for one verification over `signed_len` bytes (message + context).
///
/// The verify cost measured for the slowest validator
/// (`pallet_pq_keys::VERIFY_BASE_PS` + `VERIFY_PER_BYTE_PS` per byte),
/// converted at the runtime's `WeightPerGas`, rounded up. Charged before
/// verifying, so a call that runs out of gas does no work.
pub fn verify_gas<Runtime: pallet_evm::Config>(signed_len: usize) -> u64 {
	let ps = pallet_pq_keys::VERIFY_BASE_PS
		.saturating_add(pallet_pq_keys::VERIFY_PER_BYTE_PS.saturating_mul(signed_len as u64));
	let per_gas = Runtime::WeightPerGas::get().ref_time().max(1);
	ps.div_ceil(per_gas)
}

/// A precompile to verify ML-DSA-65 signatures.
pub struct MlDsa65Precompile<Runtime>(PhantomData<Runtime>);

#[precompile_utils::precompile]
impl<Runtime: pallet_evm::Config> MlDsa65Precompile<Runtime> {
	/// True if `signature` is a valid ML-DSA-65 signature by `public_key`
	/// over `message` with the FIPS 204 `context` (empty for none).
	/// Malformed keys or signatures return false; an over-long argument
	/// reverts.
	#[precompile::public("verify(bytes,bytes,bytes,bytes)")]
	#[precompile::view]
	fn verify(
		handle: &mut impl PrecompileHandle,
		public_key: BoundedBytes<ConstU32<PUBLIC_KEY_LEN>>,
		signature: BoundedBytes<ConstU32<SIGNATURE_LEN>>,
		message: UnboundedBytes,
		context: BoundedBytes<ConstU32<MAX_CONTEXT_LEN>>,
	) -> EvmResult<bool> {
		let message: Vec<u8> = message.into();
		let context: Vec<u8> = context.into();
		handle.record_cost(verify_gas::<Runtime>(message.len().saturating_add(context.len())))?;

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
