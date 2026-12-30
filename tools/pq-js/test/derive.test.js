// Derivation test vectors. tools/pq-cli has the same vectors: wallets in JS and Rust must
// derive identical PQ keys from the same secret URI.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { ml_dsa65 } from '@noble/post-quantum/ml-dsa.js';
import { u8aToHex } from '@polkadot/util';
import { DEV_PHRASE, TX_CONTEXT, derivePqKey, pqSeedFromSuri } from '../src/index.js';

const VECTORS = [
  ['//Alice', '0x6f98bbfe43246748259103c1546c4777f4b99e762a3cfa4b3438c2fdabcd9595'],
  ['//Alice///pw', '0x401ef46467cddb8dcd8c073aa5e3d355d1c95c6a934d05420c7fd894463c3fcf'],
  [DEV_PHRASE, '0x47f643482742e684e887c31e946750e7089a319fc7c55d7722c9f79075f8ce46'],
  [`${DEV_PHRASE}//hippius//1`, '0xe1f023a1fdf97620fc4f1a27148995c5b06d1eead02617bdad66306e6ce9d988'],
];

test('PQ seeds match the shared vectors', () => {
  for (const [suri, seed] of VECTORS) assert.equal(u8aToHex(pqSeedFromSuri(suri, { type: 'sr25519' })), seed, suri);
});

test('each path and password gives a different key', () => {
  const seeds = new Set(VECTORS.map(([s]) => u8aToHex(pqSeedFromSuri(s, { type: 'sr25519' }))));
  assert.equal(seeds.size, VECTORS.length);
});

test('derived keys sign and verify with the transaction context', () => {
  const k = derivePqKey('//Bob', { type: 'sr25519' });
  assert.equal(k.publicKey.length, 1952);
  const msg = new Uint8Array(1000).fill(7); // over 256 bytes: signed whole, never hashed
  const sig = ml_dsa65.sign(msg, k.secretKey, { context: TX_CONTEXT });
  assert.equal(sig.length, 3309);
  assert.ok(ml_dsa65.verify(sig, msg, k.publicKey, { context: TX_CONTEXT }));
  assert.ok(!ml_dsa65.verify(sig, msg, k.publicKey)); // wrong (empty) context fails
});

test('invalid secret URIs are rejected', () => {
  assert.throws(() => pqSeedFromSuri('not a real mnemonic phrase at all', { type: 'sr25519' }));
});

test('random keys restore from their 32-byte backup', async () => {
  const { randomPqKey, pqKeyFromSeed } = await import('../src/index.js');
  const k = randomPqKey();
  assert.equal(k.seed.length, 66);
  assert.deepEqual(pqKeyFromSeed(k.seed).publicKey, k.publicKey);
  assert.notDeepEqual(randomPqKey().publicKey, k.publicKey);
  assert.throws(() => pqKeyFromSeed('0x1234'));
});

test('the PQ seed comes from the mnemonic entropy, not any account key', () => {
  // ecdsa accounts with a mnemonic derive too: their secret key (the sr25519 mini-secret) is not
  // what the PQ root is made from.
  const sr = u8aToHex(pqSeedFromSuri('//Alice', { type: 'sr25519' }));
  assert.equal(u8aToHex(pqSeedFromSuri('//Alice', { type: 'ecdsa' })), sr);
  assert.equal(u8aToHex(pqSeedFromSuri('//Alice', { type: 'ed25519' })), sr);
  // Raw hex seeds have no entropy: random PQ key instead.
  assert.throws(() => pqSeedFromSuri(`0x${'11'.repeat(32)}`, { type: 'sr25519' }), /randomPqKey/);
  assert.throws(() => pqSeedFromSuri(`0x${'11'.repeat(32)}//1`, { type: 'sr25519' }), /randomPqKey/);
  // The type is required: no silent default.
  assert.throws(() => derivePqKey('//Alice'), /key type/);
  assert.throws(() => derivePqKey('//Alice', { type: 'ethereum' }), /randomPqKey/);
});

test('rotate and force-set proofs sign genesis ‖ account ‖ blake2(current key)', async () => {
  const { replaceMessage, bindMessage } = await import('../src/index.js');
  const { blake2AsU8a } = await import('@polkadot/util-crypto');
  const genesis = `0x${'ab'.repeat(32)}`;
  const address = '5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY';
  const current = new Uint8Array(1952).fill(7);
  const msg = replaceMessage(genesis, address, current);
  assert.equal(msg.length, 96);
  assert.deepEqual(msg.slice(0, 64), bindMessage(genesis, address));
  assert.deepEqual(msg.slice(64), blake2AsU8a(current, 256));
  assert.deepEqual(replaceMessage(genesis, address, null).slice(64), new Uint8Array(32));
});
