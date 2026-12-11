# Sai CLI Development

The Cargo workspace includes the `sai` command and stdio MCP server in
`sai/` and their shared behavior in `sai-core/`.

- Run `just rust-build` to build the debug binary.
- Run `just rust-test` to test the workspace.
- Run `cargo test --locked -p sai --test golden` to replay the CLI and MCP
  transcripts against loopback Keeper, LCD, and WebSocket fixtures.
- See [Releasing Sai CLI](../docs/releasing.md) for staging release
  artifacts and rehearsing installation and upgrades.

For intentional output changes, set `SAI_GOLDEN_UPDATE=1` before running the
golden tests. Set `SAI_GOLDEN_CASE` to a substring of the case names to
run or update a smaller set. Each fixture records the command, loopback
exchanges, normalized stdout and stderr, and exit status.
