//! Who may set keys, usernames and profiles in pallet-account-profile, against the real runtime
//! (the pallet's own mock no longer compiles).

use crate::*;
use parity_scale_codec::Encode;
use frame_support::{assert_noop, assert_ok, dispatch::Pays};
use pallet_account_profile::{AccountProfileChallenge, Error, MAX_ENCRYPTION_KEY_LEN};
use pallet_registration::{ColdkeyNodeInfoLite, NodeType, Status};
use sp_core::{crypto::Ss58Codec, ed25519, Pair, H256};
use sp_runtime::BuildStorage;

type Profile = pallet_account_profile::Pallet<Runtime>;

fn ext() -> sp_io::TestExternalities {
	let mut ext: sp_io::TestExternalities =
		frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap().into();
	ext.execute_with(|| System::set_block_number(1));
	ext
}

fn acc(b: u8) -> AccountId {
	AccountId::from([b; 32])
}

fn trusted() -> AccountId {
	AccountId::from_ss58check(pallet_utils::TRUSTED_VALIDATORS[0]).unwrap()
}

fn register(owner: &AccountId, node_type: NodeType) {
	let node_id = owner.encode();
	pallet_registration::ColdkeyNodeRegistrationV2::<Runtime>::insert(
		&node_id,
		Some(ColdkeyNodeInfoLite {
			node_id: node_id.clone(),
			node_type,
			status: Status::Online,
			registered_at: 1,
			owner: owner.clone(),
		}),
	);
	pallet_registration::OwnerToNode::<Runtime>::insert(owner, vec![node_id]);
}

fn signed(who: &AccountId) -> RuntimeOrigin {
	RuntimeOrigin::signed(who.clone())
}

#[test]
fn an_untrusted_validator_cannot_set_anything_for_another_account() {
	ext().execute_with(|| {
		let v = acc(7);
		register(&v, NodeType::Validator);
		let victim = acc(9);
		let err = || Error::<Runtime>::NotAuthorized;
		assert_noop!(
			Profile::force_update_account_profile(signed(&v), victim.clone(), b"n".to_vec(), b"k".to_vec()),
			err()
		);
		assert_noop!(Profile::set_data_public_key(signed(&v), victim.clone(), b"ab".to_vec()), err());
		assert_noop!(Profile::set_message_public_key(signed(&v), victim.clone(), b"ab".to_vec()), err());
		assert_noop!(Profile::set_username(signed(&v), victim, b"alice".to_vec()), err());
	});
}

#[test]
fn a_trusted_validator_can_and_pays_nothing() {
	ext().execute_with(|| {
		let v = trusted();
		register(&v, NodeType::Validator);
		let user = acc(9);
		let post = Profile::force_update_account_profile(
			signed(&v),
			user.clone(),
			b"aa".to_vec(),
			b"bb".to_vec(),
		)
		.unwrap();
		assert_eq!(post.pays_fee, Pays::No);
		assert_eq!(Profile::account_profiles(&user).unwrap().encryption_key, b"bb".to_vec());
		assert_ok!(Profile::set_data_public_key(signed(&v), user.clone(), b"0xab".to_vec()));
		assert_eq!(Profile::get_data_public_key(&user), Some(b"ab".to_vec()));
		assert_ok!(Profile::set_message_public_key(signed(&v), user.clone(), b"cd".to_vec()));
		assert_ok!(Profile::set_username(signed(&v), user.clone(), b"Alice".to_vec()));
		assert_eq!(Profile::get_account_id_by_username(b"alice".to_vec()), Some(user));
	});
}

#[test]
fn a_trusted_account_without_a_validator_node_cannot() {
	ext().execute_with(|| {
		let v = trusted();
		assert_noop!(
			Profile::set_data_public_key(signed(&v), acc(9), b"ab".to_vec()),
			Error::<Runtime>::NodeNotRegistered
		);
		register(&v, NodeType::StorageMiner);
		assert_noop!(
			Profile::set_data_public_key(signed(&v), acc(9), b"ab".to_vec()),
			Error::<Runtime>::InvalidNodeType
		);
	});
}

