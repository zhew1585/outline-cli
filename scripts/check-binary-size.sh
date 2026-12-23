#!/usr/bin/env bash
# Assert the shipped `otl` binary stays inside its size budget, and fail the
# build when it does not.
#
# Two checks:
#   * a per-target regression budget, ~8% above that target's measurement,
#     so one fat dependency fails the build but a toolchain bump does not;
#   * the 5,000,000-byte size ceiling (the ~5 MB distribution promise), for
#     every target. For x86_64-unknown-linux-musl 8% above measurement is
#     past the promise, so its budget is the ceiling itself.
#
# Targets differ in size by architecture and by platform, and the two
# compound, so a new target needs its own measurement, never an
# extrapolation.
#
# Fat LTO matters: `[profile.dist]` inherits it from `[profile.release]`;
# dist's default `lto = "thin"` measured 0.5-0.7 MB larger.
#
# `--profile dist` (= release: opt-level="s", fat LTO, codegen-units=1,
# strip="symbols", panic="abort"), 2026-08:
#
#   target                        measured     budget    of budget
#   aarch64-apple-darwin         3,782,224  4,080,000        93%
#   x86_64-apple-darwin          4,369,768  4,720,000        93%
#   x86_64-unknown-linux-musl    4,961,552  5,000,000        99%   (2026-12)
#
# The Apple figures are the larger of the local and CI measurements, since CI
# gates. The musl figure was measured in an ubuntu:22.04 container (gcc
# 11.4), the image the release builds it on; its size moves with the C
# compiler.
#
# The musl row reads 99%, so its build log warns on every run, and it has
# 38,448 B (0.8%) of headroom under the promise. Growth there is a product
# decision about the promise, not a row to raise.
#
# At 95% or more of a budget, re-measure and update this table. When raising
# a budget, update the measurement in the same commit and say which
# dependency bought the space.
#
# Usage:
#   ./scripts/check-binary-size.sh                          # host target
#   BINARY_SIZE_TARGET=x86_64-apple-darwin ./scripts/check-binary-size.sh
#   MAX_BINARY_SIZE_BYTES=3000000 ./scripts/check-binary-size.sh   # override
#   BINARY_SIZE_WARN_PERCENT=90 ./scripts/check-binary-size.sh
#   BINARY_SIZE_PROFILE=release ./scripts/check-binary-size.sh
#   SKIP_BUILD=1 ./scripts/check-binary-size.sh             # measure as-is
set -euo pipefail

# The size promise, in bytes. Applies to every target, overridable only to
# make the check stricter in an experiment - never relax it here.
SIZE_CEILING_BYTES="${SIZE_CEILING_BYTES:-5000000}"

# Percentage of a budget at which the build passes but warns.
WARN_PERCENT="${BINARY_SIZE_WARN_PERCENT:-95}"

# Cargo profile to measure. Default `dist` is the profile cargo-dist builds
# release artifacts with, i.e. exactly what users download.
PROFILE="${BINARY_SIZE_PROFILE:-dist}"

# Rust target triple to build for. Empty means the host; CI names the triple
# it publishes so the gate measures the shipped artifact.
TARGET="${BINARY_SIZE_TARGET:-}"

# Binary name is fixed by the CLI contract (SPEC.md): crate `outline-cli`,
# binary `otl`.
PACKAGE="outline-cli"
BIN_NAME="otl"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# Resolve the host triple once: needed both to pick a budget and to decide
# which RUSTFLAGS dist would apply.
HOST_TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
EFFECTIVE_TARGET="${TARGET:-${HOST_TRIPLE}}"

# Per-target regression budgets, from the table above.
# scripts/check-release-gating.sh asserts that every triple in
# dist-workspace.toml has a row here.
budget_for_target() {
    case "$1" in
        aarch64-apple-darwin) echo 4080000 ;;
        x86_64-apple-darwin) echo 4720000 ;;
        x86_64-unknown-linux-musl) echo 5000000 ;;
        *) echo "" ;;
    esac
}

BUDGET="${MAX_BINARY_SIZE_BYTES:-$(budget_for_target "${EFFECTIVE_TARGET}")}"

# Cargo puts `dev`/`test` output in target/debug and every other profile in
# target/<profile>, prefixed by the triple when --target is used.
case "${PROFILE}" in
    dev | test) PROFILE_SUBDIR="debug" ;;
    *) PROFILE_SUBDIR="${PROFILE}" ;;
esac
if [[ -n "${TARGET}" ]]; then
    OUT_DIR="${REPO_ROOT}/target/${TARGET}/${PROFILE_SUBDIR}"
else
    OUT_DIR="${REPO_ROOT}/target/${PROFILE_SUBDIR}"
fi

