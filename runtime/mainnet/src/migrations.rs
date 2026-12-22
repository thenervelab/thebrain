use super::*;
use frame_support::traits::{GetStorageVersion, OnRuntimeUpgrade, StorageVersion};
use frame_support::StorageHasher;
use parity_scale_codec::{Decode, Encode, MaxEncodedLen};
use sp_runtime::{BoundToRuntimeAppPublic, RuntimeAppPublic, RuntimeDebug};

/// Old session keys structure.
///
/// This struct represents the session keys used in the previous version of the runtime.
/// It includes keys for Grandpa, Babe, ImOnline, and Role.
#[derive(PartialEq, Eq, Clone, RuntimeDebug, Encode, Decode, MaxEncodedLen)]
pub struct OldSessionKeys {
	/// Grandpa key.
	pub grandpa: <Grandpa as BoundToRuntimeAppPublic>::Public,
	/// Babe key.
	pub babe: <Babe as BoundToRuntimeAppPublic>::Public,
	/// ImOnline key.
	pub im_online: pallet_im_online::sr25519::AuthorityId,
	/// Role key.
	pub role: pallet_im_online::sr25519::AuthorityId,
}

impl OpaqueKeys for OldSessionKeys {
	type KeyTypeIdProviders = ();

	/// Return the key IDs of the old session keys.
	fn key_ids() -> &'static [KeyTypeId] {
		&[
			<<Grandpa as BoundToRuntimeAppPublic>::Public>::ID,
			<<Babe as BoundToRuntimeAppPublic>::Public>::ID,
			sp_core::crypto::key_types::IM_ONLINE,
			hippius_crypto_primitives::ROLE_KEY_TYPE,
		]
	}

	/// Get the raw byte representation of a key based on its KeyTypeId.
	fn get_raw(&self, i: KeyTypeId) -> &[u8] {
		match i {
			<<Grandpa as BoundToRuntimeAppPublic>::Public>::ID => self.grandpa.as_ref(),
			<<Babe as BoundToRuntimeAppPublic>::Public>::ID => self.babe.as_ref(),
			sp_core::crypto::key_types::IM_ONLINE => self.im_online.as_ref(),
			hippius_crypto_primitives::ROLE_KEY_TYPE => self.role.as_ref(),
			_ => &[],
		}
	}
}

/// Transform function to convert old session keys to the new session keys structure.
///
/// This function is used during the runtime upgrade to transform the old session keys into
/// the new session keys structure.
fn transform_session_keys(_val: AccountId, old: OldSessionKeys) -> SessionKeys {
	SessionKeys { grandpa: old.grandpa, babe: old.babe, im_online: old.im_online }
}

/// Runtime upgrade for migrating session keys.
///
/// This struct implements the `OnRuntimeUpgrade` trait and performs the migration of session keys
/// from the old structure (`OldSessionKeys`) to the new structure (`SessionKeys`).
pub struct MigrateSessionKeys<T>(sp_std::marker::PhantomData<T>);

impl<T: pallet_session::Config> OnRuntimeUpgrade for MigrateSessionKeys<T> {
	/// Perform the runtime upgrade.
	///
	/// This function upgrades the session keys by transforming them from the old structure to the
	/// new structure using the `transform_session_keys` function. It reads and writes to the
	/// database as needed.
	fn on_runtime_upgrade() -> Weight {
		Session::upgrade_keys::<OldSessionKeys, _>(transform_session_keys);
		T::DbWeight::get().reads_writes(10, 10)
	}
}

/// Migration to remove pallet_ip, pallet_container_registry, and the LinkedNodes
/// storage item from pallet_registration.
///
/// The pallet prefix must match the name used in construct_runtime! exactly:
///   - `PalletIp`          (for `PalletIp: pallet_ip = 74`)
///   - `ContainerRegistry` (for `ContainerRegistry: pallet_container_registry = 69`)
///   - `Registration`      (for `Registration: pallet_registration = 53`)
///     → only the `LinkedNodes` storage item prefix is cleared.
///
/// Run this in the same upgrade where you remove the two pallets and the storage item.
pub struct RemoveIpAndContainerRegistryPallets<T>(sp_std::marker::PhantomData<T>);

