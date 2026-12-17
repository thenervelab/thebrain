//! Bittensor `SubtensorModule::set_weights` extrinsics for finney, built and signed in the
//! offchain worker with the node's `hips` sr25519 key. This used to go through the node's
//! `submit_weights` RPC, which signed whatever weights its caller sent with that key.

use codec::{Compact, Encode};
use sp_core::sr25519;
use sp_runtime::{generic::Era, MultiAddress, MultiSignature};
use sp_std::vec::Vec;

/// Key type of the node's account key, as for the other offchain workers.
pub const HIPS: sp_core::crypto::KeyTypeId = sp_core::crypto::KeyTypeId(*b"hips");
/// SubtensorModule's pallet index on finney.
pub const SUBTENSOR_PALLET: u8 = 0x07;
/// `set_weights`'s call index.
pub const SET_WEIGHTS_CALL: u8 = 0x00;
/// finney's transaction version when its runtime version can't be read.
pub const DEFAULT_TRANSACTION_VERSION: u32 = 1;

/// What the signature commits to on finney's side.
pub struct Chain {
	pub spec_version: u32,
	pub transaction_version: u32,
	pub genesis_hash: [u8; 32],
	pub nonce: u64,
}

/// The encoded call: `set_weights(netuid, dests, weights, version_key)`.
pub fn call(netuid: u16, dests: &[u16], weights: &[u16], version_key: u64) -> Vec<u8> {
	(SUBTENSOR_PALLET, SET_WEIGHTS_CALL, (netuid, dests, weights, version_key)).encode()
}

/// Signed extensions: immortal era, nonce, no tip, metadata-hash mode 0.
fn extra(nonce: u64) -> impl Encode {
	(Era::Immortal, Compact(nonce), Compact(0u128), 0u8)
}

/// What the account signs: call ‖ extra ‖ additional signed (spec, tx version, genesis, era
/// block = genesis, no metadata hash), blake2-256 hashed when over 256 bytes.
pub fn signing_payload(call: &[u8], chain: &Chain) -> Vec<u8> {
	let mut payload = call.to_vec();
	extra(chain.nonce).encode_to(&mut payload);
	(chain.spec_version, chain.transaction_version, chain.genesis_hash, chain.genesis_hash, Option::<[u8; 32]>::None)
		.encode_to(&mut payload);
	if payload.len() > 256 {
		sp_io::hashing::blake2_256(&payload).to_vec()
	} else {
		payload
	}
}

/// The signed extrinsic, length-prefixed, ready for `author_submitExtrinsic`.
pub fn extrinsic(call: &[u8], chain: &Chain, signer: &sr25519::Public, signature: sr25519::Signature) -> Vec<u8> {
	let mut body = Vec::new();
	// Signed, extrinsic format version 4.
	0x84u8.encode_to(&mut body);
	let signer: [u8; 32] = <[u8; 32]>::try_from(AsRef::<[u8]>::as_ref(signer)).expect("an sr25519 public key is 32 bytes; qed");
	MultiAddress::<[u8; 32], u32>::Id(signer).encode_to(&mut body);
	MultiSignature::Sr25519(signature).encode_to(&mut body);
	extra(chain.nonce).encode_to(&mut body);
	body.extend_from_slice(call);
	let mut out = Compact(body.len() as u32).encode();
	out.extend(body);
	out
}

/// Offchain workers only: signs `call` with the node's first `hips` key. `chain` looks up
/// finney's state for that key; `None` from it (or no key) means no extrinsic.
pub fn sign(call: &[u8], chain: impl FnOnce(&sr25519::Public) -> Option<Chain>) -> Option<Vec<u8>> {
	let key = sp_io::crypto::sr25519_public_keys(HIPS).into_iter().next()?;
	let chain = chain(&key)?;
	let signature = sp_io::crypto::sr25519_sign(HIPS, &key, &signing_payload(call, &chain))?;
	Some(extrinsic(call, &chain, &key, signature))
}
