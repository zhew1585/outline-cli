# TEAM.md · read this before any task

## Roles
`roles/` is local-only (machine and environment details): it lives in the main checkout, never in git.

- Lead (Fable 5.2): runs the arena that produces SPEC.md and synthesizes the result, splits work, takes the hardest slice. Runs `/lead`.
- Builders (Opus 5.5): one slice each, one worktree each. see ./roles/DEV.md
- Playtester (Opus 5.5): read-only. Reports bugs, never fixes them. see ./roles/QA.md
- Reviewer (Gemini 4 Neon): read-only. Reviews SPEC.md and the code diff, never fixes them. see ./roles/REVIEWER.md
- Copywriter (Gemini 4 Neon): docs/, README.md only.

## Repo
- Builds, tests and `otl` runs all happen on this machine, through docker as roles/DEV.md describes. macOS is covered by CI only.
- Builders are delegated with `isolation: "worktree"`, branched from the lead's last commit.
- SPEC.md lives in `docs/spec/<feature-slug>/` of the main checkout and is not in git, so it outlives the task worktree: give every child its absolute path.

## Rules
- Every handoff uses the BRIEF format below.
- A task is done only when its DONE WHEN check passes.
- Max 3 review rounds. Max 4 agent-to-agent handoffs without a human; one SPEC arena counts as one handoff.
- Never touch .github/, dist-workspace.toml, the version in Cargo.toml, or the budgets in scripts/check-binary-size.sh without asking the human.
- Never push to `main`, merge a pull request, or push a tag: a tag publishes a release.

## BRIEF format
BRIEF FOR: @<model>
ROLE:      <lead | builder | playtester | reviewer | copywriter>
GOAL:      <the outcome in one sentence>
CONTEXT:   <files, decisions made, link to SPEC.md>
DONE WHEN: <a test passes, a command returns 0, a checklist is true>
DO NOT:    <files to leave alone, commands never to run>
RETURN:    <exactly what to report back>
