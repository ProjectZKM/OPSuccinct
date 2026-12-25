#!/usr/bin/env bash
# Archive replay across an upgrade of the Settlement implementation.
#
# Runs Metis's live settlement regression (development proofs) on a local L1
# with one step added: after the first settlement, the Settlement proxy is
# upgraded to another implementation. The regression then publishes and
# settles a second Batch and replays both from the DA archive.
#
#   METIS=/path/to/metis scripts/e2e/upgrade/run.sh
#
# It changes the Metis checkout while it runs and restores it at the end:
# metis.patch on two scripts of tools/da, and one contract. See README.md.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
die() { echo "error: $*" >&2; exit 1; }

[ -n "${METIS:-}" ] || die "set METIS to a checkout of Metis"

for tool in aws cast forge jq; do
  command -v "$tool" > /dev/null || die "$tool is not installed"
done

# jq 1.6 writes the large integers of Metis's files as 1e+18.
[ "$(jq -n 1000000000000000000)" = 1000000000000000000 ] || die "jq 1.7 or later is needed"

cd "$METIS"
contract=contracts/contracts/l1/L1SettlementNext.sol
[ ! -e "$contract" ] || die "$contract exists already"
[ -z "$(git status --porcelain -- tools/da)" ] || die "tools/da of $METIS has changes of its own"

restore() {
  git apply -R "$here/metis.patch" 2> /dev/null || true
  rm -f "$contract"
  rm -rf contracts/out/L1SettlementNext.sol
}
trap restore EXIT

cp "$here/L1SettlementNext.sol" "$contract"
git apply "$here/metis.patch"

# Before the devnet starts, so that its blocks are not spent compiling.
(cd contracts && forge build > /dev/null)

export UPGRADE_SETTLEMENT=$here/upgrade-settlement.sh
before=$(ls -d build/settlement.* 2> /dev/null | sort || true)
bash tools/da/settlement-live.sh upgrade
work=$(comm -13 <(echo "$before") <(ls -d build/settlement.* | sort) | tail -1)

echo "== upgrade"
jq -c '{block, before: .before.implementation, after: .after.implementation, proxyCodeHash: .after.proxyCodeHash}' "$work/upgrade.json"

echo "== publications, by L1 block"
for name in first next; do
  echo "$name $(jq -c '[.carriers[].blockNumber]' "$work/$name.publication.json")"
done

echo "== replay from the archive"
jq -c '{height: .CommonHead.H, VerifiedThrough, Gap}' "$work/recovered.json"
jq -e '.VerifiedThrough == 5 and .Gap == null' "$work/recovered.json" > /dev/null
