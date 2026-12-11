# Wrapper that makes calling `just` show the command list
[private]
list:
    @just --list

# Build the Rust workspace in debug mode
rust-build:
    cargo build --locked --workspace

# Run the Rust workspace tests
rust-test:
    cargo test --locked --workspace

# Tag main as sai-cli/vVERSION and push it; dry run unless given --run
release VERSION *FLAGS:
    python3 scripts/release.py {{VERSION}} {{FLAGS}}

# Copy the sai skill from jiyuu into skills/sai; dry run unless given --run
sync-skill *FLAGS:
    python3 scripts/sync_skill.py {{FLAGS}}
