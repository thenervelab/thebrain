//! Post-quantum migration primitives.
//!
//! # The F1 guard
//!
//! `MultiSignature::verify` treats a 32-byte `AccountId32` directly as an ed25519 or sr25519
//! public key. An account ID that is a hash (a post-quantum account, a multisig, a pure proxy)
//! but happens to decode as a curve point can therefore be signed for with a classical signature
//! by anyone who can solve the discrete log for that point, e.g. with a large quantum computer.
//!
//! An account ID is *classical-safe* only if it decodes neither as an Edwards point (what
//! `ed25519-zebra`, and so `sp_io::crypto::ed25519_verify`, accepts) nor as a Ristretto point
//! (what `schnorrkel`, and so `sp_io::crypto::sr25519_verify`, accepts). About 53% of random
//! 32-byte strings decode as one or the other, so a wallet or CLI that regenerates until the ID is
//! safe needs about 2.1 tries on average.
//!
//! The decoding must match the verify host functions exactly, including the permissive
//! (ZIP-215) handling of non-canonical encodings. The tests check this against the same crate
//! versions the node links.

#![cfg_attr(not(feature = "std"), no_std)]

use curve25519_dalek::{edwards::CompressedEdwardsY, ristretto::CompressedRistretto};

/// True if `id` decodes as an ed25519 (Edwards) public key.
pub fn decodes_as_ed25519(id: &[u8; 32]) -> bool {
	CompressedEdwardsY(*id).decompress().is_some()
}

/// True if `id` decodes as an sr25519 (Ristretto) public key.
pub fn decodes_as_sr25519(id: &[u8; 32]) -> bool {
	CompressedRistretto(*id).decompress().is_some()
}

/// True if a classical `MultiSignature` variant could ever verify against `id` as a public key.
pub fn decodes_as_classical_key(id: &[u8; 32]) -> bool {
	decodes_as_ed25519(id) || decodes_as_sr25519(id)
}

/// True if no ed25519 or sr25519 signature can ever verify against `id`.
///
/// Every post-quantum account ID, and every keyless account ID created by our tooling, must
/// satisfy this. (`ecdsa` is already safe: it compares a hash of the recovered key to the ID.)
pub fn is_classical_safe(id: &[u8; 32]) -> bool {
	!decodes_as_classical_key(id)
}

#[cfg(test)]
mod tests {
	use super::*;
	use rand::{rngs::StdRng, RngCore, SeedableRng};

	/// What the node's verify host functions accept as a public key.
	fn host_accepts_ed25519(id: &[u8; 32]) -> bool {
		ed25519_zebra::VerificationKey::try_from(&id[..]).is_ok()
	}
	fn host_accepts_sr25519(id: &[u8; 32]) -> bool {
		schnorrkel::PublicKey::from_bytes(&id[..]).is_ok()
	}

	#[test]
	fn guard_matches_node_crypto_on_random_ids() {
		let mut rng = StdRng::seed_from_u64(0x5150);
		let (mut ed, mut sr, mut either) = (0u32, 0u32, 0u32);
		const N: u32 = 50_000;
		for _ in 0..N {
			let mut id = [0u8; 32];
			rng.fill_bytes(&mut id);
			assert_eq!(decodes_as_ed25519(&id), host_accepts_ed25519(&id), "ed25519 {id:02x?}");
			assert_eq!(decodes_as_sr25519(&id), host_accepts_sr25519(&id), "sr25519 {id:02x?}");
			ed += decodes_as_ed25519(&id) as u32;
			sr += decodes_as_sr25519(&id) as u32;
			either += decodes_as_classical_key(&id) as u32;
		}
		// Expected rates: ed25519 ~50%, ristretto ~6.25%, either ~53%.
		let pct = |x: u32| x as f64 * 100.0 / N as f64;
		assert!((pct(ed) - 50.0).abs() < 1.5, "ed25519 rate {}", pct(ed));
		assert!((pct(sr) - 6.25).abs() < 1.0, "ristretto rate {}", pct(sr));
		assert!((pct(either) - 53.0).abs() < 1.5, "combined rate {}", pct(either));
	}

