# @hippius/pq-signer

Post-quantum (ML-DSA-65) keys and a polkadot.js signer for Hippius accounts. Not published.

```js
import { PqSigner, bindPqKeyTx, derivePqKey } from '@hippius/pq-signer';

const pqKey = derivePqKey(suri, { type: pair.type }); // same secret URI as the account: no new backup

// Once, signed with the account's classical key:
await bindPqKeyTx(api, pair, pqKey).signAndSend(pair);

// From then on, every transaction goes through the PQ signer:
await api.tx.balances.transferKeepAlive(dest, amount).signAndSend(pair.address, { signer: new PqSigner(api, pair.address, pqKey) });
```

## Key derivation

```
pq_root = PBKDF2-HMAC-SHA512(BIP-39 entropy, "hippius-pq-root-v2" ‖ u32le(len(password)) ‖ password, 2048)[0..32]
seed    = blake2b-256("hippius/pq/keygen/v2" ‖ pq_root ‖ for each junction: [hard ? 1 : 0] ‖ chain code)
(publicKey, secretKey) = ML-DSA-65.KeyGen(seed)          // FIPS 204, from the 32-byte seed
```

- `pq_root` comes from the mnemonic's entropy with its own salt, not from the mini-secret any classical key is made from, so breaking a classical key from the same mnemonic (sr25519, ed25519 or ecdsa) doesn't reveal it. `//Alice` means the dev phrase.
- sr25519, ed25519 and ecdsa accounts with a mnemonic. A raw `0x` hex seed or an `ethereum` account throws: use `randomPqKey()` for those.
- A node's `hips` account must stay bound to the key derived from its keystore secret URI, because the node derives that key to sign its reports. Never bind or rotate a node account to any other key (for example `randomPqKey()`): the node would stop sending its offchain transactions.
- Every derivation path (`//hippius//1`) gives a different PQ key.
- `tools/pq-cli` uses the same derivation. Both have the same test vectors (`test/derive.test.js`, `tools/pq-cli/src/main.rs`).

Accounts that exist only as a polkadot.js JSON keystore don't hold the mnemonic. For them the wallet uses `randomPqKey()` and the user backs up the 32-byte `seed` it returns; `pqKeyFromSeed(seed)` restores the key.

Binding holds a deposit (`PqKeys::BindDeposit`, 1 UNIT on mainnet) for the key's ~2 KB of state, so the account needs that much free balance. There is no unbind, so the deposit stays held; root recovery (`force_set_pq_key`) takes none.

## Services

`ensureBound(api, pair, pqKey)` is meant to run on every start of a service. The first time it binds the key, signed with the classical key. After that it only checks the binding and returns the `PqSigner`. It throws if the account is bound to a different key. validator-executor uses it behind `PQ_AUTO_BIND` (#97).

## Signing as a bound account: `send.mjs` (sudo, council, admins)

The polkadot.js extension can't sign ML-DSA, so a bound account signs here instead. The secret URI comes from `PQ_SURI` or a hidden prompt, never from the command line. Every send prints the decoded call and asks before signing (`--yes` skips that).

```bash
npm run send -- status   --url <ws>                 # address, sudo?, balance, bound or not
npm run send -- bind     --url <ws>                 # one time: bind the PQ key (1 UNIT deposit, no unbind)
npm run send -- call     0x…  --url <ws>            # any call, as encoded call data
npm run send -- set-code runtime.wasm --url <ws>    # sudo runtime upgrade
```

For `call`, build the call in polkadot.js Apps (Developer > Extrinsics, e.g. `sudo.sudo(...)`), copy its **encoded call data**, and paste it here. Before binding, the same commands sign classically.

### Runbook: sudo (decided 2026-12-14)

Sudo stays classical (no multisig) until the external audit passes. After that:

1. Rehearse on a dev chain or testnet: `bind`, then `set-code` with the next runtime, then a `call`.
2. On mainnet, run `status` with the sudo secret URI. It must say `(sudo key)` and `not bound`.
3. Run `bind`. From then on the extension can no longer sign for sudo, and classical sudo transactions are rejected.
4. Do every sudo action with `call` / `set-code`. Keep the secret URI backed up: it derives both keys.

Council members and admin accounts follow the same steps after the audit.

## Readiness report (Phase 9)

```bash
npm run report -- wss://rpc.hippius.network            # human-readable
npm run report -- wss://rpc.hippius.network --json     # for dashboards and alerts
```

Read-only. It says whether the classical freeze is safe, and why not if it isn't. Ready needs all three:
- **Every account that must keep working is bound:**
  - sudo, council, and session and staking validators (active or waiting), with their controllers;
  - the owner of every registered node that isn't degraded (its node's off-chain worker signs reports with that key; `--all` lists them);
  - the pallets' service and admin lists: marketplace (including its sudo key and subscription canceller), arion, compute-scoring, alpha-bridge, hippocampus, registration and metagraph;
  - the proxies of all of these.

  Each unbound one is listed with its role. If a role list can't be read (renamed or removed), the report says NOT READY.
