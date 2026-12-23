#!/usr/bin/env bash
# Assert that the guards in the generated release workflow can stop a
# release, not merely turn themselves red.
#
# cargo-dist's `host` job requires each dependency to be skipped or
# successful, so only a failure blocks it. A failing `plan-jobs` job leaves
# the build jobs skipped and `host` proceeds. Two levers do block a release,
# and this script asserts both are wired:
#
#   1. `build-local-artifacts` failing: the binary-size budget runs as a step
#      there (github-build-setup).
#   2. a `local-artifacts-jobs` custom job failing: the release-guards
#      preflight is registered there.
#
# host skipped -> announce skipped -> no GitHub Release, because
# `github-release = "announce"` creates the Release in `announce`.
#
# The reverse also holds: additive jobs (attestations) must block nothing.
# `host-jobs` sits in the `needs` of every publish job dist generates, so the
# script derives the publishing path from the workflow and asserts no job on
# it depends on an attestation job.
#
# It also asserts the build job's read-only token and two config settings
# scripts/check-binary-size.sh assumes. `dist generate --check` covers none
# of this: a cargo-dist upgrade can change the template and still pass it.
#
# The workflow is sliced with regexes, not parsed as YAML, so `needs_of()`
# only understands block-form `needs:`. Every inspected job is asserted to
# have parseable needs, so a format change fails instead of passing vacuously.
#
# Usage:
#   ./scripts/check-release-gating.sh
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# Fail closed with a clear message when python3 is missing (slim images).
require_python3() {
    if ! command -v python3 >/dev/null 2>&1; then
        echo "error: python3 is required by $(basename "${BASH_SOURCE[1]}") but is not on PATH" >&2
        echo "hint: this gate fails closed on purpose - install python3 rather than skipping it" >&2
        exit 1
    fi
}
require_python3

python3 - "${REPO_ROOT}" <<'PYEOF'
import re
import sys
from pathlib import Path

root = Path(sys.argv[1])
workflow_path = root / ".github/workflows/release.yml"
config_path = root / "dist-workspace.toml"

workflow = workflow_path.read_text(encoding="utf-8")
config = config_path.read_text(encoding="utf-8")

# The custom job name dist derives from the reusable workflow filename.
GUARD_JOB = "custom-release-guards"

JOB_HEADER = re.compile(r"^  ([A-Za-z0-9_-]+):$", re.MULTILINE)


def jobs(text: str) -> dict:
    """Slice the workflow into top-level job bodies without a YAML parser."""
    matches = list(JOB_HEADER.finditer(text))
    out = {}
    for index, match in enumerate(matches):
        end = matches[index + 1].start() if index + 1 < len(matches) else len(text)
        out[match.group(1)] = text[match.start():end]
    return out


sections = jobs(workflow)
failures = []


def require(condition: bool, message: str) -> None:
    if condition:
        print(f"ok: {message}")
    else:
        failures.append(message)


for name in ("plan", GUARD_JOB, "build-local-artifacts", "host", "announce"):
    if name not in sections:
        failures.append(f"job `{name}` is missing from {workflow_path.name}")

if failures:
    for failure in failures:
        print(f"::error file={workflow_path}::{failure}", file=sys.stderr)
    sys.exit(f"error: {len(failures)} gating assertion(s) failed")

host = sections["host"]
build_local = sections["build-local-artifacts"]
announce = sections["announce"]
guard = sections[GUARD_JOB]

# 1. `host` needs the preflight and requires skipped-or-success from it, so
#    a preflight failure blocks the release.
require(
    re.search(rf"^\s+- {GUARD_JOB}$", host, re.MULTILINE) is not None,
    f"`host` lists {GUARD_JOB} in needs",
)
require(
    f"needs.{GUARD_JOB}.result == 'success'" in host,
    f"`host` requires {GUARD_JOB} to have succeeded (or been skipped)",
)

