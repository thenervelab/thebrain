//! NIST ACVP signature-verification vectors for ML-DSA-65 (FIPS 204, "external" interface, pure
//! signing with a context string), run through the runtime's own [`verify_ml_dsa_65`]. Every vector
//! must give the expected accept or reject, so a `fips204` bump that changes verification fails
//! CI. Vectors: `tests/vectors/ml-dsa-65-sigver.json`, extracted from usnistgov/ACVP-Server
//! (public domain); the file records its source. Moved here from the Phase 0 spike (#93).
//!
//! Wrong-length keys and signatures ("too short" / "too long" vectors) are rejected by
//! `verify_ml_dsa_65`'s length check before `fips204` sees them, which is how the runtime calls it.

use pallet_pq_keys::verify_ml_dsa_65;
use serde_json::Value;

#[test]
fn ml_dsa_65_acvp_sigver_vectors() {
	let path = format!("{}/tests/vectors/ml-dsa-65-sigver.json", env!("CARGO_MANIFEST_DIR"));
	let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
	let hex = |t: &Value, k: &str| hex::decode(t[k].as_str().unwrap()).unwrap();
	let tests = v["tests"].as_array().unwrap();
	let expected = |t: &Value| t["testPassed"].as_bool().unwrap();
	// Guard against an empty or truncated file passing vacuously.
	assert!(tests.len() >= 10 && tests.iter().any(expected) && !tests.iter().all(expected));

	let failures: Vec<String> = tests
		.iter()
		.filter(|t| {
			verify_ml_dsa_65(&hex(t, "pk"), &hex(t, "signature"), &hex(t, "message"), &hex(t, "context"))
				!= expected(t)
		})
		.map(|t| format!("tcId {}: expected {}, {}", t["tcId"], expected(t), t["reason"]))
		.collect();
	assert!(failures.is_empty(), "{} of {} wrong:\n{}", failures.len(), tests.len(), failures.join("\n"));
}
