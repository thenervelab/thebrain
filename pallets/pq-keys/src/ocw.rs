//! Post-quantum signing for offchain-worker transactions (Phase 5).
//!
//! Nodes' offchain workers sign transactions with the account keys in the node's keystore
//! (key type `hips`): execution-unit reports, metagraph, rankings and others. Once such an
//! account binds an ML-DSA-65 key, the chain rejects those classical signatures, so the node must
//! sign with the account's PQ key instead.
//!
//! How the node gets the PQ key, with no new key to manage: it derives it from each keystore
//! account's secret URI exactly as wallets do ([`pq_seed_from_suri`], WALLET-SPEC.md). The seed
//! goes into the node's offchain storage (PERSISTENT kind: node-local, never on chain) only
//! wrapped ([`node_seed_entry`]): the unsafe `offchain_localStorageGet` RPC can read that
//! storage, so it holds the seed XOR a pad that only a keystore key (type `hipq`, derived from
//! the seed) can produce, and no RPC can read keystore secrets or sign with them. The entry names
//! that key only by a hash of its public key. The pad is a (deterministic) Ed25519 signature: its
//! nonce comes from the secret key's hash prefix, not from the scalar, so even someone who could
//! recover the scalar from the public key (a broken curve) could not rebuild it. The runtime's
//! `create_transaction` unwraps it when the signer is bound ([`Pallet::ocw_signature`]).
//!
//! With `--pq-auto-bind`, the node also binds each unbound keystore account it holds a seed for
//! ([`Pallet::ocw_auto_bind`]), so operators don't have to do anything. The node authorizes each
//! such bind with the account's own sr25519 signature ([`AUTO_BIND_PREFIX`]).

use crate::{Config, Pallet, PqKeyOf, PqSignature, BIND_CONTEXT, TX_CONTEXT};
use codec::{Decode, Encode};
use fips204::ml_dsa_65::{KG, PK_LEN, SIG_LEN};
use fips204::traits::{KeyGen, SerDes, Signer as _};
use frame_system::offchain::{AppCrypto, SendSignedTransaction, Signer};
use frame_support::traits::Get;
use sp_core::offchain::StorageKind;
use sp_runtime::{
	traits::{IdentifyAccount, Saturating},
	RuntimeAppPublic, SaturatedConversion,
};
use sp_std::vec::Vec;

/// Offchain-storage key prefix (PERSISTENT) of an account's PQ seed: prefix ‖ account (32 bytes).
pub const SEED_PREFIX: &[u8] = b"hippius/pq/ocw-seed/";
/// Unused since auto-bind is authorized per account ([`auto_bind_key`]); nodes remove it.
pub const LEGACY_AUTO_BIND_KEY: &[u8] = b"hippius/pq/ocw-auto-bind";
/// Offchain-storage key (PERSISTENT) of an account's auto-bind authorization: prefix ‖ account.
/// The value is the account's own sr25519 signature over [`auto_bind_message`], written by the
/// node with `--pq-auto-bind`. Offchain storage can be written through the unsafe RPC, and keys
/// can be inserted through it, but only the account's key can sign this, so neither can make the
/// node bind an account, or bind it to a key the account's owner didn't derive.
pub const AUTO_BIND_PREFIX: &[u8] = b"hippius/pq/ocw-auto-bind/";

pub fn auto_bind_key(account: &[u8]) -> Vec<u8> {
	[AUTO_BIND_PREFIX, account].concat()
}

/// What an account signs (sr25519) to let this node bind it to `pq_public`.
pub fn auto_bind_message(account: &[u8], pq_public: &[u8]) -> Vec<u8> {
	[b"hippius/pq/auto-bind/v1".as_slice(), account, pq_public].concat()
}

