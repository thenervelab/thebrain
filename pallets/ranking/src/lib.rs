// We make sure this pallet uses `no_std` for compiling to Wasm.
#![cfg_attr(not(feature = "std"), no_std)]

pub use pallet::*;

#[cfg(test)]
mod mock;

#[cfg(test)]
mod tests;

// #[cfg(feature = "runtime-benchmarks")]
// mod benchmarking;
pub mod weights;
pub use weights::*;
mod types;
use core::marker::PhantomData;
use frame_support::PalletId;
use pallet_balances;
use sp_runtime::{KeyTypeId, SaturatedConversion};
pub use types::*;

type BalanceOf<T> = <T as pallet_balances::Config>::Balance;

/// Defines application identifier for crypto keys of this module.
///
/// Every module that deals with signatures needs to declare its unique identifier for
/// its crypto keys.
/// When offchain worker is signing transactions it's going to request keys of type
/// `KeyTypeId` from the keystore and use the ones it finds to sign the transaction.
/// The keys can be inserted manually via RPC (see `author_insertKey`).
pub const KEY_TYPE: KeyTypeId = KeyTypeId(*b"hips");

/// Based on the above `KeyTypeId` we need to generate a pallet-specific crypto type wrappers.
/// We can use from supported crypto kinds (`sr25519`, `ed25519` and `ecdsa`) and augment
/// the types with this pallet-specific identifier.
pub mod crypto {
	use super::KEY_TYPE;
	use sp_core::sr25519::Signature as Sr25519Signature;
	use sp_runtime::{
		app_crypto::{app_crypto, sr25519},
		traits::Verify,
		MultiSignature, MultiSigner,
	};
	app_crypto!(sr25519, KEY_TYPE);

	pub struct TestAuthId;

	impl frame_system::offchain::AppCrypto<MultiSigner, MultiSignature> for TestAuthId {
		type RuntimeAppPublic = Public;
		type GenericSignature = sp_core::sr25519::Signature;
		type GenericPublic = sp_core::sr25519::Public;
	}

	impl frame_system::offchain::AppCrypto<<Sr25519Signature as Verify>::Signer, Sr25519Signature>
		for TestAuthId
	{
		type RuntimeAppPublic = Public;
		type GenericSignature = sp_core::sr25519::Signature;
		type GenericPublic = sp_core::sr25519::Public;
	}
}

pub const PALLET_ID: PalletId = PalletId(*b"mrktplce");

/// Weight for calls that have no benchmark yet. Conservative: a few storage reads and writes plus
/// some compute, so a block of these calls is bounded by weight as well as by length.
pub fn unbenchmarked_weight<T: frame_system::Config>() -> frame_support::weights::Weight {
	use frame_support::traits::Get;
	T::DbWeight::get()
		.reads_writes(4, 4)
		.saturating_add(frame_support::weights::Weight::from_parts(25_000_000, 0))
}

#[frame_support::pallet]
pub mod pallet {
	use super::*;
	use codec::alloc::string::ToString;
	use frame_support::pallet_prelude::*;
	use frame_support::storage::{with_transaction, TransactionOutcome};
	use frame_support::traits::{Currency, ExistenceRequirement, ReservableCurrency};
	use frame_system::{
		offchain::{AppCrypto, CreateSignedTransaction, SendSignedTransaction, SendTransactionTypes, Signer},
		pallet_prelude::*,
	};
	use pallet_registration::NodeType;
	use pallet_registration::Pallet as RegistrationPallet;
	#[allow(unused_imports)]
	use scale_info::prelude::string::String;
	use serde_json::Value;
	use sp_runtime::Saturating;
	use sp_runtime::{format, offchain::http};
	use sp_runtime::{
		offchain::Duration,
		traits::{AccountIdConversion, Get, Zero},
	};
	use sp_std::collections::btree_map::BTreeMap;
	use sp_std::vec;
	use sp_std::vec::Vec;

	#[pallet::pallet]
	#[pallet::without_storage_info]
	pub struct Pallet<T, I = ()>(_); // Use `I` for the instance type

	#[pallet::config]
	pub trait Config<I: 'static = ()>:
		frame_system::Config
		+ pallet_metagraph::Config
		+ pallet_staking::Config
		+ SendTransactionTypes<Call<Self, I>>
		+ CreateSignedTransaction<Call<Self, I>>
		+ pallet_registration::Config
		+ pallet_utils::Config
		+ pallet_balances::Config
		+ frame_system::offchain::SigningTypes
	{
		// type RuntimeEvent: From<Event<Self>> + IsType<<Self as frame_system::Config>::RuntimeEvent>;
		type RuntimeEvent: From<Event<Self, I>>
			+ IsType<<Self as frame_system::Config>::RuntimeEvent>;

		/// The identifier type for an offchain worker.
		type AuthorityId: AppCrypto<Self::Public, Self::Signature>;

		/// The PalletId for this pallet
		#[pallet::constant]
		type PalletId: Get<frame_support::PalletId>;

		/// Percentage of total rewards allocated to miner nodes (0-100)
		#[pallet::constant]
		type InstanceID: Get<u16>;

		#[pallet::constant]
		type BlocksPerEra: Get<u32>;

		/// Number of blocks rewards remain reserved before claimable.
		#[pallet::constant]
		type RewardLockBlocks: Get<BlockNumberFor<Self>>;

		/// Maximum number of pending reward locks per account.
		#[pallet::constant]
		type MaxRewardLocksPerAccount: Get<u32>;

		#[pallet::constant]
		type LocalDefaultSpecVersion: Get<u32>;

		#[pallet::constant]
		type LocalDefaultGenesisHash: Get<&'static str>;

		#[pallet::constant]
		type LocalRpcUrl: Get<&'static str>;
	}

