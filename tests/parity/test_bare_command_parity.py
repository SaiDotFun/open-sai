"""Check bare commands against the current Python CLI and explicit help."""

import json
import os
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest
from compare import legacy_help
from sai_cli.sai_cli import main
from sai_cli.tests.test_bare_help import required_commands
from test_intent_wait import WAIT_HELP_PYTHON, WAIT_HELP_RUST

with Path(__file__).with_name("cases.toml").open("rb") as manifest:
    BARE_LEAVES = [
        tuple(case["args"])
        for case in tomllib.load(manifest)["case"]
        if case["name"].startswith("bare-help-")
        or case["name"] == "account-balances-missing-address"
    ]


def invoke(binary: str, home: Path, *args: str) -> subprocess.CompletedProcess[bytes]:
    home.mkdir(exist_ok=True)
    return subprocess.run(
        [binary, *args],
        cwd=home,
        env={
            "HOME": str(home),
            "SAI_HOME": str(home / "sai"),
            "SAI_LOG": "false",
            "SAI_UPDATE_AUTO": "false",
            "SAI_ENDPOINT": "http://127.0.0.1:1",
            "SAI_WS_ENDPOINT": "ws://127.0.0.1:1",
            "SAI_LCD_ENDPOINT": "http://127.0.0.1:1",
            "PATH": os.defpath,
            "TERM": "dumb",
            "PYTHONUTF8": "1",
        },
        stdin=subprocess.DEVNULL,
        capture_output=True,
        check=False,
        timeout=10,
    )


@pytest.fixture
def binaries(cli_pair: tuple[tuple[str, ...], tuple[str, ...]]) -> tuple[str, str]:
    return str(Path(sys.executable).with_name("sai")), cli_pair[1][0]


def test_manifest_covers_every_required_python_command() -> None:
    assert sorted(BARE_LEAVES) == sorted(required_commands(main))


@pytest.mark.parametrize("args", BARE_LEAVES, ids=" ".join)
def test_bare_leaf_prints_full_help_and_json_usage(
    binaries: tuple[str, str], tmp_path: Path, args: tuple[str, ...]
) -> None:
    python, rust = binaries
    expected = invoke(python, tmp_path / "python", *args, "--help")
    assert expected.returncode == 0
    assert expected.stderr == b""
    assert expected.stdout.startswith(b"Usage:") and b"--help" in expected.stdout

    errors = []
    comparisons = (("python", python), ("rust", rust))
    for label, binary in comparisons:
        home = tmp_path / label
        machine = invoke(binary, home, "--json", *args)
        if label == "rust" and args[0] == "watch":
            bare = invoke(binary, home, *args)
            assert bare.returncode == machine.returncode == 2
            assert bare.stdout == machine.stdout == b""
            assert bare.stderr == machine.stderr
            errors.append(json.loads(machine.stderr)["error"])
            continue
        text_flags = ("--text",) if label == "rust" else ()
        bare = invoke(binary, home, *text_flags, *args)

        assert bare.returncode == machine.returncode == 2
        assert bare.stdout == machine.stderr == b""
        help_text = bare.stderr
        if label == "rust":
            help_text = documented_rust_help(args, help_text)
        assert help_text == expected.stdout
        error = json.loads(machine.stdout)["error"]
        assert error["code"] == "INVALID_REQUEST"
        assert error["message"].startswith("Missing ")
        errors.append(error)
    assert errors[0] == errors[1]

    help_result = invoke(rust, tmp_path / "rust", *args, "--help")
    assert help_result.returncode == 0
    assert help_result.stderr == b""
    assert documented_rust_help(args, help_result.stdout) == expected.stdout


def documented_rust_help(args: tuple[str, ...], help_text: bytes) -> bytes:
    """Map the Rust help that intentionally differs back to Python's."""
    help_text = legacy_help(help_text.decode()).encode()
    if args == ("intent", "wait"):
        # Rust documents the account-first form and the 60 s default (#271).
        assert WAIT_HELP_RUST in help_text
        return help_text.replace(WAIT_HELP_RUST, WAIT_HELP_PYTHON)
    return help_text