impl<T: frame_system::Config> OnRuntimeUpgrade for RemoveIpAndContainerRegistryPallets<T> {
	fn on_runtime_upgrade() -> Weight {
		let mut weight = T::DbWeight::get().reads(0);

		// ── Clear pallet_ip storage (pallet name in construct_runtime: "PalletIp") ──
		// Clears: AvailableHypervisorIps, AvailableClientIps, AvailableStorageMinerIps,
		//         VmAvailableIps, AssignedVmIps, AssignedClientIps,
		//         IpToRole (map), RoleToIp (map), IpReleaseRequests
		let removed_ip = frame_support::storage::unhashed::clear_prefix(b"PalletIp", None, None);
		log::info!(
			target: "runtime::migration",
			"RemoveIpAndContainerRegistryPallets: cleared {} keys from PalletIp",
			removed_ip.backend,
		);
		weight = weight.saturating_add(T::DbWeight::get().writes(removed_ip.backend as u64));

		// ── Clear pallet_container_registry storage (pallet name: "ContainerRegistry") ──
		// Clears: NextSpaceId, Spaces, ManifestDigests, DigestInfoStorage, ImageDigestToCid
		let removed_cr =
			frame_support::storage::unhashed::clear_prefix(b"ContainerRegistry", None, None);
		log::info!(
			target: "runtime::migration",
			"RemoveIpAndContainerRegistryPallets: cleared {} keys from ContainerRegistry",
			removed_cr.backend,
		);
		weight = weight.saturating_add(T::DbWeight::get().writes(removed_cr.backend as u64));

		let removed_notifications =
			frame_support::storage::unhashed::clear_prefix(b"Notifications", None, None);
		log::info!(
			target: "runtime::migration",
			"RemoveIpAndContainerRegistryPallets: cleared {} keys from Notifications",
			removed_notifications.backend,
		);
		weight =
			weight.saturating_add(T::DbWeight::get().writes(removed_notifications.backend as u64));

		let removed_ipfs =
			frame_support::storage::unhashed::clear_prefix(b"IpfsPallet", None, None);
		log::info!(
			target: "runtime::migration",
			"RemoveIpAndContainerRegistryPallets: cleared {} keys from IpfsPallet",
			removed_ipfs.backend,
		);
		weight = weight.saturating_add(T::DbWeight::get().writes(removed_ipfs.backend as u64));
		// ── Clear LinkedNodes from pallet_registration (pallet name: "Registration") ──
		// Storage item: LinkedNodes<T> = StorageMap<Blake2_128Concat, Vec<u8>, Vec<Vec<u8>>>
		// The raw key prefix is: twox_128("Registration") ++ twox_128("LinkedNodes")
		// clear_prefix with the full two-part prefix targets only this specific map.
		let reg_linked_nodes_prefix = {
			use frame_support::StorageHasher;
			let mut p = frame_support::Twox128::hash(b"Registration").to_vec();
			p.extend_from_slice(&frame_support::Twox128::hash(b"LinkedNodes"));
			p
		};
		let removed_ln =
			frame_support::storage::unhashed::clear_prefix(&reg_linked_nodes_prefix, None, None);
		log::info!(
			target: "runtime::migration",
			"RemoveIpAndContainerRegistryPallets: cleared {} keys from Registration::LinkedNodes",
			removed_ln.backend,
		);
		weight = weight.saturating_add(T::DbWeight::get().writes(removed_ln.backend as u64));

		weight
	}

	#[cfg(feature = "try-runtime")]
	fn pre_upgrade() -> Result<sp_std::vec::Vec<u8>, sp_runtime::TryRuntimeError> {
		let has_sub_account = sp_io::storage::next_key(b"SubAccount")
			.filter(|k| k.starts_with(b"SubAccount"))
			.is_some();
		let cr_has = sp_io::storage::next_key(b"ContainerRegistry")
			.filter(|k| k.starts_with(b"ContainerRegistry"))
			.is_some();
		let notifications_has = sp_io::storage::next_key(b"Notifications")
			.filter(|k| k.starts_with(b"Notifications"))
			.is_some();
		let ipfs_has = sp_io::storage::next_key(b"IpfsPallet")
			.filter(|k| k.starts_with(b"IpfsPallet"))
			.is_some();
		log::info!(
			target: "runtime::migration",
			"pre_upgrade: SubAccount has_keys={}, ContainerRegistry has_keys={}, Notifications has_keys={}",
			has_sub_account, cr_has, notifications_has
		);
		Ok(sp_std::vec::Vec::new())
	}

