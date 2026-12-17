//! Registration rework: consenting owner swaps, trusted-only deregistration reports cleared after
//! consensus, and degraded nodes leaving `OwnerToNode`.

use super::*;
use frame_support::{
	assert_noop, assert_ok,
	dispatch::{GetDispatchInfo, Pays},
	traits::Hooks,
};
use pallet_registration::{
	ColdkeyNodeInfoLite, ColdkeyNodeRegistrationV2, Error, NodeType, OwnerToNode, PendingOwnerSwap, Status,
	TemporaryDeregistrationReports,
};
use sp_core::crypto::Ss58Codec;
use sp_runtime::{traits::Dispatchable, DispatchResult};

fn acc(b: u8) -> AccountId {
	AccountId::from([b; 32])
}

fn trusted(i: usize) -> AccountId {
	AccountId::from_ss58check(pallet_utils::TRUSTED_VALIDATORS[i]).unwrap()
}

fn ext() -> sp_io::TestExternalities {
	let mut ext = sp_io::TestExternalities::default();
	ext.execute_with(|| System::set_block_number(1));
	ext
}

/// Writes a registered node for `owner` straight into storage.
fn node(owner: &AccountId, id: &[u8], node_type: NodeType) {
	ColdkeyNodeRegistrationV2::<Runtime>::insert(
		id.to_vec(),
		Some(ColdkeyNodeInfoLite {
			node_id: id.to_vec(),
			node_type,
			status: Status::Online,
			registered_at: 1,
			owner: owner.clone(),
		}),
	);
	OwnerToNode::<Runtime>::mutate(owner, |n| n.get_or_insert_with(Vec::new).push(id.to_vec()));
}

fn owner_of(id: &[u8]) -> Option<AccountId> {
	ColdkeyNodeRegistrationV2::<Runtime>::get(id.to_vec()).map(|i| i.owner)
}

fn offer(from: &AccountId, id: &[u8], to: &AccountId) -> DispatchResult {
	Registration::offer_node_owner(RuntimeOrigin::signed(from.clone()), id.to_vec(), to.clone()).map(|_| ()).map_err(|e| e.error)
}

fn accept(who: &AccountId, id: &[u8]) -> DispatchResult {
	Registration::accept_node_owner(RuntimeOrigin::signed(who.clone()), id.to_vec()).map(|_| ()).map_err(|e| e.error)
}

#[test]
fn an_owner_cannot_move_a_node_onto_an_account_without_its_consent() {
	ext().execute_with(|| {
		let (owner, new, other) = (acc(1), acc(2), acc(3));
		node(&owner, b"n1", NodeType::StorageMiner);

		// The one-signature swap is root-only now.
		assert_noop!(
			Registration::swap_node_owner(RuntimeOrigin::signed(owner.clone()), b"n1".to_vec(), new.clone()),
			sp_runtime::DispatchError::BadOrigin
		);

		// Only the owner offers; only the proposed owner accepts.
		assert_noop!(offer(&other, b"n1", &new), Error::<Runtime>::NotNodeOwner);
		assert_ok!(offer(&owner, b"n1", &new));
		assert_eq!(owner_of(b"n1"), Some(owner.clone()));
		assert_noop!(accept(&other, b"n1"), Error::<Runtime>::NotPendingNewOwner);
		assert_ok!(accept(&new, b"n1"));

		assert_eq!(owner_of(b"n1"), Some(new.clone()));
		assert!(OwnerToNode::<Runtime>::get(&owner).is_none());
		assert_eq!(OwnerToNode::<Runtime>::get(&new), Some(vec![b"n1".to_vec()]));
		assert!(PendingOwnerSwap::<Runtime>::get(b"n1".to_vec()).is_none());
	});
}

