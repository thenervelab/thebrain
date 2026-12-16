//! End-to-end tests for the Arion miner payment flow, run against the real
//! runtime: stats accrual → settlement → bank withdrawal → transfer → staking
//! bond, plus the marketplace deposit → bank revenue routing.
//!
//! Also covers edge cases and conservation invariants for the settlement
//! recipe (pro-rata, arrears, ED floor, whitelist, multi-child families).

use frame_support::traits::{Currency, Hooks, OnRuntimeUpgrade};
use hippius_mainnet_runtime::{
	AccountId, Arion, ArionPayoutSource, Balances, BlockNumber, Credits, Hippocampus, Marketplace,
	Runtime, RuntimeEvent, RuntimeOrigin, System,
};
use pallet_arion::{
	ChildMinerUid, ChildRegistration, ChildRegistrations, ChildStatus, DepartedFamilyArrears,
	FamilyActiveChildren, FamilyArrears, FamilyChildren, MinerAccruals, MinerStats,
	MinerStatsUpdate, PayoutSource, SettlementSkipReason,
};
use payment_math::{pro_rata, Tokens};
use sp_core::crypto::Ss58Codec;
use sp_runtime::{AccountId32, BuildStorage};

const UNIT: u128 = 1_000_000_000_000_000_000; // 18 decimals
const GIB: u128 = 1 << 30;
/// Must match `ExistentialDeposit` in the runtime (`u64 = 500`).
const ED: u128 = 500;
/// Must match `ArionSettlementInterval` in the runtime.
const SETTLEMENT_BLOCK: BlockNumber = 14_400;

/// The hardcoded `ArionAdminMembers` account (all arion/bank admin origins).
fn admin() -> AccountId {
	AccountId32::from_ss58check("5CVXqxb7mhFTtZVw5BJ8M2ujND9PFymSDxF8bkod6Sm4XJTW").unwrap()
}

fn account(seed: u8) -> AccountId {
	AccountId32::new([seed; 32])
}

fn new_test_ext() -> sp_io::TestExternalities {
	let t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
	let mut ext = sp_io::TestExternalities::new(t);
	// Arion admin lives in storage now (rotatable); seed the legacy key for tests.
	ext.execute_with(|| {
		pallet_arion::AdminAccounts::<Runtime>::put(
			pallet_arion::Pallet::<Runtime>::normalize_admins(vec![
				hippius_mainnet_runtime::migrations::LEGACY_ARION_ADMIN.into(),
			])
			.unwrap(),
		)
	});
	ext.execute_with(|| System::set_block_number(1));
	ext
}

/// Register a child miner directly in storage (bypasses the
/// signature/proxy/deposit machinery of `register_child`, which is not what
/// these tests exercise).
fn register_miner_with_status(
	family: &AccountId,
	child: &AccountId,
	uid: u32,
	status: ChildStatus,
) {
	ChildRegistrations::<Runtime>::insert(
		child,
		ChildRegistration {
			family: family.clone(),
			node_id: [uid as u8; 32],
			status,
			deposit: 0u128,
			unbonding_end: 0u32.into(),
		},
	);
	// Unbonding / inactive children keep no uid binding in the live flow
	// (cleared on deregister). Tests that need a stale uid on an unbonding
	// child can re-insert it after this call.
	if status == ChildStatus::Active && uid != 0 {
		ChildMinerUid::<Runtime>::insert(child, uid);
		pallet_arion::MinerUidToChild::<Runtime>::insert(uid, child.clone());
	}
	// Settlement iterates `FamilyChildren` (bounded active index), so an Active
	// child must be listed there just as `register_child` would, or it is never
	// walked. Mirror the live invariant: index + active-count only for Active
	// children (an Unbonding child is never in `FamilyChildren`).
	if status == ChildStatus::Active {
		FamilyChildren::<Runtime>::mutate(family, |v| {
			v.try_push(child.clone()).expect("under MaxChildrenPerFamily");
		});
		FamilyActiveChildren::<Runtime>::mutate(family, |n| *n += 1);
	}
}

/// Register an active child miner directly in storage.
fn register_miner(family: &AccountId, child: &AccountId, uid: u32) {
	register_miner_with_status(family, child, uid, ChildStatus::Active);
}

/// Submit miner stats for `uid` at the current block (bucket = block number).
fn submit_stats(uid: u32, bytes: u128) {
	let bucket: u32 = System::block_number().try_into().unwrap_or(u32::MAX);
	let updates = vec![MinerStatsUpdate {
		uid,
		stats: MinerStats { shard_data_bytes: bytes, ..Default::default() },
	}];
	Arion::submit_miner_stats(
		RuntimeOrigin::signed(admin()),
		bucket,
		updates.try_into().expect("bounded"),
		None,
	)
	.expect("stats submission");
}

/// Enable payments: price + token price feed + funded, whitelisted bank.
fn enable_payments(price_usd_per_gb_block: u128, alpha_price: u128, bank_funds: u128) {
	Arion::set_miner_price(RuntimeOrigin::signed(admin()), price_usd_per_gb_block)
		.expect("set price");
	pallet_credits::AlphaPrice::<Runtime>::put(alpha_price);
	if bank_funds > 0 {
		let _ = Balances::deposit_creating(&Hippocampus::account_id(), bank_funds);
	}
	// Idempotent: tests sometimes enable more than once after a partial setup.
	let _ = Hippocampus::add_requester(RuntimeOrigin::signed(admin()), Arion::account_id());
}

fn settle_at(n: BlockNumber) {
	System::set_block_number(n);
	Arion::on_initialize(n);
}

fn staking_ledger_active(who: &AccountId) -> u128 {
	pallet_staking::Pallet::<Runtime>::ledger(sp_staking::StakingAccount::Stash(who.clone()))
		.expect("ledger exists")
		.active
}

fn staking_ledger_exists(who: &AccountId) -> bool {
	pallet_staking::Pallet::<Runtime>::ledger(sp_staking::StakingAccount::Stash(who.clone()))
		.is_ok()
}

/// Expected payout for raw byte-blocks — the same shared money math the
/// pallet settles with (formerly `pallet_arion::tokens_for_byte_blocks`).
fn tokens_for(byte_blocks: u128, price: u128, token_price: u128) -> u128 {
	payment_math::tokens_for(
		payment_math::ByteBlocks::new(byte_blocks),
		payment_math::UsdPerGibBlock::new(price),
		payment_math::Usd::new(token_price),
	)
	.get()
}

/// Blocks integrated by a settlement that runs at `settle_at` when stats were
/// first written at block 1 with no intermediate accrual reset.
fn elapsed_from_genesis(settle_at_block: BlockNumber) -> u128 {
	(settle_at_block as u128).saturating_sub(1)
}

/// Miner-spendable bank balance as the runtime adapter computes it.
fn miner_pool() -> u128 {
	<ArionPayoutSource as PayoutSource<AccountId, u128>>::available()
}

fn family_paid_tokens(family: &AccountId) -> Option<(u128, bool)> {
	System::events().iter().find_map(|r| match &r.event {
		RuntimeEvent::Arion(pallet_arion::Event::FamilyPaid { family: f, tokens, staked })
			if f == family =>
		{
			Some((*tokens, *staked))
		},
		_ => None,
	})
}

fn miner_payment_settled() -> Option<(u32, u128, u128)> {
	System::events().iter().rev().find_map(|r| match &r.event {
		RuntimeEvent::Arion(pallet_arion::Event::MinerPaymentSettled {
			families,
			tokens_due,
			tokens_paid,
			..
		}) => Some((*families, *tokens_due, *tokens_paid)),
		_ => None,
	})
}

#[test]
fn accrual_integrates_bytes_over_blocks() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);

		// First submission creates the accrual entry (nothing accrued yet).
		submit_stats(7, 100 * GIB);
		let acc = MinerAccruals::<Runtime>::get(7).expect("entry created");
		assert_eq!(acc.byte_blocks, 0);

		// Ten blocks later: the *previous* value is integrated over 10 blocks.
		System::set_block_number(11);
		submit_stats(7, 42);
		let acc = MinerAccruals::<Runtime>::get(7).expect("entry exists");
		assert_eq!(acc.byte_blocks, 100 * GIB * 10);
	});
}

#[test]
fn settlement_pays_family_and_bonds_stake() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		submit_stats(7, 100 * GIB); // stored from block 1 onwards

		let price = 10_000_000_000_u128; // $1e-8 per GiB per block
		let alpha_price = UNIT / 20; // token at $0.05
		enable_payments(price, alpha_price, 10 * UNIT);

		settle_at(SETTLEMENT_BLOCK);

		// Settlement accrues 100 GiB from block 1 to SETTLEMENT_BLOCK.
		let byte_blocks = 100 * GIB * (SETTLEMENT_BLOCK as u128 - 1);
		let expected = tokens_for(byte_blocks, price, alpha_price);
		assert!(expected > 0);

		// Paid in full and locked as bonded stake on the family account.
		assert_eq!(Balances::free_balance(&family), expected);
		assert_eq!(staking_ledger_active(&family), expected);
		assert_eq!(FamilyArrears::<Runtime>::get(&family), 0);
		// Accrual was reset by the settlement.
		assert_eq!(MinerAccruals::<Runtime>::get(7).expect("entry").byte_blocks, 0);
		// Hippocampus accounting.
		assert_eq!(pallet_hippocampus::TotalPaidOut::<Runtime>::get(), expected);
		assert_eq!(
			pallet_hippocampus::TotalPaidByRequester::<Runtime>::get(Arion::account_id()),
			expected
		);

		let family_paid_ok = System::events().iter().any(|r| {
			matches!(
				&r.event,
				RuntimeEvent::Arion(pallet_arion::Event::FamilyPaid {
					family: f,
					tokens,
					staked: true,
				}) if *f == family && *tokens == expected
			)
		});
		assert!(family_paid_ok, "FamilyPaid {{ staked: true }} event expected");
	});
}

