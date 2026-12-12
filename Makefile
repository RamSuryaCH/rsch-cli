.PHONY: build install test lint fmt check

build:
	cargo build --release

# Installs `rsch` into ~/.cargo/bin, which should be on PATH.
install:
	cargo install --path crates/cli --locked

test:
	cargo test --workspace

lint:
	cargo clippy --workspace --all-targets -- -D warnings

fmt:
	cargo fmt --all

# What CI runs.
check:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings
	cargo test --workspace
