#![cfg_attr(not(feature = "std"), no_std)]

pub mod weights;
pub use weights::WeightInfo;

#[cfg(feature = "runtime-benchmarks")]
pub mod benchmarking;

// `pallet-arion`
//
// Minimal scaffold for Arion’s **on-chain CRUSH map** + **periodic miner stats**.
// Goals:
// - Keep placement-critical state on-chain (epoch → CRUSH input map)
// - Allow periodic aggregated stats updates without per-heartbeat writes
// - Avoid epoch regressions
// - Provide **node registration** primitives to:
//   - prevent spoofed node ids (node_id must prove ownership via signature)
//   - enforce global adaptive registration cost (anti-sybil / anti-yoyo)
//   - support deregistration with cooldown + unbonding (anti lock/unlock spam)

use codec::{Decode, Encode, MaxEncodedLen};
use frame_support::{
	dispatch::DispatchResult,
	pallet_prelude::*,
	traits::{Currency, EnsureOrigin, Get, ReservableCurrency},
	BoundedVec, PalletId,
};
use frame_system::pallet_prelude::*;
use payment_math::{
	sum_dues, total_due_for_event, Amount, Blocks, ByteBlocks, Bytes, Tokens, Usd, UsdPerGibBlock,
};
use scale_info::TypeInfo;
use sp_core::{ed25519, H256};
use sp_runtime::{
	traits::{AccountIdConversion, Hash, Saturating, Verify, Zero},
	RuntimeDebug, SaturatedConversion,
};
use sp_staking::StakingInterface;
use sp_std::{collections::btree_map::BTreeMap, prelude::*};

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


/// Weight for calls that have no benchmark yet. Conservative: a few storage reads and writes plus
/// some compute, so a block of these calls is bounded by weight as well as by length.
pub fn unbenchmarked_weight<T: frame_system::Config>() -> frame_support::weights::Weight {
	use frame_support::traits::Get;
	T::DbWeight::get()
		.reads_writes(4, 4)
		.saturating_add(frame_support::weights::Weight::from_parts(25_000_000, 0))
}

/// Runtime-provided setup for the arion benchmarks, covering the cross-pallet
/// state the arion crate cannot reach on its own: the payout bank and the USD
/// token price feed live in other pallets, and the proxy authorization that
/// `register_child` requires is the runtime's `ProxyVerifier`. Implemented by
/// the runtime under `runtime-benchmarks`; never compiled otherwise.
#[cfg(feature = "runtime-benchmarks")]
pub trait ArionBenchmarkHelper<AccountId, Balance> {
	/// Set the USD token price feed so settlement does not early-return.
	fn set_token_price(price: u128);
	/// Fund the payout source with `amount` and authorize `requester` to draw
	/// from it, so `PayoutSource::request_payment` succeeds in the benchmark.
	fn prime_payout_source(requester: &AccountId, amount: Balance);
	/// Make `ProxyVerifier::can_register_child(family, child)` return true.
	fn authorize_child(family: &AccountId, child: &AccountId);
	/// Fund `family`, bond it and nominate, so settlement takes the heavier
	/// `bond_extra` branch (a family already staking) *and* the bags-list rebag
	/// a nominating family drives, rather than the first-time `bond` on a
	/// non-voter. Needs balances and staking, which only the runtime has
	/// concretely. Without it the settlement hook's declared weight — mandatory
	/// in `on_initialize` — is measured short.
	fn prebond_family(family: &AccountId, amount: Balance);
}

/// No-op helper so mocks and non-benchmarking runtimes can set
/// `type BenchmarkHelper = ()`.
#[cfg(feature = "runtime-benchmarks")]
impl<AccountId, Balance> ArionBenchmarkHelper<AccountId, Balance> for () {
	fn set_token_price(_: u128) {}
	fn prime_payout_source(_: &AccountId, _: Balance) {}
	fn authorize_child(_: &AccountId, _: &AccountId) {}
	fn prebond_family(_: &AccountId, _: Balance) {}
}

#[frame_support::pallet]
pub mod pallet {
	use super::*;

	/// Domain separator for attestation signing.
	///
	/// IMPORTANT: This must be typed as `&[u8]` (slice) to match off-chain SCALE encoding.
	/// Using `b"..."` directly would be `&[u8; N]` (fixed array) which encodes differently.
	const ATTESTATION_DOMAIN_SEPARATOR: &[u8] = b"ARION_ATTESTATION_V1";

	type BalanceOf<T> = <<T as Config>::DepositCurrency as Currency<
		<T as frame_system::Config>::AccountId,
	>>::Balance;

	/// Trait to verify if a family is registered in the registration pallet.
	pub trait FamilyRegistry<AccountId> {
		fn is_registered_family(family: &AccountId) -> bool;
	}

	impl<T: Config> FamilyRegistry<T::AccountId> for pallet_registration::Pallet<T> {
		fn is_registered_family(family: &T::AccountId) -> bool {
			pallet_registration::Pallet::<T>::is_owner_node_registered(family)
		}
	}

	impl<AccountId> FamilyRegistry<AccountId> for () {
		fn is_registered_family(_family: &AccountId) -> bool {
			false
		}
	}

	pub trait ProxyVerifier<AccountId> {
		fn can_register_child(family: &AccountId, child: &AccountId) -> bool;
	}

	impl<AccountId> ProxyVerifier<AccountId> for () {
		fn can_register_child(_family: &AccountId, _child: &AccountId) -> bool {
			false
		}
	}

	impl<T: Config> ProxyVerifier<T::AccountId> for pallet_proxy::Pallet<T> {
		fn can_register_child(family: &T::AccountId, child: &T::AccountId) -> bool {
			let (proxy_definitions, _) = pallet_proxy::Pallet::<T>::proxies(family);

			// You should also enforce a specific proxy type here (e.g., NonTransfer)
			// to prevent using "Any" proxies which could be too permissive
			proxy_definitions.iter().any(|p| &p.delegate == child)

			// Optional: Enforce specific proxy type
			// proxy_definitions.iter().any(|p| {
			//     &p.delegate == child &&
			//     matches!(p.proxy_type, ProxyType::NonTransfer)
			// })
		}
	}

	/// Source of funds for miner payments. Implemented by the bank pallet through
	/// a runtime-side adapter (no crate coupling), `()` disables payments.
	pub trait PayoutSource<AccountId, Balance> {
		/// Ask the source to transfer up to `amount` to `dest` on behalf of
		/// `requester`. Returns the amount actually transferred (`0` on refusal
		/// or shortfall — the caller accounts for the difference).
		fn request_payment(requester: &AccountId, dest: &AccountId, amount: Balance) -> Balance;

		/// Funds the source could release right now. Read once before paying so
		/// the caller can compute a pro-rata split over the whole pool.
		fn available() -> Balance;
	}

	impl<AccountId, Balance: Zero> PayoutSource<AccountId, Balance> for () {
		fn request_payment(_: &AccountId, _: &AccountId, _: Balance) -> Balance {
			Zero::zero()
		}

		fn available() -> Balance {
			Zero::zero()
		}
	}

	/// CRUSH map parameters that affect deterministic placement.
	#[derive(Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
	pub struct CrushParams {
		pub pg_count: u32,
		pub ec_k: u16,
		pub ec_m: u16,
	}

	/// The miner list carried by one CRUSH map epoch.
	pub type EpochMinerList<T> = BoundedVec<
		MinerRecord<
			<T as frame_system::Config>::AccountId,
			<T as Config>::MaxEndpointLen,
			<T as Config>::MaxHttpAddrLen,
		>,
		<T as Config>::MaxMiners,
	>;

	/// A miner entry in the on-chain CRUSH map.
	///
	/// **Important:** only include fields that are required to:
	/// - compute placement deterministically
	/// - connect to the miner (addressing)
	#[derive(Encode, Decode, TypeInfo, MaxEncodedLen)]
	#[scale_info(skip_type_params(MaxEndpoint, MaxHttp))]
	pub struct MinerRecord<AccountId, MaxEndpoint, MaxHttp>
	where
		MaxEndpoint: Get<u32> + 'static,
		MaxHttp: Get<u32> + 'static,
		AccountId: Clone,
	{
		/// Stable uid used by CRUSH placement (can be derived from pubkey off-chain; stored for speed).
		pub uid: u32,
		/// Miner node identity (ed25519 public key, 32 bytes). Encoding is chain-defined.
		pub node_id: [u8; 32],
		/// CRUSH weight.
		pub weight: u32,
		/// Failure domain (“family”) identifier.
		///
		/// Stored as the raw `AccountId` bytes on-chain (SS58 is just the human encoding).
		pub family_id: AccountId,
		/// Miner endpoint info (your canonical encoding; e.g. SCALE-encoded EndpointAddr or compact multiaddr).
		pub endpoint: BoundedVec<u8, MaxEndpoint>,
		/// Optional HTTP address (legacy/debug). Can be empty.
		pub http_addr: BoundedVec<u8, MaxHttp>,
	}

	impl<AccountId: Clone, MaxEndpoint, MaxHttp> Clone for MinerRecord<AccountId, MaxEndpoint, MaxHttp>
	where
		MaxEndpoint: Get<u32> + 'static,
		MaxHttp: Get<u32> + 'static,
	{
		fn clone(&self) -> Self {
			Self {
				uid: self.uid,
				node_id: self.node_id,
				weight: self.weight,
				family_id: self.family_id.clone(),
				endpoint: self.endpoint.clone(),
				http_addr: self.http_addr.clone(),
			}
		}
	}

	impl<AccountId: PartialEq + Clone, MaxEndpoint, MaxHttp> PartialEq
		for MinerRecord<AccountId, MaxEndpoint, MaxHttp>
	where
		MaxEndpoint: Get<u32> + 'static,
		MaxHttp: Get<u32> + 'static,
	{
		fn eq(&self, other: &Self) -> bool {
			self.uid == other.uid
				&& self.node_id == other.node_id
				&& self.weight == other.weight
				&& self.family_id == other.family_id
				&& self.endpoint == other.endpoint
				&& self.http_addr == other.http_addr
		}
	}

	impl<AccountId: Eq + Clone, MaxEndpoint, MaxHttp> Eq
		for MinerRecord<AccountId, MaxEndpoint, MaxHttp>
	where
		MaxEndpoint: Get<u32> + 'static,
		MaxHttp: Get<u32> + 'static,
	{
	}

	impl<AccountId: sp_std::fmt::Debug + Clone, MaxEndpoint, MaxHttp> sp_std::fmt::Debug
		for MinerRecord<AccountId, MaxEndpoint, MaxHttp>
	where
		MaxEndpoint: Get<u32> + 'static,
		MaxHttp: Get<u32> + 'static,
	{
		fn fmt(&self, f: &mut sp_std::fmt::Formatter<'_>) -> sp_std::fmt::Result {
			f.debug_struct("MinerRecord")
				.field("uid", &self.uid)
				.field("node_id", &self.node_id)
				.field("weight", &self.weight)
				.field("family_id", &self.family_id)
				.field("endpoint", &self.endpoint)
				.field("http_addr", &self.http_addr)
				.finish()
		}
	}

