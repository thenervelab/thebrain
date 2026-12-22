// This file is part of The Brain.
// Copyright (C) 2022-2024 The Nerve Lab
//
// Licensed under the MIT License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

#![allow(clippy::type_complexity)]

// use crate::mainnet_fixtures::get_bootnodes;
use hippius_mainnet_runtime::{AccountId, Balance, Perbill, StakerStatus, UNIT, WASM_BINARY};
use hippius_primitives::MAINNET_LOCAL_SS58_PREFIX;
use pallet_im_online::sr25519::AuthorityId as ImOnlineId;
use sc_consensus_grandpa::AuthorityId as GrandpaId;
use sc_service::ChainType;
use sp_consensus_babe::AuthorityId as BabeId;
use sp_core::{crypto::Ss58Codec, ed25519, sr25519, Pair, Public, H160, U256};
use std::{collections::BTreeMap, str::FromStr};

/// Helper function to generate a crypto pair from seed.
pub fn get_from_seed<TPublic: Public>(seed: &str) -> <TPublic::Pair as Pair>::Public {
	TPublic::Pair::from_string(&format!("//{seed}"), None)
		.expect("static values are valid; qed")
		.public()
}

/// Generate authority keys for development (Alice)
pub fn get_development_authority_keys(seed: &str) -> (AccountId, BabeId, GrandpaId, ImOnlineId) {
	let sr25519_key = get_from_seed::<sr25519::Public>(seed);
	let ed25519_key = get_from_seed::<ed25519::Public>(seed);
	let account = AccountId::from(sr25519_key.clone());

	(account, sr25519_key.clone().into(), ed25519_key.into(), sr25519_key.into())
}
// use sc_network::config::MultiaddrWithPeerId;
// use hex::FromHex;

/// Specialized `ChainSpec`. This is a specialization of the general Substrate ChainSpec type.
pub type ChainSpec = sc_service::GenericChainSpec;

pub const ENDOWMENT: Balance = 100 * UNIT;

// Our validator's sr25519 key for BABE
const VALIDATOR_SR25519: &str = "5G1Qj93Fy22grpiGKq6BEvqqmS2HVRs3jaEdMhq9absQzs6g";
// Our validator's ed25519 key for GRANDPA
const VALIDATOR_ED25519: &str = "5CnJrbg2PTeL3jkKc8ozaGpjKMerXx1M1Y4uc8ByNxBceauD";

// Our validator's sr25519 key for BABE
const TESTNET_VALIDATOR_SR25519: &str = "5CP9wzk9G3kMdJmNyAsWGWVWDQE7Goe1dUvKtMv51EoXs563";
// Our validator's ed25519 key for GRANDPA
const TESTNET_VALIDATOR_ED25519: &str = "5D7iUQJnrtiuuwj3bHebP8oNPAk4jR7V76EV9JKmsscwrD4N";

/// Helper function to get account from SS58 string
fn get_account_from_ss58(ss58: &str) -> AccountId {
	AccountId::from_ss58check_with_version(ss58).expect("Invalid SS58 address").0
}

/// Helper function to get sr25519 public key from SS58 string
fn get_sr25519_from_ss58(ss58: &str) -> sr25519::Public {
	sr25519::Public::from_ss58check_with_version(ss58)
		.expect("Invalid SS58 address")
		.0
}

/// Helper function to get ed25519 public key from SS58 string
fn get_ed25519_from_ss58(ss58: &str) -> ed25519::Public {
	ed25519::Public::from_ss58check_with_version(ss58)
		.expect("Invalid SS58 address")
		.0
}

/// Generate authority keys for our validator
pub fn get_authority_keys() -> (AccountId, BabeId, GrandpaId, ImOnlineId) {
	let account = get_account_from_ss58(VALIDATOR_SR25519);
	let sr25519_key = get_sr25519_from_ss58(VALIDATOR_SR25519);
	let ed25519_key = get_ed25519_from_ss58(VALIDATOR_ED25519);

	(account, sr25519_key.into(), ed25519_key.into(), sr25519_key.into())
}

// Sudo account
const SUDO_ACCOUNT: &str = "5Cf8Sx31MqeyJMwvF7VAE89woWavsDXNxZY1ci1wmCiyHjX3";

/// Get the sudo account
fn get_sudo_account() -> AccountId {
	get_account_from_ss58(SUDO_ACCOUNT)
}