	#[cfg(feature = "try-runtime")]
	fn post_upgrade(_state: sp_std::vec::Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
		let has_sub_account_still = sp_io::storage::next_key(b"SubAccount")
			.map(|k| k.starts_with(b"SubAccount"))
			.unwrap_or(false);
		let cr_still = sp_io::storage::next_key(b"ContainerRegistry")
			.map(|k| k.starts_with(b"ContainerRegistry"))
			.unwrap_or(false);
		let notifications_still = sp_io::storage::next_key(b"Notifications")
			.map(|k| k.starts_with(b"Notifications"))
			.unwrap_or(false);
		let ipfs_still = sp_io::storage::next_key(b"IpfsPallet")
			.map(|k| k.starts_with(b"IpfsPallet"))
			.unwrap_or(false);
		frame_support::ensure!(
			!has_sub_account_still,
			"post_upgrade: SubAccount storage was NOT fully cleared!"
		);
		frame_support::ensure!(
			!cr_still,
			"post_upgrade: ContainerRegistry storage was NOT fully cleared!"
		);
		log::info!(
			target: "runtime::migration",
			"post_upgrade: SubAccount and ContainerRegistry successfully cleared."
		);
		Ok(())
	}
}

/// Migration: copy `Registration::ColdkeyNodeRegistration` (legacy full `NodeInfo`) into
/// `Registration::ColdkeyNodeRegistrationV2` (minimal `ColdkeyNodeInfoLite`), then clear the legacy map.
pub struct MigrateColdkeyNodeRegistrationToV2<T>(sp_std::marker::PhantomData<T>);

impl<T> OnRuntimeUpgrade for MigrateColdkeyNodeRegistrationToV2<T>
where
	T: frame_system::Config + pallet_registration::Config,
{
	fn on_runtime_upgrade() -> Weight {
		let mut reads: u64 = 0;
		let mut writes: u64 = 0;

		// Copy all legacy rows into v2
		for (node_id, maybe) in pallet_registration::ColdkeyNodeRegistration::<T>::iter() {
			reads = reads.saturating_add(1);
			if let Some(info) = maybe {
				let owner = info.owner.clone();
				let lite = pallet_registration::ColdkeyNodeInfoLite {
					node_id: node_id.clone(),
					node_type: info.node_type,
					status: info.status,
					registered_at: info.registered_at,
					owner,
				};
				pallet_registration::ColdkeyNodeRegistrationV2::<T>::insert(
					node_id.clone(),
					Some(lite),
				);
				pallet_registration::OwnerToNode::<T>::mutate(&info.owner, |nodes_opt| {
					let nodes = nodes_opt.get_or_insert_with(Vec::new);
					if !nodes.iter().any(|n| n == &node_id) {
						nodes.push(node_id);
					}
				});
				writes = writes.saturating_add(2);
			}
		}

		// Clear legacy ColdkeyNodeRegistration storage prefix.
		// Raw prefix: twox_128("Registration") ++ twox_128("ColdkeyNodeRegistration")
		let legacy_prefix = {
			let mut p = frame_support::Twox128::hash(b"Registration").to_vec();
			p.extend_from_slice(&frame_support::Twox128::hash(b"ColdkeyNodeRegistration"));
			p
		};
		let removed = frame_support::storage::unhashed::clear_prefix(&legacy_prefix, None, None);
		writes = writes.saturating_add(removed.backend as u64);

		// Clear legacy NodeRegistration storage prefix too.
		// Raw prefix: twox_128("Registration") ++ twox_128("NodeRegistration")
		let node_reg_prefix = {
			let mut p = frame_support::Twox128::hash(b"Registration").to_vec();
			p.extend_from_slice(&frame_support::Twox128::hash(b"NodeRegistration"));
			p
		};
		let removed_node_reg =
			frame_support::storage::unhashed::clear_prefix(&node_reg_prefix, None, None);
		writes = writes.saturating_add(removed_node_reg.backend as u64);

		T::DbWeight::get().reads_writes(reads, writes)
	}
}