#[test]
fn root_can() {
	ext().execute_with(|| {
		let user = acc(9);
		assert_ok!(Profile::force_update_account_profile(
			RuntimeOrigin::root(),
			user.clone(),
			b"aa".to_vec(),
			b"bb".to_vec()
		));
		assert_ok!(Profile::set_data_public_key(RuntimeOrigin::root(), user.clone(), b"ab".to_vec()));
		assert_ok!(Profile::set_message_public_key(RuntimeOrigin::root(), user.clone(), b"ab".to_vec()));
		assert_ok!(Profile::set_username(RuntimeOrigin::root(), user, b"bob".to_vec()));
	});
}

#[test]
fn encryption_keys_are_capped() {
	ext().execute_with(|| {
		let user = acc(9);
		let root = || RuntimeOrigin::root();
		let max = vec![b'a'; MAX_ENCRYPTION_KEY_LEN];
		let over = vec![b'a'; MAX_ENCRYPTION_KEY_LEN + 1];
		assert_ok!(Profile::force_update_account_profile(root(), user.clone(), b"n".to_vec(), max.clone()));
		assert_ok!(Profile::set_data_public_key(root(), user.clone(), max.clone()));
		assert_ok!(Profile::set_message_public_key(root(), user.clone(), max));
		let err = || Error::<Runtime>::InvalidEncryptionKeyLength;
		assert_noop!(Profile::force_update_account_profile(root(), user.clone(), b"n".to_vec(), over.clone()), err());
		assert_noop!(Profile::force_update_account_profile(root(), user.clone(), b"n".to_vec(), vec![]), err());
		assert_noop!(Profile::set_data_public_key(root(), user.clone(), over.clone()), err());
		assert_noop!(Profile::set_message_public_key(root(), user.clone(), over), err());
		assert_noop!(
			Profile::force_update_account_profile(root(), user, vec![b'a'; 257], b"k".to_vec()),
			Error::<Runtime>::InvalidNodeIdLength
		);
	});
}

/// Builds a signed `set_account_profile` for `who`; returns (challenge, signature, node pubkey).
fn profile_challenge(who: &AccountId, node: &ed25519::Pair) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
	let pk = node.public().0.to_vec();
	let ch = AccountProfileChallenge::<AccountId, BlockNumber> {
		domain: *b"HIPPIUS::PROFILE::v1\0\0\0\0",
		account: who.clone(),
		expires_at: 100,
		genesis_hash: System::block_hash(0).into(),
		node_id_hash: H256::from(sp_io::hashing::blake2_256(&pk)),
	};
	let bytes = ch.encode();
	let sig = node.sign(&bytes).0.to_vec();
	(bytes, sig, pk)
}

#[test]
fn set_account_profile_stores_only_the_signed_node_id() {
	ext().execute_with(|| {
		let user = acc(9);
		register(&user, NodeType::StorageMiner);
		let node = ed25519::Pair::from_seed(&[3u8; 32]);
		let (ch, sig, pk) = profile_challenge(&user, &node);
		let node_hex = hex::encode(&pk).into_bytes();

		// A node id other than the one the signature covers is refused.
		let other = hex::encode([1u8; 32]).into_bytes();
		assert_noop!(
			Profile::set_account_profile(
				signed(&user),
				other,
				b"bb".to_vec(),
				ch.clone(),
				sig.clone(),
				pk.clone(),
				node_hex.clone()
			),
			Error::<Runtime>::NodeIdMismatch
		);

		// The way hermes calls it: node_id == node_id_hex.
		assert_ok!(Profile::set_account_profile(
			signed(&user),
			node_hex.clone(),
			b"bb".to_vec(),
			ch,
			sig,
			pk,
			node_hex.clone()
		));
		assert_eq!(Profile::account_profiles(&user).unwrap().node_id, node_hex);
	});
}

