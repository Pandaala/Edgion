---
name: workspace-clippy-results
description: Use when reviewing workspace Clippy results and attributing warnings.
knowledge_type: regression-guards
---

# Workspace Clippy results and warning attribution

## Conclusion and scope

The [task checklist](../../../07-tasks/SKILL.md#implementation-step-checkpoints)
used to require a warning-free workspace. This could block unrelated work when
Clippy exited successfully with existing warnings. Report the exit status and
diagnostics separately. A nonzero exit fails the check. For exit 0 with warnings,
report a pass with warnings and identify their origin.

## Rationale and evidence

[AGENTS.md](../../../../AGENTS.md) requires `cargo clippy --workspace --all-targets`
to pass. The [workspace manifest](../../../../Cargo.toml) sets the curated Clippy
lints to `warn`. The [CI workflow](../../../../.github/workflows/ci.yml) adds
`--locked` and checks the `clippy` job result in `ci-success`. Its
`RUSTFLAGS: -D warnings` setting belongs to the separate `gateway-core` job.

## Alternatives and limits

Compare lint names and locations with a baseline under the same toolchain and
options. Mark uncertain attribution explicitly. Keep diagnostics visible and
retain stricter requirements such as the [issue workflow](../../fix-review-issue.skill)
rule against new warnings.

## Verification and re-evaluation

At `0625e7773`, the local workspace command exited 0 with 39 warning diagnostics
before the checklist edit. Recheck the distinction if lint levels, command flags,
job environments, or workflow acceptance rules change.

## Resolution references

- `align-clippy-checklist-advisory-policy` — docs-only checklist correction,
  reported 2026-10-28.