/// Whether `auth` is `account`'s sr25519 signature authorizing the bind of `seed`'s key.
pub fn auto_bind_authorized(account: &[u8], seed: &[u8; 32], auth: &[u8]) -> bool {
	let (Ok(signature), Ok(public)) = (<[u8; 64]>::try_from(auth), <[u8; 32]>::try_from(account)) else {
		return false;
	};
	sp_io::crypto::sr25519_verify(
		&sp_core::sr25519::Signature::from_raw(signature),
		&auto_bind_message(account, &public_from_seed(seed)),
		&sp_core::sr25519::Public::from_raw(public),
	)
}
/// Block number of the last bind this node submitted for an account: prefix ‖ account.
pub const BIND_SENT_PREFIX: &[u8] = b"hippius/pq/ocw-bind-sent/";
/// Auto-bind runs once every this many blocks, and waits this long before resubmitting.
pub const AUTO_BIND_INTERVAL: u32 = 10;
pub const AUTO_BIND_RETRY: u32 = 100;
/// How often (blocks) the node checks it can still sign for its bound keystore accounts.
pub const KEY_CHECK_INTERVAL: u32 = 600;

pub fn seed_key(account: &[u8]) -> Vec<u8> {
	[SEED_PREFIX, account].concat()
}

/// Key type of the node's seed-wrapping key (ed25519), kept in the node keystore.
pub const WRAP_KEY_TYPE: sp_core::crypto::KeyTypeId = sp_core::crypto::KeyTypeId(*b"hipq");
/// Stored seed: blake2-256 of the wrapping key's public key (32 bytes) ‖ seed XOR pad (32 bytes).
/// Only the hash: the public key itself stays in the keystore (as the key file's name).
const WRAPPED_LEN: usize = 32 + 32;

/// How a stored seed names its wrapping key.
pub fn wrap_key_tag(public: &sp_core::ed25519::Public) -> [u8; 32] {
	sp_io::hashing::blake2_256(public.as_ref())
}

/// What the wrapping key signs for `account`. Ed25519 signing is deterministic (RFC 8032), so
/// the signature, hashed, is a fixed pad only the keystore key can reproduce: its nonce comes
/// from SHA-512(secret)'s second half, which the public key doesn't determine.
pub fn wrap_message(account: &[u8]) -> [u8; 32] {
	sp_io::hashing::blake2_256(&[b"hippius/pq/seed-wrap/v2".as_slice(), account].concat())
}

fn xor_pad(signature: &[u8], data: &[u8; 32]) -> [u8; 32] {
	let pad = sp_io::hashing::blake2_256(signature);
	core::array::from_fn(|i| data[i] ^ pad[i])
}

/// What the node writes for `account`'s PQ `seed`: the wrapping key's secret URI (for the
/// keystore, type [`WRAP_KEY_TYPE`]) and public key, and the offchain-storage value.
#[cfg(feature = "std")]
pub struct NodeSeedEntry {
	pub wrap_suri: String,
	pub wrap_public: sp_core::ed25519::Public,
	pub value: Vec<u8>,
}

#[cfg(feature = "std")]
pub fn node_seed_entry(seed: &[u8; 32], account: &[u8]) -> NodeSeedEntry {
	use sp_core::{ed25519, Pair as _};
	let secret = sp_io::hashing::blake2_256(&[b"hippius/pq/seed-wrap-key/v2".as_slice(), seed].concat());
	let pair = ed25519::Pair::from_seed(&secret);
	let signature = pair.sign(&wrap_message(account));
	let mut value = wrap_key_tag(&pair.public()).to_vec();
	value.extend_from_slice(&xor_pad(signature.as_ref(), seed));
	NodeSeedEntry { wrap_suri: format!("0x{}", hex::encode(secret)), wrap_public: pair.public(), value }
}

/// The ML-DSA-65 public key for a key-generation seed (FIPS 204 KeyGen_internal).
pub fn public_from_seed(seed: &[u8; 32]) -> [u8; PK_LEN] {
	KG::keygen_from_seed(seed).0.into_bytes()
}

/// Signs `msg` with the key for `seed`. `rnd` is the FIPS 204 per-signature randomness.
pub fn sign_with_seed(seed: &[u8; 32], msg: &[u8], ctx: &[u8], rnd: &[u8; 32]) -> Option<[u8; SIG_LEN]> {
	KG::keygen_from_seed(seed).1.try_sign_with_seed(rnd, msg, ctx).ok()
}

/// Domain of the PQ key-generation seed (v2).
pub const KEYGEN_CONTEXT: &[u8] = b"hippius/pq/keygen/v2";
/// PBKDF2 salt prefix of the PQ root (v2).
pub const PQ_ROOT_SALT: &[u8] = b"hippius-pq-root-v2";