#[test]
fn shortfall_pays_pro_rata_and_carries_arrears() {
	new_test_ext().execute_with(|| {
		let (family_a, child_a) = (account(1), account(2));
		let (family_b, child_b) = (account(3), account(4));
		register_miner(&family_a, &child_a, 1);
		register_miner(&family_b, &child_b, 2);
		submit_stats(1, 200 * GIB);
		submit_stats(2, 100 * GIB);

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		let elapsed = SETTLEMENT_BLOCK as u128 - 1;
		let due_a = tokens_for(200 * GIB * elapsed, price, alpha_price);
		let due_b = tokens_for(100 * GIB * elapsed, price, alpha_price);
		let total_due = due_a + due_b;

		// Fund the bank with only half of what is owed (+ ED it always keeps).
		let half = total_due / 2;
		enable_payments(price, alpha_price, half + 500);

		settle_at(SETTLEMENT_BLOCK);

		let paid_a = due_a * half / total_due;
		let paid_b = due_b * half / total_due;
		assert_eq!(Balances::free_balance(&family_a), paid_a);
		assert_eq!(Balances::free_balance(&family_b), paid_b);
		assert_eq!(FamilyArrears::<Runtime>::get(&family_a), due_a - paid_a);
		assert_eq!(FamilyArrears::<Runtime>::get(&family_b), due_b - paid_b);

		// Stop further accrual (previous bytes still accrue for one block).
		System::set_block_number(SETTLEMENT_BLOCK + 1);
		submit_stats(1, 0);
		submit_stats(2, 0);
		let extra_a = tokens_for(200 * GIB, price, alpha_price);
		let extra_b = tokens_for(100 * GIB, price, alpha_price);

		// Refill the bank: next settlement clears arrears (+ the one-block tail).
		let _ = Balances::deposit_creating(&Hippocampus::account_id(), total_due);
		settle_at(2 * SETTLEMENT_BLOCK);

		assert_eq!(FamilyArrears::<Runtime>::get(&family_a), 0);
		assert_eq!(FamilyArrears::<Runtime>::get(&family_b), 0);
		assert_eq!(Balances::free_balance(&family_a), due_a + extra_a);
		assert_eq!(Balances::free_balance(&family_b), due_b + extra_b);
		assert_eq!(staking_ledger_active(&family_a), due_a + extra_a);
	});
}

#[test]
fn settlement_skips_when_price_or_feed_is_zero() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		submit_stats(7, GIB);

		// Price unset (0): skip, accruals untouched.
		settle_at(SETTLEMENT_BLOCK);
		let skipped_price = System::events().iter().any(|r| {
			matches!(
				&r.event,
				RuntimeEvent::Arion(pallet_arion::Event::MinerPaymentSkipped {
					reason: SettlementSkipReason::PriceUnset,
				})
			)
		});
		assert!(skipped_price);

		// Price set but token price feed at zero: skip as well.
		Arion::set_miner_price(RuntimeOrigin::signed(admin()), 1).expect("set price");
		pallet_credits::AlphaPrice::<Runtime>::put(0);
		settle_at(2 * SETTLEMENT_BLOCK);
		let skipped_feed = System::events().iter().any(|r| {
			matches!(
				&r.event,
				RuntimeEvent::Arion(pallet_arion::Event::MinerPaymentSkipped {
					reason: SettlementSkipReason::TokenPriceUnavailable,
				})
			)
		});
		assert!(skipped_feed);
		assert_eq!(Balances::free_balance(&family), 0);
	});
}

#[test]
fn extreme_values_saturate_without_panicking() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		submit_stats(7, u128::MAX);

		// Absurd price and cheap token: every intermediate would overflow u128.
		enable_payments(u128::MAX, 1, UNIT);

		// Must complete: saturating math end to end, payment capped by the bank.
		settle_at(SETTLEMENT_BLOCK);

		// Hippocampus paid out everything it could (down to its ED)...
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 500);
		assert_eq!(Balances::free_balance(&family), UNIT - 500);
		// ...and the un-payable remainder is carried as (saturated) arrears.
		assert!(FamilyArrears::<Runtime>::get(&family) > 0);
	});
}

#[test]
fn marketplace_deposit_routes_alpha_backing_to_bank() {
	new_test_ext().execute_with(|| {
		let authority = account(10);
		let sudo = account(11);
		let user = account(12);
		Credits::add_authority(RuntimeOrigin::root(), authority.clone()).expect("add authority");
		pallet_marketplace::SudoKey::<Runtime>::put(Some(sudo.clone()));
		let _ = Balances::deposit_creating(&sudo, 100 * UNIT);

		Marketplace::deposit(
			RuntimeOrigin::signed(authority.clone()),
			user.clone(),
			5 * UNIT, // credits minted to the user
			3 * UNIT, // alpha backing routed to the bank
			false,
			None,
		)
		.expect("marketplace deposit");

		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 3 * UNIT);
		assert_eq!(Balances::free_balance(&sudo), 97 * UNIT);
		assert_eq!(
			pallet_hippocampus::TotalDeposited::<Runtime>::get(
				pallet_hippocampus::DepositType::MarketplaceRevenue
			),
			3 * UNIT
		);

		// Without a sudo key the deposit itself still succeeds — the routing
		// is skipped, never blocking credit purchases.
		pallet_marketplace::SudoKey::<Runtime>::put(None::<AccountId>);
		Marketplace::deposit(
			RuntimeOrigin::signed(authority),
			account(13),
			5 * UNIT,
			3 * UNIT,
			false,
			None,
		)
		.expect("deposit without sudo");
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 3 * UNIT);
	});
}

#[test]
fn deregistration_forfeits_unpaid_accrual() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		submit_stats(7, 100 * GIB);
		System::set_block_number(11);

		// Explicit forfeiture (deregistration = loss, by design): the accrual
		// is dropped and the event carries the exact unpaid amount.
		Arion::clear_miner_uid_and_stats_for_child(&child);
		assert!(MinerAccruals::<Runtime>::get(7).is_none());
		assert!(pallet_arion::MinerUidToChild::<Runtime>::get(7).is_none());
		let forfeited = System::events().iter().any(|r| {
			matches!(
				&r.event,
				RuntimeEvent::Arion(pallet_arion::Event::MinerAccrualForfeited {
					family: f,
					uid: 7,
					byte_blocks,
				}) if *f == family && *byte_blocks == 100 * GIB * 10
			)
		});
		assert!(forfeited, "MinerAccrualForfeited event with exact byte-blocks expected");

		// Settlement pays nothing afterwards: the uid mapping is gone.
		enable_payments(10_000_000_000, UNIT / 20, 10 * UNIT);
		settle_at(SETTLEMENT_BLOCK);
		assert_eq!(Balances::free_balance(&family), 0);
	});
}

#[test]
fn consumption_distributes_revenue_from_bank_single_sudo_debit() {
	new_test_ext().execute_with(|| {
		let authority = account(10);
		let sudo = account(11);
		let user = account(12);
		let ranking_pot = account(20);
		let marketplace_pot = account(21);
		Credits::add_authority(RuntimeOrigin::root(), authority.clone()).expect("add authority");
		pallet_marketplace::SudoKey::<Runtime>::put(Some(sudo.clone()));
		let _ = Balances::deposit_creating(&sudo, 100 * UNIT);

		// Deposit: 5 credits backed by 3 alpha — 100% routed to the bank.
		Marketplace::deposit(
			RuntimeOrigin::signed(authority),
			user.clone(),
			5 * UNIT,
			3 * UNIT,
			false,
			None,
		)
		.expect("marketplace deposit");
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 3 * UNIT);

		// The marketplace pallet account distributes from the bank — whitelist it.
		Hippocampus::add_requester(RuntimeOrigin::signed(admin()), Marketplace::account_id())
			.expect("whitelist marketplace");

		// Consume 2 of the 5 credits → releases 2×3/5 = 1.2 alpha, stays in bank
		// (no distribution to pots anymore)
		Marketplace::consume_credits(user.clone(), 2 * UNIT).expect("consume credits");

		// Alpha stays in bank, pots get nothing
		assert_eq!(Balances::free_balance(&ranking_pot), 0);
		assert_eq!(Balances::free_balance(&marketplace_pot), 0);
		// Sudo was debited exactly once, at deposit time.
		assert_eq!(Balances::free_balance(&sudo), 97 * UNIT);
		// Bank holds the full amount released
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 3 * UNIT);
		// No payment was made (distribution removed)
		assert_eq!(
			pallet_hippocampus::TotalPaidByRequester::<Runtime>::get(Marketplace::account_id()),
			0
		);
	});
}

#[test]
fn failed_deposit_routing_leaves_alpha_unbacked_and_out_of_the_ledger() {
	new_test_ext().execute_with(|| {
		let authority = account(10);
		let sudo = account(11); // set but unfunded: deposit routing fails
		let user = account(12);
		let funder = account(30);
		Credits::add_authority(RuntimeOrigin::root(), authority.clone()).expect("add authority");
		pallet_marketplace::SudoKey::<Runtime>::put(Some(sudo.clone()));
		let _ = Balances::deposit_creating(&sudo, 1_000);
		let _ = Balances::deposit_creating(&funder, 100 * UNIT);

		// Routing fails (sudo unfunded): the deposit still succeeds, but the
		// backing never reaches the bank so it must not enter the ledger.
		let batch_id = pallet_marketplace::NextBatchId::<Runtime>::get();
		Marketplace::deposit(
			RuntimeOrigin::signed(authority),
			user.clone(),
			5 * UNIT,
			3 * UNIT,
			false,
			None,
		)
		.expect("deposit succeeds despite failed routing");
		assert_eq!(pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(), 0);
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 0);
		assert_eq!(pallet_marketplace::UnbackedBatchAlpha::<Runtime>::get(batch_id), 3 * UNIT);

		// A grant arrives that is genuinely the miner budget.
		Hippocampus::deposit(
			RuntimeOrigin::signed(funder),
			20 * UNIT,
			pallet_hippocampus::DepositType::Grant,
		)
		.expect("grant");

		// Consuming unbacked alpha must not decrement the ledger — there was
		// never any backing behind it — and must not touch the grant.
		Marketplace::consume_credits(user.clone(), 2 * UNIT).expect("billing succeeds");
		assert_eq!(
			pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(),
			0,
			"unbacked release cannot drive the ledger negative"
		);
		assert_eq!(
			Balances::free_balance(&Hippocampus::account_id()),
			20 * UNIT,
			"the grant is untouched by an unbacked release"
		);
		assert!(
			pallet_marketplace::UnbackedBatchAlpha::<Runtime>::get(batch_id) < 3 * UNIT,
			"the unbacked marker is drawn down as the alpha is consumed"
		);
	});
}

