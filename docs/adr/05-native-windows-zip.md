# Windows Ships a Native ZIP and Migrates from uv in Place

## Status

Implemented

## Context

Windows users had a Python fallback after the first native release. They
needed the Rust CLI for paper trading and the native MCP tools. Existing MCP
registrations can point directly to the uv launcher.
[SaiDotFun/open-sai#260](https://github.com/SaiDotFun/open-sai/issues/260)

## Decision

Ship a native ZIP for Windows x86-64 starting with the `sai-cli` 0.4.0
release. When `sai update` migrates a Windows uv install, it verifies and
checks the native build before replacing the public launcher with `sai.exe`
at the same path. The standalone installer can also migrate an existing uv
launcher.
[SaiDotFun/open-sai#322](https://github.com/SaiDotFun/open-sai/pull/322)

## Consequences

Existing MCP registrations keep working at the same path. Migration removes
that launcher from the uv installation receipt, so uninstalling the old
Python tool leaves the native executable in place. If an older launcher
can't migrate itself,
[run the installer](../../README.md#upgrading-from-the-python-cli).
Use `sai update` for managed installs and replace manually extracted copies
with the verified executable from the next ZIP. On Windows, session files have
owner-only permissions. [Sai 0.4.0 Release Notes](../releases/sai-cli-v0.4.0.md#native-windows-builds)