/// Move Drive/S3 per-user file usage from `Arion` to `Marketplace`, then clear legacy HCFS maps on
/// `Arion`.
///
/// `construct_runtime!` pallet names must match: `Arion`, `Marketplace`. Storage item names must
/// match the FRAME-generated metadata names (`UserTotalDriveFilesSize`, etc.).
pub struct MigrateArionUserBackendFileUsageToMarketplace<T>(sp_std::marker::PhantomData<T>);

impl<T: frame_system::Config> OnRuntimeUpgrade
	for MigrateArionUserBackendFileUsageToMarketplace<T>
{
	fn on_runtime_upgrade() -> Weight {
		use frame_support::storage::migration::move_storage_from_pallet;

		const OLD_PALLET: &[u8] = b"Arion";
		const NEW_PALLET: &[u8] = b"Marketplace";

		for storage in [
			b"UserTotalDriveFilesSize".as_ref(),
			b"UserTotalDriveFilesCount",
			b"UserTotalS3FilesSize",
			b"UserTotalS3FilesCount",
		] {
			move_storage_from_pallet(storage, OLD_PALLET, NEW_PALLET);
		}

		let mut weight = T::DbWeight::get().reads_writes(4, 4);

		for hcfs in [b"UserTotalHCFSFilesSize".as_ref(), b"UserTotalHCFSFilesCount"] {
			let mut prefix = frame_support::Twox128::hash(OLD_PALLET).to_vec();
			prefix.extend_from_slice(&frame_support::Twox128::hash(hcfs));
			let removed = frame_support::storage::unhashed::clear_prefix(&prefix, None, None);
			log::info!(
				target: "runtime::migration",
				"MigrateArionUserBackendFileUsageToMarketplace: cleared {} keys from Arion::{}",
				removed.backend,
				core::str::from_utf8(hcfs).unwrap_or("<non-utf8>"),
			);
			weight = weight.saturating_add(T::DbWeight::get().writes(removed.backend as u64));
		}

		// `move_storage_from_pallet` cost scales with entries; use a conservative budget.
		weight.saturating_add(T::DbWeight::get().reads_writes(50_000, 100_000))
	}
}

/// Backfill `Registration::OwnerToNode` from existing `ColdkeyNodeRegistrationV2` rows.
pub struct BackfillOwnerToNode<T>(sp_std::marker::PhantomData<T>);

impl<T> OnRuntimeUpgrade for BackfillOwnerToNode<T>
where
	T: frame_system::Config + pallet_registration::Config,
{
	fn on_runtime_upgrade() -> Weight {
		let mut reads: u64 = 0;
		let mut writes: u64 = 0;

		for (node_id, maybe_info) in pallet_registration::ColdkeyNodeRegistrationV2::<T>::iter() {
			reads = reads.saturating_add(1);
			if let Some(info) = maybe_info {
				let owner = info.owner;
				let mut inserted = false;
				pallet_registration::OwnerToNode::<T>::mutate(&owner, |nodes_opt| {
					let nodes = nodes_opt.get_or_insert_with(Vec::new);
					if !nodes.iter().any(|n| n == &node_id) {
						nodes.push(node_id);
						inserted = true;
					}
				});
				if inserted {
					writes = writes.saturating_add(1);
				}
			}
		}

		T::DbWeight::get().reads_writes(reads, writes)
	}
}

/// One-shot activation of the miner-payment bank: whitelists the arion and
/// marketplace pallet accounts as bank requesters and seeds the bank with the
/// alpha backing of batches deposited before the upgrade (their backing still
/// sits on the marketplace sudo account — the old runtime had no routing).
/// Guarded on the hippocampus storage version, so it runs exactly once and a
/// later requester removal cannot make a subsequent upgrade re-seed. A
/// genesis-built chain never runs it at all — FRAME stamps the version during
/// `on_genesis` — which is why new chains whitelist through the pallet's
/// genesis config instead.
pub struct ActivateMinerPaymentBank<T>(sp_std::marker::PhantomData<T>);