#[test]
fn miner_settlement_cannot_drain_pot_backing() {
	new_test_ext().execute_with(|| {
		let authority = account(10);
		let sudo = account(11);
		let user = account(12);
		let funder = account(30);
		let ranking_pot = account(20);
		let marketplace_pot = account(21);
		let (family, child) = (account(1), account(2));
		Credits::add_authority(RuntimeOrigin::root(), authority.clone()).expect("add authority");
		pallet_marketplace::SudoKey::<Runtime>::put(Some(sudo.clone()));
		let _ = Balances::deposit_creating(&sudo, 100 * UNIT);
		let _ = Balances::deposit_creating(&funder, 100 * UNIT);
		register_miner(&family, &child, 7);
		submit_stats(7, 100 * GIB);

		// 3 UNIT of pot backing + 2 UNIT of miner budget in the bank.
		Marketplace::deposit(
			RuntimeOrigin::signed(authority),
			user.clone(),
			5 * UNIT,
			3 * UNIT,
			false,
			None,
		)
		.expect("deposit");
		Hippocampus::deposit(
			RuntimeOrigin::signed(funder),
			2 * UNIT,
			pallet_hippocampus::DepositType::Grant,
		)
		.expect("miner budget");
		Hippocampus::add_requester(RuntimeOrigin::signed(admin()), Marketplace::account_id())
			.expect("whitelist marketplace");

		// Miner due far above the bank balance: even a runaway due can only
		// take the miner budget, never the backing owed to the pots.
		enable_payments(1_000_000_000_000, UNIT / 20, 0);
		settle_at(SETTLEMENT_BLOCK);
		assert_eq!(Balances::free_balance(&family), 2 * UNIT - 500);
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 3 * UNIT + 500);
		assert!(pallet_arion::FamilyArrears::<Runtime>::get(&family) > 0);

		// Alpha stays in bank, pots get nothing (distribution removed).
		Marketplace::consume_credits(user.clone(), 2 * UNIT).expect("consume");
		assert_eq!(Balances::free_balance(&ranking_pot), 0);
		assert_eq!(Balances::free_balance(&marketplace_pot), 0);
	});
}

#[test]
fn migration_builds_uid_reverse_index_and_drops_duplicates() {
	new_test_ext().execute_with(|| {
		use frame_support::traits::{GetStorageVersion, StorageVersion};
		let (child_a, child_b, child_c) = (account(1), account(2), account(3));
		// Pre-migration state: forward mappings only, uid 7 claimed twice.
		ChildMinerUid::<Runtime>::insert(&child_a, 7u32);
		ChildMinerUid::<Runtime>::insert(&child_b, 7u32);
		ChildMinerUid::<Runtime>::insert(&child_c, 9u32);

		<Arion as OnRuntimeUpgrade>::on_runtime_upgrade();

		// Reverse index built; uid 9 is unambiguous.
		assert_eq!(pallet_arion::MinerUidToChild::<Runtime>::get(9), Some(child_c));
		// Exactly one claimant kept uid 7; the duplicate lost its mapping.
		let winner = pallet_arion::MinerUidToChild::<Runtime>::get(7).expect("one winner");
		let a_kept = ChildMinerUid::<Runtime>::get(&child_a).is_some();
		let b_kept = ChildMinerUid::<Runtime>::get(&child_b).is_some();
		assert!(a_kept ^ b_kept, "exactly one forward mapping survives");
		assert_eq!(ChildMinerUid::<Runtime>::get(&winner), Some(7));
		// Version advanced past every step: running again is a no-op.
		assert_eq!(
			<pallet_arion::Pallet<Runtime> as GetStorageVersion>::on_chain_storage_version(),
			StorageVersion::new(4)
		);
	});
}

#[test]
fn chargeback_refunds_backing_from_bank_to_sudo() {
	new_test_ext().execute_with(|| {
		let authority = account(10);
		let sudo = account(11);
		let user = account(12);
		Credits::add_authority(RuntimeOrigin::root(), authority.clone()).expect("add authority");
		pallet_marketplace::SudoKey::<Runtime>::put(Some(sudo.clone()));
		let _ = Balances::deposit_creating(&sudo, 100 * UNIT);
		Hippocampus::add_requester(RuntimeOrigin::signed(admin()), Marketplace::account_id())
			.expect("whitelist marketplace");

		let batch_id = pallet_marketplace::NextBatchId::<Runtime>::get();
		// Frozen deposit (chargeback window open): backing goes to the bank.
		Marketplace::deposit(
			RuntimeOrigin::signed(authority),
			user.clone(),
			5 * UNIT,
			3 * UNIT,
			true,
			None,
		)
		.expect("frozen deposit");
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 3 * UNIT);
		assert_eq!(pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(), 3 * UNIT);

		// Chargeback: the reversed backing is refunded to sudo (minus the ED
		// the bank always keeps) and no longer counted as owed to the pots.
		Marketplace::chargeback(RuntimeOrigin::root(), batch_id).expect("chargeback");
		assert_eq!(Balances::free_balance(&sudo), 100 * UNIT - 500);
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 500);
		assert_eq!(pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(), 0);
		// The user's credits from the reversed batch were burned.
		assert_eq!(Credits::get_free_credits(&user), 0);
	});
}

#[test]
fn unbacked_batch_release_does_not_reduce_backed_ledger() {
	new_test_ext().execute_with(|| {
		let authority = account(10);
		let sudo = account(11);
		let (user_a, user_b) = (account(12), account(13));
		let ranking_pot = account(20);
		let marketplace_pot = account(21);
		Credits::add_authority(RuntimeOrigin::root(), authority.clone()).expect("add authority");
		pallet_marketplace::SudoKey::<Runtime>::put(Some(sudo.clone()));
		let _ = Balances::deposit_creating(&sudo, 100 * UNIT);
		Hippocampus::add_requester(RuntimeOrigin::signed(admin()), Marketplace::account_id())
			.expect("whitelist marketplace");

		// Batch A is backed: its 3 UNIT of alpha backing reach the bank.
		Marketplace::deposit(
			RuntimeOrigin::signed(authority.clone()),
			user_a.clone(),
			5 * UNIT,
			3 * UNIT,
			false,
			None,
		)
		.expect("backed deposit");
		assert_eq!(pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(), 3 * UNIT);

		// Batch B is unbacked: no sudo key, nothing reaches the bank.
		pallet_marketplace::SudoKey::<Runtime>::kill();
		let batch_b = pallet_marketplace::NextBatchId::<Runtime>::get();
		Marketplace::deposit(
			RuntimeOrigin::signed(authority),
			user_b.clone(),
			5 * UNIT,
			2 * UNIT,
			false,
			None,
		)
		.expect("unbacked deposit");
		assert_eq!(pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(), 3 * UNIT);
		assert_eq!(pallet_marketplace::UnbackedBatchAlpha::<Runtime>::get(batch_b), 2 * UNIT);

		// Releasing batch B consumes only its own unbacked marker: batch A's
		// backing must stay in the ledger and in the bank.
		Marketplace::consume_credits(user_b.clone(), 5 * UNIT).expect("consume unbacked batch");
		assert_eq!(
			Balances::free_balance(&ranking_pot) + Balances::free_balance(&marketplace_pot),
			0,
			"pots receive nothing — the marketplace no longer distributes"
		);
		assert_eq!(
			pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(),
			3 * UNIT,
			"batch A's backing is untouched by batch B's unbacked release"
		);
		assert_eq!(pallet_marketplace::UnbackedBatchAlpha::<Runtime>::get(batch_b), 0);
	});
}

#[test]
fn chargeback_bank_shortfall_keeps_refund_pending_and_retries() {
	new_test_ext().execute_with(|| {
		let authority = account(10);
		let sudo = account(11);
		let user = account(12);
		Credits::add_authority(RuntimeOrigin::root(), authority.clone()).expect("add authority");
		pallet_marketplace::SudoKey::<Runtime>::put(Some(sudo.clone()));
		let _ = Balances::deposit_creating(&sudo, 100 * UNIT);
		Hippocampus::add_requester(RuntimeOrigin::signed(admin()), Marketplace::account_id())
			.expect("whitelist marketplace");

		// First chargeback: the bank keeps its ED, so 500 of the refund cannot
		// be delivered — it must stay tracked, not silently vanish.
		let batch_1 = pallet_marketplace::NextBatchId::<Runtime>::get();
		Marketplace::deposit(
			RuntimeOrigin::signed(authority.clone()),
			user.clone(),
			5 * UNIT,
			3 * UNIT,
			true,
			None,
		)
		.expect("frozen deposit 1");
		Marketplace::chargeback(RuntimeOrigin::root(), batch_1).expect("chargeback 1");
		assert_eq!(pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(), 0);
		assert_eq!(pallet_marketplace::PendingSudoRefunds::<Runtime>::get(), 500);
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 500);

		// Second chargeback folds the pending remainder into its own refund.
		let batch_2 = pallet_marketplace::NextBatchId::<Runtime>::get();
		Marketplace::deposit(
			RuntimeOrigin::signed(authority),
			user.clone(),
			5 * UNIT,
			2 * UNIT,
			true,
			None,
		)
		.expect("frozen deposit 2");
		Marketplace::chargeback(RuntimeOrigin::root(), batch_2).expect("chargeback 2");
		// Owed 2 UNIT + 500 pending; the bank can deliver everything but its ED.
		assert_eq!(pallet_marketplace::PendingSudoRefunds::<Runtime>::get(), 500);
		assert_eq!(pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(), 0);
		assert_eq!(Balances::free_balance(&sudo), 100 * UNIT - 500);
	});
}

