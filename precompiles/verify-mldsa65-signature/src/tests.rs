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

use crate::mock::*;
use crate::verify_gas;
use fips204::ml_dsa_65;
use fips204::traits::{KeyGen, SerDes, Signer};
use precompile_utils::testing::*;
use sp_core::H160;

const CTX: &[u8] = b"my-dapp/v1";

fn precompiles() -> Precompiles<Runtime> {
	PrecompilesValue::get()
}

fn keypair(seed: u8) -> (Vec<u8>, ml_dsa_65::PrivateKey) {
	let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(&[seed; 32]);
	(pk.into_bytes().to_vec(), sk)
}

fn sign(sk: &ml_dsa_65::PrivateKey, msg: &[u8], ctx: &[u8]) -> Vec<u8> {
	sk.try_sign_with_seed(&[7; 32], msg, ctx).unwrap().to_vec()
}

fn call(pk: Vec<u8>, sig: Vec<u8>, msg: &[u8], ctx: &[u8]) -> PCall {
	PCall::verify {
		public_key: pk.into(),
		signature: sig.into(),
		message: msg.to_vec().into(),
		context: ctx.to_vec().into(),
	}
}

#[test]
fn valid_signature_returns_true() {
	ExtBuilder::default().build().execute_with(|| {
		let (pk, sk) = keypair(1);
		let msg = b"hello post-quantum world";
		precompiles()
			.prepare_test(TestAccount::Alex, H160::from_low_u64_be(1), call(pk, sign(&sk, msg, CTX), msg, CTX))
			.expect_no_logs()
			.execute_returns(true);
	});
}

#[test]
fn empty_context_works() {
	ExtBuilder::default().build().execute_with(|| {
		let (pk, sk) = keypair(1);
		let msg = b"no context";
		precompiles()
			.prepare_test(TestAccount::Alex, H160::from_low_u64_be(1), call(pk, sign(&sk, msg, b""), msg, b""))
			.execute_returns(true);
	});
}

#[test]
fn wrong_message_key_or_context_returns_false() {
	ExtBuilder::default().build().execute_with(|| {
		let (pk, sk) = keypair(1);
		let (other_pk, _) = keypair(2);
		let msg = b"hello";
		let sig = sign(&sk, msg, CTX);
		for c in [
			call(pk.clone(), sig.clone(), b"hellO", CTX),
			call(other_pk, sig.clone(), msg, CTX),
			call(pk.clone(), sig.clone(), msg, b"other/v1"),
			call(pk.clone(), sig.clone(), msg, b""),
		] {
			precompiles()
				.prepare_test(TestAccount::Alex, H160::from_low_u64_be(1), c)
				.execute_returns(false);
		}
	});
}

#[test]
fn malformed_key_or_signature_returns_false() {
	ExtBuilder::default().build().execute_with(|| {
		let (pk, sk) = keypair(1);
		let msg = b"hello";
		let sig = sign(&sk, msg, CTX);
		let mut short_sig = sig.clone();
		short_sig.pop();
		let mut short_pk = pk.clone();
		short_pk.pop();
		for c in [
			call(pk.clone(), short_sig, msg, CTX),
			call(short_pk, sig.clone(), msg, CTX),
			call(vec![], vec![], msg, CTX),
		] {
			precompiles()
				.prepare_test(TestAccount::Alex, H160::from_low_u64_be(1), c)
				.execute_returns(false);
		}
	});
}

#[test]
fn over_long_arguments_revert() {
	ExtBuilder::default().build().execute_with(|| {
		let (pk, sk) = keypair(1);
		let msg = b"hello";
		let sig = sign(&sk, msg, CTX);
		let mut long_sig = sig.clone();
		long_sig.push(0);
		precompiles()
			.prepare_test(TestAccount::Alex, H160::from_low_u64_be(1), call(pk.clone(), long_sig, msg, CTX))
			.execute_reverts(|_| true);
		precompiles()
			.prepare_test(TestAccount::Alex, H160::from_low_u64_be(1), call(pk, sig, msg, &[0u8; 256]))
			.execute_reverts(|_| true);
	});
}

#[test]
fn charges_the_measured_verify_cost() {
	ExtBuilder::default().build().execute_with(|| {
		let (pk, sk) = keypair(1);
		let msg = vec![0x42u8; 10_000];
		let input: Vec<u8> = call(pk, sign(&sk, &msg, CTX), &msg, CTX).into();
		let expected = verify_gas::<Runtime>(input.len());
		// 913 µs base at 25,000 ps per gas, plus ~0.42 gas per byte of calldata.
		assert_eq!(verify_gas::<Runtime>(0), 36_520);
		assert_eq!(expected, (913_000_000u64 + 10_490 * input.len() as u64).div_ceil(25_000));
		precompiles()
			.prepare_test(TestAccount::Alex, H160::from_low_u64_be(1), input)
			.expect_cost(expected)
			.execute_returns(true);
	});
}

#[test]
fn a_message_over_128_kib_reverts() {
	ExtBuilder::default().build().execute_with(|| {
		let (pk, sk) = keypair(1);
		let fits = vec![1u8; crate::MAX_MESSAGE_LEN as usize];
		precompiles()
			.prepare_test(TestAccount::Alex, H160::from_low_u64_be(1), call(pk.clone(), sign(&sk, &fits, CTX), &fits, CTX))
			.execute_returns(true);
		let too_long = vec![1u8; crate::MAX_MESSAGE_LEN as usize + 1];
		precompiles()
			.prepare_test(TestAccount::Alex, H160::from_low_u64_be(1), call(pk, sign(&sk, &too_long, CTX), &too_long, CTX))
			.execute_reverts(|_| true);
	});
}

#[test]
fn runs_out_of_gas_before_verifying() {
	ExtBuilder::default().build().execute_with(|| {
		let (pk, sk) = keypair(1);
		let msg = b"hello";
		precompiles()
			.prepare_test(TestAccount::Alex, H160::from_low_u64_be(1), call(pk, sign(&sk, msg, CTX), msg, CTX))
			.with_target_gas(Some(20_000))
			.execute_error(fp_evm::ExitError::OutOfGas);
	});
}
