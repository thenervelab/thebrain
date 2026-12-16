// Derivation test vectors. tools/pq-cli has the same vectors: wallets in JS and Rust must
// derive identical PQ keys from the same secret URI.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { ml_dsa65 } from '@noble/post-quantum/ml-dsa.js';
import { u8aToHex } from '@polkadot/util';
import { DEV_PHRASE, TX_CONTEXT, derivePqKey, pqSeedFromSuri } from '../src/index.js';

const VECTORS = [
  ['//Alice', '0x0b6bcd0ee31f24a8d7c5fa0712aac25eac203e4dfe58c4adf2b95ccb4e18f6e1'],
  ['//Alice///pw', '0x76a9afb2516b6a3b7d35e565ec587184c053bc846c5c3331151c1e0d84aae829'],
  [DEV_PHRASE, '0x500c30f3b6b025d99f03e16fa63f5bc3af8798c39f8822dd12717c08802178f3'],
  [`${DEV_PHRASE}//hippius//1`, '0xd363d76369a6335463a5efb7a0e049751e046f7d69436349ffdb560a4edfeb31'],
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

test('ecdsa accounts get no deterministic PQ key', () => {
  assert.throws(() => pqSeedFromSuri('//Alice', { type: 'ecdsa' }), /randomPqKey/);
  // The type is required: no silent sr25519 default.
  assert.throws(() => derivePqKey('//Alice'), /key type/);
  assert.throws(() => derivePqKey('//Alice', { type: 'ethereum' }), /randomPqKey/);
  assert.equal(u8aToHex(pqSeedFromSuri('//Alice', { type: 'ed25519' })), u8aToHex(pqSeedFromSuri('//Alice', { type: 'sr25519' })));
});
