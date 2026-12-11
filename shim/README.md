# Sai Native Shim

The `sai-cli` wheel in this directory gives `uv tool` and `uvx` a Python
entry point for the native Sai CLI. The shim uses its own package version to
select the `sai-cli/vVERSION` tag and the archive for the current platform.
It checks `SHA256SUMS` before extracting the binary. The verified executable
lives at `$SAI_HOME/bin/shim/VERSION/TARGET/ARCHIVE_SHA256/sai` and runs
without network access on subsequent launches.

The shim passes its Python `sys.prefix` as `SAI_NATIVE_UV_PREFIX` when
launching the native CLI. The native updater uses uv's receipt to tell
a persistent tool install from an isolated `uvx` run.

The Native Distribution workflow builds the shim, five native archives,
and `SHA256SUMS`. The Release workflow publishes those files with the
standard `sai-cli` wheel and sdist filenames.
