# Contributing to Sai CLI

Build and run the native executable from the repository root.

```sh
cargo build -p sai
cargo run -p sai -- --help
```

Use `just --list` to see the recipes. Run `just rust-build` or
`just rust-test` for the Rust workspace. See the
[release runbook](docs/releasing.md) for packaging and release recipes.

## Register a Checkout Binary With MCP

Use the absolute binary path. The example assumes the default Cargo target
directory and a Unix shell. If you set `CARGO_TARGET_DIR`, use that directory.
On Windows use the absolute path to `sai.exe`.

```sh
cargo run -p sai -- mcp install claude -- "$PWD/target/debug/sai" mcp serve
```

Reconnect the client after registration. See the
[native MCP guide](docs/cli.md#mcp-server) for scope and repair.

## Sync the Bundled Skill

Edit the skill in [Unique-Divine/jiyuu](https://github.com/Unique-Divine/jiyuu/tree/main/ai-skills/sai).
The sync replaces the entire `skills/sai/` directory. The native build
embeds the synced files and uses `skills/sai/.source.json` for source metadata.

```sh
just sync-skill
just sync-skill --run --commit
```

The first command previews the files and commit message. The second writes
and commits them. Use `just sync-skill --from ~/jiyuu --ref my-branch --run`
to sync from a local checkout without committing.
