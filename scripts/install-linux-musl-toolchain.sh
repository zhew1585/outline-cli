#!/usr/bin/env bash
# Install everything a Linux release build of `otl` needs to target
# x86_64-unknown-linux-musl (see dist-workspace.toml `targets`).
#
# Shared by .github/build-setup/release-build-setup.yml (the release build)
# and .github/workflows/binary-size.yml (the pre-merge musl build), so the
# two cannot drift apart.
#
# aws-lc-sys (rustls's crypto provider) compiles C, so a musl target needs
# `musl-gcc` (from musl-tools, picked up by the `cc` crate), `cmake`, and
# `libclang` for bindgen when no pre-generated binding matches the target.
#
# Debian/Ubuntu CI only. `--yes` is required: a GitHub Actions step has stdin
# on /dev/null, so apt's prompt would read EOF and abort.
set -euo pipefail

# Rust target triple this toolchain is for.
MUSL_TARGET="x86_64-unknown-linux-musl"

# Debian packages required to compile aws-lc-sys for a musl target.
APT_PACKAGES=(musl-tools cmake clang libclang-dev)

if ! command -v apt-get >/dev/null 2>&1; then
    echo "error: apt-get not found; this script targets Debian/Ubuntu CI runners" >&2
    exit 1
fi

export DEBIAN_FRONTEND=noninteractive
sudo apt-get update
sudo apt-get install --yes --no-install-recommends "${APT_PACKAGES[@]}"

# Fail loudly here rather than inside a confusing linker error later.
musl-gcc --version >/dev/null
echo "musl-gcc: $(command -v musl-gcc)"

# Idempotent: cargo-dist also adds the target itself, and re-adding an
# installed target is a no-op.
if command -v rustup >/dev/null 2>&1; then
    rustup target add "${MUSL_TARGET}"
else
    echo "note: rustup not on PATH; assuming ${MUSL_TARGET} std is already present" >&2
fi
