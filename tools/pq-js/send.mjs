// Sign and submit transactions with a post-quantum (ML-DSA-65) key: the tool for accounts, such
// as sudo, whose wallet (the polkadot.js extension) can't sign ML-DSA.
//
//   node send.mjs status   [--url <ws>]
//   node send.mjs bind     [--url <ws>]              bind the PQ key (signed classically, once)
//   node send.mjs call     <0x encoded call> [--url <ws>]
//   node send.mjs set-code <runtime.wasm>  [--url <ws>]   sudo runtime upgrade
//
// The secret URI (seed phrase, optionally //path) comes from PQ_SURI or a hidden prompt, never
// from the command line. Every send prints the decoded call and asks for confirmation (skip
// with --yes). `call` takes the "encoded call data" polkadot.js Apps shows under Developer >
// Extrinsics, so any call (sudo.sudo(...), utility.batch(...)) can be built there and signed here.

import { readFileSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { ApiPromise, Keyring, WsProvider } from '@polkadot/api';
import { u8aEq, u8aToHex } from '@polkadot/util';
import { cryptoWaitReady } from '@polkadot/util-crypto';
import { PqSigner, bindPqKeyTx, boundPqKey, derivePqKey, sendAndWait } from './src/index.js';

const args = process.argv.slice(2);
const opt = (name) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
};
const positional = args.filter((a, i) => !a.startsWith('--') && args[i - 1] !== '--url');
const [cmd, target] = positional;
const url = opt('--url') ?? 'ws://127.0.0.1:9944';
const yes = args.includes('--yes');

function usage(msg) {
  if (msg) console.error(msg);
  console.error('usage: node send.mjs <status|bind|call <0x…>|set-code <file.wasm>> [--url <ws>] [--yes]');
  process.exit(2);
}
if (!['status', 'bind', 'call', 'set-code'].includes(cmd)) usage();

/** Reads a line without echoing it (for the secret URI). */
function ask(question, hidden = false) {
  const rl = createInterface({ input: process.stdin, output: process.stdout, terminal: true });
  // Hidden: print the question once, then nothing (readline may redraw "question + input" on
  // backspace or cursor keys, which would echo the secret).
  if (hidden) {
    let shown = false;
    rl._writeToOutput = (s) => {
      if (!shown && s === question) {
        shown = true;
        rl.output.write(s);
      }
    };
  }
  return new Promise((resolve) => rl.question(question, (a) => (rl.close(), hidden && process.stdout.write('\n'), resolve(a.trim()))));
}

async function confirm(what) {
  console.log(what);
  if (yes) return;
  if ((await ask('Sign and submit? [y/N] ')).toLowerCase() !== 'y') {
    console.log('Cancelled.');
    process.exit(1);
  }
}

await cryptoWaitReady();
const suri = process.env.PQ_SURI || (await ask('Secret URI (seed phrase): ', true));
if (!suri) usage('No secret URI given (set PQ_SURI or type it at the prompt).');
const pair = new Keyring({ type: 'sr25519' }).addFromUri(suri);
const pqKey = derivePqKey(suri, { type: pair.type });
const api = await ApiPromise.create({ provider: new WsProvider(url), noInitWarn: true });
if (!api.tx.pqKeys) usage(`${url} has no PQ keys pallet`);

const bound = await boundPqKey(api, pair.address);
const matches = bound && u8aEq(bound, pqKey.publicKey);
const sudo = api.query.sudo ? (await api.query.sudo.key()).toString() : '';
const free = (await api.query.system.account(pair.address)).data.free.toBigInt();
const UNIT = 10n ** BigInt(api.registry.chainDecimals[0] ?? 18);

console.log(`chain    ${url} (spec ${api.runtimeVersion.specVersion})`);
console.log(`account  ${pair.address}${pair.address === sudo ? '  (sudo key)' : ''}`);
console.log(`balance  ${(Number(free / (UNIT / 1000n)) / 1000).toLocaleString('en-US')} UNIT free`);
console.log(`PQ key   ${matches ? 'bound (signs post-quantum)' : bound ? 'bound to a DIFFERENT key: this secret URI cannot sign' : 'not bound (signs classically)'}`);

let tx;
if (cmd === 'status') {
  await api.disconnect();
  process.exit(0);
} else if (cmd === 'bind') {
  if (bound) usage('Already bound.');
  const deposit = api.consts.pqKeys.bindDeposit.toBigInt();
  await confirm(
    `\nBind the ML-DSA-65 key derived from this secret URI to ${pair.address}.\n` +
      `- From now on this account accepts only post-quantum signatures: sign with this tool, not the browser extension.\n` +
      `- Holds a deposit of ${Number(deposit / (UNIT / 1000n)) / 1000} UNIT.\n` +
      `- There is no unbind. Keep the secret URI: it is the only backup of both keys.`,
  );
  console.log('included in', await sendAndWait(bindPqKeyTx(api, pair, pqKey), pair));
  await api.disconnect();
  process.exit(0);
} else if (cmd === 'call') {
  if (!target?.startsWith('0x')) usage('call needs the 0x… encoded call data');
  tx = api.tx(api.createType('Call', target));
} else {
  if (!target) usage('set-code needs a runtime .wasm file');
  const code = readFileSync(target);
  tx = api.tx.sudo.sudoUncheckedWeight(api.tx.system.setCode(u8aToHex(code)), { refTime: 0, proofSize: 0 });
  console.log(`\nruntime  ${target}, ${code.length.toLocaleString('en-US')} bytes`);
}

if (bound && !matches) usage('Refusing: the account is bound to a different PQ key.');
const human = tx.method.toHuman();
const summary = JSON.stringify(human, (k, v) => (typeof v === 'string' && v.length > 120 ? `${v.slice(0, 60)}… (${v.length} chars)` : v), 2);
await confirm(`\nCall:\n${summary}\n\nSigned ${matches ? 'post-quantum (ML-DSA-65)' : 'classically (sr25519)'} by ${pair.address}.`);

const signer = matches ? new PqSigner(api, pair.address, pqKey) : undefined;
const events = await new Promise((resolve, reject) => {
  tx.signAndSend(matches ? pair.address : pair, { signer }, ({ status, events, dispatchError }) => {
    if (status.isDropped || status.isInvalid || status.isUsurped) return reject(new Error(`transaction ${status.type}`));
    if (dispatchError) {
      const e = dispatchError.isModule ? api.registry.findMetaError(dispatchError.asModule) : null;
      return reject(new Error(e ? `${e.section}.${e.name}` : dispatchError.toString()));
    }
    if (status.isInBlock) {
      console.log('included in', status.asInBlock.toHex());
      resolve(events);
    }
  }).catch(reject);
});
for (const { event } of events) {
  if (event.section === 'sudo' && event.method === 'Sudid') {
    const result = event.data[0];
    console.log(result.isOk ? 'sudo call succeeded' : `sudo call FAILED: ${JSON.stringify(result.toHuman())}`);
    if (result.isErr) process.exitCode = 1;
  }
  if (event.section === 'system' && event.method === 'CodeUpdated') console.log('runtime code updated');
}
await api.disconnect();
