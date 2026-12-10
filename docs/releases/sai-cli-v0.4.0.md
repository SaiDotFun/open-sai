# Sai CLI v0.4.0

Sai 0.4.0 defaults command results to JSON, adds paper trading tools to the
native MCP server, and ships a native build for Windows x86-64.

## Upgrade

- Run `sai update` to install the release. Use `sai --text update --check`
  to check versions in the terminal before installing.
- Add `--text` to keep the previous command output, for example
  `sai --text market list` or `sai --text config list --paper`. Existing
  `--json` calls still work. These commands now default to JSON:
  - `market list` and `market prices`, all `account` reads, and all
    `trade` and `intent` results.
  - `auth list`, `auth status`, `auth use`, and `auth logout`.
  - `config list` (including `--paper`), `config set`, `config unset`,
    `logs intent`, `logs run`, `logs stats`, and `update --check`.
  - `mcp list`, `mcp install`, `mcp uninstall`, `skill source`, and
    `skill install`.
  - `paper init`, `reset`, `fund`, `withdraw`, `runs`, `journal`,
    `trade`, `intent`, `account`, `orders`, `fills`, `pnl`, `equity`,
    `stats`, `compare`, `export`, `verify`, `engine start`, `engine stop`,
    `engine status`, `tape list`, and `tape record` (on stop). Use
    `sai --text paper journal` for the previous event-per-line output.
- Live `watch` commands write JSONL to stdout and send fatal errors to
  stderr with a nonzero exit. `mcp serve` keeps JSON-RPC on stdout.
  `config get` and `logs path` still print raw values, and `logs tail`
  still prints readable lines. Help and interactive prompts keep their
  terminal output.
  [#318](https://github.com/SaiDotFun/open-sai/pull/318)
- Underfunded trade previews now exit 4 and count as `PREVIEW_MISMATCH` in
  `sai logs stats` in every format. See the
  [CLI output guide](https://github.com/SaiDotFun/open-sai/blob/sai-cli/v0.4.0/docs/cli-output.md) and the
  [differences from the pinned Python CLI](https://github.com/SaiDotFun/open-sai/issues/323).

## Paper Trading with MCP

- The native MCP server has 24 `paper_*` tools for runs, simulated trades,
  intent outcomes, account reads, and reports. Check `mcp_info.paper` for
  availability, engine status, and the current run. Start with `paper_init`
  and check fills with `paper_fills`. The tools share the CLI's paper engine
  and journal and work without signing in.
  [#300](https://github.com/SaiDotFun/open-sai/issues/300),
  [#321](https://github.com/SaiDotFun/open-sai/pull/321)

## Native Windows Builds

- The release includes a native Windows x86-64 ZIP. Use `sai update` from
  an existing uv installation to migrate to `sai.exe` at the same launcher
  path. Older Windows Python installs may need one update to the full
  Python package before switching. Existing MCP registrations can keep the
  launcher path. For a new install, see the
  [Windows instructions](https://github.com/SaiDotFun/open-sai/blob/sai-cli/v0.4.0/README.md#trader-cli). Session files are
  owner-only on Windows.
  [#260](https://github.com/SaiDotFun/open-sai/issues/260),
  [#322](https://github.com/SaiDotFun/open-sai/pull/322)

## Sai Skill

- Run `sai skill source` for links to the packaged skill's source commit
  and to the latest source. Use `sai skill show --ref REF` or
  `sai skill install --ref REF` to read or install from a branch, tag, or
  commit.
  [#319](https://github.com/SaiDotFun/open-sai/pull/319)
- Run `sai skill show --page paper-trading` for the bundled guide to paper
  runs, fills, and MCP tools. The bundled live instructions also cover
  market-open confirmation and recovery.
  [#324](https://github.com/SaiDotFun/open-sai/pull/324)

## Paper Engine and Reports

- An offline CLI test replays recorded BTC oracle writes through order
  placement, fills, position edits, closes, PnL, and export.
- New paper opens prefer a newer recorded price when Keeper HTTP is behind.
  Paper closes check that the LCD height comes from the right chain. Margin
  removal rejects `--max-collateral-usd`.
- Journal readers wait for the first append to finish. Reports select the
  run and its events from the same journal read. Ledger verification keeps
  cents through large deposits and withdrawals, and CSV export escapes
  trade reasons that look like spreadsheet formulas.
  [#320](https://github.com/SaiDotFun/open-sai/pull/320),
  [#316](https://github.com/SaiDotFun/open-sai/issues/316)