- **Bound accounts hold at least `--min-value` % of the bindable value** (default 99). Pallet accounts (`modl…`) and sealed accounts can't bind, so they don't count. Pass `--exclude <file>` (one address per line) for other keyless accounts not sealed yet (better: seal them, below).
- **At least `--min-active` % of active accounts are bound** (default 95). Active means it has sent a transaction and holds at least 1 UNIT.

It also reports the share of stake bonded by bound stashes, and the largest unbound accounts, including cold storage (nonce 0). It reads large maps a page at a time, so it is safe to run against the public RPC.

**EVM funds:** EVM-mapped accounts can't bind, and the freeze stops Ethereum transactions. Funds held by EVM accounts are stuck from the freeze until an EVM migration path exists. Decide on that before turning the freeze on.

The recovery path that exists today is one root call per account:
1. The owner makes an ML-DSA-65 key (`randomPqKey()`, or pq-cli) and a bind proof for the mapped account, `0x…` → its `HashedAddressMapping` SS58 address.
2. Root sends `utility.batchAll([pqKeys.unsealAccounts([mapped]), pqKeys.forceSetPqKey(mapped, public, proof)])`, with `proof` from `forceSetProof(api, mapped, key)` (mapped accounts are sealed on their first Ethereum transaction). The proof means root can't set a key the owner doesn't hold.
3. The owner moves the funds out with a PQ-signed substrate transaction from the mapped account (`balances.transferKeepAlive` to their bound account).

The owner has to prove they own the `0x…` address before root acts, for example a signed message checked off-chain.

## Sealed (keyless) accounts

Pure proxies, multisig and `as_derivative` accounts and EVM-mapped accounts have no key, but their IDs can be valid sr25519/ed25519 points, so a large quantum computer could find a key for one and sign as it (or bind its own PQ key first). Sealed accounts (`pqKeys.sealed`) accept no signature at all and can't bind; proxies, multisig approvals and EVM calls still work. The runtime seals:

- a pure proxy when `proxy.createPure` makes it;
- a multisig or `as_derivative` account when a signed extrinsic first acts through it (also inside `utility` batches and `proxy.proxy`; at most 4 per extrinsic);
- an EVM-mapped account on its first Ethereum transaction.

Keyless accounts made earlier and not used since should be sealed by root before the freeze: `pqKeys.sealAccounts([…])` (up to 256 per call). `pqKeys.unsealAccounts` undoes a mistake.

## What gets signed

ML-DSA-65, with context `hippius/pq/tx/v1`, over the full SCALE `(call, extra, additional_signed)`. Unlike sr25519, it is never hashed when over 256 bytes. The signature is the runtime's `ExtrinsicSignature::MlDsa65`: `0x03`, compact length, then the 3,309 signature bytes. Bind proofs sign SCALE `(genesis_hash, account)` with context `hippius/pq/bind/v2`. Rotate and force-set proofs sign `(genesis_hash, account, blake2-256(current key))` (zeros if none) with `hippius/pq/rotate/v1` and `hippius/pq/force-set/v1`, so each works only for its own operation and only against the key bound when it was made.

## Tests

```bash
npm install
npm test                 # derivation vectors, sign/verify
npm run e2e              # against a local dev chain, see tools/pq-cli/README.md for the node command
```

`e2e.mjs` funds //Ferdie, binds its derived key and checks:
- classical signatures are refused once bound;
- PQ transfers, 2 KB payloads and `utility.batchAll` go through `PqSigner`;
- a wrong key is refused;
- rotation works.

It also runs `ensureBound` for //Eve: the first start binds, a restart doesn't bind again, and a different key is refused.

Browser extensions (polkadot.js extension, Talisman, SubWallet) can't sign ML-DSA themselves. Apps that hold the secret URI can use this signer; extension users need upstream support or a Hippius wallet.
