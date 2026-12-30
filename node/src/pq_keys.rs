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
//!
//! A `hips` key inserted as a raw hex seed has no mnemonic to derive from (WALLET-SPEC v2), so
//! the node makes a random PQ seed for it once and keeps it in the keystore folder (type `hpqr`),
//! where it is backed up with the keystore. The node never deletes it.
//!
//! With a keystore password (`--password`/`--password-filename`), the keystore derives each key
//! from its secret URI with that password, and so does this: the PQ key is the one a wallet
//! derives from `<secret URI>///<password>`.
//!
//! With `--pq-auto-bind`, it also authorizes the offchain worker to bind each account: it writes
//! the account's sr25519 signature over the PQ public key (`pallet_pq_keys::ocw::auto_bind_key`).
//! Without the flag it removes those authorizations.

use pallet_pq_keys::ocw::{
	auto_bind_key, auto_bind_message, node_seed_entry, pq_seed_from_suri, public_from_seed, seed_key,
	LEGACY_AUTO_BIND_KEY, WRAP_KEY_TYPE,
};
use sp_core::{
	crypto::{AccountId32, ExposeSecret, SecretString, Ss58Codec},
	offchain::{OffchainStorage, STORAGE_PREFIX},
	sr25519, Pair,
};
use std::{collections::BTreeSet, path::PathBuf, time::Duration};

/// File-name prefix of `hips` keys in a file keystore: hex(key type) followed by hex(public key).
const HIPS_PREFIX: &str = "68697073";

/// Syncs once right away, so offchain workers started after this see the current seeds and
/// auto-bind authorizations (and none left over from a run with `--pq-auto-bind`), then returns
/// the task that rescans every minute.
pub fn start<S: OffchainStorage + 'static>(
	keystore: PathBuf,
	password: Option<SecretString>,
	mut db: S,
	auto_bind: bool,
) -> impl std::future::Future<Output = ()> + Send
where
	S: Send,
{
	db.remove(STORAGE_PREFIX, LEGACY_AUTO_BIND_KEY);
	if auto_bind {
		log::info!(target: "pq-keys", "PQ auto-bind is on: unbound keystore accounts will bind their PQ key");
	}
	let pw = password.as_ref().map(|p| p.expose_secret().to_string());
	let mut accounts = sync(&keystore, pw.as_deref(), &mut db, auto_bind, &BTreeSet::new());
	async move {
		loop {
			futures_timer::Delay::new(Duration::from_secs(60)).await;
			accounts = sync(&keystore, pw.as_deref(), &mut db, auto_bind, &accounts);
		}
	}
}

/// The secret URI the keystore actually derives the key from: with a keystore password, that
/// password replaces any in the URI (`Pair::from_string(suri, password)`).
fn effective_suri(suri: &str, password: Option<&str>) -> String {
	match password {
		None => suri.to_string(),
		Some(p) => format!("{}///{p}", suri.split("///").next().unwrap_or(suri)),
	}
}

/// Writes the seed (and auto-bind authorization) of each `hips` account in the keystore, and
/// drops what's left of accounts in `previous` that are gone, and `hipq` keys nothing uses.
/// An account whose keystore file is there but couldn't be read or used on this pass counts as
/// present: its seed stays, and no `hipq` key is removed this pass, so a transient read failure
/// doesn't stop its offchain workers signing. Returns the accounts still present.
fn sync<S: OffchainStorage>(
	keystore: &PathBuf,
	password: Option<&str>,
	db: &mut S,
	auto_bind: bool,
	previous: &BTreeSet<[u8; 32]>,
) -> BTreeSet<[u8; 32]> {
	let mut accounts = BTreeSet::new();
	let mut wrap_keys = BTreeSet::new();
	// Accounts whose file is there but failed this pass: kept as they were.
	let mut failed = BTreeSet::new();
	let Ok(entries) = std::fs::read_dir(keystore) else { return previous.clone() };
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
			failed.insert(public);
			continue;
		};
		let suri = effective_suri(&suri, password);
		let pair = match sr25519::Pair::from_string(&suri, None) {
			Ok(pair) if pair.public().0 == public => pair,
			_ => {
				log::warn!(target: "pq-keys", "{account}: keystore entry doesn't match its file name, no PQ key");
				failed.insert(public);
				continue;
			},
		};
		let seed = match pq_seed_from_suri(&suri) {
			Ok(seed) => seed,
			Err(_) if is_raw_seed(&suri) => match random_seed(keystore, &public) {
				Ok(seed) => seed,
				Err(e) => {
					log::warn!(target: "pq-keys", "{account}: can't read or store its random PQ seed: {e}");
					failed.insert(public);
					continue;
				},
			},
			Err(_) => {
				log::warn!(target: "pq-keys", "{account}: can't derive a PQ key from the keystore entry");
				failed.insert(public);
				continue;
			},
		};
		let entry = node_seed_entry(&seed, &public);
		if let Err(e) = write_wrap_key(keystore, &entry) {
			log::warn!(target: "pq-keys", "{account}: can't store the PQ wrapping key in the keystore: {e}");
			failed.insert(public);
			continue;
		}
		wrap_keys.insert(wrap_key_file(&entry));
		accounts.insert(public);
		let key = seed_key(&public);
		if db.get(STORAGE_PREFIX, &key).as_deref() != Some(&entry.value[..]) {
			db.set(STORAGE_PREFIX, &key, &entry.value);
			log::info!(target: "pq-keys", "{account}: PQ key ready for offchain workers");
		}
		let auth_key = auto_bind_key(&public);
		if auto_bind {
			let auth = pair.sign(&auto_bind_message(&public, &public_from_seed(&seed)));
			db.set(STORAGE_PREFIX, &auth_key, &auth.0);
		} else {
			db.remove(STORAGE_PREFIX, &auth_key);
		}
	}
	// Failed accounts that were there before stay, with whatever they had.
	accounts.extend(failed.iter().filter(|a| previous.contains(*a)).copied());
	for gone in previous.difference(&accounts) {
		db.remove(STORAGE_PREFIX, &seed_key(gone));
		db.remove(STORAGE_PREFIX, &auto_bind_key(gone));
		log::info!(target: "pq-keys", "{}: no longer in the keystore, PQ key removed", AccountId32::from(*gone).to_ss58check());
	}
	if failed.is_empty() {
		remove_unused_wrap_keys(keystore, &wrap_keys);
	}
	accounts
}

