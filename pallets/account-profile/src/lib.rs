#![cfg_attr(not(feature = "std"), no_std)]

#[cfg(test)]
mod mock;

#[cfg(test)]
mod tests;

pub use pallet::*;
/// HIP-01: any SN75 permit holder can register a `Validator` node, so a node type check alone is
/// not trust. A validator-gated call is refunded only for the Hippius-operated validators
/// ([`pallet_utils::TRUSTED_VALIDATORS`]), checking both the signer and the account it acts for.
pub fn validator_fee(who: &impl codec::Encode, main_account: &impl codec::Encode) -> frame_support::dispatch::Pays {
	if pallet_utils::is_trusted_validator(who) || pallet_utils::is_trusted_validator(main_account) {
		frame_support::dispatch::Pays::No
	} else {
		frame_support::dispatch::Pays::Yes
	}
}


/// Largest encryption key the pallet stores, in bytes, as submitted (raw or hex). Leaves room for
/// a hex-encoded hybrid post-quantum key (X25519 + ML-KEM-768 is 1216 bytes raw, 2432 as hex).
pub const MAX_ENCRYPTION_KEY_LEN: usize = 4096;

/// Largest node id the pallet stores, in bytes, as submitted (raw or hex).
pub const MAX_NODE_ID_LEN: usize = 256;

/// Longest username, in bytes (the EVM precompile allows 100).
pub const MAX_USERNAME_LEN: usize = 100;

/// Longest public or private item, in bytes (the EVM precompile allows 2,000).
pub const MAX_ITEM_LEN: usize = 2_000;

/// Longest `set_account_profile` challenge accepted. An encoded challenge is 124 bytes with a
/// 32-byte account and a 32-bit block number.
pub const MAX_CHALLENGE_LEN: usize = 256;

/// Weight for calls that have no benchmark yet. Conservative: a few storage reads and writes plus
/// some compute, so a block of these calls is bounded by weight as well as by length.
pub fn unbenchmarked_weight<T: frame_system::Config>() -> frame_support::weights::Weight {
	use frame_support::traits::Get;
	T::DbWeight::get()
		.reads_writes(4, 4)
		.saturating_add(frame_support::weights::Weight::from_parts(25_000_000, 0))
}

/// Weight for the key-admin calls: a proxy caller is checked against every trusted validator's
/// proxy list (one read each), then the node lookup.
pub fn key_admin_weight<T: frame_system::Config>() -> frame_support::weights::Weight {
	use frame_support::traits::Get;
	unbenchmarked_weight::<T>()
		.saturating_add(T::DbWeight::get().reads(pallet_utils::TRUSTED_VALIDATORS.len() as u64 + 2))
}

#[frame_support::pallet]
pub mod pallet {
	use frame_support::pallet_prelude::*;
	use frame_system::pallet_prelude::*;
	use sp_core::H256;
	use sp_io::hashing::blake2_256;
	use sp_std::vec::Vec;

	/// 1: `UsedChallengeCount` added ([`crate::migrations::InitUsedChallengeCount`]).
	pub const STORAGE_VERSION: StorageVersion = StorageVersion::new(1);

	/// Replay-protection entries kept in `UsedChallenges`; past this, one is evicted per insert.
	pub const MAX_USED_CHALLENGES: u32 = 1_000;

	#[pallet::pallet]
	#[pallet::storage_version(STORAGE_VERSION)]
	#[pallet::without_storage_info]
	pub struct Pallet<T>(_);

	#[pallet::config]
	pub trait Config:
		frame_system::Config + pallet_arion::Config + pallet_registration::Config
	{
		type RuntimeEvent: From<Event<Self>> + IsType<<Self as frame_system::Config>::RuntimeEvent>;
	}

	/// Storage for public data
	#[pallet::storage]
	#[pallet::getter(fn user_public_storage)]
	pub type UserPublicStorage<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, Vec<u8>, ValueQuery>;

	/// Struct to hold account profile information.
	#[derive(Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo)]
	pub struct AccountProfile {
		pub node_id: Vec<u8>,
		pub encryption_key: Vec<u8>,
	}

	#[pallet::storage]
	#[pallet::getter(fn account_profiles)]
	pub type AccountProfiles<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, AccountProfile, OptionQuery>;