impl<T> OnRuntimeUpgrade for ActivateMinerPaymentBank<T>
where
	T: pallet_hippocampus::Config + pallet_marketplace::Config + pallet_arion::Config,
{
	fn on_runtime_upgrade() -> Weight {
		use sp_runtime::SaturatedConversion;

		let arion = pallet_arion::Pallet::<T>::account_id();
		let marketplace = pallet_marketplace::Pallet::<T>::account_id();

		// One-shot guard on the pallet's storage version, not on whitelist
		// contents. The body below moves real funds from sudo and increments
		// TotalUndistributedBacking, so it must never run twice — and an admin
		// removing a requester (a normal operation) would make any
		// whitelist-derived "already ran" inference re-seed.
		if pallet_hippocampus::Pallet::<T>::on_chain_storage_version() >= 1 {
			return T::DbWeight::get().reads(1);
		}
		StorageVersion::new(1).put::<pallet_hippocampus::Pallet<T>>();
		pallet_hippocampus::WhitelistedRequesters::<T>::insert(&arion, ());
		pallet_hippocampus::WhitelistedRequesters::<T>::insert(&marketplace, ());
		// One version read above; version write plus the two whitelist inserts.
		let mut reads = 1u64;
		let mut writes = 3u64;

		// No withdrawal caps are seeded. A cap of `u128::MAX` is indistinguishable
		// from no cap, so writing one would only cost storage and suggest a
		// protection that is not there. Set a real per-call cap with
		// `hippocampus.set_requester_cap` if one is ever wanted.

		// Batches deposited before this upgrade never routed their backing to
		// the bank. Seed it from sudo in one transfer; if that cannot be done
		// (no key, underfunded sudo), mark every batch unbacked instead so
		// release and chargeback accounting stays conservative.
		let mut outstanding: u128 = 0;
		for (_, batch) in pallet_marketplace::Batches::<T>::iter() {
			outstanding = outstanding
				.saturating_add(batch.remaining_alpha)
				.saturating_add(batch.pending_alpha);
			reads = reads.saturating_add(1);
		}
		if outstanding == 0 {
			return T::DbWeight::get().reads_writes(reads, writes);
		}
		let seeded = match pallet_marketplace::Pallet::<T>::sudo_key() {
			Some(sudo) => match pallet_hippocampus::Pallet::<T>::deposit_from(
				&sudo,
				outstanding.saturated_into(),
				pallet_hippocampus::DepositType::MarketplaceRevenue,
			) {
				Ok(()) => true,
				Err(e) => {
					log::warn!(
						target: "runtime::migration",
						"ActivateMinerPaymentBank: seeding {} backing from sudo failed: {:?}",
						outstanding,
						e
					);
					false
				},
			},
			None => {
				log::warn!(
					target: "runtime::migration",
					"ActivateMinerPaymentBank: no sudo key, {} backing not seeded",
					outstanding
				);
				false
			},
		};
		if seeded {
			pallet_marketplace::TotalUndistributedBacking::<T>::mutate(|t| {
				*t = t.saturating_add(outstanding)
			});
			writes = writes.saturating_add(2);
			log::info!(
				target: "runtime::migration",
				"ActivateMinerPaymentBank: seeded {} outstanding backing into the bank",
				outstanding
			);
		} else {
			for (id, batch) in pallet_marketplace::Batches::<T>::iter() {
				let amount = batch.remaining_alpha.saturating_add(batch.pending_alpha);
				if amount > 0 {
					pallet_marketplace::UnbackedBatchAlpha::<T>::insert(id, amount);
					writes = writes.saturating_add(1);
				}
			}
		}
		T::DbWeight::get().reads_writes(reads, writes)
	}
}

/// Stamps `Credits.AlphaPriceUpdatedAt` with the upgrade block when a price is
/// already set, so the price in force at upgrade time is not refused as stale
/// by `buy_credits` before the next `set_alpha_price`. It still ages out after
/// `MaxAlphaPriceAge` like any other price.
///
/// Guarded on the record itself rather than a storage version: once
/// `set_alpha_price` has written it, or this has, there is nothing left to do,
/// so leaving it in the tuple is harmless.
pub struct InitAlphaPriceUpdatedAt<T>(sp_std::marker::PhantomData<T>);

