// Phase 9: post-quantum readiness report. Read-only; answers "is it safe to turn on the
// classical freeze?" for a Hippius chain.
//
//   node report.mjs [ws-url] [--json] [--all] [--min-value <pct>] [--min-active <pct>]
//                   [--exclude <file>]
//
// Ready means all three:
// - every account that must keep working after the freeze is bound: sudo, council, session
//   validators, registered nodes' owners (their nodes sign reports), validator proxies, and the pallets' service and admin
//   lists (marketplace, arion, compute-scoring, alpha-bridge, hippocampus, registration,
//   metagraph);
// - bound accounts hold at least --min-value % of the value that can be bound (default 99):
//   all account balances except pallet accounts (`modl…`, keyless), sealed accounts and the
//   addresses listed in --exclude (one per line: keyless accounts not sealed yet);
// - at least --min-active % of active accounts (nonce > 0, balance >= 1 UNIT) are bound
//   (default 95).
// Works on a runtime without the PQ keys pallet (today's mainnet): everything shows unbound,
// which is the baseline. Fails closed: a role list it can't read makes it NOT READY.
//
// Not covered, and in the freeze runbook: EVM-mapped accounts can't bind, and the freeze stops
// Ethereum transactions, so EVM-held funds are stuck until an EVM migration path exists.

import { readFileSync } from 'node:fs';
import { ApiPromise, WsProvider } from '@polkadot/api';
import { u8aToString } from '@polkadot/util';
import { decodeAddress } from '@polkadot/util-crypto';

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
const excludeFile = args.includes('--exclude') ? args[args.indexOf('--exclude') + 1] : null;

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
/** A map's keys a page at a time. */
async function keys(query, pageSize = 1000) {
  const out = [];
  for (let startKey; ; ) {
    const page = await query.keysPaged({ args: [], pageSize, startKey });
    out.push(...page);
    if (page.length < pageSize) return out;
    startKey = page[page.length - 1].toHex();
  }
}
const UNIT = 10n ** BigInt(api.registry.chainDecimals[0] ?? 18);
const hasPq = !!api.query.pqKeys;

// Bound accounts.
const bound = new Set(hasPq ? (await keys(api.query.pqKeys.pqKeyOf)).map((k) => k.args[0].toString()) : []);
// Sealed accounts (pure proxies, multisigs, EVM-mapped...) have no key and can never bind.
const sealed = new Set(api.query.pqKeys?.sealed ? (await keys(api.query.pqKeys.sealed)).map((k) => k.args[0].toString()) : []);
const frozen = hasPq ? (await api.query.pqKeys.classicalFrozen()).isTrue : false;

// Accounts that must be bound before the freeze, by role.
const roles = new Map(); // address -> Set(role)
const addRole = (who, role) => {
  if (!who) return;
  const a = who.toString();
  if (!roles.has(a)) roles.set(a, new Set());
  roles.get(a).add(role);
};

/** Role lists the report couldn't read (renamed or removed): it can't be READY then. */
const missingLists = [];

/** Accounts in a storage item: a plain AccountId, Option, Vec or BoundedVec of them, or the keys of a map keyed by account. */
async function accountsIn(pallet, item) {
  const q = api.query[pallet]?.[item];
  if (!q) {
    missingLists.push(`${pallet}.${item}`);
    return [];
  }
  if (q.creator.meta.type.isMap) return (await keys(q)).map((k) => k.args[0]);
  const v = await q();
  const inner = v.isSome !== undefined ? (v.isSome ? v.unwrap() : null) : v;
  if (!inner) return [];
  return Array.isArray(inner) ? [...inner] : [inner]; // polkadot.js Vec/BoundedVec are arrays; AccountId is not
}