	/// One-shot challenge guard (replay protection)
	#[pallet::storage]
	pub type UsedChallenges<T: Config> =
		StorageMap<_, Blake2_128Concat, H256, BlockNumberFor<T>, ValueQuery>;

	/// Number of entries in `UsedChallenges`, so the cap is enforced without iterating it.
	#[pallet::storage]
	pub type UsedChallengeCount<T: Config> = StorageValue<_, u32, ValueQuery>;

	/// Maps an AccountId to their Data Public Key
	#[pallet::storage]
	#[pallet::getter(fn get_data_public_key)]
	pub type DataPublicKeys<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, Vec<u8>, OptionQuery>;

	/// Storage for Message Public Keys
	/// Maps an AccountId to their Message Public Key
	#[pallet::storage]
	#[pallet::getter(fn get_message_public_key)]
	pub type MessagePublicKeys<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, Vec<u8>, OptionQuery>;

	/// Storage for private data
	#[pallet::storage]
	#[pallet::getter(fn user_private_storage)]
	pub type UserPrivateStorage<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, Vec<u8>, ValueQuery>;

	/// Storage for usernames
	/// Maps a username to an account ID, ensuring usernames are unique.
	#[pallet::storage]
	#[pallet::getter(fn get_account_id_by_username)]
	pub type Usernames<T: Config> = StorageMap<_, Blake2_128Concat, Vec<u8>, T::AccountId>;