# 2. A failing build job must block `host` too - that is what carries the
#    binary-size budget.
require(
    "needs.build-local-artifacts.result == 'success'" in host,
    "`host` requires build-local-artifacts to have succeeded (or been skipped)",
)
require(
    "check-binary-size.sh" in build_local,
    "the binary-size budget runs inside build-local-artifacts",
)
require(
    "check-release-gating.sh" in build_local,
    "this gating check itself runs inside build-local-artifacts",
)


def step_blocks(job_body: str) -> list:
    """Split a job body into its individual step blocks."""
    blocks, current = [], None
    for line in job_body.splitlines():
        if line.startswith("      - "):
            if current is not None:
                blocks.append("\n".join(current))
            current = [line]
        elif current is not None:
            current.append(line)
    if current is not None:
        blocks.append("\n".join(current))
    return blocks


# A gate step with a platform `if:` is present but may never run, so the gate
# steps must be unconditional. Other steps in the job may be platform-gated.
for script in ("check-binary-size.sh", "check-release-gating.sh", "check-action-pins.sh"):
    owning = [b for b in step_blocks(build_local) if script in b]
    require(
        len(owning) == 1,
        f"exactly one build-local-artifacts step runs {script} (found {len(owning)})",
    )
    if len(owning) == 1:
        conditioned = re.search(r"^\s+if:", owning[0], re.MULTILINE)
        require(
            conditioned is None,
            f"the step running {script} is unconditional "
            f"(a platform `if:` here disables the gate without removing it)",
        )

# 3. Least privilege for the only job that compiles the crate graph, i.e.
#    that executes dependency build scripts. This block is emitted solely
#    because `github-attestations-phase` is left at build-local-artifacts;
#    changing that key silently restores `contents: write`.
require(
    '"contents": "read"' in build_local,
    "build-local-artifacts drops the writable token (contents: read)",
)
require(
    '"attestations": "write"' in build_local,
    "build-local-artifacts can write attestations",
)

# 4. The release itself is created in `announce`, behind host success, so a
#    failed publish cannot leave a public half-release behind.
require(
    "needs.host.result == 'success'" in announce,
    "`announce` runs only when host succeeded",
)
require(
    "Create GitHub Release" in announce,
    "the GitHub Release is created in `announce`",
)
require(
    "Create GitHub Release" not in host,
    "the GitHub Release is NOT created in `host`",
)

# 5. The preflight must not be reachable only through a skip-tolerant path.
require(
    "uses: ./.github/workflows/release-guards.yml" in guard,
    "the preflight job calls the release-guards workflow",
)

# 6. Additive jobs must not gate anything: a publish job that needs a failed
#    attestation job is skipped, and `announce` reads the skip as success.
#
#    Registered workflow paths whose failure must never affect publishing,
#    keyed by path because renaming a workflow changes the job name dist
#    derives.
ADDITIVE_WORKFLOWS = ("./attest-global-artifacts",)

# Every cargo-dist slot a custom job can be registered in. Only
# post-announce-jobs is inert; the rest can block host, publish or announce
# (see the table in dist-workspace.toml).
BLOCKING_SLOTS = (
    "plan-jobs",
    "local-artifacts-jobs",
    "global-artifacts-jobs",
    "host-jobs",
    "publish-jobs",
)
INERT_SLOT = "post-announce-jobs"

SLOT_ARRAY = r'(?m)^{key}\s*=\s*\[(?P<body>[^\]]*)\]'


def slot_entries(key: str) -> list:
    """Workflow paths registered in a cargo-dist job slot."""
    match = re.search(SLOT_ARRAY.format(key=re.escape(key)), config)
    if not match:
        return []
    return re.findall(r'"([^"]+)"', match.group("body"))


for workflow_ref in ADDITIVE_WORKFLOWS:
    require(
        workflow_ref in slot_entries(INERT_SLOT),
        f"`{workflow_ref}` is registered in {INERT_SLOT}, the only slot nothing depends on",
    )
    misplaced = [slot for slot in BLOCKING_SLOTS if workflow_ref in slot_entries(slot)]
    require(
        not misplaced,
        f"`{workflow_ref}` is not registered in a blocking slot "
        f"{misplaced or '[]'} (a failed attestation must not affect publishing)",
    )

