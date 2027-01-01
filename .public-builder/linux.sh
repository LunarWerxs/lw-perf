#!/usr/bin/env bash
# Checks formatting, clippy lints (default, sqlite, tracy, all features), tests (default, all features), and rustdoc.
# Leaves out benchmarks, packaging, and release builds because this recipe only verifies code quality and tests.
set -uo pipefail
P=0; X=0
t(){ n=$1; shift; echo "== step $n (${SECONDS}s)"; if "$@"; then P=$((P+1)); else echo "== FAILED $n"; X=$((X+1)); fi; }
export CARGO_TERM_COLOR=never CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=line-tables-only
PATH="$HOME/.cargo/bin:$PATH"
TOOLCHAIN=1.100.1
rustup toolchain install "$TOOLCHAIN" --profile minimal --component clippy --component rustfmt || exit 1
export RUSTUP_TOOLCHAIN="$TOOLCHAIN"
cargo fetch --locked || exit 1
t fmt cargo fmt --all --check
t clippy-default cargo clippy --all-targets --locked -- -D warnings
t clippy-sqlite cargo clippy --all-targets --locked --features sqlite -- -D warnings
t clippy-tracy cargo clippy --all-targets --locked --features tracy -- -D warnings
t clippy-all cargo clippy --all-targets --locked --all-features -- -D warnings
t test-default cargo test --locked --no-fail-fast
t test-all cargo test --locked --no-fail-fast --all-features
t doc env RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked --all-features
echo "== summary pass=$P fail=$X"
[ "$X" = 0 ]