	/// Aggregated, non-placement-critical miner stats submitted periodically.
	#[derive(
		Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen, Default,
	)]
	pub struct MinerStats {
		/// Total shard/blobs stored by this miner (validator-observed).
		pub shard_count: u64,
		/// Total bytes stored for shards/blobs on this miner (validator-observed).
		pub shard_data_bytes: u128,
		/// Total strikes (or delta applied by off-chain aggregator).
		pub strikes: u32,
		/// Last seen bucket (e.g. block_number / N).
		pub last_seen_bucket: u32,
		/// Optional bandwidth aggregate (bytes) in last reporting window.
		pub bandwidth_bytes: u64,
		/// Optional integrity failure counter.
		pub integrity_fails: u32,
	}

	/// A batch stats update item.
	#[derive(Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
	pub struct MinerStatsUpdate {
		pub uid: u32,
		pub stats: MinerStats,
	}

	/// Audit result from warden proof-of-storage verification.
	#[derive(Clone, Copy, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
	pub enum AuditResult {
		/// Miner provided valid proof for the challenged data
		Passed,
		/// Miner provided incorrect proof
		Failed,
		/// Miner did not respond within timeout
		Timeout,
		/// Miner's proof was malformed or cryptographically invalid
		InvalidProof,
	}

	impl AuditResult {
		/// Convert to u8 for SCALE encoding consistency with off-chain components.
		///
		/// This must match the encoding used by warden, validator, and chain-submitter
		/// when signing/verifying attestations.
		pub fn as_u8(&self) -> u8 {
			match self {
				AuditResult::Passed => 0,
				AuditResult::Failed => 1,
				AuditResult::Timeout => 2,
				AuditResult::InvalidProof => 3,
			}
		}
	}

	/// Attestation record (signed by warden after proof-of-storage audit).
	#[derive(Encode, Decode, TypeInfo, MaxEncodedLen)]
	#[scale_info(skip_type_params(
		MaxShardHash,
		MaxWardenPubkey,
		MaxSignature,
		MaxMerkleProof,
		MaxWardenId
	))]
	pub struct AttestationRecord<
		MaxShardHash,
		MaxWardenPubkey,
		MaxSignature,
		MaxMerkleProof,
		MaxWardenId,
	>
	where
		MaxShardHash: Get<u32> + 'static,
		MaxWardenPubkey: Get<u32> + 'static,
		MaxSignature: Get<u32> + 'static,
		MaxMerkleProof: Get<u32> + 'static,
		MaxWardenId: Get<u32> + 'static,
	{
		/// BLAKE3 hash of the shard that was audited (hex string bytes)
		pub shard_hash: BoundedVec<u8, MaxShardHash>,
		/// UID of the miner being audited
		pub miner_uid: u32,
		/// Result of the audit
		pub result: AuditResult,
		/// Random seed used to generate the challenge
		pub challenge_seed: [u8; 32],
		/// Block number when challenge was issued
		pub block_number: u64,
		/// Unix timestamp when challenge was issued
		pub timestamp: u64,
		/// Warden's Ed25519 public key (32 bytes)
		pub warden_pubkey: BoundedVec<u8, MaxWardenPubkey>,
		/// Ed25519 signature over attestation (64 bytes)
		pub signature: BoundedVec<u8, MaxSignature>,
		/// Merkle proof signature hash for proof-of-storage verification
		pub merkle_proof_sig_hash: BoundedVec<u8, MaxMerkleProof>,
		/// Warden identifier (unique warden ID)
		pub warden_id: BoundedVec<u8, MaxWardenId>,
	}

	impl<MaxShardHash, MaxWardenPubkey, MaxSignature, MaxMerkleProof, MaxWardenId> Clone
		for AttestationRecord<MaxShardHash, MaxWardenPubkey, MaxSignature, MaxMerkleProof, MaxWardenId>
	where
		MaxShardHash: Get<u32> + 'static,
		MaxWardenPubkey: Get<u32> + 'static,
		MaxSignature: Get<u32> + 'static,
		MaxMerkleProof: Get<u32> + 'static,
		MaxWardenId: Get<u32> + 'static,
	{
		fn clone(&self) -> Self {
			Self {
				shard_hash: self.shard_hash.clone(),
				miner_uid: self.miner_uid,
				result: self.result,
				challenge_seed: self.challenge_seed,
				block_number: self.block_number,
				timestamp: self.timestamp,
				warden_pubkey: self.warden_pubkey.clone(),
				signature: self.signature.clone(),
				merkle_proof_sig_hash: self.merkle_proof_sig_hash.clone(),
				warden_id: self.warden_id.clone(),
			}
		}
	}

	impl<MaxShardHash, MaxWardenPubkey, MaxSignature, MaxMerkleProof, MaxWardenId> PartialEq
		for AttestationRecord<MaxShardHash, MaxWardenPubkey, MaxSignature, MaxMerkleProof, MaxWardenId>
	where
		MaxShardHash: Get<u32> + 'static,
		MaxWardenPubkey: Get<u32> + 'static,
		MaxSignature: Get<u32> + 'static,
		MaxMerkleProof: Get<u32> + 'static,
		MaxWardenId: Get<u32> + 'static,
	{
		fn eq(&self, other: &Self) -> bool {
			self.shard_hash == other.shard_hash
				&& self.miner_uid == other.miner_uid
				&& self.result == other.result
				&& self.challenge_seed == other.challenge_seed
				&& self.block_number == other.block_number
				&& self.timestamp == other.timestamp
				&& self.warden_pubkey == other.warden_pubkey
				&& self.signature == other.signature
				&& self.merkle_proof_sig_hash == other.merkle_proof_sig_hash
				&& self.warden_id == other.warden_id
		}
	}

	impl<MaxShardHash, MaxWardenPubkey, MaxSignature, MaxMerkleProof, MaxWardenId> Eq
		for AttestationRecord<MaxShardHash, MaxWardenPubkey, MaxSignature, MaxMerkleProof, MaxWardenId>
	where
		MaxShardHash: Get<u32> + 'static,
		MaxWardenPubkey: Get<u32> + 'static,
		MaxSignature: Get<u32> + 'static,
		MaxMerkleProof: Get<u32> + 'static,
		MaxWardenId: Get<u32> + 'static,
	{
	}

	impl<MaxShardHash, MaxWardenPubkey, MaxSignature, MaxMerkleProof, MaxWardenId>
		sp_std::fmt::Debug
		for AttestationRecord<MaxShardHash, MaxWardenPubkey, MaxSignature, MaxMerkleProof, MaxWardenId>
	where
		MaxShardHash: Get<u32> + 'static,
		MaxWardenPubkey: Get<u32> + 'static,
		MaxSignature: Get<u32> + 'static,
		MaxMerkleProof: Get<u32> + 'static,
		MaxWardenId: Get<u32> + 'static,
	{
		fn fmt(&self, f: &mut sp_std::fmt::Formatter<'_>) -> sp_std::fmt::Result {
			f.debug_struct("AttestationRecord")
				.field("shard_hash", &self.shard_hash)
				.field("miner_uid", &self.miner_uid)
				.field("result", &self.result)
				.field("challenge_seed", &self.challenge_seed)
				.field("block_number", &self.block_number)
				.field("timestamp", &self.timestamp)
				.field("warden_pubkey", &self.warden_pubkey)
				.field("signature", &self.signature)
				.field("merkle_proof_sig_hash", &self.merkle_proof_sig_hash)
				.field("warden_id", &self.warden_id)
				.finish()
		}
	}

	/// Compact commitment for epoch attestation bundles stored on-chain.
	///
	/// This enables third-party verification:
	/// 1. Query chain: `EpochAttestationCommitments[epoch]`
	/// 2. Download bundle from Arion: `GET /download/{arion_content_hash}`
	/// 3. Verify `BLAKE3(bundle_bytes) == arion_content_hash`
	/// 4. Recompute merkle roots and compare against commitment
	/// 5. Verify individual attestation signatures
	#[derive(Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
	#[scale_info(skip_type_params(MaxContentHash))]
	pub struct EpochAttestationCommitment<MaxContentHash>
	where
		MaxContentHash: Get<u32> + 'static,
	{
		/// Epoch this commitment covers
		pub epoch: u64,
		/// BLAKE3 hash of the SCALE-encoded AttestationBundle (for Arion retrieval)
		pub arion_content_hash: BoundedVec<u8, MaxContentHash>,
		/// Merkle root of all attestation leaves
		pub attestation_merkle_root: [u8; 32],
		/// Merkle root of unique warden public keys
		pub warden_pubkey_merkle_root: [u8; 32],
		/// Number of attestations in the bundle
		pub attestation_count: u32,
		/// Block number when commitment was submitted
		pub submitted_at_block: u64,
	}

	/// Warden registration status.
	#[derive(Clone, Copy, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
	pub enum WardenStatus {
		/// Actively registered and authorized to submit attestations
		Active,
		/// Deregistered, attestations from this warden will be rejected
		Deregistered,
	}

	/// Warden registration information.
	///
	/// Tracks authorized wardens for third-party verification of attestation authorization.
	#[derive(Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
	pub struct WardenInfo<BlockNumber> {
		/// Current registration status
		pub status: WardenStatus,
		/// Block number when warden was registered
		pub registered_at: BlockNumber,
		/// Block number when warden was deregistered (if applicable)
		pub deregistered_at: Option<BlockNumber>,
	}

	/// Network-wide totals (validator-observed).
	#[derive(
		Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen, Default,
	)]
	pub struct NetworkTotals {
		pub total_shards: u64,
		pub total_shard_data_bytes: u128,
		pub total_bandwidth_bytes: u128,
	}

	/// Aggregate user storage usage metrics reported by validators.
	#[derive(
		Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen, Default,
	)]
	pub struct UserStorageUsageUpdate<AccountId> {
		pub account_id: AccountId,
		pub file_size: u128,
		pub file_count: u128,
	}

	/// Validator-reported, non-cheatable per-node quality inputs used for **on-chain** weight computation.
	///
	/// The pallet deterministically computes `node_weight_u16` from these inputs.
	#[derive(
		Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen, Default,
	)]
	pub struct NodeQuality {
		/// Total stored bytes on this node (validator-observed).
		pub shard_data_bytes: u128,
		/// Served bandwidth bytes for this reporting window (validator-observed).
		pub bandwidth_bytes: u128,
		/// Availability in permille for this reporting window (0..1000).
		pub uptime_permille: u16,
		/// Strike count (or strike delta accumulated by validator).
		pub strikes: u32,
		/// Integrity failures (or delta accumulated by validator).
		pub integrity_fails: u32,
	}

	#[derive(Clone, Copy, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
	pub enum ChildStatus {
		/// Actively registered and eligible for inclusion in CRUSH maps.
		Active,
		/// Deregistered but deposit is still bonded; can be claimed after `unbonding_end`.
		Unbonding,
	}

	#[derive(Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
	pub struct ChildRegistration<AccountId, BlockNumber, Balance> {
		pub family: AccountId,
		pub node_id: [u8; 32],
		pub status: ChildStatus,
		/// Amount reserved from `family` for this child (0 for the free slot).
		pub deposit: Balance,
		/// If `status == Unbonding`, the earliest block when `claim_unbonded` can unreserve funds.
		pub unbonding_end: BlockNumber,
	}

	#[pallet::config]
	pub trait Config:
		frame_system::Config + pallet_proxy::Config + pallet_registration::Config
	{
		type RuntimeEvent: From<Event<Self>> + IsType<<Self as frame_system::Config>::RuntimeEvent>;

		/// Sudo/admin origin for pallet parameters.
		type ArionAdminOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// Who is allowed to publish a new CRUSH map epoch.
		type MapAuthorityOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// Who is allowed to submit periodic miner stats aggregates.
		type StatsAuthorityOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// Who is allowed to submit warden attestations.
		type AttestationAuthorityOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// Currency used to reserve deposits for child registrations.
		type DepositCurrency: ReservableCurrency<Self::AccountId>;

		/// Family registry hook .
		type FamilyRegistry: FamilyRegistry<Self::AccountId>;

		type ProxyVerifier: ProxyVerifier<Self::AccountId>;

		/// Enforce that miners in submitted CRUSH maps must be present in this pallet’s registry.
		/// Recommended: `true` once validator fully relies on on-chain registration.
		#[pallet::constant]
		type EnforceRegisteredMinersInMap: Get<bool>;

		/// Max number of miners allowed in a single epoch map.
		#[pallet::constant]
		type MaxMiners: Get<u32>;

		/// How many latest CRUSH / commitment epochs to keep on-chain (`EpochParams`, `EpochMiners`,
		/// `EpochRoot`, and `EpochAttestationCommitments` for the same `epoch` key).
		///
		/// Each `submit_crush_map` removes the epoch `current_epoch - retention` once
		/// `current_epoch > retention`. Set to **`0` to disable pruning** (legacy behavior).
		#[pallet::constant]
		type EpochCrushMapRetention: Get<u64>;

		/// Max epoch keys removed per `prune_historical_crush_epochs` call (bounds weight).
		#[pallet::constant]
		type MaxCrushEpochPrunesPerCall: Get<u32>;

		/// Max bytes for `endpoint`.
		#[pallet::constant]
		type MaxEndpointLen: Get<u32>;

		/// Max bytes for `http_addr`.
		#[pallet::constant]
		type MaxHttpAddrLen: Get<u32>;

		/// Max number of miner stats updates per submission.
		#[pallet::constant]
		type MaxStatsUpdates: Get<u32>;

		/// Max number of attestations per submission.
		#[pallet::constant]
		type MaxAttestations: Get<u32>;

		/// Max bytes for shard hash in attestation.
		#[pallet::constant]
		type MaxShardHashLen: Get<u32>;

		/// Max bytes for warden pubkey in attestation.
		#[pallet::constant]
		type MaxWardenPubkeyLen: Get<u32>;

		/// Max bytes for signature in attestation.
		#[pallet::constant]
		type MaxSignatureLen: Get<u32>;

		/// Max bytes for Merkle proof signature hash in attestation.
		#[pallet::constant]
		type MaxMerkleProofLen: Get<u32>;

		/// Max bytes for warden ID in attestation.
		#[pallet::constant]
		type MaxWardenIdLen: Get<u32>;

		/// Max bytes for content hash in attestation commitment (BLAKE3 = 32 bytes).
		#[pallet::constant]
		type MaxContentHashLen: Get<u32>;

		/// Number of attestation buckets to retain before pruning.
		/// Older buckets can be pruned to prevent unbounded storage growth.
		/// Default recommendation: 1000 buckets (~7 days at 300 blocks/bucket, 6s blocks)
		#[pallet::constant]
		type AttestationRetentionBuckets: Get<u32>;

		/// Max bucket keys processed (removed if present) per `prune_attestation_buckets` call.
		/// Bounds weight and reduces permissionless spam surface.
		#[pallet::constant]
		type MaxAttestationBucketsPrunePerCall: Get<u32>;

		/// Max child weight entries removed per `prune_stale_node_weights` call (bounds weight).
		#[pallet::constant]
		type MaxNodeWeightPrunePerCall: Get<u32>;

		/// Max `NodeWeightByChild` entries scanned per `prune_stale_node_weights` call.
		/// Bounds the walk even when every scanned entry is live (nothing to prune).
		#[pallet::constant]
		type MaxNodeWeightScanPerCall: Get<u32>;

		/// Max families visited per `submit_node_quality` family-weight recompute page.
		///
		/// Bounds the recompute so its cost cannot outgrow the declared weight as the
		/// family set grows. Coverage is not lost, only spread: [`FamilyRecomputeCursor`]
		/// resumes the walk on the next call, so consecutive calls page through the whole
		/// map. Tune against `MaxChildrenPerFamily` — declared weight scales with the
		/// product, since a page may hit families that are all at the child cap.
		#[pallet::constant]
		type MaxFamilyRecomputePerCall: Get<u32>;

		// --- Registration economics / safety controls ---

		/// Max distinct families that can ever claim their first “free” child slot.
		/// (You mentioned 256).
		#[pallet::constant]
		type MaxFamilies: Get<u32>;

		/// Max total number of active children across all families.
		/// (You mentioned ~2K).
		#[pallet::constant]
		type MaxChildrenTotal: Get<u32>;

		/// Max number of active children within one family.
		#[pallet::constant]
		type MaxChildrenPerFamily: Get<u32>;

		/// Base deposit used to initialize / floor the global deposit curve.
		///
		/// NOTE: This acts as a default. The actual runtime-configurable value is stored
		/// in `BaseChildDepositValue` and can be changed via the sudo/admin extrinsic.
		#[pallet::constant]
		type BaseChildDeposit: Get<BalanceOf<Self>>;

		/// Number of blocks after which the global next deposit halves (lazy decay).
		/// Use ~24h: 24*60*60/6 = 14_400 blocks at 6s.
		#[pallet::constant]
		type GlobalDepositHalvingPeriodBlocks: Get<BlockNumberFor<Self>>;

		/// Cooldown after deregistration: child/node cannot be re-registered until this passes.
		#[pallet::constant]
		type UnregisterCooldownBlocks: Get<BlockNumberFor<Self>>;

		/// Unbonding period: deposit stays reserved until this passes, then `claim_unbonded` releases it.
		#[pallet::constant]
		type UnbondingPeriodBlocks: Get<BlockNumberFor<Self>>;

		// --- Weight / incentives (validator-reported) ---

		/// Who is allowed to submit weight updates (typically the validator set / a council origin).
		type WeightAuthorityOrigin: EnsureOrigin<Self::RuntimeOrigin>;

		/// Max number of node-weight updates per submission.
		#[pallet::constant]
		type MaxNodeWeightUpdates: Get<u32>;

		/// Max per-node weight (caps what can be stored / counted).
		#[pallet::constant]
		type MaxNodeWeight: Get<u16>;

		/// Max per-family weight (caps what can be stored / submitted to external systems like Bittensor).
		#[pallet::constant]
		type MaxFamilyWeight: Get<u16>;

		/// Byte total at (or below) which a family's aggregate score is 0.
		/// Lower bound of the useful scoring range (e.g. 100 GiB).
		#[pallet::constant]
		type FamilyScoreFloorBytes: Get<u128>;

		/// Byte total at (or above) which a family's aggregate score reaches [`Config::MaxFamilyScore`].
		/// Upper bound of the useful scoring range (e.g. 1 PiB).
		#[pallet::constant]
		type FamilyScoreCeilBytes: Get<u128>;

		/// Maximum achievable family score from the aggregate formula.
		/// MUST be < `MaxFamilyWeight` so families can never sit at the storage-type ceiling.
		#[pallet::constant]
		type MaxFamilyScore: Get<u16>;

		/// A child whose `NodeWeightLastBucket` is older than this many buckets contributes
		/// nothing to its family's aggregate (live children are refreshed every bucket).
		#[pallet::constant]
		type StaleChildBuckets: Get<u32>;

		/// EMA alpha (permille) for smoothing family weight over time.
		/// Example: 300 → 30% new, 70% previous.
		#[pallet::constant]
		type FamilyWeightEmaAlphaPermille: Get<u32>;

		/// Max change allowed per bucket for family weights (safety against transient spikes).
		#[pallet::constant]
		type MaxFamilyWeightDeltaPerBucket: Get<u16>;

		/// Newcomer grace buckets: apply a small floor (only if computed weight > 0) for early buckets.
		#[pallet::constant]
		type NewcomerGraceBuckets: Get<u32>;

		/// Newcomer floor weight (applied during grace window if computed weight > 0).
		#[pallet::constant]
		type NewcomerFloorWeight: Get<u16>;

		// --- Deterministic on-chain node weight computation ---

		/// Bandwidth contribution weight (permille). Recommended: 700..900.
		#[pallet::constant]
		type NodeBandwidthWeightPermille: Get<u32>;

		/// Storage (stored bytes) contribution weight (permille). Recommended: 100..300.
		#[pallet::constant]
		type NodeStorageWeightPermille: Get<u32>;

		/// Scale applied after combining log-scores to map into u16 range. Recommended: 512.
		#[pallet::constant]
		type NodeScoreScale: Get<u16>;

		/// Strike penalty per strike (in u16 weight units).
		#[pallet::constant]
		type StrikePenalty: Get<u16>;

		/// Integrity failure penalty per fail (in u16 weight units).
		#[pallet::constant]
		type IntegrityFailPenalty: Get<u16>;

		/// Weight information for extrinsics in this pallet.
		type WeightInfo: crate::weights::WeightInfo;

		/// Run [`MinerStatsByUid`] pruning every N blocks (`0` = disabled).
		#[pallet::constant]
		type MinerStatsPruneInterval: Get<BlockNumberFor<Self>>;

		/// Max `MinerStatsByUid` keys examined per pruning tick (removals are a subset).
		#[pallet::constant]
		type MinerStatsPruneMaxScanPerBlock: Get<u32>;

		// --- Miner payments ---

		/// Pallet id from which the arion escrow account (miner payment flow) is derived.
		#[pallet::constant]
		type PalletId: Get<PalletId>;

		/// Funding source for miner payments (the bank pallet in the runtime).
		type PayoutSource: PayoutSource<Self::AccountId, BalanceOf<Self>>;

		/// Staking interface used to lock family payouts as bonded stake.
		type Staking: sp_staking::StakingInterface<
			Balance = BalanceOf<Self>,
			AccountId = Self::AccountId,
		>;

		/// Current token price in USD, fixed-point 18 decimals
		/// (`0` = unknown → settlement is skipped, accruals keep accumulating).
		type TokenPriceUsd: Get<u128>;

		/// Run miner payment settlement every N blocks (`0` = disabled).
		#[pallet::constant]
		type SettlementInterval: Get<BlockNumberFor<Self>>;

		/// Max departed families paid per settlement tick.
		///
		/// Bounds the [`DepartedFamilyArrears`] payout page so the settlement
		/// hook stays within its declared weight however large the departed-debt
		/// ledger grows. [`DepartedArrearsCursor`] resumes the walk next tick, so
		/// a backlog drains over several settlements. `0` disables departed
		/// payouts (debt is still recorded and waits for a non-zero setting).
		#[pallet::constant]
		type MaxDepartedPayoutsPerBlock: Get<u32>;

		/// Benchmark-only cross-pallet setup helper (see [`ArionBenchmarkHelper`]).
		#[cfg(feature = "runtime-benchmarks")]
		type BenchmarkHelper: ArionBenchmarkHelper<Self::AccountId, BalanceOf<Self>>;
	}

	/// Storage version 1: `MinerUidToChild` reverse index (uid uniqueness).
	/// Storage version 3: `FamilyCount` recomputed from `FamilyActiveChildren`.
	/// Storage version 4: stale `FamilyArrears` (inactive families) moved to
	/// `DepartedFamilyArrears`.
	const STORAGE_VERSION: StorageVersion = StorageVersion::new(4);

	#[pallet::pallet]
	#[pallet::without_storage_info]
	#[pallet::storage_version(STORAGE_VERSION)]
	pub struct Pallet<T>(_);

	#[pallet::hooks]
	impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
		fn on_runtime_upgrade() -> Weight {
			let onchain = Pallet::<T>::on_chain_storage_version();
			let mut weight = T::DbWeight::get().reads(1);
			if onchain < 1 {
				weight = weight.saturating_add(Self::migrate_v0_to_v1());
			}
			if onchain < 2 {
				weight = weight.saturating_add(Self::migrate_v1_to_v2());
			}
			if onchain < 3 {
				weight = weight.saturating_add(Self::migrate_v2_to_v3());
			}
			if onchain < 4 {
				weight = weight.saturating_add(Self::migrate_v3_to_v4());
			}
			if onchain < 4 {
				StorageVersion::new(4).put::<Pallet<T>>();
				weight = weight.saturating_add(T::DbWeight::get().writes(1));
			}
			weight
		}

		#[cfg(feature = "try-runtime")]
		fn post_upgrade(_state: Vec<u8>) -> Result<(), sp_runtime::TryRuntimeError> {
			ensure!(
				Pallet::<T>::on_chain_storage_version() >= 4,
				"arion: storage version not bumped to 4"
			);
			ensure!(
				FamilyArrears::<T>::iter()
					.all(|(family, owed)| owed == 0 || FamilyActiveChildren::<T>::get(&family) > 0),
				"arion: FamilyArrears holds a row for an inactive family after v4"
			);
			Self::check_family_count()
		}

		#[cfg(feature = "try-runtime")]
		fn try_state(_n: BlockNumberFor<T>) -> Result<(), sp_runtime::TryRuntimeError> {
			Self::check_family_count()
		}

		fn on_initialize(n: BlockNumberFor<T>) -> Weight {
			Self::on_initialize_inner(n)
		}
	}

	impl<T: Config> Pallet<T> {
		/// v0 → v1: build the `MinerUidToChild` reverse index from existing
		/// registrations.
		fn migrate_v0_to_v1() -> Weight {
			// Bounded by MaxChildrenTotal. If two children claim the same uid,
			// the first keeps it and the duplicate's forward mapping is dropped
			// (it must re-register with a real uid).
			let mut reads: u64 = 1;
			let mut writes: u64 = 1;
			let entries: Vec<(T::AccountId, u32)> = ChildMinerUid::<T>::iter().collect();
			for (child, uid) in entries {
				reads = reads.saturating_add(2);
				if uid == 0 {
					continue;
				}
				match MinerUidToChild::<T>::get(uid) {
					Some(existing) if existing != child => {
						log::warn!(
							target: "runtime::arion",
							"migration v1: duplicate miner uid {} — kept {:?}, dropped mapping of {:?}",
							uid,
							existing,
							child
						);
						ChildMinerUid::<T>::remove(&child);
						writes = writes.saturating_add(1);
					},
					Some(_) => {},
					None => {
						MinerUidToChild::<T>::insert(uid, &child);
						writes = writes.saturating_add(1);
					},
				}
			}
			T::DbWeight::get().reads_writes(reads, writes)
		}

		/// v1 → v2: bind miners that have no uid from the map already published
		/// on-chain.
		///
		/// Miners registered before uids were tracked have no `ChildMinerUid`
		/// entry, so v1's reverse-index pass finds nothing for them. Without
		/// this they would wait for the *next* `submit_crush_map`, and
		/// publication is event-driven: the validator only bumps the epoch on
		/// cluster churn, and weight-driven bumps are off by default. A stable
		/// cluster could therefore go indefinitely without publishing, leaving
		/// every existing miner unpayable.
		///
		/// This is a step of its own rather than an addition to v1 because v1
		/// has already shipped on this branch: a chain sitting at version 1
		/// would skip anything hidden behind that gate. Idempotent — it only
		/// binds when both index directions are free.
		fn migrate_v1_to_v2() -> Weight {
			let mut reads: u64 = 1;
			let mut writes: u64 = 0;
			let epoch = CurrentEpoch::<T>::get();
			reads = reads.saturating_add(1);
			if let Some(miners) = EpochMiners::<T>::get(epoch) {
				reads = reads.saturating_add(1);
				for m in miners.iter() {
					reads = reads.saturating_add(3);
					if let Some(child) = NodeIdToChild::<T>::get(m.node_id) {
						if ChildMinerUid::<T>::get(&child).is_none()
							&& MinerUidToChild::<T>::get(m.uid).is_none()
							&& m.uid != 0
						{
							ChildMinerUid::<T>::insert(&child, m.uid);
							MinerUidToChild::<T>::insert(m.uid, &child);
							// Same signal as a live binding: this bulk bind is
							// exactly the legacy population, so ops needs to see
							// it rather than infer it.
							Self::deposit_event(Event::MinerUidBound {
								child: child.clone(),
								uid: m.uid,
							});
							writes = writes.saturating_add(2);
						}
					}
				}
			}

			T::DbWeight::get().reads_writes(reads, writes)
		}

		/// v2 → v3: recompute `FamilyCount` from `FamilyActiveChildren`.
		///
		/// Invariant restored (and kept by `register_child` /
		/// `cleanup_family_when_no_active_children` / `deregister_family`):
		///
		/// ```text
		/// FamilyCount == |{ f : FamilyActiveChildren[f] > 0 }|
		/// ```
		///
		/// i.e. the number of families with at least one `Active` child.
		///
		/// The stored counter drifted above that: before the drop-to-zero
		/// decrement existed, a family whose last child deregistered left the
		/// count incremented forever (those families still sit in
		/// `FamilyActiveChildren` with a value of 0), and the increment was keyed
		/// on "first fee-free slot ever" rather than "family becomes active". At
		/// `MaxFamilies` every new family fails with `TooManyFamilies`.
		///
		/// Idempotent (a pure recount, one write). Reads one entry per key of
		/// `FamilyActiveChildren`: non-zero entries are bounded by
		/// `MaxChildrenTotal`, the rest are the legacy zero rows described above.
		fn migrate_v2_to_v3() -> Weight {
			let (keys, families) = Self::count_current_families();
			let before = FamilyCount::<T>::get();
			FamilyCount::<T>::put(families);
			log::info!(
				target: "runtime::arion",
				"migration v3: FamilyCount {} -> {} ({} FamilyActiveChildren rows scanned)",
				before,
				families,
				keys
			);
			T::DbWeight::get().reads_writes(keys.saturating_add(1), 1)
		}

		/// v3 -> v4: move `FamilyArrears` rows owed to families with no active
		/// children into `DepartedFamilyArrears`. Leaves the live arrears map
		/// holding only active families (bounded by `MaxFamilies`), without
		/// dropping anything owed — the departed-debt ledger pays it down from
		/// bank surplus. (#79)
		fn migrate_v3_to_v4() -> Weight {
			let mut scanned: u64 = 0;
			let mut to_move: sp_std::vec::Vec<(T::AccountId, u128)> = sp_std::vec::Vec::new();
			// Collect first; the map must not be mutated while iterated.
			for (family, owed) in FamilyArrears::<T>::iter() {
				scanned = scanned.saturating_add(1);
				if owed > 0 && FamilyActiveChildren::<T>::get(&family) == 0 {
					to_move.push((family, owed));
				}
			}
			let moved = to_move.len() as u64;
			for (family, owed) in to_move {
				FamilyArrears::<T>::remove(&family);
				DepartedFamilyArrears::<T>::mutate(&family, |d| *d = d.saturating_add(owed));
			}
			log::info!(
				target: "runtime::arion",
				"migration v4: moved {} of {} arrears rows to the departed-debt ledger",
				moved,
				scanned
			);
			// Per scanned row: 1 arrears read + 1 FamilyActiveChildren read.
			// Per moved row: 1 arrears remove + 1 departed r/w.
			T::DbWeight::get().reads_writes(
				scanned.saturating_mul(2).saturating_add(1),
				moved.saturating_mul(2),
			)
		}

		/// `(rows scanned, families with >= 1 active child)`.
		fn count_current_families() -> (u64, u32) {
			let mut keys: u64 = 0;
			let mut families: u32 = 0;
			for (_, active) in FamilyActiveChildren::<T>::iter() {
				keys = keys.saturating_add(1);
				if active > 0 {
					families = families.saturating_add(1);
				}
			}
			(keys, families)
		}

		#[cfg(feature = "try-runtime")]
		fn check_family_count() -> Result<(), sp_runtime::TryRuntimeError> {
			let (_, families) = Self::count_current_families();
			ensure!(
				FamilyCount::<T>::get() == families,
				"arion: FamilyCount != families with active children"
			);
			Ok(())
		}

		fn on_initialize_inner(n: BlockNumberFor<T>) -> Weight {
			let mut weight = Weight::zero();

			let prune_interval = T::MinerStatsPruneInterval::get();
			if !prune_interval.is_zero() && n % prune_interval == Zero::zero() {
				Self::prune_stale_miner_stats();
				weight = weight.saturating_add(<T as Config>::WeightInfo::miner_stats_prune_hook(
					T::MinerStatsPruneMaxScanPerBlock::get(),
					T::MaxChildrenTotal::get(),
				));
			}

			let settle_interval = T::SettlementInterval::get();
			if !settle_interval.is_zero() && n % settle_interval == Zero::zero() {
				Self::settle_miner_payments(n);
				weight = weight.saturating_add(
					<T as Config>::WeightInfo::miner_payment_settlement_hook(
						T::MaxChildrenTotal::get(),
						T::MaxFamilies::get(),
						T::MaxDepartedPayoutsPerBlock::get(),
					),
				);
			}

			weight
		}
	}

	/// Current CRUSH epoch.
	#[pallet::storage]
	pub type CurrentEpoch<T> = StorageValue<_, u64, ValueQuery>;

	/// CRUSH params per epoch.
	#[pallet::storage]
	pub type EpochParams<T> = StorageMap<_, Blake2_128Concat, u64, CrushParams, OptionQuery>;

	/// Miners for a given epoch (bounded).
	#[pallet::storage]
	pub type EpochMiners<T: Config> = StorageMap<
		_,
		Blake2_128Concat,
		u64,
		BoundedVec<MinerRecord<T::AccountId, T::MaxEndpointLen, T::MaxHttpAddrLen>, T::MaxMiners>,
		OptionQuery,
	>;

	/// Root hash (commitment) of the canonical epoch map encoding (miners sorted by uid).
	#[pallet::storage]
	pub type EpochRoot<T: Config> = StorageMap<_, Blake2_128Concat, u64, H256, OptionQuery>;

	/// Latest stats bucket id (e.g. block_number / N).
	#[pallet::storage]
	pub type CurrentStatsBucket<T> = StorageValue<_, u32, ValueQuery>;

	/// Latest network totals for `CurrentStatsBucket`.
	#[pallet::storage]
	pub type CurrentNetworkTotals<T> = StorageValue<_, NetworkTotals, ValueQuery>;

	/// Stats by miner uid (latest).
	#[pallet::storage]
	pub type MinerStatsByUid<T> = StorageMap<_, Blake2_128Concat, u32, MinerStats, OptionQuery>;

	/// CRUSH / stats `uid` supplied at child registration (stats cleanup). `0` means unset (legacy).
	#[pallet::storage]
	pub type ChildMinerUid<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, u32, OptionQuery>;

	/// Reverse index of [`ChildMinerUid`]. Enforces that a miner uid is claimed
	/// by at most one child: without this, a registered family could claim
	/// another miner's uid and capture its payment accrual at settlement.
	#[pallet::storage]
	pub type MinerUidToChild<T: Config> =
		StorageMap<_, Blake2_128Concat, u32, T::AccountId, OptionQuery>;

	/// Last `MinerStatsByUid` key processed by batched pruning (`None` = next pass from the start).
	#[pallet::storage]
	pub type MinerStatsPruneCursor<T> = StorageValue<_, u32, OptionQuery>;

	/// Last `NodeWeightByChild` key scanned by `prune_stale_node_weights`
	/// (`None` = next call restarts from the beginning of the map).
	#[pallet::storage]
	pub type NodeWeightPruneCursor<T: Config> = StorageValue<_, T::AccountId, OptionQuery>;

	/// Last `FamilyWeight` key scanned by the orphan-family sweep in `prune_stale_node_weights`
	/// (`None` = next call restarts from the beginning of the map).
	#[pallet::storage]
	pub type FamilyWeightPruneCursor<T: Config> = StorageValue<_, T::AccountId, OptionQuery>;

	/// Last `FamilyActiveChildren` key visited by the family-weight recompute page
	/// (`None` = next call restarts from the beginning of the map).
	#[pallet::storage]
	pub type FamilyRecomputeCursor<T: Config> = StorageValue<_, T::AccountId, OptionQuery>;

	// -------------------------
	// Miner payment state
	// -------------------------

	/// Payment accrual for one miner uid: raw shard bytes integrated over blocks.
	#[derive(Clone, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
	pub struct MinerAccrual<BlockNumber> {
		/// Σ `shard_data_bytes × elapsed_blocks` since the last settlement.
		pub byte_blocks: u128,
		/// Block up to which `byte_blocks` has been accumulated.
		pub last_block: BlockNumber,
	}

	/// Why a payment settlement tick did not run.
	#[derive(Clone, Copy, Encode, Decode, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
	pub enum SettlementSkipReason {
		/// [`MinerPriceUsdPerGbBlock`] is zero (payments disabled).
		PriceUnset,
		/// The token price feed returned zero.
		TokenPriceUnavailable,
	}

	/// Price paid to miners, in USD per GiB of raw shard data per block
	/// (fixed-point, 18 decimals). `0` disables payment settlement entirely.
	#[pallet::storage]
	pub type MinerPriceUsdPerGbBlock<T> = StorageValue<_, u128, ValueQuery>;

	/// Payment accrual per miner uid (byte-blocks since the last settlement).
	#[pallet::storage]
	pub type MinerAccruals<T: Config> =
		StorageMap<_, Blake2_128Concat, u32, MinerAccrual<BlockNumberFor<T>>, OptionQuery>;

	/// Tokens owed to a family but not yet paid (carry-over from bank shortfalls).
	///
	/// Holds only families with active children: when a family goes fully
	/// inactive its row is moved to [`DepartedFamilyArrears`] (teardown paths),
	/// so the settlement's arrears walk stays bounded by `MaxFamilies`. (#79)
	#[pallet::storage]
	pub type FamilyArrears<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, u128, ValueQuery>;

	/// Tokens still owed to a family that has **left** the network (no active
	/// children) but could not be paid before it left because the bank was
	/// short. Moved here from [`FamilyArrears`] on family teardown so nothing
	/// owed is dropped, and paid down automatically from bank surplus by the
	/// settlement hook — a bounded slice per tick via [`DepartedArrearsCursor`].
	/// This map grows unbounded over the chain's life, which is why the payout
	/// is paginated rather than scanned in full. (#79)
	#[pallet::storage]
	pub type DepartedFamilyArrears<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, u128, ValueQuery>;

	/// Resume point for the bounded [`DepartedFamilyArrears`] payout page.
	/// `None` starts a fresh pass from the first key.
	#[pallet::storage]
	pub type DepartedArrearsCursor<T: Config> =
		StorageValue<_, T::AccountId, OptionQuery>;

	/// Last block a payment settlement ran at.
	#[pallet::storage]
	pub type LastSettlementBlock<T: Config> = StorageValue<_, BlockNumberFor<T>, OptionQuery>;

	// -------------------------
	// Attestation state
	// -------------------------

	/// Current attestation bucket (monotonic).
	#[pallet::storage]
	pub type CurrentAttestationBucket<T> = StorageValue<_, u32, ValueQuery>;

	/// Attestations by bucket (bounded list of attestation records).
	#[pallet::storage]
	pub type AttestationsByBucket<T: Config> = StorageMap<
		_,
		Blake2_128Concat,
		u32,
		BoundedVec<
			AttestationRecord<
				T::MaxShardHashLen,
				T::MaxWardenPubkeyLen,
				T::MaxSignatureLen,
				T::MaxMerkleProofLen,
				T::MaxWardenIdLen,
			>,
			T::MaxAttestations,
		>,
		ValueQuery,
	>;

	/// Epoch attestation commitments for third-party verification.
	///
	/// Maps epoch → commitment containing merkle roots and Arion content hash.
	/// The full attestation bundle can be retrieved from Arion using the content hash.
	#[pallet::storage]
	pub type EpochAttestationCommitments<T: Config> = StorageMap<
		_,
		Blake2_128Concat,
		u64,
		EpochAttestationCommitment<T::MaxContentHashLen>,
		OptionQuery,
	>;

	/// Registered wardens authorized to submit attestations.
	///
	/// Maps warden Ed25519 public key (32 bytes) → registration info.
	/// This enables third-party verification of warden authorization.
	#[pallet::storage]
	pub type RegisteredWardens<T: Config> =
		StorageMap<_, Blake2_128Concat, [u8; 32], WardenInfo<BlockNumberFor<T>>, OptionQuery>;

	/// Total count of active (not deregistered) wardens.
	#[pallet::storage]
	pub type ActiveWardenCount<T> = StorageValue<_, u32, ValueQuery>;

	// -------------------------
	// Registration state
	// -------------------------

	/// Whether registration lockup (reserve/unbond) is enabled.
	///
	/// If disabled:
	/// - `register_child` does not reserve deposits (deposit = 0)
	/// - global fee curve does not advance
	/// - `deregister_child` unbonding becomes immediate (still enforces cooldown)
	#[pallet::storage]
	pub type LockupEnabled<T> = StorageValue<_, bool, ValueQuery>;

	/// Runtime-configurable base deposit (floor for the global fee curve).
	#[pallet::storage]
	pub type BaseChildDepositValue<T: Config> = StorageValue<_, BalanceOf<T>, ValueQuery>;

	/// Number of current families: families with at least one `Active` child
	/// (`FamilyActiveChildren > 0`). Incremented when a family goes 0 -> 1 active
	/// children, decremented when it drops back to 0. `MaxFamilies` caps it.
	#[pallet::storage]
	pub type FamilyCount<T> = StorageValue<_, u32, ValueQuery>;

	/// Whether a family has already used its one-time free registration.
	#[pallet::storage]
	pub type FamilyUsedFreeSlot<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, bool, ValueQuery>;

	/// How many fee-free child registrations this family has consumed (lifetime).
	///
	/// `None` means “not populated yet”; [`Pallet::family_free_slots_used`] falls back to
	/// [`FamilyUsedFreeSlot`] so existing chains keep the same economics without a migration.
	#[pallet::storage]
	pub type FamilyFreeSlotsUsed<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, u32, OptionQuery>;

	/// Admin-configurable number of fee-free registrations per family before the global paid curve.
	///
	/// `None` means use the implicit default of **1** (matches pre-storage behavior). Setting `Some(0)`
	/// disables free registrations (every paid registration uses the global curve when lockup is on).
	#[pallet::storage]
	pub type FreeChildSlotsPerFamily<T> = StorageValue<_, u32, OptionQuery>;

	/// Active children count per family.
	#[pallet::storage]
	pub type FamilyActiveChildren<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, u32, ValueQuery>;

	/// Total active children across all families.
	#[pallet::storage]
	pub type TotalActiveChildren<T> = StorageValue<_, u32, ValueQuery>;

	/// Global next required deposit for paid child registration (network-wide adaptive fee).
	#[pallet::storage]
	pub type GlobalNextDeposit<T: Config> = StorageValue<_, BalanceOf<T>, ValueQuery>;

	/// Last block when a paid child registration happened (for lazy halving).
	#[pallet::storage]
	pub type GlobalLastPaidRegistrationBlock<T: Config> =
		StorageValue<_, BlockNumberFor<T>, ValueQuery>;

	/// Child registration record (only while Active/Unbonding).
	#[pallet::storage]
	pub type ChildRegistrations<T: Config> = StorageMap<
		_,
		Blake2_128Concat,
		T::AccountId,
		ChildRegistration<T::AccountId, BlockNumberFor<T>, BalanceOf<T>>,
		OptionQuery,
	>;

	/// Node id → current child (active only).
	#[pallet::storage]
	pub type NodeIdToChild<T: Config> =
		StorageMap<_, Blake2_128Concat, [u8; 32], T::AccountId, OptionQuery>;

	/// Prevent replay across (de)registration cycles: nonce per node id.
	#[pallet::storage]
	pub type NodeIdNonce<T: Config> = StorageMap<_, Blake2_128Concat, [u8; 32], u64, ValueQuery>;

	/// Cooldown until (block number) for child accounts (after deregistration).
	#[pallet::storage]
	pub type ChildCooldownUntil<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, BlockNumberFor<T>, ValueQuery>;

	/// Cooldown until for node ids (after deregistration).
	#[pallet::storage]
	pub type NodeIdCooldownUntil<T: Config> =
		StorageMap<_, Blake2_128Concat, [u8; 32], BlockNumberFor<T>, ValueQuery>;

	/// Active children list per family (needed to aggregate per-family weights safely).
	#[pallet::storage]
	pub type FamilyChildren<T: Config> = StorageMap<
		_,
		Blake2_128Concat,
		T::AccountId,
		BoundedVec<T::AccountId, T::MaxChildrenPerFamily>,
		ValueQuery,
	>;

	/// Upper bound on [`AdminAccounts`].
	pub const MAX_ADMIN_ACCOUNTS: u32 = 16;

	/// Upper bound on entries in one `update_multiple_user_file_sizes` call.
	pub const MAX_USER_FILE_SIZE_UPDATES_PER_CALL: u32 = 1_000;

	/// Accounts authorised as the runtime's Arion admin (the runtime wires its
	/// `EnsureSignedBy` admin origins to this list). Kept in storage rather than
	/// hardcoded so the key can be rotated by root via [`Pallet::set_admin_accounts`]
	/// without a runtime upgrade. Stored sorted and deduplicated.
	#[pallet::storage]
	pub type AdminAccounts<T: Config> =
		StorageValue<_, BoundedVec<T::AccountId, ConstU32<MAX_ADMIN_ACCOUNTS>>, ValueQuery>;

	#[pallet::genesis_config]
	#[derive(frame_support::DefaultNoBound)]
	pub struct GenesisConfig<T: Config> {
		pub base_child_deposit: Option<BalanceOf<T>>,
		pub lockup_enabled: bool,
		pub admin_accounts: Vec<T::AccountId>,
	}

	#[pallet::genesis_build]
	impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
		fn build(&self) {
			if let Some(deposit) = &self.base_child_deposit {
				BaseChildDepositValue::<T>::put(deposit);
			}
			LockupEnabled::<T>::put(self.lockup_enabled);
			if !self.admin_accounts.is_empty() {
				let admins = Pallet::<T>::normalize_admins(self.admin_accounts.clone())
					.expect("genesis: too many arion admin accounts");
				AdminAccounts::<T>::put(admins);
			}
		}
	}

	// -------------------------
	// Incentive weights (validator-reported)
	// -------------------------

	/// Current weight bucket (monotonic).
	#[pallet::storage]
	pub type CurrentWeightBucket<T> = StorageValue<_, u32, ValueQuery>;

	/// Latest per-node (child) weight.
	#[pallet::storage]
	pub type NodeWeightByChild<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, u16, ValueQuery>;

	/// Last bucket when a node (child) weight was updated.
	#[pallet::storage]
	pub type NodeWeightLastBucket<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, u32, ValueQuery>;

	/// Latest validator-reported quality inputs per node (child).
	#[pallet::storage]
	pub type NodeQualityByChild<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, NodeQuality, OptionQuery>;

	/// Latest raw (unsmoothed) family weight (derived from node weights).
	#[pallet::storage]
	pub type FamilyWeightRaw<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, u16, ValueQuery>;

	/// Latest smoothed family weight (EMA + delta clamp).
	#[pallet::storage]
	pub type FamilyWeight<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, u16, ValueQuery>;

	/// First bucket a family became active (for newcomer grace).
	#[pallet::storage]
	pub type FamilyFirstSeenBucket<T: Config> =
		StorageMap<_, Blake2_128Concat, T::AccountId, u32, OptionQuery>;

	// the file size where the key is encoded file hash
	#[pallet::storage]
	#[pallet::getter(fn user_total_files_size)]
	pub type UserTotalFilesSize<T: Config> = StorageMap<_, Blake2_128Concat, T::AccountId, u128>;

	// the file size where the key is encoded file hash
	#[pallet::storage]
	#[pallet::getter(fn user_total_files_count)]
	pub type UserTotalFilesCount<T: Config> = StorageMap<_, Blake2_128Concat, T::AccountId, u128>;

	#[pallet::event]
	#[pallet::generate_deposit(pub(super) fn deposit_event)]
	pub enum Event<T: Config> {
		/// A new CRUSH epoch was published.
		CrushMapPublished {
			epoch: u64,
			miners: u32,
			root: H256,
		},
		/// Miner stats were updated for a bucket.
		MinerStatsUpdated {
			bucket: u32,
			updates: u32,
		},
		/// Attestations were submitted for a bucket.
		AttestationsSubmitted {
			bucket: u32,
			count: u32,
		},
		/// Attestation commitment was submitted for an epoch.
		AttestationCommitmentSubmitted {
			epoch: u64,
			attestation_count: u32,
			attestation_merkle_root: [u8; 32],
			warden_pubkey_merkle_root: [u8; 32],
		},
		/// A child node was registered under a family.
		ChildRegistered {
			family: T::AccountId,
			child: T::AccountId,
			node_id: [u8; 32],
			deposit: BalanceOf<T>,
		},
		/// A child node was deregistered and entered unbonding.
		ChildDeregistered {
			family: T::AccountId,
			child: T::AccountId,
			node_id: [u8; 32],
			unbonding_end: BlockNumberFor<T>,
			cooldown_end: BlockNumberFor<T>,
		},
		/// A child’s deposit was unbonded and released.
		ChildUnbonded {
			family: T::AccountId,
			child: T::AccountId,
			node_id: [u8; 32],
			amount: BalanceOf<T>,
		},
		/// Node weights were updated for a bucket.
		NodeWeightsUpdated {
			bucket: u32,
			updates: u32,
		},
		/// Family weights were recomputed for a bucket.
		FamilyWeightsComputed {
			bucket: u32,
			families: u32,
		},
		/// Registration lockup was enabled/disabled by admin.
		LockupEnabledSet {
			enabled: bool,
		},
		/// Base child deposit floor was set by admin.
		BaseChildDepositSet {
			deposit: BalanceOf<T>,
		},
		/// Number of fee-free child registrations per family was set by admin.
		FreeChildSlotsPerFamilySet {
			slots: u32,
		},
		/// A warden was registered and authorized to submit attestations.
		WardenRegistered {
			warden_pubkey: [u8; 32],
			registered_at: BlockNumberFor<T>,
		},
		/// A warden was deregistered and can no longer submit attestations.
		WardenDeregistered {
			warden_pubkey: [u8; 32],
			deregistered_at: BlockNumberFor<T>,
		},
		/// Old attestation buckets were pruned.
		AttestationBucketsPruned {
			pruned_count: u32,
			oldest_remaining: u32,
		},
		CrushEpochsPruned {
			start_epoch: u64,
			pruned: u32,
			next_epoch: u64,
		},
		/// Stale node weight/quality entries of non-active children were pruned.
		StaleNodeWeightsPruned {
			children_pruned: u32,
			families_pruned: u32,
		},
		UserStatsUpdated {
			user: T::AccountId,
			size: u128,
			count: u128,
		},
		UserFilesUpdated {
			user: T::AccountId,
			size: u128,
			count: u128,
		},
		/// User storage usage metrics were updated by a validator.
		UserStorageUsageUpdated {
			user: T::AccountId,
			total_file_size: u128,
			total_file_count: u128,
			drive_file_size: u128,
			drive_file_count: u128,
			s3_file_size: u128,
			s3_file_count: u128,
		},
		/// Miner payment price was set by admin (USD per GiB per block, 18 decimals).
		MinerPriceSet {
			price_usd_per_gb_block: u128,
		},
		/// A miner payment settlement completed.
		MinerPaymentSettled {
			block: BlockNumberFor<T>,
			families: u32,
			tokens_due: u128,
			tokens_paid: u128,
		},
		/// A family received a payout. `staked` is false when bonding failed and
		/// the amount was left as free balance on the family account.
		FamilyPaid {
			family: T::AccountId,
			tokens: u128,
			staked: bool,
		},
		/// A family that had already left the network was paid down from the
		/// departed-debt ledger, in free balance (no bond). `remaining` is what
		/// it is still owed after this payout (`0` = cleared from the ledger).
		DepartedFamilyPaid {
			family: T::AccountId,
			tokens: u128,
			remaining: u128,
		},
		/// A settlement tick was skipped. Accruals keep accumulating.
		MinerPaymentSkipped {
			reason: SettlementSkipReason,
		},
		/// A deregistered child's accrued-but-unpaid byte-blocks were forfeited
		/// (deregistration = loss, by design).
		MinerAccrualForfeited {
			family: T::AccountId,
			uid: u32,
			byte_blocks: u128,
		},
		/// A registered child was bound to the uid the CRUSH map assigns its
		/// node. Until this fires the child accrues nothing, so its absence is
		/// the signal that a miner is onboarded but unpayable.
		MinerUidBound {
			child: T::AccountId,
			uid: u32,
		},
		/// The map moved `uid` from `from` to `to`. Accrual follows the uid, so
		/// the map has to win here: leaving `from` bound would pay it for `to`'s
		/// bytes. Any unpaid accrual `from` had under `uid` is forfeited and
		/// reported separately as [`Event::MinerAccrualForfeited`].
		MinerUidReassigned {
			uid: u32,
			from: T::AccountId,
			to: T::AccountId,
		},
		/// Root replaced the Arion admin account set.
		AdminAccountsSet { admins: Vec<T::AccountId> },
	}

	#[pallet::error]
	pub enum Error<T> {
		/// More admin accounts than [`MAX_ADMIN_ACCOUNTS`].
		TooManyAdminAccounts,
		/// The admin account set must not be empty (that would lock out every admin call).
		EmptyAdminAccounts,
		/// Epoch is not strictly increasing.
		EpochRegression,
		/// Epoch already exists.
		EpochAlreadyExists,
		/// Miner list must be sorted by uid and unique.
		MinerListNotSortedOrNotUnique,
		/// Too many miners.
		TooManyMiners,
		/// Too many stats updates in one call.
		TooManyStatsUpdates,
		/// Stats bucket regression.
		StatsBucketRegression,
		/// Family is not registered (per `FamilyRegistry` hook).
		FamilyNotRegistered,
		/// Proxy verification failed (per `ProxyVerifier` hook).
		ProxyVerificationFailed,
		/// Too many families.
		TooManyFamilies,
		/// Too many active children total.
		TooManyChildrenTotal,
		/// Too many active children in this family.
		TooManyChildrenInFamily,
		/// Child is already registered.
		ChildAlreadyRegistered,
		/// Child is not registered.
		ChildNotRegistered,
		/// Child is in cooldown.
		ChildInCooldown,
		/// Node id is already registered.
		NodeIdAlreadyRegistered,
		/// Node id is in cooldown.
		NodeIdInCooldown,
		/// Invalid node signature.
		InvalidNodeSignature,
		/// Child is not currently active (cannot be deregistered).
		ChildNotActive,
		/// Child is not in unbonding state.
		NotUnbonding,
		/// Unbonding not finished yet.
		UnbondingNotReady,
		/// Failed to reserve required deposit.
		InsufficientDeposit,
		/// CRUSH map includes a miner that is not registered (when enforcement is enabled).
		MinerNotRegistered,
		/// Weight bucket regression.
		WeightBucketRegression,
		/// Too many node weight updates.
		TooManyNodeWeightUpdates,
		/// Attestation bucket regression.
		AttestationBucketRegression,
		/// Too many attestations in one call.
		TooManyAttestations,
		/// Attestation list is full for this bucket.
		AttestationBucketFull,
		/// Invalid attestation signature.
		InvalidAttestationSignature,
		/// Attestation commitment already exists for this epoch.
		AttestationCommitmentAlreadyExists,
		/// Invalid content hash length (expected 32 bytes for BLAKE3).
		InvalidContentHashLength,
		/// Warden is already registered.
		WardenAlreadyRegistered,
		/// Warden is not registered.
		WardenNotRegistered,
		/// Attestation submitted by unregistered warden.
		UnregisteredWarden,
		/// Cannot prune buckets within retention period.
		PruningWithinRetentionPeriod,
		NodeNotRegistered,
		InvalidNodeType,
		FamilyNotFound,
		EmptyAttestations,
		/// Same attestation (identical Ed25519 signature) already in this bucket or repeated in the batch.
		DuplicateAttestation,
		/// Reserved balance was lower than expected; full deposit could not be unreserved.
		PartialUnreserve,
		/// `EpochCrushMapRetention` is zero; historical CRUSH epoch pruning is disabled.
		CrushEpochPruningDisabled,
		/// Batch size for `prune_historical_crush_epochs` is zero or exceeds the configured cap.
		InvalidCrushEpochPruneBatch,
		/// `start_epoch` is already past the stale cutover; no stale epochs to remove from this start.
		CrushEpochPruneStartBeyondCutoff,
		/// `max_buckets` for `prune_attestation_buckets` is zero or exceeds [`Config::MaxAttestationBucketsPrunePerCall`].
		InvalidAttestationPruneBatch,
		/// `free_child_slots_per_family` exceeds [`Config::MaxChildrenPerFamily`].
		FreeChildSlotsPerFamilyTooLarge,
		/// Batch/staleness parameters for `prune_stale_node_weights` are out of bounds.
		InvalidNodeWeightPruneBatch,
		/// More than [`MAX_USER_FILE_SIZE_UPDATES_PER_CALL`] entries in `update_multiple_user_file_sizes`.
		TooManyUserFileSizeUpdates,
	}

	impl<T: Config> Pallet<T> {
		fn now() -> BlockNumberFor<T> {
			<frame_system::Pallet<T>>::block_number()
		}

		fn base_child_deposit() -> BalanceOf<T> {
			let cur = BaseChildDepositValue::<T>::get();
			if cur.is_zero() {
				let d = T::BaseChildDeposit::get();
				BaseChildDepositValue::<T>::put(d);
				d
			} else {
				cur
			}
		}

		/// Fee-free registrations allowed per family when lockup is enabled (`None` → 1).
		pub fn free_child_slots_per_family() -> u32 {
			FreeChildSlotsPerFamily::<T>::get().unwrap_or(1)
		}

		/// Lifetime count of fee-free registrations consumed by this family (legacy-aware).
		pub fn family_free_slots_used(family: &T::AccountId) -> u32 {
			if let Some(n) = FamilyFreeSlotsUsed::<T>::get(family) {
				n
			} else if FamilyUsedFreeSlot::<T>::get(family) {
				1
			} else {
				0
			}
		}

		fn global_next_deposit_floor_init() -> BalanceOf<T> {
			let base = Self::base_child_deposit();
			let cur = GlobalNextDeposit::<T>::get();
			if cur.is_zero() {
				GlobalNextDeposit::<T>::put(base);
				base
			} else if cur < base {
				GlobalNextDeposit::<T>::put(base);
				base
			} else {
				cur
			}
		}

		/// Helper function to get all keys of UserTotalFilesSize storage item
		pub fn get_all_users() -> Vec<T::AccountId> {
			UserTotalFilesSize::<T>::iter().map(|(key, _)| key).collect()
		}

		/// Helper function to delete entries for a given AccountId
		pub fn delete_user_entries(account_id: T::AccountId) {
			UserTotalFilesSize::<T>::remove(&account_id);
			UserTotalFilesCount::<T>::remove(&account_id);
		}

		/// Remove [`MinerStatsByUid`], [`MinerAccruals`] and [`ChildMinerUid`] for a
		/// deregistered child. Accrued-but-unpaid byte-blocks are **forfeited by
		/// design** (deregistration = loss) — made explicit and auditable via
		/// [`Event::MinerAccrualForfeited`] instead of relying on pruning order.
		pub fn clear_miner_uid_and_stats_for_child(child: &T::AccountId) {
			if let Some(uid) = ChildMinerUid::<T>::get(child) {
				if uid != 0 {
					// Integrate up to now first so the forfeited amount is exact.
					Self::accrue_miner_bytes(uid, Self::now());
					if let Some(acc) = MinerAccruals::<T>::take(uid) {
						if acc.byte_blocks > 0 {
							if let Some(reg) = ChildRegistrations::<T>::get(child) {
								Self::deposit_event(Event::MinerAccrualForfeited {
									family: reg.family,
									uid,
									byte_blocks: acc.byte_blocks,
								});
							}
						}
					}
				}
				MinerStatsByUid::<T>::remove(uid);
				ChildMinerUid::<T>::remove(child);
				MinerUidToChild::<T>::remove(uid);
			}
		}

		fn find_uid_for_node_in_epoch(epoch: u64, node_id: &[u8; 32]) -> Option<u32> {
			EpochMiners::<T>::get(epoch)
				.and_then(|miners| miners.iter().find(|m| m.node_id == *node_id).map(|m| m.uid))
		}

		/// Bind each mapped node's authority-assigned uid to the child that
		/// registered it.
		///
		/// This is the only binding that fires in the steady state. A node
		/// cannot be in the CRUSH map before it is registered on-chain — the
		/// validator refuses to admit unregistered nodes to the cluster — so
		/// `register_child` always runs *before* the node has a uid, and the
		/// lookup there finds nothing. Binding here, when the authority-signed
		/// map arrives, is what makes a registered miner payable at all.
		///
		/// The uid is never taken from the registrant, so a family cannot claim
		/// a uid belonging to a node it does not run.
		/// Make the on-chain uid bindings match the authority-signed map.
		///
		/// The map is authoritative because **accrual follows the uid, not the
		/// binding**: `submit_miner_stats` writes `MinerStatsByUid[uid]` from the
		/// authority's view of who holds that uid. So if a binding disagrees
		/// with the map, the stale holder is paid for the new node's bytes.
		/// Refusing to move a uid would not avoid that — it would cause it.
		///
		/// Two passes: retire every binding the map contradicts, then install
		/// the map's. One pass cannot work, because the uid a node is losing may
		/// be the uid another node in the same map is gaining.
		fn bind_uids_from_crush_map(miners: &EpochMinerList<T>) {
			let now = Self::now();
			let mut desired: Vec<(T::AccountId, u32)> = Vec::new();
			for m in miners.iter() {
				if m.uid == 0 {
					continue;
				}
				if let Some(child) = NodeIdToChild::<T>::get(m.node_id) {
					desired.push((child, m.uid));
				}
			}

			// Pass 1: detach every mapped child from a uid the map disagrees
			// with, holding its accrued byte-blocks aside. Doing all of these
			// before any insert is what lets two nodes exchange uids: the uid
			// one is losing is free by the time the other claims it.
			let mut carried: Vec<(T::AccountId, u128)> = Vec::new();
			for (child, uid) in desired.iter() {
				if let Some(old_uid) = ChildMinerUid::<T>::get(child) {
					if old_uid != *uid {
						let bb = Self::detach_uid(child, old_uid, now);
						if bb > 0 {
							carried.push((child.clone(), bb));
						}
					}
				}
			}

			// Pass 2: a uid still held here belongs to a child the map has
			// dropped. It loses the uid, and its unpaid accrual is forfeited
			// explicitly rather than stranded for a later prune to delete.
			for (child, uid) in desired.iter() {
				if let Some(holder) = MinerUidToChild::<T>::get(uid) {
					if holder != *child {
						let bb = Self::detach_uid(&holder, *uid, now);
						if bb > 0 {
							if let Some(reg) = ChildRegistrations::<T>::get(&holder) {
								Self::deposit_event(Event::MinerAccrualForfeited {
									family: reg.family,
									uid: *uid,
									byte_blocks: bb,
								});
							}
						}
						Self::deposit_event(Event::MinerUidReassigned {
							uid: *uid,
							from: holder,
							to: child.clone(),
						});
					}
				}
			}

			// Pass 3: install the map's bindings and restore carried accrual.
			for (child, uid) in desired {
				// The reverse entry is written unconditionally: pass 2 may have
				// cleared it while displacing a stale holder even though the
				// forward entry was already correct. Leaving it empty would let
				// `register_child`, which only checks the reverse direction,
				// hand the same uid to a second child.
				if ChildMinerUid::<T>::get(&child) != Some(uid) {
					ChildMinerUid::<T>::insert(&child, uid);
					Self::deposit_event(Event::MinerUidBound { child: child.clone(), uid });
				}
				MinerUidToChild::<T>::insert(uid, &child);
			}
			for (child, bb) in carried {
				if let Some(uid) = ChildMinerUid::<T>::get(&child) {
					MinerAccruals::<T>::mutate(uid, |acc| {
						let mut a =
							acc.take().unwrap_or(MinerAccrual { byte_blocks: 0, last_block: now });
						a.byte_blocks = ByteBlocks::new(a.byte_blocks)
							.saturating_add(ByteBlocks::new(bb))
							.get();
						a.last_block = now;
						*acc = Some(a);
					});
				}
			}
		}

		/// Detach `old_uid` from `child` and return the byte-blocks it had
		/// accrued but not been paid for.
		///
		/// Integrates up to `now` first, so the amount returned is exact rather
		/// than whatever happened to be banked at the last settlement. The
		/// caller decides whether that work follows the child to a new uid or is
		/// forfeited — leaving it attached to the old uid would strand it, since
		/// settlement only ever reads the uid a child currently holds.
		fn detach_uid(child: &T::AccountId, old_uid: u32, now: BlockNumberFor<T>) -> u128 {
			Self::accrue_miner_bytes(old_uid, now);
			let accrued = MinerAccruals::<T>::take(old_uid).map(|a| a.byte_blocks).unwrap_or(0);
			MinerStatsByUid::<T>::remove(old_uid);
			MinerUidToChild::<T>::remove(old_uid);
			ChildMinerUid::<T>::remove(child);
			accrued
		}

		/// Uids that still correspond to **active** children (registration + optional CRUSH map).
		fn collect_protected_miner_uids() -> Vec<u32> {
			let epoch = CurrentEpoch::<T>::get();
			let mut out: Vec<u32> = Vec::new();
			for (child, reg) in ChildRegistrations::<T>::iter() {
				if reg.status != ChildStatus::Active {
					continue;
				}
				if let Some(uid) = ChildMinerUid::<T>::get(&child) {
					if uid != 0 && !out.contains(&uid) {
						out.push(uid);
					}
				}
				if let Some(uid) = Self::find_uid_for_node_in_epoch(epoch, &reg.node_id) {
					if !out.contains(&uid) {
						out.push(uid);
					}
				}
			}
			out
		}

		/// Bounded pass over [`MinerStatsByUid`]: drop entries whose uid is not protected.
		fn prune_stale_miner_stats() {
			let max_scan = T::MinerStatsPruneMaxScanPerBlock::get();
			if max_scan == 0 {
				return;
			}
			let protected = Self::collect_protected_miner_uids();
			let start = MinerStatsPruneCursor::<T>::get();

			let keys: Vec<u32> = MinerStatsByUid::<T>::iter()
				.map(|(k, _)| k)
				.filter(|k| start.map(|s| *k > s).unwrap_or(true))
				.take(max_scan as usize)
				.collect();

			if keys.is_empty() {
				MinerStatsPruneCursor::<T>::kill();
				return;
			}

			for uid in &keys {
				let keep = protected.iter().any(|&p| p == *uid);
				if !keep {
					MinerStatsByUid::<T>::remove(uid);
					MinerAccruals::<T>::remove(uid);
				}
			}

			let last = *keys.last().expect("keys non-empty; qed");
			if (keys.len() as u32) < max_scan {
				MinerStatsPruneCursor::<T>::kill();
			} else {
				MinerStatsPruneCursor::<T>::put(last);
			}
		}

		/// The pallet account, used as the whitelisted requester identity
		/// towards the payout source. Funds are paid to families directly and
		/// never transit this account.
		pub fn account_id() -> T::AccountId {
			<T as Config>::PalletId::get().into_account_truncating()
		}

		/// Integrate the currently stored `shard_data_bytes` of `uid` over the
		/// blocks elapsed since the last accrual, up to `now`.
		fn accrue_miner_bytes(uid: u32, now: BlockNumberFor<T>) {
			let prev_bytes =
				Bytes::new(MinerStatsByUid::<T>::get(uid).map(|s| s.shard_data_bytes).unwrap_or(0));
			MinerAccruals::<T>::mutate(uid, |acc| {
				let mut a = acc.take().unwrap_or(MinerAccrual { byte_blocks: 0, last_block: now });
				let elapsed =
					Blocks::new(now.saturating_sub(a.last_block).saturated_into::<u128>());
				a.byte_blocks =
					ByteBlocks::new(a.byte_blocks).saturating_add(prev_bytes * elapsed).get();
				a.last_block = now;
				*acc = Some(a);
			});
		}

		/// Miner payment settlement: accrue all active children up to `now`,
		/// aggregate per family, pull funds from the payout source, distribute
		/// pro-rata on shortfall (delta → [`FamilyArrears`]) and bond each
		/// payout as stake on the family account.
		pub(crate) fn settle_miner_payments(now: BlockNumberFor<T>) {
			let price = UsdPerGibBlock::new(MinerPriceUsdPerGbBlock::<T>::get());
			if price.get() == 0 {
				Self::deposit_event(Event::MinerPaymentSkipped {
					reason: SettlementSkipReason::PriceUnset,
				});
				return;
			}
			let token_price = Usd::new(T::TokenPriceUsd::get());
			if token_price.get() == 0 {
				Self::deposit_event(Event::MinerPaymentSkipped {
					reason: SettlementSkipReason::TokenPriceUnavailable,
				});
				return;
			}

			// Accrue every active child up to `now`, convert and aggregate per
			// family.
			//
			// Iterate `FamilyChildren`, not `ChildRegistrations::iter()`. The
			// former holds exactly the Active children — a child is pushed on
			// `register_child` and `swap_remove`d on `deregister_child`, while
			// `ChildRegistrations` keeps the row as `Unbonding` until
			// `claim_unbonded`. Its key set is the current families, each key
			// dropped by `cleanup_family_when_no_active_children` when the
			// family's active count hits zero. So this walk touches at most
			// `MaxFamilies` keys x `MaxChildrenPerFamily` children =
			// `MaxChildrenTotal`, exactly the bound the hook declares. Walking
			// `ChildRegistrations::iter()` instead scanned every unbonding/stale
			// row too, so the declared weight was not a true upper bound (#79).
			//
			// The per-child `ChildRegistrations` read (and `Active` check) stay:
			// they cost no more than the old `iter()` already did, and keep the
			// "only an Active child is paid" guarantee even if the index ever
			// held a stale row. The family is keyed off the child's own record,
			// as before.
			let mut family_due: BTreeMap<T::AccountId, Tokens> = BTreeMap::new();
			for (_family, children) in FamilyChildren::<T>::iter() {
				for child in children.iter() {
					let Some(reg) = ChildRegistrations::<T>::get(child) else {
						continue;
					};
					if reg.status != ChildStatus::Active {
						continue;
					}
					let Some(uid) = ChildMinerUid::<T>::get(child) else {
						continue;
					};
					if uid == 0 {
						continue;
					}
					Self::accrue_miner_bytes(uid, now);
					let byte_blocks_snapshot =
						MinerAccruals::<T>::get(uid).map(|a| a.byte_blocks).unwrap_or(0);
					if byte_blocks_snapshot == 0 {
						continue;
					}
					let tokens = payment_math::tokens_for(
						ByteBlocks::new(byte_blocks_snapshot),
						price,
						token_price,
					);
					if tokens.is_zero() {
						// Dust: preserve byte_blocks for next settlement
						continue;
					}
					// Consume the accrual only now that it converts to a payable
					// amount; a zero-token settlement above leaves it for next time.
					MinerAccruals::<T>::mutate(uid, |acc| {
						if let Some(a) = acc.as_mut() {
							a.byte_blocks = 0;
						}
					});
					family_due
						.entry(reg.family.clone())
						.and_modify(|d| *d = d.saturating_add(tokens))
						.or_insert(tokens);
				}
			}

			// Include arrears carried over from previous shortfalls.
			for (family, owed) in FamilyArrears::<T>::iter() {
				if owed > 0 {
					let owed = Tokens::new(owed);
					family_due
						.entry(family)
						.and_modify(|d| *d = d.saturating_add(owed))
						.or_insert(owed);
				}
			}

			// Wide sum: folding with u128::saturating_add would collapse two
			// near-MAX dues into MAX and make `pro_rata` treat the pool as a
			// full cover, paying each family its full due (first AccountId
			// drains the bank). U256 keeps the true denominator.
			let total_due = sum_dues(family_due.values().copied());
			if total_due.is_zero() {
				// No active dues this tick, but the bank may still owe families
				// that have left — pay down a bounded slice of that debt. (#79)
				Self::pay_departed_family_arrears(&Self::account_id());
				LastSettlementBlock::<T>::put(now);
				return;
			}

			// The bank pays each family directly. Funds never transit an
			// intermediate account, so an undeliverable payout (e.g. below the
			// destination's existential deposit) stays in the bank — nothing is
			// stranded on the pallet account or burned as dust — and retries
			// via arrears at the next settlement. (Design: G. Delkos.)
			let requester = Self::account_id();
			let pool = Tokens::new(T::PayoutSource::available().saturated_into::<u128>());

			let mut families = 0u32;
			let mut tokens_paid_sum = Tokens::new(0);
			for (family, due) in family_due.iter() {
				// Pro-rata split when the bank cannot cover everything.
				let pay = payment_math::pro_rata_wide(*due, pool, total_due);
				let paid = if pay.is_zero() {
					Tokens::new(0)
				} else {
					Tokens::new(
						T::PayoutSource::request_payment(
							&requester,
							family,
							pay.get().saturated_into(),
						)
						.saturated_into(),
					)
				};
				let arrears = due.saturating_sub(paid);
				if arrears.is_zero() {
					FamilyArrears::<T>::remove(family);
				} else {
					FamilyArrears::<T>::insert(family, arrears.get());
				}
				if paid.is_zero() {
					continue;
				}
				let amount: BalanceOf<T> = paid.get().saturated_into();
				// Lock the payout as stake. On failure the tokens remain as free
				// balance on the family account — never roll back the payment.
				let bond_result = if T::Staking::stake(family).is_ok() {
					T::Staking::bond_extra(family, amount)
				} else {
					T::Staking::bond(family, amount, family)
				};
				if let Err(e) = &bond_result {
					log::warn!(
						target: "runtime::arion",
						"settlement: bonding payout for family {:?} failed (funds stay liquid): {:?}",
						family,
						e
					);
				}
				let staked = bond_result.is_ok();
				families = families.saturating_add(1);
				tokens_paid_sum = tokens_paid_sum.saturating_add(paid);
				Self::deposit_event(Event::FamilyPaid {
					family: family.clone(),
					tokens: paid.get(),
					staked,
				});
			}

			// Pay down debt owed to families that have already left, from
			// whatever the bank has left after the active families above were
			// settled (active miners have priority; departed debt drains from
			// surplus). A bounded slice per tick via the cursor, so the hook
			// stays within its declared weight however large the ledger. (#79)
			Self::pay_departed_family_arrears(&requester);

			LastSettlementBlock::<T>::put(now);
			Self::deposit_event(Event::MinerPaymentSettled {
				block: now,
				families,
				tokens_due: total_due_for_event(total_due),
				tokens_paid: tokens_paid_sum.get(),
			});
		}

		/// Pay down [`DepartedFamilyArrears`] from whatever the bank has
		/// available right now, in free balance (no bond — the family has left).
		///
		/// Bounded, resumable page over the ledger, mirroring the family-weight
		/// recompute cursor: `iter_from` resumes strictly after the parked key,
		/// `.take(max)` costs exactly `max` reads, and a short page means the map
		/// ended so the cursor resets for a fresh pass. The ledger grows unbounded
		/// over the chain's life, so touching only this slice per tick is what
		/// keeps the settlement hook within its declared weight. (#79)
		///
		/// The scan is split from the payout so the map is not mutated while an
		/// iterator borrows it: collect the page first, park the cursor, then pay.
		fn pay_departed_family_arrears(requester: &T::AccountId) {
			let max = T::MaxDepartedPayoutsPerBlock::get();
			if max == 0 {
				return;
			}

			let page = match DepartedArrearsCursor::<T>::get() {
				Some(last) => DepartedFamilyArrears::<T>::iter_from(
					DepartedFamilyArrears::<T>::hashed_key_for(&last),
				),
				None => DepartedFamilyArrears::<T>::iter(),
			};
			let mut scanned: u32 = 0;
			let mut last_scanned: Option<T::AccountId> = None;
			let mut owed_page: sp_std::vec::Vec<(T::AccountId, u128)> = sp_std::vec::Vec::new();
			for (family, owed) in page.take(max as usize) {
				scanned = scanned.saturating_add(1);
				last_scanned = Some(family.clone());
				owed_page.push((family, owed));
			}

			// A short page means the map ended inside it: reset to start a fresh
			// pass next tick. Otherwise park at the last key visited; `iter_from`
			// resumes strictly after it, so parking on a key this call then
			// removes is still a valid resume point.
			if scanned < max {
				DepartedArrearsCursor::<T>::kill();
			} else if let Some(last) = last_scanned {
				DepartedArrearsCursor::<T>::put(last);
			}

			// Pay from whatever the bank has after active families were settled.
			let mut budget = T::PayoutSource::available().saturated_into::<u128>();
			for (family, owed) in owed_page {
				if owed == 0 {
					DepartedFamilyArrears::<T>::remove(&family);
					continue;
				}
				if budget == 0 {
					// Nothing left this tick; the rest of the page waits for a
					// later settlement (the cursor already advanced past them, so
					// they are revisited once it wraps around).
					break;
				}
				let pay = owed.min(budget);
				let paid = T::PayoutSource::request_payment(requester, &family, pay.saturated_into())
					.saturated_into::<u128>();
				if paid == 0 {
					// Undeliverable (e.g. below the existential deposit): leave
					// the debt recorded and retry on a later pass.
					continue;
				}
				budget = budget.saturating_sub(paid);
				let remaining = owed.saturating_sub(paid);
				if remaining == 0 {
					DepartedFamilyArrears::<T>::remove(&family);
				} else {
					DepartedFamilyArrears::<T>::insert(&family, remaining);
				}
				Self::deposit_event(Event::DepartedFamilyPaid {
					family,
					tokens: paid,
					remaining,
				});
			}
		}

		/// Remove per-child weight / quality tracking (avoids stale keys after deregistration).
		fn remove_child_node_weight_entries(child: &T::AccountId) {
			NodeWeightByChild::<T>::remove(child);
			NodeWeightLastBucket::<T>::remove(child);
			NodeQualityByChild::<T>::remove(child);
		}

		/// Reset family-level registration and weight state when the family has no active children.
		///
		/// Call only after `FamilyActiveChildren` has been set to **0** and indices updated.
		fn cleanup_family_when_no_active_children(family: &T::AccountId) {
			if FamilyActiveChildren::<T>::get(family) != 0 {
				return;
			}
			// Preserve `FamilyUsedFreeSlot`: once a family claimed its first free child, it must not
			// get another free registration after all children deregister (anti-yoyo / MaxFamilies).
			FamilyFirstSeenBucket::<T>::remove(family);
			FamilyWeightRaw::<T>::remove(family);
			FamilyWeight::<T>::remove(family);
			FamilyChildren::<T>::remove(family);
			FamilyActiveChildren::<T>::remove(family);
			Self::move_arrears_to_departed(family);
			FamilyCount::<T>::put(FamilyCount::<T>::get().saturating_sub(1));
		}

		/// Move any unpaid bank-shortfall debt for a departing family out of the
		/// live [`FamilyArrears`] map and into [`DepartedFamilyArrears`].
		///
		/// Called from every family-teardown path. Keeps `FamilyArrears` holding
		/// only active families (so the settlement arrears walk is bounded by
		/// `MaxFamilies`) while preserving what the family is still owed — the
		/// settlement hook pays it down from bank surplus once funds exist. (#79)
		fn move_arrears_to_departed(family: &T::AccountId) {
			let owed = FamilyArrears::<T>::take(family);
			if owed > 0 {
				DepartedFamilyArrears::<T>::mutate(family, |d| *d = d.saturating_add(owed));
			}
		}

		/// Remove a family and every child it has, releasing their deposits.
		///
		/// Atomic: the body runs in its own storage layer, so an error midway
		/// (a child without a registration, a short reserve) rolls back every
		/// write already made — the children list, released deposits, removed
		/// indices — instead of leaving a half-deleted family. It needs its own
		/// layer because its caller (`purge_nodes_if_deregistered_on_bittensor`)
		/// runs from a hook, where no dispatch layer exists (#75).
		pub fn deregister_family(family_id: T::AccountId) -> DispatchResult {
			frame_support::storage::with_storage_layer(|| Self::do_deregister_family(&family_id))
		}

		fn do_deregister_family(family_id: &T::AccountId) -> DispatchResult {
			let family_id = family_id.clone();
			// Ensure the family exists
			if FamilyActiveChildren::<T>::contains_key(&family_id) {
				// Legacy rows hold 0 for a family that dropped out before the
				// drop-to-zero decrement existed; such a family is not counted.
				let was_current = FamilyActiveChildren::<T>::get(&family_id) > 0;
				let now = Self::now();
				let cooldown_end = now.saturating_add(T::UnregisterCooldownBlocks::get());

				// Remove all miners associated with this family
				let miners = FamilyChildren::<T>::take(&family_id);
				for miner in miners.iter() {
					// Remove miner from relevant storage maps
					let reg = ChildRegistrations::<T>::get(miner)
						.ok_or(Error::<T>::ChildNotRegistered)?;
					NodeIdToChild::<T>::remove(reg.node_id);
					// Release on the recorded deposit, never on the live switch
					// (see `claim_unbonded`).
					let amount = reg.deposit;
					if !amount.is_zero() {
						let unreleased = T::DepositCurrency::unreserve(&family_id, amount);
						ensure!(unreleased.is_zero(), Error::<T>::PartialUnreserve);
					}

					// Same anti-yoyo as `deregister_child`: cooldowns + nonce bump before dropping records
					ChildCooldownUntil::<T>::insert(miner, cooldown_end);
					NodeIdCooldownUntil::<T>::insert(reg.node_id, cooldown_end);
					let nonce = NodeIdNonce::<T>::get(reg.node_id);
					NodeIdNonce::<T>::insert(reg.node_id, nonce.saturating_add(1));

					Self::clear_miner_uid_and_stats_for_child(miner);
					Self::remove_child_node_weight_entries(miner);
					ChildRegistrations::<T>::remove(miner);
					TotalActiveChildren::<T>::put(
						TotalActiveChildren::<T>::get().saturating_sub(1),
					);
				}

				// Remove family-related storage entries
				FamilyActiveChildren::<T>::remove(&family_id);
				FamilyChildren::<T>::remove(&family_id);
				// Do not clear `FamilyUsedFreeSlot`: family must not reclaim a “first free child” slot.
				FamilyFirstSeenBucket::<T>::remove(&family_id);
				FamilyWeightRaw::<T>::remove(&family_id);
				FamilyWeight::<T>::remove(&family_id);
				// Preserve any unpaid debt in the departed-debt ledger (#79).
				Self::move_arrears_to_departed(&family_id);

				if was_current {
					FamilyCount::<T>::put(FamilyCount::<T>::get().saturating_sub(1));
				}
			}
			Ok(())
		}

		/// Lazily halves the global next deposit based on time since last paid registration.
		/// Never goes below `BaseChildDeposit`.
		fn apply_lazy_global_halving() -> BalanceOf<T> {
			let base = Self::base_child_deposit();
			let mut next = Self::global_next_deposit_floor_init();
			let period = T::GlobalDepositHalvingPeriodBlocks::get();
			if period.is_zero() {
				return next;
			}

			let last = GlobalLastPaidRegistrationBlock::<T>::get();
			let elapsed = Self::now().saturating_sub(last);

			// Compute number of full periods elapsed (best-effort conversion).
			let periods: u32 = {
				let e: u128 = TryInto::<u128>::try_into(elapsed).ok().unwrap_or(0);
				let p: u128 = TryInto::<u128>::try_into(period).ok().unwrap_or(0);
				if p == 0 {
					0
				} else {
					(e / p) as u32
				}
			};

			for _ in 0..periods {
				next /= 2u32.into();
				if next < base {
					next = base;
					break;
				}
			}
			GlobalNextDeposit::<T>::put(next);
			next
		}

		fn registration_message(
			family: &T::AccountId,
			child: &T::AccountId,
			node_id: &[u8; 32],
			nonce: u64,
		) -> Vec<u8> {
			// Domain-separated payload: SCALE("ARION_NODE_REG_V1", family, child, node_id, nonce)
			(b"ARION_NODE_REG_V1", family, child, node_id, nonce).encode()
		}

		fn verify_node_sig(node_id: [u8; 32], message: &[u8], sig: [u8; 64]) -> bool {
			let pk = ed25519::Public::from_raw(node_id);
			let sig = ed25519::Signature::from_raw(sig);
			sig.verify(message, &pk)
		}

		/// Verify attestation signature.
		///
		/// Constructs the canonical signing message from attestation fields and verifies
		/// the Ed25519 signature using the warden's public key.
		fn verify_attestation_sig(
			attestation: &AttestationRecord<
				T::MaxShardHashLen,
				T::MaxWardenPubkeyLen,
				T::MaxSignatureLen,
				T::MaxMerkleProofLen,
				T::MaxWardenIdLen,
			>,
		) -> bool {
			// Ensure warden_pubkey is exactly 32 bytes (Ed25519)
			let pubkey_bytes: [u8; 32] = match attestation.warden_pubkey.as_slice().try_into() {
				Ok(b) => b,
				Err(_) => return false,
			};

			// Ensure signature is exactly 64 bytes (Ed25519)
			let sig_bytes: [u8; 64] = match attestation.signature.as_slice().try_into() {
				Ok(b) => b,
				Err(_) => return false,
			};

			// Construct canonical message for signature verification
			// Domain-separated payload: SCALE(domain_sep, fields...)
			// IMPORTANT: Uses ATTESTATION_DOMAIN_SEPARATOR (&[u8] slice) which SCALE-encodes
			// with a length prefix, matching off-chain warden/validator encoding.
			let message = (
				ATTESTATION_DOMAIN_SEPARATOR,
				attestation.shard_hash.as_slice(),
				attestation.miner_uid,
				attestation.result.as_u8(),
				attestation.challenge_seed,
				attestation.block_number,
				attestation.timestamp,
				attestation.merkle_proof_sig_hash.as_slice(),
				attestation.warden_id.as_slice(),
			)
				.encode();

			// Verify Ed25519 signature
			let pk = ed25519::Public::from_raw(pubkey_bytes);
			let sig = ed25519::Signature::from_raw(sig_bytes);
			sig.verify(&message[..], &pk)
		}

		pub fn get_primary_account(
			proxy: &T::AccountId,
		) -> Result<Option<T::AccountId>, DispatchError> {
			// First check if this is actually a main account
			let (proxy_definitions, _) = pallet_proxy::Pallet::<T>::proxies(proxy);
			if !proxy_definitions.is_empty() {
				return Ok(Some(proxy.clone()));
			}

			// Get all validator nodes and their owners
			let validator_nodes = pallet_registration::Pallet::<T>::get_all_nodes_by_node_type(
				pallet_registration::NodeType::Validator,
			);

			let mut main_account = None;

			// Iterate through validator owners
			for node_info in validator_nodes {
				let (proxies, _) = pallet_proxy::Pallet::<T>::proxies(&node_info.owner);

				for p in proxies.iter() {
					if &p.delegate == proxy {
						main_account = Some(node_info.owner.clone());
						break;
					}
				}

				if main_account.is_some() {
					break;
				}
			}

			Ok(main_account)
		}

		fn ensure_miner_records_registered(
			miners: &BoundedVec<
				MinerRecord<T::AccountId, T::MaxEndpointLen, T::MaxHttpAddrLen>,
				T::MaxMiners,
			>,
		) -> DispatchResult {
			if !T::EnforceRegisteredMinersInMap::get() {
				return Ok(());
			}
			for m in miners.iter() {
				let child =
					NodeIdToChild::<T>::get(m.node_id).ok_or(Error::<T>::MinerNotRegistered)?;
				let reg =
					ChildRegistrations::<T>::get(&child).ok_or(Error::<T>::MinerNotRegistered)?;
				ensure!(reg.status == ChildStatus::Active, Error::<T>::MinerNotRegistered);
				ensure!(reg.family == m.family_id, Error::<T>::MinerNotRegistered);
			}
			Ok(())
		}

		fn clamp_u16(x: u16, lo: u16, hi: u16) -> u16 {
			if x < lo {
				lo
			} else if x > hi {
				hi
			} else {
				x
			}
		}

		fn ema_permille_u16(prev: u16, next: u16, alpha_permille: u32) -> u16 {
			let a = alpha_permille.min(1000) as u128;
			let inv = (1000u128).saturating_sub(a);
			let v: u128 = (prev as u128)
				.saturating_mul(inv)
				.saturating_add((next as u128).saturating_mul(a))
				/ 1000u128;
			v.min(u16::MAX as u128) as u16
		}

		/// Compute a family's weight by scoring its AGGREGATE contribution linearly, not by
		/// concave per-node or per-family curves. This makes the score invariant to how an
		/// operator splits data across children OR across distinct family accounts: 1 family
		/// with 40 TiB scores the same as 40 families with 1 TiB each. Piling on empty/dust
		/// children below [`Config::FamilyScoreFloorBytes`] adds nothing.
		///
		/// Only `Active` children whose quality was refreshed within
		/// [`Config::StaleChildBuckets`] contribute; dark children decay out naturally.
		///
		/// Each byte component scales linearly up to [`Config::FamilyScoreCeilBytes`] and is
		/// capped at [`Config::MaxFamilyScore`] (< `MaxFamilyWeight`), so the storage-type
		/// ceiling is unreachable.
		fn compute_family_weight_from_nodes(family: &T::AccountId, current_bucket: u32) -> u16 {
			let children = FamilyChildren::<T>::get(family);
			if children.is_empty() {
				return 0;
			}

			// Aggregate raw quality over fresh, Active children. u128 saturating adds:
			// even MaxChildrenPerFamily children reporting u128::MAX cannot overflow/panic.
			let stale = T::StaleChildBuckets::get();
			let floor = T::FamilyScoreFloorBytes::get();
			let ceil = T::FamilyScoreCeilBytes::get().max(floor.saturating_add(1)).max(1);
			let mut st_total: u128 = 0;
			let mut bw_total: u128 = 0;
			let mut st_weight_sum: u128 = 0;
			// Weighted uptime numerator: sum(uptime_i * min(bytes_i, ceil)).
			let mut up_num: u128 = 0;
			let mut up_plain_sum: u128 = 0;
			let mut fresh_children: u128 = 0;
			let mut strikes_total: u128 = 0;
			let mut integrity_total: u128 = 0;
			for c in children.iter() {
				// The child's OWN registration must name the family whose list it
				// was found under. `FamilyChildren` and `ChildRegistrations` are two
				// indexes of one fact, kept in step by `register_child` /
				// `deregister_child`; checking it here makes "a family is only
				// scored for children it owns" enforced rather than assumed of
				// every future writer, and keeps this aggregate aligned with the
				// payout-side eligibility filter.
				let active = matches!(
					ChildRegistrations::<T>::get(c),
					Some(reg) if reg.family == *family && reg.status == ChildStatus::Active
				);
				if !active {
					continue;
				}
				let last = NodeWeightLastBucket::<T>::get(c);
				if current_bucket.saturating_sub(last) > stale {
					continue;
				}
				let Some(q) = NodeQualityByChild::<T>::get(c) else { continue };
				let up = q.uptime_permille.min(1000) as u128;
				let b_w = q.shard_data_bytes.min(ceil);
				st_total = st_total.saturating_add(q.shard_data_bytes);
				bw_total = bw_total.saturating_add(q.bandwidth_bytes);
				st_weight_sum = st_weight_sum.saturating_add(b_w);
				up_num = up_num.saturating_add(up.saturating_mul(b_w));
				up_plain_sum = up_plain_sum.saturating_add(up);
				fresh_children = fresh_children.saturating_add(1);
				strikes_total = strikes_total.saturating_add(q.strikes as u128);
				integrity_total = integrity_total.saturating_add(q.integrity_fails as u128);
			}
			if fresh_children == 0 {
				return 0;
			}

			// Uptime of the aggregate: byte-weighted when bytes exist, plain mean otherwise.
			let uptime = if st_weight_sum > 0 {
				(up_num / st_weight_sum).min(1000)
			} else {
				(up_plain_sum / fresh_children).min(1000)
			};

			// Linear scaling over [0, ceil], zeroed strictly below `floor` so dust
			// accounts earn nothing while >= `floor` is strictly proportional to bytes
			// (additive across both children and distinct family accounts).
			let max_score = T::MaxFamilyScore::get().min(T::MaxFamilyWeight::get()) as u128;
			let st_comp = Self::linear_byte_score(st_total, floor, ceil, max_score);
			let bw_comp = Self::linear_byte_score(bw_total, floor, ceil, max_score);
			let bw_w = T::NodeBandwidthWeightPermille::get().min(1000) as u128;
			let st_w = T::NodeStorageWeightPermille::get().min(1000) as u128;
			let denom_w = (bw_w + st_w).max(1);
			let base = bw_comp
				.saturating_mul(bw_w)
				.saturating_add(st_comp.saturating_mul(st_w))
				/ denom_w;

			// Uptime multiplier, then penalties (same constants as per-node scoring).
			//
			// Penalties are averaged over the contributing children, not summed, so
			// splitting the same data across multiple children stays penalty-neutral.
			let with_uptime = base.saturating_mul(uptime) / 1000u128;
			let pen_total = strikes_total
				.saturating_mul(T::StrikePenalty::get() as u128)
				.saturating_add(
					integrity_total.saturating_mul(T::IntegrityFailPenalty::get() as u128),
				);
			// `fresh_children` is non-zero: the early return above covers the zero case.
			let pen = pen_total / fresh_children;
			let final_score = with_uptime.saturating_sub(pen).min(max_score);
			final_score as u16
		}

		/// Active families and the payout weight the storage-emission bank
		/// distributes by: for each family, the **sum of the node weights of
		/// its eligible children**.
		///
		/// A child is eligible when all of the following hold:
		///
		/// * `ChildRegistrations[child].family == family` — the child's own
		///   registration names the family whose list it was found under; and
		/// * `ChildRegistrations[child].status == Active` — a child that
		///   deregistered is in `Unbonding` with its deposit on the way out,
		///   so it has nothing at risk and must not keep earning; and
		/// * **fresh** — its weight was last reported within
		///   `StaleChildBuckets` of `CurrentWeightBucket`. `NodeWeightByChild`
		///   keeps a node's last value until `prune_stale_node_weights` gets
		///   to it, so without the freshness check a node that went offline
		///   would be paid on its final good weight indefinitely.
		///
		/// These are exactly the two filters `compute_family_weight_from_nodes`
		/// applies, so a family cannot be eligible for scoring and ineligible
		/// for payment or vice versa.
		///
		/// Families are the payees: emission goes to the account that put up
		/// the child deposits, not to the child accounts. Each family appears
		/// at most once — `FamilyChildren` is keyed by family — which is the
		/// bank's "one payee, one entry" contract.
		///
		/// Cost is bounded by the registration caps, not by the caller:
		/// at most `MaxFamilies` keys scanned and `MaxChildrenTotal` children
		/// read across all of them (3 reads each).
		pub fn active_family_weights() -> Vec<(T::AccountId, u128)> {
			// One rule, two readers: this is the SAME aggregate that feeds
			// `FamilyWeight`, read raw (no EMA, no delta clamp) so payouts track
			// the validator's measurements without smoothing lag. Summing the
			// per-child scores instead (the previous shape) rewarded splitting
			// the same bytes across more children: log2(a) + log2(b) > log2(a+b),
			// so an operator could multiply its payout weight by fragmenting,
			// which is exactly the exploit the aggregate closed for scoring.
			//
			// Zero-weight families are dropped, not returned as zeros:
			// `pay_storage_miners` bounds its recipient list by
			// `MaxMinersPerPayout` and overflowing it fails the whole call.
			let bucket = CurrentWeightBucket::<T>::get();
			FamilyChildren::<T>::iter()
				.filter_map(|(family, _children)| {
					let w = Self::compute_family_weight_from_nodes(&family, bucket);
					if w > 0 {
						Some((family, w as u128))
					} else {
						None
					}
				})
				.collect()
		}

		pub fn get_total_family_weight() -> u128 {
			FamilyActiveChildren::<T>::iter()
				.filter(|(_, n)| *n > 0)
				.map(|(family, _)| FamilyWeight::<T>::get(&family) as u128)
				.sum()
		}

		/// Highest epoch id that may be removed as stale (`EpochParams` / miners / root / commitment).
		///
		/// Aligns with `submit_crush_map` pruning: while `current_epoch <= retention`, nothing is stale.
		fn crush_epoch_prune_cutoff() -> u64 {
			let current = CurrentEpoch::<T>::get();
			let retention = T::EpochCrushMapRetention::get();
			if retention == 0 || current <= retention {
				0
			} else {
				current.saturating_sub(retention)
			}
		}

		fn remove_crush_epoch_storage(epoch: u64) {
			EpochParams::<T>::remove(epoch);
			EpochMiners::<T>::remove(epoch);
			EpochRoot::<T>::remove(epoch);
			EpochAttestationCommitments::<T>::remove(epoch);
		}

		/// Map `bytes` linearly onto `[0, scale]` with saturation at `ceil` and a hard
		/// zero below `floor`. Values `>= floor` receive at least `1` when `scale > 0`
		/// so small honest miners above the floor never round down to zero.
		fn linear_byte_score(bytes: u128, floor: u128, ceil: u128, scale: u128) -> u128 {
			if bytes < floor || scale == 0 || ceil == 0 {
				return 0;
			}
			let clamped = bytes.min(ceil);
			// Compute `(clamped * scale) / ceil` without u128 overflow even if `ceil`
			// is configured near u128::MAX: `clamped = q * ceil + r` with `q <= 1`.
			let scaled = if let Some(prod) = clamped.checked_mul(scale) {
				prod / ceil
			} else {
				// `clamped <= ceil`, so `(clamped / (ceil / scale.max(1)))` stays bounded;
				// shift both numerator and denominator right until `clamped * scale` fits.
				let shift = (128u32.saturating_sub(clamped.leading_zeros()))
					.saturating_add(128u32.saturating_sub(scale.leading_zeros()))
					.saturating_sub(127);
				let c_shr = clamped >> shift;
				let ceil_shr = (ceil >> shift).max(1);
				c_shr.saturating_mul(scale) / ceil_shr
			};
			scaled.min(scale).max(1)
		}

		/// Deterministically compute a `u16` node weight from validator-reported metrics
		/// using the same linear byte scaling as family scoring.
		fn compute_node_weight_from_quality(q: &NodeQuality) -> u16 {
			let floor = T::FamilyScoreFloorBytes::get();
			let ceil = T::FamilyScoreCeilBytes::get().max(floor.saturating_add(1)).max(1);
			let scale = T::NodeScoreScale::get().min(T::MaxNodeWeight::get()) as u128;
			let bw_s = Self::linear_byte_score(q.bandwidth_bytes, floor, ceil, scale);
			let st_s = Self::linear_byte_score(q.shard_data_bytes, floor, ceil, scale);

			let bw_w = T::NodeBandwidthWeightPermille::get().min(1000) as u128;
			let st_w = T::NodeStorageWeightPermille::get().min(1000) as u128;
			let denom = (bw_w + st_w).max(1);
			let score = bw_s
				.saturating_mul(bw_w)
				.saturating_add(st_s.saturating_mul(st_w))
				/ denom;
			let mut score_u16 = score.min(u16::MAX as u128) as u16;

			// Uptime multiplier (permille)
			let up = q.uptime_permille.min(1000) as u128;
			score_u16 =
				(((score_u16 as u128).saturating_mul(up)) / 1000u128).min(u16::MAX as u128) as u16;

			// Penalties
			let strike_pen = (q.strikes as u128).saturating_mul(T::StrikePenalty::get() as u128);
			let integ_pen =
				(q.integrity_fails as u128).saturating_mul(T::IntegrityFailPenalty::get() as u128);
			let pen = strike_pen.saturating_add(integ_pen).min(u16::MAX as u128) as u16;
			score_u16.saturating_sub(pen)
		}

		fn apply_node_weights_and_recompute(
			bucket: u32,
			updates: &BoundedVec<(T::AccountId, u16), T::MaxNodeWeightUpdates>,
		) -> DispatchResult {
			for (child, w) in updates.iter() {
				let reg =
					ChildRegistrations::<T>::get(child).ok_or(Error::<T>::ChildNotRegistered)?;
				ensure!(reg.status == ChildStatus::Active, Error::<T>::ChildNotActive);

				let capped = (*w).min(T::MaxNodeWeight::get());
				NodeWeightByChild::<T>::insert(child, capped);
				NodeWeightLastBucket::<T>::insert(child, bucket);
			}

			// Bucket advances once per call (monotonic), so newcomers are measured relative to that.
			CurrentWeightBucket::<T>::put(bucket);
			Self::deposit_event(Event::NodeWeightsUpdated {
				bucket,
				updates: updates.len() as u32,
			});

			// Recompute families with active children in a bounded, resumable page.
			//
			// Weights still cannot be suppressed by omitting a family's children from this
			// batch: which families a page covers is driven by the on-chain cursor, never by
			// the batch contents, so a submitter has no way to steer the walk away from a
			// family. Bounding the page is what keeps the work inside the declared weight —
			// an unbounded walk costs `families x children x 3` reads while the weight is
			// keyed only on `updates.len()`.
			//
			// The scan is metered, not just the recompute list: families sitting at zero
			// active children are skipped but still cost a read, so counting only pushed
			// families would leave the same unbounded walk in place.
			let max_families = T::MaxFamilyRecomputePerCall::get().max(1);
			let family_iter = match FamilyRecomputeCursor::<T>::get() {
				Some(last) => FamilyActiveChildren::<T>::iter_from(
					FamilyActiveChildren::<T>::hashed_key_for(&last),
				),
				None => FamilyActiveChildren::<T>::iter(),
			};

			let mut families_to_recompute: sp_std::vec::Vec<T::AccountId> = sp_std::vec::Vec::new();
			let mut scanned: u32 = 0;
			let mut last_scanned: Option<T::AccountId> = None;
			// `take` bounds the walk without fetching a further entry to discard, so the
			// page costs exactly `max_families` reads rather than one more.
			for (family, n) in family_iter.take(max_families as usize) {
				scanned = scanned.saturating_add(1);
				last_scanned = Some(family.clone());
				if n > 0 {
					families_to_recompute.push(family);
				}
			}
			// A short page means the map ended inside it. Ending exactly on the boundary
			// parks the cursor instead; the next call then reads nothing and resets, which
			// costs one extra call and never skips a family.
			let exhausted = scanned < max_families;

			// Park at the last scanned key; reset once the map end is reached so the next
			// call starts a fresh pass. `iter_from` resumes strictly after the given key, so
			// parking on a family that is later removed is still a valid resume point.
			if exhausted {
				FamilyRecomputeCursor::<T>::kill();
			} else if let Some(last) = last_scanned {
				FamilyRecomputeCursor::<T>::put(last);
			}

			let mut computed: u32 = 0;
			for family in families_to_recompute.iter() {
				let raw = Self::compute_family_weight_from_nodes(family, bucket);

				// Newcomer floor, only if raw > 0 and within grace
				let raw = if raw > 0 {
					if let Some(first) = FamilyFirstSeenBucket::<T>::get(family) {
						let age = bucket.saturating_sub(first);
						if age <= T::NewcomerGraceBuckets::get() {
							raw.max(T::NewcomerFloorWeight::get().min(T::MaxFamilyWeight::get()))
						} else {
							raw
						}
					} else {
						raw
					}
				} else {
					0
				};

				FamilyWeightRaw::<T>::insert(family, raw);

				// Smooth + clamp delta
				let prev = FamilyWeight::<T>::get(family);
				let ema = Self::ema_permille_u16(prev, raw, T::FamilyWeightEmaAlphaPermille::get());
				let d = T::MaxFamilyWeightDeltaPerBucket::get();
				let lo = prev.saturating_sub(d);
				let hi = prev.saturating_add(d).min(T::MaxFamilyWeight::get());
				let final_w = Self::clamp_u16(ema, lo, hi).min(T::MaxFamilyWeight::get());
				FamilyWeight::<T>::insert(family, final_w);
				computed = computed.saturating_add(1);
			}

			Self::deposit_event(Event::FamilyWeightsComputed { bucket, families: computed });
			Ok(())
		}
	}

	#[pallet::call]
	impl<T: Config> Pallet<T> {
		/// Publish a new CRUSH map for a specific epoch.
		///
		/// Expected usage:
		/// - Called only when epoch changes.
		/// - Miner list MUST be sorted by `uid` ascending and have unique uids.
		///
		/// Stores:
		/// - `EpochParams[epoch]`
		/// - `EpochMiners[epoch]`
		/// - `EpochRoot[epoch]` (hash of canonical SCALE encoding)
		/// Updates:
		/// - `CurrentEpoch`
		#[pallet::call_index(0)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::submit_crush_map(miners.len() as u32), Pays::Yes))]
		pub fn submit_crush_map(
			origin: OriginFor<T>,
			epoch: u64,
			params: CrushParams,
			miners: BoundedVec<
				MinerRecord<T::AccountId, T::MaxEndpointLen, T::MaxHttpAddrLen>,
				T::MaxMiners,
			>,
		) -> DispatchResultWithPostInfo {
			T::MapAuthorityOrigin::ensure_origin(origin)?;

			let current = CurrentEpoch::<T>::get();
			ensure!(epoch > current, Error::<T>::EpochRegression);
			ensure!(!EpochParams::<T>::contains_key(epoch), Error::<T>::EpochAlreadyExists);

			// Ensure sorted + unique by uid
			let mut last_uid: Option<u32> = None;
			for m in miners.iter() {
				if let Some(prev) = last_uid {
					ensure!(m.uid > prev, Error::<T>::MinerListNotSortedOrNotUnique);
				}
				last_uid = Some(m.uid);
			}

			// A node must not appear twice: uid binding resolves node_id to a
			// child, so two records for one node would bind that child to two
			// uids and strand the first uid's reverse entry.
			let mut node_ids: Vec<[u8; 32]> = miners.iter().map(|m| m.node_id).collect();
			node_ids.sort_unstable();
			ensure!(
				node_ids.windows(2).all(|w| w[0] != w[1]),
				Error::<T>::MinerListNotSortedOrNotUnique
			);

			// Optional hardening: ensure miners are registered (validator can enable once ready).
			Self::ensure_miner_records_registered(&miners)?;

			// Commitment: hash SCALE encoding of (params, miners)
			let mut bytes = params.encode();
			bytes.extend_from_slice(&miners.encode());
			let root = T::Hashing::hash(&bytes);
			let root_h256 = H256::from_slice(root.as_ref());

			EpochParams::<T>::insert(epoch, params);
			EpochMiners::<T>::insert(epoch, miners.clone());
			EpochRoot::<T>::insert(epoch, root_h256);
			CurrentEpoch::<T>::put(epoch);

			// Registration happens before a node can enter the map, so this is
			// where a registered miner actually becomes payable.
			Self::bind_uids_from_crush_map(&miners);

			let retention = T::EpochCrushMapRetention::get();
			if retention > 0 && epoch > retention {
				let prune_epoch = epoch.saturating_sub(retention);
				Self::remove_crush_epoch_storage(prune_epoch);
			}

			Self::deposit_event(Event::CrushMapPublished {
				epoch,
				miners: miners.len() as u32,
				root: root_h256,
			});
			Ok(Pays::No.into())
		}

		/// Submit aggregated miner stats updates for the current reporting bucket.
		///
		/// Suggested: call every N blocks (e.g. 300) with aggregates.
		#[pallet::call_index(1)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::submit_miner_stats(updates.len() as u32), Pays::Yes))]
		pub fn submit_miner_stats(
			origin: OriginFor<T>,
			bucket: u32,
			updates: BoundedVec<MinerStatsUpdate, T::MaxStatsUpdates>,
			network_totals: Option<NetworkTotals>,
		) -> DispatchResultWithPostInfo {
			T::StatsAuthorityOrigin::ensure_origin(origin)?;

			let cur = CurrentStatsBucket::<T>::get();
			ensure!(bucket >= cur, Error::<T>::StatsBucketRegression);

			let now = Self::now();
			for u in updates.iter() {
				// Integrate the *previous* stored bytes over the elapsed blocks
				// before overwriting them — payment accrual (byte-blocks). Only
				// uids claimed by a registered child accrue: an unclaimed uid
				// would accumulate byte-blocks that no settlement can pay and
				// no deregistration can forfeit, protected from pruning by
				// epoch membership.
				if MinerUidToChild::<T>::contains_key(u.uid) {
					Self::accrue_miner_bytes(u.uid, now);
				}
				MinerStatsByUid::<T>::insert(u.uid, u.stats.clone());
			}
			CurrentStatsBucket::<T>::put(bucket);
			if let Some(t) = network_totals {
				CurrentNetworkTotals::<T>::put(t);
			}

			Self::deposit_event(Event::MinerStatsUpdated { bucket, updates: updates.len() as u32 });
			Ok(Pays::No.into())
		}

		/// Set the price paid to miners, in USD per GiB of raw shard data per
		/// block (fixed-point, 18 decimals). `0` disables payment settlement.
		#[pallet::call_index(4)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::set_miner_price(), Pays::Yes))]
		pub fn set_miner_price(
			origin: OriginFor<T>,
			price_usd_per_gb_block: u128,
		) -> DispatchResultWithPostInfo {
			T::ArionAdminOrigin::ensure_origin(origin)?;
			MinerPriceUsdPerGbBlock::<T>::put(price_usd_per_gb_block);
			Self::deposit_event(Event::MinerPriceSet { price_usd_per_gb_block });
			Ok(Pays::No.into())
		}

		/// Register a child node under a family.
		///
		/// - **Fee-free registrations per family** (default **1**; configurable via
		///   [`FreeChildSlotsPerFamily`] / [`Pallet::set_free_child_slots_per_family`]).
		/// - After those are exhausted, the required deposit is **global** (network-wide) and **doubles**
		///   after each paid registration.
		/// - Global deposit **halves** after each `GlobalDepositHalvingPeriodBlocks` of inactivity (lazy, computed on registration).
		/// - Requires `node_id` (ed25519 pubkey) to sign a domain-separated payload including a per-node nonce.
		///
		/// Signature payload (domain-separated, SCALE-encoded):
		/// - ("ARION_NODE_REG_V1", family, child, node_id, nonce)
		///
		/// The CRUSH / stats uid is **not** supplied by the caller: it is taken
		/// from the authority-published epoch map, either here if the node is
		/// already listed or by [`Pallet::submit_crush_map`] when the map that
		/// lists it is published. Until a uid is bound the child accrues
		/// nothing; [`Event::MinerUidBound`] marks the transition.
		#[pallet::call_index(10)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::register_child(), Pays::Yes))]
		pub fn register_child(
			origin: OriginFor<T>,
			family: T::AccountId,
			child: T::AccountId,
			node_id: [u8; 32],
			node_sig: [u8; 64],
		) -> DispatchResult {
			let who = ensure_signed(origin)?;
			ensure!(who == family, DispatchError::BadOrigin);

			ensure!(
				T::FamilyRegistry::is_registered_family(&family),
				Error::<T>::FamilyNotRegistered
			);
			ensure!(
				T::ProxyVerifier::can_register_child(&family, &child),
				Error::<T>::ProxyVerificationFailed
			);

			// Cooldowns
			let now = Self::now();
			let child_cd = ChildCooldownUntil::<T>::get(&child);
			ensure!(now >= child_cd, Error::<T>::ChildInCooldown);
			let node_cd = NodeIdCooldownUntil::<T>::get(node_id);
			ensure!(now >= node_cd, Error::<T>::NodeIdInCooldown);

			// Uniqueness
			ensure!(
				!ChildRegistrations::<T>::contains_key(&child),
				Error::<T>::ChildAlreadyRegistered
			);
			ensure!(
				!NodeIdToChild::<T>::contains_key(node_id),
				Error::<T>::NodeIdAlreadyRegistered
			);

			// Caps
			let total = TotalActiveChildren::<T>::get();
			ensure!(total < T::MaxChildrenTotal::get(), Error::<T>::TooManyChildrenTotal);
			let fam_count = FamilyActiveChildren::<T>::get(&family);
			ensure!(
				fam_count < T::MaxChildrenPerFamily::get(),
				Error::<T>::TooManyChildrenInFamily
			);

			// Enforce MaxFamilies whenever this registration CREATES a current family
			// (0 -> 1 active children). It used to key on "first fee-free slot ever"
			// while `cleanup_family_when_no_active_children` decrements on every
			// drop to zero, so count and cap meant different things and drifted.
			// Both edges now key on the same fact (same fix as ComputeScoring R17).
			let slots_used = Self::family_free_slots_used(&family);
			let free_slots_limit = Self::free_child_slots_per_family();
			if fam_count == 0 {
				let families = FamilyCount::<T>::get();
				ensure!(families < T::MaxFamilies::get(), Error::<T>::TooManyFamilies);
			}

			// Verify node signature
			let nonce = NodeIdNonce::<T>::get(node_id);
			let msg = Self::registration_message(&family, &child, &node_id, nonce);
			ensure!(
				Self::verify_node_sig(node_id, &msg, node_sig),
				Error::<T>::InvalidNodeSignature
			);

			// Determine deposit requirement
			let lockup_enabled = LockupEnabled::<T>::get();
			let deposit = if !lockup_enabled {
				BalanceOf::<T>::zero()
			} else if slots_used < free_slots_limit {
				BalanceOf::<T>::zero()
			} else {
				Self::apply_lazy_global_halving()
			};

			// `reg.deposit != 0  <=>  reg.deposit is reserved from reg.family`.
			// `deposit` is already zero when lockup is off; the release side
			// (`claim_unbonded`, `deregister_family`) reads the same single fact.
			if !deposit.is_zero() {
				T::DepositCurrency::reserve(&family, deposit)
					.map_err(|_| Error::<T>::InsufficientDeposit)?;
			}

			// Persist registration
			ChildRegistrations::<T>::insert(
				&child,
				ChildRegistration {
					family: family.clone(),
					node_id,
					status: ChildStatus::Active,
					deposit,
					unbonding_end: now, // unused unless Unbonding
				},
			);
			NodeIdToChild::<T>::insert(node_id, &child);
			NodeIdNonce::<T>::insert(node_id, nonce.saturating_add(1));

			// If the node is already in the published map, bind its uid now
			// rather than waiting for the next map. The uid is never supplied
			// by the caller, so a family cannot claim a uid for a node it does
			// not run. A node that is not yet mapped — the normal case, since
			// the validator will not admit an unregistered node — is bound by
			// `submit_crush_map` when the map that lists it is published.
			if let Some(uid) = Self::find_uid_for_node_in_epoch(CurrentEpoch::<T>::get(), &node_id)
			{
				// Only bind a uid nobody holds. If a stale child still holds it,
				// leave the conflict for `submit_crush_map` to resolve against
				// the whole map, where the displaced child's accrual can be
				// settled correctly — a single registration lacks that context.
				if MinerUidToChild::<T>::get(uid).is_none() {
					ChildMinerUid::<T>::insert(&child, uid);
					MinerUidToChild::<T>::insert(uid, &child);
					Self::deposit_event(Event::MinerUidBound { child: child.clone(), uid });
				}
			}

			// Update counts
			TotalActiveChildren::<T>::put(total.saturating_add(1));
			FamilyActiveChildren::<T>::insert(&family, fam_count.saturating_add(1));
			// Symmetric counterpart of the decrement in
			// `cleanup_family_when_no_active_children`.
			if fam_count == 0 {
				FamilyCount::<T>::put(FamilyCount::<T>::get().saturating_add(1));
			}
			// Maintain family children index
			FamilyChildren::<T>::try_mutate(&family, |v| v.try_push(child.clone()))
				.map_err(|_| Error::<T>::TooManyChildrenInFamily)?;

			// Set first-seen bucket (for newcomer grace) when family becomes active.
			if FamilyFirstSeenBucket::<T>::get(&family).is_none() {
				FamilyFirstSeenBucket::<T>::insert(&family, CurrentWeightBucket::<T>::get());
			}

			// Consume a fee-free slot or advance the paid global fee curve.
			if slots_used < free_slots_limit {
				let new_used = slots_used.saturating_add(1);
				FamilyFreeSlotsUsed::<T>::insert(&family, new_used);
				FamilyUsedFreeSlot::<T>::insert(&family, true);
			} else if lockup_enabled {
				// Paid registration: update global fee curve and timestamp
				let next = Self::global_next_deposit_floor_init();
				GlobalNextDeposit::<T>::put(next.saturating_add(next));
				GlobalLastPaidRegistrationBlock::<T>::put(now);
			}

			Self::deposit_event(Event::ChildRegistered { family, child, node_id, deposit });
			Ok(())
		}

		/// Deregister a child node.
		///
		/// Effects:
		/// - Child becomes `Unbonding`, removed from active counts
		/// - Node id is released from the active registry, but put in cooldown
		/// - Deposit remains reserved until `claim_unbonded`
		#[pallet::call_index(11)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::deregister_child(), Pays::Yes))]
		pub fn deregister_child(origin: OriginFor<T>, child: T::AccountId) -> DispatchResult {
			let who = ensure_signed(origin)?;

			let mut reg =
				ChildRegistrations::<T>::get(&child).ok_or(Error::<T>::ChildNotRegistered)?;
			ensure!(who == reg.family, DispatchError::BadOrigin);
			ensure!(reg.status == ChildStatus::Active, Error::<T>::ChildNotActive);

			Self::clear_miner_uid_and_stats_for_child(&child);

			let now = Self::now();
			let lockup_enabled = LockupEnabled::<T>::get();
			let unbonding_end = if !lockup_enabled || reg.deposit.is_zero() {
				now
			} else {
				now.saturating_add(T::UnbondingPeriodBlocks::get())
			};
			let cooldown_end = now.saturating_add(T::UnregisterCooldownBlocks::get());

			// Remove from active set
			NodeIdToChild::<T>::remove(reg.node_id);
			TotalActiveChildren::<T>::put(TotalActiveChildren::<T>::get().saturating_sub(1));
			let fam_active = FamilyActiveChildren::<T>::get(&reg.family);
			let new_fam_active = fam_active.saturating_sub(1);
			FamilyActiveChildren::<T>::insert(&reg.family, new_fam_active);
			// Maintain family children index
			FamilyChildren::<T>::mutate(&reg.family, |v| {
				if let Some(pos) = v.iter().position(|c| c == &child) {
					v.swap_remove(pos);
				}
			});
			Self::remove_child_node_weight_entries(&child);
			if new_fam_active.is_zero() {
				Self::cleanup_family_when_no_active_children(&reg.family);
			}

			// Cooldowns
			ChildCooldownUntil::<T>::insert(&child, cooldown_end);
			NodeIdCooldownUntil::<T>::insert(reg.node_id, cooldown_end);

			// Flip status to Unbonding
			reg.status = ChildStatus::Unbonding;
			reg.unbonding_end = unbonding_end;
			ChildRegistrations::<T>::insert(&child, &reg);

			// Prevent replay with old signatures after deregistration.
			let nonce = NodeIdNonce::<T>::get(reg.node_id);
			NodeIdNonce::<T>::insert(reg.node_id, nonce.saturating_add(1));

			Self::deposit_event(Event::ChildDeregistered {
				family: reg.family,
				child,
				node_id: reg.node_id,
				unbonding_end,
				cooldown_end,
			});
			Ok(())
		}

		/// Force deregister a child node.
		#[pallet::call_index(12)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::deregister_child(), Pays::Yes))]
		pub fn force_deregister_child(origin: OriginFor<T>, child: T::AccountId) -> DispatchResultWithPostInfo {
			let who = ensure_signed(origin)?;

			// Get the main account if this is a proxy, otherwise use the account itself
			let main_account = if let Some(primary) = Self::get_primary_account(&who)? {
				primary
			} else {
				who.clone()
			};

			// Check if the node is registered
			let vali_node_info =
				pallet_registration::Pallet::<T>::get_registered_node_for_owner(&main_account)
					.ok_or(Error::<T>::NodeNotRegistered)?;

			// Verify the node type is Validator
			ensure!(
				vali_node_info.node_type == pallet_registration::NodeType::Validator,
				Error::<T>::InvalidNodeType
			);

			let mut reg =
				ChildRegistrations::<T>::get(&child).ok_or(Error::<T>::ChildNotRegistered)?;

			ensure!(reg.status == ChildStatus::Active, Error::<T>::ChildNotActive);

			if FamilyActiveChildren::<T>::get(&reg.family) == 1 {
				let node_info =
					pallet_registration::Pallet::<T>::get_registered_node_for_owner(&reg.family)
						.ok_or(Error::<T>::NodeNotRegistered)?;

				pallet_registration::Pallet::<T>::do_unregister_main_node(node_info.node_id);
			}

			Self::clear_miner_uid_and_stats_for_child(&child);

			let now = Self::now();
			let lockup_enabled = LockupEnabled::<T>::get();
			let unbonding_end = if !lockup_enabled || reg.deposit.is_zero() {
				now
			} else {
				now.saturating_add(T::UnbondingPeriodBlocks::get())
			};
			let cooldown_end = now.saturating_add(T::UnregisterCooldownBlocks::get());

			// Remove from active set
			NodeIdToChild::<T>::remove(reg.node_id);
			TotalActiveChildren::<T>::put(TotalActiveChildren::<T>::get().saturating_sub(1));
			let fam_active = FamilyActiveChildren::<T>::get(&reg.family);
			let new_fam_active = fam_active.saturating_sub(1);
			FamilyActiveChildren::<T>::insert(&reg.family, new_fam_active);
			// Maintain family children index
			FamilyChildren::<T>::mutate(&reg.family, |v| {
				if let Some(pos) = v.iter().position(|c| c == &child) {
					v.swap_remove(pos);
				}
			});
			Self::remove_child_node_weight_entries(&child);
			if new_fam_active.is_zero() {
				Self::cleanup_family_when_no_active_children(&reg.family);
			}

			// Cooldowns
			ChildCooldownUntil::<T>::insert(&child, cooldown_end);
			NodeIdCooldownUntil::<T>::insert(reg.node_id, cooldown_end);

			// Flip status to Unbonding
			reg.status = ChildStatus::Unbonding;
			reg.unbonding_end = unbonding_end;
			ChildRegistrations::<T>::insert(&child, &reg);

			// Prevent replay with old signatures after deregistration.
			let nonce = NodeIdNonce::<T>::get(reg.node_id);
			NodeIdNonce::<T>::insert(reg.node_id, nonce.saturating_add(1));

			Self::deposit_event(Event::ChildDeregistered {
				family: reg.family,
				child,
				node_id: reg.node_id,
				unbonding_end,
				cooldown_end,
			});
			Ok(crate::validator_fee(&who, &main_account).into())
		}

		/// Claim (unbond) the deposit for a deregistered child after the unbonding period.
		///
		/// Note: this does NOT bypass cooldown; cooldown is enforced on `register_child`.
		#[pallet::call_index(13)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::claim_unbonded(), Pays::Yes))]
		pub fn claim_unbonded(origin: OriginFor<T>, child: T::AccountId) -> DispatchResultWithPostInfo {
			let who = ensure_signed(origin)?;

			let reg = ChildRegistrations::<T>::get(&child).ok_or(Error::<T>::ChildNotRegistered)?;
			ensure!(who == reg.family, DispatchError::BadOrigin);
			ensure!(reg.status == ChildStatus::Unbonding, Error::<T>::NotUnbonding);
			ensure!(Self::now() >= reg.unbonding_end, Error::<T>::UnbondingNotReady);

			// Release on the STORED fact (`reg.deposit`), never on the live
			// `LockupEnabled` switch. Gating this on the switch stranded funds: an
			// admin turning lockup off between a paid registration and its claim
			// skipped the unreserve, while the record below — the only trace of
			// `(family, deposit)` — was still deleted and `ChildUnbonded { amount }`
			// still reported the release. Same fix as ComputeScoring.
			let amount = reg.deposit;
			if !amount.is_zero() {
				let unreleased = T::DepositCurrency::unreserve(&reg.family, amount);
				ensure!(unreleased.is_zero(), Error::<T>::PartialUnreserve);
			}

			// Idempotent: normally cleared in `deregister_child` / `force_deregister_child`; ensures
			// no stale weight keys if a registration path ever skipped cleanup.
			Self::remove_child_node_weight_entries(&child);

			// Clear both uid directions, not just the forward one: a reverse
			// entry left pointing at a removed child would block that uid for
			// every future node, since the map binding refuses to move a uid
			// away from whoever the chain says holds it.
			Self::clear_miner_uid_and_stats_for_child(&child);

			// Remove record; cooldown tombstones remain in separate storage.
			ChildRegistrations::<T>::remove(&child);

			Self::deposit_event(Event::ChildUnbonded {
				family: reg.family,
				child,
				node_id: reg.node_id,
				amount,
			});
			// Refunded on success: only the family can claim, once, after unbonding, so a family
			// whose free balance is all reserved can still get its deposit back.
			Ok(Pays::No.into())
		}

		/// Submit validator-observed per-node quality metrics and let the pallet compute the final node + family weights.
		///
		/// This is the **recommended** path (deterministic on-chain weight calculation).
		#[pallet::call_index(20)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::submit_node_quality(
			updates.len() as u32,
			T::MaxFamilyRecomputePerCall::get().max(1),
			T::MaxChildrenPerFamily::get(),
		), Pays::Yes))]
		pub fn submit_node_quality(
			origin: OriginFor<T>,
			bucket: u32,
			updates: BoundedVec<(T::AccountId, NodeQuality), T::MaxNodeWeightUpdates>,
		) -> DispatchResultWithPostInfo {
			T::WeightAuthorityOrigin::ensure_origin(origin)?;

			let cur = CurrentWeightBucket::<T>::get();
			ensure!(bucket >= cur, Error::<T>::WeightBucketRegression);

			// Compute node weights from quality inputs.
			let mut node_updates: BoundedVec<(T::AccountId, u16), T::MaxNodeWeightUpdates> =
				BoundedVec::default();
			for (child, q) in updates.iter() {
				NodeQualityByChild::<T>::insert(child, q.clone());
				let w = Self::compute_node_weight_from_quality(q);
				node_updates
					.try_push((child.clone(), w))
					.map_err(|_| Error::<T>::TooManyNodeWeightUpdates)?;
			}
			Self::apply_node_weights_and_recompute(bucket, &node_updates)?;
			Ok(Pays::No.into())
		}

		/// Submit warden proof-of-storage attestations.
		///
		/// Attestations are signed audit results from wardens that verify miners
		/// are storing the data they claim to store. These are used for:
		/// - Reputation scoring
		/// - Slashing for failed audits
		/// - Rewarding successful storage proofs
		///
		/// Expected usage:
		/// - Called periodically by the chain-submitter service
		/// - Warden signs attestations with Ed25519 keypair
		/// - Signature verification is performed on-chain for each attestation
		///
		/// # Security
		/// - Each attestation signature is verified using Ed25519
		/// - Invalid signatures are rejected with InvalidAttestationSignature error
		/// - Duplicate signatures are rejected within the batch and against stored attestations for the bucket
		#[pallet::call_index(2)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::submit_attestations(attestations.len() as u32), Pays::Yes))]
		pub fn submit_attestations(
			origin: OriginFor<T>,
			bucket: u32,
			attestations: BoundedVec<
				AttestationRecord<
					T::MaxShardHashLen,
					T::MaxWardenPubkeyLen,
					T::MaxSignatureLen,
					T::MaxMerkleProofLen,
					T::MaxWardenIdLen,
				>,
				T::MaxAttestations,
			>,
		) -> DispatchResultWithPostInfo {
			T::AttestationAuthorityOrigin::ensure_origin(origin)?;

			let cur = CurrentAttestationBucket::<T>::get();
			ensure!(bucket >= cur, Error::<T>::AttestationBucketRegression);

			let count = attestations.len() as u32;
			ensure!(count > 0, Error::<T>::EmptyAttestations);

			// Verify warden registration and all attestation signatures before storing.
			//
			// Registration check is intentionally done before signature verification since it's cheaper.
			for attestation in attestations.iter() {
				let warden_pubkey: [u8; 32] = attestation
					.warden_pubkey
					.as_slice()
					.try_into()
					.map_err(|_| Error::<T>::UnregisteredWarden)?;

				let info = RegisteredWardens::<T>::get(warden_pubkey)
					.ok_or(Error::<T>::UnregisteredWarden)?;
				ensure!(info.status == WardenStatus::Active, Error::<T>::UnregisteredWarden);

				ensure!(
					Self::verify_attestation_sig(attestation),
					Error::<T>::InvalidAttestationSignature
				);
			}

			let n = attestations.len();
			for i in 0..n {
				for j in (i + 1)..n {
					ensure!(
						attestations[i].signature != attestations[j].signature,
						Error::<T>::DuplicateAttestation
					);
				}
			}

			// Append to existing attestations for this bucket (or create new vec)
			AttestationsByBucket::<T>::try_mutate(bucket, |existing| {
				for attestation in attestations.iter() {
					ensure!(
						!existing.iter().any(|e| e.signature == attestation.signature),
						Error::<T>::DuplicateAttestation
					);
					existing
						.try_push(attestation.clone())
						.map_err(|_| Error::<T>::AttestationBucketFull)?;
				}
				Ok::<(), DispatchError>(())
			})?;

			// Update bucket cursor
			CurrentAttestationBucket::<T>::put(bucket);

			Self::deposit_event(Event::AttestationsSubmitted { bucket, count });
			Ok(Pays::No.into())
		}

		/// Submit an attestation commitment for third-party verification.
		///
		/// This stores a compact commitment containing merkle roots and the Arion
		/// content hash. Third parties can:
		/// 1. Query this commitment from the chain
		/// 2. Download the full bundle from Arion using `arion_content_hash`
		/// 3. Verify the bundle hash matches
		/// 4. Verify attestations against the merkle roots
		///
		/// # Parameters
		/// - `epoch`: The epoch this commitment covers
		/// - `arion_content_hash`: BLAKE3 hash of the SCALE-encoded AttestationBundle (32 bytes)
		/// - `attestation_merkle_root`: Merkle root of all attestation leaves
		/// - `warden_pubkey_merkle_root`: Merkle root of unique warden public keys
		/// - `attestation_count`: Number of attestations in the bundle
		#[pallet::call_index(3)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::submit_attestation_commitment(), Pays::Yes))]
		pub fn submit_attestation_commitment(
			origin: OriginFor<T>,
			epoch: u64,
			arion_content_hash: BoundedVec<u8, T::MaxContentHashLen>,
			attestation_merkle_root: [u8; 32],
			warden_pubkey_merkle_root: [u8; 32],
			attestation_count: u32,
		) -> DispatchResultWithPostInfo {
			T::AttestationAuthorityOrigin::ensure_origin(origin)?;

			// Ensure commitment doesn't already exist for this epoch
			ensure!(
				!EpochAttestationCommitments::<T>::contains_key(epoch),
				Error::<T>::AttestationCommitmentAlreadyExists
			);

			// Validate content hash is 32 bytes (BLAKE3)
			ensure!(arion_content_hash.len() == 32, Error::<T>::InvalidContentHashLength);

			let now = <frame_system::Pallet<T>>::block_number();
			let submitted_at_block: u64 = TryInto::<u64>::try_into(now).ok().unwrap_or(0);

			let commitment = EpochAttestationCommitment {
				epoch,
				arion_content_hash,
				attestation_merkle_root,
				warden_pubkey_merkle_root,
				attestation_count,
				submitted_at_block,
			};

			EpochAttestationCommitments::<T>::insert(epoch, commitment);

			Self::deposit_event(Event::AttestationCommitmentSubmitted {
				epoch,
				attestation_count,
				attestation_merkle_root,
				warden_pubkey_merkle_root,
			});

			Ok(Pays::No.into())
		}

		/// Admin: enable/disable registration lockup (reserve/unbond).
		///
		/// Configure `AdminOrigin` as `EnsureRoot` to make this a sudo-only extrinsic.
		#[pallet::call_index(30)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::set_lockup_enabled(), Pays::Yes))]
		pub fn set_lockup_enabled(origin: OriginFor<T>, enabled: bool) -> DispatchResultWithPostInfo {
			T::ArionAdminOrigin::ensure_origin(origin)?;
			LockupEnabled::<T>::put(enabled);
			Self::deposit_event(Event::LockupEnabledSet { enabled });
			Ok(Pays::No.into())
		}

		/// Admin: set the base deposit price (floor for the global fee curve).
		///
		/// Configure `AdminOrigin` as `EnsureRoot` to make this a sudo-only extrinsic.
		///
		/// Notes:
		/// - This does not overwrite `GlobalNextDeposit` unless it is below the new floor;
		///   the next time registration runs, `global_next_deposit_floor_init` will raise it.
		#[pallet::call_index(31)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::set_base_child_deposit(), Pays::Yes))]
		pub fn set_base_child_deposit(
			origin: OriginFor<T>,
			deposit: BalanceOf<T>,
		) -> DispatchResultWithPostInfo {
			T::ArionAdminOrigin::ensure_origin(origin)?;
			BaseChildDepositValue::<T>::put(deposit);
			// Ensure fee floor is applied immediately.
			let _ = Self::global_next_deposit_floor_init();
			Self::deposit_event(Event::BaseChildDepositSet { deposit });
			Ok(Pays::No.into())
		}

		/// Admin: set how many fee-free child registrations each family gets before the global paid curve.
		///
		/// `slots` is capped by [`Config::MaxChildrenPerFamily`]. Use `0` to require the paid curve for
		/// every registration (when lockup is enabled).
		#[pallet::call_index(38)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::set_free_child_slots_per_family(), Pays::Yes))]
		pub fn set_free_child_slots_per_family(origin: OriginFor<T>, slots: u32) -> DispatchResultWithPostInfo {
			T::ArionAdminOrigin::ensure_origin(origin)?;
			ensure!(
				slots <= T::MaxChildrenPerFamily::get(),
				Error::<T>::FreeChildSlotsPerFamilyTooLarge
			);
			FreeChildSlotsPerFamily::<T>::put(slots);
			Self::deposit_event(Event::FreeChildSlotsPerFamilySet { slots });
			Ok(Pays::No.into())
		}

		/// Admin: Register a warden authorized to submit attestations.
		///
		/// Once registered, attestations from this warden's public key will be accepted.
		/// Third parties can query `RegisteredWardens[pubkey]` to verify authorization.
		///
		/// # Parameters
		/// - `warden_pubkey`: The warden's Ed25519 public key (32 bytes)
		#[pallet::call_index(32)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::register_warden(), Pays::Yes))]
		pub fn register_warden(origin: OriginFor<T>, warden_pubkey: [u8; 32]) -> DispatchResultWithPostInfo {
			T::ArionAdminOrigin::ensure_origin(origin)?;

			// Check if already registered
			ensure!(
				!RegisteredWardens::<T>::contains_key(&warden_pubkey),
				Error::<T>::WardenAlreadyRegistered
			);

			let now = Self::now();
			let info = WardenInfo {
				status: WardenStatus::Active,
				registered_at: now,
				deregistered_at: None,
			};

			RegisteredWardens::<T>::insert(&warden_pubkey, info);
			ActiveWardenCount::<T>::put(ActiveWardenCount::<T>::get().saturating_add(1));

			Self::deposit_event(Event::WardenRegistered { warden_pubkey, registered_at: now });

			Ok(Pays::No.into())
		}

		/// Admin: Deregister a warden, preventing future attestation submissions.
		///
		/// The warden's registration record is kept for audit purposes but marked as deregistered.
		/// Attestations from deregistered wardens will be rejected.
		///
		/// # Parameters
		/// - `warden_pubkey`: The warden's Ed25519 public key (32 bytes)
		#[pallet::call_index(33)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::deregister_warden(), Pays::Yes))]
		pub fn deregister_warden(origin: OriginFor<T>, warden_pubkey: [u8; 32]) -> DispatchResultWithPostInfo {
			T::ArionAdminOrigin::ensure_origin(origin)?;

			// Check if registered
			let mut info = RegisteredWardens::<T>::get(&warden_pubkey)
				.ok_or(Error::<T>::WardenNotRegistered)?;

			// Already deregistered?
			ensure!(info.status == WardenStatus::Active, Error::<T>::WardenNotRegistered);

			let now = Self::now();
			info.status = WardenStatus::Deregistered;
			info.deregistered_at = Some(now);

			RegisteredWardens::<T>::insert(&warden_pubkey, info);
			ActiveWardenCount::<T>::put(ActiveWardenCount::<T>::get().saturating_sub(1));

			Self::deposit_event(Event::WardenDeregistered { warden_pubkey, deregistered_at: now });

			Ok(Pays::No.into())
		}

		/// Prune old attestation buckets to prevent unbounded storage growth.
		///
		/// Removes attestation data for buckets older than `before_bucket`.
		/// The `before_bucket` must be at least `AttestationRetentionBuckets` behind
		/// the current bucket to prevent accidental pruning of recent data.
		///
		/// This is a permissionless operation - anyone can call it to help clean up
		/// old attestation data. The retention period ensures recent data is protected.
		/// Callers pay normal transaction fees; [`Config::MaxAttestationBucketsPrunePerCall`] caps
		/// `max_buckets` per extrinsic to limit weight and cheap spam.
		///
		/// # Parameters
		/// - `before_bucket`: Prune all buckets with ID less than this value
		/// - `max_buckets`: Maximum number of bucket ids to scan/removals to perform in this call (see pallet config cap)
		#[pallet::call_index(34)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::prune_attestation_buckets(*max_buckets), Pays::Yes))]
		pub fn prune_attestation_buckets(
			origin: OriginFor<T>,
			before_bucket: u32,
			max_buckets: u32,
		) -> DispatchResult {
			// Permissionless - anyone can prune old data (fees still apply).
			let _who = ensure_signed(origin)?;

			let current = CurrentAttestationBucket::<T>::get();
			let retention = T::AttestationRetentionBuckets::get();
			let cap = T::MaxAttestationBucketsPrunePerCall::get();
			ensure!(
				max_buckets > 0 && max_buckets <= cap,
				Error::<T>::InvalidAttestationPruneBatch
			);

			// Ensure we're not pruning within the retention period
			ensure!(
				before_bucket <= current.saturating_sub(retention),
				Error::<T>::PruningWithinRetentionPeriod
			);

			// Prune buckets, up to max_buckets
			let mut pruned: u32 = 0;
			let mut bucket = before_bucket.saturating_sub(max_buckets);

			while bucket < before_bucket && pruned < max_buckets {
				if AttestationsByBucket::<T>::contains_key(bucket) {
					AttestationsByBucket::<T>::remove(bucket);
					pruned = pruned.saturating_add(1);
				}
				bucket = bucket.saturating_add(1);
			}

			if pruned > 0 {
				Self::deposit_event(Event::AttestationBucketsPruned {
					pruned_count: pruned,
					oldest_remaining: before_bucket,
				});
			}

			Ok(())
		}

		/// Update the total file size for a user.
		/// Can only be called by a registered validator proxy account.
		#[pallet::call_index(35)]
		#[pallet::weight((
			<T as pallet::Config>::WeightInfo::update_user_file_size(),
			DispatchClass::Operational,
			Pays::Yes
		))]
		pub fn update_user_file_size(
			origin: OriginFor<T>,
			account_id: T::AccountId,
			file_size: u128,
			file_count: u128,
		) -> DispatchResultWithPostInfo {
			let who = ensure_signed(origin)?;

			// Get the main account if this is a proxy, otherwise use the account itself
			let main_account = if let Some(primary) = Self::get_primary_account(&who)? {
				primary
			} else {
				who.clone()
			};

			// Check if the node is registered
			let node_info =
				pallet_registration::Pallet::<T>::get_registered_node_for_owner(&main_account)
					.ok_or(Error::<T>::NodeNotRegistered)?;

			// Verify the node type is Validator
			ensure!(
				node_info.node_type == pallet_registration::NodeType::Validator,
				Error::<T>::InvalidNodeType
			);

			// Update the user's total file size
			UserTotalFilesSize::<T>::mutate(&account_id, |size| {
				*size = Some(file_size);
			});

			// Update the user's total file count
			UserTotalFilesCount::<T>::mutate(&account_id, |count| {
				*count = Some(file_count);
			});

			Self::deposit_event(Event::UserStatsUpdated {
				user: account_id,
				size: file_size,
				count: file_count,
			});

			Ok(crate::validator_fee(&who, &main_account).into())
		}

		/// Update multiple user file sizes in a single call.
		/// Can only be called by a registered validator proxy account.
		#[pallet::call_index(36)]
		#[pallet::weight((
			crate::unbenchmarked_weight::<T>()
				.saturating_add(T::DbWeight::get().reads_writes(2, 2).saturating_mul(updates.len() as u64)),
			Pays::Yes
		))]
		pub fn update_multiple_user_file_sizes(
			origin: OriginFor<T>,
			updates: Vec<UserStorageUsageUpdate<T::AccountId>>, // Use struct directly
		) -> DispatchResultWithPostInfo {
			let who = ensure_signed(origin)?;
			ensure!(
				updates.len() <= MAX_USER_FILE_SIZE_UPDATES_PER_CALL as usize,
				Error::<T>::TooManyUserFileSizeUpdates
			);

			// Get the main account if this is a proxy, otherwise use the account itself
			let main_account = if let Some(primary) = Self::get_primary_account(&who)? {
				primary
			} else {
				who.clone()
			};

			// Check if the node is registered
			let node_info =
				pallet_registration::Pallet::<T>::get_registered_node_for_owner(&main_account)
					.ok_or(Error::<T>::NodeNotRegistered)?;

			// Verify the node type is Validator
			ensure!(
				node_info.node_type == pallet_registration::NodeType::Validator,
				Error::<T>::InvalidNodeType
			);

			for u in updates {
				let account_id = u.account_id;
				let file_size = u.file_size;
				let file_count = u.file_count;

				// Update the user's total file size
				UserTotalFilesSize::<T>::mutate(&account_id, |size| {
					*size = Some(file_size);
				});

				// Update the user's total file count
				UserTotalFilesCount::<T>::mutate(&account_id, |count| {
					*count = Some(file_count);
				});

				Self::deposit_event(Event::UserFilesUpdated {
					user: account_id,
					size: file_size,
					count: file_count,
				});
			}

			Ok(crate::validator_fee(&who, &main_account).into())
		}

		/// Remove stale CRUSH map + attestation commitment entries for epochs `start_epoch`.. in batches.
		///
		/// For clearing **historical bloat** (epochs written before automatic pruning), repeat with
		/// `start_epoch = next_epoch` from [`Event::CrushEpochsPruned`] until
		/// `CrushEpochPruneStartBeyondCutoff`.
		///
		/// Only epochs **`<=` current cutover** are removed (same rule as [`Self::submit_crush_map`]).
		/// Permissionless; weight bounded by `count` and [`Config::MaxCrushEpochPrunesPerCall`].
		#[pallet::call_index(37)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::prune_historical_crush_epochs(*count), Pays::Yes))]
		pub fn prune_historical_crush_epochs(
			origin: OriginFor<T>,
			start_epoch: u64,
			count: u32,
		) -> DispatchResult {
			let _who = ensure_signed(origin)?;

			let retention = T::EpochCrushMapRetention::get();
			ensure!(retention > 0, Error::<T>::CrushEpochPruningDisabled);

			let cap = T::MaxCrushEpochPrunesPerCall::get();
			ensure!(count > 0 && count <= cap, Error::<T>::InvalidCrushEpochPruneBatch);

			let cutoff = Self::crush_epoch_prune_cutoff();
			ensure!(start_epoch <= cutoff, Error::<T>::CrushEpochPruneStartBeyondCutoff);

			let mut e = start_epoch;
			let mut pruned: u32 = 0;
			while pruned < count && e <= cutoff {
				Self::remove_crush_epoch_storage(e);
				pruned = pruned.saturating_add(1);
				e = e.saturating_add(1);
			}

			Self::deposit_event(Event::CrushEpochsPruned { start_epoch, pruned, next_epoch: e });
			Ok(())
		}

		/// Remove stale per-child node weight/quality entries left behind by children that are
		/// no longer `Active` (legacy deregistrations that predate automatic cleanup, expired
		/// unbondings, forced removals). Also sweeps family weight entries of families with no
		/// active children left.
		///
		/// A child entry is pruned only when BOTH hold:
		/// - its `NodeWeightLastBucket` is older than `min_stale_buckets` (live children are
		///   refreshed every bucket by the chain-submitter, so they are never eligible), and
		/// - it has no `Active` registration in `ChildRegistrations`.
		///
		/// Restricted to `WeightAuthorityOrigin` (the whitelisted chain-submitter), same as
		/// `submit_node_quality`: weight state is authority-owned, so its cleanup is too.
		///
		/// The walk over `NodeWeightByChild` is bounded by `max_scan` and resumable via
		/// [`NodeWeightPruneCursor`], so a map full of live entries cannot make a single
		/// call scan unboundedly: repeated calls page through the whole map and the
		/// cursor resets once the end is reached.
		#[pallet::call_index(39)]
		#[pallet::weight((<T as pallet::Config>::WeightInfo::prune_stale_node_weights(*max_scan, *max_children), Pays::Yes))]
		pub fn prune_stale_node_weights(
			origin: OriginFor<T>,
			min_stale_buckets: u32,
			max_children: u32,
			max_scan: u32,
		) -> DispatchResultWithPostInfo {
			T::WeightAuthorityOrigin::ensure_origin(origin)?;

			let cap = T::MaxNodeWeightPrunePerCall::get();
			ensure!(
				max_children > 0 && max_children <= cap,
				Error::<T>::InvalidNodeWeightPruneBatch
			);
			ensure!(
				max_scan >= max_children && max_scan <= T::MaxNodeWeightScanPerCall::get(),
				Error::<T>::InvalidNodeWeightPruneBatch
			);
			// Floor of 2 buckets: live children lag at most 1 bucket behind the submitter.
			ensure!(min_stale_buckets >= 2, Error::<T>::InvalidNodeWeightPruneBatch);

			let cur = CurrentWeightBucket::<T>::get();

			// Resume the walk where the previous call stopped.
			let iter = match NodeWeightPruneCursor::<T>::get() {
				Some(last) => NodeWeightByChild::<T>::iter_from(
					NodeWeightByChild::<T>::hashed_key_for(&last),
				),
				None => NodeWeightByChild::<T>::iter(),
			};

			// Collect first, then mutate: never remove from a map while iterating it.
			let mut targets: Vec<T::AccountId> = Vec::new();
			let mut scanned: u32 = 0;
			let mut last_scanned: Option<T::AccountId> = None;
			let mut exhausted = true;
			for (child, _weight) in iter {
				if scanned >= max_scan || targets.len() as u32 >= max_children {
					exhausted = false;
					break;
				}
				scanned = scanned.saturating_add(1);
				last_scanned = Some(child.clone());
				// Missing last-bucket entry decodes as default 0 == infinitely stale.
				let last = NodeWeightLastBucket::<T>::get(&child);
				if cur.saturating_sub(last) <= min_stale_buckets {
					continue;
				}
				let active = matches!(
					ChildRegistrations::<T>::get(&child),
					Some(reg) if reg.status == ChildStatus::Active
				);
				if !active {
					targets.push(child);
				}
			}

			// Cursor: park at the last scanned key, reset once the map end is reached
			// (removed targets are gone, so parking on one of them is still a valid
			// resume point — iter_from starts strictly after the given key).
			if exhausted {
				NodeWeightPruneCursor::<T>::kill();
			} else if let Some(last) = last_scanned {
				NodeWeightPruneCursor::<T>::put(last);
			}

			let mut families: Vec<T::AccountId> = Vec::new();
			for child in &targets {
				if let Some(reg) = ChildRegistrations::<T>::get(child) {
					if !families.contains(&reg.family) {
						families.push(reg.family);
					}
				}
				Self::remove_child_node_weight_entries(child);
			}

			// Family sweep: drop weight entries of families with no active children left.
			// Deliberately does NOT touch `FamilyCount` / `FamilyUsedFreeSlot`: those are
			// registration-lifecycle state owned by the deregistration paths.
			let mut families_pruned: u32 = 0;
			for family in &families {
				if FamilyActiveChildren::<T>::get(family) == 0 {
					FamilyFirstSeenBucket::<T>::remove(family);
					FamilyWeightRaw::<T>::remove(family);
					FamilyWeight::<T>::remove(family);
					families_pruned = families_pruned.saturating_add(1);
				}
			}

			// Orphan-family sweep: also page through `FamilyWeight` directly to clear
			// historical family entries whose `ChildRegistrations` were already removed
			// before child-level pruning ran. Bounded by the remaining scan/prune budgets.
			let fam_scan_budget = max_scan.saturating_sub(scanned);
			let fam_prune_budget = max_children.saturating_sub(families_pruned);
			if fam_scan_budget > 0 && fam_prune_budget > 0 {
				let fam_iter = match FamilyWeightPruneCursor::<T>::get() {
					Some(last) => FamilyWeight::<T>::iter_from(
						FamilyWeight::<T>::hashed_key_for(&last),
					),
					None => FamilyWeight::<T>::iter(),
				};
				let mut orphan_families: Vec<T::AccountId> = Vec::new();
				let mut fam_scanned: u32 = 0;
				let mut last_fam: Option<T::AccountId> = None;
				let mut stopped_on_prune_cap = false;
				// `take` bounds storage iteration without an extra look-ahead read.
				for (family, _w) in fam_iter.take(fam_scan_budget as usize) {
					fam_scanned = fam_scanned.saturating_add(1);
					last_fam = Some(family.clone());
					if FamilyActiveChildren::<T>::get(&family) == 0 {
						orphan_families.push(family);
						if orphan_families.len() as u32 >= fam_prune_budget {
							stopped_on_prune_cap = true;
							break;
						}
					}
				}
				let fam_exhausted = !stopped_on_prune_cap && fam_scanned < fam_scan_budget;
				if fam_exhausted {
					FamilyWeightPruneCursor::<T>::kill();
				} else if let Some(last) = last_fam {
					FamilyWeightPruneCursor::<T>::put(last);
				}
				for family in orphan_families {
					FamilyFirstSeenBucket::<T>::remove(&family);
					FamilyWeightRaw::<T>::remove(&family);
					FamilyWeight::<T>::remove(&family);
					families_pruned = families_pruned.saturating_add(1);
				}
			}

			if !targets.is_empty() || families_pruned > 0 {
				Self::deposit_event(Event::StaleNodeWeightsPruned {
					children_pruned: targets.len() as u32,
					families_pruned,
				});
			}

			Ok(Pays::No.into())
		}

		/// Root: replace the Arion admin account set (key rotation without an upgrade).
		///
		/// The list is sorted and deduplicated before storing; it must be non-empty.
		/// The input is bounded to [`MAX_ADMIN_ACCOUNTS`] at decode time, so an
		/// oversized list is rejected before any work is done.
		#[pallet::call_index(40)]
		#[pallet::weight(T::DbWeight::get().writes(1))]
		pub fn set_admin_accounts(
			origin: OriginFor<T>,
			admins: BoundedVec<T::AccountId, ConstU32<MAX_ADMIN_ACCOUNTS>>,
		) -> DispatchResult {
			ensure_root(origin)?;
			ensure!(!admins.is_empty(), Error::<T>::EmptyAdminAccounts);
			let admins = Self::normalize_admins(admins.into_inner())?;
			AdminAccounts::<T>::put(&admins);
			Self::deposit_event(Event::AdminAccountsSet { admins: admins.into_inner() });
			Ok(())
		}
	}

	impl<T: Config> Pallet<T> {
		/// Sort + dedup an admin list and bound it to [`MAX_ADMIN_ACCOUNTS`].
		pub fn normalize_admins(
			mut admins: Vec<T::AccountId>,
		) -> Result<BoundedVec<T::AccountId, ConstU32<MAX_ADMIN_ACCOUNTS>>, Error<T>> {
			admins.sort();
			admins.dedup();
			BoundedVec::try_from(admins).map_err(|_| Error::<T>::TooManyAdminAccounts)
		}
	}
}
