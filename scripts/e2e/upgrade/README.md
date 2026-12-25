# Archive replay across an implementation upgrade

Shows that a Metis node recovers a settled history from the DA archive when
the Settlement proxy was upgraded to another implementation in the middle of
it. The question is whether the historical route (`checkpoint.AcceptedRoute`)
still authenticates publications after such an upgrade.

```sh
METIS=/path/to/metis scripts/e2e/upgrade/run.sh
```

It needs what Metis's `tools/da/settlement-live.sh` needs (Docker, Go, Rust,
Foundry, Node.js with pnpm), plus the AWS CLI and `jq` 1.7 or later. It makes
no real proof and needs no GPU. A run takes about fifteen minutes.

## What it does

`run.sh` runs `tools/da/settlement-live.sh upgrade` in the Metis checkout.
That is Metis's own regression on a local L1, with one step added:

1. Publish and settle the first Batch (heights 1..=2).
2. **Upgrade the proxy** to `L1SettlementNext` with
   `ProxyAdmin.upgradeAndCall`, as the upgrade owner
   (`upgrade-settlement.sh`).
3. Publish and settle the second Batch (heights 3..=5).
4. Collect and verify the publications, then run
   `metis-node replay finalized` from the archive through height 5.

The run succeeds only if the replay verifies through height 5 without a gap.

## Files

| File | What |
| --- | --- |
| `run.sh` | Prepares the Metis checkout, runs the regression, prints the result and restores the checkout |
| `upgrade-settlement.sh` | Step 2. Writes `upgrade.json` to the run's directory. Fails unless the implementation and its code hash changed while the proxy's code hash and the accepted height did not |
| `L1SettlementNext.sol` | `L1Settlement` with one more function, so the new implementation has another address and another code hash. The storage layout is the same |
| `metis.patch` | Calls step 2 from `tools/da/settlement-ranges.sh`. Also makes `tools/da/archive-fixture.sh` create the archive bucket with the AWS CLI: the fixture's `curl --aws-sigv4` fails with curl 7.81, which does not send `x-amz-content-sha256` |

While it runs, the Metis checkout holds the patch and the contract. `run.sh`
removes both when it ends, and refuses to start if `tools/da` has changes of
its own. A failed run leaves its devnet up, as `settlement-live.sh` does: it
prints `Retained failed gate in` and the directory.

## Result

Run of 2026-12-24 with `run.sh`, Metis `e08398a`:

| Event | L1 block |
| --- | --- |
| Publication of the first Batch | 59 |
| Upgrade of the implementation | 76 |
| Publication of the second Batch | 82 |

The replay reached height 5: `VerifiedThrough` 5, no gap.

`AcceptedRoute` pins the proxy's address, the proxy's code hash and two
storage slots. An upgrade changes none of them, so the route keeps
authenticating. An upgrade that changes the storage layout of the Accepted
records is not covered here.
