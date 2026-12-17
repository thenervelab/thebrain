# Hippius post-quantum accounts: integration spec for wallets

**Status: draft, not yet on mainnet (thenervelab/thebrain #96). Version 2** (v2 changed the key derivation, §1; nothing was bound on mainnet under v1).

This is everything a wallet (browser extension, mobile, hardware) needs to sign for a Hippius account that has a post-quantum key bound. The reference code is `src/index.js` in this package (JavaScript, `@noble/post-quantum`) and `tools/pq-cli` (Rust, `fips204`). Both produce identical keys and signatures.

## Model in one paragraph

An account keeps its SS58 address. It binds an **ML-DSA-65** (FIPS 204) public key on chain once, with a transaction it signs classically. From then on the chain accepts **only** ML-DSA-65 signatures for that account; classical signatures are rejected as a bad signature. A wallet that holds the account's seed phrase can derive the PQ key deterministically. The user needs no new backup.

## 1. Key derivation

```
entropy      = the BIP-39 entropy of the phrase (16–32 bytes; polkadot.js mnemonicToEntropy)
password     = the URI's ///password, UTF-8 ("" if none)
pq_root      = PBKDF2-HMAC-SHA512(entropy,
                 salt = "hippius-pq-root-v2" ‖ u32_le(len(password)) ‖ password,
                 rounds = 2048)[0..32]
junction_i   = [1 if hard else 0] ‖ chain_code_i
               (chain codes exactly as polkadot.js keyExtractPath / sp-core DeriveJunction)
seed         = blake2b-256("hippius/pq/keygen/v2" ‖ pq_root ‖ junction_1 ‖ … ‖ junction_n)
(pk, sk)     = ML-DSA-65.KeyGen_internal(seed)          FIPS 204 Algorithm 6, ξ = seed
```

- `//Alice`-style URIs are the dev phrase plus the path, as in polkadot.js.
- Hard and soft junctions both give independent keys. There is no public derivation.
- Public key: 1,952 bytes. Signature: 3,309 bytes.
- **Why from the entropy:** `pq_root` is a separate PBKDF2 of the entropy, not the sr25519 mini-secret. The mini-secret is also what an ecdsa account's secret key is made from, so breaking any classical key made from the same mnemonic (sr25519, ed25519 or ecdsa) gives nothing towards `pq_root`. sr25519, ed25519 and ecdsa accounts with a mnemonic all derive this way.
- **No deterministic key without a mnemonic.** A raw `0x…` hex seed, an account imported only from a JSON keystore, an Ethereum (BIP-44) account, or a hardware wallet that won't export the entropy uses a random 32-byte `seed` instead. That seed is then the backup the user has to keep. Browser extensions must derive inside the extension: dApps never see the entropy.
- **Node accounts** (the `hips` keystore key of a validator or miner node) must stay bound to the key the node holds: derived from their keystore secret URI, or, for a `hips` key inserted as a raw hex seed, the random seed the node made and stored in its keystore folder (file `68707172…`, key type `hpqr`; back it up with the keystore). The node signs its offchain transactions with that key. If such an account is bound or rotated to any other key, the node can't sign its reports any more and stops sending them.

**Test vectors** (`seed`, before KeyGen):

| Secret URI | seed |
|---|---|
| `//Alice` | `0x6f98bbfe43246748259103c1546c4777f4b99e762a3cfa4b3438c2fdabcd9595` |
| `//Alice///pw` | `0x401ef46467cddb8dcd8c073aa5e3d355d1c95c6a934d05420c7fd894463c3fcf` |
| `bottom drive obey lake curtain smoke basket hold race lonely fit walk` | `0x47f643482742e684e887c31e946750e7089a319fc7c55d7722c9f79075f8ce46` |
| same phrase + `//hippius//1` | `0xe1f023a1fdf97620fc4f1a27148995c5b06d1eead02617bdad66306e6ce9d988` |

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
proof  = ML-DSA-65.Sign(sk, genesis_hash(32) ‖ account_id(32), ctx = "hippius/pq/bind/v2")
```

- The proof shows the account holds the PQ secret key, and ties it to this chain and this account.
- Binding holds a deposit (`api.consts.pqKeys.bindDeposit`, 1 UNIT), so the account needs that much free balance.
- There is no unbind. Before binding, tell the user that this wallet (or another that supports this spec) will be the only way to sign for the account from then on.

A **sealed** account (`PqKeys.Sealed` has an entry; pure proxies, multisig and EVM-mapped accounts) accepts no signature, classical or PQ, and can't bind (`PqKeys::Sealed` error). Wallets should not offer to bind or sign for one.

To rotate, use `PqKeys.rotate_pq_key(public, proof)` (call index 1). It's signed with the **current** PQ key, and the proof is made with the **new** key over a different message and context:

```
proof  = ML-DSA-65.Sign(new_sk, genesis_hash(32) ‖ account_id(32) ‖ blake2b-256(current_pk), ctx = "hippius/pq/rotate/v1")
```

`current_pk` is the 1,952-byte key bound now (raw, as `PqKeyOf` returns it). A rotate proof therefore only works for this rotation: not for a bind, and not again after the key has changed. Root recovery (`force_set_pq_key`) takes the same message with `ctx = "hippius/pq/force-set/v1"` (32 zero bytes instead of the hash when nothing is bound).

## 5. What we suggest for the user experience

- **Don't bind silently.** Show the one-time screen with the deposit, "no unbind", and "keep your seed phrase".
- **After binding, sign as usual.** The user sees nothing different, apart from larger transactions (about 5.3 KB more).
- **Show "post-quantum" on the account,** read from `pqKeyOf`.

## Contact and versioning

Hippius chain team, thenervelab/thebrain. The context strings carry the version (`/v1`). A change to derivation or signing would come with new strings, and both would be accepted during a migration window.