/// Generate authority keys for our validator
pub fn get_testnet_authority_keys() -> (AccountId, BabeId, GrandpaId, ImOnlineId) {
	let account = get_account_from_ss58(TESTNET_VALIDATOR_SR25519);
	let sr25519_key = get_sr25519_from_ss58(TESTNET_VALIDATOR_SR25519);
	let ed25519_key = get_ed25519_from_ss58(TESTNET_VALIDATOR_ED25519);

	(account, sr25519_key.into(), ed25519_key.into(), sr25519_key.into())
}

// Sudo account
const TESTNET_SUDO_ACCOUNT: &str = "5CP9wzk9G3kMdJmNyAsWGWVWDQE7Goe1dUvKtMv51EoXs563";

/// Get the sudo account
fn get_testnet_sudo_account() -> AccountId {
	get_account_from_ss58(TESTNET_SUDO_ACCOUNT)
}

/// Generate the session keys from individual elements.
fn generate_session_keys(
	babe: BabeId,
	grandpa: GrandpaId,
	im_online: ImOnlineId,
) -> hippius_mainnet_runtime::opaque::SessionKeys {
	hippius_mainnet_runtime::opaque::SessionKeys { babe, grandpa, im_online }
}

pub fn local_benchmarking_config(chain_id: u64) -> Result<ChainSpec, String> {
	let mut properties = sc_chain_spec::Properties::new();
	properties.insert("tokenSymbol".into(), "hALPHA".into());
	properties.insert("tokenDecimals".into(), 18u32.into());
	properties.insert("ss58Format".into(), 42.into());

	let authority = get_authority_keys();
	let account_id = authority.0.clone();

	Ok(ChainSpec::builder(WASM_BINARY.expect("WASM not available"), Default::default())
		.with_name("Local Mainnet")
		.with_id("local_mainnet")
		.with_chain_type(ChainType::Local)
		.with_properties(properties)
		.with_genesis_config_patch(mainnet_genesis(
			// Initial PoA authorities
			vec![authority.clone()],
			// Pre-funded accounts
			vec![
				(account_id.clone(), ENDOWMENT),
				(
					// Convert sudo account to AccountId32
					sp_core::sr25519::Public::from_ss58check(SUDO_ACCOUNT)
						.expect("Invalid SS58 address")
						.into(),
					// Add a substantial endowment, e.g., 1 million tokens
					ENDOWMENT * 9,
				),
			],
			// Sudo account
			get_sudo_account(),
			chain_id,
			vec![],
			vec![],
		))
		.build())
}

/// Development chainspec with Alice as sole authority
/// This uses ChainType::Development which allows automatic key insertion
pub fn development_config(chain_id: u64) -> Result<ChainSpec, String> {
	let mut properties = sc_chain_spec::Properties::new();
	properties.insert("tokenSymbol".into(), "hALPHA".into());
	properties.insert("tokenDecimals".into(), 18u32.into());
	properties.insert("ss58Format".into(), 42.into());

	// Use Alice as the sole authority - keys derived from seed "Alice"
	let alice = get_development_authority_keys("Alice");
	let alice_account = alice.0.clone();

	Ok(ChainSpec::builder(WASM_BINARY.expect("WASM not available"), Default::default())
		.with_name("Development")
		.with_id("development")
		.with_chain_type(ChainType::Development)
		.with_properties(properties)
		.with_genesis_config_patch(mainnet_genesis(
			// Alice as the sole authority
			vec![alice.clone()],
			// Alice is endowed and is sudo
			vec![(alice_account.clone(), ENDOWMENT * 1000)],
			// Alice is sudo
			alice_account,
			chain_id,
			vec![],
			vec![],
		))
		.build())
}

pub fn hippius_testnet_config(chain_id: u64) -> Result<ChainSpec, String> {
	let mut properties = sc_chain_spec::Properties::new();
	properties.insert("tokenSymbol".into(), "thALPHA".into());
	properties.insert("tokenDecimals".into(), 18u32.into());
	properties.insert("ss58Format".into(), 42.into());

	let authority = get_testnet_authority_keys();
	let _account_id = authority.0.clone();

	Ok(ChainSpec::builder(WASM_BINARY.expect("WASM not available"), Default::default())
		.with_name("Hippius Testnet")
		.with_id("local_testnet")
		.with_chain_type(ChainType::Live)
		.with_properties(properties)
		.with_genesis_config_patch(testnet_genesis(
			// Initial validators
			vec![authority.clone()],
			// Endowed accounts
			vec![
				// (account_id.clone(), ENDOWMENT),
				(
					// Convert sudo account to AccountId32
					sp_core::sr25519::Public::from_ss58check(TESTNET_SUDO_ACCOUNT)
						.expect("Invalid SS58 address")
						.into(),
					// Add a substantial endowment, e.g., 1 million tokens
					ENDOWMENT * 9,
				),
			],
			// Sudo account
			get_testnet_sudo_account(),
			// EVM chain ID
			chain_id,
			vec![], // Temporarily disabled vesting for initial setup
			vec![], // endowed evm accounts
		))
		.build())
}

