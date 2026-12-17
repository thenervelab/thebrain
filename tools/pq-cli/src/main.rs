//! Command-line tool for post-quantum accounts on a Hippius node.
//!
//! - `pq-key`      print the ML-DSA-65 public key for a PQ seed
//! - `bind`        bind that key to an account (signed with the account's current sr25519 key)
//! - `transfer`    classical (sr25519) transfer
//! - `pq-transfer` ML-DSA-65 signed transfer from a bound account
//! - `status`      balance, nonce and whether the account is bound
//!
//! Transactions are built from the runtime's own types and submitted over JSON-RPC.
//! PQ seeds: a secret URI (mnemonic, `0x` seed or `//Alice`, with paths and `///password`)
//! derives the PQ key the way wallets do (`pq_seed_from_suri`, same as `tools/pq-js`); `raw:0x…`
//! is a key-generation seed used as is; `env:NAME` reads either from the environment; `dev:…` is
//! hashed with blake2_256, a guessable shortcut for local tests.

use clap::{Parser, Subcommand};
use codec::{Decode, Encode};
use fips204::ml_dsa_65;
use fips204::traits::{KeyGen, SerDes, Signer};
use hippius_mainnet_runtime::{
	pq_signature::ExtrinsicSignature, AccountId, CheckSender, Runtime, RuntimeCall, SignedExtra,
	UncheckedExtrinsic,
};
use jsonrpsee::{core::client::ClientT, http_client::HttpClientBuilder, rpc_params};
use sp_core::{
	crypto::Ss58Codec,
	hashing::{blake2_128, blake2_256, twox_128},
	sr25519, Pair, H256,
};
use sp_runtime::{generic::Era, MultiAddress};
use std::time::Duration;

const UNIT: u128 = 1_000_000_000_000_000_000;

#[derive(Parser)]
struct Cli {
	#[arg(long, default_value = "http://127.0.0.1:9944")]
	url: String,
	#[command(subcommand)]
	cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
	PqKey {
		#[arg(long)]
		pq_seed: String,
	},
	Bind {
		#[arg(long)]
		suri: String,
		#[arg(long)]
		pq_seed: String,
	},
	Transfer {
		#[arg(long)]
		suri: String,
		#[arg(long)]
		to: String,
		#[arg(long)]
		amount: u128,
	},
	PqTransfer {
		/// SS58 address or SURI of the bound account.
		#[arg(long)]
		account: String,
		#[arg(long)]
		pq_seed: String,
		#[arg(long)]
		to: String,
		#[arg(long)]
		amount: u128,
	},
	Status {
		#[arg(long)]
		account: String,
	},
	/// Replace a bound account's ML-DSA-65 key (signed with the current one).
	Rotate {
		#[arg(long)]
		account: String,
		#[arg(long)]
		pq_seed: String,
		#[arg(long)]
		new_pq_seed: String,
	},
	/// A bound account adds an `Any` proxy (ML-DSA-65 signed).
	PqAddProxy {
		#[arg(long)]
		account: String,
		#[arg(long)]
		pq_seed: String,
		#[arg(long)]
		delegate: String,
	},
	/// An sr25519 delegate sends from `real` through `proxy.proxy`.
	ProxyTransfer {
		#[arg(long)]
		suri: String,
		#[arg(long)]
		real: String,
		#[arg(long)]
		to: String,
		#[arg(long)]
		amount: u128,
	},
}

struct PqKey(ml_dsa_65::PrivateKey, Vec<u8>);

impl PqKey {
	/// What `--pq-seed` takes:
	/// - a secret URI (mnemonic, `0x` seed, `//Alice`, with `/soft`, `//hard`, `///password`):
	///   the wallet derivation, [`pq_seed_from_suri`];
	/// - `raw:0x…`: 32 bytes used as the ML-DSA key-generation seed itself, e.g. a
	///   `randomPqKey()` backup from tools/pq-js;
	/// - `env:NAME`: any of these, read from the environment variable NAME (keeps it off argv);
	/// - `dev:anything`: blake2_256 of the string. Guessable: local test chains only.
	fn from_seed(seed: &str) -> Self {
		if let Some(var) = seed.strip_prefix("env:") {
			let value = std::env::var(var).unwrap_or_else(|_| panic!("PQ seed: ${var} is not set"));
			return Self::from_seed(&value);
		}
		let xi = if let Some(raw) = seed.strip_prefix("raw:") {
			let bytes = hex::decode(raw.trim_start_matches("0x")).unwrap_or_else(|e| panic!("PQ seed: raw seed: {e}"));
			<[u8; 32]>::try_from(bytes).unwrap_or_else(|_| panic!("PQ seed: a raw seed is 32 bytes"))
		} else if let Some(dev) = seed.strip_prefix("dev:") {
			blake2_256(dev.as_bytes())
		} else {
			pq_seed_from_suri(seed).unwrap_or_else(|e| panic!("PQ seed: {e} (use raw:0x… or dev:… for other seeds)"))
		};
		let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(&xi);
		Self(sk, pk.into_bytes().to_vec())
	}
	fn sign(&self, msg: &[u8], ctx: &[u8]) -> Vec<u8> {
		// Randomized (hedged) signing, as FIPS 204 recommends.
		self.0.try_sign(msg, ctx).expect("ML-DSA signing").to_vec()
	}
}

