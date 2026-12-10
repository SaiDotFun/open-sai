# Native CLI Output

Commands that return a record, list, or receipt default to one JSON document
on stdout. This includes market and account reads, trade and intent results,
paper reports, `config list`, `update --check`, and MCP registration and skill
installation receipts. Add `--text` to select the previous terminal rendering.
Existing `--json` invocations still select JSON. Using both flags exits 2.

`config get` prints the exact resolved value, and `logs path` prints the
directory path. Use `--json` to get their metadata. `logs tail` prints one
readable line per event and accepts `--json` for JSONL. The interactive `sai`
prompt uses the previous rendering unless you specify a format on an entered
command. Help, wallet prompts, updates and recovery, `doctor`, and paper
engine logs are terminal-readable by default.

Live watch commands emit one JSON record per stdout line. They write a fatal
error as the final stderr line and exit nonzero. This also applies to calls
that pass explicit `--json`. Connection messages may appear on stderr before
that final error. `mcp serve` reserves stdout for JSON-RPC and sends launcher
errors to stderr. Watches and `mcp serve` reject `--text`.

For finite JSON commands, both argument and runtime failures use the
`{"error": {...}}` envelope on stdout. Warnings and progress use stderr. A
failed wait may include the error inside its receipt. An insufficient-deposit
trade preview keeps its preview fields in JSON, adds `PREVIEW_MISMATCH`, and
exits 4 in every format. Earlier versions could return exit 0 for the same
preview with explicit `--json`.

| Exit | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Command failed |
| 2 | Invalid arguments |
| 3 | Unsupported operation |
| 4 | Rejected request or preview |
| 5 | Unknown outcome. Use the intent key to reconcile before retrying. |
| 6 | Sign-in required |

Paper JSON results include `mode`, `account`, and `runId`. Argument errors can
occur before Sai knows the account or run. `paper journal` puts records in
`events`, even when the list is empty. Use `--text` for the previous
event-per-line rendering. `paper tape record` writes oracle records to disk
and emits its JSON result after a graceful stop.
