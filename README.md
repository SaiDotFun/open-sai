# Sai CLI

`sai` is the native command-line client for Sai perpetuals. Start with a
public price read. Follow prices with `sai watch price 3` for BTC. Rehearse
with [paper trading](#paper-trading) or a [live-order preview](docs/cli.md#live-trading),
then connect an account when you're ready to trade live.

```sh
sai market prices
```

- **Agent.** Register the [MCP server](#use-sai-with-an-agent) and try a paper trade.
- **Bot.** Read JSON from the CLI and place a simulated order with the [example bot](examples/README.md).
- **Terminal.** Run `sai --text market list` for a table of markets.

## Install or Update

Download the archive for your system and the `SHA256SUMS` file from
[Sai CLI releases](https://github.com/SaiDotFun/open-sai/releases).

| System | Architecture | Archive suffix |
| --- | --- | --- |
| Linux | x86-64 | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux | ARM64 | `aarch64-unknown-linux-gnu.tar.gz` |
| macOS | Intel | `x86_64-apple-darwin.tar.gz` |
| macOS | Apple silicon | `aarch64-apple-darwin.tar.gz` |
| Windows | x86-64 | `x86_64-pc-windows-msvc.zip` (0.4.0 and later) |

In the download directory, compute the hash with the command for your system.

- Linux runs `sha256sum sai-*.tar.gz`.
- macOS runs `shasum -a 256 sai-*.tar.gz`.
- Windows PowerShell runs `Get-FileHash -Algorithm SHA256 sai-*.zip`.

Compare the result with the entry for the same archive in `SHA256SUMS`.
Once it matches, extract `sai` or `sai.exe` into a directory on your
`PATH`. Verify the binary with `sai --version`. To update an extracted
binary, download, verify, and replace it with the newer release.

On Linux or macOS, the installer can create a managed native installation
under `~/.local/bin`. It needs Python 3.10 or later.

```sh
curl -fsSL https://raw.githubusercontent.com/SaiDotFun/open-sai/main/scripts/install.py | python3 - --native
```

Put `~/.local/bin` on your `PATH`. Managed installations update with
`sai update`. See [Updates](docs/cli.md#updates) for checks and checkout builds.

### Upgrading From the Python CLI

Install the native binary using either method above and check which `sai`
your shell resolves. Keep using the same Sai home for your settings and
accounts. If your package-managed installation already supports the native
transition, `sai update` can migrate the launcher in place. Reopen your
terminal and reconnect your MCP client after switching. If the client still
points to the old executable, see [MCP registration](docs/cli.md#mcp-server).

## Paper Trading

A fresh profile starts with a simulated $10,000 balance after `paper init`.
Paper uses public mainnet prices by default and needs no sign-in.

```sh
sai paper init
sai paper trade open --market BTC --side long --type market --amount 25 --leverage 2 --slippage 1 --reason "First paper trade" --wait
sai paper stats
sai paper verify
```

Run `sai skill show --page paper-trading` or read the
[paper trading workflow](https://uniquedivine.com/ai-skills/sai/workflows/paper-trading)
for orders, fills, and reports.

## Use Sai With an Agent

Register the stdio server with your MCP client. For Claude Code, run
`sai mcp install claude`, then reconnect the client. Start with `mcp_info`
to see the endpoint and `paper` status. The server lists 24 `paper_*`
tools. Call `paper_init` in a fresh profile, then try `paper_stats`. The
CLI and MCP share the paper journal when they use the same Sai home.

Run `sai skill show` for the bundled agent instructions. See the
[native guide](docs/cli.md#mcp-server) for other clients and
[skill commands](docs/cli.md#agent-skill) for source links and installation.

## How Trading Works

1. Preview a live order with `--dry-run`. The preview shows the account,
   order parameters, and the available price and cost estimates.
2. Pass the preview's digest with `--preview-digest` to bind submission to
   the approved account, route, and applicable quote inputs. If a bound input
   changes, preview again and approve the new digest.
3. Keeper acceptance confirms admission. Execution has its own outcome.
   Keep the intent key and check it before retrying an unresolved trade.

See [Connect a Live Account](docs/cli.md#connect-a-live-account) when you're
ready to grant trading access, and [Live Trading](docs/cli.md#live-trading)
for confirmation and recovery.

## Output and Help

Finite data commands such as `sai market prices` default to JSON. Add
`--text` for the command's terminal renderer. Run `sai --help` for commands
and see the [output reference](docs/cli-output.md) and
[native CLI guide](docs/cli.md) for formats and diagnostics.

## Contribute

See [Contributing](CONTRIBUTING.md) for checkout builds and skill updates.
Read the [architecture decision records](https://github.com/SaiDotFun/open-sai/blob/f1e8221208c0dee90b1efedc81e143fa2204877e/docs/adr/README.md)
for repository design history.