/// Wallet derivation (WALLET-SPEC v2, must match `tools/pq-js`) of an ML-DSA-65 key-generation
/// seed from a mnemonic secret URI: a PQ root from the BIP-39 entropy, then
/// blake2b-256("hippius/pq/keygen/v2" ‖ pq_root ‖ for each junction: [hard ? 1 : 0] ‖ chain code).
/// Raw hex seeds are refused.
fn pq_seed_from_suri(suri: &str) -> Result<[u8; 32], String> {
	// The node derives offchain workers' PQ keys with the same function (pallet_pq_keys::ocw).
	pallet_pq_keys::ocw::pq_seed_from_suri(suri).map_err(Into::into)
}

fn account(s: &str) -> AccountId {
	AccountId::from_ss58check(s)
		.unwrap_or_else(|_| sr25519::Pair::from_string(s, None).expect("SS58 address or SURI").public().into())
}

struct Node {
	rpc: jsonrpsee::http_client::HttpClient,
	genesis: H256,
	spec: u32,
	tx: u32,
}

impl Node {
	async fn connect(url: &str) -> Self {
		let rpc = HttpClientBuilder::default().build(url).expect("rpc client");
		let genesis: H256 = rpc.request("chain_getBlockHash", rpc_params![0]).await.expect("genesis hash");
		let v: serde_json::Value = rpc.request("state_getRuntimeVersion", rpc_params![]).await.expect("runtime version");
		Self {
			rpc,
			genesis,
			spec: v["specVersion"].as_u64().unwrap() as u32,
			tx: v["transactionVersion"].as_u64().unwrap() as u32,
		}
	}

	async fn nonce(&self, who: &AccountId) -> u32 {
		self.rpc.request("system_accountNextIndex", rpc_params![who.to_ss58check()]).await.expect("nonce")
	}

	async fn storage(&self, key: Vec<u8>) -> Option<Vec<u8>> {
		let v: Option<String> = self
			.rpc
			.request("state_getStorage", rpc_params![format!("0x{}", hex::encode(key))])
			.await
			.expect("storage");
		v.map(|h| hex::decode(h.trim_start_matches("0x")).unwrap())
	}

	/// (on-chain nonce, free balance) at the best block.
	async fn account_info(&self, who: &AccountId) -> (u32, u128) {
		self.storage(map_key(b"System", b"Account", who))
			.await
			.map(|raw| {
				let i = frame_system::AccountInfo::<u32, pallet_balances::AccountData<u128>>::decode(&mut &raw[..])
					.unwrap();
				(i.nonce, i.data.free)
			})
			.unwrap_or((0, 0))
	}

	async fn is_bound(&self, who: &AccountId) -> bool {
		self.storage(map_key(b"PqKeys", b"PqKeyOf", who)).await.is_some()
	}

	fn extra(&self, nonce: u32) -> SignedExtra {
		(
			CheckSender::<Runtime>::new(),
			frame_system::CheckSpecVersion::<Runtime>::new(),
			frame_system::CheckTxVersion::<Runtime>::new(),
			frame_system::CheckGenesis::<Runtime>::new(),
			frame_system::CheckEra::<Runtime>::from(Era::Immortal),
			frame_system::CheckNonce::<Runtime>::from(nonce),
			frame_system::CheckWeight::<Runtime>::new(),
			pallet_transaction_payment::ChargeTransactionPayment::<Runtime>::from(0),
			frame_metadata_hash_extension::CheckMetadataHash::<Runtime>::new(false),
		)
	}

	/// The bytes a signature covers: SCALE `(call, extra, additional_signed)`. The additional
	/// data is what the runtime would read from its own state, supplied here from RPC.
	fn payload(&self, call: &RuntimeCall, extra: &SignedExtra) -> Vec<u8> {
		let additional = ((), self.spec, self.tx, self.genesis, self.genesis, (), (), (), None::<[u8; 32]>);
		(call, extra, additional).encode()
	}

