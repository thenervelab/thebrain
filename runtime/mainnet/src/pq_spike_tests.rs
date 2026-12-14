//! SPIKE: end-to-end "bind in place" check with real ML-DSA-65 keys and real extrinsics.

use crate::pq_signature::ExtrinsicSignature;
use crate::*;
use fips204::ml_dsa_65;
use fips204::traits::{KeyGen, SerDes, Signer};
use frame_support::{assert_ok, traits::Currency};
use parity_scale_codec::Encode;
use sp_core::{sr25519, Pair};
use sp_runtime::{
	generic::Era,
	traits::{Checkable, Dispatchable, Lookup},
	BuildStorage, DispatchResult, MultiAddress,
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

/// How a test signs a transaction.
#[derive(Clone, Copy)]
enum By<'a> {
	/// ML-DSA-65 over the full payload (the rule).
	Pq(&'a PqKey),
	/// ML-DSA-65 under another context string.
	PqCtx(&'a PqKey, &'static [u8]),
	/// ML-DSA-65 over the classical (hashed above 256 bytes) payload: must fail for big payloads.
	PqHashed(&'a PqKey),
	/// sr25519, as wallets do today.
	Sr(&'a sr25519::Pair),
}

fn sig_for(call: &RuntimeCall, extra: &SignedExtra, by: By) -> ExtrinsicSignature {
	let full = || UncheckedExtrinsic::pq_signing_payload(call, extra).unwrap();
	let classical = SignedPayload::new(call.clone(), extra.clone()).unwrap();
	let pq = |k: &PqKey, msg: &[u8], ctx: &[u8]| {
		ExtrinsicSignature::MlDsa65(k.sign(msg, ctx).try_into().unwrap())
	};
	match by {
		By::Pq(k) => pq(k, &full(), pallet_pq_keys::TX_CONTEXT),
		By::PqCtx(k, ctx) => pq(k, &full(), ctx),
		By::PqHashed(k) => classical.using_encoded(|p| pq(k, p, pallet_pq_keys::TX_CONTEXT)),
		By::Sr(pair) => classical.using_encoded(|p| ExtrinsicSignature::Sr25519(pair.sign(p))),
	}
}

fn signed_xt(who: &AccountId, call: RuntimeCall, nonce: Index, by: By) -> UncheckedExtrinsic {
	let extra = extra(nonce);
	let sig = sig_for(&call, &extra, by);
	UncheckedExtrinsic::new_signed(call, MultiAddress::Id(who.clone()), sig, extra)
}

fn signer_of(xt: UncheckedExtrinsic) -> Option<AccountId> {
	let checked = xt.check(&frame_system::ChainContext::<Runtime>::default()).ok()?;
	match checked.signed {
		fp_self_contained::CheckedSignature::Signed(who, _) => Some(who),
		_ => None,
	}
}

/// Binds `key` to `who`, first topping `who` up to cover the bind deposit if needed.
fn bind(who: &AccountId, key: &PqKey) {
	if Balances::free_balance(who) < 10 * PqBindDeposit::get() {
		let _ = Balances::make_free_balance_be(who, 10 * PqBindDeposit::get());
	}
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
		assert_eq!(signer_of(signed_xt(&who, transfer(), 0, By::Sr(&pair))), Some(who.clone()));
		// No bound key yet, so an ML-DSA signature has nothing to verify against.
		assert_eq!(signer_of(signed_xt(&who, transfer(), 0, By::Pq(&key))), None);
	});
}

#[test]
fn bound_account_signs_with_pq_and_classical_is_rejected() {
	ext().execute_with(|| {
		let (pair, who) = alice();
		let key = PqKey::new(2);
		bind(&who, &key);

		assert_eq!(signer_of(signed_xt(&who, transfer(), 0, By::Pq(&key))), Some(who.clone()));
		assert_eq!(signer_of(signed_xt(&who, transfer(), 0, By::Sr(&pair))), None);
		// A different ML-DSA key fails.
		assert_eq!(signer_of(signed_xt(&who, transfer(), 0, By::Pq(&PqKey::new(3)))), None);
	});
}

#[test]
fn pq_signature_covers_call_and_extensions() {
	ext().execute_with(|| {
		let (_, who) = alice();
		let key = PqKey::new(2);
		bind(&who, &key);
		let addr = || MultiAddress::Id(who.clone());

		// Signed for nonce 0, submitted claiming nonce 1.
		let sig = sig_for(&transfer(), &extra(0), By::Pq(&key));
		assert_eq!(signer_of(UncheckedExtrinsic::new_signed(transfer(), addr(), sig, extra(1))), None);

		// Signed for one call, submitted with another.
		let other = RuntimeCall::System(frame_system::Call::remark { remark: vec![1] });
		let sig = sig_for(&transfer(), &extra(0), By::Pq(&key));
		assert_eq!(signer_of(UncheckedExtrinsic::new_signed(other, addr(), sig, extra(0))), None);

		// Signatures under the bind context don't work as transaction signatures.
		let xt = signed_xt(&who, transfer(), 0, By::PqCtx(&key, pallet_pq_keys::BIND_CONTEXT));
		assert_eq!(signer_of(xt), None);
	});
}

#[test]
fn pq_signs_the_full_payload_not_its_hash() {
	ext().execute_with(|| {
		let (_, who) = alice();
		let key = PqKey::new(2);
		bind(&who, &key);
		// Over 256 bytes, so classical signing would hash it.
		let big = || RuntimeCall::System(frame_system::Call::remark { remark: vec![5; 400] });
		assert!(UncheckedExtrinsic::pq_signing_payload(&big(), &extra(0)).unwrap().len() > 256);

		assert_eq!(signer_of(signed_xt(&who, big(), 0, By::Pq(&key))), Some(who.clone()));
		assert_eq!(signer_of(signed_xt(&who, big(), 0, By::PqHashed(&key))), None);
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

		let xt = signed_xt(&who, transfer(), 0, By::Pq(&key));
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

#[test]
fn pq_verification_is_counted_in_block_weight() {
	ext().execute_with(|| {
		let (_, who) = alice();
		let bob = AccountId::from(sr25519::Pair::from_seed(&[2; 32]).public());
		let key = PqKey::new(2);
		for a in [&who, &bob] {
			assert_ok!(Balances::force_set_balance(RuntimeOrigin::root(), MultiAddress::Id(a.clone()), 100 * UNIT));
		}
		let bob_pair = sr25519::Pair::from_seed(&[2; 32]);

		// Classical transfer from an unbound account: no extra weight.
		let before = System::block_weight().total();
		let xt = signed_xt(&bob, transfer(), 0, By::Sr(&bob_pair));
		assert_ok!(Executive::apply_extrinsic(xt).unwrap());
		let classical = System::block_weight().total() - before;

		bind(&who, &key);
		let xt = signed_xt(&who, transfer(), 0, By::Pq(&key));
		let len = xt.encode().len();
		let before = System::block_weight().total();
		assert_ok!(Executive::apply_extrinsic(xt).unwrap());
		let pq = System::block_weight().total() - before;

		assert_eq!(pq.ref_time() - classical.ref_time(), pallet_pq_keys::pq_verify_weight::<Runtime>(len).ref_time());
	});
}

fn account(seed: u8) -> AccountId {
	AccountId::from(sr25519::Pair::from_seed(&[seed; 32]).public())
}

fn fund(who: &AccountId) {
	let _ = Balances::make_free_balance_be(who, 1_000 * UNIT);
}

fn add_proxy(real: &AccountId, delegate: &AccountId) {
	fund(real);
	fund(delegate);
	assert_ok!(Proxy::add_proxy(
		RuntimeOrigin::signed(real.clone()),
		MultiAddress::Id(delegate.clone()),
		ProxyType::Any,
		0
	));
}

/// `delegate` sends 1 UNIT from `real` to a fresh account through `proxy.proxy`.
fn proxied_transfer(delegate: &AccountId, real: &AccountId) -> DispatchResult {
	let call = RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
		dest: MultiAddress::Id(account(99)),
		value: UNIT,
	});
	Proxy::proxy(RuntimeOrigin::signed(delegate.clone()), MultiAddress::Id(real.clone()), None, Box::new(call))
}

#[test]
fn classical_delegate_cannot_act_for_bound_account() {
	ext().execute_with(|| {
		let (_, real) = alice();
		let delegate = account(2);
		add_proxy(&real, &delegate);

		// Before binding: proxies work as today.
		assert_ok!(proxied_transfer(&delegate, &real));

		// After binding: the classical delegate is refused, through any wrapper.
		bind(&real, &PqKey::new(1));
		assert_eq!(
			proxied_transfer(&delegate, &real),
			Err(pallet_proxy::Error::<Runtime>::DelegateNotPostQuantum.into())
		);
		let batch = RuntimeCall::Utility(pallet_utility::Call::batch_all {
			calls: vec![RuntimeCall::Proxy(pallet_proxy::Call::proxy {
				real: MultiAddress::Id(real.clone()),
				force_proxy_type: None,
				call: Box::new(transfer()),
			})],
		});
		assert_eq!(
			batch.dispatch(RuntimeOrigin::signed(delegate.clone())).unwrap_err().error,
			pallet_proxy::Error::<Runtime>::DelegateNotPostQuantum.into()
		);

		// Once the delegate binds its own PQ key, it may act again.
		bind(&delegate, &PqKey::new(2));
		assert_ok!(proxied_transfer(&delegate, &real));
	});
}

#[test]
fn delegate_rule_only_applies_to_bound_accounts() {
	ext().execute_with(|| {
		let pq_delegate = account(2);
		let classical_real = account(3);
		bind(&pq_delegate, &PqKey::new(2));
		// A bound delegate acting for an unbound account: unchanged.
		add_proxy(&classical_real, &pq_delegate);
		assert_ok!(proxied_transfer(&pq_delegate, &classical_real));
	});
}

fn proof_for(who: &AccountId, key: &PqKey) -> (pallet_pq_keys::PqPublicKey, pallet_pq_keys::PqSignature) {
	let proof = key.sign(&PqKeys::bind_message(who), pallet_pq_keys::BIND_CONTEXT);
	(key.1.clone().try_into().unwrap(), proof.try_into().unwrap())
}

fn signs_as(who: &AccountId, by: By) -> bool {
	signer_of(signed_xt(who, transfer(), 0, by)).as_ref() == Some(who)
}

#[test]
fn owner_can_rotate_their_pq_key() {
	ext().execute_with(|| {
		let (_, who) = alice();
		let (old, new) = (PqKey::new(1), PqKey::new(2));

		// Only bound accounts can rotate.
		let (pk, proof) = proof_for(&who, &new);
		assert_eq!(
			PqKeys::rotate_pq_key(RuntimeOrigin::signed(who.clone()), pk.clone(), proof.clone()),
			Err(pallet_pq_keys::Error::<Runtime>::NotBound.into())
		);
		bind(&who, &old);

		// The new key must come with its own proof of possession.
		let (_, old_proof) = proof_for(&who, &old);
		assert_eq!(
			PqKeys::rotate_pq_key(RuntimeOrigin::signed(who.clone()), pk.clone(), old_proof),
			Err(pallet_pq_keys::Error::<Runtime>::InvalidProof.into())
		);
		assert_ok!(PqKeys::rotate_pq_key(RuntimeOrigin::signed(who.clone()), pk, proof));
		assert!(signs_as(&who, By::Pq(&new)));
		assert!(!signs_as(&who, By::Pq(&old)));
	});
}

#[test]
fn root_can_recover_an_account_with_a_lost_pq_key() {
	ext().execute_with(|| {
		let (_, who) = alice();
		let (lost, replacement) = (PqKey::new(1), PqKey::new(2));
		bind(&who, &lost);
		let (pk, proof) = proof_for(&who, &replacement);

		// Root only.
		assert!(PqKeys::force_set_pq_key(RuntimeOrigin::signed(who.clone()), who.clone(), pk.clone(), proof.clone())
			.is_err());
		// The replacement key's holder must sign the proof, even for root.
		let (_, bad) = proof_for(&account(9), &replacement);
		assert_eq!(
			PqKeys::force_set_pq_key(RuntimeOrigin::root(), who.clone(), pk.clone(), bad),
			Err(pallet_pq_keys::Error::<Runtime>::InvalidProof.into())
		);
		assert_ok!(PqKeys::force_set_pq_key(RuntimeOrigin::root(), who.clone(), pk, proof));
		assert!(signs_as(&who, By::Pq(&replacement)));
		assert!(!signs_as(&who, By::Pq(&lost)));
	});
}

#[test]
fn classical_freeze_rejects_classical_signatures_for_everyone_and_is_reversible() {
	ext().execute_with(|| {
		let (pair, unbound) = alice();
		let bound_pair = sr25519::Pair::from_seed(&[2; 32]);
		let bound = AccountId::from(bound_pair.public());
		let key = PqKey::new(2);
		bind(&bound, &key);

		assert!(PqKeys::set_classical_frozen(RuntimeOrigin::signed(unbound.clone()), true).is_err());
		assert_ok!(PqKeys::set_classical_frozen(RuntimeOrigin::root(), true));
		assert!(!signs_as(&unbound, By::Sr(&pair)), "frozen: unbound classical rejected");
		assert!(signs_as(&bound, By::Pq(&key)), "frozen: PQ unaffected");

		// Frozen-out accounts come back through root recovery.
		let rescue = PqKey::new(3);
		let (pk, proof) = proof_for(&unbound, &rescue);
		assert_ok!(PqKeys::force_set_pq_key(RuntimeOrigin::root(), unbound.clone(), pk, proof));
		assert!(signs_as(&unbound, By::Pq(&rescue)));

		assert_ok!(PqKeys::set_classical_frozen(RuntimeOrigin::root(), false));
		let other = sr25519::Pair::from_seed(&[4; 32]);
		assert!(signs_as(&AccountId::from(other.public()), By::Sr(&other)), "unfrozen: classical works again");
	});
}

#[test]
fn binding_holds_a_deposit_that_rotation_and_recovery_do_not_add_to() {
	use frame_support::traits::fungible::InspectHold;
	let held = |who: &AccountId| {
		Balances::balance_on_hold(&RuntimeHoldReason::PqKeys(pallet_pq_keys::HoldReason::BindDeposit), who)
	};
	ext().execute_with(|| {
		// Without the deposit's worth of free balance, binding fails and nothing is stored.
		let poor = account(20);
		let _ = Balances::make_free_balance_be(&poor, PqBindDeposit::get() / 2);
		let (pk, proof) = proof_for(&poor, &PqKey::new(1));
		assert!(PqKeys::bind_pq_key(RuntimeOrigin::signed(poor.clone()), pk, proof).is_err());
		assert!(!PqKeys::is_bound(&poor));
		assert_eq!(held(&poor), 0);

		// Binding holds exactly the deposit.
		let who = account(21);
		fund(&who);
		let free = Balances::free_balance(&who);
		let (pk, proof) = proof_for(&who, &PqKey::new(1));
		assert_ok!(PqKeys::bind_pq_key(RuntimeOrigin::signed(who.clone()), pk, proof));
		assert_eq!(held(&who), PqBindDeposit::get());
		assert_eq!(Balances::free_balance(&who), free - PqBindDeposit::get());
		System::assert_last_event(
			pallet_pq_keys::Event::PqKeyBound { who: who.clone(), deposit: PqBindDeposit::get() }.into(),
		);

		// Rotation keeps the one deposit.
		let (pk, proof) = proof_for(&who, &PqKey::new(2));
		assert_ok!(PqKeys::rotate_pq_key(RuntimeOrigin::signed(who.clone()), pk, proof));
		assert_eq!(held(&who), PqBindDeposit::get());

		// Root recovery takes no deposit, even from an unfunded, unbound account.
		let lost = account(22);
		let (pk, proof) = proof_for(&lost, &PqKey::new(3));
		assert_ok!(PqKeys::force_set_pq_key(RuntimeOrigin::root(), lost.clone(), pk, proof));
		assert!(PqKeys::is_bound(&lost));
		assert_eq!(held(&lost), 0);
	});
}
