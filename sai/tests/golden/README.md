# Native CLI and MCP Golden Tests

The fixtures use the case IDs from the retired parity manifest at
[c06d501e](https://github.com/SaiDotFun/open-sai/tree/c06d501e82241047b78277709b71299e12cd6273/tests/parity).
They replay the native CLI's arguments, Keeper and LCD HTTP requests, and
GraphQL WebSocket messages. Each invocation records normalized stdout,
stderr, and exit status. The MCP cases keep stdin open through each response.
The concurrent close case holds the first Keeper reply until the second
process checks the shared SQLite reservation.

Each JSON filename gives one test its name. Run all cases on Unix with
`cargo nextest run --locked -p sai --test golden` or
`cargo test --locked -p sai --test golden`. To replay one case, run

```sh
cargo test --locked -p sai --test golden -- --exact doctor-ws-timeout
```

Each replay uses a temporary home and binds HTTP and WebSocket listeners to
`127.0.0.1:0`. Use `<HTTP>` and `<WS>` for their assigned addresses, including
any update URLs. Redirects stay on loopback. The harness supplies the client
executables on the temporary PATH. Doctor runs a local copy or hard link of
the CLI so its install checks see the same layout across builds.

The skill cases compare printed pages and installed files with the bundle in
`skills/sai`. The bundle also supplies the expected source commit, cache key,
page links, and file count.

Set `SAI_GOLDEN_UPDATE=1` to refresh the three observed output fields after
an intentional CLI change. Set `SAI_GOLDEN_CASE` to a case-name substring
to run a subset. The replay still checks the recorded requests in update
mode. The legacy comparison results are in
[parity-baseline.tsv](parity-baseline.tsv). `XFAIL` means the observed
difference matched the old manifest signature. `DIFF` and `XPASS` mark
differences from the old parity expectations.