	async fn submit_classical(&self, pair: &sr25519::Pair, call: RuntimeCall) -> Result<String, String> {
		let who: AccountId = pair.public().into();
		let extra = self.extra(self.nonce(&who).await);
		let payload = self.payload(&call, &extra);
		// Classical rule: payloads over 256 bytes are signed as their blake2_256 hash.
		let sig = if payload.len() > 256 { pair.sign(&blake2_256(&payload)) } else { pair.sign(&payload) };
		let xt = UncheckedExtrinsic::new_signed(call, MultiAddress::Id(who), ExtrinsicSignature::Sr25519(sig), extra);
		self.submit(xt).await
	}

	async fn submit_pq(&self, who: &AccountId, key: &PqKey, call: RuntimeCall) -> Result<String, String> {
		let extra = self.extra(self.nonce(who).await);
		// PQ rule: ML-DSA-65 signs the full payload, never a hash of it.
		let sig = key.sign(&self.payload(&call, &extra), pallet_pq_keys::TX_CONTEXT);
		let xt = UncheckedExtrinsic::new_signed(
			call,
			MultiAddress::Id(who.clone()),
			ExtrinsicSignature::MlDsa65(sig.try_into().unwrap()),
			extra,
		);
		self.submit(xt).await
	}

	async fn submit(&self, xt: UncheckedExtrinsic) -> Result<String, String> {
		let bytes = xt.encode();
		println!("  extrinsic: {} bytes", bytes.len());
		self.rpc
			.request::<H256, _>("author_submitExtrinsic", rpc_params![format!("0x{}", hex::encode(bytes))])
			.await
			.map(|h| format!("{h:?}"))
			.map_err(|e| e.to_string())
	}

	/// Waits until `who`'s on-chain nonce passes `from`, i.e. the transaction is in a block.
	/// (`system_accountNextIndex` also counts the pool, so it can't be used for this.)
	async fn wait_included(&self, who: &AccountId, from: u32) -> bool {
		for _ in 0..60 {
			if self.account_info(who).await.0 > from {
				return true;
			}
			tokio::time::sleep(Duration::from_millis(500)).await;
		}
		false
	}
}

fn map_key(pallet: &[u8], item: &[u8], who: &AccountId) -> Vec<u8> {
	let enc = who.encode();
	[&twox_128(pallet)[..], &twox_128(item)[..], &blake2_128(&enc)[..], &enc[..]].concat()
}

fn transfer_call(to: &str, amount: u128) -> RuntimeCall {
	RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
		dest: MultiAddress::Id(account(to)),
		value: amount * UNIT,
	})
}

async fn report(node: &Node, who: &AccountId, from: u32, res: Result<String, String>) -> bool {
	match res {
		Ok(hash) => {
			println!("  submitted {hash}");
			let ok = node.wait_included(who, from).await;
			println!("  {}", if ok { "included" } else { "NOT included within 30 s" });
			ok
		},
		Err(e) => {
			println!("  rejected: {e}");
			false
		},
	}
}