	/// Storage to map an account ID to their username.
	#[pallet::storage]
	#[pallet::getter(fn get_username_by_account_id)]
	pub type AccountUsernames<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, Vec<u8>, OptionQuery>;

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// A public item was added or updated. [who, item]
		PublicItemSet(T::AccountId, Vec<u8>),
		/// A private item was added or updated. [who, item]
		PrivateItemSet(T::AccountId, Vec<u8>),
		/// A username was set. [who, username]
		UsernameSet(T::AccountId, Vec<u8>),
		/// An account profile was updated. [who]
		AccountProfileUpdated(T::AccountId),
		DataPublicKeySet(T::AccountId),
		AccountProfileSet(T::AccountId),
		/// A message public key was set. [who]
		MessagePublicKeySet(T::AccountId),
	}

	#[pallet::error]
	pub enum Error<T> {
		/// The hex string provided is invalid.
		InvalidHexString,
		/// The account already has a username set.
		UsernameAlreadySet,

		UsernameAlreadyTaken,

		NodeNotRegistered,

		InvalidNodeType,
		/// Invalid signature
		InvalidSignature,
		/// Invalid challenge
		InvalidChallenge,
		/// Challenge expired
		ChallengeExpired,
		/// Challenge reused
		ChallengeReused,
		/// Public key mismatch
		PublicKeyMismatch,
		/// Node ID mismatch
		NodeIdMismatch,
		/// Only Root or a trusted validator may set keys, usernames or profiles for an account.
		NotAuthorized,
		/// The encryption key is empty or longer than [`crate::MAX_ENCRYPTION_KEY_LEN`].
		InvalidEncryptionKeyLength,
		/// The node id is empty or longer than [`crate::MAX_NODE_ID_LEN`].
		InvalidNodeIdLength,
		/// The username is empty or longer than [`crate::MAX_USERNAME_LEN`].
		InvalidUsernameLength,
		/// The item is empty or longer than [`crate::MAX_ITEM_LEN`].
		InvalidItemLength,
	}

	// Challenge struct for account profile operations
	#[derive(Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo)]
	pub struct AccountProfileChallenge<AccountId, BlockNumber> {
		/// Domain separation string
		pub domain: [u8; 24],
		/// The account submitting the profile
		pub account: AccountId,
		/// Block number until which this challenge is valid
		pub expires_at: BlockNumber,
		/// Genesis hash for chain binding
		pub genesis_hash: [u8; 32],
		/// Hash of the node ID
		pub node_id_hash: H256,
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Set a hex-encoded string in the public storage
		#[pallet::call_index(0)]
		#[pallet::weight((crate::unbenchmarked_weight::<T>(), Pays::Yes))]
		pub fn set_public_item(origin: OriginFor<T>, item: Vec<u8>) -> DispatchResultWithPostInfo {
			let who = ensure_signed(origin)?;
			ensure!(!item.is_empty() && item.len() <= crate::MAX_ITEM_LEN, Error::<T>::InvalidItemLength);

			let fee = Self::ensure_validator_node(&who)?;
			// Strip "0x" prefix if present
			let stripped_item = Self::strip_prefix(item.clone());

			// Validate that the item is valid hex
			if !Self::is_valid_hex(&stripped_item) {
				return Err(Error::<T>::InvalidHexString.into());
			}

			// Set the item in the user's public storage
			UserPublicStorage::<T>::insert(&who, stripped_item.clone());

			// Emit an event
			Self::deposit_event(Event::PublicItemSet(who.clone(), stripped_item));
			Ok(fee.into())
		}

		/// Set a hex-encoded string in the private storage
		#[pallet::call_index(1)]
		#[pallet::weight((crate::unbenchmarked_weight::<T>(), Pays::Yes))]
		pub fn set_private_item(origin: OriginFor<T>, item: Vec<u8>) -> DispatchResultWithPostInfo {
			let who = ensure_signed(origin)?;
			ensure!(!item.is_empty() && item.len() <= crate::MAX_ITEM_LEN, Error::<T>::InvalidItemLength);

			let fee = Self::ensure_validator_node(&who)?;

			// Strip "0x" prefix if present
			let stripped_item = Self::strip_prefix(item.clone());

			// Validate that the item is valid hex
			if !Self::is_valid_hex(&stripped_item) {
				return Err(Error::<T>::InvalidHexString.into());
			}

			// Set the item in the user's private storage
			UserPrivateStorage::<T>::insert(&who, stripped_item.clone());

			// Emit an event
			Self::deposit_event(Event::PrivateItemSet(who.clone(), stripped_item));
			Ok(fee.into())
		}

		/// Set a unique username for the user
		#[pallet::call_index(2)]
		#[pallet::weight((crate::key_admin_weight::<T>(), Pays::Yes))]
		pub fn set_username(
			origin: OriginFor<T>,
			account: T::AccountId,
			username: Vec<u8>,
		) -> DispatchResultWithPostInfo {
			// A Validator node owner (or its proxy) may name itself, as before, e.g. through
			// the EVM precompile. Naming any other account takes a key admin.
			let pays = match ensure_signed(origin.clone()) {
				Ok(who) if who == account => Self::ensure_validator_node(&who)?,
				_ => Self::ensure_key_admin(origin)?,
			};

			ensure!(
				!username.is_empty() && username.len() <= crate::MAX_USERNAME_LEN,
				Error::<T>::InvalidUsernameLength
			);

			// Convert the username to lowercase
			let lower_username = Self::to_lowercase(username.clone());

			// Ensure the username is not already taken
			ensure!(
				!Usernames::<T>::contains_key(&lower_username),
				Error::<T>::UsernameAlreadyTaken
			);

			// Ensure the user does not already have a username set
			ensure!(!AccountUsernames::<T>::contains_key(&account), Error::<T>::UsernameAlreadySet);

			// Store the lowercase username and map it to the account
			Usernames::<T>::insert(lower_username.clone(), &account);
			AccountUsernames::<T>::insert(&account, lower_username.clone());

			// Emit an event
			Self::deposit_event(Event::UsernameSet(account, username));
			Ok(pays.into())
		}

		/// Set the Data Public Key for an account
		#[pallet::call_index(3)]
		#[pallet::weight((crate::key_admin_weight::<T>(), Pays::Yes))]
		pub fn set_data_public_key(
			origin: OriginFor<T>,
			account: T::AccountId,
			key: Vec<u8>,
		) -> DispatchResultWithPostInfo {
			let pays = Self::ensure_key_admin(origin)?;

			// Strip "0x" prefix if present
			let stripped_key = Self::strip_prefix(key.clone());

			// Validate that the key is valid hex
			if !Self::is_valid_hex(&stripped_key) {
				return Err(Error::<T>::InvalidHexString.into());
			}
			Self::ensure_key_len(&stripped_key)?;

			// Store the data public key
			DataPublicKeys::<T>::insert(&account, stripped_key);

			// Emit an event
			Self::deposit_event(Event::DataPublicKeySet(account));
			Ok(pays.into())
		}

		#[pallet::call_index(4)]
		#[pallet::weight((crate::key_admin_weight::<T>(), Pays::Yes))]
		pub fn set_message_public_key(
			origin: OriginFor<T>,
			account: T::AccountId,
			key: Vec<u8>,
		) -> DispatchResultWithPostInfo {
			let pays = Self::ensure_key_admin(origin)?;

			// Strip "0x" prefix if present
			let stripped_key = Self::strip_prefix(key.clone());

			// Validate that the key is valid hex
			if !Self::is_valid_hex(&stripped_key) {
				return Err(Error::<T>::InvalidHexString.into());
			}
			Self::ensure_key_len(&stripped_key)?;

			// Store the message public key
			MessagePublicKeys::<T>::insert(&account, stripped_key);

			// Emit an event
			Self::deposit_event(Event::MessagePublicKeySet(account));
			Ok(pays.into())
		}

		/// Update the account profile for the user.
		#[pallet::call_index(5)]
		#[pallet::weight((crate::key_admin_weight::<T>(), Pays::Yes))]
		pub fn force_update_account_profile(
			origin: OriginFor<T>,
			account: T::AccountId,
			node_id: Vec<u8>,
			encryption_key: Vec<u8>,
		) -> DispatchResultWithPostInfo {
			let pays = Self::ensure_key_admin(origin)?;
			Self::ensure_key_len(&encryption_key)?;
			Self::ensure_node_id_len(&node_id)?;

			// Create or update the account profile
			let profile = AccountProfile { node_id, encryption_key };
			AccountProfiles::<T>::insert(&account, profile);

			// Emit an event (optional)
			Self::deposit_event(Event::AccountProfileUpdated(account));
			Ok(pays.into())
		}

		#[pallet::call_index(6)]
		#[pallet::weight((crate::unbenchmarked_weight::<T>(), Pays::Yes))]
		pub fn set_account_profile(
			origin: OriginFor<T>,
			node_id: Vec<u8>,
			encryption_key: Vec<u8>,
			challenge_bytes: Vec<u8>,
			signature: Vec<u8>,
			public_key: Vec<u8>,
			node_id_hex: Vec<u8>,
		) -> DispatchResult {
			let who = ensure_signed(origin)?;

			// Get the main account if this is a proxy, otherwise use the account itself
			let main_account =
				if let Some(primary) = pallet_arion::Pallet::<T>::get_primary_account(&who)? {
					primary
				} else {
					who.clone()
				};

			// Check if the node is registered
			let node_info =
				pallet_registration::Pallet::<T>::get_registered_node_for_owner(&main_account)
					.ok_or(Error::<T>::NodeNotRegistered)?;

			Self::ensure_key_len(&encryption_key)?;
			Self::ensure_node_id_len(&node_id)?;
			// Every input is bounded before it is hashed, decoded or logged.
			Self::ensure_node_id_len(&node_id_hex)?;
			ensure!(challenge_bytes.len() <= crate::MAX_CHALLENGE_LEN, Error::<T>::InvalidChallenge);
			if signature.len() != 64 || public_key.len() != 32 {
				return Err(Error::<T>::InvalidSignature.into());
			}

			// --- Decode & check the challenge ---
			log::debug!("Challenge bytes: {:?}", challenge_bytes);
			// The whole challenge must decode: no trailing bytes the signature also covers.
			let ch: AccountProfileChallenge<T::AccountId, BlockNumberFor<T>> =
				codec::DecodeAll::decode_all(&mut &challenge_bytes[..])
					.map_err(|_| Error::<T>::InvalidChallenge)?;
			log::info!("Challenge decoded: {:?}", ch);

			const EXPECTED_DOMAIN: [u8; 24] = *b"HIPPIUS::PROFILE::v1\0\0\0\0";
			ensure!(ch.domain == EXPECTED_DOMAIN, Error::<T>::InvalidChallenge);
			log::info!("Challenge domain: {:?}", ch.domain);
			ensure!(ch.account == who, Error::<T>::InvalidChallenge);
			log::info!("Challenge account: {:?}", ch.account);
			ensure!(
				ch.expires_at >= <frame_system::Pallet<T>>::block_number(),
				Error::<T>::ChallengeExpired
			);
			log::info!("Challenge expires at: {:?}", ch.expires_at);
			ensure!(ch.genesis_hash == Self::genesis_hash_bytes(), Error::<T>::InvalidChallenge);
			log::info!("Challenge genesis hash: {:?}", ch.genesis_hash);

			let node_id_bytes =
				Self::hex_to_bytes(&node_id_hex).map_err(|_| Error::<T>::InvalidHexString)?;
			log::info!("Node ID bytes: {:?}", node_id_bytes);
			ensure!(
				ch.node_id_hash == Self::blake256(&node_id_bytes),
				Error::<T>::InvalidChallenge
			);
			log::info!("Challenge node ID hash: {:?}", ch.node_id_hash);
			let ch_hash = Self::blake256(&challenge_bytes);
			// Checked before any eviction, so a challenge can't be evicted and then replayed in the
			// same call.
			ensure!(!UsedChallenges::<T>::contains_key(ch_hash), Error::<T>::ChallengeReused);
			ensure!(public_key == node_id_bytes, Error::<T>::InvalidSignature);
			// The stored node id must name the key the signature covers, as raw bytes or hex.
			ensure!(
				node_id == node_id_bytes
					|| Self::hex_to_bytes(&node_id).map_or(false, |b| b == node_id_bytes),
				Error::<T>::NodeIdMismatch
			);
			// Post-quantum (#99): this Ed25519 check proves the node's network identity key
			// agrees. Control of the account comes from the extrinsic signature (ML-DSA-65
			// once bound), so it stays Ed25519. (Signature and key lengths are checked up front.)
			Self::verify_ed25519(&challenge_bytes, &signature, &public_key)?;

			// Mark challenge used (replay protection)
			Self::record_used_challenge(ch_hash, ch.expires_at);

			// Create or update the account profile
			let profile = AccountProfile { node_id, encryption_key };
			AccountProfiles::<T>::insert(&who, profile);

			// Emit an event (optional)
			Self::deposit_event(Event::AccountProfileSet(who));
			Ok(())
		}
	}

	impl<T: Config> Pallet<T> {
		/// Who may set keys, usernames or profiles for an account: Root, or a trusted validator
		/// ([`pallet_utils::TRUSTED_VALIDATORS`], directly or through its proxy) that is also
		/// registered as a `Validator` node. An encryption key set here decides who can read data
		/// encrypted to that account, so a node type check alone (open to any SN75 permit holder
		/// since HIP-01) is not enough. Returns the fee to charge on success.
		fn ensure_key_admin(origin: OriginFor<T>) -> Result<Pays, DispatchError> {
			let Some(who) = ensure_signed_or_root(origin)? else {
				return Ok(Pays::No);
			};
			// The trusted validator `who` acts as: itself, or one it holds an unrestricted proxy of.
			// Checked against each trusted validator's own proxy list, not a reverse lookup that
			// another validator could redirect by naming `who` as its delegate.
			let main_account = if pallet_utils::is_trusted_validator(&who) {
				who.clone()
			} else {
				// The first trusted validator that `who` is an unrestricted proxy of and that is
				// registered as a Validator node: one that was deregistered or rotated out
				// doesn't hide another that `who` also acts for.
				Self::trusted_validators()
					.into_iter()
					.find(|trusted| Self::is_unrestricted_proxy(trusted, &who) && Self::is_validator_node(trusted))
					.ok_or(Error::<T>::NotAuthorized)?
			};
			let node_info =
				pallet_registration::Pallet::<T>::get_registered_node_for_owner(&main_account)
					.ok_or(Error::<T>::NodeNotRegistered)?;
			ensure!(
				node_info.node_type == pallet_registration::NodeType::Validator,
				Error::<T>::InvalidNodeType
			);
			Ok(crate::validator_fee(&who, &main_account))
		}

		fn ensure_key_len(key: &[u8]) -> DispatchResult {
			ensure!(
				!key.is_empty() && key.len() <= crate::MAX_ENCRYPTION_KEY_LEN,
				Error::<T>::InvalidEncryptionKeyLength
			);
			Ok(())
		}

		fn ensure_node_id_len(node_id: &[u8]) -> DispatchResult {
			ensure!(
				!node_id.is_empty() && node_id.len() <= crate::MAX_NODE_ID_LEN,
				Error::<T>::InvalidNodeIdLength
			);
			Ok(())
		}

		/// Records a used challenge. At [`MAX_USED_CHALLENGES`], evicts one entry first: the
		/// first in storage order (hashed, so effectively arbitrary), as before, but with one
		/// key read instead of counting the whole map on every call.
		pub fn record_used_challenge(hash: H256, expires_at: BlockNumberFor<T>) {
			if UsedChallengeCount::<T>::get() >= MAX_USED_CHALLENGES {
				if let Some(evicted) = UsedChallenges::<T>::iter_keys().next() {
					UsedChallenges::<T>::remove(evicted);
					UsedChallengeCount::<T>::mutate(|n| *n = n.saturating_sub(1));
				}
			}
			UsedChallenges::<T>::insert(hash, expires_at);
			UsedChallengeCount::<T>::mutate(|n| *n = n.saturating_add(1));
		}

		// Utility function to check if a byte vector is valid hex
		fn is_valid_hex(data: &[u8]) -> bool {
			// Accept all byte arrays as valid since we're dealing with raw bytes
			// true
			data.iter().all(|&c| {
				(c >= b'0' && c <= b'9') || (c >= b'a' && c <= b'f') || (c >= b'A' && c <= b'F')
			})
		}

		// Function to strip "0x" prefix from hex strings
		fn strip_prefix(data: Vec<u8>) -> Vec<u8> {
			if data.len() >= 2 && data[0] == b'0' && data[1] == b'x' {
				return data[2..].to_vec();
			}
			data
		}

		// Convert a byte vector to lowercase
		fn to_lowercase(data: Vec<u8>) -> Vec<u8> {
			data.into_iter()
				.map(|c| if c.is_ascii_uppercase() { c.to_ascii_lowercase() } else { c })
				.collect()
		}

		fn blake256(data: &[u8]) -> H256 {
			H256::from(sp_io::hashing::blake2_256(data))
		}

		/// `who` (or the main account it is a proxy of) owns a registered Validator node. For
		/// calls that write `who`'s own items or username. Returns the fee: see [`Self::own_call_fee`].
		fn ensure_validator_node(who: &T::AccountId) -> Result<Pays, DispatchError> {
			let main_account = pallet_arion::Pallet::<T>::get_primary_account(who)?
				.unwrap_or_else(|| who.clone());
			let node_info =
				pallet_registration::Pallet::<T>::get_registered_node_for_owner(&main_account)
					.ok_or(Error::<T>::NodeNotRegistered)?;
			ensure!(
				node_info.node_type == pallet_registration::NodeType::Validator,
				Error::<T>::InvalidNodeType
			);
			Ok(Self::own_call_fee(who, &main_account))
		}

		/// The fee for a call `who` makes for itself, where `main_account` is the account
		/// `get_primary_account` found for it (any proxy type, any delay). Refunded only if `who`
		/// is a trusted validator, or holds an unrestricted, undelayed proxy of the trusted
		/// validator `main_account` (the rule [`Self::ensure_key_admin`] uses): being listed as
		/// some delegate of a trusted validator is not enough.
		fn own_call_fee(who: &T::AccountId, main_account: &T::AccountId) -> Pays {
			if pallet_utils::is_trusted_validator(who)
				|| (main_account != who
					&& pallet_utils::is_trusted_validator(main_account)
					&& Self::is_unrestricted_proxy(main_account, who))
			{
				Pays::No
			} else {
				Pays::Yes
			}
		}

		/// `who` owns a registered node of type Validator.
		fn is_validator_node(who: &T::AccountId) -> bool {
			pallet_registration::Pallet::<T>::get_registered_node_for_owner(who)
				.map_or(false, |n| n.node_type == pallet_registration::NodeType::Validator)
		}

		/// [`pallet_utils::TRUSTED_VALIDATORS`] as accounts.
		fn trusted_validators() -> Vec<T::AccountId> {
			use sp_core::crypto::{AccountId32, Ss58Codec};
			pallet_utils::TRUSTED_VALIDATORS
				.iter()
				.filter_map(|ss58| AccountId32::from_ss58check(ss58).ok())
				.filter_map(|a| T::AccountId::decode(&mut AsRef::<[u8]>::as_ref(&a)).ok())
				.collect()
		}

		/// Whether `delegate` holds an `Any` (unrestricted) proxy of `real` with no
		/// announcement delay. Only such a proxy acts with a trusted validator's authority here;
		/// a filtered or delayed proxy does not.
		fn is_unrestricted_proxy(real: &T::AccountId, delegate: &T::AccountId) -> bool {
			use pallet_registration::ProxyTypeCompat;
			// The delegate rule (`pallet_proxy::DelegateCheck`) applies here too: a PQ-bound
			// validator's classical delegate must not act for it.
			<<T as pallet_proxy::Config>::DelegateCheck as pallet_proxy::DelegateCheck<T::AccountId>>::can_act_for(
				delegate, real,
			) && pallet_proxy::Pallet::<T>::proxies(real).0.iter().any(|d| {
				&d.delegate == delegate && d.proxy_type.is_any() && d.delay == Default::default()
			})
		}

		fn hex_to_bytes(hex: &[u8]) -> Result<Vec<u8>, Error<T>> {
			let hex_str = core::str::from_utf8(hex).map_err(|_| Error::<T>::InvalidHexString)?;
			let hex_str = hex_str.strip_prefix("0x").unwrap_or(hex_str);

			// Check if empty
			if hex_str.is_empty() {
				return Err(Error::<T>::InvalidHexString);
			}

			// Check if valid hex characters
			if !hex_str.chars().all(|c| c.is_ascii_hexdigit()) {
				return Err(Error::<T>::InvalidHexString);
			}

			// Check for even length (required for hex to bytes conversion)
			if hex_str.len() % 2 != 0 {
				return Err(Error::<T>::InvalidHexString);
			}

			// Convert hex to bytes
			let bytes = (0..hex_str.len())
				.step_by(2)
				.map(|i| {
					u8::from_str_radix(&hex_str[i..i + 2], 16)
						.map_err(|_| Error::<T>::InvalidHexString)
				})
				.collect::<Result<Vec<u8>, Error<T>>>()?;

			Ok(bytes)
		}

		fn genesis_hash_bytes() -> [u8; 32] {
			// block 0 hash
			let zero_block: BlockNumberFor<T> = 0u32.into();
			let h = <frame_system::Pallet<T>>::block_hash(zero_block);
			let mut out = [0u8; 32];
			out.copy_from_slice(h.as_ref());
			out
		}

		fn verify_ed25519(msg: &[u8], sig: &[u8], pk: &[u8]) -> DispatchResult {
			if sig.len() != 64 || pk.len() != 32 {
				return Err(Error::<T>::InvalidSignature.into());
			}

			ensure!(
				sp_io::crypto::ed25519_verify(
					&sp_core::ed25519::Signature::from_raw(
						<[u8; 64]>::try_from(sig).unwrap_or([0u8; 64]),
					),
					msg,
					&sp_core::ed25519::Public::from_raw(
						<[u8; 32]>::try_from(pk).unwrap_or([0u8; 32])
					),
				),
				Error::<T>::InvalidSignature
			);

			Ok(())
		}
	}
}