impl<T: pallet_credits::Config> OnRuntimeUpgrade for InitAlphaPriceUpdatedAt<T> {
	fn on_runtime_upgrade() -> Weight {
		if pallet_credits::AlphaPriceUpdatedAt::<T>::exists() {
			return T::DbWeight::get().reads(1);
		}
		if pallet_credits::AlphaPrice::<T>::get() == 0 {
			return T::DbWeight::get().reads(2);
		}
		let now = frame_system::Pallet::<T>::block_number();
		pallet_credits::AlphaPriceUpdatedAt::<T>::put(now);
		log::info!(
			target: "runtime::migration",
			"InitAlphaPriceUpdatedAt: stamped existing AlphaPrice at block {:?}",
			now
		);
		T::DbWeight::get().reads_writes(3, 1)
	}
}

/// Seed `pallet_arion::AdminAccounts` with the admin key that used to be hardcoded in
/// `ArionAdminMembers` (`5CVXqxb7mhFTtZVw5BJ8M2ujND9PFymSDxF8bkod6Sm4XJTW`), so admin
/// origins keep working across the upgrade. After this, rotate with root
/// `Arion::set_admin_accounts`. No-op once the storage is populated.
pub struct SeedArionAdminAccounts<T>(sp_std::marker::PhantomData<T>);

/// Raw public key of `5CVXqxb7mhFTtZVw5BJ8M2ujND9PFymSDxF8bkod6Sm4XJTW`.
pub const LEGACY_ARION_ADMIN: [u8; 32] =
	hex_literal::hex!("12ef6e514e80e9abb41db58632fb296eb5f9d97cf2ba791cfc45778186f3337d");

impl<T: pallet_arion::Config<AccountId = AccountId>> OnRuntimeUpgrade for SeedArionAdminAccounts<T> {
	fn on_runtime_upgrade() -> Weight {
		if !pallet_arion::AdminAccounts::<T>::get().is_empty() {
			return T::DbWeight::get().reads(1);
		}
		let admin: AccountId = LEGACY_ARION_ADMIN.into();
		match pallet_arion::Pallet::<T>::normalize_admins(sp_std::vec![admin]) {
			Ok(admins) => {
				pallet_arion::AdminAccounts::<T>::put(admins);
				log::info!(target: "runtime::migration", "SeedArionAdminAccounts: seeded legacy admin");
			},
			Err(_) => log::error!(target: "runtime::migration", "SeedArionAdminAccounts: seed failed"),
		}
		T::DbWeight::get().reads_writes(1, 1)
	}

	#[cfg(feature = "try-runtime")]
	fn post_upgrade(_state: sp_std::vec::Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
		frame_support::ensure!(
			!pallet_arion::AdminAccounts::<T>::get().is_empty(),
			"arion: AdminAccounts empty after seeding"
		);
		Ok(())
	}
}

/// Seeds `pallet_utils::ComputeScoringAuthorities` with the account the runtime hardcoded
/// before the set moved to storage, so the upgrade changes nothing until root rotates it.
/// Does nothing once the set is non-empty.
pub struct SeedComputeScoringAuthorities<T>(sp_std::marker::PhantomData<T>);

/// Raw public key of `5CP9wzk9G3kMdJmNyAsWGWVWDQE7Goe1dUvKtMv51EoXs563`.
pub const LEGACY_COMPUTE_SCORING_AUTHORITY: [u8; 32] =
	hex_literal::hex!("0e1240135b0cf1f7f19054dcc465bccc24de3df0d67bca34a69b5dea11f67d60");

