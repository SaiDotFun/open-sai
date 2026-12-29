"""Build the real native binaries used by the Linux installer rehearsal."""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MUTATION = """
    if args.get(1).is_some_and(|arg| arg == "mcp")
        && args.get(2).is_some_and(|arg| arg == "serve")
        && Path::new(&args[0]).ends_with(".local/bin/sai")
    {
        eprintln!("installed MCP startup mutation");
        return process::ExitCode::FAILURE;
    }
"""


def build(source: Path, target: Path, output: Path) -> None:
    subprocess.run(
        ["cargo", "build", "--locked", "--bin", "sai", "--target-dir", target],
        cwd=source,
        check=True,
    )
    shutil.copy2(target / "debug/sai", output)
    subprocess.run(["strip", "--strip-debug", output], check=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    output = parser.parse_args().output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
    build(ROOT, target, output / "sai")

    with tempfile.TemporaryDirectory(prefix="sai-installer-source-") as scratch:
        source = Path(scratch)
        archive = subprocess.check_output(["git", "-C", ROOT, "archive", "HEAD"])
        subprocess.run(["tar", "-x", "-C", source], input=archive, check=True)
        main_rs = source / "sai/src/main.rs"
        text = main_rs.read_text()
        marker = "    let args: Vec<_> = env::args_os().collect();"
        if text.count(marker) != 1:
            raise SystemExit("Could not insert the installed MCP failure fixture")
        main_rs.write_text(text.replace(marker, marker + MUTATION))
        build(source, target, output / "sai-mutant")


if __name__ == "__main__":
    main()