	#[pallet::storage]
	#[pallet::getter(fn rank_distribution_limit)]
	pub type RankDistributionLimit<T: Config<I>, I: 'static = ()> =
		StorageValue<_, u16, ValueQuery>;

	#[pallet::event]
	#[pallet::generate_deposit(pub fn deposit_event)]
	pub enum Event<T: Config<I>, I: 'static = ()> {
		SomethingStored { something: u32, who: T::AccountId },
		RankingsUpdated { count: u32 },
		RewardDistributed { account: T::AccountId, amount: BalanceOf<T> },
		RewardLocked { account: T::AccountId, amount: BalanceOf<T>, unlock_at: BlockNumberFor<T> },
		RewardClaimed { account: T::AccountId, amount: BalanceOf<T> },
		RankDistributionLimitUpdated { new_limit: u16 },
	}

	#[pallet::error]
	pub enum Error<T, I = ()> {
		/// Value is None.
		NoneValue,
		/// Storage overflow occurred.
		StorageOverflow,
		/// Input provided is invalid.
		InvalidInput,
		/// Error during conversion.
		ConversionError,
		/// No signer was available to submit the transaction
		NoSignerAvailable,
		/// Could not acquire the lock for updating rankings
		CannotAcquireLock,
		NodeNotRegistered,
		InvalidNodeType,
		/// Caller is a Validator node but not in the trusted ranking-writer allowlist.
		NotAllowedValidator,
		NoRewardsToClaim,
		/// `PendingRewardLocks` is full and no matured lock could be evicted.
		RewardLockCapacityExhausted,
	}

	#[derive(Encode, Decode, Clone, PartialEq, Eq, RuntimeDebug, TypeInfo, MaxEncodedLen)]
	pub struct RewardLock<Balance, BlockNumber> {
		pub amount: Balance,
		pub unlock_at: BlockNumber,
	}

	/// Rewards reserved for a miner until `unlock_at`, claimable via `claim_rewards`.
	#[pallet::storage]
	#[pallet::getter(fn pending_reward_locks)]
	pub type PendingRewardLocks<T: Config<I>, I: 'static = ()> = StorageMap<
		_,
		Blake2_128Concat,
		T::AccountId,
		BoundedVec<RewardLock<BalanceOf<T>, BlockNumberFor<T>>, T::MaxRewardLocksPerAccount>,
		ValueQuery,
	>;

	#[pallet::storage]
	pub type RankedList<T: Config<I>, I: 'static = ()> =
		StorageValue<_, Vec<NodeRankings<BlockNumberFor<T>>>, ValueQuery>; // Sorted list of nodes by weight

	#[pallet::storage]
	pub type LastGlobalUpdate<T: Config<I>, I: 'static = ()> =
		StorageValue<_, BlockNumberFor<T>, ValueQuery>;

	// hitorical tracking
	#[pallet::storage]
	pub type RewardsRecord<T: Config<I>, I: 'static = ()> = StorageMap<
		_,
		Blake2_128Concat,
		Vec<u8>,                                                    // node id
		Vec<RewardsRecordDetails<T::AccountId, BlockNumberFor<T>>>, // Vec of (timestamp, weight, amount)
		ValueQuery,
	>;

	#[derive(Encode, Decode, Clone, TypeInfo)]
	pub struct RewardsRecordDetails<AccountId, BlockNumberFor> {
		pub node_types: NodeType,
		pub weight: u16,
		pub amount: u128,
		pub account: AccountId,
		pub block_number: BlockNumberFor,
	}

	#[derive(Encode, Decode, Clone, TypeInfo)]
	pub struct MinerRewardSummary<AccountId> {
		pub account: AccountId,
		pub reward: u128,
	}

	#[pallet::call]
	impl<T: Config<I>, I: 'static> Pallet<T, I> {
		#[pallet::call_index(1)]
		#[pallet::weight(T::DbWeight::get().writes(1))]
		pub fn update_rank_distribution_limit(
			origin: OriginFor<T>,
			new_limit: u16,
		) -> DispatchResult {
			// Ensure the call is from sudo
			ensure_root(origin)?;

			// Update the storage
			RankDistributionLimit::<T, I>::put(new_limit);

			// Emit an event
			Self::deposit_event(Event::RankDistributionLimitUpdated { new_limit });

			Ok(())
		}

		#[pallet::call_index(0)]
		#[pallet::weight((crate::unbenchmarked_weight::<T>(), Pays::Yes))]
		pub fn update_rankings(
			origin: OriginFor<T>,
			weights: Vec<u16>,
			all_nodes_ss58: Vec<Vec<u8>>,
			node_ids: Vec<Vec<u8>>,
			node_types: Vec<NodeType>,
		) -> DispatchResultWithPostInfo {
			let who = ensure_signed(origin)?;

			// Check if the node is registered
			let node_info = RegistrationPallet::<T>::get_registered_node_for_owner(&who);
			ensure!(node_info.is_some(), Error::<T, I>::NodeNotRegistered);

			// Unwrap safely after checking it's Some
			let node_info = node_info.unwrap();

			// Check if the node type is Validator
			ensure!(node_info.node_type == NodeType::Validator, Error::<T, I>::InvalidNodeType);

			// HIP-01 #1: without this, any registered Validator-type node could overwrite the
			// global RankedList, which feeds SN75 Bittensor weights.
			ensure!(pallet_utils::is_trusted_validator(&who), Error::<T, I>::NotAllowedValidator);

			Self::do_update_rankings(weights, all_nodes_ss58, node_ids, node_types)?;
			log::info!("✅ Successfully updated rankings");
			// Return a successful `DispatchResult`
			Ok(Pays::No.into())
		}

		/// Claim all matured reserved rewards.
		#[pallet::call_index(2)]
		#[pallet::weight(T::DbWeight::get().reads_writes(1, 1))]
		pub fn claim_rewards(origin: OriginFor<T>) -> DispatchResult {
			let who = ensure_signed(origin)?;
			let now = <frame_system::Pallet<T>>::block_number();

			let mut locks = PendingRewardLocks::<T, I>::get(&who);
			ensure!(!locks.is_empty(), Error::<T, I>::NoRewardsToClaim);

			let mut claimed: BalanceOf<T> = Zero::zero();
			locks.retain(|l| {
				if now >= l.unlock_at {
					let leftover = pallet_balances::Pallet::<T>::unreserve(&who, l.amount);
					let actually_unreserved = l.amount.saturating_sub(leftover);
					claimed = claimed.saturating_add(actually_unreserved);
					false
				} else {
					true
				}
			});

			PendingRewardLocks::<T, I>::insert(&who, locks);
			ensure!(!claimed.is_zero(), Error::<T, I>::NoRewardsToClaim);

			Self::deposit_event(Event::RewardClaimed { account: who, amount: claimed });
			Ok(())
		}
	}

	impl<T: Config<I>, I: 'static> Pallet<T, I> {
		fn try_push_reward_lock_strict(
			account: &T::AccountId,
			lock: RewardLock<BalanceOf<T>, BlockNumberFor<T>>,
		) -> DispatchResult {
			let now = <frame_system::Pallet<T>>::block_number();

			PendingRewardLocks::<T, I>::try_mutate(
				account,
				|locks| -> Result<(), DispatchError> {
					if locks.try_push(lock.clone()).is_ok() {
						return Ok(());
					}

					// Auto-claim exactly one matured lock (oldest unlock) and retry.
					if let Some((idx, matured)) = locks
						.iter()
						.enumerate()
						.filter(|(_, l)| now >= l.unlock_at)
						.min_by_key(|(_, l)| l.unlock_at)
					{
						let leftover =
							pallet_balances::Pallet::<T>::unreserve(account, matured.amount);
						let actually = matured.amount.saturating_sub(leftover);
						if !actually.is_zero() {
							Self::deposit_event(Event::RewardClaimed {
								account: account.clone(),
								amount: actually,
							});
						}
						locks.swap_remove(idx);
					}

					ensure!(
						locks.try_push(lock).is_ok(),
						Error::<T, I>::RewardLockCapacityExhausted
					);
					Ok(())
				},
			)?;

			Ok(())
		}

		// Your save_rankings_update function
		pub fn save_rankings_update(
			weights: Vec<u16>,
			all_nodes_ss58: Vec<Vec<u8>>,
			node_ids: Vec<Vec<u8>>,
			node_types: Vec<NodeType>,
			_block_number: BlockNumberFor<T>,
			ranking_instance_id: u32,
		) -> Result<(), &'static str> {
			// Signed by the runtime (`CreateSignedTransaction`), which signs with the account's
			// PQ key once it is bound; the old RPC signer only knew sr25519. This instance's own
			// call, so `ranking_instance_id` no longer picks the pallet.
			let _ = ranking_instance_id;
			let call = Call::<T, I>::update_rankings { weights, all_nodes_ss58, node_ids, node_types };
			match Signer::<T, <T as Config<I>>::AuthorityId>::any_account().send_signed_transaction(|_| call.clone()) {
				Some((_, Ok(()))) => Ok(()),
				Some((_, Err(()))) => {
					log::error!(
						"❌ Failed to submit the extrinsic for rankings info (a PQ-bound account needs its PQ key on this node)"
					);
					Err("Failed to submit the extrinsic for rankings info")
				},
				None => {
					log::error!("❌ No hips key in the keystore to sign rankings with");
					Err("Failed to submit the extrinsic for rankings info")
				},
			}
		}

		pub fn get_hex_for_submit_rankings(
			weights: Vec<u16>,
			all_nodes_ss58: Vec<Vec<u8>>,
			node_ids: Vec<Vec<u8>>,
			node_types: Vec<NodeType>,
			ranking_instance_id: u32,
		) -> Result<String, http::Error> {
			let local_default_spec_version = T::LocalDefaultSpecVersion::get();
			let local_default_genesis_hash = T::LocalDefaultGenesisHash::get();
			let local_rpc_url = <T as pallet::Config<I>>::LocalRpcUrl::get();

			let rpc_payload = format!(
				r#"{{
					"jsonrpc": "2.0",
					"method": "submit_rankings",
					"params": [{{
						"weights": [{}],
						"all_nodes_ss58": [{}],
						"node_ids": [{}],
						"node_types": [{}],
						"ranking_instance_id": {},
						"default_spec_version": {},
						"default_genesis_hash": "{}",
						"local_rpc_url": "{}"
					}}],
					"id": 1
				}}"#,
				weights.iter().map(|w| w.to_string()).collect::<Vec<_>>().join(", "),
				all_nodes_ss58
					.iter()
					.map(|ss58| format!(
						"[{}]",
						ss58.iter().map(|&b| b.to_string()).collect::<Vec<_>>().join(", ")
					))
					.collect::<Vec<_>>()
					.join(", "),
				node_ids
					.iter()
					.map(|id| format!(
						"[{}]",
						id.iter().map(|&b| b.to_string()).collect::<Vec<_>>().join(", ")
					))
					.collect::<Vec<_>>()
					.join(", "),
				node_types
					.iter()
					.map(|nt| format!(
						"\"{}\"",
						match nt {
							NodeType::Validator => "Validator",
							NodeType::StorageMiner => "StorageMiner",
							NodeType::StorageS3 => "StorageS3",
							NodeType::ComputeMiner => "ComputeMiner",
							NodeType::GpuMiner => "GpuMiner",
						}
					))
					.collect::<Vec<_>>()
					.join(", "),
				ranking_instance_id,
				local_default_spec_version,
				local_default_genesis_hash,
				local_rpc_url
			);

			// Convert the JSON value to a string
			let rpc_payload_string = rpc_payload.to_string();

			let deadline = sp_io::offchain::timestamp().add(Duration::from_millis(2_000));

			let body = vec![rpc_payload_string];
			let request = sp_runtime::offchain::http::Request::post(local_rpc_url, body);

			let pending = request
				.add_header("Content-Type", "application/json")
				.deadline(deadline)
				.send()
				.map_err(|err| {
					log::error!("❌ Error making Request: {:?}", err);
					sp_runtime::offchain::http::Error::IoError
				})?;

			let response = pending.try_wait(deadline).map_err(|err| {
				log::error!("❌ Error getting Response: {:?}", err);
				sp_runtime::offchain::http::Error::DeadlineReached
			})??;

			if response.code != 200 {
				log::error!("❌ RPC call failed with status code: {}", response.code);
				return Err(http::Error::Unknown);
			}

			let body = response.body().collect::<Vec<u8>>();
			let body_str = sp_std::str::from_utf8(&body).map_err(|_| {
				log::error!("❌ Response body is not valid UTF-8");
				http::Error::Unknown
			})?;

			// Parse the JSON response
			let json_response: Value = serde_json::from_str(body_str).map_err(|_| {
				log::error!("❌ Failed to parse JSON response");
				http::Error::Unknown
			})?;

			// Extract the hex string from the result field
			let hex_result = json_response
				.get("result")
				.and_then(Value::as_str) // Get the result as a string
				.ok_or_else(|| {
					log::error!("❌ 'result' field not found in response");
					http::Error::Unknown
				})?;

			// Return the hex string
			Ok(hex_result.to_string())
		}

		/// Update rankings based on node ids and their corresponding weights
		pub fn do_update_rankings(
			weights: Vec<u16>,
			all_nodes_ss58: Vec<Vec<u8>>,
			node_ids: Vec<Vec<u8>>,
			node_types: Vec<NodeType>,
		) -> DispatchResult {
			// Ensure vectors have same length
			ensure!(
				node_ids.len() == weights.len()
					&& all_nodes_ss58.len() == weights.len()
					&& node_types.len() == weights.len(),
				Error::<T, I>::InvalidInput
			);
			let current_block = frame_system::Pallet::<T>::block_number();
			let timestamp: u64 =
				current_block.try_into().map_err(|_| Error::<T, I>::ConversionError)?;

			// Create a vector to store all rankings
			let mut all_rankings: Vec<NodeRankings<BlockNumberFor<T>>> = Vec::new();

			// Process each UID and its weight
			for (index, &ref node_id) in node_ids.iter().enumerate() {
				let weight = weights[index];
				let node_type = node_types[index].clone();
				let node_ss58 = all_nodes_ss58[index].clone();

				// Create or update ranking entry
				let node_ranking = NodeRankings {
					rank: 0, // Will be updated after sorting
					node_id: node_id.clone(),
					node_ss58_address: node_ss58,
					node_type,
					weight,
					last_updated: current_block,
					is_active: true,
				};

				// Add to vector for sorting
				all_rankings.push(node_ranking);
			}

			// Sort rankings by weight (descending)
			all_rankings.sort_by(|a, b| b.weight.cmp(&a.weight));

			// Update ranks
			for (index, ranking) in all_rankings.iter_mut().enumerate() {
				ranking.rank = (index + 1) as u32;
			}

			// Store sorted list
			RankedList::<T, I>::put(all_rankings);

			// Update last global update
			let time: BlockNumberFor<T> = timestamp.saturated_into();
			LastGlobalUpdate::<T, I>::put(time);

			Self::deposit_event(Event::RankingsUpdated { count: node_ids.len() as u32 });

			Ok(())
		}

		// Helper function to get total rewards for a specific account across all nodes
		pub fn get_total_node_rewards(account: T::AccountId) -> u128 {
			// Iterate through all nodes' reward records
			RewardsRecord::<T, I>::iter()
				.map(|(_, records)| {
					// Sum up all the reward amounts for the specific account
					records
						.iter()
						.filter(|record| record.account == account.clone())
						.map(|record| record.amount)
						.sum::<u128>()
				})
				.sum()
		}

		// Helper function to get total distributed rewards for miners of a specific node type
		pub fn get_miners_total_rewards(
			node_type: NodeType,
		) -> Vec<MinerRewardSummary<T::AccountId>> {
			// Use a BTreeMap to aggregate rewards by account
			let mut reward_map: BTreeMap<T::AccountId, u128> = BTreeMap::new();

			// Iterate through all nodes' reward records
			RewardsRecord::<T, I>::iter().for_each(|(node_id, records)| {
				// Check if the node type matches the requested type
				if let Ok(node_info) =
					pallet_registration::Pallet::<T>::get_registered_node(node_id.clone())
				{
					if node_info.node_type == node_type {
						// Aggregate rewards for each account
						records.iter().for_each(|record| {
							*reward_map.entry(record.account.clone()).or_insert(0) += record.amount;
						});
					}
				}
			});

			// Convert the BTreeMap to a Vec of MinerRewardSummary
			reward_map
				.into_iter()
				.map(|(account, reward)| MinerRewardSummary { account, reward })
				.collect()
		}

		// Helper function to get total distributed rewards for a specific node type
		pub fn get_total_distributed_rewards_by_node_type(node_type: NodeType) -> u128 {
			// Iterate through all nodes' reward records
			RewardsRecord::<T, I>::iter()
				.filter_map(|(node_id, records)| {
					// Get the registered node information
					pallet_registration::Pallet::<T>::get_registered_node(node_id.clone())
						.ok()
						.filter(|node_info| node_info.node_type == node_type)
						.map(|_| {
							// Sum total rewards for this node type
							records.iter().map(|record| record.amount).sum::<u128>()
						})
				})
				.sum()
		}

		/// The account ID of the marketplace pallet
		pub fn account_id() -> T::AccountId {
			<T as pallet::Config<I>>::PalletId::get().into_account_truncating()
		}

		// Helper function to get pending rewards for a specific account
		pub fn get_account_pending_rewards(
			account: T::AccountId,
		) -> Vec<MinerRewardSummary<T::AccountId>> {
			// Get the sorted list of rankings
			let ranked_list = RankedList::<T, I>::get();

			// Get pallet's account balance
			let pallet_account = Self::account_id();
			let total_balance = pallet_balances::Pallet::<T>::free_balance(&pallet_account);

			// Separate nodes by type
			let mut compute_miner_node: Vec<(T::AccountId, u16, Vec<u8>)> = Vec::new();
			let mut storage_miner_node: Vec<(T::AccountId, u16, Vec<u8>)> = Vec::new();
			let mut gpu_miner_node: Vec<(T::AccountId, u16, Vec<u8>)> = Vec::new();
			let mut storage_s3_miner_node: Vec<(T::AccountId, u16, Vec<u8>)> = Vec::new();

			for ranking in ranked_list.iter() {
				if let Ok(node_info) =
					pallet_registration::Pallet::<T>::get_registered_node(ranking.node_id.clone())
				{
					if node_info.owner == account {
						match node_info.node_type {
							NodeType::ComputeMiner => compute_miner_node.push((
								node_info.owner,
								ranking.weight,
								node_info.node_id,
							)),
							NodeType::StorageMiner => storage_miner_node.push((
								node_info.owner,
								ranking.weight,
								node_info.node_id,
							)),
							NodeType::GpuMiner => gpu_miner_node.push((
								node_info.owner,
								ranking.weight,
								node_info.node_id,
							)),
							NodeType::StorageS3 => storage_s3_miner_node.push((
								node_info.owner,
								ranking.weight,
								node_info.node_id,
							)),
							_ => {},
						}
					}
				}
			}

			let mut pending_rewards = Vec::new();

			// Calculate pending rewards for each node type
			if T::InstanceID::get() == 2 && !compute_miner_node.is_empty() {
				let compute_miner_total_weight: u128 =
					compute_miner_node.iter().map(|(_, weight, _)| *weight as u128).sum();

				for (owner, weight, _) in compute_miner_node {
					let weight_u128 = weight as u128;
					let reward = if let Some(ratio) = weight_u128
						.checked_mul(total_balance.saturated_into())
						.and_then(|r| r.checked_div(compute_miner_total_weight))
					{
						ratio
					} else {
						0
					};

					pending_rewards.push(MinerRewardSummary { account: owner, reward });
				}
			} else if T::InstanceID::get() == 4 && !gpu_miner_node.is_empty() {
				let gpu_miner_total_weight: u128 =
					gpu_miner_node.iter().map(|(_, weight, _node_id)| *weight as u128).sum();

				for (owner, weight, _) in gpu_miner_node {
					let weight_u128 = weight as u128;
					let reward = if let Some(ratio) = weight_u128
						.checked_mul(total_balance.saturated_into())
						.and_then(|r| r.checked_div(gpu_miner_total_weight))
					{
						ratio
					} else {
						0
					};

					pending_rewards.push(MinerRewardSummary { account: owner, reward });
				}
			} else if T::InstanceID::get() == 5 && !storage_s3_miner_node.is_empty() {
				let s3_miner_total_weight: u128 =
					storage_s3_miner_node.iter().map(|(_, weight, _node_id)| *weight as u128).sum();

				for (owner, weight, _) in storage_s3_miner_node {
					let weight_u128 = weight as u128;
					let reward = if let Some(ratio) = weight_u128
						.checked_mul(total_balance.saturated_into())
						.and_then(|r| r.checked_div(s3_miner_total_weight))
					{
						ratio
					} else {
						0
					};

					pending_rewards.push(MinerRewardSummary { account: owner, reward });
				}
			} else if T::InstanceID::get() == 1 && !storage_miner_node.is_empty() {
				let storage_miner_total_weight: u128 =
					storage_miner_node.iter().map(|(_, weight, _node_id)| *weight as u128).sum();

				for (owner, weight, _) in storage_miner_node {
					let weight_u128 = weight as u128;
					let reward = if let Some(ratio) = weight_u128
						.checked_mul(total_balance.saturated_into())
						.and_then(|r| r.checked_div(storage_miner_total_weight))
					{
						ratio
					} else {
						0
					};

					pending_rewards.push(MinerRewardSummary { account: owner, reward });
				}
			}

			pending_rewards
		}

		/// Helper function to retrieve the ranked list of nodes.
		pub fn get_ranked_list() -> Vec<NodeRankings<BlockNumberFor<T>>> {
			RankedList::<T, I>::get() // Access the storage item
		}

		pub fn get_node_ranking(key: Vec<u8>) -> Option<NodeRankings<BlockNumberFor<T>>> {
			// Get the full ranked list and find the node with matching node_id
			RankedList::<T, I>::get().into_iter().find(|node| node.node_id == key)
		}

		// Helper function to get list of miners with their pending rewards for a specific node type
		pub fn get_miners_pending_rewards(
			node_type: NodeType,
		) -> Vec<MinerRewardSummary<T::AccountId>> {
			// Get the sorted list of rankings
			let ranked_list = RankedList::<T, I>::get();

			// Get pallet's account balance
			let pallet_account = Self::account_id();
			let total_balance = pallet_balances::Pallet::<T>::free_balance(&pallet_account);

			// Separate nodes by type
			let mut target_nodes: Vec<(T::AccountId, u16, Vec<u8>)> = Vec::new();

			for ranking in ranked_list.iter() {
				if let Ok(node_info) =
					pallet_registration::Pallet::<T>::get_registered_node(ranking.node_id.clone())
				{
					if node_info.node_type == node_type {
						target_nodes.push((node_info.owner, ranking.weight, node_info.node_id));
					}
				}
			}

			// Use sp_std::collections::btree_map::BTreeMap for WASM compatibility
			let mut pending_reward_map: BTreeMap<T::AccountId, u128> = BTreeMap::new();

			// Calculate total weight
			let total_weight: u128 =
				target_nodes.iter().map(|(_, weight, _)| *weight as u128).sum();

			// Calculate rewards for each account
			for (account, weight, _) in target_nodes {
				let weight_u128 = weight as u128;
				let reward = if let Some(ratio) = weight_u128
					.checked_mul(total_balance.saturated_into())
					.and_then(|r| r.checked_div(total_weight))
				{
					ratio
				} else {
					0
				};

				*pending_reward_map.entry(account).or_insert(0) += reward;
			}

			// Convert the BTreeMap to a Vec of MinerRewardSummary
			pending_reward_map
				.into_iter()
				.map(|(account, reward)| MinerRewardSummary { account, reward })
				.collect()
		}
	}

	#[derive(Encode, Decode, Clone, TypeInfo)]
	pub struct PendingRewardDetails<T: Config<I>, I: 'static = ()> {
		pub node_type: NodeType,
		pub node_id: Vec<u8>,
		pub weight: u16,
		pub pending_amount: u128,
		pub block_number: BlockNumberFor<T>,
		pub _marker: PhantomData<I>,
	}

	#[pallet::hooks]
	impl<T: Config<I>, I: 'static> Hooks<BlockNumberFor<T>> for Pallet<T, I> {
		fn on_initialize(n: BlockNumberFor<T>) -> Weight {
			let mut weight_used = Weight::zero();

			if n % T::BlocksPerEra::get().into() == Zero::zero() {
				let mut distribution_count: u16 = 0;

				// Get the sorted list of rankings
				let ranked_list = RankedList::<T, I>::get();
				// Get pallet's account balance
				let pallet_account = Self::account_id();

				let total_balance = pallet_balances::Pallet::<T>::free_balance(&pallet_account);

				// Only proceed if we have balance to distribute
				if !total_balance.is_zero() {
					// Apply RankDistributionLimit per node type (per pallet instance),
					// without changing the existing storage item.
					let target_node_type = match T::InstanceID::get() {
						1 => Some(NodeType::StorageMiner),
						2 => Some(NodeType::ComputeMiner),
						4 => Some(NodeType::GpuMiner),
						5 => Some(NodeType::StorageS3),
						_ => None,
					};

					// Separate nodes by type and take only up to the limit
					let mut compute_miner_node: Vec<(T::AccountId, u16, Vec<u8>)> = Vec::new();
					let mut storage_miner_node: Vec<(T::AccountId, u16, Vec<u8>)> = Vec::new();
					let mut gpu_miner_node: Vec<(T::AccountId, u16, Vec<u8>)> = Vec::new();
					let mut storage_s3_miner_node: Vec<(T::AccountId, u16, Vec<u8>)> = Vec::new();

					for ranking in ranked_list.iter() {
						// Get UID info to check role and get owner address
						if let Ok(node_info) = pallet_registration::Pallet::<T>::get_registered_node(
							ranking.node_id.clone(),
						) {
							if let Some(target) = target_node_type.as_ref() {
								if &node_info.node_type != target {
									continue;
								}
							}

							if distribution_count >= Self::rank_distribution_limit() {
								break;
							}
							distribution_count += 1;

							match node_info.node_type {
								NodeType::ComputeMiner => compute_miner_node.push((
									node_info.owner,
									ranking.weight,
									node_info.node_id,
								)),
								NodeType::StorageMiner => storage_miner_node.push((
									node_info.owner,
									ranking.weight,
									node_info.node_id,
								)),
								NodeType::GpuMiner => gpu_miner_node.push((
									node_info.owner,
									ranking.weight,
									node_info.node_id,
								)),
								NodeType::StorageS3 => storage_s3_miner_node.push((
									node_info.owner,
									ranking.weight,
									node_info.node_id,
								)),
								_ => {}, // Ignore validator nodes
							}
						}
					}

					// if instance id is 2 the distribute to compute miner nodes
					if T::InstanceID::get() == 2 {
						// Calculate total weights for each type
						let compute_miner_total_weight: u128 = compute_miner_node
							.iter()
							.map(|(_, weight, _node_id)| *weight as u128)
							.sum();

						// Distribute to compute miner nodes
						if !compute_miner_total_weight.is_zero() {
							for (account, weight, node_id) in compute_miner_node {
								let weight_u128 = weight as u128;
								let reward = if let Some(ratio) = weight_u128
									.checked_mul(total_balance.saturated_into())
									.and_then(|r| r.checked_div(compute_miner_total_weight))
								{
									ratio
								} else {
									0
								};

								if !reward.is_zero() {
									let reward_balance: BalanceOf<T> = reward.saturated_into();
									let reward_u128: u128 = reward.saturated_into();
									let unlock_at = n.saturating_add(T::RewardLockBlocks::get());

									let outcome = with_transaction(
										|| -> TransactionOutcome<DispatchResult> {
											if let Err(e) =
												<pallet_balances::Pallet<T> as Currency<
													T::AccountId,
												>>::transfer(
													&pallet_account,
													&account,
													reward_balance,
													ExistenceRequirement::KeepAlive,
												) {
												return TransactionOutcome::Rollback(Err(e.into()));
											}

											if let Err(e) = pallet_balances::Pallet::<T>::reserve(
												&account,
												reward_balance,
											) {
												return TransactionOutcome::Rollback(Err(e.into()));
											}

											if let Err(e) = Self::try_push_reward_lock_strict(
												&account,
												RewardLock { amount: reward_balance, unlock_at },
											) {
												return TransactionOutcome::Rollback(Err(e));
											}

											TransactionOutcome::Commit(Ok(()))
										},
									);

									if outcome.is_ok() {
										Self::deposit_event(Event::RewardDistributed {
											account: account.clone(),
											amount: reward_balance,
										});
										Self::deposit_event(Event::RewardLocked {
											account: account.clone(),
											amount: reward_balance,
											unlock_at,
										});

										let mut records =
											RewardsRecord::<T, I>::get(node_id.clone());
										records.push(RewardsRecordDetails {
											node_types: NodeType::ComputeMiner,
											weight,
											amount: reward_u128,
											account: account.clone(),
											block_number: n,
										});
										if records.len() > 100 {
											records.remove(0);
										}
										RewardsRecord::<T, I>::insert(node_id, records);
									}

									weight_used = weight_used
										.saturating_add(T::DbWeight::get().reads_writes(3, 2));
								}
							}
						}
					}
					// if instance id is 4 the distribute to gpu miner nodes
					else if T::InstanceID::get() == 4 {
						// Calculate total weights for each type
						let gpu_miner_total_weight: u128 = gpu_miner_node
							.iter()
							.map(|(_, weight, _node_id)| *weight as u128)
							.sum();

						// Distribute to gpu miner nodes
						if !gpu_miner_total_weight.is_zero() {
							for (account, weight, node_id) in gpu_miner_node {
								let weight_u128 = weight as u128;
								let reward = if let Some(ratio) = weight_u128
									.checked_mul(total_balance.saturated_into())
									.and_then(|r| r.checked_div(gpu_miner_total_weight))
								{
									ratio
								} else {
									0
								};

								if !reward.is_zero() {
									let reward_balance: BalanceOf<T> = reward.saturated_into();
									let reward_u128: u128 = reward.saturated_into();
									let unlock_at = n.saturating_add(T::RewardLockBlocks::get());

									let outcome = with_transaction(
										|| -> TransactionOutcome<DispatchResult> {
											if let Err(e) =
												<pallet_balances::Pallet<T> as Currency<
													T::AccountId,
												>>::transfer(
													&pallet_account,
													&account,
													reward_balance,
													ExistenceRequirement::KeepAlive,
												) {
												return TransactionOutcome::Rollback(Err(e.into()));
											}

											if let Err(e) = pallet_balances::Pallet::<T>::reserve(
												&account,
												reward_balance,
											) {
												return TransactionOutcome::Rollback(Err(e.into()));
											}

											if let Err(e) = Self::try_push_reward_lock_strict(
												&account,
												RewardLock { amount: reward_balance, unlock_at },
											) {
												return TransactionOutcome::Rollback(Err(e));
											}

											TransactionOutcome::Commit(Ok(()))
										},
									);

									if outcome.is_ok() {
										Self::deposit_event(Event::RewardDistributed {
											account: account.clone(),
											amount: reward_balance,
										});
										Self::deposit_event(Event::RewardLocked {
											account: account.clone(),
											amount: reward_balance,
											unlock_at,
										});

										let mut records =
											RewardsRecord::<T, I>::get(node_id.clone());
										records.push(RewardsRecordDetails {
											node_types: NodeType::GpuMiner,
											weight,
											amount: reward_u128,
											account: account.clone(),
											block_number: n,
										});
										if records.len() > 100 {
											records.remove(0);
										}
										RewardsRecord::<T, I>::insert(node_id, records);
									}

									weight_used = weight_used
										.saturating_add(T::DbWeight::get().reads_writes(3, 2));
								}
							}
						}
					}
					// if instance id is 5 the distribute to s3 miner nodes
					else if T::InstanceID::get() == 5 {
						// Calculate total weights for each type
						let s3_miner_total_weight: u128 = storage_s3_miner_node
							.iter()
							.map(|(_, weight, _node_id)| *weight as u128)
							.sum();

						// Distribute to s3 miner nodes
						if !s3_miner_total_weight.is_zero() {
							for (account, weight, node_id) in storage_s3_miner_node {
								let weight_u128 = weight as u128;
								let reward = if let Some(ratio) = weight_u128
									.checked_mul(total_balance.saturated_into())
									.and_then(|r| r.checked_div(s3_miner_total_weight))
								{
									ratio
								} else {
									0
								};

								if !reward.is_zero() {
									let reward_balance: BalanceOf<T> = reward.saturated_into();
									let reward_u128: u128 = reward.saturated_into();
									let unlock_at = n.saturating_add(T::RewardLockBlocks::get());

									let outcome = with_transaction(
										|| -> TransactionOutcome<DispatchResult> {
											if let Err(e) =
												<pallet_balances::Pallet<T> as Currency<
													T::AccountId,
												>>::transfer(
													&pallet_account,
													&account,
													reward_balance,
													ExistenceRequirement::KeepAlive,
												) {
												return TransactionOutcome::Rollback(Err(e.into()));
											}

											if let Err(e) = pallet_balances::Pallet::<T>::reserve(
												&account,
												reward_balance,
											) {
												return TransactionOutcome::Rollback(Err(e.into()));
											}

											if let Err(e) = Self::try_push_reward_lock_strict(
												&account,
												RewardLock { amount: reward_balance, unlock_at },
											) {
												return TransactionOutcome::Rollback(Err(e));
											}

											TransactionOutcome::Commit(Ok(()))
										},
									);

									if outcome.is_ok() {
										Self::deposit_event(Event::RewardDistributed {
											account: account.clone(),
											amount: reward_balance,
										});
										Self::deposit_event(Event::RewardLocked {
											account: account.clone(),
											amount: reward_balance,
											unlock_at,
										});

										let mut records =
											RewardsRecord::<T, I>::get(node_id.clone());
										records.push(RewardsRecordDetails {
											node_types: NodeType::StorageS3,
											weight,
											amount: reward_u128,
											account: account.clone(),
											block_number: n,
										});
										if records.len() > 100 {
											records.remove(0);
										}
										RewardsRecord::<T, I>::insert(node_id, records);
									}

									weight_used = weight_used
										.saturating_add(T::DbWeight::get().reads_writes(3, 2));
								}
							}
						}
					}
					// if instance id is 1 the distribute to storage miner nodes
					else if T::InstanceID::get() == 1 {
						let storage_miner_total_weight: u128 = storage_miner_node
							.iter()
							.map(|(_, weight, _node_id)| *weight as u128)
							.sum();

						// Distribute to storage miner nodes
						if !storage_miner_total_weight.is_zero() {
							for (account, weight, node_id) in storage_miner_node {
								let weight_u128 = weight as u128;
								let reward = if let Some(ratio) = weight_u128
									.checked_mul(total_balance.saturated_into())
									.and_then(|r| r.checked_div(storage_miner_total_weight))
								{
									ratio
								} else {
									0
								};

								if !reward.is_zero() {
									let reward_balance: BalanceOf<T> = reward.saturated_into();
									let reward_u128: u128 = reward.saturated_into();
									let unlock_at = n.saturating_add(T::RewardLockBlocks::get());

									let outcome = with_transaction(
										|| -> TransactionOutcome<DispatchResult> {
											if let Err(e) =
												<pallet_balances::Pallet<T> as Currency<
													T::AccountId,
												>>::transfer(
													&pallet_account,
													&account,
													reward_balance,
													ExistenceRequirement::KeepAlive,
												) {
												return TransactionOutcome::Rollback(Err(e.into()));
											}

											if let Err(e) = pallet_balances::Pallet::<T>::reserve(
												&account,
												reward_balance,
											) {
												return TransactionOutcome::Rollback(Err(e.into()));
											}

											if let Err(e) = Self::try_push_reward_lock_strict(
												&account,
												RewardLock { amount: reward_balance, unlock_at },
											) {
												return TransactionOutcome::Rollback(Err(e));
											}

											TransactionOutcome::Commit(Ok(()))
										},
									);

									if outcome.is_ok() {
										Self::deposit_event(Event::RewardDistributed {
											account: account.clone(),
											amount: reward_balance,
										});
										Self::deposit_event(Event::RewardLocked {
											account: account.clone(),
											amount: reward_balance,
											unlock_at,
										});

										let mut records =
											RewardsRecord::<T, I>::get(node_id.clone());
										records.push(RewardsRecordDetails {
											node_types: NodeType::StorageMiner,
											weight,
											amount: reward_u128,
											account: account.clone(),
											block_number: n,
										});
										if records.len() > 100 {
											records.remove(0);
										}
										RewardsRecord::<T, I>::insert(node_id, records);
									}

									weight_used = weight_used
										.saturating_add(T::DbWeight::get().reads_writes(3, 2));
								}
							}
						}
					}
				}
			}
			weight_used
		}
	}
}
