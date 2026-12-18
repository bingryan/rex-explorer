SHELL := /bin/sh

.PHONY: pre hooks fmt lint test check build

pre:
	@command -v cargo >/dev/null 2>&1 || { echo "missing cargo; install Rust from https://rustup.rs" >&2; exit 1; }
	@command -v luajit >/dev/null 2>&1 || { echo "missing luajit; install LuaJIT first" >&2; exit 1; }
	@command -v prek >/dev/null 2>&1 || { echo "missing prek; run: brew install prek (macOS) or cargo install --locked prek" >&2; exit 1; }
	cargo fetch --locked
	prek install
	prek run --all-files

hooks:
	prek run --all-files

fmt:
	scripts/check-rustfmt.sh

lint:
	cargo clippy --workspace --all-targets --locked -- -D warnings

test:
	cargo test --workspace --locked -- --test-threads=1
	luajit lua/tests/test_rex_explorer.lua

check: fmt lint test

build:
	cargo build --release --workspace --locked
