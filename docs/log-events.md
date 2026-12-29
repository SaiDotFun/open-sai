# Native Diagnostic Log Events

This reference describes the CLI, MCP, and updater JSONL files in
`$SAI_HOME/logs`. The [machine-readable registry](log-events.json) lists
the native Rust emitters and also preserves fields that readers recognize in
older logs. See [Logs](cli.md#logs) for commands that query these files.

Paper CLI and MCP calls can produce diagnostic events here. The paper
ledger uses its own versioned event format in `$SAI_HOME/paper/journal.jsonl`.
The paper engine also writes a separate log. See [Paper Trading](cli.md#paper-trading).

## Common Fields

| Presence | Fields |
| --- | --- |
| Required | `schema` (integer), `ts` (string), `level` (string), `event` (string), `surface` (string), `pid` (integer), `version` (string), `runId` (string), `seq` (integer) |
| Optional | `command` (string), `tool` (string), `callId` (string), `commandId` (string), `truncated` (string[]) |

The timestamp `ts` is UTC with millisecond precision. The sequence number
`seq` orders events within the process identified by `runId`. The writer
sets `schema: 2` and adds `commandId` to command-bound events. Readers also
accept legacy records without `schema`. The `surface` field is `cli`, `mcp`,
or `update`. Events within an MCP tool call carry `tool` and `callId`.
A `log.dropped` notice covers the whole process. Overlong records keep their
common fields and list omitted field names in `truncated`.

## Events

The writer omits null fields. The field `code` holds a Sai error code.
A Keeper lifecycle code goes in `errorCode`. The CLI's numeric process
exit status goes in `exitCode`.

The field `endpoint` shows the URL's origin. The field `endpointId` is a
profile-keyed digest of the full URL, including path and query. Readers
cannot use an older unkeyed value to establish an intent's endpoint scope.

A request hash is 64 lowercase hex digits with an optional `0x` prefix.
A malformed hash sets `txHashInvalid` and the writer omits the hash.
`intent.submitted` carries the request hash when Keeper includes it in the
admission response. The hash can first appear on `intent.keeper`.
`intent.wait.end` writes the outcome, elapsed time, scope, and optional
Sai code at level `info`. Read transaction and fill details from the wait
result. The registry still lets readers recognize historical fields
`txHash`, `txHashInvalid`, `fillBlock`, and `error` on a wait event.
The legacy MCP result fields `status`, `intentKey`, and `previewDigest`
remain in the reader registry as well.

The `command.start` event records allowlisted arguments and redacts
other values. The logger strips path and query from endpoint fields,
redacts session tokens and signatures, and bounds field size. Queue
overflow can drop events before they reach disk.

| Event | Rust Source | Levels | Required | Optional |
| --- | --- | --- | --- | --- |
| `command.start` | [`sai/src/main.rs`](../sai/src/main.rs) | `info` | `argv` (string[]) | None |
| `command.end` | [`sai/src/main.rs`](../sai/src/main.rs) | `info`, `warn` | `exitCode` (integer), `durationMs` (integer) | `code` (string), `error` (string), `intentKey` (string) |
| `doctor.result` | [`sai/src/doctor.rs`](../sai/src/doctor.rs) | `info`, `warn` | `overall` (string), `fix` (boolean), `offline` (boolean), `checks` (object[]) | `code` (string) |
| `intent.keeper` | [`sai-core/src/reconcile.rs`](../sai-core/src/reconcile.rs) | `info` | `intentKey` (string), `addr` (string), `endpoint` (string) | `endpointId` (string), `kind` (string), `lifecycleStep` (string), `execActor` (string), `errorCode` (string), `txHash` (string), `txHashInvalid` (boolean), `found` (boolean), `code` (string) |
| `intent.reserved` | [`sai/src/local.rs`](../sai/src/local.rs) | `info` | `intentKey` (string), `kind` (string), `status` (string), `addr` (string), `endpoint` (string) | `tradeId` (string), `endpointId` (string) |
| `intent.open_blocked` | [`sai/src/local.rs`](../sai/src/local.rs) | `warn` | `intentKey` (string), `addr` (string), `endpoint` (string), `code` (string) | `endpointId` (string) |
| `intent.status` | [`sai/src/local.rs`](../sai/src/local.rs) | `info` | `intentKey` (string), `kind` (string), `previous` (string), `status` (string), `addr` (string), `endpoint` (string) | `code` (string), `endpointId` (string) |
| `intent.submitted` | [`sai-core/src/trade.rs`](../sai-core/src/trade.rs) | `info` | `intentKey` (string), `kind` (string), `addr` (string), `endpoint` (string) | `txHash` (string), `txHashInvalid` (boolean), `endpointId` (string) |
| `intent.status_write_failed` | [`sai-core/src/trade.rs`](../sai-core/src/trade.rs) | `warn` | `intentKey` (string), `addr` (string), `endpoint` (string), `status` (string), `errorType` (string), `code` (string) | `endpointId` (string) |
| `intent.wait.start` | [`sai-core/src/wait.rs`](../sai-core/src/wait.rs) | `info` | `intentKey` (string), `addr` (string), `endpoint` (string), `timeoutMs` (integer) | `endpointId` (string) |
| `intent.wait.end` | [`sai-core/src/wait.rs`](../sai-core/src/wait.rs) | `info` | `intentKey` (string), `status` (string), `durationMs` (integer), `addr` (string), `endpoint` (string) | `endpointId` (string), `code` (string) |
| `keeper.request` | [`sai-core/src/keeper.rs`](../sai-core/src/keeper.rs) | `info`, `warn` | `operation` (string), `endpoint` (string), `authenticated` (boolean), `durationMs` (integer), `status` (string) | `addr` (string), `intentKey` (string), `endpointId` (string), `code` (string), `error` (string), `httpStatus` (integer), `keeperErrors` (object[]), `keeperErrorCount` (integer) |
| `log.dropped` | [`sai-core/src/log.rs`](../sai-core/src/log.rs) | `warn` | `count` (integer) | None |
| `mcp.server_start` | [`sai/src/mcp.rs`](../sai/src/mcp.rs) | `info` | `keeper` (string), `websocket` (string), `lcd` (string) | None |
| `mcp.tool_call` | [`sai/src/mcp.rs`](../sai/src/mcp.rs) | `info` | `tool` (string), `callId` (string), `arguments` (object) | `operation` (string), `unknownArguments` (integer), `unknownArgumentMetadata` (object[]) |
| `mcp.tool_result` | [`sai/src/mcp.rs`](../sai/src/mcp.rs) | `info`, `warn`, `error` | `tool` (string), `callId` (string), `ok` (boolean), `durationMs` (integer) | `operation` (string), `code` (string), `error` (string), `errorType` (string), `account` (string) |
| `session.active` | [`sai/src/local.rs`](../sai/src/local.rs) | `info` | `addr` (string) | None |
| `session.expired` | [`sai/src/local.rs`](../sai/src/local.rs) | `warn` | `addr` (string), `expiresAt` (string), `code` (string) | `endpointId` (string) |
| `session.removed` | [`sai/src/local.rs`](../sai/src/local.rs) | `info`, `warn` | None | `addr` (string), `connectedAccounts` (integer), `code` (string), `reason` (string) |
| `session.saved` | [`sai/src/local.rs`](../sai/src/local.rs) | `info` | `addr` (string), `expiresAt` (string), `connectedAccounts` (integer) | `endpoint` (string), `endpointId` (string) |
| `update.check` | [`sai/src/update.rs`](../sai/src/update.rs) | `info`, `warn` | `ok` (boolean) | `installed` (string), `latest` (string), `updateAvailable` (boolean), `installKind` (string), `code` (string), `error` (string) |
| `update.mcp_repair` | [`sai/src/mcp_registration/update_repair.rs`](../sai/src/mcp_registration/update_repair.rs) | `info`, `warn` | `background` (boolean), `clients` (object[]), `notes` (string[]) | None |
| `update.result` | [`sai/src/update.rs`](../sai/src/update.rs) | `info`, `warn` | `status` (string), `rolledBack` (boolean), `background` (boolean) | `installed` (string), `target` (string), `message` (string), `code` (string) |
| `update.scheduled` | [`sai/src/update.rs`](../sai/src/update.rs) | `info` | None | None |
| `watch.disconnected` | [`sai/src/reads.rs`](../sai/src/reads.rs) | `warn` | `code` (string), `errorType` (string), `endpoint` (string) | `endpointId` (string) |