pub mod migrations {
	//! Storage migrations for pallet-account-profile.

	use super::pallet::{Config, Pallet, UsedChallengeCount, UsedChallenges};
	use frame_support::{
		migrations::VersionedMigration,
		traits::{Get, UncheckedOnRuntimeUpgrade},
		weights::Weight,
	};
	#[cfg(feature = "try-runtime")]
	use sp_std::vec::Vec;

	pub struct InitUsedChallengeCountInner<T>(core::marker::PhantomData<T>);

	impl<T: Config> UncheckedOnRuntimeUpgrade for InitUsedChallengeCountInner<T> {
		/// Counts the existing entries once (at most ~1,000: the old code kept the map at that
		/// size). Mainnet had none on 2026-12-11.
		fn on_runtime_upgrade() -> Weight {
			let n = UsedChallenges::<T>::iter_keys().count() as u32;
			UsedChallengeCount::<T>::put(n);
			log::info!(target: "account-profile", "UsedChallengeCount initialised to {n}");
			T::DbWeight::get().reads_writes(n as u64 + 1, 1)
		}

		#[cfg(feature = "try-runtime")]
		fn post_upgrade(_: Vec<u8>) -> Result<(), frame_support::sp_runtime::TryRuntimeError> {
			frame_support::ensure!(
				UsedChallengeCount::<T>::get() as usize == UsedChallenges::<T>::iter_keys().count(),
				"UsedChallengeCount does not match UsedChallenges"
			);
			Ok(())
		}
	}

	/// v0 -> v1: initialise `UsedChallengeCount`.
	pub type InitUsedChallengeCount<T> = VersionedMigration<
		0,
		1,
		InitUsedChallengeCountInner<T>,
		Pallet<T>,
		<T as frame_system::Config>::DbWeight,
	>;
}
