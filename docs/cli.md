# Native Sai CLI Guide

See [Install or Update](../README.md#install-or-update) to get the native
executable. Run `sai --help` to list the command groups, or add `--help` to
a command to see its arguments. A bare `sai` opens the interactive prompt in
a terminal.

## Settings

Sai uses `~/.sai` by default. Set `SAI_HOME` before launching the CLI or MCP
server to use another profile. Both read the profile's `config.toml`.
Settings resolve in this order: command flags, environment variables, the
config file, then defaults. MCP serve flags take precedence over root flags.

| Key | Flag | Environment Variable | Default |
| --- | --- | --- | --- |
| `keeper.endpoint` | `--endpoint` | `SAI_ENDPOINT` | Mainnet Keeper GraphQL |
| `keeper.ws_endpoint` | `--ws-endpoint` | `SAI_WS_ENDPOINT` | Derived from Keeper HTTP |
| `lcd.endpoint` | `--lcd-endpoint` | `SAI_LCD_ENDPOINT` | `https://lcd.nibiru.fi` |
| `update.auto` | | `SAI_UPDATE_AUTO` | `true` |
| `logs.enabled` | | `SAI_LOG` | `true` |
| `logs.keep_days` | | `SAI_LOG_KEEP_DAYS` | `14` |
| `trade.require_preview` | | `SAI_TRADE_REQUIRE_PREVIEW` | `false` |

```sh
sai config list
sai config get keeper.endpoint
sai config set keeper.endpoint https://sai-keeper.nibiru.fi/query
sai config unset keeper.endpoint
sai config list --paper
```

The command `config list` shows each setting's source and displays endpoint
origins. The command `config get` prints the exact value. With `--json` it
returns the key, value, and source. The paper settings are
`paper.capital_usd` at $10,000, `paper.relay_delay_blocks` at 2 blocks, and
`paper.engine_idle_minutes` at 30 minutes.

When a higher layer changes Keeper HTTP, Sai derives the WebSocket from
that URL unless the same or a higher layer supplies a WebSocket override.
Use Keeper and LCD endpoints for the same chain. To restore the mainnet
defaults, unset the saved `keeper.endpoint` and `lcd.endpoint` keys and
remove any flag or environment overrides. If a WebSocket override remains,
remove it too, including the saved `keeper.ws_endpoint` key if present.

Invalid endpoint, auto-update, and trade settings exit 2 with `INVALID_REQUEST`.
Invalid log settings report their source as `invalid`, warn on stderr,
and disable logging while the command continues. See [Errors and Diagnostics](#errors-and-diagnostics).

## Updates

```sh
sai update --check
sai --text update --check
```

The check reports the installed version and looks for a release with a
checksum for your platform.

On Linux and macOS, `sai update` replaces an installer-managed binary and,
from 0.4.1, a downloaded or self-built copy. For a copy you placed yourself,
you must own both the file and its directory under your home directory.
On Windows, use `sai update` for an installer-managed `sai.exe`.
A manual update can also check and repair supported MCP registrations.
Reconnect affected clients after repair.

On Linux and macOS, the first update moves a binary you placed yourself
into `.sai-native` in the same directory. The `sai` path becomes a link to the
selected version. If startup fails, the link returns to the old version.
`sai update` also replaces your own build of the latest version.

Eligible interactive commands can schedule a background update on these
installs. Use the setting `update.auto` or `SAI_UPDATE_AUTO=0` to disable
automatic installation. Explicit `--json` suppresses scheduling, and paper
commands skip it. A command that defaults to JSON can still schedule an
update when stdin and stderr are terminals. A background update never
replaces a binary that isn't an official release.

`sai update` won't replace the copies below. When a newer release is
available, it reports an error that says what to do instead.

- **Package manager.** Update `sai` with the tool that installed it.
- **Another user's file, or a copy outside your home directory.** Put
  `~/.local/bin` first on your `PATH` and run the installer for your own copy.
- **Not on `PATH`.** Move the binary to a directory on your `PATH` first.
- **Windows ZIP.** Download, verify, and replace `sai.exe` yourself.

On Linux and macOS, an extracted copy of 0.4.0 or earlier needs the
[installer](../README.md#install-or-update) for the first update. See
[Upgrading From the Python CLI](../README.md#upgrading-from-the-python-cli)
if your launcher came from a Python installation.

## Connect a Live Account

On Sai Web Mainnet, open **Settings** from the wallet gear. Under
**Trading connection**, find **Use on another device** and select **Sai CLI / MCP**.
The selected wallet needs an active trading session.
Check the expiry, choose **Copy session token**, and run the dialog's
`auth import` command in your own terminal. Paste into the hidden prompt or
press Enter to read the clipboard. The command binds the session to the
Keeper endpoint shown in the dialog. Point later CLI and MCP calls at that
same endpoint.

Fund the account on Sai Web before submitting a live trade. The session
authorizes trades on the account's deposited funds and can also
authorize Sai Web's one-click withdrawals through Keeper. The CLI has no
live withdrawal command. A production token expires after 30 days. Signing
out removes the local copy. Other copies remain usable until expiry.

The CLI stores sessions in `$SAI_HOME/trader/sessions.json`. The file is
owner-only, with mode `0600` on Unix and a current-user ACL on Windows.
Run `sai auth login NAME --help` for the local keystore alternative.

### Renewing Sessions

```sh
sai auth status
sai auth list
```

Reports include the session expiry. In the last three days, look for
`expiryWarning`, a runnable `renewalCommand` when available, and separate
`renewalGuidance`. Follow the reported command for the original account and
Keeper. For browser sessions, copy a fresh token for the same account and
run the reported `auth import --addr` command in your own terminal. For a
keystore session, use the reported `auth renew` command. If the report
references `SAI_RECONCILE_ENDPOINT`, supply the original private Keeper URL in
that shell before running the command.

### Accounts

Importing or signing in makes an account active. Accounts on the same
endpoint can coexist. Use `auth list` to see them, `auth use` to change the
active account, and `auth logout` to remove a local session. Removing the
active session clears the selection. The root `--as` flag selects an account
for one command. A signed-out status returns `SIGNED_OUT` with exit 6.

### Account Overview

Read a public EVM account without signing in.

```sh
sai account overview --as 0x0000000000000000000000000000000000000001
```

The overview reports balances, positions, resting orders, queued market
orders, local intents without a final outcome, and session status. It reports backed
deposits, credits, and unsettled Teller funds separately. Position size is
collateral in USD times leverage. Gross PnL is before fees and uses the
contract's -100% to +900% range. The account total requires a contract
membership check at most 60 seconds old, a USD PnL value for every position,
and no fill waiting to be indexed.

Section fields `sourceAt` and `fetchedAt` distinguish source and read
timestamps. Position rows report separate source times for indexed trades,
oracle marks, and contract thresholds. When the contract threshold or
matching position is unavailable, Sai labels any Keeper liquidation figure
as an estimate and omits distance. A section can return its own error
while the overview exits 0 with the other sections.

## MCP Server

The client launches `sai mcp serve` over stdio. Register with Claude Code,
Codex, or Cursor and reconnect the client. You can inspect changes before
writing client settings. The Claude Code preview requires `claude` on `PATH`.

```sh
sai mcp install claude --dry-run
sai mcp list
```

The command `sai mcp install claude` registers the stable launcher on
`PATH`, with `SAI_HOME` if set. Substitute `codex` or `cursor` for those
clients. For a checkout binary, see [Contributing](../CONTRIBUTING.md#register-a-checkout-binary-with-mcp).
Server endpoint settings resolve once at startup using the
[settings precedence](#settings). Restart the client after changing them.

The list marks the effective registration and shows its scope. A project
entry can override a user entry. In a trusted Codex project, check
`.codex/config.toml` if a user-level change has no effect. Sai edits Codex's
user TOML and reports project overrides for you to resolve. Custom launcher
arguments may appear as an array of placeholders such as
`"<argument hidden 1 of 2>"`.

If a launcher is stale, run `sai mcp list` from the project where you use
the client, then follow the repair command for the reported scope.
For Claude Code, `sai mcp install --client claude --scope user --repair-existing sai`
repairs an existing user-scope default registration. For a stale entry you
intend to replace, `sai mcp uninstall claude --scope user` removes only
the user registration, and `sai mcp install claude` registers it again.

The tool `mcp_info` reports the selected account, endpoints, logging status,
and `paper` context. From Sai CLI 0.5.0, the server has 16 tools:

- **Setup.** `mcp_info`, `auth_list`, and `auth_use`.
- **Reads.** `market_read` and `account_read`. Pick what to read with `view`.
- **Live trades.** Submit with `trade_open`, `trade_close`, `trade_cancel`, or
  `trade_adjust`. To see a trade first, call `preview` with an `action`, then
  pass its `previewDigest` as `preview_digest`.
- **Intents.** `intent_status` and `intent_wait`.
- **Paper trading.** `paper_run`, `paper_trade`, `paper_read`, and
  `paper_intent_wait`.

The [0.5.0 release notes](releases/sai-cli-v0.5.0.md) map the older names to
these tools. To paper trade, start a run with `paper_run` and `action=init`,
then submit with `paper_trade` and `action=open`. If the outcome is pending,
pass the returned `intentKey` as `key` to `paper_intent_wait`.
Both `intent_wait` and `paper_intent_wait` default to 10 seconds and cap
each call at 55 seconds. The CLI and MCP use the same journal when they
share a Sai home.

## Commands

| Task | Command |
| --- | --- |
| List markets for a terminal | `sai --text market list` |
| Read indexed prices as JSON | `sai market prices` |
| Stream BTC oracle prices until interrupted | `sai watch price 3` |
| Find live order options | `sai trade open --help` |
| Find intent reconciliation options | `sai intent status --help` |
| Find paper commands | `sai paper --help` |

### Live Trading

Try a market-open preview in a signed-out profile.

```sh
sai trade open --market BTC --side long --type market --amount 25 --leverage 2 --slippage 1 --dry-run
```

A preview is optional. Without `--dry-run`, the command submits right away. A
market open then uses Keeper's current price, and `--slippage` limits the fill
from there. To refuse every live trade that has no matching preview, in the CLI
and in MCP, run `sai config set trade.require_preview true`.

Use `--dry-run` to review the order before submitting. Check the account,
quantity, estimated costs, and price. Previews for existing positions
check ownership. Some position changes also require Keeper and contract
state to agree. Preview again after connecting the live account so the
digest binds that account. If a preview fails, inspect its error before
proceeding.

To submit only the order you reviewed, pass `--preview-digest`. The digest binds the
account, verified chain and contract route, order parameters, and applicable
quote inputs. A market-open confirmation takes the original reference price
as `--price` and checks price movement against the approved slippage.
For a partial close, a collateral/USD price tick can change the USD
estimate without changing the digest. Changes in estimate availability,
estimate status, or a bound position input can require a fresh approval.

Keeper's acknowledgement means the intent was admitted. Keep its
`intentKey` and check the same key with `intent status` or `intent wait`
if the outcome is unresolved. A confirmed result can arrive before the
trade history row. See the [Keeper lifecycle and actor mapping](intent-outcomes.md)
for admission and execution.

Before another partial close or margin change on the same position, wait for the
earlier one to finish with `intent wait`, because each one is sized from the
position as it is now. Other positions and new opens don't need to wait.

If Keeper gives no valid reply, or an error that isn't a clear refusal, `sai`
sends the same request again with the same key, up to three times in all. Keeper keeps one intent per key, so a
resend cannot trade twice. If there is still no clear answer, the command returns
`OUTCOME_UNKNOWN` with the key. Check that key before you send the same trade
again. Other trades can go ahead.

### Paper Trading

Follow the [paper quickstart](../README.md#paper-trading) to initialize a run.
Paper uses a local journal, a simulated balance, and prices from the
configured Keeper. Mainnet is the default. Use separate profiles for
different networks. In a fresh signed-out profile the account is `local`.
Use `--as local` to select it explicitly.

Use `sai paper account overview`, `sai paper orders`, and `sai paper fills`
to inspect the run. The `--since` and `--until` flags on `fills` take an
RFC 3339 time or a UTC date. Use `sai paper stats` for performance and
`sai paper verify` to check the journal. Use `sai paper engine stop` to
stop the local engine. To record prices in the foreground while the engine
runs, use `sai paper tape record` in a separate Sai profile.

The commands `paper watch`, `paper replay`, and `paper view` are stubs
tracked in [#301](https://github.com/SaiDotFun/open-sai/issues/301) and
[#302](https://github.com/SaiDotFun/open-sai/issues/302).

## Logs

Diagnostics go to `$SAI_HOME/logs` as daily JSONL files for the CLI,
MCP server, and updater. The directory and files are owner-only. Retention
defaults to 14 days. The setting `logs.enabled` or `SAI_LOG=0` can turn
logging off. The logger records allowlisted arguments and redacts other
values. High traffic can produce a `log.dropped` notice.

```sh
sai logs path
sai --json logs tail -n 3
sai logs stats --since 24h
```

The command `logs intent` joins a live intent's CLI and MCP trail with
Keeper's current record. Use `--offline` for the local trail or `--addr`
when Sai cannot select the account. The read leaves the ledger alone.
The command `logs run` takes a process `runId` or an MCP `callId`. When a
report includes `nextBefore`, pass it to `--before` for the next page. Use
the tool `intent_status` with `view=log` for the same intent trail in MCP.

See the [native event registry](log-events.md) for event fields and the
distinction between diagnostic logs and the paper journal.

## Errors and Diagnostics

```sh
sai --json doctor --offline --no-fix
```

The command `doctor` checks the profile, settings, MCP registrations,
session summaries, and endpoint reachability. The flag `--offline` skips
network probes, and `--no-fix` reports without repair. A signed-out warning
can still exit 0. Failed checks normally exit 1 with the report in
`error.details` for JSON. Invalid non-log settings exit 2 with
`INVALID_REQUEST`. See the [output reference](cli-output.md) for streams,
error codes, and wait results.

## Agent Skill

```sh
sai skill show
sai skill source
sai skill show --page cli
```

The command `skill show` prints bundled Markdown. The command
`skill source` returns JSON with the source commit and pinned and latest
URLs. It materializes the bundled files in the user cache.
To fetch a page from GitHub, run `sai skill show --page cli --ref main`.
The flag `--ref` takes a branch, tag, or commit, and `--page` takes the path
within the skill, such as `workflows/paper-trading`. See the
[skill's CLI reference](https://uniquedivine.com/ai-skills/sai/cli) for
`skill install` and destination options.
