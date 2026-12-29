# Releasing Sai CLI

The CLI uses tags `sai-cli/vX.Y.Z` for stable releases and
`sai-cli/vX.Y.Z-rc.N` for release candidates.

## Local Checks

Run `just test` with Cargo Nextest installed. Linux updater tests need
`uv` and `zip` on `PATH` and the system interpreter at `/usr/bin/python3`.
They build local wheels and run uv offline.

Run `bun test ./.github/workflows.test.ts` after editing workflows. The
Release workflow runs `scripts/native_release_test.py` before packaging
to check guide links, manifests, and attestations.

## Prepare a Release

1. Merge a version bump for the Cargo workspace and the shim. The shim uses
   `X.Y.ZrcN` for release candidates.
2. Write the stable upgrade guide at `docs/releases/sai-cli-vX.Y.Z.md`. The
   release notes begin with this guide. Use absolute URLs or anchors.
3. Run the [Release workflow](../.github/workflows/release.yml) manually
   against the candidate commit with the planned tag. It checks the version,
   builds and smoke-tests the native targets, and uploads the
   `sai-release-candidate` artifact.
4. Check the candidate against `SHA256SUMS` and read the generated release
   notes. Rehearse applicable upgrades and rollbacks before tagging.

The Linux builds use glibc 2.35 on x86-64 and ARM64. macOS builds target
macOS 11 on Intel and Apple silicon. Hosted smoke tests run on macOS 15.
Windows builds and smoke tests target x86-64.

Pull requests that change the shim, release notes, packaging scripts, or
release workflows also stage a candidate. Every version bump changes
`shim/pyproject.toml`. The Release workflow calls Native Distribution once
for all five archives. You can also run Native Distribution manually to
check just the archives and shim.

Fork PRs use GitHub-hosted runners and skip checks that require the
organization secret. Run Release manually from an upstream branch to
rehearse those checks.

## Tag and Publish

Enable immutable releases in the repository settings. The Release workflow
uses the organization Actions secret `NIBIRU_PM` with repository
Administration read access to check that setting in rehearsal and before
publication.

From a clean checkout of main, preview the tag with `just release X.Y.Z`.
Add `--run` to create and push it. The workflow checks that the tagged
commit is on main's first-parent history and publishes the five native
archives, the shim wheel and sdist, and `SHA256SUMS`. It verifies the tag and
asset digests against GitHub's signed release attestation.

The shim keeps the `sai-cli` package name and downloads the native archive
matching its version. Existing uv installs can migrate through `sai update`.

## Rehearse Upgrades and Rollbacks

The installer workflows exercise native startup, launcher ownership,
interrupted updates, and rollback with local release assets. The native
distribution workflow also checks that an upgrade from the v0.1.1 uv
installation preserves the profile on Linux and Apple silicon. Intel
macOS runs the native and shim checks but skips this replay because a
historical dependency lacks a compatible wheel. Before uploading the
Windows release ZIP, Native Distribution tests both the installer and
`sai update` against a v0.4.0 uv installation.

To smoke-test the shim and MCP startup locally on Linux or macOS, use the
staged native archive for your host and build the loopback rehearsal wheel.

```sh
python3 scripts/native-dist.py rehearsal-wheel dist/rehearsal-shim
python3 scripts/release-rehearsal.py dist/native/sai-X.Y.Z-TARGET.tar.gz dist/rehearsal-shim/*.whl
```

For an interrupted package-managed update, `sai update --recover` restores
the verified rollback wheel if a pending uv recovery is available. Rerun
the installer to recover an interrupted standalone installation. On
Windows, run the installer or updater from a shell with the same launcher
path.
