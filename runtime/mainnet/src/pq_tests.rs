//! Post-quantum accounts end to end: real ML-DSA-65 keys and real extrinsics.

use crate::pq_signature::ExtrinsicSignature;
use crate::*;
use fips204::ml_dsa_65;
use fips204::traits::{KeyGen, SerDes, Signer};
use frame_support::{assert_noop, assert_ok, traits::Currency};
use pallet_pq_keys::ProofOf;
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
		Self::from_seed([seed; 32])
	}
	fn from_seed(seed: [u8; 32]) -> Self {
		let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(&seed);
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
	signs(who);
	assert_ok!(PqKeys::bind_pq_key(
		RuntimeOrigin::signed(who.clone()),
		key.1.clone().try_into().unwrap(),
		proof.try_into().unwrap(),
	));
}

/// What `CheckSender` records while `who`'s own extrinsic is dispatched.
fn signs(who: &AccountId) {
	pallet_pq_keys::ExtrinsicSigner::<Runtime>::put(who);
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
		signs(&who);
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

/// `key` and its proof of possession for `op` on `who` (against the key bound now).
fn proof_for(who: &AccountId, key: &PqKey, op: ProofOf) -> (pallet_pq_keys::PqPublicKey, pallet_pq_keys::PqSignature) {
	let (msg, ctx) = PqKeys::proof_message(who, op);
	let proof = key.sign(&msg, ctx);
	(key.1.clone().try_into().unwrap(), proof.try_into().unwrap())
}

fn signs_as(who: &AccountId, by: By) -> bool {
	signer_of(signed_xt(who, transfer(), 0, by)).as_ref() == Some(who)
}

#[test]
fn a_proof_works_only_for_its_operation_and_the_key_it_was_made_against() {
	ext().execute_with(|| {
		let (_, who) = alice();
		let (k1, k2, k3) = (PqKey::new(1), PqKey::new(2), PqKey::new(3));
		bind(&who, &k1);

		// A bind proof (or a force-set one) is not a rotate proof.
		for op in [ProofOf::Bind, ProofOf::ForceSet] {
			let (pk, proof) = proof_for(&who, &k2, op);
			signs(&who);
			assert_noop!(
				PqKeys::rotate_pq_key(RuntimeOrigin::signed(who.clone()), pk, proof),
				pallet_pq_keys::Error::<Runtime>::InvalidProof
			);
		}

		// A rotate proof to k2, made while k1 is bound...
		let (pk2, to_k2) = proof_for(&who, &k2, ProofOf::Rotate);
		signs(&who);
		assert_ok!(PqKeys::rotate_pq_key(RuntimeOrigin::signed(who.clone()), pk2.clone(), to_k2.clone()));
		// ...then to k3...
		let (pk3, to_k3) = proof_for(&who, &k3, ProofOf::Rotate);
		signs(&who);
		assert_ok!(PqKeys::rotate_pq_key(RuntimeOrigin::signed(who.clone()), pk3, to_k3));
		// ...can't be replayed to go back to k2.
		signs(&who);
		assert_noop!(
			PqKeys::rotate_pq_key(RuntimeOrigin::signed(who.clone()), pk2.clone(), to_k2),
			pallet_pq_keys::Error::<Runtime>::InvalidProof
		);
		// Nor can root use a rotate proof.
		let (_, rotate_proof) = proof_for(&who, &k2, ProofOf::Rotate);
		assert_noop!(
			PqKeys::force_set_pq_key(RuntimeOrigin::root(), who.clone(), pk2, rotate_proof),
			pallet_pq_keys::Error::<Runtime>::InvalidProof
		);
	});
}

#[test]
fn owner_can_rotate_their_pq_key() {
	ext().execute_with(|| {
		let (_, who) = alice();
		let (old, new) = (PqKey::new(1), PqKey::new(2));

		// Only bound accounts can rotate.
		let (pk, proof) = proof_for(&who, &new, ProofOf::Rotate);
		signs(&who);
		assert_eq!(
			PqKeys::rotate_pq_key(RuntimeOrigin::signed(who.clone()), pk.clone(), proof.clone()),
			Err(pallet_pq_keys::Error::<Runtime>::NotBound.into())
		);
		bind(&who, &old);
		signs(&who);
		// Made against the key bound now.
		let (pk, proof) = proof_for(&who, &new, ProofOf::Rotate);

		// The new key must come with its own proof of possession.
		let (_, old_proof) = proof_for(&who, &old, ProofOf::Rotate);
		assert_eq!(
			PqKeys::rotate_pq_key(RuntimeOrigin::signed(who.clone()), pk.clone(), old_proof),
			Err(pallet_pq_keys::Error::<Runtime>::InvalidProof.into())
		);
		signs(&who);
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
		let (pk, proof) = proof_for(&who, &replacement, ProofOf::ForceSet);

		// Root only.
		assert!(PqKeys::force_set_pq_key(RuntimeOrigin::signed(who.clone()), who.clone(), pk.clone(), proof.clone())
			.is_err());
		// The replacement key's holder must sign the proof, even for root.
		let (_, bad) = proof_for(&account(9), &replacement, ProofOf::ForceSet);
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
		let (pk, proof) = proof_for(&unbound, &rescue, ProofOf::ForceSet);
		assert_ok!(PqKeys::force_set_pq_key(RuntimeOrigin::root(), unbound.clone(), pk, proof));
		assert!(signs_as(&unbound, By::Pq(&rescue)));

		assert_ok!(PqKeys::set_classical_frozen(RuntimeOrigin::root(), false));
		let other = sr25519::Pair::from_seed(&[4; 32]);
		assert!(signs_as(&AccountId::from(other.public()), By::Sr(&other)), "unfrozen: classical works again");
	});
}

#[test]
fn the_freeze_needs_the_sudo_key_bound_first() {
	ext().execute_with(|| {
		let (_, sudo) = alice();
		assert_ok!(Sudo::set_key(RuntimeOrigin::root(), sudo.clone().into()));
		assert_eq!(SudoKeyOf::get(), Some(sudo.clone()));
		assert_noop!(
			PqKeys::set_classical_frozen(RuntimeOrigin::root(), true),
			pallet_pq_keys::Error::<Runtime>::RootKeyNotBound
		);
		bind(&sudo, &PqKey::new(5));
		assert_ok!(PqKeys::set_classical_frozen(RuntimeOrigin::root(), true));
	});
}

#[test]
fn a_delegate_cannot_rotate_the_accounts_pq_key() {
	ext().execute_with(|| {
		let (_, real) = alice();
		let delegate = account(2);
		let thief_key = PqKey::new(3);
		add_proxy(&real, &delegate);
		bind(&real, &PqKey::new(1));
		// A delegate with its own PQ key passes the delegate rule...
		bind(&delegate, &PqKey::new(2));
		let (pk, proof) = proof_for(&real, &thief_key, ProofOf::Rotate);
		let rotate = RuntimeCall::PqKeys(pallet_pq_keys::Call::rotate_pq_key { public: pk, proof });

		// ...but the rotate isn't `real`'s own extrinsic, so it is refused (Any proxy).
		signs(&delegate);
		assert_ok!(Proxy::proxy(
			RuntimeOrigin::signed(delegate.clone()),
			MultiAddress::Id(real.clone()),
			None,
			Box::new(rotate.clone()),
		));
		System::assert_last_event(
			pallet_proxy::Event::ProxyExecuted {
				result: Err(pallet_pq_keys::Error::<Runtime>::NotDirectSigner.into()),
			}
			.into(),
		);
		assert!(!signs_as(&real, By::Pq(&thief_key)));

		// A NonTransfer proxy can't even reach PqKeys.
		assert_ok!(Proxy::add_proxy(
			RuntimeOrigin::signed(real.clone()),
			MultiAddress::Id(account(4)),
			ProxyType::NonTransfer,
			0
		));
		fund(&account(4));
		bind(&account(4), &PqKey::new(4));
		signs(&account(4));
		assert_ok!(Proxy::proxy(
			RuntimeOrigin::signed(account(4)),
			MultiAddress::Id(real.clone()),
			None,
			Box::new(rotate),
		));
		System::assert_last_event(
			pallet_proxy::Event::ProxyExecuted {
				result: Err(frame_system::Error::<Runtime>::CallFiltered.into()),
			}
			.into(),
		);
		assert!(!signs_as(&real, By::Pq(&thief_key)));
	});
}

#[test]
fn under_the_freeze_sudo_cannot_lock_itself_out() {
	ext().execute_with(|| {
		let (_, sudo) = alice();
		let unbound = account(8);
		let bound = account(9);
		assert_ok!(Sudo::set_key(RuntimeOrigin::root(), sudo.clone().into()));
		bind(&sudo, &PqKey::new(5));
		bind(&bound, &PqKey::new(6));
		assert_ok!(PqKeys::set_classical_frozen(RuntimeOrigin::root(), true));

		let set_key = |who: &AccountId| RuntimeCall::Sudo(pallet_sudo::Call::set_key { new: who.clone().into() });
		let filtered = |call: RuntimeCall| {
			call.dispatch(RuntimeOrigin::signed(sudo.clone())).unwrap_err().error
				== frame_system::Error::<Runtime>::CallFiltered.into()
		};
		assert!(filtered(set_key(&unbound)));
		assert!(filtered(RuntimeCall::Sudo(pallet_sudo::Call::remove_key {})));
		// Also when wrapped: Root's inner calls skip the call filter.
		let wrapped = RuntimeCall::Sudo(pallet_sudo::Call::sudo {
			call: Box::new(RuntimeCall::Utility(pallet_utility::Call::batch_all {
				calls: vec![RuntimeCall::System(frame_system::Call::remark { remark: vec![] }), set_key(&unbound)],
			})),
		});
		assert!(filtered(wrapped));
		assert_eq!(SudoKeyOf::get(), Some(sudo.clone()));

		// Handing sudo to a bound account is fine.
		assert_ok!(set_key(&bound).dispatch(RuntimeOrigin::signed(sudo.clone())));
		assert_eq!(SudoKeyOf::get(), Some(bound.clone()));

		// Without the freeze, nothing changes.
		assert_ok!(PqKeys::set_classical_frozen(RuntimeOrigin::root(), false));
		assert_ok!(set_key(&unbound).dispatch(RuntimeOrigin::signed(bound)));
		assert_eq!(SudoKeyOf::get(), Some(unbound));
	});
}

#[test]
fn pallets_dont_treat_an_unbound_proxy_as_a_bound_owner() {
	use pallet_registration::{ColdkeyNodeInfoLite, NodeType, Status};
	ext().execute_with(|| {
		let owner = AccountId::from([40; 32]);
		let delegate = AccountId::from([41; 32]);
		let node_id = owner.encode();
		pallet_registration::ColdkeyNodeRegistrationV2::<Runtime>::insert(
			&node_id,
			Some(ColdkeyNodeInfoLite {
				node_id: node_id.clone(),
				node_type: NodeType::Validator,
				status: Status::Online,
				registered_at: 1,
				owner: owner.clone(),
			}),
		);
		pallet_proxy::Proxies::<Runtime>::mutate(&owner, |(defs, _)| {
			defs.try_push(pallet_proxy::ProxyDefinition {
				delegate: delegate.clone(),
				proxy_type: ProxyType::Any,
				delay: 0,
			})
			.unwrap()
		});
		let primary = |who: &AccountId| {
			(
				pallet_registration::Pallet::<Runtime>::get_primary_account(who).unwrap(),
				pallet_arion::Pallet::<Runtime>::get_primary_account(who).unwrap(),
			)
		};
		let acts_for_owner = (Some(owner.clone()), Some(owner.clone()));

		assert_eq!(primary(&delegate), acts_for_owner, "unbound owner: the proxy acts for it");
		bind(&owner, &PqKey::new(6));
		assert_ne!(primary(&delegate).0, Some(owner.clone()), "bound owner, unbound proxy");
		assert_ne!(primary(&delegate).1, Some(owner.clone()));
		bind(&delegate, &PqKey::new(7));
		assert_eq!(primary(&delegate), acts_for_owner, "both bound: the proxy acts for it again");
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
		let (pk, proof) = proof_for(&poor, &PqKey::new(1), ProofOf::Bind);
		signs(&poor);
		assert!(PqKeys::bind_pq_key(RuntimeOrigin::signed(poor.clone()), pk, proof).is_err());
		assert!(!PqKeys::is_bound(&poor));
		assert_eq!(held(&poor), 0);

		// Binding holds exactly the deposit.
		let who = account(21);
		fund(&who);
		let free = Balances::free_balance(&who);
		let (pk, proof) = proof_for(&who, &PqKey::new(1), ProofOf::Bind);
		signs(&who);
		assert_ok!(PqKeys::bind_pq_key(RuntimeOrigin::signed(who.clone()), pk, proof));
		assert_eq!(held(&who), PqBindDeposit::get());
		assert_eq!(Balances::free_balance(&who), free - PqBindDeposit::get());
		System::assert_last_event(
			pallet_pq_keys::Event::PqKeyBound { who: who.clone(), deposit: PqBindDeposit::get() }.into(),
		);

		// Rotation keeps the one deposit.
		let (pk, proof) = proof_for(&who, &PqKey::new(2), ProofOf::Rotate);
		signs(&who);
		assert_ok!(PqKeys::rotate_pq_key(RuntimeOrigin::signed(who.clone()), pk, proof));
		assert_eq!(held(&who), PqBindDeposit::get());

		// Root recovery takes no deposit, even from an unfunded, unbound account.
		let lost = account(22);
		let (pk, proof) = proof_for(&lost, &PqKey::new(3), ProofOf::ForceSet);
		assert_ok!(PqKeys::force_set_pq_key(RuntimeOrigin::root(), lost.clone(), pk, proof));
		assert!(PqKeys::is_bound(&lost));
		assert_eq!(held(&lost), 0);
	});
}

// Phase 5: offchain workers sign with the node's PQ key once their account is bound.
//
// `create_transaction` signs with `CheckMetadataHash` enabled, which needs the metadata hash that
// release builds embed. Native test builds don't have it, so these tests run only when one is
// given at compile time:
//   RUNTIME_METADATA_HASH=0x$(printf '11%.0s' {1..32}) cargo test -p hippius-mainnet-runtime --lib pq_tests

#[cfg(test)]
const METADATA_HASH_SET: bool = option_env!("RUNTIME_METADATA_HASH").is_some();

mod ocw {
	use super::*;
	use frame_system::offchain::CreateSignedTransaction;
	use pallet_pq_keys::ocw::{node_seed_entry, pq_seed_from_suri, public_from_seed, seed_key, WRAP_KEY_TYPE};
	use sp_core::offchain::{testing::TestOffchainExt, OffchainDbExt, OffchainWorkerExt, StorageKind};
	use sp_keystore::{testing::MemoryKeystore, Keystore, KeystoreExt};

	const HIPS: sp_core::crypto::KeyTypeId = pallet_execution_unit::KEY_TYPE;

	/// An externality with offchain storage and a keystore holding `//Bob` as a `hips` key, the
	/// way a node operator inserts it.
	fn ocw_ext() -> (sp_io::TestExternalities, AccountId, sr25519::Public) {
		let mut ext = ext();
		let (offchain, _) = TestOffchainExt::new();
		ext.register_extension(OffchainDbExt::new(offchain.clone()));
		ext.register_extension(OffchainWorkerExt::new(offchain));
		let keystore = MemoryKeystore::new();
		let public = keystore.sr25519_generate_new(HIPS, Some("//Bob")).unwrap();
		ext.register_extension(KeystoreExt::new(keystore));
		(ext, AccountId::from(public), public)
	}

	/// What the node writes for `suri` (crate::pq_keys in the node): the wrapped seed in
	/// offchain storage and the wrapping key in the keystore.
	fn node_writes_seed(who: &AccountId, suri: &str) {
		let seed = pq_seed_from_suri(suri).unwrap();
		let entry = node_seed_entry(&seed, who.as_ref());
		sp_io::offchain::local_storage_set(StorageKind::PERSISTENT, &seed_key(who.as_ref()), &entry.value);
		let public = sp_io::crypto::ed25519_generate(WRAP_KEY_TYPE, Some(entry.wrap_suri.into_bytes()));
		assert_eq!(public, entry.wrap_public);
	}

	/// An offchain worker submitting a transfer as `public`, as pallets do through `Signer`.
	fn ocw_tx(public: sr25519::Public, who: &AccountId) -> Option<UncheckedExtrinsic> {
		let nonce = System::account_nonce(who);
		let (call, (address, sig, extra)) =
			<Runtime as CreateSignedTransaction<RuntimeCall>>::create_transaction::<
				pallet_execution_unit::crypto::TestAuthId,
			>(transfer(), public.into(), who.clone(), nonce)?;
		Some(UncheckedExtrinsic::new_signed(call, address, sig, extra))
	}

	fn is_pq(xt: &UncheckedExtrinsic) -> bool {
		matches!(xt.0.0.signature.as_ref().map(|s| &s.1), Some(ExtrinsicSignature::MlDsa65(_)))
	}

	#[test]
	fn ocw_signs_classically_until_bound_then_with_the_nodes_pq_key() {
		if !METADATA_HASH_SET {
			eprintln!("skipped: set RUNTIME_METADATA_HASH at compile time (see above)");
			return;
		}
		let (mut ext, who, public) = ocw_ext();
		ext.execute_with(|| {
			fund(&who);

			// Unbound: classical, and it applies.
			let xt = ocw_tx(public, &who).expect("signed");
			assert!(!is_pq(&xt));
			assert_ok!(Executive::apply_extrinsic(xt).expect("valid"));

			// The node wrote the seed it derives from the keystore entry; the account binds the
			// same key a wallet derives from //Bob.
			node_writes_seed(&who, "//Bob");
			bind(&who, &PqKey::from_seed(pq_seed_from_suri("//Bob").unwrap()));

			// Bound: ML-DSA-65 over the full payload, and it applies.
			let xt = ocw_tx(public, &who).expect("signed");
			assert!(is_pq(&xt));
			assert_ok!(Executive::apply_extrinsic(xt).expect("valid"));
			assert_eq!(Balances::free_balance(AccountId::from([7; 32])), 2 * UNIT);
		});
	}

	#[test]
	fn auto_bind_needs_the_accounts_own_authorization() {
		if !METADATA_HASH_SET {
			eprintln!("skipped: set RUNTIME_METADATA_HASH at compile time (see above)");
			return;
		}
		use pallet_pq_keys::ocw::{auto_bind_key, auto_bind_message};
		let (mut ext, who, _) = ocw_ext();
		let (pool, state) = sp_core::offchain::testing::TestTransactionPoolExt::new();
		ext.register_extension(sp_core::offchain::TransactionPoolExt::new(pool));
		ext.execute_with(|| {
			fund(&who);
			let bob = sr25519::Pair::from_string("//Bob", None).unwrap();
			let auth = |seed_suri: &str| {
				let pk = public_from_seed(&pq_seed_from_suri(seed_suri).unwrap());
				bob.sign(&auto_bind_message(who.as_ref(), &pk)).0.to_vec()
			};
			let run = |block: u64| PqKeys::ocw_auto_bind(block);

			// A seed but no authorization (what the unsafe RPC alone could set up): nothing.
			node_writes_seed(&who, "//Bob");
			run(10);
			assert!(state.read().transactions.is_empty());

			// An authorization by another key: nothing.
			let other = sr25519::Pair::from_string("//Eve", None).unwrap();
			let pk = public_from_seed(&pq_seed_from_suri("//Bob").unwrap());
			let forged = other.sign(&auto_bind_message(who.as_ref(), &pk)).0;
			sp_io::offchain::local_storage_set(StorageKind::PERSISTENT, &auto_bind_key(who.as_ref()), &forged);
			run(20);
			assert!(state.read().transactions.is_empty());

			// The account's authorization for another PQ key than the stored seed's: nothing.
			sp_io::offchain::local_storage_set(StorageKind::PERSISTENT, &auto_bind_key(who.as_ref()), &auth("//Charlie"));
			run(30);
			assert!(state.read().transactions.is_empty());

			// The account's own authorization for its seed: the bind is submitted.
			sp_io::offchain::local_storage_set(StorageKind::PERSISTENT, &auto_bind_key(who.as_ref()), &auth("//Bob"));
			run(40);
			assert_eq!(state.read().transactions.len(), 1);
		});
	}

	#[test]
	fn ocw_refuses_to_sign_for_a_bound_account_without_the_matching_pq_key() {
		if !METADATA_HASH_SET {
			eprintln!("skipped: set RUNTIME_METADATA_HASH at compile time (see above)");
			return;
		}
		let (mut ext, who, public) = ocw_ext();
		ext.execute_with(|| {
			fund(&who);
			bind(&who, &PqKey::from_seed(pq_seed_from_suri("//Bob").unwrap()));

			// No seed: a classical signature would be rejected, so nothing is produced.
			assert!(ocw_tx(public, &who).is_none());

			// A seed for another key (the account was bound from elsewhere): still nothing.
			node_writes_seed(&who, "//Charlie");
			assert!(ocw_tx(public, &who).is_none());

			// The right seed: signs.
			node_writes_seed(&who, "//Bob");
			assert!(ocw_tx(public, &who).map_or(false, |xt| is_pq(&xt)));
		});
	}

	#[test]
	fn node_and_wallet_derive_the_same_pq_key() {
		let seed = pq_seed_from_suri("//Bob").unwrap();
		assert_eq!(public_from_seed(&seed).to_vec(), PqKey::from_seed(seed).1);
	}
}


/// Phase 6: the ML-DSA-65 verify precompile is live at 0x…0827 and charges the
/// measured verify cost at this runtime's gas price for weight.
#[test]
fn mldsa65_precompile_is_registered_and_priced() {
	use pallet_evm::{GasWeightMapping, IsPrecompileResult, PrecompileSet};
	use pallet_evm_precompile_verify_mldsa65_signature::{ref_time_per_gas, verify_gas, MlDsa65PrecompileCall};
	use precompile_utils::testing::PrecompileTesterExt;
	sp_io::TestExternalities::default().execute_with(|| {
		let set = precompiles::HipiusPrecompiles::<Runtime>::new();
		let at = |n: u64| set.is_precompile(sp_core::H160::from_low_u64_be(n), u64::MAX);
		assert!(matches!(at(2087), IsPrecompileResult::Answer { is_precompile: true, .. }));
		assert!(matches!(at(2088), IsPrecompileResult::Answer { is_precompile: false, .. }));

		// Whatever the gas-to-weight mapping, the gas charged is worth at least the verify's
		// weight, so EVM verifies can't run uncounted.
		// (Gas on top of other gas: the mapping's slope, not counting any fixed base.)
		let mapping = |gas: u64| <Runtime as pallet_evm::Config>::GasWeightMapping::gas_to_weight(gas, true).ref_time();
		let weight_of = |gas: u64| mapping(2 * gas) - mapping(gas);
		for len in [0usize, 5_604, 200_000] {
			let ps = pallet_pq_keys::VERIFY_BASE_PS + pallet_pq_keys::VERIFY_PER_BYTE_PS * len as u64;
			assert!(weight_of(verify_gas::<Runtime>(len)) >= ps, "{len} bytes");
		}
		let block_gas = frontier_evm::BlockGasLimit::get().low_u64();
		if ref_time_per_gas::<Runtime>() == hippius_primitives::evm::WEIGHT_PER_GAS {
			// With #103's mapping: 913 µs (benchmarked decode + verify) / 25,000 ps per gas,
			// and a worst-case verify still fits many times in a block's EVM gas.
			assert_eq!(verify_gas::<Runtime>(0), 36_520);
			assert!(verify_gas::<Runtime>(200_000) < block_gas / 100);
		} else {
			// Without it (1 gas = 1 ps), a verify costs more gas than a block has.
			assert!(verify_gas::<Runtime>(0) > block_gas);
		}

		// End to end through the runtime's precompile set.
		let key = PqKey::new(1);
		let (msg, ctx) = (b"pay 10 to bob".to_vec(), b"my-dapp/v1".to_vec());
		let call = |sig: Vec<u8>| -> Vec<u8> {
			MlDsa65PrecompileCall::<Runtime>::verify {
				public_key: key.1.clone().into(),
				signature: sig.into(),
				message: msg.clone().into(),
				context: ctx.clone().into(),
			}
			.into()
		};
		let (from, to) = (sp_core::H160::from_low_u64_be(1), sp_core::H160::from_low_u64_be(2087));
		let good = call(key.sign(&msg, &ctx));
		let cost = verify_gas::<Runtime>(good.len());
		set.prepare_test(from, to, good).with_target_gas(Some(cost)).expect_cost(cost).execute_returns(true);
		let bad = call(PqKey::new(2).sign(&msg, &ctx));
		set.prepare_test(from, to, bad.clone()).with_target_gas(Some(cost)).execute_returns(false);
		set.prepare_test(from, to, bad)
			.with_target_gas(Some(cost - 1))
			.execute_error(fp_evm::ExitError::OutOfGas);
	});
}

#[test]
fn only_the_extrinsic_signer_can_bind_itself() {
	ext().execute_with(|| {
		// A bound account whose Any proxy is a keyless or classically controlled account.
		let real = account(40);
		let delegate = account(41);
		let controller = account(42);
		for who in [&real, &delegate, &controller] {
			let _ = Balances::make_free_balance_be(who, 10 * PqBindDeposit::get());
		}
		// `controller` (classical key) controls `delegate` through a proxy, like a pure proxy.
		assert_ok!(Proxy::add_proxy(RuntimeOrigin::signed(delegate.clone()), MultiAddress::Id(controller.clone()), ProxyType::Any, 0));
		let key = PqKey::new(7);
		let proof = key.sign(&PqKeys::bind_message(&delegate), pallet_pq_keys::BIND_CONTEXT);
		let bind_call = RuntimeCall::PqKeys(pallet_pq_keys::Call::bind_pq_key {
			public: key.1.clone().try_into().unwrap(),
			proof: proof.try_into().unwrap(),
		});

		// Through the proxy, the bind is refused: `controller` signed, not `delegate`.
		signs(&controller);
		assert_ok!(Proxy::proxy(
			RuntimeOrigin::signed(controller.clone()),
			MultiAddress::Id(delegate.clone()),
			None,
			Box::new(bind_call.clone()),
		));
		System::assert_last_event(
			pallet_proxy::Event::ProxyExecuted {
				result: Err(pallet_pq_keys::Error::<Runtime>::NotDirectSigner.into()),
			}
			.into(),
		);
		assert!(!PqKeys::is_bound(&delegate));
		// With no signer recorded (EVM dispatch, unsigned), too.
		pallet_pq_keys::ExtrinsicSigner::<Runtime>::kill();
		assert_noop!(
			bind_call.clone().dispatch(RuntimeOrigin::signed(delegate.clone())),
			pallet_pq_keys::Error::<Runtime>::NotDirectSigner
		);

		// Through a real extrinsic it works, and the signer isn't left behind.
		let xt = signed_xt(&delegate, bind_call, 0, By::Sr(&sr25519::Pair::from_seed(&[41; 32])));
		assert_ok!(Executive::apply_extrinsic(xt).expect("valid"));
		assert!(PqKeys::is_bound(&delegate));
		assert_eq!(pallet_pq_keys::ExtrinsicSigner::<Runtime>::get(), None);
	});
}

#[test]
fn the_freeze_also_stops_ethereum_transactions() {
	// EIP-155's example: a valid legacy transaction signed with secp256k1.
	let raw = hex_literal::hex!("f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008025a028ef61340bd939bc2195fe537567866003e1a15d3c71ff63e1590620aa636276a067cbe9d8997f761aecb703304b3800ccf555c9f3dc64214b297fb1966a3b6d83");
	let transaction = <ethereum::TransactionV2 as ethereum::EnvelopedDecodable>::decode(&raw).unwrap();
	let xt = || UncheckedExtrinsic::new_unsigned(RuntimeCall::Ethereum(pallet_ethereum::Call::transact { transaction: transaction.clone() }));
	ext().execute_with(|| {
		let ctx = frame_system::ChainContext::<Runtime>::default();
		assert!(xt().check(&ctx).is_ok());
		pallet_pq_keys::ClassicalFrozen::<Runtime>::put(true);
		assert_eq!(xt().check(&ctx).err(), Some(sp_runtime::transaction_validity::InvalidTransaction::BadProof.into()));
	});
}

#[test]
fn offchain_transactions_expire_before_the_next_report() {
	use frame_support::traits::Get;
	let shortest = [
		<<Runtime as pallet_bittensor::Config>::BittensorCallSubmission as Get<u32>>::get(),
		<<Runtime as pallet_execution_unit::Config>::BlockCheckInterval as Get<u32>>::get(),
	]
	.into_iter()
	.min()
	.unwrap() as u64;
	assert!(crate::OCW_TX_MORTALITY < shortest);
	// A valid mortal era: a power of two from 4 up to BlockHashCount.
	assert!(crate::OCW_TX_MORTALITY.is_power_of_two() && crate::OCW_TX_MORTALITY >= 4);
	assert!(crate::OCW_TX_MORTALITY <= BlockHashCount::get() as u64);
}

// --- Sealed (keyless) accounts ---

fn remark() -> RuntimeCall {
	RuntimeCall::System(frame_system::Call::remark { remark: vec![1] })
}

/// Applies `call` signed classically by `pair` with its next nonce.
fn apply_by(pair: &sr25519::Pair, call: RuntimeCall) -> sp_runtime::ApplyExtrinsicResult {
	let who = AccountId::from(pair.public());
	let xt = signed_xt(&who, call, System::account_nonce(&who), By::Sr(pair));
	Executive::apply_extrinsic(xt)
}

fn sealed(who: &AccountId) -> bool {
	PqKeys::is_sealed(who)
}

#[test]
fn root_seals_keyless_accounts_so_nothing_can_sign_or_bind_for_them() {
	ext().execute_with(|| {
		let (pair, who) = alice();
		fund(&who);
		let list = || frame_support::BoundedVec::try_from(vec![who.clone()]).unwrap();

		assert_noop!(PqKeys::seal_accounts(RuntimeOrigin::signed(who.clone()), list()), sp_runtime::DispatchError::BadOrigin);
		assert_ok!(PqKeys::seal_accounts(RuntimeOrigin::root(), list()));
		System::assert_last_event(pallet_pq_keys::Event::AccountSealed { who: who.clone() }.into());

		// No classical signature, no bind (own or root's).
		assert!(!signs_as(&who, By::Sr(&pair)));
		let (pk, proof) = proof_for(&who, &PqKey::new(1), ProofOf::Bind);
		signs(&who);
		assert_noop!(PqKeys::bind_pq_key(RuntimeOrigin::signed(who.clone()), pk, proof), pallet_pq_keys::Error::<Runtime>::Sealed);
		let (pk, proof) = proof_for(&who, &PqKey::new(1), ProofOf::ForceSet);
		assert_noop!(
			PqKeys::force_set_pq_key(RuntimeOrigin::root(), who.clone(), pk, proof),
			pallet_pq_keys::Error::<Runtime>::Sealed
		);

		// Root can undo a mistake.
		assert_noop!(PqKeys::unseal_accounts(RuntimeOrigin::signed(who.clone()), list()), sp_runtime::DispatchError::BadOrigin);
		assert_ok!(PqKeys::unseal_accounts(RuntimeOrigin::root(), list()));
		assert!(signs_as(&who, By::Sr(&pair)));
	});
}

#[test]
fn a_bound_account_that_gets_sealed_cannot_sign_with_pq_either() {
	ext().execute_with(|| {
		let (_, who) = alice();
		let key = PqKey::new(2);
		bind(&who, &key);
		assert!(signs_as(&who, By::Pq(&key)));
		assert!(PqKeys::seal(&who));
		assert!(!signs_as(&who, By::Pq(&key)));
	});
}

#[test]
fn pure_proxies_are_sealed_when_created_and_still_work_through_the_proxy() {
	ext().execute_with(|| {
		let (_, who) = alice();
		fund(&who);
		assert_ok!(Proxy::create_pure(RuntimeOrigin::signed(who.clone()), ProxyType::Any, 0, 0));
		let pure = Proxy::pure_account(&who, &ProxyType::Any, 0, None);
		assert!(sealed(&pure));
		assert!(!PqKeys::classical_allowed(&pure));

		fund(&pure);
		assert_ok!(proxied_transfer(&who, &pure));
	});
}

#[test]
fn multisig_and_derivative_accounts_are_sealed_on_first_use() {
	ext().execute_with(|| {
		let (alice_pair, alice) = alice();
		fund(&alice);
		let bob = account(2);
		let multi = |a: &AccountId, b: &AccountId, t: u16| {
			let mut all = vec![a.clone(), b.clone()];
			all.sort();
			Multisig::multi_account_id(&all, t)
		};

		// A 1-of-2 multisig call, signed directly.
		let call = RuntimeCall::Multisig(pallet_multisig::Call::as_multi_threshold_1 {
			other_signatories: vec![bob.clone()],
			call: Box::new(remark()),
		});
		assert!(!sealed(&multi(&alice, &bob, 1)));
		assert_ok!(apply_by(&alice_pair, call).unwrap());
		assert!(sealed(&multi(&alice, &bob, 1)));

		// A derivative account, inside a batch.
		let call = RuntimeCall::Utility(pallet_utility::Call::batch {
			calls: vec![RuntimeCall::Utility(pallet_utility::Call::as_derivative { index: 3, call: Box::new(remark()) })],
		});
		assert_ok!(apply_by(&alice_pair, call).unwrap());
		assert!(sealed(&Utility::derivative_account_id(alice.clone(), 3)));

		// A 2-of-2 multisig started for `carol` through a proxy: the multisig of `carol`, not
		// of the proxy, is sealed.
		let carol = account(3);
		add_proxy(&carol, &alice);
		let call = RuntimeCall::Proxy(pallet_proxy::Call::proxy {
			real: MultiAddress::Id(carol.clone()),
			force_proxy_type: None,
			call: Box::new(RuntimeCall::Multisig(pallet_multisig::Call::approve_as_multi {
				threshold: 2,
				other_signatories: vec![bob.clone()],
				maybe_timepoint: None,
				call_hash: [0; 32],
				max_weight: Weight::zero(),
			})),
		});
		assert_ok!(apply_by(&alice_pair, call).unwrap());
		assert!(sealed(&multi(&carol, &bob, 2)));
		assert!(!sealed(&multi(&alice, &bob, 2)));

		// Signers themselves are never sealed.
		assert!(!sealed(&alice) && !sealed(&carol));
	});
}

#[test]
fn one_extrinsic_seals_a_bounded_number_of_accounts() {
	ext().execute_with(|| {
		let (alice_pair, alice) = alice();
		fund(&alice);
		let n = crate::keyless::MAX_SEALS_PER_EXTRINSIC as u16 + 3;
		let calls = (0..n)
			.map(|i| RuntimeCall::Utility(pallet_utility::Call::as_derivative { index: i, call: Box::new(remark()) }))
			.collect();
		assert_ok!(apply_by(&alice_pair, RuntimeCall::Utility(pallet_utility::Call::batch { calls })).unwrap());
		let count = (0..n).filter(|i| sealed(&Utility::derivative_account_id(alice.clone(), *i))).count();
		assert_eq!(count, crate::keyless::MAX_SEALS_PER_EXTRINSIC);
	});
}

#[test]
fn an_evm_address_seals_its_mapped_account_on_its_first_transaction() {
	use pallet_evm::AddressMapping;
	ext().execute_with(|| {
		let pair = sp_core::ecdsa::Pair::from_seed(&[0x42; 32]);
		pallet_evm_chain_id::ChainId::<Runtime>::put(3799);
		let chain_id = <Runtime as pallet_evm::Config>::ChainId::get();
		let (gas_price, _) = <Runtime as pallet_evm::Config>::FeeCalculator::min_gas_price();
		let message = ethereum::LegacyTransactionMessage {
			nonce: 0.into(),
			gas_price: gas_price * 2,
			gas_limit: 21_000.into(),
			action: ethereum::TransactionAction::Call(sp_core::H160::repeat_byte(0x35)),
			value: 0.into(),
			input: vec![],
			chain_id: Some(chain_id),
		};
		let hash = message.hash().0;
		let rs = pair.sign_prehashed(&hash).0;
		let public = sp_io::crypto::secp256k1_ecdsa_recover(&rs, &hash).ok().unwrap();
		let source = sp_core::H160::from_slice(&sp_io::hashing::keccak_256(&public)[12..]);
		let mapped = <Runtime as pallet_evm::Config>::AddressMapping::into_account_id(source);
		let _ = Balances::make_free_balance_be(&mapped, 1_000_000 * UNIT);
		let signature = ethereum::TransactionSignature::new(
			rs[64] as u64 + chain_id * 2 + 35,
			sp_core::H256::from_slice(&rs[..32]),
			sp_core::H256::from_slice(&rs[32..64]),
		)
		.unwrap();
		let transaction = ethereum::TransactionV2::Legacy(ethereum::LegacyTransaction {
			nonce: message.nonce,
			gas_price: message.gas_price,
			gas_limit: message.gas_limit,
			action: message.action,
			value: message.value,
			input: message.input,
			signature,
		});
		let xt = UncheckedExtrinsic::new_unsigned(RuntimeCall::Ethereum(pallet_ethereum::Call::transact { transaction }));

		assert!(!sealed(&mapped));
		assert_ok!(Executive::apply_extrinsic(xt).expect("valid transaction"));
		assert!(sealed(&mapped));
	});
}
