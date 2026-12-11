# Data Commands Print JSON by Default

## Status

Implemented

## Context

Scripts had to know which native commands printed tables and which needed
`--json` to return a complete record.

## Decision

Write one JSON document to stdout by default for commands that return a
record, list, or receipt. Live watches write JSON Lines (JSONL) to stdout and
send fatal errors to stderr before exiting nonzero. MCP stdio uses JSON-RPC.

Keep text as the default for help, interactive prompts, `sai doctor`, update
progress, and `sai logs tail`. Commands such as `sai config get` and
`sai logs path` print raw values for shell use. See the command inventory in
[SaiDotFun/open-sai#318](https://github.com/SaiDotFun/open-sai/pull/318#1---command-inventory).

## Consequences

Scripts can parse the existing JSON result fields by default. Finite JSON
commands also report structured errors on stdout. Terminal users can select
`--text` where the command supports it, and existing `--json` calls still work.
Differences against the pinned Python CLI are tracked in
[SaiDotFun/open-sai#323](https://github.com/SaiDotFun/open-sai/issues/323).
