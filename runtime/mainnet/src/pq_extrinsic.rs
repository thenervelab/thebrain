//! The runtime's extrinsic type, so ML-DSA signs the full payload.
//!
//! A thin wrapper around Frontier's `fp_self_contained::UncheckedExtrinsic`. Encoding, metadata
//! (`TypeInfo` is the inner type's) and every trait delegate to it, except `Checkable` for
//! ML-DSA-signed extrinsics:
//!
//! - Classical signatures go through the inner type unchanged, including the standard rule that
//!   payloads over 256 bytes are signed as their blake2_256 hash.
//! - ML-DSA-65 signs the full SCALE-encoded `(call, extra, additional_signed)` with no hashing, so
//!   the signature keeps ML-DSA-65's own security level instead of a 256-bit hash's. This is the
//!   same byte string classical signers build before hashing, so wallets reuse their payload code.

use crate::{pq_signature::ExtrinsicSignature, AccountId, Address, Runtime, RuntimeCall, SignedExtra};
use fp_self_contained::{CheckedExtrinsic, CheckedSignature, SelfContainedCall};
use frame_support::{
	dispatch::{DispatchInfo, GetDispatchInfo},
	traits::Get,
};
use parity_scale_codec::{Decode, Encode};
use sp_runtime::{
	generic,
	traits::{self, Checkable, ExtrinsicMetadata, Lookup, SignedExtension},
	transaction_validity::{InvalidTransaction, TransactionValidityError},
	OpaqueExtrinsic, RuntimeDebug,
};

type Inner = fp_self_contained::UncheckedExtrinsic<Address, RuntimeCall, ExtrinsicSignature, SignedExtra>;
type Checked = CheckedExtrinsic<AccountId, RuntimeCall, SignedExtra, sp_core::H160>;

#[derive(Clone, PartialEq, Eq, Encode, Decode, RuntimeDebug)]
pub struct UncheckedExtrinsic(pub Inner);

impl UncheckedExtrinsic {
	pub fn new_signed(
		function: RuntimeCall,
		signed: Address,
		signature: ExtrinsicSignature,
		extra: SignedExtra,
	) -> Self {
		Self(Inner::new_signed(function, signed, signature, extra))
	}

	pub fn new_unsigned(function: RuntimeCall) -> Self {
		Self(Inner::new_unsigned(function))
	}

	/// The exact bytes an ML-DSA-65 transaction signature covers.
	pub fn pq_signing_payload(
		call: &RuntimeCall,
		extra: &SignedExtra,
	) -> Result<sp_std::vec::Vec<u8>, TransactionValidityError> {
		Ok((call, extra, extra.additional_signed()?).encode())
	}

	fn is_pq_signed(&self) -> bool {
		matches!(self.0 .0.signature, Some((_, ExtrinsicSignature::MlDsa65(_), _)))
	}

	/// Resolves the signer of an ML-DSA-signed extrinsic, verifying the signature if `verify`.
	fn check_pq<L>(self, lookup: &L, verify: bool) -> Result<Checked, TransactionValidityError>
	where
		L: Lookup<Source = Address, Target = AccountId>,
	{
		let generic::UncheckedExtrinsic { signature, function } = self.0 .0;
		let Some((address, ExtrinsicSignature::MlDsa65(sig), extra)) = signature else {
			return Err(InvalidTransaction::BadProof.into());
		};
		if function.is_self_contained() {
			return Err(InvalidTransaction::BadProof.into());
		}
		let who = lookup.lookup(address)?;
		if verify {
			// Cheap checks first, before encoding the payload and running the verify: the
			// signer must be bound, and the verify must fit in one extrinsic's weight.
			let Some(public) = pallet_pq_keys::PqKeyOf::<Runtime>::get(&who) else {
				return Err(InvalidTransaction::BadProof.into());
			};
			if pallet_pq_keys::Pallet::<Runtime>::is_sealed(&who) {
				return Err(InvalidTransaction::BadProof.into());
			}
			let additional = extra.additional_signed()?;
			let len = function.encoded_size() + extra.encoded_size() + additional.encoded_size();
			let class = function.get_dispatch_info().class;
			let max = <Runtime as frame_system::Config>::BlockWeights::get().get(class).max_extrinsic;
			if max.map_or(false, |m| pallet_pq_keys::pq_verify_weight::<Runtime>(len).any_gt(m)) {
				return Err(InvalidTransaction::ExhaustsResources.into());
			}
			let msg = (&function, &extra, additional).encode();
			if !pallet_pq_keys::verify_ml_dsa_65(&public, &sig, &msg, pallet_pq_keys::TX_CONTEXT) {
				return Err(InvalidTransaction::BadProof.into());
			}
		}
		Ok(CheckedExtrinsic { signed: CheckedSignature::Signed(who, extra), function })
	}
}