# Job names dist derives from those paths, plus a name-based sweep as a
# second net for an attestation job that was never registered above.
ATTEST_PATTERN = re.compile(r"attest", re.IGNORECASE)
attest_jobs = sorted(
    {f"custom-{ref.removeprefix('./')}" for ref in ADDITIVE_WORKFLOWS}
    | {name for name in sections if ATTEST_PATTERN.search(name)}
)
require(
    all(name in sections for name in attest_jobs),
    f"every additive job is present in the workflow ({attest_jobs})",
)
require(bool(attest_jobs), "an attestation job is registered")

def needs_of(body: str) -> list:
    """The job names listed under this job's `needs:` block."""
    collected = []
    inside = False
    for line in body.splitlines():
        if line.strip() == "needs:":
            inside = True
            continue
        if inside:
            stripped = line.strip()
            if stripped.startswith("- "):
                collected.append(stripped[2:].strip())
                continue
            if stripped == "":
                continue
            break
    return collected


publishing_path = [
    name
    for name in sections
    if name in ("host", "announce") or name.startswith("publish-")
]
# No publish job is required, since this repo configures none. One added
# later is picked up by the prefix match.
require(
    {"host", "announce"} <= set(publishing_path),
    "the publishing path contains host and announce (guards against a silent no-op)",
)
for name in publishing_path:
    # An empty parse means dist's template changed shape, which would make
    # the dependency check below vacuous.
    parsed = needs_of(sections[name])
    require(
        bool(parsed),
        f"`{name}`'s needs block is parseable (empty would make the next check vacuous)",
    )
    blockers = sorted(set(parsed) & set(attest_jobs))
    require(
        not blockers,
        f"`{name}` does not depend on attestation job(s) "
        f"{blockers or '[]'} (a failed attestation must not skip publishing)",
    )

# And positively: the attestation job must run after the release, which is
# what `post-announce-jobs` buys.
for name in attest_jobs:
    require(
        "announce" in needs_of(sections.get(name, "")),
        f"`{name}` runs after `announce` (post-announce slot)",
    )

# 7. Every published target must have a measured regression budget, or the
#    size gate falls back to the ceiling alone.
size_script = (root / "scripts/check-binary-size.sh").read_text(encoding="utf-8")
budgeted = set(re.findall(r"^\s+([a-z0-9_]+-[a-z0-9_-]+)\)\s+echo\s+\d+\s+;;", size_script, re.MULTILINE))
configured = slot_entries("targets")
require(
    bool(configured),
    "the target list was parsed from dist-workspace.toml (empty would make the next check vacuous)",
)
missing_budget = sorted(set(configured) - budgeted)
require(
    not missing_budget,
    f"every published target has a size budget; missing {missing_budget or '[]'}",
)

# 8. Two config settings scripts/check-binary-size.sh assumes when it
#    reproduces dist's RUSTFLAGS and build command. Enabling either makes
#    the measured binary differ from the shipped one.
require(
    re.search(r"^\s*msvc-crt-static\s*=", config, re.MULTILINE) is None,
    "msvc-crt-static is left at its default (check-binary-size.sh assumes +crt-static)",
)
require(
    re.search(r"^\s*cargo-auditable\s*=\s*true", config, re.MULTILINE) is None,
    "cargo-auditable is off (it would make the shipped binary larger than measured)",
)

if failures:
    for failure in failures:
        print(f"::error file={workflow_path}::{failure}", file=sys.stderr)
    sys.exit(
        f"error: {len(failures)} gating assertion(s) failed. The release pipeline may "
        f"no longer stop a bad release. Re-read scripts/check-release-gating.sh before "
        f"'fixing' this by relaxing the assertion."
    )
print("release gating chain verified")
PYEOF