/// The ML-DSA-65 key-generation seed for a secret URI, as wallets derive it (WALLET-SPEC.md):
///
/// ```text
/// pq_root = PBKDF2-HMAC-SHA512(entropy, "hippius-pq-root-v2" ‖ u32le(len(password)) ‖ password, 2048)[..32]
/// seed    = blake2b-256("hippius/pq/keygen/v2" ‖ pq_root ‖ (hard ? 1 : 0, chain code) per junction)
/// ```
///
/// `entropy` is the BIP-39 entropy of the phrase, not any account's key: breaking a classical key
/// made from the same mnemonic (an ecdsa one, whose secret is the sr25519 mini-secret) gives
/// nothing towards `pq_root`. Raw hex seeds have no entropy to start from and are refused: those
/// accounts use a random PQ key.
#[cfg(feature = "std")]
pub fn pq_seed_from_suri(suri: &str) -> Result<[u8; 32], &'static str> {
	use sp_core::crypto::{DeriveJunction, ExposeSecret, SecretUri, DEV_PHRASE};
	// `//Alice` means the dev phrase + `//Alice`, as in polkadot.js and sp-core.
	let suri = if suri.starts_with("//") { format!("{DEV_PHRASE}{suri}") } else { suri.to_string() };
	let uri: SecretUri = suri.parse().map_err(|_| "bad secret URI")?;
	let phrase = uri.phrase.expose_secret();
	if phrase.starts_with("0x") {
		return Err("no deterministic PQ key for a raw hex seed: use a random PQ key");
	}
	let password = uri.password.as_ref().map(|p| p.expose_secret().as_str()).unwrap_or("");
	let entropy = bip39::Mnemonic::parse_in(bip39::Language::English, phrase.as_str())
		.map_err(|_| "bad mnemonic")?
		.to_entropy();
	let mut salt = PQ_ROOT_SALT.to_vec();
	salt.extend_from_slice(&(password.len() as u32).to_le_bytes());
	salt.extend_from_slice(password.as_bytes());
	let mut root = [0u8; 64];
	pbkdf2::pbkdf2_hmac::<sha2::Sha512>(&entropy, &salt, 2048, &mut root);
	let mut data = KEYGEN_CONTEXT.to_vec();
	data.extend_from_slice(&root[..32]);
	for j in &uri.junctions {
		let (hard, cc) = match j {
			DeriveJunction::Hard(cc) => (1u8, cc),
			DeriveJunction::Soft(cc) => (0u8, cc),
		};
		data.push(hard);
		data.extend_from_slice(cc);
	}
	Ok(sp_core::hashing::blake2_256(&data))
}

/// How an offchain worker must sign for an account.
pub enum OcwSignature {
	/// Unbound: sign classically, as before.
	Classical,
	/// Bound, and this node holds the matching PQ key.
	MlDsa65(PqSignature),
	/// Bound, but this node has no PQ seed for the account, or not the bound key's seed. Any
	/// transaction it signed would be rejected, so it must not send one.
	CannotSign,
}

impl<T: Config> Pallet<T> {
	/// Offchain workers only: the node-local PQ seed for `who`, if the node wrote one,
	/// unwrapped with the node's keystore key (see [`node_seed_entry`]).
	pub fn local_seed(who: &T::AccountId) -> Option<[u8; 32]> {
		let account = who.encode();
		let value = sp_io::offchain::local_storage_get(StorageKind::PERSISTENT, &seed_key(&account))?;
		if value.len() != WRAPPED_LEN {
			return None;
		}
		let public = sp_io::crypto::ed25519_public_keys(WRAP_KEY_TYPE)
			.into_iter()
			.find(|p| wrap_key_tag(p)[..] == value[..32])?;
		let signature = sp_io::crypto::ed25519_sign(WRAP_KEY_TYPE, &public, &wrap_message(&account))?;
		Some(xor_pad(signature.as_ref(), &value[32..].try_into().ok()?))
	}