impl<L> Checkable<L> for UncheckedExtrinsic
where
	L: Lookup<Source = Address, Target = AccountId>,
{
	type Checked = Checked;

	fn check(self, lookup: &L) -> Result<Checked, TransactionValidityError> {
		if self.is_pq_signed() {
			self.check_pq(lookup, true)
		} else {
			// Ethereum transactions are secp256k1-signed and checked by Frontier, not by
			// `ExtrinsicSignature`, so the classical freeze has to stop them here.
			if self.0 .0.function.is_self_contained() && pallet_pq_keys::ClassicalFrozen::<Runtime>::get() {
				return Err(InvalidTransaction::BadProof.into());
			}
			self.0.check(lookup)
		}
	}

	#[cfg(feature = "try-runtime")]
	fn unchecked_into_checked_i_know_what_i_am_doing(
		self,
		lookup: &L,
	) -> Result<Checked, TransactionValidityError> {
		if self.is_pq_signed() {
			self.check_pq(lookup, false)
		} else {
			self.0.unchecked_into_checked_i_know_what_i_am_doing(lookup)
		}
	}
}

impl scale_info::TypeInfo for UncheckedExtrinsic {
	// Metadata shows the inner type, so wallets see the same extrinsic layout.
	type Identity = Inner;
	fn type_info() -> scale_info::Type {
		Inner::type_info()
	}
}

impl traits::Extrinsic for UncheckedExtrinsic {
	type Call = RuntimeCall;
	type SignaturePayload = (Address, ExtrinsicSignature, SignedExtra);

	fn is_signed(&self) -> Option<bool> {
		self.0.is_signed()
	}

	fn new(function: RuntimeCall, signed_data: Option<Self::SignaturePayload>) -> Option<Self> {
		<Inner as traits::Extrinsic>::new(function, signed_data).map(Self)
	}
}

impl ExtrinsicMetadata for UncheckedExtrinsic {
	const VERSION: u8 = <Inner as ExtrinsicMetadata>::VERSION;
	type SignedExtensions = SignedExtra;
}

impl frame_support::traits::ExtrinsicCall for UncheckedExtrinsic {
	fn call(&self) -> &RuntimeCall {
		frame_support::traits::ExtrinsicCall::call(&self.0)
	}
}

impl GetDispatchInfo for UncheckedExtrinsic {
	fn get_dispatch_info(&self) -> DispatchInfo {
		self.0.get_dispatch_info()
	}
}

impl From<UncheckedExtrinsic> for OpaqueExtrinsic {
	fn from(xt: UncheckedExtrinsic) -> Self {
		xt.0.into()
	}
}

// Unconditional: `sp_runtime` has serde enabled in the Wasm build too (`MaybeSerialize`).
impl serde::Serialize for UncheckedExtrinsic {
	fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
		self.0.serialize(s)
	}
}

// Unconditional: `sp_runtime` has serde enabled in the Wasm build too (`MaybeSerialize`).
impl<'a> serde::Deserialize<'a> for UncheckedExtrinsic {
	fn deserialize<D: serde::Deserializer<'a>>(d: D) -> Result<Self, D::Error> {
		Inner::deserialize(d).map(Self)
	}
}
