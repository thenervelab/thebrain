# Hippius post-quantum accounts: integration spec for wallets

**Status: draft, not yet on mainnet (thenervelab/thebrain #96). Version 1.**

This is everything a wallet (browser extension, mobile, hardware) needs to sign for a Hippius account that has a post-quantum key bound. The reference code is `src/index.js` in this package (JavaScript, `@noble/post-quantum`) and `tools/pq-cli` (Rust, `fips204`). Both produce identical keys and signatures.

## Model in one paragraph

An account keeps its SS58 address. It binds an **ML-DSA-65** (FIPS 204) public key on chain once, with a transaction it signs classically. From then on the chain accepts **only** ML-DSA-65 signatures for that account; classical signatures are rejected as a bad signature. A wallet that holds the account's seed phrase can derive the PQ key deterministically. The user needs no new backup.

## 1. Key derivation

```
mini_secret  = the 32-byte sr25519 mini-secret for the phrase and password
               (substrate-bip39: PBKDF2-HMAC-SHA512 of the BIP-39 entropy, as polkadot.js
               mnemonicToMiniSecret), or the 32 bytes of a 0x… hex seed
junction_i   = [1 if hard else 0] ‖ chain_code_i
               (chain codes exactly as polkadot.js keyExtractPath / sp-core DeriveJunction)
seed         = blake2b-256("hippius/pq/keygen/v1" ‖ mini_secret ‖ junction_1 ‖ … ‖ junction_n)
(pk, sk)     = ML-DSA-65.KeyGen_internal(seed)          FIPS 204 Algorithm 6, ξ = seed
```

- `//Alice`-style URIs are the dev phrase plus the path, as in polkadot.js.
- Hard and soft junctions both give independent keys. There is no public derivation.
- Public key: 1,952 bytes. Signature: 3,309 bytes.
- An account with no seed phrase (imported only from a JSON keystore) uses a random 32-byte `seed`. That seed is then the backup the user has to keep.
- **sr25519 and ed25519 accounts only.** Their signing scalar is a SHA-512 of the mini-secret, so breaking the classical key doesn't reveal the mini-secret. For an **ecdsa** account the mini-secret is the secp256k1 secret key itself (at the root), so breaking it would give away the PQ seed too. Wallets must not derive a PQ key for ecdsa (or Ethereum) accounts: use a random `seed` instead.
- **Node accounts** (the `hips` keystore key of a validator or miner node) must stay bound to the key derived from their keystore secret URI. The node derives that key to sign its offchain transactions. If such an account is bound or rotated to any other key (for example a random one), the node can't sign its reports any more and stops sending them.

**Test vectors** (`seed`, before KeyGen):

| Secret URI | seed |
|---|---|
| `//Alice` | `0x0b6bcd0ee31f24a8d7c5fa0712aac25eac203e4dfe58c4adf2b95ccb4e18f6e1` |
| `//Alice///pw` | `0x76a9afb2516b6a3b7d35e565ec587184c053bc846c5c3331151c1e0d84aae829` |
| `bottom drive obey lake curtain smoke basket hold race lonely fit walk` | `0x500c30f3b6b025d99f03e16fa63f5bc3af8798c39f8822dd12717c08802178f3` |
| same phrase + `//hippius//1` | `0xd363d76369a6335463a5efb7a0e049751e046f7d69436349ffdb560a4edfeb31` |

## 2. Is the account bound?

Storage `PqKeys::PqKeyOf(AccountId32) -> Option<BoundedVec<u8, 1952>>` (polkadot.js: `api.query.pqKeys.pqKeyOf(address)`).
- `None`: sign classically, as today.
- `Some(pk)`: sign with ML-DSA-65. If `pk` isn't the key the wallet derives, the wallet can't sign for this account. Say so; don't fall back to a classical signature.

## 3. Signing a transaction

The extrinsic format, signed extensions and the signed payload are unchanged from standard Substrate (extrinsic v4). Only the signature differs:

```
message   = SCALE(call) ‖ SCALE(extra) ‖ SCALE(additional_signed)
            the standard signing payload, ALWAYS IN FULL:
            no blake2-256 hashing when it is over 256 bytes
signature = ML-DSA-65.Sign(sk, message, ctx = "hippius/pq/tx/v1")
            FIPS 204 pure ML-DSA with context string; hedged or deterministic both verify
encoded   = 0x03 ‖ compact(3309) ‖ signature
            variant 3 (MlDsa65) of the chain's ExtrinsicSignature, which is
            MultiSignature's variants 0-2 unchanged plus this one; a length-prefixed vector
```

The signer field of the extrinsic is still the account's 32-byte address (`MultiAddress::Id`).

In polkadot.js terms: `registry.createType('ExtrinsicPayload', payload, { version }).toU8a({ method: true })` is the message (do **not** use `.sign()`, which hashes long payloads), and the signer's `signPayload` returns `encoded` as hex. `PqSigner` in `src/index.js` is a complete reference in about 20 lines.

The chain also rejects:
- a signature from the wrong key (bad signature);
- a classical signature from a bound account;
- after the network-wide freeze date (not set yet), any classical signature from an unbound account. That's why wallet support matters.

## 4. Binding (one time, signed classically)

```
call   = PqKeys.bind_pq_key(public: BoundedVec<u8,1952>, proof: BoundedVec<u8,3309>)
         pallet pqKeys, call index 0
proof  = ML-DSA-65.Sign(sk, genesis_hash(32) ‖ account_id(32), ctx = "hippius/pq/bind/v1")
```

- The proof shows the account holds the PQ secret key, and ties it to this chain and this account.
- Binding holds a deposit (`api.consts.pqKeys.bindDeposit`, 1 UNIT), so the account needs that much free balance.
- There is no unbind. Before binding, tell the user that this wallet (or another that supports this spec) will be the only way to sign for the account from then on.

To rotate, use `PqKeys.rotate_pq_key(public, proof)` (call index 1). It's signed with the **current** PQ key, and the proof is made with the **new** key over the same message.

## 5. What we suggest for the user experience

- **Don't bind silently.** Show the one-time screen with the deposit, "no unbind", and "keep your seed phrase".
- **After binding, sign as usual.** The user sees nothing different, apart from larger transactions (about 5.3 KB more).
- **Show "post-quantum" on the account,** read from `pqKeyOf`.

## Contact and versioning

Hippius chain team, thenervelab/thebrain. The context strings carry the version (`/v1`). A change to derivation or signing would come with new strings, and both would be accepted during a migration window.