#[test]
fn chargeback_without_sudo_key_walls_refund_from_miners() {
	new_test_ext().execute_with(|| {
		let authority = account(10);
		let sudo = account(11);
		let user = account(12);
		let (family, child) = (account(1), account(2));
		Credits::add_authority(RuntimeOrigin::root(), authority.clone()).expect("add authority");
		pallet_marketplace::SudoKey::<Runtime>::put(Some(sudo.clone()));
		let _ = Balances::deposit_creating(&sudo, 100 * UNIT);
		Hippocampus::add_requester(RuntimeOrigin::signed(admin()), Marketplace::account_id())
			.expect("whitelist marketplace");
		register_miner(&family, &child, 7);
		submit_stats(7, 100 * GIB);

		let batch_id = pallet_marketplace::NextBatchId::<Runtime>::get();
		Marketplace::deposit(
			RuntimeOrigin::signed(authority),
			user.clone(),
			5 * UNIT,
			3 * UNIT,
			true,
			None,
		)
		.expect("frozen deposit");

		// Sudo key removed before the chargeback: the refund cannot be
		// delivered, so the full backing stays in the bank, tracked as a
		// pending refund.
		pallet_marketplace::SudoKey::<Runtime>::kill();
		Marketplace::chargeback(RuntimeOrigin::root(), batch_id).expect("chargeback");
		assert_eq!(pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(), 0);
		assert_eq!(pallet_marketplace::PendingSudoRefunds::<Runtime>::get(), 3 * UNIT);
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 3 * UNIT);
		assert_eq!(Balances::free_balance(&sudo), 100 * UNIT - 3 * UNIT);

		// The pending refund is walled off from miner settlement exactly like
		// undistributed backing: a runaway miner due must not consume it.
		enable_payments(1_000_000_000_000, UNIT / 20, 0);
		settle_at(SETTLEMENT_BLOCK);
		assert_eq!(Balances::free_balance(&family), 0);
		assert!(FamilyArrears::<Runtime>::get(&family) > 0);
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 3 * UNIT);
	});
}

#[test]
fn activation_migration_whitelists_and_seeds_backing() {
	new_test_ext().execute_with(|| {
		let authority = account(10);
		let sudo = account(11);
		let user = account(12);
		Credits::add_authority(RuntimeOrigin::root(), authority.clone()).expect("add authority");

		// Pre-upgrade state: batches exist but their backing never reached the
		// bank (the old runtime had no routing). Deposit with no sudo key,
		// then wipe the unbacked markers the new runtime writes — pre-upgrade
		// code wrote neither markers nor ledger entries.
		Marketplace::deposit(
			RuntimeOrigin::signed(authority.clone()),
			user.clone(),
			5 * UNIT,
			3 * UNIT,
			false,
			None,
		)
		.expect("pre-upgrade deposit");
		Marketplace::deposit(
			RuntimeOrigin::signed(authority),
			user.clone(),
			5 * UNIT,
			2 * UNIT,
			true,
			None,
		)
		.expect("pre-upgrade frozen deposit");
		let _ = pallet_marketplace::UnbackedBatchAlpha::<Runtime>::clear(u32::MAX, None);
		pallet_marketplace::SudoKey::<Runtime>::put(Some(sudo.clone()));
		let _ = Balances::deposit_creating(&sudo, 100 * UNIT);

		hippius_mainnet_runtime::migrations::ActivateMinerPaymentBank::<Runtime>::on_runtime_upgrade();

		// Both pallet accounts are whitelisted as bank requesters.
		assert!(pallet_hippocampus::WhitelistedRequesters::<Runtime>::contains_key(
			Arion::account_id()
		));
		assert!(pallet_hippocampus::WhitelistedRequesters::<Runtime>::contains_key(
			Marketplace::account_id()
		));
		// The outstanding backing (remaining + pending across batches) moved
		// from sudo to the bank and is counted as owed to the pots.
		assert_eq!(pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(), 5 * UNIT);
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 5 * UNIT);
		assert_eq!(Balances::free_balance(&sudo), 95 * UNIT);

		// Idempotent: a second run (next runtime upgrade) must not seed again.
		hippius_mainnet_runtime::migrations::ActivateMinerPaymentBank::<Runtime>::on_runtime_upgrade();
		assert_eq!(pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(), 5 * UNIT);
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 5 * UNIT);
	});
}

#[test]
fn activation_migration_marks_batches_unbacked_when_sudo_cannot_seed() {
	new_test_ext().execute_with(|| {
		let authority = account(10);
		let user = account(12);
		Credits::add_authority(RuntimeOrigin::root(), authority.clone()).expect("add authority");

		let batch_1 = pallet_marketplace::NextBatchId::<Runtime>::get();
		Marketplace::deposit(
			RuntimeOrigin::signed(authority.clone()),
			user.clone(),
			5 * UNIT,
			3 * UNIT,
			false,
			None,
		)
		.expect("pre-upgrade deposit");
		let batch_2 = pallet_marketplace::NextBatchId::<Runtime>::get();
		Marketplace::deposit(
			RuntimeOrigin::signed(authority),
			user.clone(),
			5 * UNIT,
			2 * UNIT,
			false,
			None,
		)
		.expect("pre-upgrade deposit 2");
		let _ = pallet_marketplace::UnbackedBatchAlpha::<Runtime>::clear(u32::MAX, None);
		// No sudo key: the seed cannot be transferred.

		hippius_mainnet_runtime::migrations::ActivateMinerPaymentBank::<Runtime>::on_runtime_upgrade();

		// Whitelisting still happens; the un-seedable backing is not counted
		// as owed (nothing reached the bank) — instead every batch is marked
		// unbacked so later releases keep the ledger conservative.
		assert!(pallet_hippocampus::WhitelistedRequesters::<Runtime>::contains_key(
			Arion::account_id()
		));
		assert_eq!(pallet_marketplace::TotalUndistributedBacking::<Runtime>::get(), 0);
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), 0);
		assert_eq!(pallet_marketplace::UnbackedBatchAlpha::<Runtime>::get(batch_1), 3 * UNIT);
		assert_eq!(pallet_marketplace::UnbackedBatchAlpha::<Runtime>::get(batch_2), 2 * UNIT);
	});
}

#[test]
fn stats_for_unclaimed_uid_do_not_accrue() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));

		// Uid 99 has no registered claimant: storing its stats must not open
		// an accrual nothing can ever settle or forfeit.
		submit_stats(99, 100 * GIB);
		assert!(!MinerAccruals::<Runtime>::contains_key(99));

		// Once a child claims the uid, accrual starts from that point.
		register_miner(&family, &child, 99);
		submit_stats(99, 100 * GIB);
		assert!(MinerAccruals::<Runtime>::contains_key(99));
	});
}

#[test]
fn medium3_per_requester_cap_enforced() {
	new_test_ext().execute_with(|| {
		// Set up: fund bank and whitelist two requesters
		let requester_a = account(10);
		let requester_b = account(11);
		let recipient = account(20);

		let _ = Balances::deposit_creating(&Hippocampus::account_id(), 100 * UNIT);
		Hippocampus::add_requester(RuntimeOrigin::signed(admin()), requester_a.clone())
			.expect("whitelist A");
		Hippocampus::add_requester(RuntimeOrigin::signed(admin()), requester_b.clone())
			.expect("whitelist B");

		// Set cap for requester A at 30 UNIT
		Hippocampus::set_requester_cap(
			RuntimeOrigin::signed(admin()),
			requester_a.clone(),
			30 * UNIT,
		)
		.expect("set cap for A");

		// Request 50 UNIT for A (should be capped at 30)
		let paid_a = Hippocampus::request_payment(&requester_a, &recipient, 50 * UNIT)
			.expect("request_payment");
		assert_eq!(paid_a, 30 * UNIT, "A should be capped at 30 UNIT");

		// Request 50 UNIT for B (no cap, should get full amount)
		let paid_b = Hippocampus::request_payment(&requester_b, &recipient, 50 * UNIT)
			.expect("request_payment");
		assert_eq!(paid_b, 50 * UNIT, "B has no cap, should get full amount");

		// Remove cap for A
		Hippocampus::remove_requester_cap(RuntimeOrigin::signed(admin()), requester_a.clone())
			.expect("remove cap for A");

		// Now A should be able to request up to available
		let available = Hippocampus::available_for_payout();
		let paid_a_uncapped = Hippocampus::request_payment(&requester_a, &recipient, available)
			.expect("request_payment");
		assert_eq!(paid_a_uncapped, available, "A without cap should get full available");
	});
}

#[test]
fn low1_dust_byte_blocks_preserved() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);

		// One byte is worth less than a planck over a settlement interval, so
		// `tokens_for` floors to zero and the dust branch is taken. A HIGH price
		// would not work here: `tokens_for` rises with price and saturates, so
		// the branch would never be reached and this test would prove nothing.
		submit_stats(7, 1);

		let alpha_price = UNIT / 20;
		enable_payments(1, alpha_price, 100 * UNIT);

		let expected_bb = SETTLEMENT_BLOCK as u128 - 1;
		assert_eq!(
			tokens_for(expected_bb, 1, alpha_price),
			0,
			"precondition: this really does round to zero tokens"
		);

		settle_at(SETTLEMENT_BLOCK);

		// The dust is kept, not consumed: this is what fails if settlement goes
		// back to taking byte_blocks before checking whether tokens are zero.
		assert_eq!(Balances::free_balance(&family), 0, "nothing payable yet");
		assert_eq!(
			pallet_arion::MinerAccruals::<Runtime>::get(7).expect("entry").byte_blocks,
			expected_bb,
			"dust byte_blocks survive a zero-token settlement"
		);

		// Raising the price makes the preserved dust payable.
		Arion::set_miner_price(RuntimeOrigin::signed(admin()), 10_000_000_000_u128)
			.expect("set price");
		settle_at(SETTLEMENT_BLOCK * 2);

		assert!(Balances::free_balance(&family) > 0, "miner is paid with preserved dust");
	});
}