impl<T: pallet_utils::Config<AccountId = AccountId>> OnRuntimeUpgrade
	for SeedComputeScoringAuthorities<T>
{
	fn on_runtime_upgrade() -> Weight {
		if !pallet_utils::ComputeScoringAuthorities::<T>::get().is_empty() {
			return T::DbWeight::get().reads(1);
		}
		let authority: AccountId = LEGACY_COMPUTE_SCORING_AUTHORITY.into();
		match pallet_utils::Pallet::<T>::normalize_authorities(sp_std::vec![authority]) {
			Ok(set) => {
				pallet_utils::ComputeScoringAuthorities::<T>::put(set);
				log::info!(target: "runtime::migration", "SeedComputeScoringAuthorities: seeded");
			},
			Err(_) => {
				log::error!(target: "runtime::migration", "SeedComputeScoringAuthorities: seed failed")
			},
		}
		T::DbWeight::get().reads_writes(1, 1)
	}

	#[cfg(feature = "try-runtime")]
	fn post_upgrade(_state: sp_std::vec::Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
		frame_support::ensure!(
			!pallet_utils::ComputeScoringAuthorities::<T>::get().is_empty(),
			"utils: ComputeScoringAuthorities empty after seeding"
		);
		Ok(())
	}
}

/// Moves queued slashes onto the new schedule when `SlashDeferDuration` drops from 10 to 7 eras.
///
/// A deferred slash is queued under `offence_era + defer + 1`, and when it is applied its offence
/// era is recomputed as `active_era - SlashDeferDuration`. A slash queued under the old value
/// would therefore be applied against the wrong era. This re-keys every queued slash from
/// `key` to `key - 3` (never earlier than the next era, so nothing is skipped), and drops the
/// empty entries `cancel_deferred_slash` leaves behind.
///
/// Runs once: a marker key is written after the first run, so later upgrades (and try-runtime's
/// idempotency pass) leave the queue alone. Remove from `Migrations` once spec 92026 is live.
pub struct RekeyQueuedSlashes<T>(sp_std::marker::PhantomData<T>);

const OLD_SLASH_DEFER_DURATION: u32 = 10;
// Left in state on purpose after this migration is removed: it's a single tiny value, and it
// keeps the migration a no-op if it is ever re-added. Clear it with `unhashed::kill` if you'd
// rather not keep it.
const SLASH_REKEY_DONE: &[u8] = b":hippius:migration:slash-defer-rekeyed:";

#[cfg(feature = "try-runtime")]
impl<T: pallet_staking::Config> RekeyQueuedSlashes<T> {
	fn queued() -> usize {
		pallet_staking::UnappliedSlashes::<T>::iter_values().map(|v| v.len()).sum()
	}
}

impl<T: pallet_staking::Config> OnRuntimeUpgrade for RekeyQueuedSlashes<T> {
	fn on_runtime_upgrade() -> Weight {
		let db = T::DbWeight::get();
		if frame_support::storage::unhashed::exists(SLASH_REKEY_DONE) {
			return db.reads(1);
		}
		let new_defer = <T as pallet_staking::Config>::SlashDeferDuration::get();
		let shift = OLD_SLASH_DEFER_DURATION.saturating_sub(new_defer);
		let active = pallet_staking::ActiveEra::<T>::get().map(|e| e.index).unwrap_or(0);

		let queued: sp_std::vec::Vec<_> = pallet_staking::UnappliedSlashes::<T>::drain().collect();
		let entries = queued.len() as u64;
		let mut moved = 0u64;
		for (key, slashes) in queued {
			if slashes.is_empty() {
				continue;
			}
			let new_key = key.saturating_sub(shift).max(active.saturating_add(1));
			pallet_staking::UnappliedSlashes::<T>::mutate(new_key, |q| q.extend(slashes));
			moved += 1;
		}
		frame_support::storage::unhashed::put(SLASH_REKEY_DONE, &true);
		log::info!(
			target: "runtime::migrations",
			"staking: re-keyed {moved} queued slash era(s) of {entries} for SlashDeferDuration {new_defer}"
		);
		db.reads_writes(2 + entries, 1 + entries + moved)
	}

	#[cfg(feature = "try-runtime")]
	fn pre_upgrade() -> Result<sp_std::vec::Vec<u8>, sp_runtime::TryRuntimeError> {
		Ok((Self::queued() as u64).encode())
	}