#[test]
fn owner_swap_offers_expire_go_stale_and_can_be_cancelled() {
	ext().execute_with(|| {
		let (owner, new, rescuer) = (acc(1), acc(2), acc(3));
		node(&owner, b"n1", NodeType::StorageMiner);

		// Expiry.
		assert_ok!(offer(&owner, b"n1", &new));
		System::set_block_number(1 + OwnerSwapOfferExpiry::get() + 1);
		assert_noop!(accept(&new, b"n1"), Error::<Runtime>::OwnerSwapOfferExpired);

		// Stale: root moved the node after the offer.
		assert_ok!(offer(&owner, b"n1", &new));
		assert_ok!(Registration::swap_node_owner(RuntimeOrigin::root(), b"n1".to_vec(), rescuer.clone()));
		assert!(PendingOwnerSwap::<Runtime>::get(b"n1".to_vec()).is_none());
		PendingOwnerSwap::<Runtime>::insert(b"n1".to_vec(), (owner.clone(), new.clone(), BlockNumber::MAX));
		assert_noop!(accept(&new, b"n1"), Error::<Runtime>::OwnerSwapOfferStale);

		// Cancel.
		assert_ok!(offer(&rescuer, b"n1", &new));
		assert_ok!(Registration::cancel_node_owner_offer(RuntimeOrigin::signed(rescuer.clone()), b"n1".to_vec()));
		assert_noop!(accept(&new, b"n1"), Error::<Runtime>::NoPendingOwnerSwap);

		// An account that already has a node can't be offered one, or accept one.
		node(&new, b"n2", NodeType::StorageMiner);
		assert_noop!(offer(&rescuer, b"n1", &new), Error::<Runtime>::OwnerAlreadyRegistered);
	});
}

#[test]
fn owner_swap_calls_have_weight_and_are_not_free() {
	ext().execute_with(|| {
		let (owner, new) = (acc(1), acc(2));
		node(&owner, b"n1", NodeType::StorageMiner);
		let calls = [
			RuntimeCall::Registration(pallet_registration::Call::offer_node_owner { node_id: b"n1".to_vec(), new_owner: new.clone() }),
			RuntimeCall::Registration(pallet_registration::Call::accept_node_owner { node_id: b"n1".to_vec() }),
		];
		for (call, who) in calls.into_iter().zip([owner, new]) {
			let info = call.get_dispatch_info();
			assert_eq!(info.pays_fee, Pays::Yes);
			assert!(info.weight.ref_time() > 0 && info.weight.proof_size() > 0);
			let post = call.dispatch(RuntimeOrigin::signed(who)).unwrap();
			assert_eq!(post.pays_fee(&info), Pays::Yes);
		}
	});
}

fn report(who: &AccountId, ids: &[&[u8]]) -> DispatchResult {
	Registration::submit_deregistration_report(
		RuntimeOrigin::signed(who.clone()),
		ids.iter().map(|i| i.to_vec()).collect(),
	)
	.map(|_| ())
	.map_err(|e| e.error)
}

fn run_consensus() {
	let period = ConsensusPeriod::get();
	let next = (System::block_number() / period + 1) * period;
	System::set_block_number(next);
	Registration::on_initialize(next);
}

