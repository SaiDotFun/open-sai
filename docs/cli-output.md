# Native CLI Output

Finite data commands default to one JSON document on stdout, including
market and account reads, trade and intent results, paper reports,
`config list`, `update --check`, and MCP registration results. The flag
`--text` selects the command's terminal renderer. Some renderers still use
JSON. For example, `sai --text paper stats` prints indented JSON.
Using both `--json` and `--text` exits 2.

The command `config get` prints the exact resolved value, and `logs path`
prints the directory path. Use `--json` for their metadata. The command
`logs tail` prints readable event lines and accepts `--json` for JSONL.
The commands `sai --skill` and `sai skill show` print Markdown even with
`--json`. Help, wallet prompts, update and recovery progress, `doctor`,
and paper engine logs use terminal-readable output by default. The
interactive prompt uses its terminal renderers unless an entered command
specifies a format.

## Streams

Live watch commands write one JSON record per stdout line. On interrupt,
`sai watch price 3` keeps its price lines on stdout, writes a terminal JSON
error to stderr, and exits nonzero. Explicit `--json` keeps the same stream
behavior. Connection notices can also appear on stderr. The command
`mcp serve` reserves stdout for JSON-RPC and writes launcher errors to
stderr. Watches and `mcp serve` reject `--text`.

The command `paper tape record` writes oracle records to disk and prints
its JSON result on graceful stop. See the [paper commands](cli.md#paper-trading)
for availability.

## Errors and Outcomes

Finite JSON commands send errors to stdout. Warnings and progress go to
stderr. A regular error has an envelope like the one below.

```json
{"error":{"code":"INVALID_REQUEST","message":"…","retryable":false}}
```

A live intent wait, including a live trade with `--wait`, can send its
structured recovery JSON to stderr if the stdout pipe closes or an
interrupt prevents the recovery write. Capture stderr as well to recover
the outcome for the same intent key.

A structured wait failure puts `error` alongside `outcome` and `receipt`.
For example, a paper limit order can remain open after a wait times out.
This excerpt shows the fields to check before retrying.

```json
{"outcome":"unknown","receipt":{"execution":null,"fill":null},"error":{"code":"OUTCOME_UNKNOWN"}}
```

Successful paper records and structured paper wait results include
`mode`, `account`, and `runId`. The run ID can be null. Ordinary argument
and runtime errors can return only `error`, including when a run already
exists. The command `paper journal` puts records in an `events` array.
With `--text` it prints one event per line or a message for an empty journal.

An insufficient-deposit live preview retains its preview fields in JSON,
adds `PREVIEW_MISMATCH`, and exits 4 in every format.

| Exit | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Command failed |
| 2 | Invalid arguments or settings |
| 3 | Unsupported install, operation, or runtime environment |
| 4 | Request rejected, request unsent, or preview refused |
| 5 | Outcome unknown |
| 6 | Sign-in required or session expired |

Use the symbolic code alongside the exit status. `ADMISSION_REJECTED`
means Keeper refused the request. `NOT_SENT` means it failed before
submission. `OUTCOME_UNKNOWN` leaves the intent unresolved. Check the same
intent key before retrying.
