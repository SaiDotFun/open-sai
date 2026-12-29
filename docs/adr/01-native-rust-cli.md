# The Native Rust CLI Is the Product

## Status

Implemented

## Context

Sai 0.2.0 shipped the first native Rust CLI. The Python CLI was frozen except
for fixes to breakage and stayed available for Windows, which still needed a
Python build. Native Windows support removed that dependency.
[SaiDotFun/open-sai#262](https://github.com/SaiDotFun/open-sai/pull/262),
[SaiDotFun/open-sai#260](https://github.com/SaiDotFun/open-sai/issues/260)

## Decision

Develop and ship the Rust `sai` executable as the CLI and MCP server. Publish
native archives and a uv shim wheel that downloads and runs the matching
executable. [SaiDotFun/open-sai#246](https://github.com/SaiDotFun/open-sai/pull/246)

## Consequences

The CLI and MCP server share one Rust implementation. Releases include
the [uv launcher](../../shim/README.md) for Linux and macOS. They no longer
include a separate Python CLI. Windows uses the [native ZIP](05-native-windows-zip.md).
[SaiDotFun/open-sai#292](https://github.com/SaiDotFun/open-sai/issues/292).