#[test]
fn set_account_profile_accepts_a_raw_node_id() {
	ext().execute_with(|| {
		let user = acc(9);
		register(&user, NodeType::StorageMiner);
		let node = ed25519::Pair::from_seed(&[3u8; 32]);
		let (ch, sig, pk) = profile_challenge(&user, &node);
		let node_hex = hex::encode(&pk).into_bytes();
		assert_ok!(Profile::set_account_profile(
			signed(&user),
			pk.clone(),
			b"bb".to_vec(),
			ch,
			sig,
			pk.clone(),
			node_hex
		));
		assert_eq!(Profile::account_profiles(&user).unwrap().node_id, pk);
	});
}

fn add_proxy(real: &AccountId, delegate: &AccountId, proxy_type: ProxyType, delay: BlockNumber) {
	pallet_proxy::Proxies::<Runtime>::mutate(real, |(defs, _)| {
		defs.try_push(pallet_proxy::ProxyDefinition {
			delegate: delegate.clone(),
			proxy_type,
			delay,
		})
		.unwrap()
	});
}

#[test]
fn only_an_unrestricted_immediate_proxy_acts_for_a_trusted_validator() {
	ext().execute_with(|| {
		let v = trusted();
		register(&v, NodeType::Validator);
		let (any, filtered, delayed) = (acc(20), acc(21), acc(22));
		add_proxy(&v, &any, ProxyType::Any, 0);
		add_proxy(&v, &filtered, ProxyType::NonTransfer, 0);
		add_proxy(&v, &delayed, ProxyType::Any, 10);
		let user = acc(9);

		for p in [&filtered, &delayed] {
			assert_noop!(
				Profile::set_data_public_key(signed(p), user.clone(), b"ab".to_vec()),
				Error::<Runtime>::NotAuthorized
			);
		}
		assert_ok!(Profile::set_data_public_key(signed(&any), user.clone(), b"ab".to_vec()));

		// Another validator naming the same delegate in its own proxy list doesn't take it over.
		let other = acc(30);
		register(&other, NodeType::Validator);
		add_proxy(&other, &any, ProxyType::Any, 0);
		assert_ok!(Profile::set_message_public_key(signed(&any), user.clone(), b"ab".to_vec()));
		// Nor does that make the other validator's proxies admins.
		let theirs = acc(31);
		add_proxy(&other, &theirs, ProxyType::Any, 0);
		assert_noop!(
			Profile::set_message_public_key(signed(&theirs), user, b"cd".to_vec()),
			Error::<Runtime>::NotAuthorized
		);
	});
}

#[test]
fn a_validator_can_still_name_itself() {
	ext().execute_with(|| {
		let v = acc(7);
		register(&v, NodeType::Validator);
		assert_ok!(Profile::set_username(signed(&v), v.clone(), b"val7".to_vec()));
		// But not as a storage miner.
		let m = acc(8);
		register(&m, NodeType::StorageMiner);
		assert_noop!(
			Profile::set_username(signed(&m), m.clone(), b"m8".to_vec()),
			Error::<Runtime>::InvalidNodeType
		);
	});
}

#[test]
fn set_account_profile_caps_the_key() {
	ext().execute_with(|| {
		let user = acc(9);
		register(&user, NodeType::StorageMiner);
		let node = ed25519::Pair::from_seed(&[3u8; 32]);
		let (ch, sig, pk) = profile_challenge(&user, &node);
		let node_hex = hex::encode(&pk).into_bytes();
		assert_noop!(
			Profile::set_account_profile(
				signed(&user),
				node_hex.clone(),
				vec![b'a'; MAX_ENCRYPTION_KEY_LEN + 1],
				ch,
				sig,
				pk,
				node_hex
			),
			Error::<Runtime>::InvalidEncryptionKeyLength
		);
	});
}
