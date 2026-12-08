# Review: fee-free (`Pays::No`) calls

- **Date:** 2026-12-08
- **Code checked:** `main` at `b7416da`, mainnet runtime only
- **Status:** findings only, no code changed

## Summary

Every call annotated `#[pallet::weight((w, Pays::No))]` is free for **any** signed account, **including when it fails**. `pallet_transaction_payment` charges nothing up front for a static `Pays::No`, and `post_dispatch` keeps it free whatever the call returns (`PostDispatchInfo::pays_fee` returns `Pays::No` if the static info says so).

So anyone can fill blocks with failing calls at zero cost. Access checks inside the call (`ensure_root`, `ensure_is_authority`, "node is registered", etc.) only decide whether the call *succeeds*, not whether it is *paid for*. The new per-byte fee (step 1) doesn't help, because `Pays::No` skips the whole fee, length included.

## Scale

| Pallet (live in mainnet runtime) | `Pays::No` calls | Of which weight 0 |
|---|---|---|
| marketplace | 30 | 13 |
| compute-scoring | 24 | 0 |
| arion | 18 | 1 |
| registration | 12 | 11 |
| credits | 9 | 9 |
| account-profile | 7 | 7 |
| execution-unit | 2 | 2 |
| ranking (3 instances) | 1 | 1 |
| **Total** | **103** | **44** |

Counts are from single-line `weight` attributes; a few multi-line ones may be missing.

The 44 calls with weight `0` in their annotation are the worst case: they don't use block weight either, so only the block length limit bounds them (5 MiB, 75 % for normal class, so about 3.75 MiB of free junk per 6-second block). Examples:

- `registration` calls: any account can submit them free; 11 of the 12 are annotated with weight 0.
- `account-profile::set_*` (7 calls): any account; fails with `NodeNotRegistered`, free.
- root-only calls such as `marketplace::set_package_suspension` or `registration::set_whitelisted_validators`: any signed account can submit them, they fail with `BadOrigin`, and that is free too.

The pallets that ship in the workspace but not in the mainnet runtime (`ipfs`, `notifications`, `backup`) have the same pattern. `notifications::send_notification` would also be an unbounded state write for any account if it were ever enabled.

## Recommended fix

Use the standard FRAME pattern: **charge up front, refund on success.**

1. Change the static annotation to `Pays::Yes` with a real weight (benchmarked, or a conservative constant for the weight-0 calls).
2. Return `Ok(Pays::No.into())` on the success path. The call returns `DispatchResultWithPostInfo`.

Legitimate callers (validators, OCWs, registered nodes, admins) still pay nothing when the call succeeds. Failing calls pay the base fee plus the per-byte fee, about 0.0005 HIPPIUS/byte after step 1. Submitting accounts need enough free balance to cover the up-front charge, which is refunded on success.

For high-volume validator and OCW calls, also consider rejecting obviously invalid calls in the transaction pool (a `SignedExtension` check on "caller is a registered validator", for example), so they never reach a block.

## Suggested order

1. **The 44 weight-0 calls**, starting with `registration`, `account-profile` and `credits`. Any account can reach them and they use no block weight.
2. **Root/admin-only calls**: these can usually just become `Pays::Yes`. Sudo pays a negligible fee.
3. **The rest**: per-call refund on success.

This is a runtime change across 8 pallets, so it needs its own branch, tests that a failing call is charged and a successful one refunded, and a `spec_version` bump. It doesn't change the transaction format.
