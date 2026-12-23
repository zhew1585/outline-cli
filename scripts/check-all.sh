#!/usr/bin/env bash
# Run every local gate and report each one's real exit status.
#
# Capture a gate's status before piping its output: `gate | tail -1 && echo
# PASS` tests `tail`, which always succeeds.
#
# Usage: bash scripts/check-all.sh [--windows] [--linux]
#   --windows  also cross-check for x86_64-pc-windows-msvc (needs the target)
#   --linux    also run the suite on real Linux in docker (needs docker)
#
# Windows does not ship. `--windows` is the only local type-check of the
# retained `#[cfg(windows)]` branches; CI runs it too (ci.yml
# `windows-source-lint`). `--linux` runs the suite on Linux from a Mac; on a
# Linux host it repeats the plain run.
set -uo pipefail

# Without `|| exit`, a failed cd would run every gate in the wrong directory.
cd "$(dirname "$0")/.." || exit 1
export PATH="$HOME/.cargo/bin:$PATH"

WITH_WINDOWS=0
WITH_LINUX=0
for arg in "$@"; do
  case "$arg" in
    --windows) WITH_WINDOWS=1 ;;
    --linux) WITH_LINUX=1 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

FAILED=()
run() {
  local name="$1"; shift
  local log
  log="$(mktemp)"
  if "$@" >"$log" 2>&1; then
    printf '  ok   %s\n' "$name"
  else
    printf '  FAIL %s\n' "$name"
    FAILED+=("$name")
    sed 's/^/         /' "$log" | tail -25
  fi
  rm -f "$log"
}

echo "local gates:"
run "cargo fmt --check" cargo fmt --all -- --check
run "cargo clippy -D warnings" cargo clippy --workspace --all-targets -- -D warnings
run "cargo test --workspace" cargo test --workspace
run "cargo doc" cargo doc --workspace --no-deps
# The shipped triples this host can build: the Apple pair on a Mac (x86_64
# is a cross-build), the musl one on x86_64 Linux (with the packages from
# scripts/install-linux-musl-toolchain.sh). A plain string, not an array:
# macOS's bash 3.2 treats an empty array as unbound under `set -u`.
case "$(uname -s)" in
  Darwin) SIZE_TARGETS="aarch64-apple-darwin x86_64-apple-darwin" ;;
  Linux) SIZE_TARGETS="x86_64-unknown-linux-musl" ;;
  *) SIZE_TARGETS="" ;;
esac
for target in $SIZE_TARGETS; do
  run "binary size (${target})" env BINARY_SIZE_TARGET="${target}" bash scripts/check-binary-size.sh
done

if [ "$WITH_WINDOWS" = 1 ]; then
  # Not a platform promise: this lints retained cfg(windows) source only.
  echo "windows source lint (cfg(windows) branches no shipped platform compiles):"
  run "win-check.sh" bash scripts/win-check.sh
fi

if [ "$WITH_LINUX" = 1 ]; then
  echo "real linux (docker):"
  # The target dir is a host mount: a full debug build fills the container's
  # own filesystem and the link fails with ENOSPC.
  #
  # --user: root ignores permission bits, so tests that expect a permission
  # failure (a write into a 0500 directory) would fail as root. CARGO_HOME
  # moves too, because the image's is root-owned.
  mkdir -p target/linux target/linux-cargo
  run "linux cargo test" docker run --rm \
    --user "$(id -u):$(id -g)" \
    -v "$PWD":/w -v "$PWD/target/linux":/linux-target \
    -v "$PWD/target/linux-cargo":/linux-cargo -w /w \
    -e CARGO_TARGET_DIR=/linux-target -e CARGO_HOME=/linux-cargo \
    rust:1.98-slim \
    cargo test --workspace
fi

echo
if [ ${#FAILED[@]} -eq 0 ]; then
  echo "all gates passed"
  exit 0
fi
printf 'FAILED: %s\n' "${FAILED[*]}"
exit 1