pub fn local_mainnet_config(chain_id: u64) -> Result<ChainSpec, String> {
	let mut properties = sc_chain_spec::Properties::new();
	properties.insert("tokenSymbol".into(), "hALPHA".into());
	properties.insert("tokenDecimals".into(), 18u32.into());
	properties.insert("ss58Format".into(), MAINNET_LOCAL_SS58_PREFIX.into());

	let authority = get_authority_keys();
	let account_id = authority.0.clone();

	Ok(ChainSpec::builder(WASM_BINARY.expect("WASM not available"), Default::default())
		.with_name("Local Mainnet")
		.with_id("local_mainnet")
		.with_chain_type(ChainType::Local)
		.with_properties(properties)
		.with_genesis_config_patch(mainnet_genesis(
			// Initial PoA authorities
			vec![authority.clone()],
			// Pre-funded accounts
			vec![
				(account_id.clone(), ENDOWMENT),
				(
					// Convert sudo account to AccountId32
					sp_core::sr25519::Public::from_ss58check(SUDO_ACCOUNT)
						.expect("Invalid SS58 address")
						.into(),
					// Add a substantial endowment, e.g., 1 million tokens
					ENDOWMENT * 9,
				),
			],
			// Sudo account
			get_sudo_account(),
			chain_id,
			vec![],
			vec![],
		))
		.build())
}

/// `--chain hippius`: mainnet from `chainspecs/mainnet/hippius_raw_bak.json`, with the spec 9006
/// runtime in `hippius_mainnet_runtime.compact.compressed.wasm` substituted from block 68899.
///
/// A code substitute applies only while the on-chain runtime has the substitute's own
/// spec_version. On mainnet, spec 9006 runs from before block 68899 to 77847, so this one
/// replaces the on-chain 9006 code for blocks 68899..=77847.
///
/// `--chain hippius-mainnet` (`chainspecs/mainnet/hippius-mainnet.json`) carries a different
/// substitute: a spec 9007 runtime at 68900, which applies from block 77848 (where the chain
/// moves to 9007) until the next upgrade. The two aliases therefore execute different code over
/// different block ranges; `tests::code_substitutes_are_pinned` keeps both from changing silently.
pub fn hippius_mainnet_config(_chain_id: u64) -> Result<ChainSpec, String> {
	let custom_chainspec_bytes = include_bytes!("../../../chainspecs/mainnet/hippius_raw_bak.json");
	let mut chain_spec_json: serde_json::Value =
		serde_json::from_slice(custom_chainspec_bytes).map_err(|e| e.to_string())?;

	sc_chain_spec::set_code_substitute_in_json_chain_spec(
		&mut chain_spec_json,
		MAINNET_SUBSTITUTE_9006,
		MAINNET_SUBSTITUTE_9006_BLOCK,
	);

	let chain_spec_bytes = chain_spec_json.to_string().into_bytes();
	ChainSpec::from_json_bytes(chain_spec_bytes).map_err(|e| e.to_string())
}

/// The spec 9006 runtime `--chain hippius` substitutes from [`MAINNET_SUBSTITUTE_9006_BLOCK`].
const MAINNET_SUBSTITUTE_9006: &[u8] = include_bytes!("hippius_mainnet_runtime.compact.compressed.wasm");
const MAINNET_SUBSTITUTE_9006_BLOCK: u64 = 68899;

#[cfg(test)]
mod tests {
	use super::*;
	use sp_core::hashing::blake2_256;

