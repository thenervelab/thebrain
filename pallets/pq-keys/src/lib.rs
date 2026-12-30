//! Bind an ML-DSA-65 public key to an existing account (post-quantum accounts).
//!
//! "Bind in place": the account keeps its address, balances, stake and registrations. Binding
//! stores the account's ML-DSA-65 public key once, so a post-quantum transaction carries only the
//! 3,309-byte signature. Once an account is bound, the runtime's extrinsic signature type rejects
//! classical (ed25519/sr25519/ecdsa) signatures for it.
//!
//! Binding holds a deposit (`BindDeposit`) for the key's storage. There is no unbind (going
//! back to classical would allow downgrades), so the hold stays as long as the account exists.
//! Root recovery (`force_set_pq_key`) takes no deposit.

#![cfg_attr(not(feature = "std"), no_std)]

pub use pallet::*;

use fips204::ml_dsa_65::{PublicKey, PK_LEN, SIG_LEN};
use fips204::traits::{SerDes, Verifier};

/// ML-DSA context string for transaction signatures (FIPS 204 "pure" mode, no pre-hash).
pub const TX_CONTEXT: &[u8] = b"hippius/pq/tx/v1";
/// ML-DSA context strings for the proofs of possession: one per operation, so a proof made for
/// one can't be used for another.
pub const BIND_CONTEXT: &[u8] = b"hippius/pq/bind/v2";
pub const ROTATE_CONTEXT: &[u8] = b"hippius/pq/rotate/v1";
pub const FORCE_SET_CONTEXT: &[u8] = b"hippius/pq/force-set/v1";

/// Most accounts one `seal_accounts` or `unseal_accounts` call takes.
pub const MAX_SEAL_BATCH: u32 = 256;

/// What a proof of possession is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProofOf {
	Bind,
	Rotate,
	ForceSet,
}

impl ProofOf {
	pub fn context(self) -> &'static [u8] {
		match self {
			ProofOf::Bind => BIND_CONTEXT,
			ProofOf::Rotate => ROTATE_CONTEXT,
			ProofOf::ForceSet => FORCE_SET_CONTEXT,
		}
	}
}

pub type PqPublicKey = frame_support::BoundedVec<u8, frame_support::traits::ConstU32<{ PK_LEN as u32 }>>;
pub type PqSignature = frame_support::BoundedVec<u8, frame_support::traits::ConstU32<{ SIG_LEN as u32 }>>;

/// ML-DSA-65 (`fips204`) verification cost on the testnet validator, in the node's Wasm
/// engine. The base is the benchmarked `force_set_pq_key` (weights.rs, 2026-12-15): one public-key
/// decode plus one verify of a short message, the same path as [`Pallet::verify_tx`]. (The #93
/// spike measured 511.6 µs for the verify alone, without the key decode.) The per-byte term is
/// the spike's: 10.49 ns per signed byte. Both were measured on 0.5.0, not re-measured on 0.5.2.
pub const VERIFY_BASE_PS: u64 = 913_000_000;
pub const VERIFY_PER_BYTE_PS: u64 = 10_490;

/// Weight of verifying a PQ transaction signature over `len` bytes, plus reading the bound key.
pub fn pq_verify_weight<T: frame_system::Config>(len: usize) -> frame_support::weights::Weight {
	use frame_support::traits::Get;
	frame_support::weights::Weight::from_parts(
		VERIFY_BASE_PS.saturating_add(VERIFY_PER_BYTE_PS.saturating_mul(len as u64)),
		PK_LEN as u64 + 64,
	)
	.saturating_add(T::DbWeight::get().reads(1))
}

/// Whether `public` decodes as an ML-DSA-65 public key. FIPS 204's pkDecode accepts every
/// 1,952-byte string, so today this is a length check; it keeps setters correct if a future
/// encoding (or library) adds checks.
pub fn is_ml_dsa_65_public_key(public: &[u8]) -> bool {
	<[u8; PK_LEN]>::try_from(public).map_or(false, |pk| PublicKey::try_from_bytes(pk).is_ok())
}

/// Verifies an ML-DSA-65 signature. Wrong-length keys or signatures fail.
pub fn verify_ml_dsa_65(public: &[u8], sig: &[u8], msg: &[u8], ctx: &[u8]) -> bool {
	let (Ok(pk), Ok(sig)) = (<[u8; PK_LEN]>::try_from(public), <[u8; SIG_LEN]>::try_from(sig)) else {
		return false;
	};
	PublicKey::try_from_bytes(pk).map_or(false, |pk| pk.verify(msg, &sig, ctx))
}

pub mod ocw;