#[test]
fn low3_payment_released_event_only_when_paid() {
	new_test_ext().execute_with(|| {
		let requester = account(10);
		let recipient = account(20);

		let _ = Balances::deposit_creating(&Hippocampus::account_id(), 10 * UNIT);
		Hippocampus::add_requester(RuntimeOrigin::signed(admin()), requester.clone())
			.expect("whitelist");

		// Request 0 amount - should not emit event
		System::reset_events();
		let _ = Hippocampus::request_payment(&requester, &recipient, 0);
		let events = System::events();
		let zero_paid_count = events
			.iter()
			.filter(|e| {
				matches!(
					&e.event,
					RuntimeEvent::Hippocampus(pallet_hippocampus::Event::PaymentReleased { .. })
				)
			})
			.count();
		assert_eq!(zero_paid_count, 0, "no event when amount is zero");

		// Request amount but cap prevents payment - should not emit event
		Hippocampus::set_requester_cap(RuntimeOrigin::signed(admin()), requester.clone(), 0)
			.expect("set cap to 0");
		System::reset_events();
		let _ = Hippocampus::request_payment(&requester, &recipient, 5 * UNIT);
		let events = System::events();
		let cap_zero_count = events
			.iter()
			.filter(|e| {
				matches!(
					&e.event,
					RuntimeEvent::Hippocampus(pallet_hippocampus::Event::PaymentReleased { .. })
				)
			})
			.count();
		assert_eq!(cap_zero_count, 0, "no event when cap is zero");

		// Request with valid cap - should emit event
		Hippocampus::set_requester_cap(RuntimeOrigin::signed(admin()), requester.clone(), 5 * UNIT)
			.expect("set cap to 5");
		System::reset_events();
		let _ = Hippocampus::request_payment(&requester, &recipient, 5 * UNIT);
		let events = System::events();
		let valid_count = events
			.iter()
			.filter(|e| {
				matches!(
					&e.event,
					RuntimeEvent::Hippocampus(pallet_hippocampus::Event::PaymentReleased { .. })
				)
			})
			.count();
		assert_eq!(valid_count, 1, "event emitted when paid > 0");
	});
}

// ── Missing settlement cases ─────────────────────────────────────────────────

/// Two active children under one family must be summed into a single family
/// payout — operators split intra-family off-chain.
#[test]
fn multi_child_same_family_aggregates_payout() {
	new_test_ext().execute_with(|| {
		let family = account(1);
		let (child_a, child_b) = (account(2), account(3));
		register_miner(&family, &child_a, 1);
		register_miner(&family, &child_b, 2);
		submit_stats(1, 100 * GIB);
		submit_stats(2, 50 * GIB);

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		enable_payments(price, alpha_price, 100 * UNIT);

		System::reset_events();
		settle_at(SETTLEMENT_BLOCK);

		let elapsed = elapsed_from_genesis(SETTLEMENT_BLOCK);
		let due_a = tokens_for(100 * GIB * elapsed, price, alpha_price);
		let due_b = tokens_for(50 * GIB * elapsed, price, alpha_price);
		let expected = due_a + due_b;
		assert!(expected > 0);

		assert_eq!(Balances::free_balance(&family), expected);
		assert_eq!(staking_ledger_active(&family), expected);
		assert_eq!(FamilyArrears::<Runtime>::get(&family), 0);
		assert_eq!(MinerAccruals::<Runtime>::get(1).expect("uid1").byte_blocks, 0);
		assert_eq!(MinerAccruals::<Runtime>::get(2).expect("uid2").byte_blocks, 0);

		let (families, tokens_due, tokens_paid) =
			miner_payment_settled().expect("MinerPaymentSettled");
		assert_eq!(families, 1, "one family, two children");
		assert_eq!(tokens_due, expected);
		assert_eq!(tokens_paid, expected);

		let (tokens, staked) = family_paid_tokens(&family).expect("FamilyPaid");
		assert_eq!(tokens, expected);
		assert!(staked);
	});
}

/// `MinerPaymentSettled` totals must match the sum of per-family pays and dues.
#[test]
fn settlement_emits_miner_payment_settled_totals() {
	new_test_ext().execute_with(|| {
		let (fa, ca) = (account(1), account(2));
		let (fb, cb) = (account(3), account(4));
		register_miner(&fa, &ca, 1);
		register_miner(&fb, &cb, 2);
		submit_stats(1, 200 * GIB);
		submit_stats(2, 100 * GIB);

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		let elapsed = elapsed_from_genesis(SETTLEMENT_BLOCK);
		let due_a = tokens_for(200 * GIB * elapsed, price, alpha_price);
		let due_b = tokens_for(100 * GIB * elapsed, price, alpha_price);
		let total_due = due_a + due_b;
		// Full cover so paid == due.
		enable_payments(price, alpha_price, total_due + ED);

		System::reset_events();
		settle_at(SETTLEMENT_BLOCK);

		let (families, tokens_due, tokens_paid) =
			miner_payment_settled().expect("MinerPaymentSettled");
		assert_eq!(families, 2);
		assert_eq!(tokens_due, total_due);
		assert_eq!(tokens_paid, total_due);
		assert_eq!(
			family_paid_tokens(&fa).map(|(t, _)| t).unwrap_or(0)
				+ family_paid_tokens(&fb).map(|(t, _)| t).unwrap_or(0),
			tokens_paid
		);
	});
}

/// Bond requires at least the existential deposit. Prefund the family so a
/// sub-ED transfer can succeed, then assert funds stay liquid with `staked: false`.
#[test]
fn bond_failure_leaves_funds_liquid_staked_false() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		// Create the family account so the bank can deliver dust amounts.
		let _ = Balances::deposit_creating(&family, ED);

		// price=1, token=$1 → tokens = byte_blocks / GIB. One byte over the
		// full interval floors to a handful of planck, far below ED=500.
		submit_stats(7, 100_000);
		let price = 1u128;
		let alpha_price = UNIT;
		let elapsed = elapsed_from_genesis(SETTLEMENT_BLOCK);
		let expected = tokens_for(100_000 * elapsed, price, alpha_price);
		assert!(expected > 0, "precondition: payable amount");
		assert!(expected < ED, "precondition: below min bond / ED so bond fails");

		enable_payments(price, alpha_price, UNIT);
		System::reset_events();
		settle_at(SETTLEMENT_BLOCK);

		assert_eq!(Balances::free_balance(&family), ED + expected);
		assert!(!staking_ledger_exists(&family), "bond must have failed — no staking ledger");
		let (tokens, staked) = family_paid_tokens(&family).expect("FamilyPaid");
		assert_eq!(tokens, expected);
		assert!(!staked, "staked:false when bond fails");
		assert_eq!(FamilyArrears::<Runtime>::get(&family), 0, "payment itself succeeded");
	});
}

/// If arion is not a whitelisted bank requester, every family is unpaid and
/// the full due is carried as arrears (adapter maps bank Err → 0).
#[test]
fn unwhitelisted_requester_pays_nothing_full_arrears() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		submit_stats(7, 100 * GIB);

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		let elapsed = elapsed_from_genesis(SETTLEMENT_BLOCK);
		let due = tokens_for(100 * GIB * elapsed, price, alpha_price);
		assert!(due > 0);

		// Fund + price, but deliberately do NOT whitelist arion.
		Arion::set_miner_price(RuntimeOrigin::signed(admin()), price).expect("price");
		pallet_credits::AlphaPrice::<Runtime>::put(alpha_price);
		let _ = Balances::deposit_creating(&Hippocampus::account_id(), 100 * UNIT);
		assert!(
			!pallet_hippocampus::WhitelistedRequesters::<Runtime>::contains_key(Arion::account_id()),
			"precondition: arion not whitelisted"
		);

		System::reset_events();
		settle_at(SETTLEMENT_BLOCK);

		assert_eq!(Balances::free_balance(&family), 0);
		assert_eq!(FamilyArrears::<Runtime>::get(&family), due);
		assert!(family_paid_tokens(&family).is_none(), "no FamilyPaid when paid=0");
		let (families, tokens_due, tokens_paid) =
			miner_payment_settled().expect("MinerPaymentSettled still fires");
		assert_eq!(families, 0);
		assert_eq!(tokens_due, due);
		assert_eq!(tokens_paid, 0);
		// Accrual was consumed into due/arrears — not left on the uid.
		assert_eq!(MinerAccruals::<Runtime>::get(7).expect("entry").byte_blocks, 0);
	});
}

/// Settlement only iterates `ChildStatus::Active`. An unbonding child with a
/// leftover uid binding must not be paid (live deregister clears the uid; this
/// guards against any path that leaves a stale binding).
#[test]
fn unbonding_child_is_not_paid() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		submit_stats(7, 100 * GIB);

		// Flip to Unbonding but leave the uid/accrual in place (stale state).
		ChildRegistrations::<Runtime>::mutate(&child, |reg| {
			if let Some(r) = reg {
				r.status = ChildStatus::Unbonding;
			}
		});

		enable_payments(10_000_000_000, UNIT / 20, 100 * UNIT);
		System::reset_events();
		settle_at(SETTLEMENT_BLOCK);

		assert_eq!(Balances::free_balance(&family), 0);
		assert_eq!(FamilyArrears::<Runtime>::get(&family), 0);
		assert!(
			miner_payment_settled().is_none()
				|| {
					let (_, due, paid) = miner_payment_settled().unwrap();
					due == 0 && paid == 0
				} || family_paid_tokens(&family).is_none()
		);
		// When total_due is zero the settle path returns early without
		// MinerPaymentSettled — either way the family is unpaid.
		assert!(family_paid_tokens(&family).is_none());
	});
}