@pytest.mark.parametrize(
    "group",
    [
        "account",
        "auth",
        "config",
        "intent",
        "logs",
        "market",
        "mcp",
        "skill",
        "trade",
        "watch",
    ],
)
def test_bare_group(binaries: tuple[str, str], tmp_path: Path, group: str) -> None:
    for label, binary in zip(("python", "rust"), binaries, strict=True):
        home = tmp_path / label
        help_result = invoke(binary, home, group, "--help")
        assert help_result.returncode == 0
        assert help_result.stderr == b""
        assert f"Usage: sai {group}".encode() in help_result.stdout

        bare = invoke(binary, home, group)
        if group == "mcp":
            assert bare.returncode == 0
            assert bare.stderr == b"" and b"Usage: sai mcp" in bare.stdout
        else:
            assert bare.returncode == 2
            assert bare.stdout == b""
            assert bare.stderr.startswith(f"Usage: sai {group} ".encode())
            assert f"Try 'sai {group} --help' for help.".encode() in bare.stderr
            expected = b"Invalid arguments to auth." if group == "auth" else b"Options:"
            assert expected in bare.stderr


def test_bare_trade_group_matches_python(
    binaries: tuple[str, str], tmp_path: Path
) -> None:
    python, rust = binaries
    for args in (("trade",), ("--json", "trade")):
        expected = invoke(python, tmp_path / "python", *args)
        actual = invoke(rust, tmp_path / "rust", *args)
        assert actual.returncode == expected.returncode == 2
        assert actual.stdout == expected.stdout
        assert actual.stderr == expected.stderr

    expected = invoke(python, tmp_path / "python", "trade", "--help")
    actual = invoke(rust, tmp_path / "rust", "trade", "--help")
    assert actual.returncode == expected.returncode == 0
    assert actual.stderr == expected.stderr == b""
    assert actual.stdout == expected.stdout


def test_root_help_and_json_usage(binaries: tuple[str, str], tmp_path: Path) -> None:
    for label, binary in zip(("python", "rust"), binaries, strict=True):
        home = tmp_path / label
        help_result = invoke(binary, home, "--help")
        assert help_result.returncode == 0
        assert help_result.stderr == b"" and b"Usage: sai " in help_result.stdout

        machine = invoke(binary, home, "--json")
        assert machine.returncode == 2
        assert machine.stderr == b""
        assert json.loads(machine.stdout) == {
            "error": {
                "code": "INVALID_REQUEST",
                "message": "Pass a command when using --json.",
                "retryable": False,
            }
        }


def test_bare_root_starts_repl(binaries: tuple[str, str], tmp_path: Path) -> None:
    for label, binary in zip(("python", "rust"), binaries, strict=True):
        home = tmp_path / label
        bare = invoke(binary, home)
        assert bare.returncode == 0
        assert bare.stderr == b""
        assert b"Enter a command, 'help', or 'exit'." in bare.stdout


@pytest.mark.parametrize(
    ("args", "message"),
    [
        (("config", "set", "update.auto"), "Missing argument 'VALUE'."),
        (("trade", "open", "--market", "1"), "Missing option '--side'."),
    ],
)
def test_partial_input_reports_the_missing_parameter(
    binaries: tuple[str, str], tmp_path: Path, args: tuple[str, ...], message: str
) -> None:
    for label, binary in zip(("python", "rust"), binaries, strict=True):
        flags = ("--text",) if label == "rust" else ()
        partial = invoke(binary, tmp_path / label, *flags, *args)
        assert partial.returncode == 2
        assert partial.stdout == b""
        assert message.encode() in partial.stderr
        assert b"Options:" not in partial.stderr


@pytest.mark.parametrize("options", [(), ("--side", "long")], ids=["side", "type"])
@pytest.mark.parametrize("prefix", [(), ("--json",)], ids=["text", "json"])
def test_trade_open_missing_choices_match_python(
    binaries: tuple[str, str],
    tmp_path: Path,
    options: tuple[str, ...],
    prefix: tuple[str, ...],
) -> None:
    python, rust = binaries
    args = (*prefix, "trade", "open", "--market", "1", *options)
    expected = invoke(python, tmp_path / "python", *args)
    flags = () if prefix else ("--text",)
    actual = invoke(rust, tmp_path / "rust", *flags, *args)
    assert actual.returncode == expected.returncode == 2
    assert actual.stdout == expected.stdout
    assert actual.stderr == expected.stderr
