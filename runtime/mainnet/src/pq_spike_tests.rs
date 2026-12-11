//! SPIKE: end-to-end "bind in place" check with real ML-DSA-65 keys and real extrinsics.

use crate::pq_signature::ExtrinsicSignature;
use crate::*;
use fips204::ml_dsa_65;
use fips204::traits::{KeyGen, SerDes, Signer};
use frame_support::assert_ok;
use parity_scale_codec::Encode;
use sp_core::{sr25519, Pair};
use sp_runtime::{
	generic::Era,
	traits::{Checkable, Lookup},
	BuildStorage, MultiAddress,
};

struct PqKey(ml_dsa_65::PrivateKey, Vec<u8>);

impl PqKey {
	fn new(seed: u8) -> Self {
		let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(&[seed; 32]);
		Self(sk, pk.into_bytes().to_vec())
	}
	fn sign(&self, msg: &[u8], ctx: &[u8]) -> Vec<u8> {
		self.0.try_sign_with_seed(&[9; 32], msg, ctx).unwrap().to_vec()
	}
}

fn ext() -> sp_io::TestExternalities {
	let t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(t);
	ext.execute_with(|| System::set_block_number(1));
	ext
}

fn extra(nonce: Index) -> SignedExtra {
	(
		CheckSender::<Runtime>::new(),
		frame_system::CheckSpecVersion::<Runtime>::new(),
		frame_system::CheckTxVersion::<Runtime>::new(),
		frame_system::CheckGenesis::<Runtime>::new(),
		frame_system::CheckEra::<Runtime>::from(Era::Immortal),
		frame_system::CheckNonce::<Runtime>::from(nonce),
		frame_system::CheckWeight::<Runtime>::new(),
		pallet_transaction_payment::ChargeTransactionPayment::<Runtime>::from(0),
		frame_metadata_hash_extension::CheckMetadataHash::<Runtime>::new(false),
	)
}

fn transfer() -> RuntimeCall {
	RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
		dest: MultiAddress::Id(AccountId::from([7; 32])),
		value: UNIT,
	})
}

/// Signs `call` the same way a wallet would: over `SignedPayload`, which hashes payloads
/// longer than 256 bytes.
fn signed_xt(
	who: &AccountId,
	call: RuntimeCall,
	nonce: Index,
	sign: impl Fn(&[u8]) -> ExtrinsicSignature,
) -> UncheckedExtrinsic {
	let payload = SignedPayload::new(call.clone(), extra(nonce)).unwrap();
	let sig = payload.using_encoded(|p| sign(p));
	UncheckedExtrinsic::new_signed(call, MultiAddress::Id(who.clone()), sig, extra(nonce))
}

fn pq_sign(key: &PqKey) -> impl Fn(&[u8]) -> ExtrinsicSignature + '_ {
	|p| ExtrinsicSignature::MlDsa65(key.sign(p, pallet_pq_keys::TX_CONTEXT).try_into().unwrap())
}

fn sr_sign(pair: &sr25519::Pair) -> impl Fn(&[u8]) -> ExtrinsicSignature + '_ {
	|p| ExtrinsicSignature::Sr25519(pair.sign(p))
}

fn signer_of(xt: UncheckedExtrinsic) -> Option<AccountId> {
	let checked = xt.check(&frame_system::ChainContext::<Runtime>::default()).ok()?;
	match checked.signed {
		fp_self_contained::CheckedSignature::Signed(who, _) => Some(who),
		_ => None,
	}
}

fn bind(who: &AccountId, key: &PqKey) {
	let proof = key.sign(&PqKeys::bind_message(who), pallet_pq_keys::BIND_CONTEXT);
	assert_ok!(PqKeys::bind_pq_key(
		RuntimeOrigin::signed(who.clone()),
		key.1.clone().try_into().unwrap(),
		proof.try_into().unwrap(),
	));
}

fn alice() -> (sr25519::Pair, AccountId) {
	let pair = sr25519::Pair::from_seed(&[1; 32]);
	let who = AccountId::from(pair.public());
	(pair, who)
}

#[test]
fn unbound_account_signs_classically_and_cannot_use_pq() {
	ext().execute_with(|| {
		let (pair, who) = alice();
		let key = PqKey::new(2);
		assert_eq!(signer_of(signed_xt(&who, transfer(), 0, sr_sign(&pair))), Some(who.clone()));
		// No bound key yet, so an ML-DSA signature has nothing to verify against.
		assert_eq!(signer_of(signed_xt(&who, transfer(), 0, pq_sign(&key))), None);
	});
}