	/// Offchain workers only: how to sign a transaction for `who` whose PQ signing payload is
	/// `payload()` (built only when needed).
	pub fn ocw_signature(who: &T::AccountId, payload: impl FnOnce() -> Option<Vec<u8>>) -> OcwSignature {
		let Some(bound) = PqKeyOf::<T>::get(who) else { return OcwSignature::Classical };
		let Some(seed) = Self::local_seed(who) else {
			log::error!(
				target: "pq-keys",
				"{:?} is PQ-bound but this node has no PQ key for it: its offchain transactions can't be signed. \
				 Upgrade the node; it derives the key from the keystore entry's secret URI.",
				who
			);
			return OcwSignature::CannotSign;
		};
		if public_from_seed(&seed)[..] != bound[..] {
			log::error!(target: "pq-keys", "{:?} is bound to a different PQ key than this node's keystore entry derives", who);
			return OcwSignature::CannotSign;
		}
		let rnd = sp_io::offchain::random_seed();
		match payload().and_then(|msg| sign_with_seed(&seed, &msg, TX_CONTEXT, &rnd)) {
			Some(sig) => OcwSignature::MlDsa65(sig.to_vec().try_into().expect("SIG_LEN bytes; qed")),
			None => OcwSignature::CannotSign,
		}
	}

	/// Offchain workers only: binds each unbound keystore account that the node authorized for
	/// auto-bind (`--pq-auto-bind`, see [`AUTO_BIND_PREFIX`]) to the PQ key it holds a seed for.
	/// The bind itself is signed classically (the account is unbound).
	pub fn ocw_auto_bind(now: frame_system::pallet_prelude::BlockNumberFor<T>) {
		let now: u32 = now.saturated_into();
		if now % AUTO_BIND_INTERVAL != 0 {
			return;
		}
		let min_free = T::BindDeposit::get().saturating_mul(2u32.into());
		let mut todo = Vec::new();
		for key in <T::AuthorityId as AppCrypto<T::Public, T::Signature>>::RuntimeAppPublic::all() {
			let generic: <T::AuthorityId as AppCrypto<T::Public, T::Signature>>::GenericPublic = key.into();
			let public: T::Public = generic.into();
			let who = public.clone().into_account();
			if Self::is_bound(&who) {
				if now % KEY_CHECK_INTERVAL == 0 {
					Self::warn_if_cannot_sign(&who);
				}
				continue;
			}
			let account = who.encode();
			let Some(auth) = sp_io::offchain::local_storage_get(StorageKind::PERSISTENT, &auto_bind_key(&account)) else {
				continue;
			};
			let Some(seed) = Self::local_seed(&who) else { continue };
			if !auto_bind_authorized(&account, &seed, &auth) {
				log::warn!(target: "pq-keys", "auto-bind: {:?}'s authorization doesn't match its PQ key; not binding", who);
				continue;
			}
			let sent_key = [BIND_SENT_PREFIX, &account[..]].concat();
			let sent = sp_io::offchain::local_storage_get(StorageKind::PERSISTENT, &sent_key)
				.and_then(|v| u32::decode(&mut &v[..]).ok());
			if sent.map_or(false, |b| now.saturating_sub(b) < AUTO_BIND_RETRY) {
				continue;
			}
			use frame_support::traits::fungible::Inspect;
			if T::Currency::balance(&who) < min_free {
				log::warn!(target: "pq-keys", "auto-bind: {:?} needs at least {:?} free to bind (deposit + fees)", who, min_free);
				continue;
			}
			sp_io::offchain::local_storage_set(StorageKind::PERSISTENT, &sent_key, &now.encode());
			todo.push((public, who, seed));
		}
		// One account at a time, each with the seed checked against its authorization above.
		for (public, who, seed) in todo {
			let rnd = sp_io::offchain::random_seed();
			let Some(proof) = sign_with_seed(&seed, &Self::bind_message(&who), BIND_CONTEXT, &rnd) else {
				log::warn!(target: "pq-keys", "auto-bind: could not sign the bind proof for {:?}", who);
				continue;
			};
			let call = crate::Call::bind_pq_key {
				public: public_from_seed(&seed).to_vec().try_into().expect("PK_LEN bytes; qed"),
				proof: proof.to_vec().try_into().expect("SIG_LEN bytes; qed"),
			};
			let results = Signer::<T, T::AuthorityId>::all_accounts()
				.with_filter(sp_std::vec![public])
				.send_signed_transaction(|_| call.clone());
			match results.first() {
				Some((_, Ok(()))) => log::info!(target: "pq-keys", "auto-bind: submitted bind_pq_key for {:?}", who),
				_ => log::warn!(target: "pq-keys", "auto-bind: could not submit bind_pq_key for {:?}", who),
			}
		}
	}

