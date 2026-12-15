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
use precompile_utils::prelude::*;
use sp_core::{bytes::to_hex, ConstU32};
use sp_std::{marker::PhantomData, prelude::*};

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;


/// Validator time for one verify, in picoseconds: BLS12-381 (snowbridge-milagro-bls 1.5.4) in Wasm (wasmtime 8.0.1, as the
/// node runs it) measured on the testnet validator (n=300, 2026-12-15) at 68718.7 µs for a
/// 32-byte message. Per byte: 495.1 ns, the laptop rate (73.24 ns) times this scheme's validator/laptop ratio (6.76); the validator's
/// own 32 B vs 4096 B difference is within its run-to-run noise for most schemes, so the larger rate is used.
pub const VERIFY_BASE_PS: u64 = 68_718_700_000;
/// Extra validator time per message byte, in picoseconds. See [`VERIFY_BASE_PS`].
pub const VERIFY_PER_BYTE_PS: u64 = 495_100;

/// Gas for one verify of a `message_len`-byte message: the validator time converted at the
/// runtime's `WeightPerGas`, rounded up. Charged before any work is done.
pub fn verify_gas<Runtime: pallet_evm::Config>(message_len: usize) -> u64 {
	use sp_core::Get;
	let ps = VERIFY_BASE_PS
		.saturating_add(VERIFY_PER_BYTE_PS.saturating_mul(message_len as u64));
	ps.div_ceil(Runtime::WeightPerGas::get().ref_time().max(1))
}

/// A precompile to verify Bls-381 signatures
pub struct Bls381Precompile<Runtime>(PhantomData<Runtime>);

#[precompile_utils::precompile]
impl<Runtime: pallet_evm::Config> Bls381Precompile<Runtime> {
	#[precompile::public("verify(bytes,bytes,bytes)")]
	#[precompile::view]
	fn verify(
		handle: &mut impl PrecompileHandle,
		public_bytes: BoundedBytes<ConstU32<96>>,
		signature_bytes: BoundedBytes<ConstU32<384>>,
		message: UnboundedBytes,
	) -> EvmResult<bool> {
		// Parse arguments
		let public_bytes: Vec<u8> = public_bytes.into();
		let signature_bytes: Vec<u8> = signature_bytes.into();
		let message: Vec<u8> = message.into();
		handle.record_cost(verify_gas::<Runtime>(message.len()))?;

		log::trace!(
			target: "Bls-381-Precompile",
			"Verify signature {:?} for public {:?} and message {:?}",
			signature_bytes, public_bytes, message,
		);

		let public_key = if let Ok(p_key) =
			snowbridge_milagro_bls::PublicKey::from_uncompressed_bytes(&public_bytes)
		{
			p_key
		} else {
			return Ok(false);
		};

		let signature =
			if let Ok(sig) = snowbridge_milagro_bls::Signature::from_bytes(&signature_bytes) {
				sig
			} else {
				return Ok(false);
			};

		let is_confirmed = signature.verify(&message, &public_key);

		log::trace!(
			target: "Bls-381-Precompile",
			"Verified signature {} is {:?}",
			to_hex(&signature.as_bytes()[..], false), is_confirmed,
		);

		Ok(is_confirmed)
	}
}