/// Active sibling is paid; unbonding sibling is skipped — no leakage of the
/// unbonding child's work into the family's due.
///
/// Note: settlement block 14400 is also a prune tick (`% 100 == 0`). Prune
/// drops accruals for non-Active uids, so a stale Unbonding+uid binding loses
/// its accrual to prune rather than to settlement — either way it is not paid.
#[test]
fn active_sibling_paid_unbonding_sibling_skipped() {
	new_test_ext().execute_with(|| {
		let family = account(1);
		let (active, unbonding) = (account(2), account(3));
		register_miner(&family, &active, 1);
		register_miner(&family, &unbonding, 2);
		submit_stats(1, 100 * GIB);
		submit_stats(2, 500 * GIB); // would be expensive if wrongly paid

		// Bank real accrual on both uids before the status flip (first submit
		// only opens the entry with byte_blocks=0).
		System::set_block_number(11);
		submit_stats(1, 100 * GIB);
		submit_stats(2, 500 * GIB);
		let unbonding_bb_before = MinerAccruals::<Runtime>::get(2).expect("uid2").byte_blocks;
		assert_eq!(unbonding_bb_before, 500 * GIB * 10);

		ChildRegistrations::<Runtime>::mutate(&unbonding, |reg| {
			if let Some(r) = reg {
				r.status = ChildStatus::Unbonding;
			}
		});

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		enable_payments(price, alpha_price, 100 * UNIT);
		System::reset_events();
		settle_at(SETTLEMENT_BLOCK);

		// Active: banked 100 GiB × 10 plus settle-time integrate to SETTLEMENT.
		let active_bb = 100 * GIB * 10 + 100 * GIB * (SETTLEMENT_BLOCK as u128 - 11);
		let expected = tokens_for(active_bb, price, alpha_price);
		let unbonding_if_paid = tokens_for(
			unbonding_bb_before + 500 * GIB * (SETTLEMENT_BLOCK as u128 - 11),
			price,
			alpha_price,
		);
		assert!(unbonding_if_paid > expected);

		assert_eq!(
			Balances::free_balance(&family),
			expected,
			"family receives only the active child's due"
		);
		assert_eq!(FamilyArrears::<Runtime>::get(&family), 0);
		assert_ne!(
			Balances::free_balance(&family),
			expected + unbonding_if_paid,
			"unbonding sibling must not be included in the family payout"
		);
	});
}

/// Kill switch: price=0 keeps accruing via stats; enabling price later pays
/// the full integrated interval (nothing lost while disabled).
#[test]
fn price_zero_then_enabled_pays_full_accrued_interval() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		submit_stats(7, 100 * GIB);

		// Settlement with price unset: skip, accruals from stats remain.
		settle_at(SETTLEMENT_BLOCK);
		assert_eq!(Balances::free_balance(&family), 0);
		// Stats path has only written last_block; byte_blocks still 0 until
		// the next stats tick or settle-time accrue. Force a stats tick so
		// the disabled period is banked before we enable price.
		System::set_block_number(SETTLEMENT_BLOCK);
		submit_stats(7, 100 * GIB);
		let banked = MinerAccruals::<Runtime>::get(7).expect("entry").byte_blocks;
		assert_eq!(banked, 100 * GIB * elapsed_from_genesis(SETTLEMENT_BLOCK));

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		enable_payments(price, alpha_price, 100 * UNIT);

		// Next settlement integrates the further elapsed blocks too.
		System::reset_events();
		settle_at(SETTLEMENT_BLOCK * 2);

		// From last_block=SETTLEMENT_BLOCK to 2*SETTLEMENT: another full interval
		// of the same bytes, plus the banked amount from the disabled window.
		let extra = 100 * GIB * (SETTLEMENT_BLOCK as u128);
		let expected = tokens_for(banked + extra, price, alpha_price);
		assert_eq!(Balances::free_balance(&family), expected);
		assert_eq!(FamilyArrears::<Runtime>::get(&family), 0);
	});
}

/// Accrual that was carried onto a new uid (map renumber / rebind) is paid to
/// the family that currently holds that uid.
#[test]
fn settlement_pays_accrual_carried_to_new_uid() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 1);
		submit_stats(1, 100 * GIB);
		System::set_block_number(100);
		submit_stats(1, 100 * GIB);
		let carried = MinerAccruals::<Runtime>::get(1).expect("entry").byte_blocks;
		assert!(carried > 0);

		// Simulate a uid renumber that carries work with the child: detach 1,
		// bind 2, restore accrual (what bind_uids_from_crush_map does).
		MinerAccruals::<Runtime>::remove(1);
		pallet_arion::MinerStatsByUid::<Runtime>::remove(1);
		ChildMinerUid::<Runtime>::remove(&child);
		pallet_arion::MinerUidToChild::<Runtime>::remove(1);
		ChildMinerUid::<Runtime>::insert(&child, 2u32);
		pallet_arion::MinerUidToChild::<Runtime>::insert(2u32, child.clone());
		MinerAccruals::<Runtime>::insert(
			2u32,
			pallet_arion::MinerAccrual { byte_blocks: carried, last_block: 100u32.into() },
		);
		// Fresh stats under the new uid so settle has a bytes baseline.
		submit_stats(2, 100 * GIB);

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		enable_payments(price, alpha_price, 100 * UNIT);
		System::reset_events();
		settle_at(SETTLEMENT_BLOCK);

		// carried (blocks 1→100) + 100 GiB × (SETTLEMENT_BLOCK − 100)
		let tail = 100 * GIB * (SETTLEMENT_BLOCK as u128 - 100);
		let expected = tokens_for(carried + tail, price, alpha_price);
		assert_eq!(Balances::free_balance(&family), expected);
		assert_eq!(MinerAccruals::<Runtime>::get(2).expect("uid2").byte_blocks, 0);
		assert!(MinerAccruals::<Runtime>::get(1).is_none());
	});
}

// ── Edge cases ───────────────────────────────────────────────────────────────

/// Three families, equal work, short pool: each gets the same floor share and
/// dust stays in the bank (not assigned to any family).
#[test]
fn three_families_equal_shortfall_is_fair_and_leaves_dust() {
	new_test_ext().execute_with(|| {
		let families: Vec<(AccountId, AccountId, u32)> = vec![
			(account(1), account(2), 1),
			(account(3), account(4), 2),
			(account(5), account(6), 3),
		];
		for (f, c, uid) in &families {
			register_miner(f, c, *uid);
			submit_stats(*uid, 100 * GIB);
		}

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		let elapsed = elapsed_from_genesis(SETTLEMENT_BLOCK);
		let due_each = tokens_for(100 * GIB * elapsed, price, alpha_price);
		let total_due = due_each * 3;
		// Pool of 10 planck over a non-multiple of 3 → dust of 1.
		// Use a larger pool so each share is non-zero: floor(due * pool / total).
		let pool_target = due_each; // one family's due, shared three ways
		enable_payments(price, alpha_price, pool_target + ED);

		let pool_before = miner_pool();
		assert_eq!(pool_before, pool_target);

		System::reset_events();
		settle_at(SETTLEMENT_BLOCK);

		let expected_share =
			pro_rata(Tokens::new(due_each), Tokens::new(pool_before), Tokens::new(total_due)).get();
		assert!(expected_share > 0);

		let mut paid_sum = 0u128;
		for (f, _, _) in &families {
			let paid = Balances::free_balance(f);
			assert_eq!(paid, expected_share, "equal dues → equal floor share");
			assert_eq!(FamilyArrears::<Runtime>::get(f), due_each - expected_share);
			paid_sum = paid_sum.saturating_add(paid);
		}
		assert!(paid_sum <= pool_before);
		// Dust (pool − 3×floor) remains miner-spendable in the bank.
		let dust = pool_before - paid_sum;
		assert!(dust < 3, "dust strictly below claimant count");
		assert_eq!(
			Balances::free_balance(&Hippocampus::account_id()),
			ED + dust,
			"bank keeps ED + pro-rata dust"
		);
	});
}

/// Extreme multi-family dues must never pull the bank below ED, and equal MAX
/// dues must split the pool fairly (wide total_due — not first AccountId wins).
#[test]
fn multi_family_extreme_dues_never_overdraw_bank() {
	new_test_ext().execute_with(|| {
		let (fa, ca) = (account(1), account(2));
		let (fb, cb) = (account(3), account(4));
		register_miner(&fa, &ca, 1);
		register_miner(&fb, &cb, 2);
		submit_stats(1, u128::MAX);
		submit_stats(2, u128::MAX);

		let bank_funds = 10 * UNIT;
		enable_payments(u128::MAX, 1, bank_funds);
		let pool_before = miner_pool();
		assert_eq!(pool_before, bank_funds - ED);

		settle_at(SETTLEMENT_BLOCK);

		let paid_a = Balances::free_balance(&fa);
		let paid_b = Balances::free_balance(&fb);
		assert!(
			paid_a.saturating_add(paid_b) <= pool_before,
			"sum of family pays must not exceed the pre-settlement miner pool"
		);
		assert_eq!(
			Balances::free_balance(&Hippocampus::account_id()),
			bank_funds - paid_a - paid_b,
		);
		assert!(Balances::free_balance(&Hippocampus::account_id()) >= ED);
		// Both families recorded some due (arrears or pay).
		assert!(paid_a + FamilyArrears::<Runtime>::get(&fa) > 0);
		assert!(paid_b + FamilyArrears::<Runtime>::get(&fb) > 0);
		// Fairness under wide total: equal work → equal floor pay (diff ≤ 1).
		let diff = paid_a.abs_diff(paid_b);
		assert!(diff <= 1, "equal MAX dues must not prefer BTreeMap order; diff={diff}");
		// Neither family should receive the entire pool alone.
		assert!(paid_a < pool_before || paid_b < pool_before || pool_before <= 1);
	});
}