#[cfg(feature = "runtime-benchmarks")]
mod benchmarking;
pub mod weights;
pub use weights::WeightInfo;

#[frame_support::pallet]
pub mod pallet {
	use super::*;
	use codec::Encode;
	use frame_support::{
		pallet_prelude::*,
		traits::fungible::{Inspect, Mutate, MutateHold},
	};
	use frame_system::pallet_prelude::*;
	use sp_runtime::traits::Zero;

	#[pallet::pallet]
	pub struct Pallet<T>(_);

	pub type BalanceOf<T> = <<T as Config>::Currency as Inspect<<T as frame_system::Config>::AccountId>>::Balance;

	#[pallet::config]
	pub trait Config: frame_system::Config + frame_system::offchain::CreateSignedTransaction<Call<Self>> {
		type RuntimeEvent: From<Event<Self>> + IsType<<Self as frame_system::Config>::RuntimeEvent>;
		type WeightInfo: crate::WeightInfo;
		type RuntimeHoldReason: From<HoldReason>;
		/// Holds the bind deposit.
		type Currency: Mutate<Self::AccountId> + MutateHold<Self::AccountId, Reason = Self::RuntimeHoldReason>;
		/// Held from the account when it binds a key, for the ~2 KB the key occupies in state.
		#[pallet::constant]
		type BindDeposit: Get<BalanceOf<Self>>;
		/// The node keystore key type offchain workers sign with (`hips`); used by auto-bind.
		type AuthorityId: frame_system::offchain::AppCrypto<Self::Public, Self::Signature>;
		/// The account Root acts through (the Sudo key), if any. The classical freeze can't
		/// be switched on while it is unbound: its classical signatures would then be refused
		/// and nobody could lift the freeze.
		type RootKey: Get<Option<Self::AccountId>>;
	}

