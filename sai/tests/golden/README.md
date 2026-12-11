# Native CLI and MCP Golden Tests

The fixtures use the case IDs from the retired parity manifest at
[c06d501e](https://github.com/SaiDotFun/open-sai/tree/c06d501e82241047b78277709b71299e12cd6273/tests/parity).
They replay the native CLI's arguments, Keeper and LCD HTTP requests, and
GraphQL WebSocket messages. Each invocation records normalized stdout,
stderr, and exit status. The MCP cases keep stdin open through each response.
The concurrent close case holds the first Keeper reply until the second
process checks the shared SQLite reservation.

Run `cargo test --locked -p sai --test golden`. The replays use Unix signals
and file modes. CI runs the suite in a Linux loopback network namespace.
On Linux, use the same isolation for local runs.

```sh
unshare -Urn sh -c 'ip link set lo up && exec cargo test --locked -p sai --test golden'
```

Set `SAI_GOLDEN_UPDATE=1` to refresh the three observed output fields after
an intentional CLI change. Set `SAI_GOLDEN_CASE` to a case-name substring
to run a subset. The replay still checks the recorded requests in update
mode. The legacy comparison results are in
[parity-baseline.tsv](parity-baseline.tsv). `XFAIL` means the observed
difference matched the old manifest signature. `DIFF` and `XPASS` mark
differences from the old parity expectations.