/// File name of a seed-wrapping key in the file keystore: hex(key type) ‖ hex(public key).
fn wrap_key_file(entry: &pallet_pq_keys::ocw::NodeSeedEntry) -> String {
	format!("{}{}", hex::encode(WRAP_KEY_TYPE.0), hex::encode(entry.wrap_public.as_ref() as &[u8]))
}

/// Removes `hipq` keys (only ever written by this) that no keystore account uses any more.
fn remove_unused_wrap_keys(keystore: &PathBuf, used: &BTreeSet<String>) {
	let prefix = hex::encode(WRAP_KEY_TYPE.0);
	let Ok(entries) = std::fs::read_dir(keystore) else { return };
	for entry in entries.flatten() {
		let name = entry.file_name().to_string_lossy().into_owned();
		if name.starts_with(&prefix) && !used.contains(&name) {
			let _ = std::fs::remove_file(entry.path());
		}
	}
}

/// Adds the seed-wrapping key to the file keystore, the way `author_insertKey` stores a key:
/// file name hex(key type) ‖ hex(public key), content the secret URI as a JSON string.
fn write_wrap_key(keystore: &PathBuf, entry: &pallet_pq_keys::ocw::NodeSeedEntry) -> std::io::Result<()> {
	let name = wrap_key_file(entry);
	let content = serde_json::to_string(&entry.wrap_suri).expect("a string serializes; qed");
	if std::fs::read_to_string(keystore.join(&name)).map_or(false, |c| c == content) {
		return Ok(());
	}
	write_keystore_file(keystore, &name, &content)
}

/// Key type of a random PQ seed the node made for a `hips` account whose keystore entry is a raw
/// hex seed. File: hex(type) ‖ hex(account), content the seed as a JSON hex string.
const RANDOM_SEED_TYPE: [u8; 4] = *b"hpqr";

/// Whether a secret URI's phrase is a raw hex seed (no mnemonic).
fn is_raw_seed(suri: &str) -> bool {
	suri.split("//").next().map_or(false, |phrase| phrase.starts_with("0x"))
}

/// The random PQ seed for `account`: the stored one, or a new one, stored. A file that's there
/// but unreadable is an error, never replaced: replacing it would silently change the key.
fn random_seed(keystore: &PathBuf, account: &[u8; 32]) -> std::io::Result<[u8; 32]> {
	use std::io::{Error, ErrorKind};
	let name = format!("{}{}", hex::encode(RANDOM_SEED_TYPE), hex::encode(account));
	match std::fs::read_to_string(keystore.join(&name)) {
		Ok(content) => serde_json::from_str::<String>(&content)
			.ok()
			.and_then(|s| hex::decode(s.trim_start_matches("0x")).ok())
			.and_then(|b| <[u8; 32]>::try_from(b).ok())
			.ok_or_else(|| Error::new(ErrorKind::InvalidData, format!("{name} is not a 32-byte hex seed"))),
		Err(e) if e.kind() == ErrorKind::NotFound => {
			let seed: [u8; 32] = rand::random();
			let content = serde_json::to_string(&format!("0x{}", hex::encode(seed))).expect("a string serializes; qed");
			write_keystore_file(keystore, &name, &content)?;
			log::info!(
				target: "pq-keys",
				"{}: raw hex keystore seed, so a random PQ key was made and stored as {name}: back up the keystore",
				AccountId32::from(*account).to_ss58check()
			);
			Ok(seed)
		},
		Err(e) => Err(e),
	}
}

