// End-to-end test of @hippius/pq-signer against a local dev chain (see tools/pq-cli/README.md
// for the node command). Uses //Ferdie so it doesn't collide with tools/pq-cli/e2e.sh (//Bob).
//
//   node e2e.mjs [ws://127.0.0.1:9944]

import { ApiPromise, Keyring, WsProvider } from '@polkadot/api';
import { u8aEq, u8aToHex } from '@polkadot/util';
import { PqSigner, bindPqKeyTx, boundPqKey, derivePqKey, ensureBound, rotatePqKeyTx } from './src/index.js';

const api = await ApiPromise.create({ provider: new WsProvider(process.argv[2] ?? 'ws://127.0.0.1:9944'), noInitWarn: true });
const keyring = new Keyring({ type: 'sr25519' });
const ferdie = keyring.addFromUri('//Ferdie');
const charlie = keyring.addFromUri('//Charlie');
const UNIT = 10n ** 18n;

let failed = 0;
const check = (ok, what) => {
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${what}`);
  if (!ok) failed++;
};

// Sends and waits for inclusion. Resolves { ok, error }: `ok` is false if the pool refused the
// transaction or it was included but failed.
function send(tx, account, options = {}) {
  return new Promise((resolve) => {
    let unsub;
    tx.signAndSend(account, options, ({ status, dispatchError }) => {
      if (!status.isInBlock) return;
      unsub?.();
      if (!dispatchError) return resolve({ ok: true });
      const error = dispatchError.isModule ? (({ section, name }) => `${section}.${name}`)(api.registry.findMetaError(dispatchError.asModule)) : dispatchError.toString();
      resolve({ ok: false, error });
    })
      .then((u) => (unsub = u))
      .catch((e) => resolve({ ok: false, error: e.message }));
  });
}

const free = async (who) => (await api.query.system.account(who)).data.free.toBigInt();

const pqKey = derivePqKey('//Ferdie', { type: 'sr25519' });
const pq = new PqSigner(api, ferdie.address, pqKey);

if (await boundPqKey(api, ferdie.address)) {
  console.log('//Ferdie is already bound: restart the dev chain (--tmp) and run again');
  process.exit(1);
}

// 0. Fund Ferdie from Alice (dev accounts other than Alice start empty on --chain development).
const alice = keyring.addFromUri('//Alice');
check((await send(api.tx.balances.transferKeepAlive(ferdie.address, 1000n * UNIT), alice)).ok, 'fund //Ferdie from //Alice');

// 1. Before binding, Ferdie is an ordinary classical account.
check((await send(api.tx.balances.transferKeepAlive(charlie.address, UNIT), ferdie)).ok, 'classical transfer before binding');

// 2. Bind the PQ key derived from Ferdie's own secret URI.
const bind = await send(bindPqKeyTx(api, ferdie, pqKey), ferdie);
check(bind.ok, `bind ML-DSA-65 key${bind.error ? ` (${bind.error})` : ''}`);
check(u8aEq((await boundPqKey(api, ferdie.address)) ?? new Uint8Array(), pqKey.publicKey), 'bound key on chain matches the derived key');

// 3. The classical key no longer works for Ferdie.
const classical = await send(api.tx.balances.transferKeepAlive(charlie.address, UNIT), ferdie);
check(!classical.ok, `classical signature rejected after binding (${classical.error})`);

// 4. A PQ-signed transfer through the polkadot.js signer interface.
let before = await free(charlie.address);
const transfer = await send(api.tx.balances.transferKeepAlive(charlie.address, 2n * UNIT), ferdie.address, { signer: pq });
check(transfer.ok && (await free(charlie.address)) - before === 2n * UNIT, `PQ transfer via PqSigner${transfer.error ? ` (${transfer.error})` : ''}`);

// 5. A payload over 256 bytes: ML-DSA must sign it whole (polkadot.js would hash it for sr25519).
const remark = await send(api.tx.system.remark(u8aToHex(new Uint8Array(2000).fill(0x42))), ferdie.address, { signer: pq });
check(remark.ok, `PQ-signed 2 KB remark${remark.error ? ` (${remark.error})` : ''}`);

// 6. Batches work like any other call.
before = await free(charlie.address);
const batch = await send(api.tx.utility.batchAll([1n, 2n].map((n) => api.tx.balances.transferKeepAlive(charlie.address, n * UNIT))), ferdie.address, { signer: pq });
check(batch.ok && (await free(charlie.address)) - before === 3n * UNIT, `PQ-signed utility.batchAll${batch.error ? ` (${batch.error})` : ''}`);

// 7. The wrong PQ key is refused.
const wrong = await send(api.tx.balances.transferKeepAlive(charlie.address, UNIT), ferdie.address, { signer: new PqSigner(api, ferdie.address, derivePqKey('//Eve', { type: 'sr25519' })) });
check(!wrong.ok, `wrong PQ key rejected (${wrong.error})`);

// 8. Rotate to the key for another path; the old key stops working, the new one works.
const newKey = derivePqKey('//Ferdie//pq//1', { type: 'sr25519' });
const rotate = await send(await rotatePqKeyTx(api, ferdie.address, newKey), ferdie.address, { signer: pq });
check(rotate.ok, `rotate PQ key${rotate.error ? ` (${rotate.error})` : ''}`);
const old = await send(api.tx.balances.transferKeepAlive(charlie.address, UNIT), ferdie.address, { signer: pq });
check(!old.ok, `old PQ key rejected after rotation (${old.error})`);
const fresh = await send(api.tx.balances.transferKeepAlive(charlie.address, UNIT), ferdie.address, { signer: new PqSigner(api, ferdie.address, newKey) });
check(fresh.ok, `new PQ key works after rotation${fresh.error ? ` (${fresh.error})` : ''}`);

// 9. ensureBound, as a service calls it on every start: binds once, then just returns a signer.
const eve = keyring.addFromUri('//Eve');
check((await send(api.tx.balances.transferKeepAlive(eve.address, 1000n * UNIT), alice)).ok, 'fund //Eve from //Alice');
const eveKey = derivePqKey('//Eve', { type: 'sr25519' });
const eveSigner = await ensureBound(api, eve, eveKey).catch((e) => e);
check(eveSigner instanceof PqSigner, `ensureBound binds on first start${eveSigner instanceof Error ? ` (${eveSigner.message})` : ''}`);
const nonce = (await api.query.system.account(eve.address)).nonce.toNumber();
const again = await ensureBound(api, eve, eveKey).catch((e) => e);
check(again instanceof PqSigner && (await api.query.system.account(eve.address)).nonce.toNumber() === nonce, 'ensureBound on restart: no second bind');
check((await send(api.tx.balances.transferKeepAlive(charlie.address, UNIT), eve.address, { signer: again })).ok, 'service signs with the signer ensureBound returned');
const mismatch = await ensureBound(api, eve, derivePqKey('//Eve//other', { type: 'sr25519' })).catch((e) => e);
check(mismatch instanceof Error, `ensureBound refuses a different key (${mismatch.message})`);

await api.disconnect();
console.log(failed ? `\n${failed} check(s) FAILED` : '\nall checks passed');
process.exit(failed ? 1 : 0);