#[tokio::main]
async fn main() {
	let cli = Cli::parse();
	if let Cmd::PqKey { pq_seed } = &cli.cmd {
		let key = PqKey::from_seed(pq_seed);
		println!("ML-DSA-65 public key ({} bytes): 0x{}", key.1.len(), hex::encode(&key.1));
		return;
	}
	let node = Node::connect(&cli.url).await;
	let ok = match cli.cmd {
		Cmd::PqKey { .. } => unreachable!(),
		Cmd::Status { account: a } => {
			let who = account(&a);
			let (nonce, free) = node.account_info(&who).await;
			println!(
				"{}: free {} UNIT, nonce {}, PQ key bound: {}",
				who.to_ss58check(),
				free as f64 / UNIT as f64,
				nonce,
				node.is_bound(&who).await
			);
			true
		},
		Cmd::Transfer { suri, to, amount } => {
			let pair = sr25519::Pair::from_string(&suri, None).expect("SURI");
			let who: AccountId = pair.public().into();
			println!("sr25519 transfer {amount} UNIT {} -> {}", who.to_ss58check(), account(&to).to_ss58check());
			let n = node.nonce(&who).await;
			report(&node, &who, n, node.submit_classical(&pair, transfer_call(&to, amount)).await).await
		},
		Cmd::Bind { suri, pq_seed } => {
			let pair = sr25519::Pair::from_string(&suri, None).expect("SURI");
			let who: AccountId = pair.public().into();
			let key = PqKey::from_seed(&pq_seed);
			// Proof of possession over (genesis hash, account), as `PqKeys::bind_message`.
			let proof = key.sign(&(node.genesis, &who).encode(), pallet_pq_keys::BIND_CONTEXT);
			let call = RuntimeCall::PqKeys(pallet_pq_keys::Call::bind_pq_key {
				public: key.1.clone().try_into().unwrap(),
				proof: proof.try_into().unwrap(),
			});
			println!("bind ML-DSA-65 key to {}", who.to_ss58check());
			let n = node.nonce(&who).await;
			report(&node, &who, n, node.submit_classical(&pair, call).await).await
				&& node.is_bound(&who).await
		},
		Cmd::Rotate { account: a, pq_seed, new_pq_seed } => {
			let who = account(&a);
			let (key, new) = (PqKey::from_seed(&pq_seed), PqKey::from_seed(&new_pq_seed));
			// Over (genesis hash, account, blake2-256 of the current key), as
			// `PqKeys::replace_message`.
			let current = sp_core::hashing::blake2_256(&key.1);
			let proof = new.sign(&(node.genesis, &who, current).encode(), pallet_pq_keys::ROTATE_CONTEXT);
			let call = RuntimeCall::PqKeys(pallet_pq_keys::Call::rotate_pq_key {
				public: new.1.clone().try_into().unwrap(),
				proof: proof.try_into().unwrap(),
			});
			println!("rotate ML-DSA-65 key of {}", who.to_ss58check());
			let n = node.nonce(&who).await;
			report(&node, &who, n, node.submit_pq(&who, &key, call).await).await
		},
		Cmd::PqAddProxy { account: a, pq_seed, delegate } => {
			let who = account(&a);
			let call = RuntimeCall::Proxy(pallet_proxy::Call::add_proxy {
				delegate: MultiAddress::Id(account(&delegate)),
				proxy_type: hippius_mainnet_runtime::ProxyType::Any,
				delay: 0,
			});
			println!("{} adds {} as Any proxy (ML-DSA-65 signed)", who.to_ss58check(), account(&delegate).to_ss58check());
			let n = node.nonce(&who).await;
			report(&node, &who, n, node.submit_pq(&who, &PqKey::from_seed(&pq_seed), call).await).await
		},
		Cmd::ProxyTransfer { suri, real, to, amount } => {
			let pair = sr25519::Pair::from_string(&suri, None).expect("SURI");
			let who: AccountId = pair.public().into();
			let (real, dest) = (account(&real), account(&to));
			println!("{} sends {amount} UNIT from {} via proxy (sr25519)", who.to_ss58check(), real.to_ss58check());
			let call = RuntimeCall::Proxy(pallet_proxy::Call::proxy {
				real: MultiAddress::Id(real),
				force_proxy_type: None,
				call: Box::new(transfer_call(&to, amount)),
			});
			let before = node.account_info(&dest).await.1;
			let n = node.nonce(&who).await;
			// Included is not enough: a refused proxy call is included and fails on dispatch.
			report(&node, &who, n, node.submit_classical(&pair, call).await).await && {
				let moved = node.account_info(&dest).await.1 == before + amount * UNIT;
				println!("  {}", if moved { "funds moved" } else { "dispatch failed: no funds moved" });
				moved
			}
		},
		Cmd::PqTransfer { account: a, pq_seed, to, amount } => {
			let who = account(&a);
			let key = PqKey::from_seed(&pq_seed);
			println!("ML-DSA-65 transfer {amount} UNIT {} -> {}", who.to_ss58check(), account(&to).to_ss58check());
			let n = node.nonce(&who).await;
			report(&node, &who, n, node.submit_pq(&who, &key, transfer_call(&to, amount)).await).await
		},
	};
	std::process::exit(if ok { 0 } else { 1 });
}


#[cfg(test)]
mod tests {
	use super::*;

	/// Same vectors as `tools/pq-js/test/derive.test.js`.
	#[test]
	fn pq_seed_matches_js_vectors() {
		let dev = sp_core::crypto::DEV_PHRASE;
		for (suri, seed) in [
			("//Alice".to_string(), "6f98bbfe43246748259103c1546c4777f4b99e762a3cfa4b3438c2fdabcd9595"),
			("//Alice///pw".to_string(), "401ef46467cddb8dcd8c073aa5e3d355d1c95c6a934d05420c7fd894463c3fcf"),
			(dev.to_string(), "47f643482742e684e887c31e946750e7089a319fc7c55d7722c9f79075f8ce46"),
			(format!("{dev}//hippius//1"), "e1f023a1fdf97620fc4f1a27148995c5b06d1eead02617bdad66306e6ce9d988"),
		] {
			assert_eq!(hex::encode(pq_seed_from_suri(&suri).unwrap()), seed, "{suri}");
		}
	}

	#[test]
	fn bad_mnemonic_is_an_error() {
		assert!(pq_seed_from_suri("not a real mnemonic phrase at all").is_err());
	}
}
