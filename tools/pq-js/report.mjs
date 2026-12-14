// Phase 9: post-quantum readiness report. Read-only; answers "is it safe to turn on the
// classical freeze?" for a Hippius chain.
//
//   node report.mjs [ws-url] [--json] [--all] [--min-value <pct>] [--min-active <pct>]
//
// Ready means all three:
// - every account that must keep working after the freeze is bound: sudo, council, session
//   validators, registered nodes' owners (their nodes sign reports), validator proxies, and the pallets' service and admin
//   lists (marketplace, arion, compute-scoring, alpha-bridge, hippocampus, registration,
//   metagraph);
// - bound accounts hold at least --min-value % of the issuance (default 99);
// - at least --min-active % of active accounts (nonce > 0, balance >= 1 UNIT) are bound
//   (default 95).
// Works on a runtime without the PQ keys pallet (today's mainnet): everything shows unbound,
// which is the baseline.

import { ApiPromise, WsProvider } from '@polkadot/api';

const args = process.argv.slice(2);
const flag = (name, fallback) => {
  const i = args.indexOf(name);
  return i >= 0 ? Number(args[i + 1]) : fallback;
};
const url = args.find((a) => a.startsWith('ws')) ?? 'ws://127.0.0.1:9944';
const asJson = args.includes('--json');
const listAll = args.includes('--all'); // list every unbound node owner, not just a count
const MIN_VALUE_PCT = flag('--min-value', 99);
const MIN_ACTIVE_PCT = flag('--min-active', 95);

const api = await ApiPromise.create({ provider: new WsProvider(url), noInitWarn: true });

/** A map's entries a page at a time, so a large map doesn't flood a public RPC node. */
async function entries(query, pageSize = 500) {
  const out = [];
  for (let startKey; ; ) {
    const page = await query.entriesPaged({ args: [], pageSize, startKey });
    out.push(...page);
    if (page.length < pageSize) return out;
    startKey = page[page.length - 1][0].toHex();
  }
}
const UNIT = 10n ** BigInt(api.registry.chainDecimals[0] ?? 18);
const hasPq = !!api.query.pqKeys;

// Bound accounts.
const bound = new Set(hasPq ? (await api.query.pqKeys.pqKeyOf.keys()).map((k) => k.args[0].toString()) : []);
const frozen = hasPq ? (await api.query.pqKeys.classicalFrozen()).isTrue : false;

// Accounts that must be bound before the freeze, by role.
const roles = new Map(); // address -> Set(role)
const addRole = (who, role) => {
  if (!who) return;
  const a = who.toString();
  if (!roles.has(a)) roles.set(a, new Set());
  roles.get(a).add(role);
};

/** Accounts in a storage item: a plain AccountId, Option, Vec or BoundedVec of them, or the keys of a map keyed by account. */
async function accountsIn(pallet, item) {
  const q = api.query[pallet]?.[item];
  if (!q) return [];
  if (q.creator.meta.type.isMap) return (await q.keys()).map((k) => k.args[0]);
  const v = await q();
  const inner = v.isSome !== undefined ? (v.isSome ? v.unwrap() : null) : v;
  if (!inner) return [];
  return Array.isArray(inner) ? [...inner] : [inner]; // polkadot.js Vec/BoundedVec are arrays; AccountId is not
}

const LISTS = [
  ['sudo', 'key', 'sudo'],
  ['council', 'members', 'council member'],
  ['marketplace', 'whitelistedCallers', 'marketplace whitelisted caller'],
  ['marketplace', 'computeBillingAuthorities', 'marketplace compute billing authority'],
  ['marketplace', 'chargeCapAdmins', 'marketplace charge-cap admin'],
  ['arion', 'adminAccounts', 'arion admin'],
  ['computeScoring', 'valiSubmitter', 'compute-scoring submitter'],
  ['alphaBridge', 'guardians', 'alpha-bridge guardian'],
  ['alphaBridge', 'rewardBridgeWhitelist', 'alpha-bridge reward whitelist'],
  ['hippocampus', 'whitelistedRequesters', 'hippocampus requester'],
  ['hippocampus', 'minerPaymentWhitelist', 'hippocampus miner-payment caller'],
  ['registration', 'whitelistedValidators', 'whitelisted validator (registration)'],
  ['metagraph', 'whitelistedValidators', 'whitelisted validator (metagraph)'],
];
for (const [pallet, item, role] of LISTS) for (const who of await accountsIn(pallet, item)) addRole(who, role);
for (const v of await api.query.session.validators()) addRole(v, 'session validator');

// Registered nodes. A node's off-chain worker signs its reports (execution-unit
// metricsDataUpdate / addHardwareInfo) with the owner account's key from the node keystore, so
// every owner of a node that isn't degraded must be able to sign after the freeze. Validators
// also sign through proxies (get_primary_account).
if (api.query.registration?.coldkeyNodeRegistrationV2) {
  for (const [, info] of await entries(api.query.registration.coldkeyNodeRegistrationV2)) {
    const node = info.isSome ? info.unwrap() : null;
    if (!node || node.status.toString() === 'Degraded') continue;
    const type = node.nodeType.toString();
    addRole(node.owner, `${type} node owner (its node signs reports)`);
    if (type !== 'Validator') continue;
    const [proxies] = await api.query.proxy.proxies(node.owner);
    for (const p of proxies) addRole(p.delegate, `proxy of validator owner ${node.owner.toString().slice(0, 8)}…`);
  }
}