	/// Offchain workers only: a loud, periodic error if this node holds a bound account's
	/// classical key but not its PQ key. Every offchain transaction for that account would be
	/// rejected, so the node stops sending them; without this, it only shows per transaction.
	fn warn_if_cannot_sign(who: &T::AccountId) {
		let Some(bound) = PqKeyOf::<T>::get(who) else { return };
		let held = Self::local_seed(who).map(|seed| public_from_seed(&seed));
		if held.map_or(false, |pk| pk[..] == bound[..]) {
			return;
		}
		log::error!(
			target: "pq-keys",
			"🚨 {:?} is bound to a PQ key this node can't derive from its keystore entry ({}). \
			 Its offchain transactions (hardware, metrics, rankings, ...) are NOT being sent. \
			 A node account must be bound to the key derived from its keystore secret URI: \
			 rebind it with that key (root `force_set_pq_key`) or replace the keystore entry.",
			who,
			if held.is_some() { "different key" } else { "no PQ key" },
		);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The shared vectors (tools/pq-js and tools/pq-cli): the node derives what wallets derive.
	#[test]
	fn node_derivation_matches_the_wallet_vectors() {
		let dev = sp_core::crypto::DEV_PHRASE;
		for (suri, seed) in [
			("//Alice".to_string(), "6f98bbfe43246748259103c1546c4777f4b99e762a3cfa4b3438c2fdabcd9595"),
			("//Alice///pw".to_string(), "401ef46467cddb8dcd8c073aa5e3d355d1c95c6a934d05420c7fd894463c3fcf"),
			(dev.to_string(), "47f643482742e684e887c31e946750e7089a319fc7c55d7722c9f79075f8ce46"),
			(format!("{dev}//hippius//1"), "e1f023a1fdf97620fc4f1a27148995c5b06d1eead02617bdad66306e6ce9d988"),
		] {
			assert_eq!(hex::encode(pq_seed_from_suri(&suri).unwrap()), seed, "{suri}");
		}
		assert!(pq_seed_from_suri("not a mnemonic").is_err());
		// A raw hex seed has no mnemonic entropy: no deterministic PQ key.
		assert!(pq_seed_from_suri(&format!("0x{}", "11".repeat(32))).is_err());
	}

	#[test]
	fn the_stored_seed_is_wrapped_and_the_keystore_key_unwraps_it() {
		use sp_keystore::{testing::MemoryKeystore, Keystore};
		let seed = pq_seed_from_suri("//Bob").unwrap();
		let account = [5u8; 32];
		let entry = node_seed_entry(&seed, &account);
		assert_eq!(entry.value.len(), WRAPPED_LEN);
		assert_ne!(&entry.value[32..], &seed[..], "the seed is not stored in the clear");
		assert_eq!(entry.value[..32], wrap_key_tag(&entry.wrap_public), "only a hash names the key");

		let keystore = MemoryKeystore::new();
		keystore.insert(WRAP_KEY_TYPE, &entry.wrap_suri, entry.wrap_public.as_ref()).unwrap();
		let signature = keystore
			.ed25519_sign(WRAP_KEY_TYPE, &entry.wrap_public, &wrap_message(&account))
			.unwrap()
			.unwrap();
		assert_eq!(xor_pad(signature.as_ref(), &entry.value[32..].try_into().unwrap()), seed);
		// The same signature every time (RFC 8032 is deterministic), so the pad is stable.
		let again = keystore
			.ed25519_sign(WRAP_KEY_TYPE, &entry.wrap_public, &wrap_message(&account))
			.unwrap()
			.unwrap();
		assert_eq!(signature, again);
	}

	#[test]
	fn seed_signs_and_verifies() {
		let seed = pq_seed_from_suri("//Bob").unwrap();
		let sig = sign_with_seed(&seed, b"msg", TX_CONTEXT, &[3; 32]).unwrap();
		assert!(crate::verify_ml_dsa_65(&public_from_seed(&seed), &sig, b"msg", TX_CONTEXT));
		assert!(!crate::verify_ml_dsa_65(&public_from_seed(&seed), &sig, b"msg", BIND_CONTEXT));
	}
}