	/// Both mainnet aliases substitute historical runtime code; changing either changes how a
	/// node re-executes that history. Update these hashes only on purpose.
	#[test]
	fn code_substitutes_are_pinned() {
		assert_eq!(
			hex::encode(blake2_256(MAINNET_SUBSTITUTE_9006)),
			"64ecf29e005435368f8425768decf5b214057fa784ad54b584cd7e60f8bbf35a"
		);
		let spec: serde_json::Value = serde_json::from_slice(include_bytes!(
			"../../../chainspecs/mainnet/hippius-mainnet.json"
		))
		.unwrap();
		let subs = spec["codeSubstitutes"].as_object().unwrap();
		assert_eq!(subs.keys().collect::<Vec<_>>(), vec!["68900"]);
		let code = hex::decode(subs["68900"].as_str().unwrap().trim_start_matches("0x")).unwrap();
		assert_eq!(
			hex::encode(blake2_256(&code)),
			"3ff3a9ac96059a3db551764a22fec5b1a0ef5daca53f3061c7e30fb8faad33e1"
		);
	}

	#[test]
	fn hippius_alias_builds_with_its_substitute() {
		let spec = hippius_mainnet_config(0).unwrap();
		let json: serde_json::Value = serde_json::from_str(&spec.as_json(true).unwrap()).unwrap();
		assert!(json["codeSubstitutes"]
			.as_object()
			.unwrap()
			.contains_key(&MAINNET_SUBSTITUTE_9006_BLOCK.to_string()));
	}
}

/// Configure initial storage state for FRAME modules.
#[allow(clippy::too_many_arguments)]
fn mainnet_genesis(
	initial_authorities: Vec<(AccountId, BabeId, GrandpaId, ImOnlineId)>,
	endowed_accounts: Vec<(AccountId, Balance)>,
	root_key: AccountId,
	chain_id: u64,
	_genesis_non_airdrop: Vec<(u128, u64, u64, u128)>,
	genesis_evm_distribution: Vec<(H160, fp_evm::GenesisAccount)>,
) -> serde_json::Value {
	// stakers: all validators and nominators.
	let stakers: Vec<(AccountId, AccountId, Balance, StakerStatus<AccountId>)> =
		initial_authorities
			.iter()
			.map(|x| (x.0.clone(), x.0.clone(), 3 * UNIT, StakerStatus::<AccountId>::Validator))
			.collect::<Vec<_>>();

	let evm_accounts = {
		let mut map = BTreeMap::new();

		for (address, account) in genesis_evm_distribution {
			map.insert(address, account);
		}

		let fully_loaded_accounts = get_fully_funded_accounts_for([]);

		map.extend(fully_loaded_accounts);

		map
	};

	let council_members: Vec<AccountId> = vec![root_key.clone()];
	serde_json::json!({
		"balances": {
			"balances": endowed_accounts.to_vec(),
		},
		"sudo": {
			"key": Some(root_key.clone())
		},
		"session": {
			"keys": initial_authorities
				.iter()
				.map(|x| {
					(
						x.0.clone(),
						x.0.clone(),
						generate_session_keys(x.1.clone(), x.2.clone(), x.3.clone()),
					)
				})
				.collect::<Vec<_>>()
		},
		"staking": {
			"validatorCount": initial_authorities.len() as u32,
			"minimumValidatorCount": 1,
			"invulnerables": initial_authorities.iter().map(|x| x.0.clone()).collect::<Vec<_>>(),
			"slashRewardFraction": Perbill::from_percent(10),
			"stakers": stakers,
		},
		"council": {
			"members": council_members,
		},
		"babe": {
			"epochConfig": hippius_mainnet_runtime::BABE_GENESIS_EPOCH_CONFIG,
		},
		"evm": {
			"accounts": evm_accounts
		},
		"evmChainId": { "chainId": chain_id },
		// Vesting configuration is temporarily disabled
		"vesting": {
			"vesting": Vec::<(AccountId, u64, u64, u128)>::new(),
		},
		// A genesis chain never runs `ActivateMinerPaymentBank` — FRAME stamps
		// the storage version at genesis, so the migration sees a current chain.
		// Whitelist the drawing pallets here or no miner payment ever succeeds.
		"hippocampus": {
			"requesters": vec![arion_account(), marketplace_account()],
		},
		// Admin origins read `pallet_arion::AdminAccounts`; a genesis chain never runs
		// `SeedArionAdminAccounts`, so seed it here or every admin call is BadOrigin.
		"arion": {
			"adminAccounts": arion_admin_accounts(&root_key),
		}
	})
}

fn generate_fully_loaded_evm_account_for(acc: &str) -> (H160, fp_evm::GenesisAccount) {
	(
		H160::from_str(acc).expect("internal H160 is valid; qed"),
		fp_evm::GenesisAccount {
			balance: U256::zero(),
			code: Default::default(),
			nonce: Default::default(),
			storage: Default::default(),
		},
	)
}