	#[test]
	fn guard_matches_node_crypto_on_edge_cases() {
		let mut cases: Vec<[u8; 32]> = vec![[0u8; 32], [0xffu8; 32]];
		// Identity point, and small-order / non-canonical encodings that ZIP-215 accepts.
		let mut identity = [0u8; 32];
		identity[0] = 1;
		cases.push(identity);
		let mut neg_identity = identity;
		neg_identity[31] |= 0x80;
		cases.push(neg_identity);
		// y = p (non-canonical zero) and y = p + 1 (non-canonical identity).
		let p_le: [u8; 32] = {
			let mut b = [0xffu8; 32];
			b[0] = 0xed;
			b[31] = 0x7f;
			b
		};
		cases.push(p_le);
		let mut p1 = p_le;
		p1[0] = 0xee;
		cases.push(p1);
		// Real public keys.
		let ed = ed25519_zebra::SigningKey::new(rand::thread_rng());
		cases.push(<[u8; 32]>::from(ed25519_zebra::VerificationKey::from(&ed)));
		cases.push(schnorrkel::Keypair::generate().public.to_bytes());
		for id in cases {
			assert_eq!(decodes_as_ed25519(&id), host_accepts_ed25519(&id), "ed25519 {id:02x?}");
			assert_eq!(decodes_as_sr25519(&id), host_accepts_sr25519(&id), "sr25519 {id:02x?}");
		}
	}

	#[test]
	fn real_keys_are_never_safe() {
		for _ in 0..100 {
			let ed = ed25519_zebra::SigningKey::new(rand::thread_rng());
			let ed_pk = <[u8; 32]>::from(ed25519_zebra::VerificationKey::from(&ed));
			assert!(!is_classical_safe(&ed_pk));
			assert!(!is_classical_safe(&schnorrkel::Keypair::generate().public.to_bytes()));
		}
	}

	#[test]
	fn pallet_accounts() {
		let pallet = |id: &[u8; 8]| {
			let mut a = [0u8; 32];
			a[..4].copy_from_slice(b"modl");
			a[4..12].copy_from_slice(id);
			a
		};
		// Exposed today (and covered by CheckSender's `modl` rule).
		for id in [b"py/arion", b"register", b"ranking1", b"ranking2", b"ranking3"] {
			assert!(decodes_as_ed25519(&pallet(id)), "{}", String::from_utf8_lossy(id));
		}
		for id in [b"py/trsry", b"mrktplce", b"stk/rpot", b"hipocamp", b"Alpha123", b"py/nopls"] {
			assert!(!decodes_as_ed25519(&pallet(id)), "{}", String::from_utf8_lossy(id));
		}
		// No `modl...` account is ever a Ristretto point: 0x6d has its low bit set, which
		// Ristretto decoding rejects as a negative field element.
		let mut rng = StdRng::seed_from_u64(7);
		for _ in 0..1000 {
			let mut a = [0u8; 32];
			rng.fill_bytes(&mut a);
			a[..4].copy_from_slice(b"modl");
			assert!(!decodes_as_sr25519(&a));
		}
	}

	#[test]
	fn regenerating_finds_a_safe_id_quickly() {
		let mut rng = StdRng::seed_from_u64(42);
		let mut total = 0u32;
		const RUNS: u32 = 2_000;
		for _ in 0..RUNS {
			let mut tries = 0;
			loop {
				tries += 1;
				let mut id = [0u8; 32];
				rng.fill_bytes(&mut id);
				if is_classical_safe(&id) {
					break;
				}
			}
			total += tries;
		}
		let avg = total as f64 / RUNS as f64;
		assert!((1.9..2.4).contains(&avg), "average tries {avg}");
	}
}
