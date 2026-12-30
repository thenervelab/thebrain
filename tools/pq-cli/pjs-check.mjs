// polkadot.js compatibility: decode blocks containing PQ-signed extrinsics, and send a normal
// sr25519 transfer the way a wallet would.
import { ApiPromise, WsProvider, Keyring } from '@polkadot/api';

const api = await ApiPromise.create({ provider: new WsProvider('ws://127.0.0.1:9944'), noInitWarn: true });
console.log('metadata extrinsic signature type:', JSON.stringify(api.registry.metadata.extrinsic.toHuman()).slice(0, 300));

const head = (await api.rpc.chain.getHeader()).number.toNumber();
let pq = 0, decoded = 0;
for (let n = Math.max(1, head - 60); n <= head; n++) {
  const hash = await api.rpc.chain.getBlockHash(n);
  const block = await api.rpc.chain.getBlock(hash);
  for (const xt of block.block.extrinsics) {
    decoded++;
    if (!xt.isSigned) continue;
    const raw = xt.toU8a().length;
    const sigKind = JSON.stringify(xt.toHuman().signature ?? '').slice(0, 60);
    console.log(`#${n} ${xt.method.section}.${xt.method.method} signer=${xt.signer.toString().slice(0, 10)}… len=${raw} sig=${sigKind}`);
    if (raw > 3000) pq++;
  }
}
console.log(`decoded ${decoded} extrinsics, ${pq} PQ-sized`);

const keyring = new Keyring({ type: 'sr25519' });
const alice = keyring.addFromUri('//Alice');
const dave = keyring.addFromUri('//Dave');
const hash = await new Promise((res, rej) =>
  api.tx.balances.transferKeepAlive(dave.address, 10n ** 18n).signAndSend(alice, ({ status, dispatchError }) => {
    if (dispatchError) rej(dispatchError.toString());
    if (status.isInBlock) res(status.asInBlock.toHex());
  }).catch(rej));
console.log('polkadot.js sr25519 transfer included in', hash);
await api.disconnect();
