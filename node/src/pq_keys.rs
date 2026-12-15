//! Post-quantum keys for offchain workers (Phase 5).
//!
//! Offchain workers sign with the node keystore's `hips` accounts. When such an account is bound
//! to an ML-DSA-65 key, the runtime must sign its transactions with that key
//! (`pallet_pq_keys::ocw`). The node derives each account's PQ key from the secret URI stored in
//! its keystore file, the same derivation wallets use, so operators have nothing new to back up or
//! insert. It writes the 32-byte seed into the node's offchain storage (PERSISTENT: node-local,
//! never on chain) wrapped, with the wrapping key in the keystore (type `hipq`), because the unsafe
//! `offchain_localStorageGet` RPC can read offchain storage (`pallet_pq_keys::ocw::node_seed_entry`).
//! It rescans every minute, so keys inserted at runtime (`author_insertKey`) are picked up.

use pallet_pq_keys::ocw::{node_seed_entry, pq_seed_from_suri, seed_key, AUTO_BIND_KEY, WRAP_KEY_TYPE};
use sp_core::{
	crypto::{AccountId32, Ss58Codec},
	offchain::{OffchainStorage, STORAGE_PREFIX},
	sr25519, Pair,
};
use std::{path::PathBuf, time::Duration};

/// File-name prefix of `hips` keys in a file keystore: hex(key type) followed by hex(public key).
const HIPS_PREFIX: &str = "68697073";

pub async fn run<S: OffchainStorage>(keystore: PathBuf, mut db: S, auto_bind: bool) {
	if auto_bind {
		db.set(STORAGE_PREFIX, AUTO_BIND_KEY, &[1]);
		log::info!(target: "pq-keys", "PQ auto-bind is on: unbound keystore accounts will bind their PQ key");
	} else {
		db.remove(STORAGE_PREFIX, AUTO_BIND_KEY);
	}
	loop {
		sync(&keystore, &mut db);
		futures_timer::Delay::new(Duration::from_secs(60)).await;
	}
}

fn sync<S: OffchainStorage>(keystore: &PathBuf, db: &mut S) {
	let Ok(entries) = std::fs::read_dir(keystore) else { return };
	for entry in entries.flatten() {
		let name = entry.file_name().to_string_lossy().into_owned();
		let Some(public_hex) = name.strip_prefix(HIPS_PREFIX) else { continue };
		let Some(public) = hex::decode(public_hex).ok().and_then(|b| <[u8; 32]>::try_from(b).ok()) else {
			continue;
		};
		let account = AccountId32::from(public).to_ss58check();
		// A file keystore entry is the secret URI as a JSON string.
		let Some(suri) = std::fs::read_to_string(entry.path()).ok().and_then(|s| serde_json::from_str::<String>(&s).ok())
		else {
			log::warn!(target: "pq-keys", "{account}: keystore entry unreadable, no PQ key");
			continue;
		};
		match sr25519::Pair::from_string(&suri, None) {
			Ok(pair) if pair.public().0 == public => {},
			_ => {
				log::warn!(target: "pq-keys", "{account}: keystore entry doesn't match its file name, no PQ key");
				continue;
			},
		}
		let Ok(seed) = pq_seed_from_suri(&suri) else {
			log::warn!(target: "pq-keys", "{account}: can't derive a PQ key from the keystore entry");
			continue;
		};
		let entry = node_seed_entry(&seed, &public);
		if let Err(e) = write_wrap_key(keystore, &entry) {
			log::warn!(target: "pq-keys", "{account}: can't store the PQ wrapping key in the keystore: {e}");
			continue;
		}
		let key = seed_key(&public);
		if db.get(STORAGE_PREFIX, &key).as_deref() != Some(&entry.value[..]) {
			db.set(STORAGE_PREFIX, &key, &entry.value);
			log::info!(target: "pq-keys", "{account}: PQ key ready for offchain workers");
		}
	}
}

/// Adds the seed-wrapping key to the file keystore, the way `author_insertKey` stores a key:
/// file name hex(key type) ‖ hex(public key), content the secret URI as a JSON string.
fn write_wrap_key(keystore: &PathBuf, entry: &pallet_pq_keys::ocw::NodeSeedEntry) -> std::io::Result<()> {
	use std::io::Write;
	let name = format!("{}{}", hex::encode(WRAP_KEY_TYPE.0), hex::encode(entry.wrap_public.as_ref() as &[u8]));
	let path = keystore.join(name);
	if path.exists() {
		return Ok(());
	}
	let mut options = std::fs::OpenOptions::new();
	options.write(true).create_new(true);
	#[cfg(unix)]
	std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
	let mut file = options.open(&path)?;
	file.write_all(serde_json::to_string(&entry.wrap_suri).expect("a string serializes; qed").as_bytes())?;
	file.sync_all()
}
