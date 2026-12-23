#!/usr/bin/env bash
# Verify the cargo-dist installer scripts that the generated release workflow
# pipes into a shell, against checksums pinned in this repository.
#
# dist offers no way to pin or verify that script
# (https://github.com/axodotdev/cargo-dist/issues/2420), and release.yml is
# generated and byte-compared by `dist generate --check`, so the bytes are
# verified out of band here. The installer embeds the SHA-256 of every dist
# tarball it downloads, so pinning it also pins the binary it installs.
#
# This cannot stop the installer from running: `plan` and the build legs run
# it before release-guards reports a mismatch, and later jobs reuse `plan`'s
# binary through the cargo-dist-cache artifact. It does stop the release:
# release-guards is a `local-artifacts-jobs` job, so its failure skips `host`
# and `announce`, where the GitHub Release is created.
#
# Usage:
#   ./scripts/verify-cargo-dist-installer.sh          # version from config
#   ./scripts/verify-cargo-dist-installer.sh 0.32.0
#
# Set INSTALLER_OUT_DIR to keep the verified scripts, so a caller can run the
# bytes this script just checked instead of downloading them again:
#   INSTALLER_OUT_DIR=/tmp/d ./scripts/verify-cargo-dist-installer.sh
#   sh /tmp/d/cargo-dist-installer.sh
#
# When bumping `cargo-dist-version`, refresh the pins with:
#   for f in cargo-dist-installer.sh cargo-dist-installer.ps1; do
#     curl -sSfL "https://github.com/axodotdev/cargo-dist/releases/download/v<NEW>/$f" \
#       | shasum -a 256 | sed "s|-|$f|"
#   done > scripts/cargo-dist-installers.sha256
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHECKSUM_FILE="${REPO_ROOT}/scripts/cargo-dist-installers.sha256"
CONFIG_FILE="${REPO_ROOT}/dist-workspace.toml"
RELEASE_BASE_URL="https://github.com/axodotdev/cargo-dist/releases/download"

# The installers the generated workflow pipes into a shell: the POSIX one on
# the Linux and macOS runners, the PowerShell one on the Windows runner.
INSTALLERS=(cargo-dist-installer.sh cargo-dist-installer.ps1)

# Single source of truth for the version: the same key the generated workflow
# builds its download URL from.
if [[ $# -ge 1 ]]; then
    VERSION="$1"
else
    VERSION="$(sed -n 's/^cargo-dist-version *= *"\([^"]*\)".*/\1/p' "${CONFIG_FILE}")"
fi
if [[ -z "${VERSION}" ]]; then
    echo "error: could not determine cargo-dist-version from ${CONFIG_FILE}" >&2
    exit 1
fi

# `sha256sum` on Linux runners, `shasum -a 256` on macOS; pick whichever
# exists rather than assuming a platform.
if command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
    sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
    echo "error: neither sha256sum nor shasum is available" >&2
    exit 1
fi

WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT

echo "verifying cargo-dist ${VERSION} installers against ${CHECKSUM_FILE}"
failed=0
for installer in "${INSTALLERS[@]}"; do
    expected="$(awk -v name="${installer}" '$2 == name { print $1 }' "${CHECKSUM_FILE}")"
    if [[ -z "${expected}" ]]; then
        echo "error: no pinned checksum for ${installer} in ${CHECKSUM_FILE}" >&2
        failed=1
        continue
    fi

    url="${RELEASE_BASE_URL}/v${VERSION}/${installer}"
    if ! curl --proto '=https' --tlsv1.2 -sSfL -o "${WORK_DIR}/${installer}" "${url}"; then
        echo "error: could not download ${url}" >&2
        failed=1
        continue
    fi

    actual="$(sha256 "${WORK_DIR}/${installer}")"
    if [[ "${actual}" != "${expected}" ]]; then
        echo "error: ${installer} does not match its pinned checksum" >&2
        echo "  url:      ${url}" >&2
        echo "  expected: ${expected}" >&2
        echo "  actual:   ${actual}" >&2
        echo "  Either upstream re-published the asset (bump the pin deliberately," >&2
        echo "  after reading the diff) or the release assets were tampered with." >&2
        failed=1
        continue
    fi
    echo "ok: ${installer} ${actual}"
    if [[ -n "${INSTALLER_OUT_DIR:-}" ]]; then
        mkdir -p "${INSTALLER_OUT_DIR}"
        cp "${WORK_DIR}/${installer}" "${INSTALLER_OUT_DIR}/${installer}"
    fi
done

if ((failed != 0)); then
    exit 1
fi
echo "cargo-dist installer checksums verified"