# Mirror the RUSTFLAGS cargo-dist appends per target (cargo-dist 0.32.0,
# cargo-dist/src/build/cargo.rs), so the measured binary is the shipped one
# and `dist build` later in the same job reuses this compilation. If
# dist-workspace.toml ever sets `msvc-crt-static = false`, drop the msvc arm.
case "${EFFECTIVE_TARGET}" in
    *-msvc) DIST_RUSTFLAGS=" -Ctarget-feature=+crt-static" ;;
    *-musl) DIST_RUSTFLAGS=" -Ctarget-feature=+crt-static -Clink-self-contained=yes" ;;
    *) DIST_RUSTFLAGS="" ;;
esac

if [[ "${SKIP_BUILD:-0}" != "1" ]]; then
    build_args=(--profile "${PROFILE}" -p "${PACKAGE}"
        --manifest-path "${REPO_ROOT}/Cargo.toml")
    if [[ -n "${TARGET}" ]]; then
        build_args+=(--target "${TARGET}")
    fi
    RUSTFLAGS="${RUSTFLAGS:-}${DIST_RUSTFLAGS}" cargo build "${build_args[@]}"
fi

# Probe otl.exe too, for a Windows target under Git Bash.
BIN=""
for candidate in "${OUT_DIR}/${BIN_NAME}" "${OUT_DIR}/${BIN_NAME}.exe"; do
    if [[ -f "${candidate}" ]]; then
        BIN="${candidate}"
        break
    fi
done
if [[ -z "${BIN}" ]]; then
    echo "error: no ${BIN_NAME} binary in ${OUT_DIR} (looked for ${BIN_NAME} and ${BIN_NAME}.exe)" >&2
    exit 1
fi

SIZE_BYTES="$(wc -c < "${BIN}" | tr -d '[:space:]')"

# Integer arithmetic only: no bc/python dependency, and no float rounding
# deciding whether the build passes.
printf 'binary: %s\n' "${BIN}"
printf 'target: %s\n' "${EFFECTIVE_TARGET}"
printf 'size:   %s bytes (%d.%02d MiB)\n' \
    "${SIZE_BYTES}" \
    "$((SIZE_BYTES / 1048576))" \
    "$((SIZE_BYTES % 1048576 * 100 / 1048576))"

ceiling_percent=$((SIZE_BYTES * 100 / SIZE_CEILING_BYTES))
printf 'cap:    %s%% of the %s byte promise\n' "${ceiling_percent}" "${SIZE_CEILING_BYTES}"

failed=0

if [[ -z "${BUDGET}" ]]; then
    # An unpublished triple (a local host, or a new target not yet measured):
    # enforce only the promise.
    echo "note: no regression budget is defined for ${EFFECTIVE_TARGET}; enforcing only the size ceiling" >&2
    echo "      (add a measured row to budget_for_target() before publishing this target)" >&2
else
    percent=$((SIZE_BYTES * 100 / BUDGET))
    printf 'budget: %s%% of the %s byte budget for this target\n' "${percent}" "${BUDGET}"
    if ((SIZE_BYTES > BUDGET)); then
        echo "error: ${BIN_NAME} for ${EFFECTIVE_TARGET} is ${SIZE_BYTES} bytes, over its ${BUDGET} byte budget by $((SIZE_BYTES - BUDGET)) bytes" >&2
        echo "hint: inspect what grew with 'cargo bloat --profile ${PROFILE} -p ${PACKAGE} --target ${EFFECTIVE_TARGET}'" >&2
        echo "hint: budgets are per target and derived from measurements; if this target legitimately" >&2
        echo "      grew, re-measure and update the table in this script's header in the same commit" >&2
        failed=1
    elif ((percent >= WARN_PERCENT)); then
        # A warning, not a failure: surface the squeeze while there is room
        # to act.
        warning="${BIN_NAME} for ${EFFECTIVE_TARGET} is at ${percent}% of its ${BUDGET} byte budget (warn at ${WARN_PERCENT}%); find what grew before the gate turns red"
        echo "::warning::${warning}"
        echo "warning: ${warning}" >&2
    fi
fi

# The promise is checked independently of the regression budget, so no future
# budget edit can quietly authorise shipping more than the promise allows.
if ((SIZE_BYTES > SIZE_CEILING_BYTES)); then
    echo "error: ${BIN_NAME} for ${EFFECTIVE_TARGET} is ${SIZE_BYTES} bytes, past the ${SIZE_CEILING_BYTES} byte size promise" >&2
    echo "hint: this is a product decision, not a threshold to edit - the promise is ~5 MB" >&2
    failed=1
elif ((ceiling_percent >= 95)); then
    warning="${BIN_NAME} for ${EFFECTIVE_TARGET} is at ${ceiling_percent}% of the ~5 MB size promise"
    echo "::warning::${warning}"
    echo "warning: ${warning}" >&2
fi

if ((failed != 0)); then
    exit 1
fi
echo "binary size gate passed"