#[test]
fn only_trusted_validators_report_and_consensus_clears_their_reports() {
	ext().execute_with(|| {
		pallet_registration::DeregistrationEnabled::<Runtime>::put(true);
		let (t0, t1) = (trusted(0), trusted(1));
		let (outsider, outsider2) = (acc(7), acc(8));
		node(&t0, b"v0", NodeType::Validator);
		node(&t1, b"v1", NodeType::Validator);
		node(&outsider, b"v7", NodeType::Validator);
		node(&outsider2, b"v8", NodeType::Validator);
		node(&acc(1), b"target", NodeType::StorageMiner);
		node(&acc(2), b"other", NodeType::StorageMiner);

		// Anyone can register a validator node, so their reports are refused.
		assert_noop!(report(&outsider, &[b"target"]), Error::<Runtime>::NotTrustedReporter);
		// Bounded input.
		let many: Vec<Vec<u8>> = (0..=pallet_registration::MAX_REPORT_NODES).map(|i| vec![i as u8]).collect();
		assert_noop!(
			Registration::submit_deregistration_report(RuntimeOrigin::signed(t0.clone()), many),
			Error::<Runtime>::ReportTooLarge
		);

		// A trusted report is free; reporting the same node twice keeps one report.
		let call = RuntimeCall::Registration(pallet_registration::Call::submit_deregistration_report {
			node_ids: vec![b"target".to_vec(), b"other".to_vec()],
		});
		let info = call.get_dispatch_info();
		assert_eq!(call.dispatch(RuntimeOrigin::signed(t0.clone())).unwrap().pays_fee(&info), Pays::No);
		assert_ok!(report(&t0, &[b"target"]));
		assert_eq!(TemporaryDeregistrationReports::<Runtime>::get(&t0).len(), 2);

		// Rows from before this change under untrusted accounts don't count.
		TemporaryDeregistrationReports::<Runtime>::insert(
			&outsider,
			vec![pallet_registration::DeregistrationReport { node_id: b"other".to_vec(), created_at: 1 }],
		);
		TemporaryDeregistrationReports::<Runtime>::insert(
			&outsider2,
			vec![pallet_registration::DeregistrationReport { node_id: b"other".to_vec(), created_at: 1 }],
		);

		// One trusted reporter is below the threshold of 2.
		run_consensus();
		assert!(owner_of(b"target").is_some());
		assert!(owner_of(b"other").is_some());
		assert!(TemporaryDeregistrationReports::<Runtime>::get(&outsider).is_empty());

		// A second trusted validator agrees on `target`: it goes, and its reports are cleared.
		assert_ok!(report(&t1, &[b"target"]));
		run_consensus();
		assert!(owner_of(b"target").is_none());
		assert!(owner_of(b"other").is_some());
		let left: Vec<_> = TemporaryDeregistrationReports::<Runtime>::get(&t0).into_iter().map(|r| r.node_id).collect();
		assert_eq!(left, vec![b"other".to_vec()]);
		assert!(TemporaryDeregistrationReports::<Runtime>::get(&t1).is_empty());

		// The same id registered again isn't hit by the old reports.
		node(&acc(3), b"target", NodeType::StorageMiner);
		run_consensus();
		assert!(owner_of(b"target").is_some());
	});
}

#[test]
fn a_degraded_node_no_longer_counts_as_its_owners_node() {
	ext().execute_with(|| {
		let owner = acc(1);
		node(&owner, b"old", NodeType::StorageMiner);
		assert_ok!(offer(&owner, b"old", &acc(2)));

		assert_ok!(Registration::set_node_status_to_degraded(RuntimeOrigin::root(), b"old".to_vec()));
		assert!(!Registration::is_owner_node_registered(&owner));
		assert!(PendingOwnerSwap::<Runtime>::get(b"old".to_vec()).is_none());
		assert_noop!(accept(&acc(2), b"old"), Error::<Runtime>::NoPendingOwnerSwap);
		// Still listed for the file moves off it.
		assert_eq!(Registration::get_all_degraded_storage_miners(), vec![b"old".to_vec()]);

		// The owner's new node next to the degraded one survives the duplicate-owner sweep.
		node(&owner, b"new", NodeType::StorageMiner);
		System::set_block_number(100);
		Registration::on_initialize(100);
		assert_eq!(owner_of(b"new"), Some(owner.clone()));
		assert_eq!(owner_of(b"old"), Some(owner.clone()));

		// The owner unregistering a storage miner degrades it the same way.
		let owner2 = acc(4);
		node(&owner2, b"s2", NodeType::StorageMiner);
		assert_ok!(Registration::unregister_main_node(RuntimeOrigin::signed(owner2.clone()), b"s2".to_vec()));
		assert!(!Registration::is_owner_node_registered(&owner2));
	});
}

