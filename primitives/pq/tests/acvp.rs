//! Test-vector gate for the post-quantum signature candidates.
//!
//! Runs NIST's ACVP signature-verification vectors (FIPS 204 / FIPS 205, "external" interface,
//! pure signing with a context string) through the exact crate versions we are evaluating. Every
//! vector must give the expected accept or reject, so a dependency bump that changes verification
//! fails CI. Vectors: `tests/vectors/*.json`, extracted from usnistgov/ACVP-Server (public domain);
//! each file records its source.

use serde_json::Value;

struct Case {
	id: u64,
	pk: Vec<u8>,
	msg: Vec<u8>,
	ctx: Vec<u8>,
	sig: Vec<u8>,
	expect: bool,
	reason: String,
}

fn load(file: &str) -> Vec<Case> {
	let path = format!("{}/tests/vectors/{file}", env!("CARGO_MANIFEST_DIR"));
	let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
	let hex = |t: &Value, k: &str| hex::decode(t[k].as_str().unwrap()).unwrap();
	let cases: Vec<Case> = v["tests"]
		.as_array()
		.unwrap()
		.iter()
		.map(|t| Case {
			id: t["tcId"].as_u64().unwrap(),
			pk: hex(t, "pk"),
			msg: hex(t, "message"),
			ctx: hex(t, "context"),
			sig: hex(t, "signature"),
			expect: t["testPassed"].as_bool().unwrap(),
			reason: t["reason"].as_str().unwrap().to_owned(),
		})
		.collect();
	// Guard against an empty or truncated file passing vacuously.
	assert!(cases.len() >= 10 && cases.iter().any(|c| c.expect) && cases.iter().any(|c| !c.expect));
	cases
}

/// Note: the crates' verify APIs take fixed-size arrays, so wrong-length keys and signatures
/// ("too short" / "too long" vectors) are rejected by the `try_from` in each harness before the
/// crate sees them. That matches how the runtime will have to call them; it does not test the
/// crates' own length handling.
fn run(file: &str, verify: impl Fn(&Case) -> bool) {
	let cases = load(file);
	let failures: Vec<String> = cases
		.iter()
		.filter(|c| verify(c) != c.expect)
		.map(|c| format!("tcId {}: expected {}, {}", c.id, c.expect, c.reason))
		.collect();
	assert!(failures.is_empty(), "{file}: {} of {} wrong:\n{}", failures.len(), cases.len(), failures.join("\n"));
}

#[test]
fn ml_dsa_65_fips204() {
	use fips204::ml_dsa_65::{PublicKey, PK_LEN, SIG_LEN};
	use fips204::traits::{SerDes, Verifier};
	run("ml-dsa-65-sigver.json", |c| {
		let (Ok(pk), Ok(sig)) =
			(<[u8; PK_LEN]>::try_from(c.pk.as_slice()), <[u8; SIG_LEN]>::try_from(c.sig.as_slice()))
		else {
			return false;
		};
		PublicKey::try_from_bytes(pk).map_or(false, |pk| pk.verify(&c.msg, &sig, &c.ctx))
	});
}

macro_rules! slh_test {
	($name:ident, $m:ident, $file:literal) => {
		#[test]
		fn $name() {
			use fips205::$m::{PublicKey, PK_LEN, SIG_LEN};
			use fips205::traits::{SerDes, Verifier};
			run($file, |c| {
				let (Ok(pk), Ok(sig)) = (
					<[u8; PK_LEN]>::try_from(c.pk.as_slice()),
					<[u8; SIG_LEN]>::try_from(c.sig.as_slice()),
				) else {
					return false;
				};
				PublicKey::try_from_bytes(pk).map_or(false, |pk| pk.verify(&c.msg, &sig, &c.ctx))
			});
		}
	};
}
slh_test!(slh_dsa_sha2_128s_fips205, slh_dsa_sha2_128s, "slh-dsa-sha2-128s-sigver.json");
slh_test!(slh_dsa_shake_128s_fips205, slh_dsa_shake_128s, "slh-dsa-shake-128s-sigver.json");