/// Zero byte-blocks across all active miners: settle is a no-op (no events that
/// claim a payment, bank untouched).
#[test]
fn zero_work_settlement_is_noop() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		// Bound uid but never submitted positive stats — or zero bytes.
		submit_stats(7, 0);

		enable_payments(10_000_000_000, UNIT / 20, 10 * UNIT);
		let bank_before = Balances::free_balance(&Hippocampus::account_id());
		System::reset_events();
		settle_at(SETTLEMENT_BLOCK);

		assert_eq!(Balances::free_balance(&family), 0);
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), bank_before);
		assert!(family_paid_tokens(&family).is_none());
		// Early return on total_due==0 does not emit MinerPaymentSettled.
		assert!(miner_payment_settled().is_none());
	});
}

/// A second settlement with no new work and no arrears pays nothing.
#[test]
fn second_settlement_without_work_pays_nothing() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		submit_stats(7, 100 * GIB);

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		enable_payments(price, alpha_price, 100 * UNIT);
		settle_at(SETTLEMENT_BLOCK);
		let after_first = Balances::free_balance(&family);
		assert!(after_first > 0);

		// Zero out bytes so the next interval accrues nothing payable.
		System::set_block_number(SETTLEMENT_BLOCK);
		submit_stats(7, 0);

		System::reset_events();
		settle_at(SETTLEMENT_BLOCK * 2);
		assert_eq!(Balances::free_balance(&family), after_first);
		assert!(family_paid_tokens(&family).is_none());
		assert_eq!(FamilyArrears::<Runtime>::get(&family), 0);
	});
}

// ── Invariants ───────────────────────────────────────────────────────────────

/// Per family: `paid + arrears == due` after every settlement (value is only
/// deferred, never destroyed by the shortfall path).
#[test]
fn invariant_paid_plus_arrears_equals_due() {
	new_test_ext().execute_with(|| {
		let (fa, ca) = (account(1), account(2));
		let (fb, cb) = (account(3), account(4));
		register_miner(&fa, &ca, 1);
		register_miner(&fb, &cb, 2);
		submit_stats(1, 300 * GIB);
		submit_stats(2, 100 * GIB);

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		let elapsed = elapsed_from_genesis(SETTLEMENT_BLOCK);
		let due_a = tokens_for(300 * GIB * elapsed, price, alpha_price);
		let due_b = tokens_for(100 * GIB * elapsed, price, alpha_price);
		let total_due = due_a + due_b;
		let half = total_due / 2;
		enable_payments(price, alpha_price, half + ED);

		let pool = miner_pool();
		settle_at(SETTLEMENT_BLOCK);

		let paid_a = Balances::free_balance(&fa);
		let paid_b = Balances::free_balance(&fb);
		assert_eq!(paid_a + FamilyArrears::<Runtime>::get(&fa), due_a);
		assert_eq!(paid_b + FamilyArrears::<Runtime>::get(&fb), due_b);

		// Oracle: each pay matches payment_math::pro_rata against the snapshot pool.
		assert_eq!(
			paid_a,
			pro_rata(Tokens::new(due_a), Tokens::new(pool), Tokens::new(total_due)).get()
		);
		assert_eq!(
			paid_b,
			pro_rata(Tokens::new(due_b), Tokens::new(pool), Tokens::new(total_due)).get()
		);
	});
}

/// Σ family pays ≤ miner pool at settlement start; bank free balance ≥ ED after.
#[test]
fn invariant_sum_paid_never_exceeds_pool_and_bank_keeps_ed() {
	new_test_ext().execute_with(|| {
		let miners: Vec<(AccountId, AccountId, u32, u128)> = vec![
			(account(1), account(2), 1, 80 * GIB),
			(account(3), account(4), 2, 120 * GIB),
			(account(5), account(6), 3, 40 * GIB),
			(account(7), account(8), 4, 200 * GIB),
		];
		for (f, c, uid, bytes) in &miners {
			register_miner(f, c, *uid);
			submit_stats(*uid, *bytes);
		}

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		// Deliberate shortfall.
		enable_payments(price, alpha_price, 3 * UNIT);
		let pool = miner_pool();
		let bank_before = Balances::free_balance(&Hippocampus::account_id());

		settle_at(SETTLEMENT_BLOCK);

		let paid_sum: u128 = miners.iter().map(|(f, _, _, _)| Balances::free_balance(f)).sum();
		assert!(paid_sum <= pool);
		assert_eq!(Balances::free_balance(&Hippocampus::account_id()), bank_before - paid_sum);
		assert!(Balances::free_balance(&Hippocampus::account_id()) >= ED);

		let (_, tokens_due, tokens_paid) = miner_payment_settled().expect("settled");
		assert_eq!(tokens_paid, paid_sum);
		assert!(tokens_paid <= tokens_due);
	});
}

/// Accrual byte_blocks is cleared only when the converted token amount is
/// non-zero; dust is preserved (composition with the dust unit test).
#[test]
fn invariant_accrual_consumed_iff_tokens_nonzero() {
	new_test_ext().execute_with(|| {
		// Case 1: payable → consumed.
		let (f1, c1) = (account(1), account(2));
		register_miner(&f1, &c1, 1);
		submit_stats(1, 100 * GIB);
		enable_payments(10_000_000_000, UNIT / 20, 100 * UNIT);
		settle_at(SETTLEMENT_BLOCK);
		assert_eq!(MinerAccruals::<Runtime>::get(1).expect("e").byte_blocks, 0);
		assert!(Balances::free_balance(&f1) > 0);

		// Case 2: dust → preserved. Seed accrual directly and zero live stats so
		// settle-time integrate does not grow the dust under test.
		let (f2, c2) = (account(3), account(4));
		register_miner(&f2, &c2, 2);
		Arion::set_miner_price(RuntimeOrigin::signed(admin()), 1).expect("price");
		pallet_credits::AlphaPrice::<Runtime>::put(UNIT / 20);
		let dust_bb = 28_799u128; // 1 byte × (2*SETTLEMENT − 1); floors to 0 tokens
		assert_eq!(tokens_for(dust_bb, 1, UNIT / 20), 0);
		pallet_arion::MinerStatsByUid::<Runtime>::insert(
			2u32,
			MinerStats { shard_data_bytes: 0, ..Default::default() },
		);
		MinerAccruals::<Runtime>::insert(
			2u32,
			pallet_arion::MinerAccrual {
				byte_blocks: dust_bb,
				last_block: (SETTLEMENT_BLOCK * 2).into(),
			},
		);
		System::reset_events();
		settle_at(SETTLEMENT_BLOCK * 2);
		assert_eq!(
			MinerAccruals::<Runtime>::get(2).expect("dust entry").byte_blocks,
			dust_bb,
			"zero-token settle must not consume dust accrual"
		);
		assert_eq!(Balances::free_balance(&f2), 0);
	});
}

/// TUB / pending refunds are not miner-spendable: pool = available − TUB − pending.
#[test]
fn invariant_miner_pool_excludes_tub_and_pending_refunds() {
	new_test_ext().execute_with(|| {
		let sudo = account(11);
		let user = account(12);
		let authority = account(10);
		Credits::add_authority(RuntimeOrigin::root(), authority.clone()).expect("auth");
		pallet_marketplace::SudoKey::<Runtime>::put(Some(sudo.clone()));
		let _ = Balances::deposit_creating(&sudo, 100 * UNIT);

		Marketplace::deposit(
			RuntimeOrigin::signed(authority),
			user,
			5 * UNIT,
			3 * UNIT,
			false,
			None,
		)
		.expect("deposit");
		// Grant 2 UNIT pure miner budget on top of 3 UNIT TUB.
		let funder = account(30);
		let _ = Balances::deposit_creating(&funder, 10 * UNIT);
		Hippocampus::deposit(
			RuntimeOrigin::signed(funder),
			2 * UNIT,
			pallet_hippocampus::DepositType::Grant,
		)
		.expect("grant");
		// Pending refund wall.
		pallet_marketplace::PendingSudoRefunds::<Runtime>::put(UNIT / 2);

		let free = Balances::free_balance(&Hippocampus::account_id());
		// 3 TUB + 2 grant = 5 UNIT (+ possible ED bookkeeping on bank create).
		let tub = pallet_marketplace::TotalUndistributedBacking::<Runtime>::get();
		let pending = pallet_marketplace::PendingSudoRefunds::<Runtime>::get();
		assert_eq!(tub, 3 * UNIT);
		assert_eq!(pending, UNIT / 2);

		let pool = miner_pool();
		let expected = free.saturating_sub(ED).saturating_sub(tub).saturating_sub(pending);
		assert_eq!(pool, expected, "adapter must wall TUB and pending refunds");
		// Grant was 2 UNIT; after ED + half-UNIT pending the miner pool is smaller.
		assert!(pool < 2 * UNIT, "TUB and pending must reduce the miner pool");
		assert_eq!(pool, 2 * UNIT - ED - pending);
	});
}

/// Whitelist + full pool: hippocampus TotalPaidOut increases by exactly the
/// settled tokens_paid, and only the arion requester is charged.
#[test]
fn invariant_hippocampus_accounting_matches_settlement() {
	new_test_ext().execute_with(|| {
		let (fa, ca) = (account(1), account(2));
		let (fb, cb) = (account(3), account(4));
		register_miner(&fa, &ca, 1);
		register_miner(&fb, &cb, 2);
		submit_stats(1, 100 * GIB);
		submit_stats(2, 100 * GIB);

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		enable_payments(price, alpha_price, 100 * UNIT);

		assert_eq!(pallet_hippocampus::TotalPaidOut::<Runtime>::get(), 0);
		settle_at(SETTLEMENT_BLOCK);

		let (_, _, tokens_paid) = miner_payment_settled().expect("settled");
		assert_eq!(pallet_hippocampus::TotalPaidOut::<Runtime>::get(), tokens_paid);
		assert_eq!(
			pallet_hippocampus::TotalPaidByRequester::<Runtime>::get(Arion::account_id()),
			tokens_paid
		);
		assert_eq!(Balances::free_balance(&fa) + Balances::free_balance(&fb), tokens_paid);
	});
}