#[test]
fn the_migration_takes_degraded_nodes_out_of_owner_to_node() {
	use frame_support::traits::OnRuntimeUpgrade;
	ext().execute_with(|| {
		let owner = acc(1);
		node(&owner, b"old", NodeType::StorageMiner);
		node(&acc(2), b"live", NodeType::StorageMiner);
		// Degraded before this change: still in OwnerToNode.
		ColdkeyNodeRegistrationV2::<Runtime>::mutate(b"old".to_vec(), |i| i.as_mut().unwrap().status = Status::Degraded);
		assert!(Registration::is_owner_node_registered(&owner));

		crate::migrations::PruneDegradedFromOwnerToNode::<Runtime>::on_runtime_upgrade();
		assert!(!Registration::is_owner_node_registered(&owner));
		assert!(Registration::is_owner_node_registered(&acc(2)));
		// Idempotent.
		crate::migrations::PruneDegradedFromOwnerToNode::<Runtime>::on_runtime_upgrade();
		assert!(Registration::is_owner_node_registered(&acc(2)));
	});
}

#[test]
fn root_cannot_give_a_second_node_to_an_owner() {
	ext().execute_with(|| {
		let (a, b) = (acc(1), acc(2));
		node(&a, b"n1", NodeType::StorageMiner);
		node(&b, b"n2", NodeType::StorageMiner);
		// Two nodes for `b` would get both removed by the duplicate-owner sweep.
		assert_noop!(
			Registration::swap_node_owner(RuntimeOrigin::root(), b"n1".to_vec(), b.clone()),
			Error::<Runtime>::OwnerAlreadyRegistered
		);
	});
}

#[test]
fn a_non_transfer_proxy_cannot_give_the_node_away() {
	use frame_support::traits::InstanceFilter;
	let offer = RuntimeCall::Registration(pallet_registration::Call::offer_node_owner {
		node_id: b"n1".to_vec(),
		new_owner: acc(9),
	});
	assert!(!ProxyType::NonTransfer.filter(&offer));
	assert!(ProxyType::Any.filter(&offer));
	let accept = RuntimeCall::Registration(pallet_registration::Call::accept_node_owner { node_id: b"n1".to_vec() });
	assert!(ProxyType::NonTransfer.filter(&accept));
}

#[test]
fn a_trusted_validators_hotkey_reports_for_it_whoever_else_lists_the_hotkey() {
	ext().execute_with(|| {
		pallet_registration::DeregistrationEnabled::<Runtime>::put(true);
		let (t0, hotkey, other) = (trusted(0), acc(50), acc(51));
		node(&t0, b"v0", NodeType::Validator);
		node(&other, b"a-first", NodeType::Validator);
		node(&acc(1), b"target", NodeType::StorageMiner);
		for who in [&t0, &hotkey, &other] {
			let _ = Balances::make_free_balance_be(who, 1_000 * UNIT);
		}
		assert_ok!(Proxy::add_proxy(RuntimeOrigin::signed(t0.clone()), MultiAddress::Id(hotkey.clone()), ProxyType::NonTransfer, 0));
		// Another validator owner lists the same hotkey as its own delegate.
		assert_ok!(Proxy::add_proxy(RuntimeOrigin::signed(other.clone()), MultiAddress::Id(hotkey.clone()), ProxyType::NonTransfer, 0));

		assert_ok!(report(&hotkey, &[b"target"]));
		assert_eq!(TemporaryDeregistrationReports::<Runtime>::get(&t0).len(), 1);
		assert!(TemporaryDeregistrationReports::<Runtime>::get(&other).is_empty());
		// The other owner's own delegate isn't trusted.
		assert_noop!(report(&acc(52), &[b"target"]), Error::<Runtime>::NotTrustedReporter);
	});
}
