//! Custom signed extensions for the mainnet runtime.

use core::marker::PhantomData;
use frame_support::{dispatch::DispatchInfo, DefaultNoBound};
use parity_scale_codec::{Decode, Encode};
use scale_info::TypeInfo;
use sp_runtime::{
	traits::{DispatchInfoOf, Dispatchable, SignedExtension},
	transaction_validity::{
		InvalidTransaction, TransactionValidity, TransactionValidityError, ValidTransaction,
	},
};

/// Prefix of every account derived from a `PalletId` (`PalletId::into_account_truncating` and
/// `into_sub_account_truncating` both start with `b"modl"`).
pub const PALLET_ACCOUNT_PREFIX: &[u8; 4] = b"modl";

/// Rejects signed extrinsics whose sender is the all-zero account or a pallet account.
///
/// This is a drop-in replacement for `frame_system::CheckNonZeroSender`. It keeps that
/// extension's `IDENTIFIER` and its empty encoding, so the transaction format and the metadata
/// identifier that clients key on do not change. The extension's type path in metadata does
/// change (to this module), so clients that match on the type path rather than the identifier
/// need regenerating.
///
/// Pallet accounts have no private key, so no legitimate transaction is ever signed by one.
/// But `MultiSignature` treats a 32-byte account ID as an ed25519/sr25519 public key, and many
/// pallet account IDs are valid curve points. Anyone able to solve the discrete log for such a
/// point (e.g. with a large quantum computer) could otherwise sign as the pallet and move its
/// funds. Rejecting the `modl` prefix closes that path for every pallet account at once.
#[derive(Encode, Decode, DefaultNoBound, Clone, Eq, PartialEq, TypeInfo)]
#[scale_info(skip_type_params(T))]
pub struct CheckSender<T>(PhantomData<T>);

impl<T: frame_system::Config + Send + Sync> core::fmt::Debug for CheckSender<T> {
	#[cfg(feature = "std")]
	fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
		write!(f, "CheckSender")
	}

	#[cfg(not(feature = "std"))]
	fn fmt(&self, _: &mut core::fmt::Formatter) -> core::fmt::Result {
		Ok(())
	}
}

impl<T: frame_system::Config + Send + Sync> CheckSender<T> {
	pub fn new() -> Self {
		Self(PhantomData)
	}

	/// True if `who` may not sign extrinsics: the all-zero account or any pallet account.
	pub fn is_forbidden_sender(who: &T::AccountId) -> bool {
		who.using_encoded(|d| d.iter().all(|x| *x == 0) || d.starts_with(PALLET_ACCOUNT_PREFIX))
	}
}

/// Runtime hook for [`CheckSender`]: seals the keyless accounts a signed extrinsic acts
/// through (see `pallet_pq_keys::Sealed` and `crate::keyless`). Returns the weight it used.
pub trait SealKeyless<AccountId, Call> {
	fn seal_keyless(who: &AccountId, call: &Call) -> frame_support::weights::Weight;
}

impl<T: frame_system::Config + pallet_pq_keys::Config + SealKeyless<T::AccountId, T::RuntimeCall> + Send + Sync>
	SignedExtension for CheckSender<T>
