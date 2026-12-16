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
#![allow(clippy::all)]
use crate::mock::*;
use hex_literal::hex;
use p256::ecdsa::{signature::hazmat::PrehashSigner, SigningKey, VerifyingKey};
use precompile_utils::testing::*;
use rand_core::OsRng;
use sp_core::{ecdsa, keccak_256, Pair, H160};

fn precompiles() -> Precompiles<Runtime> {
	PrecompilesValue::get()
}

#[test]
fn wrong_signature_length_returns_false() {
	ExtBuilder::default().build().execute_with(|| {
		let pair = ecdsa::Pair::from_seed(b"12345678901234567890123456789012");
		let public = pair.public();
		let signature = hex!["0042"];
		let message = hex!["00"];

		precompiles()
			.prepare_test(
				TestAccount::Alex,
				H160::from_low_u64_be(1),
				PCall::verify {
					public_bytes: public.0.to_vec().into(),
					signature_bytes: signature.into(),
					message: message.into(),
				},
			)
			.expect_no_logs()
			.execute_returns(false);
	});
}

#[test]
fn bad_signature_returns_false() {
	ExtBuilder::default().build().execute_with(|| {
		let mut rng = OsRng;
		let secret_key = SigningKey::random(&mut rng);
		let public_key = VerifyingKey::from(&secret_key);
		let message = b"hello world";
		let prehash = keccak_256(message);
		let (signature, _) = secret_key.sign_prehash(&prehash).unwrap();

		let bad_message = hex!["00"];

		precompiles()
			.prepare_test(
				TestAccount::Alex,
				H160::from_low_u64_be(1),
				PCall::verify {
					public_bytes: public_key.to_encoded_point(true).to_bytes().to_vec().into(),
					signature_bytes: signature.to_vec().into(),
					message: bad_message.into(),
				},
			)
			.expect_no_logs()
			.execute_returns(false);
	});
}

#[test]
fn signature_verification_works_secp256r1_ecdsa() {
	ExtBuilder::default().build().execute_with(|| {
		let mut rng = OsRng;
		let secret_key = SigningKey::random(&mut rng);
		let public_key = VerifyingKey::from(&secret_key);
		let message = b"hello world";
		let prehash = keccak_256(message);
		let (signature, _) = secret_key.sign_prehash(&prehash).unwrap();

		precompiles()
			.prepare_test(
				TestAccount::Alex,
				H160::from_low_u64_be(1),
				PCall::verify {
					public_bytes: public_key.to_encoded_point(true).to_bytes().to_vec().into(),
					signature_bytes: signature.to_vec().into(),
					message: prehash.into(),
				},
			)
			.expect_no_logs()
			.execute_returns(true);
	});
}

#[test]
fn verify_charges_its_cost_up_front() {
	ExtBuilder::default().build().execute_with(|| {
		let pair = ecdsa::Pair::from_seed(b"12345678901234567890123456789012");
		let public = pair.public();
		let signature = hex!["0042"];
		let message = hex!["00"];

		let call = || PCall::verify {
			public_bytes: public.0.to_vec().into(),
			signature_bytes: signature.into(),
			message: message.into(),
		};
		let input_len = Vec::<u8>::from(call()).len();
		precompiles()
			.prepare_test(
				TestAccount::Alex,
				H160::from_low_u64_be(1),
				call(),
			)
			.expect_cost(crate::verify_gas::<Runtime>(input_len))
			.expect_no_logs()
			.execute_returns(false);
	});
}

#[test]
fn verify_runs_out_of_gas_below_its_cost() {
	ExtBuilder::default().build().execute_with(|| {
		let pair = ecdsa::Pair::from_seed(b"12345678901234567890123456789012");
		let public = pair.public();
		let signature = hex!["0042"];
		let message = hex!["00"];

		let call = || PCall::verify {
			public_bytes: public.0.to_vec().into(),
			signature_bytes: signature.into(),
			message: message.into(),
		};
		let input_len = Vec::<u8>::from(call()).len();
		precompiles()
			.prepare_test(
				TestAccount::Alex,
				H160::from_low_u64_be(1),
				call(),
			)
			.with_target_gas(Some(crate::verify_gas::<Runtime>(input_len) - 1))
			.execute_error(fp_evm::ExitError::OutOfGas);
	});
}

#[test]
fn short_or_empty_public_key_returns_false() {
	ExtBuilder::default().build().execute_with(|| {
		for public in [vec![], vec![2u8; 32]] {
			precompiles()
				.prepare_test(
					TestAccount::Alex,
					H160::from_low_u64_be(1),
					PCall::verify {
						public_bytes: public.into(),
						signature_bytes: vec![0u8; 64].into(),
						message: vec![0u8; 32].into(),
					},
				)
				.expect_no_logs()
				.execute_returns(false);
		}
	});
}
