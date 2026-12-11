//! CI gate: the F1 guard is only correct if it decodes exactly like the node's verify host
//! functions. These tests fail if the crypto crates the node links change version, or if the
//! node opts into the alternative dalek ed25519 path.

use std::{fs, path::Path};

fn workspace_root() -> &'static Path {
	Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
}

struct Package {
	name: String,
	version: String,
	source: String,
	deps: Vec<String>,
}

/// Minimal Cargo.lock reader: one entry per `[[package]]` with its name, version, source and
/// dependency specs (`name`, `name version` or `name version (source)`).
fn packages() -> Vec<Package> {
	let lock = fs::read_to_string(workspace_root().join("Cargo.lock")).unwrap().replace("\r\n", "\n");
	lock.split("[[package]]")
		.skip(1)
		.map(|block| {
			let field = |key: &str| {
				block
					.lines()
					.find_map(|l| l.strip_prefix(&format!("{key} = \"")))
					.map(|v| v.trim_end_matches('"').to_string())
					.unwrap_or_default()
			};
			let deps = block
				.split_once("dependencies = [")
				.map(|(_, rest)| {
					rest[..rest.find(']').unwrap()]
						.lines()
						.map(|l| l.trim().trim_end_matches(',').trim_matches('"').to_string())
						.filter(|l| !l.is_empty())
						.collect()
				})
				.unwrap_or_default();
			Package { name: field("name"), version: field("version"), source: field("source"), deps }
		})
		.collect()
}

/// The version of `dep` that `pkg` actually links. Cargo.lock writes a bare name when only one
/// version of the dependency is in the lock, and `name version` when several are.
fn resolved(all: &[Package], pkg: &Package, dep: &str) -> String {
	let spec = pkg
		.deps
		.iter()
		.find(|d| d.split(' ').next() == Some(dep))
		.unwrap_or_else(|| panic!("{} {} does not depend on {dep}", pkg.name, pkg.version));
	match spec.split(' ').nth(1) {
		Some(v) => v.to_string(),
		None => {
			let versions: Vec<_> = all.iter().filter(|p| p.name == dep).map(|p| &p.version).collect();
			assert_eq!(versions.len(), 1, "bare spec for {dep} but several versions locked");
			versions[0].clone()
		},
	}
}

fn find<'a>(all: &'a [Package], name: &str, version: &str) -> &'a Package {
	all.iter()
		.find(|p| p.name == name && p.version == version)
		.unwrap_or_else(|| panic!("{name} {version} not in Cargo.lock"))
}

#[test]
fn node_crypto_versions_are_pinned() {
	let all = packages();
	// The node's verify host functions come from polkadot-sdk's sp-core.
	let sp_core: Vec<_> = all
		.iter()
		.filter(|p| p.name == "sp-core" && p.source.contains("polkadot-sdk"))
		.collect();
	assert!(!sp_core.is_empty(), "no polkadot-sdk sp-core in Cargo.lock");
	// If one of these fails, re-run the guard tests against the new version before updating.
	for core in sp_core {
		assert_eq!(resolved(&all, core, "ed25519-zebra"), "4.0.3", "sp-core {}", core.version);
		assert_eq!(resolved(&all, core, "schnorrkel"), "0.11.4", "sp-core {}", core.version);
	}
	for (name, version) in [("ed25519-zebra", "4.0.3"), ("schnorrkel", "0.11.4")] {
		let pkg = find(&all, name, version);
		assert_eq!(resolved(&all, pkg, "curve25519-dalek"), "4.1.3", "{name} {version}");
	}
}

#[test]
fn node_does_not_register_use_dalek_ext() {
	fn scan(dir: &Path) {
		for entry in fs::read_dir(dir).unwrap() {
			let path = entry.unwrap().path();
			let name = path.file_name().unwrap().to_string_lossy();
			if path.is_dir() {
				// Skip build output and VCS data, plus this crate and the spikes, which only
				// mention the extension in docs.
				if !["target", ".git", "pq", "spikes", "node_modules"].contains(&name.as_ref()) {
					scan(&path);
				}
			} else if path.extension().map_or(false, |e| e == "rs") {
				let src = fs::read_to_string(&path).unwrap();
				let registered = src
					.lines()
					.map(str::trim_start)
					.filter(|l| !l.starts_with("//"))
					.any(|l| l.contains("UseDalekExt"));
				assert!(!registered, "{} registers UseDalekExt", path.display());
			}
		}
	}
	// The whole workspace, not only `node/`: any crate could build the service.
	scan(workspace_root());
}
