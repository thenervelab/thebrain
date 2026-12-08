//! CI gate: the F1 guard is only correct if it decodes exactly like the node's verify host
//! functions. These tests fail if the crypto crates the node links change version, or if the
//! node opts into the alternative dalek ed25519 path.

use std::{fs, path::Path};

fn workspace_root() -> &'static Path {
	Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
}

fn locked_versions(lock: &str, name: &str) -> Vec<String> {
	let needle = format!("name = \"{name}\"\nversion = \"");
	lock.match_indices(&needle)
		.map(|(i, _)| {
			let rest = &lock[i + needle.len()..];
			rest[..rest.find('"').unwrap()].to_string()
		})
		.collect()
}

#[test]
fn node_crypto_versions_are_pinned() {
	let lock = fs::read_to_string(workspace_root().join("Cargo.lock")).unwrap();
	// If one of these fails, re-run the guard tests against the new version before updating.
	assert!(locked_versions(&lock, "ed25519-zebra").contains(&"4.0.3".to_string()));
	assert_eq!(locked_versions(&lock, "schnorrkel"), vec!["0.11.4"]);
	assert!(locked_versions(&lock, "curve25519-dalek").contains(&"4.1.3".to_string()));
}

#[test]
fn node_does_not_register_use_dalek_ext() {
	fn scan(dir: &Path) {
		for entry in fs::read_dir(dir).unwrap() {
			let path = entry.unwrap().path();
			if path.is_dir() {
				scan(&path);
			} else if path.extension().map_or(false, |e| e == "rs") {
				let src = fs::read_to_string(&path).unwrap();
				assert!(!src.contains("UseDalekExt"), "{} registers UseDalekExt", path.display());
			}
		}
	}
	scan(&workspace_root().join("node"));
}
