// Post-quantum keys and a polkadot.js signer for Hippius accounts.
//
// - derivePqKey(suri, {type}) ML-DSA-65 key from the same secret URI (mnemonic, //path, ///password)
//                            that controls the sr25519 account, so users keep one backup.
// - bindPqKey(api, pair, k)  bind that key to the account (signed with its sr25519 key, once).
// - PqSigner                 a polkadot.js `Signer`: `tx.signAndSend(address, { signer })`.
// - ensureBound(api, pair, k) bind on first start if needed and return the PqSigner (services).
// - randomPqKey()            for accounts without a secret URI (JSON keystore only); back up `seed`.
//
// Must stay byte-for-byte in line with pallet-pq-keys and runtime/mainnet/src/pq_extrinsic.rs:
// ML-DSA signs the full SCALE payload `(call, extra, additional_signed)` (never the >256-byte
// hash polkadot.js uses for classical signatures), and the signature is the runtime's
// `ExtrinsicSignature::MlDsa65(BoundedVec)`: 0x03, compact length, 3309 signature bytes.

import { ml_dsa65 } from '@noble/post-quantum/ml-dsa.js';
import { compactAddLength, hexToU8a, isHex, stringToU8a, u8aConcat, u8aEq, u8aToHex } from '@polkadot/util';
import {
  blake2AsU8a,
  decodeAddress,
  keyExtractSuri,
  mnemonicToEntropy,
  mnemonicValidate,
  pbkdf2Encode,
} from '@polkadot/util-crypto';

export const KEYGEN_CONTEXT = stringToU8a('hippius/pq/keygen/v2');
export const PQ_ROOT_SALT = stringToU8a('hippius-pq-root-v2');
export const TX_CONTEXT = stringToU8a('hippius/pq/tx/v1');
export const BIND_CONTEXT = stringToU8a('hippius/pq/bind/v2');
export const ROTATE_CONTEXT = stringToU8a('hippius/pq/rotate/v1');
export const FORCE_SET_CONTEXT = stringToU8a('hippius/pq/force-set/v1');
export const ML_DSA_65_SIGNATURE_INDEX = 3;
export const DEV_PHRASE = 'bottom drive obey lake curtain smoke basket hold race lonely fit walk';

/**
 * The PQ root for a mnemonic: PBKDF2-HMAC-SHA512 of its BIP-39 entropy, salted with
 * "hippius-pq-root-v2" ‖ u32le(password length) ‖ password, 2048 rounds, first 32 bytes.
 * Not the sr25519 mini-secret (that is also an ecdsa account's secret key), so breaking any
 * classical key made from the same mnemonic gives nothing towards it.
 */
function pqRoot(phrase, password = '') {
  if (isHex(phrase)) {
    throw new Error('no deterministic PQ key for a raw hex seed: use randomPqKey() and back up its seed');
  }
  if (!mnemonicValidate(phrase)) throw new Error('secret URI: not a valid mnemonic');
  const pass = stringToU8a(password);
  const len = new Uint8Array(4);
  new DataView(len.buffer).setUint32(0, pass.length, true);
  return pbkdf2Encode(mnemonicToEntropy(phrase), u8aConcat(PQ_ROOT_SALT, len, pass), 2048).password.slice(0, 32);
}

/**
 * The FIPS 204 key-generation seed for a secret URI (WALLET-SPEC.md, v2):
 * blake2b-256(KEYGEN_CONTEXT ‖ pqRoot ‖ for each junction: [hard ? 1 : 0] ‖ chain code).
 *
 * `type` is the account's key type (pair.type) and is required. sr25519, ed25519 and ecdsa
 * accounts with a mnemonic derive; raw hex seeds and ethereum (BIP-44) accounts don't: use
 * randomPqKey() for those. Each derivation path gets its own PQ key.
 */
export function pqSeedFromSuri(suri, { type } = {}) {
  if (type === undefined) {
    throw new Error("pass the account's key type: derivePqKey(suri, { type: pair.type })");
  }
  if (type !== 'sr25519' && type !== 'ed25519' && type !== 'ecdsa') {
    throw new Error(`no deterministic PQ key for ${type} accounts: use randomPqKey() and back up its seed`);
  }
  // `//Alice` means the dev phrase + `//Alice`, as in polkadot.js Keyring and sp-core.
  const { phrase, password, path } = keyExtractSuri(suri.startsWith('//') ? `${DEV_PHRASE}${suri}` : suri);
  const root = pqRoot(phrase, password);
  const junctions = path.map((j) => u8aConcat(new Uint8Array([j.isHard ? 1 : 0]), j.chainCode));
  return blake2AsU8a(u8aConcat(KEYGEN_CONTEXT, root, ...junctions), 256);
}

/**
 * ML-DSA-65 key pair `{ publicKey (1952 B), secretKey }` for a secret URI. Pass the account's
 * key type (`{ type: pair.type }`): ecdsa accounts are refused (see pqSeedFromSuri).
 */
export function derivePqKey(suri, options) {
  return ml_dsa65.keygen(pqSeedFromSuri(suri, options));
}

/**
 * A random PQ key, for accounts whose secret URI isn't available (an account imported only
 * from a polkadot.js JSON keystore). `seed` (32 bytes) is the backup: `pqKeyFromSeed(seed)`
 * restores the same key. Accounts with a seed phrase should use `derivePqKey` instead.
 */
export function randomPqKey() {
  const seed = crypto.getRandomValues(new Uint8Array(32));
  return { seed: u8aToHex(seed), ...ml_dsa65.keygen(seed) };
}