/// After a shortfall, refilling the bank and settling again clears arrears
/// exactly (no double-pay of the already-paid share).
#[test]
fn invariant_arrears_clear_without_double_pay() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		submit_stats(7, 100 * GIB);

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		let elapsed = elapsed_from_genesis(SETTLEMENT_BLOCK);
		let due = tokens_for(100 * GIB * elapsed, price, alpha_price);
		let half = due / 2;
		enable_payments(price, alpha_price, half + ED);
		settle_at(SETTLEMENT_BLOCK);

		let paid_first = Balances::free_balance(&family);
		let arrears = FamilyArrears::<Runtime>::get(&family);
		assert_eq!(paid_first + arrears, due);
		assert!(arrears > 0);

		// Stop further accrual for a clean arrears-only second settle.
		System::set_block_number(SETTLEMENT_BLOCK);
		submit_stats(7, 0);
		// One more block of the old bytes was integrated at the zeroing submit;
		// settle at 2× will also integrate 0-byte interval from last_block.
		// Fund exactly the remaining arrears (+ ED already in bank).
		let _ = Balances::deposit_creating(&Hippocampus::account_id(), arrears + UNIT);

		settle_at(SETTLEMENT_BLOCK * 2);
		// May include a tiny extra from the one-block tail at zeroing; the
		// critical invariant is arrears are gone and we never paid more than
		// due + any post-first-settle accrual.
		assert_eq!(FamilyArrears::<Runtime>::get(&family), 0);
		assert!(Balances::free_balance(&family) >= due);
		// No double counting of the first half: total ≤ due + one-block dust tail.
		let tail = tokens_for(100 * GIB, price, alpha_price); // one block at submit
														// Between SETTLEMENT and 2*SETTLEMENT with 0 bytes: no further accrual
														// after the zeroing submit at SETTLEMENT_BLOCK (last_block updated).
		assert!(Balances::free_balance(&family) <= due + tail);
	});
}

// --- #79: bounded settlement walk + departed-family debt ledger -------------

/// When a family leaves with unpaid arrears, the debt is not dropped: it moves
/// to `DepartedFamilyArrears` (so the live `FamilyArrears` map holds only active
/// families — the #79 bound), and a later settlement pays it down from bank
/// surplus, in free balance (no bond).
#[test]
fn departed_family_debt_is_preserved_and_paid_from_later_surplus() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		submit_stats(7, 100 * GIB);

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		let elapsed = SETTLEMENT_BLOCK as u128 - 1;
		let due = tokens_for(100 * GIB * elapsed, price, alpha_price);

		// Starve the bank so the family is only partly paid and carries arrears.
		enable_payments(price, alpha_price, due / 2 + ED);
		settle_at(SETTLEMENT_BLOCK);
		let arrears = FamilyArrears::<Runtime>::get(&family);
		assert!(arrears > 0, "shortfall leaves arrears");
		let paid_so_far = Balances::free_balance(&family);
		// The active-path partial payment above was bonded as stake; the departed
		// payout later must NOT add to that stake (it pays free balance).
		let staked_before = staking_ledger_active(&family);

		// The family leaves: deregister its only child → family goes inactive.
		System::set_block_number(SETTLEMENT_BLOCK + 1);
		Arion::deregister_child(RuntimeOrigin::signed(family.clone()), child.clone())
			.expect("deregister");

		// Live arrears cleared; the debt is preserved in the departed ledger.
		assert_eq!(FamilyArrears::<Runtime>::get(&family), 0, "not in the live arrears map");
		assert_eq!(
			DepartedFamilyArrears::<Runtime>::get(&family),
			arrears,
			"moved to the departed-debt ledger"
		);

		// Refill the bank; the next settlement pays the departed debt in full.
		let _ = Balances::deposit_creating(&Hippocampus::account_id(), arrears + UNIT);
		settle_at(2 * SETTLEMENT_BLOCK);

		assert_eq!(DepartedFamilyArrears::<Runtime>::get(&family), 0, "departed debt cleared");
		assert_eq!(
			Balances::free_balance(&family),
			paid_so_far + arrears,
			"paid the full remaining debt"
		);
		// Paid in free balance — the departed payout adds nothing to the stake
		// the family held from its earlier active payout.
		assert_eq!(
			staking_ledger_active(&family),
			staked_before,
			"departed payout is not bonded"
		);
	});
}

/// The departed-debt payout is a bounded slice per tick: with the ledger holding
/// far more rows than `MaxDepartedPayoutsPerBlock` (10) and the bank flush, each
/// settlement clears at most 10, and the cursor drains the rest over later ticks.
/// This is the weight bound #79 requires — the hook cannot walk the whole map.
#[test]
fn departed_payouts_are_capped_per_tick_and_drain_over_time() {
	new_test_ext().execute_with(|| {
		// 25 departed families, each owed an amount comfortably above ED, and no
		// active children anywhere.
		for i in 0..25u8 {
			DepartedFamilyArrears::<Runtime>::insert(account(100 + i), 10 * UNIT);
		}
		enable_payments(10_000_000_000, UNIT / 20, 10_000 * UNIT);

		let remaining = || DepartedFamilyArrears::<Runtime>::iter().count();

		settle_at(SETTLEMENT_BLOCK);
		assert_eq!(remaining(), 15, "at most 10 paid in one tick");

		settle_at(2 * SETTLEMENT_BLOCK);
		assert_eq!(remaining(), 5, "10 more on the next tick");

		settle_at(3 * SETTLEMENT_BLOCK);
		assert_eq!(remaining(), 0, "the cursor drains the backlog");

		// Every family was paid its full debt in free balance.
		for i in 0..25u8 {
			assert_eq!(Balances::free_balance(&account(100 + i)), 10 * UNIT);
		}
	});
}

/// v3 → v4 migration: arrears rows for families with no active children move to
/// the departed-debt ledger, while an active family's arrears stay live — so the
/// `FamilyArrears` walk is bounded by `MaxFamilies` even on a chain that already
/// accumulated stale rows, and nothing owed is dropped.
#[test]
fn migration_v4_sweeps_stale_arrears_into_the_departed_ledger() {
	new_test_ext().execute_with(|| {
		use frame_support::traits::StorageVersion;

		let active_fam = account(1);
		let inactive_fam = account(2);
		// Active family: one active child (so FamilyActiveChildren > 0) + arrears.
		register_miner(&active_fam, &account(11), 1);
		FamilyArrears::<Runtime>::insert(&active_fam, 5_000);
		// Inactive family: arrears but never any active children.
		FamilyArrears::<Runtime>::insert(&inactive_fam, 7_000);

		StorageVersion::new(3).put::<Arion>();
		<Arion as OnRuntimeUpgrade>::on_runtime_upgrade();

		// Active family's arrears untouched in the live map.
		assert_eq!(FamilyArrears::<Runtime>::get(&active_fam), 5_000);
		assert_eq!(DepartedFamilyArrears::<Runtime>::get(&active_fam), 0);
		// Inactive family's arrears moved, not dropped.
		assert_eq!(FamilyArrears::<Runtime>::get(&inactive_fam), 0);
		assert_eq!(DepartedFamilyArrears::<Runtime>::get(&inactive_fam), 7_000);
	});
}

/// The wholesale `deregister_family` teardown path also preserves unpaid debt:
/// it moves `FamilyArrears` into the departed-debt ledger, same as the
/// drop-to-zero path, so no fund-moving teardown drops what a family is owed.
#[test]
fn deregister_family_moves_arrears_to_the_departed_ledger() {
	new_test_ext().execute_with(|| {
		let (family, child) = (account(1), account(2));
		register_miner(&family, &child, 7);
		// A prior shortfall left this family owed.
		FamilyArrears::<Runtime>::insert(&family, 3_000);

		Arion::deregister_family(family.clone()).expect("deregister_family");

		assert_eq!(FamilyArrears::<Runtime>::get(&family), 0, "cleared from the live map");
		assert_eq!(
			DepartedFamilyArrears::<Runtime>::get(&family),
			3_000,
			"preserved in the departed ledger"
		);
		// Wholesale removal took the child registration with it.
		assert!(ChildRegistrations::<Runtime>::get(&child).is_none());
	});
}

/// The #79 bound, the child side: `ChildRegistrations` may hold far more rows
/// than `MaxChildrenTotal` active entries (unbonding rows linger until
/// `claim_unbonded`), but settlement walks `FamilyChildren` — the active index —
/// so those extra rows are never touched and never leak into a payout, however
/// many there are.
#[test]
fn settlement_does_not_walk_unbonding_rows_beyond_the_active_set() {
	new_test_ext().execute_with(|| {
		let family = account(1);
		let active = account(2);
		register_miner(&family, &active, 1);
		submit_stats(1, 100 * GIB);

		// 50 Unbonding rows left in `ChildRegistrations` with stale uid bindings
		// and fat accruals — expensive if the settlement ever walked them. They
		// are not in `FamilyChildren`, so the bounded walk cannot reach them.
		for i in 0..50u32 {
			let c = account((100 + i) as u8);
			register_miner_with_status(&family, &c, 1_000 + i, ChildStatus::Unbonding);
			ChildMinerUid::<Runtime>::insert(&c, 1_000 + i);
			submit_stats(1_000 + i, 500 * GIB);
		}

		let price = 10_000_000_000_u128;
		let alpha_price = UNIT / 20;
		enable_payments(price, alpha_price, 100 * UNIT);
		settle_at(SETTLEMENT_BLOCK);

		// Only the single active child's due is paid; none of the 50 stale rows.
		let due = tokens_for(100 * GIB * (SETTLEMENT_BLOCK as u128 - 1), price, alpha_price);
		assert_eq!(Balances::free_balance(&family), due, "only the active child is paid");
		assert_eq!(FamilyArrears::<Runtime>::get(&family), 0);
	});
}