/// Writes a keystore-style file whole: to a temporary file first (a dot name, so the keystore
/// ignores it), then renamed, so a crash can't leave a truncated key behind. Owner-only.
fn write_keystore_file(keystore: &PathBuf, name: &str, content: &str) -> std::io::Result<()> {
	use std::io::Write;
	let path = keystore.join(name);
	let tmp = keystore.join(format!(".{name}.tmp"));
	let mut options = std::fs::OpenOptions::new();
	options.write(true).create(true).truncate(true);
	#[cfg(unix)]
	std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
	let mut file = options.open(&tmp)?;
	file.write_all(content.as_bytes())?;
	file.sync_all()?;
	std::fs::rename(&tmp, &path)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_keystore_password_replaces_the_uris() {
		assert_eq!(effective_suri("//Alice", None), "//Alice");
		assert_eq!(effective_suri("//Alice", Some("pw")), "//Alice///pw");
		assert_eq!(effective_suri("//Alice///old", Some("pw")), "//Alice///pw");
		// The same key the keystore derives.
		let keystore = sr25519::Pair::from_string("//Alice", Some("pw")).unwrap();
		let ours = sr25519::Pair::from_string(&effective_suri("//Alice", Some("pw")), None).unwrap();
		assert_eq!(keystore.public(), ours.public());
	}

	#[test]
	fn a_keystore_entry_that_fails_one_pass_keeps_its_seed() {
		use sp_core::offchain::storage::InMemOffchainStorage;
		let dir = std::env::temp_dir().join(format!("pq-keys-sync-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap();
		let public = sr25519::Pair::from_string("//Alice", None).unwrap().public().0;
		let file = dir.join(format!("{HIPS_PREFIX}{}", hex::encode(public)));
		std::fs::write(&file, "\"//Alice\"").unwrap();
		let hipq = |dir: &PathBuf| {
			std::fs::read_dir(dir)
				.unwrap()
				.flatten()
				.filter(|e| e.file_name().to_string_lossy().starts_with(&hex::encode(WRAP_KEY_TYPE.0)))
				.count()
		};
		let mut db = InMemOffchainStorage::default();

		let first = sync(&dir, None, &mut db, false, &BTreeSet::new());
		assert!(first.contains(&public));
		let seed = db.get(STORAGE_PREFIX, &seed_key(&public)).expect("seed written");
		assert_eq!(hipq(&dir), 1);

		// Unreadable for one pass: the seed and the wrapping key stay.
		std::fs::write(&file, "not json").unwrap();
		let second = sync(&dir, None, &mut db, false, &first);
		assert!(second.contains(&public));
		assert_eq!(db.get(STORAGE_PREFIX, &seed_key(&public)), Some(seed));
		assert_eq!(hipq(&dir), 1);

		// Gone from the keystore: both are removed.
		std::fs::remove_file(&file).unwrap();
		let third = sync(&dir, None, &mut db, false, &second);
		assert!(third.is_empty());
		assert_eq!(db.get(STORAGE_PREFIX, &seed_key(&public)), None);
		assert_eq!(hipq(&dir), 0);
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn a_raw_hex_seed_gets_a_random_pq_key_that_is_kept() {
		use sp_core::offchain::storage::InMemOffchainStorage;
		let dir = std::env::temp_dir().join(format!("pq-keys-raw-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap();
		let suri = format!("0x{}", "11".repeat(32));
		let public = sr25519::Pair::from_string(&suri, None).unwrap().public().0;
		let file = dir.join(format!("{HIPS_PREFIX}{}", hex::encode(public)));
		std::fs::write(&file, serde_json::to_string(&suri).unwrap()).unwrap();
		let random_file = dir.join(format!("{}{}", hex::encode(RANDOM_SEED_TYPE), hex::encode(public)));
		let mut db = InMemOffchainStorage::default();

		let first = sync(&dir, None, &mut db, false, &BTreeSet::new());
		assert!(first.contains(&public));
		let stored = db.get(STORAGE_PREFIX, &seed_key(&public)).expect("seed written");
		let random = std::fs::read_to_string(&random_file).expect("random seed stored");

		// The same key on every pass.
		let second = sync(&dir, None, &mut db, false, &first);
		assert!(second.contains(&public));
		assert_eq!(db.get(STORAGE_PREFIX, &seed_key(&public)), Some(stored));
		assert_eq!(std::fs::read_to_string(&random_file).unwrap(), random);

		// A damaged random seed is never replaced: the account is kept as it was.
		std::fs::write(&random_file, "garbage").unwrap();
		let third = sync(&dir, None, &mut db, false, &second);
		assert!(third.contains(&public));
		assert_eq!(std::fs::read_to_string(&random_file).unwrap(), "garbage");
		std::fs::write(&random_file, &random).unwrap();

		// The hips key is removed: its seed entry goes, the random seed file stays.
		std::fs::remove_file(&file).unwrap();
		assert!(sync(&dir, None, &mut db, false, &third).is_empty());
		assert!(random_file.exists());
		let _ = std::fs::remove_dir_all(&dir);
	}
}