const LISTS = [
  ['sudo', 'key', 'sudo'],
  ['council', 'members', 'council member'],
  ['marketplace', 'sudoKey', 'marketplace sudo key'],
  ['marketplace', 'subscriptionCanceller', 'marketplace subscription canceller'],
  ['staking', 'validators', 'staking validator (active or waiting)'],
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

// Controllers of validator stashes (legacy controller accounts sign staking calls).
for (const stash of [...roles].filter(([, r]) => r.has('staking validator (active or waiting)') || r.has('session validator')).map(([a]) => a)) {
  const controller = await api.query.staking.bonded(stash);
  if (controller.isSome && controller.unwrap().toString() !== stash) addRole(controller.unwrap(), `controller of validator ${stash.slice(0, 8)}…`);
}

// Proxies of every privileged account above (not node owners: those are below, with their own rule).
for (const [address] of [...roles]) {
  const [proxies] = await api.query.proxy.proxies(address);
  for (const p of proxies) addRole(p.delegate, `proxy of ${address.slice(0, 8)}… (${p.proxyType.toString()})`);
}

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

// Users and value. Pallet accounts (`modl…`), sealed and --exclude'd ones can never bind, so they
// count apart instead of keeping the value gate red forever.
const excluded = new Set(excludeFile ? readFileSync(excludeFile, 'utf8').split(/\s+/).filter(Boolean) : []);
const isKeyless = (address) =>
  u8aToString(decodeAddress(address).subarray(0, 4)) === 'modl' || sealed.has(address) || excluded.has(address);
const issuance = (await api.query.balances.totalIssuance()).toBigInt();
let accounts = 0, active = 0, activeBound = 0, boundValue = 0n, activeValue = 0n, bindableValue = 0n, keylessValue = 0n;
const unboundByValue = [];
const unboundAnyByValue = [];
for (const [key, info] of await entries(api.query.system.account)) {
  accounts++;
  const address = key.args[0].toString();
  const value = info.data.free.toBigInt() + info.data.reserved.toBigInt();
  if (isKeyless(address)) {
    keylessValue += value;
    continue;
  }
  bindableValue += value;
  const isBound = bound.has(address);
  if (isBound) boundValue += value;
  // Cold storage (nonce 0) counts too: it must bind before the freeze or it's frozen out.
  else if (value >= UNIT) unboundAnyByValue.push({ address, value, nonce: info.nonce.toNumber() });
  if (info.nonce.toNumber() > 0 && value >= UNIT) {
    active++;
    activeValue += value;
    if (isBound) activeBound++;
    else unboundByValue.push({ address, value });
  }
}
unboundByValue.sort((a, b) => (b.value > a.value ? 1 : -1));
unboundAnyByValue.sort((a, b) => (b.value > a.value ? 1 : -1));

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
const valuePct = pct(boundValue, bindableValue);
const activePct = pct(activeBound, active);
const reasons = [];
if (!hasPq) reasons.push('the runtime has no PQ keys pallet yet');
if (missingLists.length) reasons.push(`couldn't read role list(s) ${missingLists.join(', ')}: renamed or removed? update report.mjs`);
if (unboundRequired.length) reasons.push(`${unboundRequired.length} account(s) that must keep working are not bound`);
if (valuePct < MIN_VALUE_PCT) reasons.push(`bound accounts hold ${valuePct}% of bindable value (need ${MIN_VALUE_PCT}%)`);
if (activePct < MIN_ACTIVE_PCT) reasons.push(`${activePct}% of active accounts are bound (need ${MIN_ACTIVE_PCT}%)`);

const report = {
  chain: { url, specVersion: api.runtimeVersion.specVersion.toNumber(), block: (await api.rpc.chain.getHeader()).number.toNumber(), pqKeysPallet: hasPq, classicalFrozen: frozen },
  ready: reasons.length === 0,
  reasons,
  required: { total: mustBind.length, bound: mustBind.length - unboundRequired.length, unbound: unboundRequired },
  accounts: { total: accounts, bound: bound.size, active, activeBound, activeBoundPct: activePct },
  value: {
    issuance: issuance.toString(),
    bindable: bindableValue.toString(),
    keyless: keylessValue.toString(),
    bound: boundValue.toString(),
    boundPct: valuePct,
    activeUnboundTop: unboundByValue.slice(0, 20).map((a) => ({ ...a, value: a.value.toString() })),
    unboundTop: unboundAnyByValue.slice(0, 20).map((a) => ({ ...a, value: a.value.toString() })),
  },
  missingLists,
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
  console.log(`Value: ${units(boundValue)} of ${units(bindableValue)} bindable UNIT held by bound accounts (${valuePct}%); ${units(keylessValue)} UNIT in keyless/excluded accounts; issuance ${units(issuance)}`);
  console.log(`Stake: ${units(boundStake)} of ${units(stake)} UNIT bonded by bound stashes (${report.stake.boundPct}%)`);
  if (unboundAnyByValue.length) {
    console.log('\nLargest unbound accounts (incl. cold storage, nonce 0):');
    for (const a of unboundAnyByValue.slice(0, 10)) console.log(`  ${a.address}  ${units(a.value)} UNIT  nonce ${a.nonce}`);
  }
  if (missingLists.length) console.log(`\nCOULD NOT READ: ${missingLists.join(', ')}`);
  console.log('\nEVM-mapped accounts cannot bind, and the freeze stops Ethereum transactions: their funds are stuck until an EVM migration path exists. Sealed ones are counted apart; list others with --exclude.');
  console.log(`\n${report.ready ? 'READY for the classical freeze' : 'NOT READY for the classical freeze:'}`);
  for (const r of reasons) console.log(`  - ${r}`);
}

await api.disconnect();
process.exit(0);