where
	T::RuntimeCall: Dispatchable<Info = DispatchInfo, PostInfo = frame_support::dispatch::PostDispatchInfo>,
{
	type AccountId = T::AccountId;
	type Call = T::RuntimeCall;
	type AdditionalSigned = ();
	type Pre = ();
	// Deliberately the same identifier as `frame_system::CheckNonZeroSender`: this extension is
	// a strict superset of it, and keeping the name keeps existing clients and signers working.
	const IDENTIFIER: &'static str = "CheckNonZeroSender";

	fn additional_signed(&self) -> Result<(), TransactionValidityError> {
		Ok(())
	}

	fn pre_dispatch(
		self,
		who: &Self::AccountId,
		call: &Self::Call,
		info: &DispatchInfoOf<Self::Call>,
		len: usize,
	) -> Result<Self::Pre, TransactionValidityError> {
		self.validate(who, call, info, len)?;
		// A bound account can only sign with ML-DSA-65 (classical signatures fail), so a
		// bound signer means this extrinsic paid for an ML-DSA verification over up to `len`
		// bytes. Count it against the block like any other weight. The fee isn't raised: the
		// length fee on a ~3.4 KB signature already dwarfs this weight's fee.
		// (Not `CheckWeight::do_pre_dispatch`: that would add the base extrinsic weight twice.)
		if pallet_pq_keys::Pallet::<T>::is_bound(who) {
			use frame_support::traits::Get;
			let verify = pallet_pq_keys::pq_verify_weight::<T>(len);
			let used = frame_system::Pallet::<T>::block_weight().get(info.class).saturating_add(verify);
			let limit = <T as frame_system::Config>::BlockWeights::get().get(info.class).max_total;
			if limit.map_or(false, |max| used.any_gt(max)) {
				return Err(InvalidTransaction::ExhaustsResources.into());
			}
			frame_system::Pallet::<T>::register_extra_weight_unchecked(verify, info.class);
		}
		// Bounded (`keyless::MAX_SEALS_PER_EXTRINSIC` reads and writes), so not checked against
		// the block limit.
		let sealing = T::seal_keyless(who, call);
		frame_system::Pallet::<T>::register_extra_weight_unchecked(sealing, info.class);
		pallet_pq_keys::ExtrinsicSigner::<T>::put(who);
		Ok(())
	}

	fn post_dispatch(
		_pre: Option<Self::Pre>,
		_info: &DispatchInfoOf<Self::Call>,
		_post_info: &sp_runtime::traits::PostDispatchInfoOf<Self::Call>,
		_len: usize,
		_result: &sp_runtime::DispatchResult,
	) -> Result<(), TransactionValidityError> {
		pallet_pq_keys::ExtrinsicSigner::<T>::kill();
		Ok(())
	}

	fn validate(
		&self,
		who: &Self::AccountId,
		_call: &Self::Call,
		_info: &DispatchInfoOf<Self::Call>,
		_len: usize,
	) -> TransactionValidity {
		if Self::is_forbidden_sender(who) {
			return Err(TransactionValidityError::Invalid(InvalidTransaction::BadSigner));
		}
		Ok(ValidTransaction::default())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{AccountId, Runtime, RuntimeCall};
	use frame_support::PalletId;
	use sp_runtime::traits::AccountIdConversion;

	fn validate(who: &AccountId) -> TransactionValidity {
		let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
		CheckSender::<Runtime>::new().validate(who, &call, &DispatchInfo::default(), 0)
	}

	#[test]
	fn rejects_zero_account() {
		assert_eq!(
			validate(&AccountId::new([0u8; 32])),
			Err(TransactionValidityError::Invalid(InvalidTransaction::BadSigner))
		);
	}

	#[test]
	fn rejects_pallet_accounts_and_sub_accounts() {
		for id in [*b"py/arion", *b"register", *b"ranking1", *b"sygma/01", *b"py/trsry"] {
			let pallet = PalletId(id);
			let main: AccountId = pallet.into_account_truncating();
			let sub: AccountId = pallet.into_sub_account_truncating(42u32);
			for who in [main, sub] {
				assert_eq!(
					validate(&who),
					Err(TransactionValidityError::Invalid(InvalidTransaction::BadSigner))
				);
			}
		}
	}

	#[test]
	fn accepts_regular_accounts() {
		assert!(validate(&AccountId::new([1u8; 32])).is_ok());
		// "modl" anywhere but the start is fine.
		let mut raw = [7u8; 32];
		raw[1..5].copy_from_slice(b"modl");
		assert!(validate(&AccountId::new(raw)).is_ok());
	}

	#[test]
	fn keeps_check_non_zero_sender_wire_format() {
		assert_eq!(
			<CheckSender<Runtime> as SignedExtension>::IDENTIFIER,
			<frame_system::CheckNonZeroSender<Runtime> as SignedExtension>::IDENTIFIER
		);
		assert!(CheckSender::<Runtime>::new().encode().is_empty());
	}
}