	#[pallet::hooks]
	impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
		fn offchain_worker(now: BlockNumberFor<T>) {
			Self::ocw_auto_bind(now);
		}
	}

	/// Why this pallet holds funds.
	#[pallet::composite_enum]
	pub enum HoldReason {
		/// The deposit for a bound ML-DSA-65 key.
		BindDeposit,
	}

	/// The ML-DSA-65 public key bound to an account.
	#[pallet::storage]
	pub type PqKeyOf<T: Config> = StorageMap<_, Blake2_128Concat, T::AccountId, PqPublicKey>;

	/// When true, classical (ed25519/sr25519/ecdsa) transaction signatures are rejected for every
	/// account, bound or not. Root-only and reversible. Unbound accounts can then only be
	/// recovered by root ([`Pallet::force_set_pq_key`]).
	#[pallet::storage]
	pub type ClassicalFrozen<T: Config> = StorageValue<_, bool, ValueQuery>;

	/// Keyless accounts: pure proxies, multisig and `as_derivative` accounts, the accounts
	/// EVM addresses map to. Their IDs are hashes nobody holds a key for, but many are valid
	/// sr25519/ed25519 points, so a large enough quantum computer could find a key and sign as
	/// them (or bind a PQ key of its own first). A sealed account accepts no signature at all,
	/// classical or ML-DSA, and can't bind; it's still controlled the way it was made to be
	/// (proxy, multisig, EVM). The runtime seals them as they're created or first used, and
	/// root can seal existing ones with [`Pallet::seal_accounts`].
	#[pallet::storage]
	pub type Sealed<T: Config> = StorageMap<_, Blake2_128Concat, T::AccountId, (), OptionQuery>;

	/// The signer of the extrinsic being dispatched, set by the runtime's signed extension for
	/// the length of the dispatch (never committed: cleared after it). `bind_pq_key` and
	/// `rotate_pq_key` must be called by this account itself, not through a proxy, multisig or
	/// EVM dispatch.
	#[pallet::storage]
	#[pallet::whitelist_storage]
	pub type ExtrinsicSigner<T: Config> = StorageValue<_, T::AccountId, OptionQuery>;

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// An ML-DSA-65 key was bound to `who`, and `deposit` is held for it. Classical
		/// signatures for `who` now fail.
		PqKeyBound { who: T::AccountId, deposit: BalanceOf<T> },
		/// `who` replaced its ML-DSA-65 key.
		PqKeyRotated { who: T::AccountId },
		/// Root set `who`'s ML-DSA-65 key (recovery).
		PqKeyForceSet { who: T::AccountId },
		/// Root switched the classical-signature freeze on or off.
		ClassicalFrozenSet { frozen: bool },
		/// `who` was sealed: no signature for it is accepted any more (see [`Sealed`]).
		AccountSealed { who: T::AccountId },
		/// Root unsealed `who`.
		AccountUnsealed { who: T::AccountId },
	}

	#[pallet::error]
	pub enum Error<T> {
		AlreadyBound,
		InvalidProof,
		/// `bind_pq_key` and `rotate_pq_key` must be signed by the account itself, not
		/// dispatched for it (proxy, multisig, EVM): an account whose control comes from another
		/// key could otherwise bind and pass as PQ-protected, and a delegate could rotate the
		/// account to a key it holds.
		NotDirectSigner,
		/// The account has no ML-DSA-65 key to rotate.
		NotBound,
		/// The freeze needs the Root key (see [`Config::RootKey`]) to have a bound key first.
		RootKeyNotBound,
		/// The account is sealed (keyless): it can't sign or have a key bound. Root can unseal
		/// it with `unseal_accounts` if it was sealed by mistake.
		Sealed,
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Binds `public` to the caller. Signed by the caller's current (classical) key, and
		/// `proof` is an ML-DSA-65 signature over [`Pallet::bind_message`] ([`BIND_CONTEXT`]), proving the caller
		/// holds the matching secret key.
		#[pallet::call_index(0)]
		#[pallet::weight(<T as Config>::WeightInfo::bind_pq_key())]
		pub fn bind_pq_key(origin: OriginFor<T>, public: PqPublicKey, proof: PqSignature) -> DispatchResult {
			let who = ensure_signed(origin)?;
			ensure!(ExtrinsicSigner::<T>::get().as_ref() == Some(&who), Error::<T>::NotDirectSigner);
			ensure!(!PqKeyOf::<T>::contains_key(&who), Error::<T>::AlreadyBound);
			ensure!(!Self::is_sealed(&who), Error::<T>::Sealed);
			Self::ensure_proof(&who, &public, &proof, ProofOf::Bind)?;
			let deposit = T::BindDeposit::get();
			T::Currency::hold(&HoldReason::BindDeposit.into(), &who, deposit)?;
			PqKeyOf::<T>::insert(&who, public);
			Self::deposit_event(Event::PqKeyBound { who, deposit });
			Ok(())
		}

		/// Replaces the caller's ML-DSA-65 key. The call itself is signed with the current
		/// ML-DSA key (bound accounts can't sign any other way); `proof` proves possession of
		/// the new one, as in [`Pallet::bind_pq_key`]. Like a bind, it must be the account's own
		/// extrinsic: a proxy (or multisig, `as_derivative`, `sudo_as`) could otherwise swap in a
		/// key it holds and take the account over.
		#[pallet::call_index(1)]
		#[pallet::weight(<T as Config>::WeightInfo::rotate_pq_key())]
		pub fn rotate_pq_key(origin: OriginFor<T>, public: PqPublicKey, proof: PqSignature) -> DispatchResult {
			let who = ensure_signed(origin)?;
			ensure!(ExtrinsicSigner::<T>::get().as_ref() == Some(&who), Error::<T>::NotDirectSigner);
			ensure!(PqKeyOf::<T>::contains_key(&who), Error::<T>::NotBound);
			Self::ensure_proof(&who, &public, &proof, ProofOf::Rotate)?;
			PqKeyOf::<T>::insert(&who, public);
			Self::deposit_event(Event::PqKeyRotated { who });
			Ok(())
		}

		/// Root recovery: sets `who`'s ML-DSA-65 key, whether or not one is bound. For an
		/// owner who lost their PQ key, or an unbound account after the classical freeze. The
		/// new key's holder must still sign `proof`, so root can't set a key nobody holds.
		/// Takes no deposit; an existing bind deposit stays held.
		#[pallet::call_index(2)]
		#[pallet::weight(<T as Config>::WeightInfo::force_set_pq_key())]
		pub fn force_set_pq_key(
			origin: OriginFor<T>,
			who: T::AccountId,
			public: PqPublicKey,
			proof: PqSignature,
		) -> DispatchResult {
			ensure_root(origin)?;
			ensure!(!Self::is_sealed(&who), Error::<T>::Sealed);
			Self::ensure_proof(&who, &public, &proof, ProofOf::ForceSet)?;
			PqKeyOf::<T>::insert(&who, public);
			Self::deposit_event(Event::PqKeyForceSet { who });
			Ok(())
		}

		/// Root switch for the classical-signature freeze (see [`ClassicalFrozen`]).
		#[pallet::call_index(3)]
		#[pallet::weight(<T as Config>::WeightInfo::set_classical_frozen())]
		pub fn set_classical_frozen(origin: OriginFor<T>, frozen: bool) -> DispatchResult {
			ensure_root(origin)?;
			if frozen {
				if let Some(root_key) = T::RootKey::get() {
					ensure!(Self::is_bound(&root_key), Error::<T>::RootKeyNotBound);
				}
			}
			ClassicalFrozen::<T>::put(frozen);
			Self::deposit_event(Event::ClassicalFrozenSet { frozen });
			Ok(())
		}

		/// Root: seals keyless accounts that already exist (pure proxies, multisig accounts,
		/// EVM-mapped accounts made before sealing started). See [`Sealed`]. Accounts already
		/// sealed are skipped.
		#[pallet::call_index(4)]
		#[pallet::weight(<T as Config>::WeightInfo::seal_accounts(accounts.len() as u32))]
		pub fn seal_accounts(
			origin: OriginFor<T>,
			accounts: BoundedVec<T::AccountId, ConstU32<MAX_SEAL_BATCH>>,
		) -> DispatchResult {
			ensure_root(origin)?;
			for who in accounts {
				Self::seal(&who);
			}
			Ok(())
		}

		/// Root: unseals accounts sealed by mistake. They can sign classically again (if the
		/// freeze is off) and bind a key.
		#[pallet::call_index(5)]
		#[pallet::weight(<T as Config>::WeightInfo::unseal_accounts(accounts.len() as u32))]
		pub fn unseal_accounts(
			origin: OriginFor<T>,
			accounts: BoundedVec<T::AccountId, ConstU32<MAX_SEAL_BATCH>>,
		) -> DispatchResult {
			ensure_root(origin)?;
			for who in accounts {
				if Sealed::<T>::take(&who).is_some() {
					Self::deposit_event(Event::AccountUnsealed { who });
				}
			}
			Ok(())
		}
	}

	impl<T: Config> Pallet<T> {
		/// What a bind proof signs: genesis hash (no cross-chain replay) and account.
		pub fn bind_message(who: &T::AccountId) -> sp_std::vec::Vec<u8> {
			(frame_system::Pallet::<T>::block_hash(BlockNumberFor::<T>::zero()), who).encode()
		}

		/// What a rotate or force-set proof signs: genesis hash, account, and blake2-256 of the
		/// key bound now (zeros if none). A proof only works against the key it was made for, so
		/// it can't be replayed once that key has changed.
		pub fn replace_message(who: &T::AccountId) -> sp_std::vec::Vec<u8> {
			let current = PqKeyOf::<T>::get(who).map_or([0u8; 32], |k| sp_io::hashing::blake2_256(&k));
			(frame_system::Pallet::<T>::block_hash(BlockNumberFor::<T>::zero()), who, current).encode()
		}

		/// The message and context a proof for `op` signs.
		pub fn proof_message(who: &T::AccountId, op: ProofOf) -> (sp_std::vec::Vec<u8>, &'static [u8]) {
			let msg = match op {
				ProofOf::Bind => Self::bind_message(who),
				ProofOf::Rotate | ProofOf::ForceSet => Self::replace_message(who),
			};
			(msg, op.context())
		}

		pub fn is_bound(who: &T::AccountId) -> bool {
			PqKeyOf::<T>::contains_key(who)
		}

		/// Whether `who` may sign a transaction with a classical key: unbound, not sealed, and
		/// no freeze.
		pub fn classical_allowed(who: &T::AccountId) -> bool {
			!ClassicalFrozen::<T>::get() && !Self::is_bound(who) && !Self::is_sealed(who)
		}

		pub fn is_sealed(who: &T::AccountId) -> bool {
			Sealed::<T>::contains_key(who)
		}

		/// Seals `who` (see [`Sealed`]). Returns whether it was newly sealed (one read, and a
		/// write if so).
		pub fn seal(who: &T::AccountId) -> bool {
			if Self::is_sealed(who) {
				return false;
			}
			Sealed::<T>::insert(who, ());
			Self::deposit_event(Event::AccountSealed { who: who.clone() });
			true
		}

		fn ensure_proof(who: &T::AccountId, public: &PqPublicKey, proof: &PqSignature, op: ProofOf) -> DispatchResult {
			let (msg, ctx) = Self::proof_message(who, op);
			ensure!(verify_ml_dsa_65(public, proof, &msg, ctx), Error::<T>::InvalidProof);
			Ok(())
		}

		/// Verifies a transaction signature against `who`'s bound key. False if `who` is unbound
		/// or sealed.
		pub fn verify_tx(who: &T::AccountId, sig: &[u8], msg: &[u8]) -> bool {
			!Self::is_sealed(who)
				&& PqKeyOf::<T>::get(who).map_or(false, |pk| verify_ml_dsa_65(&pk, sig, msg, TX_CONTEXT))
		}
	}
}
