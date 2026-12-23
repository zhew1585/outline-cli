#!/usr/bin/env bash
# Type-check and lint the workspace for Windows, from a Unix machine.
#
# Catches `std::os::unix` or `std::os::windows` use without a `cfg` guard,
# which compiles on the host and breaks the other platform.
#
# reqwest's `rustls` feature pulls in aws-lc-sys, whose build script needs
# `windows.h` and cannot cross-compile, so the check swaps in
# `rustls-no-provider` (no crypto runs in a lint). That swap must never be
# committed: reqwest panics at runtime without a provider. The trap restores
# the manifest on every exit path, including Ctrl-C.
set -euo pipefail

TARGET="${1:-x86_64-pc-windows-msvc}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if ! rustup target list --installed | grep -qx "$TARGET"; then
    echo "installing target $TARGET" >&2
    rustup target add "$TARGET"
fi

BACKUP="$(mktemp -d)"
cp Cargo.toml Cargo.lock "$BACKUP/"
restore() {
    cp "$BACKUP/Cargo.toml" "$BACKUP/Cargo.lock" .
    rm -rf "$BACKUP"
}
trap restore EXIT INT TERM

# Swap the crypto provider for the duration of the check only.
python3 - <<'PY'
import pathlib
p = pathlib.Path("Cargo.toml")
text = p.read_text()
needle = '    "rustls",\n    "webpki-roots",\n'
if needle not in text:
    raise SystemExit("Cargo.toml no longer has the expected reqwest features; "
                     "update scripts/win-check.sh")
p.write_text(text.replace(needle, '    "rustls-no-provider",\n    "webpki-roots",\n', 1))
PY

echo "== cargo clippy --target $TARGET --workspace --all-targets -- -D warnings"
cargo clippy --target "$TARGET" --workspace --all-targets -- -D warnings
echo "OK: the workspace type-checks and lints clean for $TARGET"
