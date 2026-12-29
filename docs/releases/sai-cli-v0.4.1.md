# Sai CLI v0.4.1

`sai update` now works on a binary that you downloaded from the releases page
on Linux or macOS. In 0.4.0 it refused, and the installer refused to replace
that file.

## Upgrade

- [Upgrade from the Python CLI](https://github.com/SaiDotFun/open-sai#upgrading-from-the-python-cli) to keep your profile and run the native CLI.
- If `sai update` says "This launcher is managed outside sai", run the
  installer once. It replaces the binary in `~/.local/bin` and prints where
  it kept the old one. If your copy is in another directory, put
  `~/.local/bin` first on your `PATH` before you run it.
  Your settings and accounts stay as they are.

  ```sh
  curl -fsSL https://raw.githubusercontent.com/SaiDotFun/open-sai/main/scripts/install.py | python3 -
  ```

- On Windows, if `sai update` says that Sai 0.4.1 requires a native binary, you
  still have the Python CLI. Follow
  [these steps](https://github.com/SaiDotFun/open-sai#upgrading-from-the-python-cli)
  once to move to the native one. Releases no longer include the Python CLI.
- For a manually extracted Windows copy, download and verify
  `sai-0.4.1-x86_64-pc-windows-msvc.zip`, then replace `sai.exe`. See
  [Install or Update](https://github.com/SaiDotFun/open-sai#install-or-update).
- Otherwise, run `sai update`.

## Updating a Downloaded Binary

- `sai update` puts the new release in the same place and keeps the old file.
  If the new version doesn't start, `sai` goes back to the old one. This also
  works for a binary that you built yourself.
- Background updates cover downloaded releases too, but never replace your own
  build. Turn them off with `sai config set update.auto false`.
- `sai update` still leaves package manager installs, other users' files, and
  copies outside your home directory alone. The error now names the reason
  and the next step.
  [#333](https://github.com/SaiDotFun/open-sai/issues/333)

## Other Fixes

- `sai account overview` no longer shows a dollar profit or loss for a position
  when the collateral price has no timestamp. It marks the position's risk as
  `partial` and says why.
- Account, watch, and intent commands, and the matching MCP tools, now reject an
  invalid address before they contact Keeper.
- Looking up unresolved orders with the `nibi1` form of your address now finds
  the same orders as the `0x` form. Before, the list came back empty.
- When `sai mcp install` can't find a usable `sai`, it now links to install steps
  that work. The old message suggested a `uv` command for the Python CLI.
