# hippius-pq

Command-line tool for post-quantum (ML-DSA-65) accounts using the bind-in-place design in #96. It's a developer and testing tool; operators normally use `tools/pq-js`.

```
hippius-pq [--url http://127.0.0.1:9944] <command>
  pq-key      --pq-seed S                         print the ML-DSA-65 public key
  bind        --suri //Bob --pq-seed S            bind the key to the account (signed with sr25519)
  transfer    --suri //Bob --to X --amount N      sr25519 transfer
  pq-transfer --account X --pq-seed S --to Y --amount N   ML-DSA-65 transfer
  status      --account X                         balance, nonce, bound or not
  rotate      --account X --pq-seed OLD --new-pq-seed NEW         replace the ML-DSA key
  pq-add-proxy   --account X --pq-seed S --delegate Y             add an Any proxy (ML-DSA signed)
  proxy-transfer --suri //Dave --real X --to Y --amount N         transfer via proxy.proxy (sr25519)
```

Signing rules:
- **Classical** signers sign SCALE `(call, extra, additional_signed)`, or its blake2_256 hash when it is over 256 bytes (standard Substrate).
- **ML-DSA-65** signs the same bytes in full, never hashed, with context `hippius/pq/tx/v1`.
- The **bind proof** is an ML-DSA-65 signature over SCALE `(genesis_hash, account)` with context `hippius/pq/bind/v1`.

`--pq-seed` takes:
- a secret URI (mnemonic or `//Alice`, with paths and `///password`): the key is derived the way wallets do (WALLET-SPEC.md, v2). A raw `0x…` hex seed has no deterministic PQ key: use `raw:0x…` with a random seed.
- `raw:0x…`: 32 bytes used directly as the ML-DSA key-generation seed. Use this to restore a `randomPqKey()` backup from tools/pq-js.
- `env:NAME`: any of the above, read from environment variable `NAME`, so the secret isn't on the command line (or in shell history and `ps`).
- `dev:anything`: blake2_256 of the string. It's guessable, so only use it on local test chains.

## End-to-end test on a local chain

```
cargo build --release -p hippius -p hippius-pq-cli
./target/release/hippius --chain development --alice --auto-insert-keys --tmp --rpc-port 9944 --rpc-cors all --node-key 0000000000000000000000000000000000000000000000000000000000000001
tools/pq-cli/e2e.sh
```

`e2e.sh` checks, on a real node through RPC and the transaction pool:
1. Alice funds Bob with an sr25519 transfer.
2. Bob sends classically before binding.
3. Bob can't use ML-DSA before binding.
4. Bob binds his ML-DSA-65 key.
5. Bob sends with ML-DSA-65.
6. Bob's sr25519 key is then rejected.
7. A different ML-DSA key is rejected.
8. A classical proxy can't act for bound Bob. The CLI checks that funds didn't move: the call is included and fails on dispatch with `proxy.DelegateNotPostQuantum`.
9. Bob rotates his ML-DSA key, and only the new one works.
10. Unbound accounts are unaffected.

`pjs-check.mjs` (needs `npm install @polkadot/api`) decodes recent blocks, including PQ-signed ones, with stock polkadot.js and sends a normal sr25519 transfer as a wallet would.

Result 2026-12-11 (`--chain development`, polkadot.js 17.0.2): e2e 8/8 passed. After adding the delegate rule and rotation: 13/13. polkadot.js decoded all blocks, including the 3,396-byte ML-DSA transfer, from metadata alone, and its own transfer was included.