fn get_fully_funded_accounts_for<'a, T: AsRef<[&'a str]>>(
	addrs: T,
) -> Vec<(H160, fp_evm::GenesisAccount)> {
	addrs
		.as_ref()
		.iter()
		.map(|acc| generate_fully_loaded_evm_account_for(acc))
		.collect()
}

/// Configure initial storage state for FRAME modules.
#[allow(clippy::too_many_arguments)]
fn testnet_genesis(
	initial_authorities: Vec<(AccountId, BabeId, GrandpaId, ImOnlineId)>,
	endowed_accounts: Vec<(AccountId, Balance)>,
	root_key: AccountId,
	chain_id: u64,
	_genesis_non_airdrop: Vec<(u128, u64, u64, u128)>,
	genesis_evm_distribution: Vec<(H160, fp_evm::GenesisAccount)>,
) -> serde_json::Value {
	let stakers: Vec<(AccountId, AccountId, Balance, StakerStatus<AccountId>)> =
		initial_authorities
			.iter()
			.map(|x| (x.0.clone(), x.0.clone(), 3 * UNIT, StakerStatus::<AccountId>::Validator))
			.collect::<Vec<_>>();

	let evm_accounts = {
		let mut map = BTreeMap::new();
		for (address, account) in genesis_evm_distribution {
			map.insert(address, account);
		}
		let fully_loaded_accounts = get_fully_funded_accounts_for([]);
		map.extend(fully_loaded_accounts);
		map
	};

	let council_members: Vec<AccountId> = vec![root_key.clone()];

	// Generate session keys for both session.keys and session.nextKeys
	let session_keys: Vec<(AccountId, AccountId, hippius_mainnet_runtime::opaque::SessionKeys)> =
		initial_authorities
			.iter()
			.map(|x| {
				(
					x.0.clone(),
					x.0.clone(),
					generate_session_keys(x.1.clone(), x.2.clone(), x.3.clone()),
				)
			})
			.collect::<Vec<_>>();

	serde_json::json!({
		"balances": {
			"balances": endowed_accounts.to_vec(),
		},
		"sudo": {
			"key": Some(root_key.clone())
		},
		"session": {
			"keys": session_keys.clone(),
		},
		"staking": {
			"validatorCount": initial_authorities.len() as u32,
			"minimumValidatorCount": 1,
			"invulnerables": initial_authorities.iter().map(|x| x.0.clone()).collect::<Vec<_>>(),
			"slashRewardFraction": Perbill::from_percent(10),
			"stakers": stakers,
		},
		"council": {
			"members": council_members,
		},
		"babe": {
			"epochConfig": hippius_mainnet_runtime::BABE_GENESIS_EPOCH_CONFIG,
		},
		"evm": {
			"accounts": evm_accounts
		},
		"evmChainId": { "chainId": chain_id },
		"vesting": {
			"vesting": Vec::<(AccountId, u64, u64, u128)>::new(),
		},
		// A genesis chain never runs `ActivateMinerPaymentBank` — FRAME stamps
		// the storage version at genesis, so the migration sees a current chain.
		// Whitelist the drawing pallets here or no miner payment ever succeeds.
		"hippocampus": {
			"requesters": vec![arion_account(), marketplace_account()],
		},
		// Admin origins read `pallet_arion::AdminAccounts`; a genesis chain never runs
		// `SeedArionAdminAccounts`, so seed it here or every admin call is BadOrigin.
		"arion": {
			"adminAccounts": arion_admin_accounts(&root_key),
		}
	})
}

/// Sovereign account of the arion pallet, which draws miner settlements.
/// Genesis Arion admins: the legacy admin key plus the chain's sudo key (so dev/local
/// chains work with e.g. Alice). Rotate later with root `Arion::set_admin_accounts`.
fn arion_admin_accounts(root_key: &AccountId) -> Vec<AccountId> {
	let mut admins: Vec<AccountId> =
		vec![hippius_mainnet_runtime::migrations::LEGACY_ARION_ADMIN.into(), root_key.clone()];
	admins.sort();
	admins.dedup();
	admins
}

fn arion_account() -> AccountId {
	pallet_arion::Pallet::<hippius_mainnet_runtime::Runtime>::account_id()
}

/// Sovereign account of the marketplace pallet, which draws chargeback refunds.
fn marketplace_account() -> AccountId {
	pallet_marketplace::Pallet::<hippius_mainnet_runtime::Runtime>::account_id()
}
