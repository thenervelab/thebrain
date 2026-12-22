// This file is part of The Brain.
// Copyright (C) 2022-2024 The Nerve Lab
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

#![cfg_attr(not(feature = "std"), no_std)]

use fp_evm::PrecompileHandle;
use generic_ec::{coords::HasAffineX, curves::Stark, Point, Scalar};
use precompile_utils::prelude::*;
use sp_core::ConstU32;
use sp_std::{marker::PhantomData, prelude::*};

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;

// ECDSA pub key bytes
type ECDSAPubKeyBytes = ConstU32<33>;
// ECDSA signature bytes
type ECDSASignatureBytes = ConstU32<65>;


/// Validator time for one verify, in picoseconds: Stark ECDSA (generic-ec 0.4.5 + starknet-crypto 0.7.4) in Wasm (wasmtime 8.0.1, as the
/// node runs it) measured on the testnet validator (n=300, 2026-12-15) at 22251.7 µs for a
/// 32-byte message. Per byte: 1570.87 ns, measured on the validator; the validator's
/// own 32 B vs 4096 B difference is within its run-to-run noise for most schemes, so the larger rate is used.
pub const VERIFY_BASE_PS: u64 = 22_251_700_000;
/// Extra validator time per message byte, in picoseconds. See [`VERIFY_BASE_PS`].
pub const VERIFY_PER_BYTE_PS: u64 = 1_570_870;

/// Gas for one call with `input_len` bytes of calldata: the validator time converted at the
/// runtime's `WeightPerGas`, rounded up. The per-byte rate applies to the whole input (message,
/// key, signature and ABI encoding), so it can be charged from the raw input before anything is
/// decoded; the fixed part adds a few hundred bytes' worth.
pub fn verify_gas<Runtime: pallet_evm::Config>(input_len: usize) -> u64 {
	use sp_core::Get;
	let ps = VERIFY_BASE_PS
		.saturating_add(VERIFY_PER_BYTE_PS.saturating_mul(input_len as u64));
	ps.div_ceil(Runtime::WeightPerGas::get().ref_time().max(1))
}

/// A precompile to verify EcdsaStark signature
pub struct EcdsaStarkPrecompile<Runtime>(PhantomData<Runtime>);

#[precompile_utils::precompile]
impl<Runtime: pallet_evm::Config> EcdsaStarkPrecompile<Runtime> {
	/// Charges the whole call (see [`verify_gas`]) from the raw input, before any argument
	/// is decoded or copied, so an out-of-gas call does no work.
	#[precompile::pre_check]
	fn pre_check(handle: &mut impl PrecompileHandle) -> EvmResult {
		let input_len = handle.input().len();
		handle.record_cost(verify_gas::<Runtime>(input_len))?;
		Ok(())
	}

	#[precompile::public("verify(bytes,bytes,bytes)")]
	#[precompile::view]
	fn verify(
		_handle: &mut impl PrecompileHandle,
		public_bytes: BoundedBytes<ECDSAPubKeyBytes>,
		signature_bytes: BoundedBytes<ECDSASignatureBytes>,
		message: UnboundedBytes,
	) -> EvmResult<bool> {
		// Parse arguments
		let public_bytes: Vec<u8> = public_bytes.into();
		let signature_bytes: Vec<u8> = signature_bytes.into();
		let message: Vec<u8> = message.into();

		log::trace!(
			target: "Ecdsa-Stark-Precompile",
			"Verify signature {:?} for public {:?} and message {:?}",
			signature_bytes, public_bytes, message,
		);

		// Parse Signature
		let r_bytes = &signature_bytes[0..signature_bytes.len() / 2];
		let s_bytes = &signature_bytes[signature_bytes.len() / 2..];
		let r = if let Ok(x) = Scalar::from_be_bytes(r_bytes) {
			x
		} else {
			return Ok(false);
		};

		let s = if let Ok(x) = Scalar::from_be_bytes(s_bytes) {
			x
		} else {
			return Ok(false);
		};

		let public_key_point = if let Ok(x) = Point::from_bytes(public_bytes) {
			x
		} else {
			return Ok(false);
		};

		let public_key_x: Scalar<Stark> = if let Some(x) = public_key_point.x() {
			x.to_scalar()
		} else {
			return Ok(false);
		};

		let public_key = convert_stark_scalar(&public_key_x);
		let msg = convert_stark_scalar(&Scalar::<Stark>::from_be_bytes_mod_order(message));

		let r = convert_stark_scalar(&r);

		let s = convert_stark_scalar(&s);

		// `verify` returns `Ok(false)` for a well-formed signature that doesn't match, and `Err`
		// only for out-of-range inputs, so only `Ok(true)` counts as verified.
		let is_confirmed =
			matches!(starknet_crypto::verify(&public_key, &msg, &r, &s), Ok(true));

		log::trace!(
			target: "Ecdsa-Stark-Precompile",
			"Verified signature {:?} is {:?}",
			signature_bytes, is_confirmed,
		);

		Ok(is_confirmed)
	}
}

pub fn convert_stark_scalar(x: &Scalar<Stark>) -> starknet_crypto::Felt {
	let bytes = x.to_be_bytes();
	debug_assert_eq!(bytes.len(), 32);
	let mut buffer = [0u8; 32];
	buffer.copy_from_slice(bytes.as_bytes());
	starknet_crypto::Felt::from_bytes_be(&buffer)
}
