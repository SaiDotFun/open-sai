"""Exercise the release file and attestation checks with isolated artifacts."""

from __future__ import annotations

import hashlib
import json
import re
import runpy
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

TARGETS = (
    "aarch64-apple-darwin",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "x86_64-unknown-linux-gnu",
)


# Inline targets `](target)` and reference definitions `[label]: target`.
LINK_TARGET = re.compile(
    r"\]\(\s*<?([^)\s>]*)|^\s{0,3}\[[^\]]+\]:\s*<?([^\s>]+)", re.MULTILINE
)


def unreachable_links(markdown: str) -> list[str]:
    """Link targets that would not resolve on a GitHub release page."""
    targets = (
        inline or reference for inline, reference in LINK_TARGET.findall(markdown)
    )
    return [target for target in targets if not target.startswith(("https://", "#"))]


def native_dist(
    *args: str | Path, stdin: str | None = None
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, ROOT / "scripts/native-dist.py", *args],
        capture_output=True,
        text=True,
        input=stdin,
        check=False,
    )


def packages(version: str) -> set[str]:
    return {f"sai_cli-{version}-py3-none-any.whl", f"sai_cli-{version}.tar.gz"}


def manifest(directory: Path, names: set[str]) -> str:
    return "".join(
        f"{hashlib.sha256((directory / name).read_bytes()).hexdigest()}  {name}\n"
        for name in sorted(names)
    )


@pytest.fixture
def candidate(tmp_path: Path) -> tuple[Path, Path, set[str]]:
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]
    shim = tomllib.loads((ROOT / "shim/pyproject.toml").read_text())["project"]
    archives = {f"sai-{cargo['version']}-{target}.tar.gz" for target in TARGETS}
    archives.add(f"sai-{cargo['version']}-x86_64-pc-windows-msvc.zip")
    native = tmp_path / "native CI"
    native.mkdir()
    for name in archives | packages(shim["version"]):
        (native / name).write_text(f"native CI asset {name}")
    (native / "SHA256SUMS").write_text(
        manifest(native, archives | packages(shim["version"]))
    )

    return native, tmp_path / "release", archives | packages(shim["version"])


def test_stages_native_archives_and_shim(
    candidate: tuple[Path, Path, set[str]],
) -> None:
    native, output, names = candidate
    result = native_dist("stage-release", native, output)

    assert result.returncode == 0, result.stderr
    assert {path.name for path in output.iterdir()} == names | {"SHA256SUMS"}
    for name in names:
        assert (output / name).read_bytes() == (native / name).read_bytes()
    assert (output / "SHA256SUMS").read_text() == manifest(output, names)


def test_renders_native_release_notes() -> None:
    result = native_dist("release-notes")
    assert result.returncode == 0, result.stderr

    release = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"][
        "version"
    ]
    notes = result.stdout
    assert f"`sai-{release}-x86_64-pc-windows-msvc.zip`" in notes
    assert "`SHA256SUMS`" in notes
    assert "open-sai#install-or-update" in notes


def test_prerelease_notes_name_the_candidate_archive() -> None:
    dist = runpy.run_path(str(ROOT / "scripts/native-dist.py"))
    notes = dist["release_notes"]("2.0.0-rc.1")

    assert "sai-2.0.0-rc.1-x86_64-pc-windows-msvc.zip" in notes


def test_release_notes_lead_with_the_versioned_guide(tmp_path: Path) -> None:
    dist = runpy.run_path(str(ROOT / "scripts/native-dist.py"))
    (tmp_path / "sai-cli-v2.0.0.md").write_text(
        "# Sai CLI v2.0.0\n\n## Upgrade\n\n- Make a fresh preview.\n"
    )
    guide = dist["release_guide"](tmp_path, "2.0.0")
    notes = dist["release_notes"]("2.0.0", guide)

    assert notes.startswith("## Upgrade\n\n- Make a fresh preview.\n\n")
    assert "# Sai CLI v2.0.0" not in notes
    assert notes.index("## Upgrade") < notes.index("## Choose the Sai Package")