/** Restores a key from the 32-byte `seed` that `randomPqKey` returned. */
export function pqKeyFromSeed(seed) {
  const bytes = hexToU8a(seed);
  if (bytes.length !== 32) throw new Error('PQ key backup must be 32 bytes');
  return ml_dsa65.keygen(bytes);
}

/** The message a bind proof signs: SCALE `(genesis_hash, account)`. */
export function bindMessage(genesisHash, address) {
  return u8aConcat(genesisHash.toU8a ? genesisHash.toU8a() : hexToU8a(genesisHash), decodeAddress(address));
}

/**
 * The message a rotate or force-set proof signs: SCALE `(genesis_hash, account,
 * blake2-256(current key))`, zeros when no key is bound. A proof only works against that key.
 */
export function replaceMessage(genesisHash, address, currentKey) {
  const current = currentKey ? blake2AsU8a(currentKey, 256) : new Uint8Array(32);
  return u8aConcat(bindMessage(genesisHash, address), current);
}

/** Proof that the holder of `pqKey` wants it bound to `address` on this chain. */
export function bindProof(api, address, pqKey) {
  return ml_dsa65.sign(bindMessage(api.genesisHash, address), pqKey.secretKey, { context: BIND_CONTEXT });
}

/** `pqKeys.bindPqKey` for `pair` (a classical keyring pair), ready to sign and send with it. */
export function bindPqKeyTx(api, pair, pqKey) {
  return api.tx.pqKeys.bindPqKey(u8aToHex(pqKey.publicKey), u8aToHex(bindProof(api, pair.address, pqKey)));
}

/** `pqKeys.rotatePqKey` to `newKey`, proved against the key bound now; sign and send it with the current key's PqSigner. */
export async function rotatePqKeyTx(api, address, newKey) {
  const current = await boundPqKey(api, address);
  const proof = ml_dsa65.sign(replaceMessage(api.genesisHash, address, current), newKey.secretKey, { context: ROTATE_CONTEXT });
  return api.tx.pqKeys.rotatePqKey(u8aToHex(newKey.publicKey), u8aToHex(proof));
}

/**
 * The proof root needs for `pqKeys.forceSetPqKey(address, newKey)` (recovery), made by the
 * holder of `newKey` against the key bound now. Hand root the public key and this proof.
 */
export async function forceSetProof(api, address, newKey) {
  const current = await boundPqKey(api, address);
  return ml_dsa65.sign(replaceMessage(api.genesisHash, address, current), newKey.secretKey, { context: FORCE_SET_CONTEXT });
}

/**
 * Makes sure `pair`'s account is bound to `pqKey`, binding it if needed, and returns a
 * PqSigner for it. Returns null when the chain has no PQ keys pallet (an older runtime): keep
 * signing classically. Throws if the account is bound to a different key, because nothing
 * this process holds could sign for it.
 */
export async function ensureBound(api, pair, pqKey) {
  if (!api.tx.pqKeys) return null;
  const bound = await boundPqKey(api, pair.address);
  if (bound && !u8aEq(bound, pqKey.publicKey)) {
    throw new Error(`${pair.address} is bound to a different PQ key; rotate it or use the matching secret`);
  }
  if (!bound) await sendAndWait(bindPqKeyTx(api, pair, pqKey), pair);
  return new PqSigner(api, pair.address, pqKey);
}

/** Signs and sends `tx`, resolving once it is in a block and rejecting if it failed. */
export function sendAndWait(tx, account, options = {}) {
  return new Promise((resolve, reject) => {
    let unsub;
    tx.signAndSend(account, options, ({ status, dispatchError }) => {
      if (status.isDropped || status.isInvalid || status.isUsurped) {
        unsub?.();
        return reject(new Error(`transaction ${status.type}`));
      }
      if (!status.isInBlock) return;
      unsub?.();
      if (!dispatchError) return resolve(status.asInBlock.toHex());
      const reason = dispatchError.isModule
        ? (({ section, name }) => `${section}.${name}`)(tx.registry.findMetaError(dispatchError.asModule))
        : dispatchError.toString();
      reject(new Error(reason));
    })
      .then((u) => (unsub = u))
      .catch(reject);
  });
}

/** The bound ML-DSA public key of `address`, or null. */
export async function boundPqKey(api, address) {
  const key = await api.query.pqKeys.pqKeyOf(address);
  return key.isSome ? key.unwrap().toU8a(true) : null;
}

/**
 * polkadot.js `Signer` for one bound account. Signs the full transaction payload with ML-DSA-65
 * and hands back the runtime's `ExtrinsicSignature::MlDsa65`.
 */
export class PqSigner {
  #api;
  #address;
  #key;
  #id = 0;

  constructor(api, address, pqKey) {
    this.#api = api;
    this.#address = address;
    this.#key = pqKey;
  }

  async signPayload(payload) {
    if (payload.address !== this.#address) throw new Error(`PqSigner holds the key for ${this.#address} only`);
    const extrinsicPayload = this.#api.registry.createType('ExtrinsicPayload', payload, { version: payload.version });
    // `{ method: true }`: the call's bytes without a length prefix, then extra and additional
    // signed, exactly SCALE `(call, extra, additional_signed)`. Not `.sign()`, which hashes
    // payloads over 256 bytes.
    const message = extrinsicPayload.toU8a({ method: true });
    const sig = ml_dsa65.sign(message, this.#key.secretKey, { context: TX_CONTEXT });
    // `MlDsa65(PqSignature)`: the enum index, then the BoundedVec (compact length + bytes).
    const encoded = u8aConcat(new Uint8Array([ML_DSA_65_SIGNATURE_INDEX]), compactAddLength(sig));
    return { id: ++this.#id, signature: u8aToHex(encoded) };
  }
}
