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
| Windows | x86-64 | `x86_64-pc-windows-msvc.zip` |

The Windows ZIP and paper MCP tools require Sai CLI 0.4.0 or later.
Check your installed version with `sai --version`.

In the download directory, compute the hash with the command for your system.

- Linux runs `sha256sum sai-*.tar.gz`.
- macOS runs `shasum -a 256 sai-*.tar.gz`.
- Windows PowerShell runs `Get-FileHash -Algorithm SHA256 sai-*.zip`.

Compare the result with the entry for the same archive in `SHA256SUMS`.
Once it matches, extract `sai` or `sai.exe` into a directory on your
`PATH`, such as `~/.local/bin`. Verify the binary with `sai --version`.

On Linux and macOS, `sai update` in 0.4.1 or later can replace a downloaded
or self-built binary with the official release. Put `sai` on your `PATH`
under your home directory. You must own the file and its directory.
On Windows, replace a manually extracted `sai.exe` with the verified copy
from the new ZIP.

The [installer](scripts/install.py) selects the native build by default and
requires Python 3.10 or later. On Linux and macOS, it installs to
`~/.local/bin` and keeps a backup when replacing a downloaded binary.
Use it once if you extracted 0.4.0 or earlier. If your old copy is elsewhere,
put `~/.local/bin` first on your `PATH` before running the installer.

```sh
curl -fsSL https://raw.githubusercontent.com/SaiDotFun/open-sai/main/scripts/install.py | python3 -
```

Put `~/.local/bin` on your `PATH`. See [Updates](docs/cli.md#updates) for
version checks, background updates, and checkout builds.

### Upgrading From the Python CLI

If you installed an official release with uv, try `sai update`. On Linux and
macOS, uv keeps the launcher and the `sai-cli` package runs the matching
native binary. On Windows x86-64, migration replaces the uv launcher with
a managed `sai.exe` at the same path.

If your version can't migrate, use the [installer](scripts/install.py).
On Linux and macOS, run `uv tool uninstall sai-cli` first to free the launcher
path, then run the command above. On Windows x86-64, keep the uv tool installed and
make sure `uv` is on your `PATH`. Run the installer from PowerShell with
Python 3.10 or later.

```powershell
Invoke-WebRequest https://raw.githubusercontent.com/SaiDotFun/open-sai/main/scripts/install.py -OutFile install.py
py -3 install.py
```

Your Sai profile, settings, and accounts stay in place. Reopen your terminal,
check `sai --version`, and reconnect your MCP client. If it still points to
the old executable, [repair its registration](docs/cli.md#mcp-server).

## Paper Trading

A fresh profile starts with a simulated $10,000 balance after `paper init`.
Paper uses public mainnet prices by default and needs no sign-in.

```sh
sai paper init
sai paper trade open --market BTC --side long --type market --amount 25 --leverage 2 --slippage 1 --reason "First paper trade" --wait
sai paper stats
sai paper verify
```

See [Paper Trading in the CLI guide](docs/cli.md#paper-trading) for orders,
fills, and reports.

## Use Sai With an Agent

Use Sai CLI 0.5.0 or later for the 16 MCP tools in this guide. Check with
`sai --version` and [update](#install-or-update) if you have an older one.

For Claude Code, run `sai mcp install claude`, then reconnect the client.
Start with `mcp_info` to see the endpoint and paper status. See the CLI
guide for [MCP setup and tools](docs/cli.md#mcp-server) and
[paper trading](docs/cli.md#paper-trading).

## How Trading Works

1. A live trade command submits right away. To review the order first, add
   `--dry-run`. The preview shows the account, order parameters, and the
   available price and cost estimates.
2. To submit only what you reviewed, pass the preview's digest with
   `--preview-digest`. It binds submission to the approved account, route, and
   applicable quote inputs. If a bound input changes, preview again and approve
   the new digest.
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
Read the [architecture decision records](docs/adr/README.md)
for repository design history.
