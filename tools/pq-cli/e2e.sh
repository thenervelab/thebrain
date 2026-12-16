#!/usr/bin/env bash
# End-to-end test for bind-in-place PQ accounts on a local development chain.
#   1. start:  ./target/release/hippius --chain development --alice --auto-insert-keys --tmp --rpc-port 9944 --rpc-cors all --node-key 0000000000000000000000000000000000000000000000000000000000000001
#   2. run:    tools/pq-cli/e2e.sh
set -u
CLI=${CLI:-./target/release/hippius-pq}
URL=${URL:-http://127.0.0.1:9944}
BOB=//Bob
PQ_SEED=dev:bob-dev-pq-seed
fails=0
step() { echo; echo "== $1"; }
expect() { # expect <0|1> <cmd...>: 0 = must succeed, 1 = must fail
	want=$1; shift
	"$@"; got=$?; [ $got -ne 0 ] && got=1
	if [ "$got" = "$want" ]; then echo "  PASS"; else echo "  FAIL (exit $got, wanted $want)"; fails=$((fails+1)); fi
}
q() { $CLI --url "$URL" "$@"; }

step "Alice funds Bob (classical sr25519)"
expect 0 q transfer --suri //Alice --to $BOB --amount 1000
q status --account $BOB

step "Bob sends classically before binding (works as today)"
expect 0 q transfer --suri $BOB --to //Charlie --amount 1

step "Bob cannot sign with ML-DSA before binding"
expect 1 q pq-transfer --account $BOB --pq-seed $PQ_SEED --to //Charlie --amount 1

step "Bob binds his ML-DSA-65 key"
expect 0 q bind --suri $BOB --pq-seed $PQ_SEED
q status --account $BOB

step "Bob sends with ML-DSA-65"
expect 0 q pq-transfer --account $BOB --pq-seed $PQ_SEED --to //Charlie --amount 5

step "Bob's classical key no longer works"
expect 1 q transfer --suri $BOB --to //Charlie --amount 1

step "A different ML-DSA key fails for Bob"
expect 1 q pq-transfer --account $BOB --pq-seed dev:someone-else --to //Charlie --amount 1

step "Bob adds Dave (classical) as a proxy; Dave can't act for bound Bob"
expect 0 q transfer --suri //Alice --to //Dave --amount 10
expect 0 q pq-add-proxy --account $BOB --pq-seed $PQ_SEED --delegate //Dave
expect 1 q proxy-transfer --suri //Dave --real $BOB --to //Charlie --amount 1

step "Bob rotates his ML-DSA key; only the new one works"
expect 0 q rotate --account $BOB --pq-seed $PQ_SEED --new-pq-seed dev:bob-rotated-seed
expect 1 q pq-transfer --account $BOB --pq-seed $PQ_SEED --to //Charlie --amount 1
expect 0 q pq-transfer --account $BOB --pq-seed dev:bob-rotated-seed --to //Charlie --amount 1

step "Unbound accounts keep working classically"
expect 0 q transfer --suri //Alice --to //Charlie --amount 1

q status --account $BOB
q status --account //Charlie
echo; [ $fails -eq 0 ] && echo "ALL PASSED" || echo "$fails FAILED"
exit $fails