const mustBind = [...roles].map(([address, r]) => ({ address, roles: [...r], bound: bound.has(address) }));
const unboundRequired = mustBind.filter((a) => !a.bound);

// Users and value.
const issuance = (await api.query.balances.totalIssuance()).toBigInt();
let accounts = 0, active = 0, activeBound = 0, boundValue = 0n, activeValue = 0n;
const unboundByValue = [];
for (const [key, info] of await entries(api.query.system.account)) {
  accounts++;
  const address = key.args[0].toString();
  const value = info.data.free.toBigInt() + info.data.reserved.toBigInt();
  const isBound = bound.has(address);
  if (isBound) boundValue += value;
  if (info.nonce.toNumber() > 0 && value >= UNIT) {
    active++;
    activeValue += value;
    if (isBound) activeBound++;
    else unboundByValue.push({ address, value });
  }
}
unboundByValue.sort((a, b) => (b.value > a.value ? 1 : -1));

// Stake.
let stake = 0n, boundStake = 0n;
for (const [, ledger] of await entries(api.query.staking.ledger)) {
  if (ledger.isNone) continue;
  const l = ledger.unwrap();
  const amount = l.active.toBigInt();
  stake += amount;
  if (bound.has(l.stash.toString())) boundStake += amount;
}

const pct = (part, whole) => (whole === 0n || whole === 0 ? 0 : Number((BigInt(part) * 10000n) / BigInt(whole)) / 100);
const units = (v) => (Number(v / (UNIT / 1000n)) / 1000).toLocaleString('en-US');
const valuePct = pct(boundValue, issuance);
const activePct = pct(activeBound, active);
const reasons = [];
if (!hasPq) reasons.push('the runtime has no PQ keys pallet yet');
if (unboundRequired.length) reasons.push(`${unboundRequired.length} account(s) that must keep working are not bound`);
if (valuePct < MIN_VALUE_PCT) reasons.push(`bound accounts hold ${valuePct}% of issuance (need ${MIN_VALUE_PCT}%)`);
if (activePct < MIN_ACTIVE_PCT) reasons.push(`${activePct}% of active accounts are bound (need ${MIN_ACTIVE_PCT}%)`);

const report = {
  chain: { url, specVersion: api.runtimeVersion.specVersion.toNumber(), block: (await api.rpc.chain.getHeader()).number.toNumber(), pqKeysPallet: hasPq, classicalFrozen: frozen },
  ready: reasons.length === 0,
  reasons,
  required: { total: mustBind.length, bound: mustBind.length - unboundRequired.length, unbound: unboundRequired },
  accounts: { total: accounts, bound: bound.size, active, activeBound, activeBoundPct: activePct },
  value: { issuance: issuance.toString(), bound: boundValue.toString(), boundPct: valuePct, activeUnboundTop: unboundByValue.slice(0, 20).map((a) => ({ ...a, value: a.value.toString() })) },
  stake: { total: stake.toString(), bound: boundStake.toString(), boundPct: pct(boundStake, stake) },
};

if (asJson) {
  console.log(JSON.stringify(report, null, 2));
} else {
  const c = report.chain;
  console.log(`Post-quantum readiness: ${c.url} spec ${c.specVersion} #${c.block}`);
  console.log(`PQ keys pallet: ${c.pqKeysPallet ? 'yes' : 'no'}   classical freeze: ${c.classicalFrozen ? 'ON' : 'off'}\n`);
  console.log(`Must keep working after the freeze: ${report.required.bound}/${report.required.total} bound`);
  const nodeOnly = (a) => a.roles.every((r) => r.endsWith('node owner (its node signs reports)'));
  for (const a of unboundRequired) if (listAll || !nodeOnly(a)) console.log(`  UNBOUND  ${a.address}  ${a.roles.join(', ')}`);
  if (!listAll) {
    const byType = {};
    for (const a of unboundRequired.filter(nodeOnly)) for (const r of a.roles) byType[r] = (byType[r] || 0) + 1;
    for (const [r, n] of Object.entries(byType)) console.log(`  UNBOUND  ${n} × ${r}  (--all lists them)`);
  }
  console.log(`\nAccounts: ${accounts.toLocaleString('en-US')} total, ${bound.size.toLocaleString('en-US')} bound`);
  console.log(`Active (sent a transaction, >= 1 UNIT): ${activeBound}/${active} bound (${activePct}%)`);
  console.log(`Value: ${units(boundValue)} of ${units(issuance)} UNIT held by bound accounts (${valuePct}%)`);
  console.log(`Stake: ${units(boundStake)} of ${units(stake)} UNIT bonded by bound stashes (${report.stake.boundPct}%)`);
  if (unboundByValue.length) {
    console.log('\nLargest unbound active accounts:');
    for (const a of unboundByValue.slice(0, 10)) console.log(`  ${a.address}  ${units(a.value)} UNIT`);
  }
  console.log('\nEVM-mapped accounts are not counted: they cannot bind and need their own plan.');
  console.log(`\n${report.ready ? 'READY for the classical freeze' : 'NOT READY for the classical freeze:'}`);
  for (const r of reasons) console.log(`  - ${r}`);
}

await api.disconnect();
process.exit(0);
