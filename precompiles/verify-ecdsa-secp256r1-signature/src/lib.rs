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
use p256::{ecdsa::signature::hazmat::PrehashVerifier, elliptic_curve::group::GroupEncoding};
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


/// Validator time for one verify, in picoseconds: secp256r1 ECDSA (p256 0.13.2) in Wasm (wasmtime 8.0.1, as the
/// node runs it) measured on the testnet validator (n=300, 2026-12-15) at 4075.0 µs for a
/// 32-byte message. Per byte: 13.86 ns, the laptop rate (1.75 ns) times this scheme's validator/laptop ratio (7.92); the validator's
/// own 32 B vs 4096 B difference is within its run-to-run noise for most schemes, so the larger rate is used.
pub const VERIFY_BASE_PS: u64 = 4_075_000_000;
/// Extra validator time per message byte, in picoseconds. See [`VERIFY_BASE_PS`].
pub const VERIFY_PER_BYTE_PS: u64 = 13_860;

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

/// A precompile to verify EcdsaSecp256r1 signature
pub struct EcdsaSecp256r1Precompile<Runtime>(PhantomData<Runtime>);

#[precompile_utils::precompile]
impl<Runtime: pallet_evm::Config> EcdsaSecp256r1Precompile<Runtime> {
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
			target: "Ecdsa-Secp256r1-Precompile",
			"Verify signature {:?} for public {:?} and message {:?}",
			signature_bytes, public_bytes, message,
		);

		// A compressed SEC1 key is exactly 33 bytes. Converting any other length to the
		// fixed-size array below would panic.
		if public_bytes.len() != 33 {
			return Ok(false);
		}
		let maybe_pub_key_point = p256::AffinePoint::from_bytes(public_bytes.as_slice().into());

		let pub_key_point = if let Some(x) = maybe_pub_key_point.into() {
			x
		} else {
			return Ok(false);
		};

		let maybe_verifying_key = p256::ecdsa::VerifyingKey::from_affine(pub_key_point);
		let verifying_key = if let Ok(x) = maybe_verifying_key {
			x
		} else {
			return Ok(false);
		};

		let maybe_signature = p256::ecdsa::Signature::from_slice(signature_bytes.as_slice());
		let signature = if let Ok(x) = maybe_signature {
			x
		} else {
			return Ok(false);
		};

		let is_confirmed =
			verifying_key.verify_prehash(&message, &signature).map(|_| signature).is_ok();

		log::trace!(
			target: "Ecdsa-Secp256r1-Precompile",
			"Verified signature {:?} is {:?}",
			signature, is_confirmed,
		);

		Ok(is_confirmed)
	}
}
