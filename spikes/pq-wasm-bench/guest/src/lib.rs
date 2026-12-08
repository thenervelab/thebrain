//! Wasm guest: ML-DSA-65 and ed25519 verification, timed by the runner.
//! Each `prepare_*` builds a key and a valid signature; each `bench_*(n)` verifies it n times
//! and returns how many verified (so the work can't be optimised away).
#![no_std]
#![allow(static_mut_refs)]

use rand_chacha::ChaCha20Rng;
use rand_core::SeedableRng;

// Minimal bump allocator: the real runtime gets its allocator from the host; nothing here is
// freed, and the guest is short-lived.
struct Bump;
static mut HEAP: [u8; 1 << 20] = [0; 1 << 20];
static mut NEXT: usize = 0;
unsafe impl core::alloc::GlobalAlloc for Bump {
	unsafe fn alloc(&self, l: core::alloc::Layout) -> *mut u8 {
		let start = (NEXT + l.align() - 1) & !(l.align() - 1);
		if start + l.size() > HEAP.len() {
			return core::ptr::null_mut();
		}
		NEXT = start + l.size();
		core::ptr::addr_of_mut!(HEAP).cast::<u8>().add(start)
	}
	unsafe fn dealloc(&self, _: *mut u8, _: core::alloc::Layout) {}
}
#[global_allocator]
static A: Bump = Bump;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
	core::arch::wasm32::unreachable()
}

const MSG: &[u8] = b"hippius pq spike: a typical signed extrinsic payload of modest length....";
const CTX: &[u8] = b"hippius-mainnet";

// ---- fips204 ----
use fips204::ml_dsa_65;
use fips204::traits::{Signer as _, Verifier as _};
static mut F_PK: Option<ml_dsa_65::PublicKey> = None;
static mut F_SIG: [u8; ml_dsa_65::SIG_LEN] = [0; ml_dsa_65::SIG_LEN];

#[no_mangle]
pub extern "C" fn prepare_fips204() -> u32 {
	let mut rng = ChaCha20Rng::seed_from_u64(1);
	let (pk, sk) = ml_dsa_65::try_keygen_with_rng(&mut rng).unwrap();
	let sig = sk.try_sign_with_rng(&mut rng, MSG, CTX).unwrap();
	unsafe {
		F_PK = Some(pk);
		F_SIG = sig;
	}
	1
}

#[no_mangle]
pub extern "C" fn bench_fips204(n: u32) -> u32 {
	let pk = unsafe { F_PK.as_ref().unwrap() };
	let sig = unsafe { &F_SIG };
	(0..n).filter(|_| pk.verify(MSG, sig, CTX)).count() as u32
}

// ---- RustCrypto ml-dsa ----
use ml_dsa::{ExpandedSigningKey, MlDsa65, Signature, VerifyingKey};
static mut R_VK: Option<VerifyingKey<MlDsa65>> = None;
static mut R_SIG: Option<Signature<MlDsa65>> = None;

#[no_mangle]
pub extern "C" fn prepare_mldsa() -> u32 {
	let seed = ml_dsa::Seed::from([7u8; 32]);
	let esk = ExpandedSigningKey::<MlDsa65>::from_seed(&seed);
	let sig = esk.sign_deterministic(MSG, CTX).unwrap();
	unsafe {
		R_VK = Some(esk.verifying_key());
		R_SIG = Some(sig);
	}
	1
}

#[no_mangle]
pub extern "C" fn bench_mldsa(n: u32) -> u32 {
	let vk = unsafe { R_VK.as_ref().unwrap() };
	let sig = unsafe { R_SIG.as_ref().unwrap() };
	(0..n).filter(|_| vk.verify_with_context(MSG, CTX, sig)).count() as u32
}

// ---- ed25519 baseline (the node's ed25519-zebra) ----
static mut E_VK: Option<ed25519_zebra::VerificationKey> = None;
static mut E_SIG: Option<ed25519_zebra::Signature> = None;

#[no_mangle]
pub extern "C" fn prepare_ed25519() -> u32 {
	let sk = ed25519_zebra::SigningKey::from([9u8; 32]);
	unsafe {
		E_VK = Some(ed25519_zebra::VerificationKey::from(&sk));
		E_SIG = Some(sk.sign(MSG));
	}
	1
}

#[no_mangle]
pub extern "C" fn bench_ed25519(n: u32) -> u32 {
	let vk = unsafe { E_VK.as_ref().unwrap() };
	let sig = unsafe { E_SIG.as_ref().unwrap() };
	(0..n).filter(|_| vk.verify(sig, MSG).is_ok()).count() as u32
}
