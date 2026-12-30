//! Seals keyless accounts (see `pallet_pq_keys::Sealed`) as they're first used:
//! - multisig and `as_derivative` accounts a signed extrinsic acts through (also inside
//!   `utility` batches and `proxy` calls), from [`crate::CheckSender`];
//! - the account an EVM address maps to, on its first Ethereum transaction.
//!
//! Pure proxies are sealed when `create_pure` makes them (`pq_signature::PqDelegateRule`). Older
//! keyless accounts not used since are sealed by root with `PqKeys::seal_accounts`.
//!
//! Sealing an account nobody holds a key for changes nothing for its users: it was never meant
//! to sign. A signer can only make this find accounts derived from accounts it names (hashes),
//! so it can't seal an account that has a key.

use crate::{AccountId, Runtime, RuntimeCall};
use frame_support::weights::Weight;
use sp_runtime::traits::StaticLookup;
use sp_std::vec::Vec;

/// Most accounts one extrinsic looks up and seals; the rest wait for a later use (or root).
/// Each is one read and at most one write, outside the call's own weight.
pub const MAX_SEALS_PER_EXTRINSIC: usize = 4;
/// How deep into nested calls to look.
const MAX_DEPTH: u32 = 4;

/// Seals the keyless accounts `call`, signed by `who`, acts through. Returns the weight used.
pub fn seal_keyless_in(who: &AccountId, call: &RuntimeCall) -> Weight {
	let mut found = Vec::new();
	collect(who, call, 0, &mut found);
	seal_all(&found)
}

/// Seals the account the EVM address `source` maps to. Returns the weight used.
pub fn seal_evm_mapped(source: &sp_core::H160) -> Weight {
	use pallet_evm::AddressMapping;
	seal_all(&[<Runtime as pallet_evm::Config>::AddressMapping::into_account_id(*source)])
}

fn seal_all(accounts: &[AccountId]) -> Weight {
	let mut writes = 0u64;
	for who in accounts {
		if pallet_pq_keys::Pallet::<Runtime>::seal(who) {
			writes += 1;
		}
	}
	<Runtime as frame_system::Config>::DbWeight::get().reads_writes(accounts.len() as u64, writes)
}

fn push(out: &mut Vec<AccountId>, who: AccountId) -> bool {
	if out.len() >= MAX_SEALS_PER_EXTRINSIC {
		return false;
	}
	if !out.contains(&who) {
		out.push(who);
	}
	true
}

/// The multisig account `pallet_multisig` uses for `who` and `others` (sorted, `who` inserted).
fn multi_account(who: &AccountId, others: &[AccountId], threshold: u16) -> AccountId {
	let mut all = others.to_vec();
	if let Err(at) = all.binary_search(who) {
		all.insert(at, who.clone());
	}
	pallet_multisig::Pallet::<Runtime>::multi_account_id(&all, threshold)
}

fn collect(who: &AccountId, call: &RuntimeCall, depth: u32, out: &mut Vec<AccountId>) {
	if depth > MAX_DEPTH || out.len() >= MAX_SEALS_PER_EXTRINSIC {
		return;
	}
	match call {
		RuntimeCall::Multisig(c) => match c {
			pallet_multisig::Call::as_multi_threshold_1 { other_signatories, call } => {
				let multi = multi_account(who, other_signatories, 1);
				if push(out, multi.clone()) {
					collect(&multi, call, depth + 1, out);
				}
			},
			pallet_multisig::Call::as_multi { threshold, other_signatories, call, .. } => {
				let multi = multi_account(who, other_signatories, *threshold);
				if push(out, multi.clone()) {
					collect(&multi, call, depth + 1, out);
				}
			},
			pallet_multisig::Call::approve_as_multi { threshold, other_signatories, .. } |
			pallet_multisig::Call::cancel_as_multi { threshold, other_signatories, .. } => {
				push(out, multi_account(who, other_signatories, *threshold));
			},
			_ => {},
		},
		RuntimeCall::Utility(c) => match c {
			pallet_utility::Call::batch { calls } |
			pallet_utility::Call::batch_all { calls } |
			pallet_utility::Call::force_batch { calls } =>
				for c in calls {
					collect(who, c, depth + 1, out);
				},
			pallet_utility::Call::as_derivative { index, call } => {
				let derived = pallet_utility::Pallet::<Runtime>::derivative_account_id(who.clone(), *index);
				if push(out, derived.clone()) {
					collect(&derived, call, depth + 1, out);
				}
			},
			_ => {},
		},
		RuntimeCall::Proxy(c) => match c {
			pallet_proxy::Call::proxy { real, call, .. } |
			pallet_proxy::Call::proxy_announced { real, call, .. } => {
				if let Ok(real) = <Runtime as frame_system::Config>::Lookup::lookup(real.clone()) {
					collect(&real, call, depth + 1, out);
				}
			},
			_ => {},
		},
		_ => {},
	}
}

impl crate::signed_extensions::SealKeyless<AccountId, RuntimeCall> for Runtime {
	fn seal_keyless(who: &AccountId, call: &RuntimeCall) -> Weight {
		seal_keyless_in(who, call)
	}
}