#[test]
fn bound_account_signs_with_pq_and_classical_is_rejected() {
	ext().execute_with(|| {
		let (pair, who) = alice();
		let key = PqKey::new(2);
		bind(&who, &key);

		assert_eq!(signer_of(signed_xt(&who, transfer(), 0, pq_sign(&key))), Some(who.clone()));
		assert_eq!(signer_of(signed_xt(&who, transfer(), 0, sr_sign(&pair))), None);
		// A different ML-DSA key fails.
		assert_eq!(signer_of(signed_xt(&who, transfer(), 0, pq_sign(&PqKey::new(3)))), None);
	});
}

#[test]
fn pq_signature_covers_call_and_extensions() {
	ext().execute_with(|| {
		let (_, who) = alice();
		let key = PqKey::new(2);
		bind(&who, &key);

		// Signed for nonce 0, submitted claiming nonce 1.
		let payload = SignedPayload::new(transfer(), extra(0)).unwrap();
		let sig = payload.using_encoded(|p| pq_sign(&key)(p));
		let xt = UncheckedExtrinsic::new_signed(transfer(), MultiAddress::Id(who.clone()), sig, extra(1));
		assert_eq!(signer_of(xt), None);

		// Signed for one call, submitted with another.
		let other = RuntimeCall::System(frame_system::Call::remark { remark: vec![1] });
		let payload = SignedPayload::new(transfer(), extra(0)).unwrap();
		let sig = payload.using_encoded(|p| pq_sign(&key)(p));
		let xt = UncheckedExtrinsic::new_signed(other, MultiAddress::Id(who.clone()), sig, extra(0));
		assert_eq!(signer_of(xt), None);

		// Signatures under the bind context don't work as transaction signatures.
		let payload = SignedPayload::new(transfer(), extra(0)).unwrap();
		let sig = payload.using_encoded(|p| {
			ExtrinsicSignature::MlDsa65(key.sign(p, pallet_pq_keys::BIND_CONTEXT).try_into().unwrap())
		});
		let xt = UncheckedExtrinsic::new_signed(transfer(), MultiAddress::Id(who.clone()), sig, extra(0));
		assert_eq!(signer_of(xt), None);
	});
}

#[test]
fn bind_requires_proof_of_possession_and_is_one_shot() {
	ext().execute_with(|| {
		let (_, who) = alice();
		let key = PqKey::new(2);
		// Proof signed by a different key.
		let bad = PqKey::new(3).sign(&PqKeys::bind_message(&who), pallet_pq_keys::BIND_CONTEXT);
		assert!(PqKeys::bind_pq_key(
			RuntimeOrigin::signed(who.clone()),
			key.1.clone().try_into().unwrap(),
			bad.try_into().unwrap(),
		)
		.is_err());
		bind(&who, &key);
		let again = key.sign(&PqKeys::bind_message(&who), pallet_pq_keys::BIND_CONTEXT);
		assert!(PqKeys::bind_pq_key(
			RuntimeOrigin::signed(who.clone()),
			key.1.clone().try_into().unwrap(),
			again.try_into().unwrap(),
		)
		.is_err());
	});
}

#[test]
fn pq_transfer_applies_end_to_end() {
	ext().execute_with(|| {
		let (_, who) = alice();
		let key = PqKey::new(2);
		assert_ok!(Balances::force_set_balance(RuntimeOrigin::root(), MultiAddress::Id(who.clone()), 100 * UNIT));
		bind(&who, &key);

		let xt = signed_xt(&who, transfer(), 0, pq_sign(&key));
		let len = xt.encode().len();
		println!("PQ-signed transfer: {len} bytes");
		assert!(len < 3_500, "{len}");

		let res = Executive::apply_extrinsic(xt).expect("valid transaction");
		assert_ok!(res);
		assert_eq!(Balances::free_balance(AccountId::from([7; 32])), UNIT);
		assert_eq!(System::account_nonce(&who), 1);
	});
}

#[test]
fn classical_encoding_is_unchanged() {
	// Variants 0-2 must encode exactly like MultiSignature, so existing wallets keep working.
	let (pair, _) = alice();
	let sig = pair.sign(b"x");
	assert_eq!(
		ExtrinsicSignature::Sr25519(sig.clone()).encode(),
		sp_runtime::MultiSignature::Sr25519(sig).encode()
	);
	let _ = <frame_system::ChainContext<Runtime> as Lookup>::lookup;
}
