//! Post-quantum signing for offchain-worker transactions (Phase 5).
//!
//! Nodes' offchain workers sign transactions with the account keys in the node's keystore
//! (key type `hips`): execution-unit reports, metagraph, rankings and others. Once such an
//! account binds an ML-DSA-65 key, the chain rejects those classical signatures, so the node must
//! sign with the account's PQ key instead.
//!
//! How the node gets the PQ key, with no new key to manage: it derives it from each keystore
//! account's secret URI exactly as wallets do ([`pq_seed_from_suri`], WALLET-SPEC.md), and writes
//! the 32-byte key-generation seed into its own offchain storage (PERSISTENT kind: node-local,
//! never on chain, readable only by offchain workers and the node's unsafe RPC). The runtime's
//! `create_transaction` reads it back when the signer is bound ([`Pallet::ocw_signature`]).
//!
//! With `--pq-auto-bind`, the node also binds each unbound keystore account it holds a seed for
//! ([`Pallet::ocw_auto_bind`]), so operators don't have to do anything.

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
/// Present (any value) when the node runs with `--pq-auto-bind`.
pub const AUTO_BIND_KEY: &[u8] = b"hippius/pq/ocw-auto-bind";
/// Block number of the last bind this node submitted for an account: prefix ‖ account.
pub const BIND_SENT_PREFIX: &[u8] = b"hippius/pq/ocw-bind-sent/";
/// Auto-bind runs once every this many blocks, and waits this long before resubmitting.
pub const AUTO_BIND_INTERVAL: u32 = 10;
pub const AUTO_BIND_RETRY: u32 = 100;

pub fn seed_key(account: &[u8]) -> Vec<u8> {
	[SEED_PREFIX, account].concat()
}

/// The ML-DSA-65 public key for a key-generation seed (FIPS 204 KeyGen_internal).
pub fn public_from_seed(seed: &[u8; 32]) -> [u8; PK_LEN] {
	KG::keygen_from_seed(seed).0.into_bytes()
}

/// Signs `msg` with the key for `seed`. `rnd` is the FIPS 204 per-signature randomness.
pub fn sign_with_seed(seed: &[u8; 32], msg: &[u8], ctx: &[u8], rnd: &[u8; 32]) -> Option<[u8; SIG_LEN]> {
	KG::keygen_from_seed(seed).1.try_sign_with_seed(rnd, msg, ctx).ok()
}

/// The PQ key-generation seed for a secret URI, as wallets derive it (WALLET-SPEC.md):
/// blake2b-256("hippius/pq/keygen/v1" ‖ mini-secret ‖ for each junction: [hard ? 1 : 0] ‖ chain code).
#[cfg(feature = "std")]
pub fn pq_seed_from_suri(suri: &str) -> Result<[u8; 32], &'static str> {
	use sp_core::{crypto::{DeriveJunction, ExposeSecret, Pair as _, SecretUri, DEV_PHRASE}, sr25519};
	// `//Alice` means the dev phrase + `//Alice`, as in polkadot.js and sp-core.
	let suri = if suri.starts_with("//") { format!("{DEV_PHRASE}{suri}") } else { suri.to_string() };
	let uri: SecretUri = suri.parse().map_err(|_| "bad secret URI")?;
	let phrase = uri.phrase.expose_secret();
	let password = uri.password.as_ref().map(|p| p.expose_secret().as_str());
	let mini: [u8; 32] = if let Some(h) = phrase.strip_prefix("0x") {
		hex::decode(h).ok().and_then(|b| b.try_into().ok()).ok_or("hex seed must be 32 bytes")?
	} else {
		sr25519::Pair::from_phrase(phrase, password).map_err(|_| "bad mnemonic")?.1
	};
	let mut data = b"hippius/pq/keygen/v1".to_vec();
	data.extend_from_slice(&mini);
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
	/// Offchain workers only: the node-local PQ seed for `who`, if the node wrote one.
	pub fn local_seed(who: &T::AccountId) -> Option<[u8; 32]> {
		sp_io::offchain::local_storage_get(StorageKind::PERSISTENT, &seed_key(&who.encode()))
			.and_then(|v| v.try_into().ok())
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

	/// Offchain workers only: with `--pq-auto-bind`, binds every unbound keystore account this
	/// node holds a PQ seed for. The bind itself is signed classically (the account is unbound).
	pub fn ocw_auto_bind(now: frame_system::pallet_prelude::BlockNumberFor<T>) {
		let now: u32 = now.saturated_into();
		if now % AUTO_BIND_INTERVAL != 0 ||
			sp_io::offchain::local_storage_get(StorageKind::PERSISTENT, AUTO_BIND_KEY).is_none()
		{
			return;
		}
		let min_free = T::BindDeposit::get().saturating_mul(2u32.into());
		let mut todo = Vec::new();
		for key in <T::AuthorityId as AppCrypto<T::Public, T::Signature>>::RuntimeAppPublic::all() {
			let generic: <T::AuthorityId as AppCrypto<T::Public, T::Signature>>::GenericPublic = key.into();
			let public: T::Public = generic.into();
			let who = public.clone().into_account();
			if Self::is_bound(&who) || Self::local_seed(&who).is_none() {
				continue;
			}
			let sent_key = [BIND_SENT_PREFIX, &who.encode()[..]].concat();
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
			todo.push(public);
		}
		if todo.is_empty() {
			return;
		}
		let results = Signer::<T, T::AuthorityId>::all_accounts().with_filter(todo).send_signed_transaction(|account| {
			let seed = Self::local_seed(&account.id).unwrap_or_default();
			let rnd = sp_io::offchain::random_seed();
			let proof = sign_with_seed(&seed, &Self::bind_message(&account.id), BIND_CONTEXT, &rnd).unwrap_or([0; SIG_LEN]);
			crate::Call::bind_pq_key {
				public: public_from_seed(&seed).to_vec().try_into().expect("PK_LEN bytes; qed"),
				proof: proof.to_vec().try_into().expect("SIG_LEN bytes; qed"),
			}
		});
		for (account, result) in results {
			match result {
				Ok(()) => log::info!(target: "pq-keys", "auto-bind: submitted bind_pq_key for {:?}", account.id),
				Err(()) => log::warn!(target: "pq-keys", "auto-bind: could not submit bind_pq_key for {:?}", account.id),
			}
		}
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
			("//Alice".to_string(), "0b6bcd0ee31f24a8d7c5fa0712aac25eac203e4dfe58c4adf2b95ccb4e18f6e1"),
			("//Alice///pw".to_string(), "76a9afb2516b6a3b7d35e565ec587184c053bc846c5c3331151c1e0d84aae829"),
			(dev.to_string(), "500c30f3b6b025d99f03e16fa63f5bc3af8798c39f8822dd12717c08802178f3"),
			(format!("{dev}//hippius//1"), "d363d76369a6335463a5efb7a0e049751e046f7d69436349ffdb560a4edfeb31"),
		] {
			assert_eq!(hex::encode(pq_seed_from_suri(&suri).unwrap()), seed, "{suri}");
		}
		assert!(pq_seed_from_suri("not a mnemonic").is_err());
	}

	#[test]
	fn seed_signs_and_verifies() {
		let seed = pq_seed_from_suri("//Bob").unwrap();
		let sig = sign_with_seed(&seed, b"msg", TX_CONTEXT, &[3; 32]).unwrap();
		assert!(crate::verify_ml_dsa_65(&public_from_seed(&seed), &sig, b"msg", TX_CONTEXT));
		assert!(!crate::verify_ml_dsa_65(&public_from_seed(&seed), &sig, b"msg", BIND_CONTEXT));
	}
}
