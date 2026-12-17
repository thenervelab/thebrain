// This file is part of The Brain.
// Copyright (C) 2022-2024 The Nerve Lab
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.
//! Call filters for mainnet

use super::*;

pub struct MainnetCallFilter;
impl Contains<RuntimeCall> for MainnetCallFilter {
	fn contains(call: &RuntimeCall) -> bool {
		let is_core_call = matches!(call, RuntimeCall::System(_) | RuntimeCall::Timestamp(_));
		if is_core_call {
			// always allow core call
			return true;
		}

		let is_allowed_to_dispatch =
			<pallet_tx_pause::Pallet<Runtime> as Contains<RuntimeCall>>::contains(call);
		if !is_allowed_to_dispatch {
			// tx is paused and not allowed to dispatch.
			return false;
		}

		// After the classical freeze, an unbound account can't sign at all (not even to bind),
		// so a sudo key moved to one, or removed, could never sign again: Root would only be
		// reachable through governance.
		if pallet_pq_keys::ClassicalFrozen::<Runtime>::get() && !keeps_a_sudo_key_that_can_sign(call, 0) {
			return false;
		}

		true
	}
}

/// Calls nested in a call that the sudo key can sign, at most this deep.
const MAX_NESTING: u32 = 8;

/// False if `call` would leave the sudo key unable to sign under the freeze: `set_key` to an
/// unbound account, or `remove_key`. Root's inner calls skip the call filter, so this also
/// looks inside the wrappers the sudo key could put them in (sudo, utility, scheduler).
fn keeps_a_sudo_key_that_can_sign(call: &RuntimeCall, depth: u32) -> bool {
	if depth > MAX_NESTING {
		return false;
	}
	let inner = |c: &RuntimeCall| keeps_a_sudo_key_that_can_sign(c, depth + 1);
	match call {
		RuntimeCall::Sudo(pallet_sudo::Call::set_key { new }) =>
			<<Runtime as frame_system::Config>::Lookup as sp_runtime::traits::StaticLookup>::lookup(new.clone()).map_or(false, |a| PqKeys::is_bound(&a)),
		RuntimeCall::Sudo(pallet_sudo::Call::remove_key {}) => false,
		RuntimeCall::Sudo(pallet_sudo::Call::sudo { call }) |
		RuntimeCall::Sudo(pallet_sudo::Call::sudo_unchecked_weight { call, .. }) |
		RuntimeCall::Utility(pallet_utility::Call::as_derivative { call, .. }) |
		RuntimeCall::Utility(pallet_utility::Call::dispatch_as { call, .. }) |
		RuntimeCall::Utility(pallet_utility::Call::with_weight { call, .. }) |
		RuntimeCall::Scheduler(pallet_scheduler::Call::schedule { call, .. }) |
		RuntimeCall::Scheduler(pallet_scheduler::Call::schedule_named { call, .. }) |
		RuntimeCall::Scheduler(pallet_scheduler::Call::schedule_after { call, .. }) |
		RuntimeCall::Scheduler(pallet_scheduler::Call::schedule_named_after { call, .. }) => inner(call),
		RuntimeCall::Utility(pallet_utility::Call::batch { calls }) |
		RuntimeCall::Utility(pallet_utility::Call::batch_all { calls }) |
		RuntimeCall::Utility(pallet_utility::Call::force_batch { calls }) => calls.iter().all(inner),
		_ => true,
	}
}
