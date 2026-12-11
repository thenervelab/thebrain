//! SPIKE (Phase 0, not for production): the extrinsic signature type with a post-quantum variant.
//!
//! Variants 0-2 keep `MultiSignature`'s indices and encodings, so existing transactions, wallets
//! and SDKs are unchanged. Variant 3 is an ML-DSA-65 signature checked against the key the signer
//! bound with `PqKeys::bind_pq_key`; the transaction carries only the signature, not the key.
//!
//! Rules:
//! - an unbound account signs classically, as today;
//! - a bound account must sign with ML-DSA-65; its classical signatures fail.
//!
//! Only the extrinsic signature changes. `SigningTypes::Signature` (offchain-worker signing) stays
//! `MultiSignature`, so pallets that use `AppCrypto<MultiSigner, MultiSignature>` are untouched.
//!
//! The message is what `generic::UncheckedExtrinsic` passes to `Verify`: the SCALE-encoded
//! `(call, extra, additional_signed)`, or its blake2_256 hash when longer than 256 bytes, the
//! same rule as classical signatures. Signing the full payload is a Phase 1 decision.

use crate::{AccountId, Runtime};
use parity_scale_codec::{Decode, Encode};
use scale_info::TypeInfo;
use sp_core::{ecdsa, ed25519, sr25519};
use sp_runtime::{
	traits::{Lazy, Verify},
	MultiSignature, MultiSigner, RuntimeDebug,
};

#[derive(Clone, PartialEq, Eq, Encode, Decode, TypeInfo, RuntimeDebug)]
pub enum ExtrinsicSignature {
	#[codec(index = 0)]
	Ed25519(ed25519::Signature),
	#[codec(index = 1)]
	Sr25519(sr25519::Signature),
	#[codec(index = 2)]
	Ecdsa(ecdsa::Signature),
	#[codec(index = 3)]
	MlDsa65(pallet_pq_keys::PqSignature),
}

impl From<MultiSignature> for ExtrinsicSignature {
	fn from(sig: MultiSignature) -> Self {
		match sig {
			MultiSignature::Ed25519(s) => Self::Ed25519(s),
			MultiSignature::Sr25519(s) => Self::Sr25519(s),
			MultiSignature::Ecdsa(s) => Self::Ecdsa(s),
		}
	}
}

impl ExtrinsicSignature {
	fn classical(&self) -> Option<MultiSignature> {
		match self {
			Self::Ed25519(s) => Some(MultiSignature::Ed25519(s.clone())),
			Self::Sr25519(s) => Some(MultiSignature::Sr25519(s.clone())),
			Self::Ecdsa(s) => Some(MultiSignature::Ecdsa(s.clone())),
			Self::MlDsa65(_) => None,
		}
	}
}

impl Verify for ExtrinsicSignature {
	type Signer = MultiSigner;

	fn verify<L: Lazy<[u8]>>(&self, mut msg: L, signer: &AccountId) -> bool {
		let bound = pallet_pq_keys::Pallet::<Runtime>::is_bound(signer);
		match (self, self.classical()) {
			// A bound account is post-quantum only.
			(_, Some(_)) if bound => false,
			(_, Some(sig)) => sig.verify(msg, signer),
			(Self::MlDsa65(sig), None) =>
				pallet_pq_keys::Pallet::<Runtime>::verify_tx(signer, sig, msg.get()),
			_ => false,
		}
	}
}
