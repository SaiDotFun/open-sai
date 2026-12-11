# Releasing Sai CLI

The CLI uses tags `sai-cli/vX.Y.Z` for stable releases and
`sai-cli/vX.Y.Z-rc.N` for release candidates.

## Prepare a Native Release

1. Merge a version bump for the Cargo workspace, shim, and legacy Python
   package. The shim uses `X.Y.ZrcN` for release candidates.
2. Write the upgrade guide at `docs/releases/sai-cli-vX.Y.Z.md` for a stable
   release. The generator publishes it at the start of the GitHub release
   notes. Use absolute URLs or anchors within the release notes.
3. Run the [Release workflow](../.github/workflows/release.yml) manually
   against the candidate commit with the planned tag. The workflow checks
   versions, runs the Python tests and five native smoke jobs, and stages
   the `sai-release-candidate` Actions artifact.
4. Verify the candidate checksums. Confirm the generated notes link to the
   native installation and output guides. Rehearse applicable upgrades
   and rollbacks before tagging.

Linux builds and smoke tests use glibc 2.35 on x86-64 and ARM64. macOS
builds target macOS 11 on Intel and Apple silicon. Hosted smoke tests run
on macOS 15. Windows builds and smoke tests target x86-64.

## Tag and Publish

Enable immutable releases in the repository settings. The Release workflow
uses the organization Actions secret `NIBIRU_PM` with repository
Administration read access to check that setting in rehearsal and before
publication.

On the main branch, preview the tag commands with `just release X.Y.Z`.
Add `--run` to create and push the tag. The tag workflow checks that the
commit is on main's first-parent history. It publishes the five native
archives, the legacy packages described below, and `SHA256SUMS` together.
After publication, it verifies the tag and staged file digests against
GitHub's signed release attestation. The archives have no separate Sai
signature.

Release-input pull requests also stage artifacts. The native candidate is
`sai-release-candidate`. The legacy Python-only candidate is
`sai-python-release-candidate`. Fork PRs skip checks that require the
organization secret. Run the manual workflow from an upstream branch
after review.

## Legacy Packaging and Recovery

The native release still publishes a shim wheel and sdist with the
`sai-cli` package name. The shim downloads the matching native archive
while keeping a package-managed launcher. The full Python wheel and sdist
are in `sai-cli-X.Y.Z-full-python.zip`. This is transitional packaging
tracked in [#292](https://github.com/SaiDotFun/open-sai/issues/292).

For a historical Python-only release, bump the Python package version and
enable the manual workflow's `python-only` option. Run
`just release X.Y.Z --python-only` to preview the tag. With `--run`, the
annotated tag records `Sai-Release-Mode: python-only`. The workflow stages
and publishes the full Python wheel, sdist, and checksums.

For an interrupted package-managed update, `sai update --recover` restores
the verified rollback wheel when a pending uv recovery is available.
The Unix standalone launcher uses a versioned directory and its own
pending transaction. Rerun the native installer to finish recovery before
another install. On Windows, use the original native installer or updater
from a shell with the same launcher path. See the implementation for
platform-specific recovery and receipt handling.
[Native updater](../sai/src/update/install.rs) · [Windows updater](../sai/src/update/install/windows.rs)

## Rehearse Upgrades and Rollbacks

For a release candidate, use `sai-cli/vX.Y.Z-rc.N` as the manual workflow's
planned tag. Verify the candidate artifact's hashes. If validating the
legacy package, extract its full Python ZIP in a scratch directory and
check that the wheel reports `X.Y.ZrcN`.

For a stable candidate with legacy upgrade coverage, run the strict
rehearsal before tagging. Use a Linux host with a loopback-only `unshare`
network namespace, `ip`, Python 3.11 or later, `uv`, `claude`, and `codex`.
The executables must work in a fresh user home. The preparation step needs
network access to GitHub and the Python package index.

```sh
uv build --wheel --out-dir dist
python3 scripts/release-rehearsal.py --strict dist/sai_cli-X.Y.Z-py3-none-any.whl
```

The rehearsal prefetches dependencies, then goes offline and serves
verified release assets and simulated Keeper outcomes on loopback. It
checks session and config continuity, MCP registration, the pending-intent
ledger, reconciliation, and rollback. Pass `--from VERSION` to repeat
against an older published baseline. The flag `--strict` requires the
namespace. A local practice run without it may use a dead-proxy fallback
that covers proxy-aware traffic only. Use `--verbose` to retain its private
child output or `--self-test` to check the rehearsal script.

For native cutover tests, see the archive and rollback setup in the
[distribution test reference](../tests/parity/README.md#native-distribution).
The manual cutover rehearsal uses actual Claude Code, Codex, and Cursor
clients against a local release server. Use
`python3 scripts/release-rehearsal.py --help` for the published baseline,
bridge wheel, native archive, and rehearsal shim options. Record the source
revision and archive digest with the result.

The [0.2.4 cutover procedure](https://github.com/SaiDotFun/open-sai/blob/a7278b221d06acb4c37d601cb70b61068e5113b9/README.md#rehearse-the-native-cutover-and-rollback)
is in Git history.
