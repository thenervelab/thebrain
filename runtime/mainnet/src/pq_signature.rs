//! The extrinsic signature type, with a post-quantum variant.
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
//! ML-DSA signs the full payload, so it is verified in `pq_extrinsic`, not here.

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

	fn verify<L: Lazy<[u8]>>(&self, msg: L, signer: &AccountId) -> bool {
		match (self, self.classical()) {
			// Classical signatures fail for bound accounts (post-quantum only) and, once root
			// sets the freeze, for every account.
			(_, Some(sig)) => pallet_pq_keys::Pallet::<Runtime>::classical_allowed(signer) && sig.verify(msg, signer),
			// ML-DSA signs the full payload, which `Verify` never sees (payloads over 256 bytes
			// arrive hashed). `pq_extrinsic::UncheckedExtrinsic::check` verifies it instead.
			_ => false,
		}
	}
}

/// Phase 1 delegate rule: once an account binds a post-quantum key, only delegates that have
/// bound one too may act for it through `pallet_proxy`. Otherwise breaking a classical
/// delegate's key would still give control of the account.
///
/// Keyless delegates (multisig, pure-proxy and EVM-mapped accounts) can't bind: `bind_pq_key`
/// must be signed by the binding account itself (`ExtrinsicSigner`), so they can't act for a
/// bound account either. The account's own PQ-signed calls (`remove_proxies` etc.) still work.
pub struct PqDelegateRule;

impl pallet_proxy::DelegateCheck<crate::AccountId> for PqDelegateRule {
	fn can_act_for(delegate: &crate::AccountId, real: &crate::AccountId) -> bool {
		!pallet_pq_keys::Pallet::<crate::Runtime>::is_bound(real)
			|| pallet_pq_keys::Pallet::<crate::Runtime>::is_bound(delegate)
	}

	/// Pure accounts have no key: seal them (see `pallet_pq_keys::Sealed`).
	fn on_pure_created(pure: &crate::AccountId) {
		pallet_pq_keys::Pallet::<crate::Runtime>::seal(pure);
	}
}