	#[cfg(feature = "try-runtime")]
	fn post_upgrade(state: sp_std::vec::Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
		let before = u64::decode(&mut &state[..]).map_err(|_| "staking: bad pre_upgrade state")?;
		frame_support::ensure!(
			Self::queued() as u64 == before,
			"staking: queued slashes lost or duplicated while re-keying"
		);
		let active = pallet_staking::ActiveEra::<T>::get().map(|e| e.index).unwrap_or(0);
		let max_key = active + <T as pallet_staking::Config>::SlashDeferDuration::get() + 1;
		frame_support::ensure!(
			pallet_staking::UnappliedSlashes::<T>::iter_keys().all(|k| k > active && k <= max_key),
			"staking: a queued slash is outside the new deferral window"
		);
		frame_support::ensure!(
			frame_support::storage::unhashed::exists(SLASH_REKEY_DONE),
			"staking: re-key marker not set"
		);
		Ok(())
	}
}

#[cfg(test)]
mod rekey_slashes_tests {
	use super::*;
	use pallet_staking::{ActiveEra, ActiveEraInfo, UnappliedSlash, UnappliedSlashes};

	fn slash(b: u8) -> UnappliedSlash<AccountId, Balance> {
		UnappliedSlash::default_from(AccountId::from([b; 32]))
	}

	#[test]
	fn rekeys_queued_slashes_once() {
		sp_io::TestExternalities::default().execute_with(|| {
			ActiveEra::<Runtime>::put(ActiveEraInfo { index: 100, start: None });
			// Queued under the old 10-era deferral: key = offence_era + 11.
			UnappliedSlashes::<Runtime>::insert(111, vec![slash(1)]); // offence era 100 -> 108
			UnappliedSlashes::<Runtime>::insert(104, vec![slash(2)]); // offence era 93 -> 101
			UnappliedSlashes::<Runtime>::insert(102, vec![slash(3)]); // would be 99, already past -> 101
			UnappliedSlashes::<Runtime>::insert(105, Vec::<UnappliedSlash<_, _>>::new()); // cancelled

			RekeyQueuedSlashes::<Runtime>::on_runtime_upgrade();

			let mut keys: Vec<_> = UnappliedSlashes::<Runtime>::iter_keys().collect();
			keys.sort();
			assert_eq!(keys, vec![101, 108]);
			assert_eq!(UnappliedSlashes::<Runtime>::get(101).len(), 2);
			assert_eq!(UnappliedSlashes::<Runtime>::get(108).len(), 1);

			// A second run (later upgrades, try-runtime's idempotency pass) changes nothing.
			RekeyQueuedSlashes::<Runtime>::on_runtime_upgrade();
			assert_eq!(UnappliedSlashes::<Runtime>::get(101).len(), 2);
			assert_eq!(UnappliedSlashes::<Runtime>::get(108).len(), 1);
		});
	}
}

/// Takes degraded nodes out of `Registration::OwnerToNode`. Degrading a node now does this (a
/// degraded node no longer counts as its owner's node); this cleans up nodes degraded before.
/// Idempotent, and only a few hundred nodes are registered; drop it after the upgrade.
pub struct PruneDegradedFromOwnerToNode<T>(sp_std::marker::PhantomData<T>);

impl<T> OnRuntimeUpgrade for PruneDegradedFromOwnerToNode<T>
where
	T: frame_system::Config + pallet_registration::Config,
{
	fn on_runtime_upgrade() -> Weight {
		let (mut reads, mut writes) = (0u64, 0u64);
		for (node_id, info) in pallet_registration::ColdkeyNodeRegistrationV2::<T>::iter() {
			reads = reads.saturating_add(1);
			let Some(info) = info else { continue };
			if info.status != pallet_registration::Status::Degraded {
				continue;
			}
			reads = reads.saturating_add(1);
			pallet_registration::OwnerToNode::<T>::mutate_exists(&info.owner, |nodes| {
				if let Some(list) = nodes.as_mut() {
					let before = list.len();
					list.retain(|n| n != &node_id);
					if list.len() != before {
						writes = writes.saturating_add(1);
					}
					if list.is_empty() {
						*nodes = None;
					}
				}
			});
		}
		log::info!(target: "runtime::migration", "PruneDegradedFromOwnerToNode: {writes} entries removed");
		T::DbWeight::get().reads_writes(reads, writes)
	}
}