def test_release_guide_is_required_for_stable_releases(tmp_path: Path) -> None:
    dist = runpy.run_path(str(ROOT / "scripts/native-dist.py"))

    with pytest.raises(ValueError, match="missing release guide"):
        dist["release_guide"](tmp_path, "2.0.0")
    assert dist["release_guide"](tmp_path, "2.0.0-rc.1") == ""


def test_renders_the_checked_in_guide_with_absolute_links() -> None:
    release = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"][
        "version"
    ]
    path = ROOT / f"docs/releases/sai-cli-v{release}.md"
    if not path.exists():
        pytest.skip(f"no guide for prerelease {release}")
    result = native_dist("release-notes")

    assert result.returncode == 0, result.stderr
    guide = path.read_text()
    body = guide.split("\n", 1)[1].strip()
    assert result.stdout.startswith(body + "\n\n## Choose the Sai Package")
    assert unreachable_links(result.stdout) == []


def test_release_page_links_must_be_absolute_or_anchors() -> None:
    notes = """See [install](https://github.com/SaiDotFun/open-sai#install),
[below](#upgrade), [readme](README.md#trader-cli), [docs](./docs/x.md),
[up](../README.md), [titled](docs/y.md "Y"), [bare](<docs/z.md>), [http](http://x).

[ref]: README.md
[ok]: https://example.com
"""
    assert unreachable_links(notes) == [
        "README.md#trader-cli",
        "./docs/x.md",
        "../README.md",
        "docs/y.md",
        "docs/z.md",
        "http://x",
        "README.md",
    ]


@pytest.mark.parametrize("fault", ["missing", "changed", "extra", "missing-checksum"])
def test_refuses_incomplete_or_changed_native_artifacts(candidate, fault: str) -> None:
    native, output, _ = candidate
    archive = next(native.glob("sai-*.tar.gz"))
    if fault == "missing":
        archive.unlink()
    elif fault == "changed":
        archive.write_text("different archive bytes")
    elif fault == "extra":
        (native / "unexpected.tar.gz").touch()
    else:
        (native / "SHA256SUMS").write_text("")
    result = native_dist("stage-release", native, output)

    assert result.returncode != 0
    assert "native bundle" in result.stderr
    assert not output.exists()


def test_refuses_a_release_tag_that_differs_from_the_candidate(candidate) -> None:
    native, output, _ = candidate
    result = native_dist("stage-release", native, output, "--tag", "sai-cli/v0.0.0")

    assert result.returncode != 0
    assert "does not match" in result.stderr
    assert not output.exists()


@pytest.mark.parametrize("fault", [None, "missing", "changed", "duplicate", "tag"])
def test_compares_the_verified_release_attestation(
    candidate, fault: str | None
) -> None:
    native, output, names = candidate
    result = native_dist("stage-release", native, output)
    assert result.returncode == 0, result.stderr

    tag_object = "a" * 40
    subjects = [
        {"uri": "pkg:github/SaiDotFun/open-sai", "digest": {"sha1": tag_object}}
    ]
    subjects += [
        {
            "name": name,
            "digest": {
                "sha256": hashlib.sha256((output / name).read_bytes()).hexdigest()
            },
        }
        for name in sorted(names | {"SHA256SUMS"})
    ]
    if fault == "missing":
        subjects.pop()
    elif fault == "changed":
        subjects[-1]["digest"]["sha256"] = "0" * 64
    elif fault == "duplicate":
        subjects.append(subjects[-1])
    elif fault == "tag":
        subjects[0]["digest"]["sha1"] = "b" * 40

    verified = json.dumps({"verificationResult": {"statement": {"subject": subjects}}})
    result = native_dist("check-attestation", output, tag_object, stdin=verified)

    assert (result.returncode == 0) is (fault is None), result.stderr
