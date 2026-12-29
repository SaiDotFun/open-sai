# Sai CLI v0.4.1

`sai update` now works on a binary that you downloaded from the releases page
on Linux or macOS. In 0.4.0 it refused, and the installer refused to replace
that file.

## Upgrade

- If `sai update` says "This launcher is managed outside sai", run the
  installer once. It replaces the binary in `~/.local/bin` and prints where
  it kept the old one. Your settings and accounts stay as they are.

  ```sh
  curl -fsSL https://raw.githubusercontent.com/SaiDotFun/open-sai/main/scripts/install.py | python3 - --native
  ```

- Otherwise, run `sai update`.
- On Windows, download and verify `sai-0.4.1-x86_64-pc-windows-msvc.zip`,
  then replace `sai.exe`. See
  [Install or Update](https://github.com/SaiDotFun/open-sai#install-or-update).

## Updating a Downloaded Binary

- The first `sai update` checks your file against the official archive for its
  version, then installs the new release in the same place. If the new version
  doesn't start, `sai` goes back to the old one.
- Background updates cover downloaded binaries too. Turn them off with
  `sai config set update.auto false`.
- `sai update` still leaves local builds, package manager installs, and other
  users' files alone. The error now names the reason and the next step.
  [#333](https://github.com/SaiDotFun/open-sai/issues/333)
