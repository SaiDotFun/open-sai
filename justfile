# Wrapper that makes calling `just` show the command list
[private]
list:
    @just --list

# Build the Rust workspace in debug mode
rust-build:
    cargo build --locked --workspace

# Run Nextest and doctests. Linux updater tests need uv and zip on PATH and /usr/bin/python3.
test:
    cargo nextest run --locked --workspace
    cargo test --locked --workspace --doc

alias rust-test := test

# Check formatting and lint every Rust target
check:
    cargo fmt --all --check -- --config-path /dev/null
    cargo clippy --locked --workspace --all-targets -- -D warnings

# Lint installer and release scripts
lint:
    uvx ruff check scripts

# Tag main as sai-cli/vVERSION and push it; dry run unless given --run
release VERSION *FLAGS:
    python3 scripts/release.py {{VERSION}} {{FLAGS}}

# Copy the sai skill from jiyuu into skills/sai; dry run unless given --run
sync-skill *FLAGS:
    python3 scripts/sync_skill.py {{FLAGS}}
