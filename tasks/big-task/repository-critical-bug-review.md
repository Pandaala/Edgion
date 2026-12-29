# Repository-wide critical bug review

## Meta

| Key | Value |
| --- | --- |
| Created | 2026-12-29 |
| Status | pending |
| Type | investigation |
| Output | One Markdown file per confirmed critical bug in `tasks/review-critical-bugs/` |

## Objective

Determine whether supported Edgion deployments have reachable defects that can
cause catastrophic failure. Trace each candidate from a real entry point to an
observable outcome. This task covers review and reporting only. Leave fixes,
cleanup, finding closure and Git operations to separately authorized work.

## What qualifies as critical

Require a credible trigger under a supported configuration, a violated contract,
and evidence of severe impact. Examples include a repeatable process crash that
prevents recovery, a sustained outage across unrelated routes, irreversible loss
or corruption of authoritative state, or a breakdown of tenant isolation.
Explain the affected scope, duration, recovery path and any safeguards that
limit the impact. A panic site alone, an isolated request failure, an expected
configuration rejection or a missing test does not establish critical severity.

## Coverage and verification

1. Record the starting revision and local changes. Derive the inventory from
   the current workspace membership and tracked files. Include every crate,
   the integration harness, manifests, build and release scripts, CI, deployment
   assets, CRDs and configuration. Inspect generated and vendored boundaries
   through their inputs and consumers. Respect supported feature combinations
   and the dormant Gateway rustls boundary.
2. Follow [AGENTS.md](../../AGENTS.md), the [knowledge index](../../skills/SKILL.md),
   [design rules](../../skills/00-design-rules.md) and
   [global review workflow](../../skills/10-fully-review/SKILL.md). Review one
   anchor crate or package at a time. Divide large modules into non-overlapping
   units and follow calls across boundaries. Keep coverage notes in working
   memory, outside the findings directory.
3. Cover startup, steady state, configuration publication and reload, dependency
   failure, cancellation, retries, shutdown and recovery. Trace Controller
   changes through synchronization to Gateway behavior. Check resource bounds,
   workqueue progress, request isolation and failure handling under concurrency.
4. Verify each candidate against current callers, guards, supported defaults,
   existing test assertions and the [owning review knowledge](../../skills/04-review/SKILL.md).
   Use focused local tests when needed. Distinguish observed results from
   static reasoning. Have an independent reviewer challenge reachability,
   severity and duplicate status before filing. Report unresolved evidence
   gaps separately in the handoff.

## One bug per file

Create `tasks/review-critical-bugs/<area>-NN-<slug>.md` only for a confirmed
critical defect. Give each independent root cause a stable ID and its own file,
even when several bugs affect the same function. Combine symptoms and affected
callers of the same root cause in one file. Search existing open findings first
and reuse their IDs without duplicating them.

Each file must stand alone and contain the following fields.

| Field | Required evidence |
| --- | --- |
| ID, Disposition, Severity | Stable ID, `confirmed`, `critical` |
| Location | Reviewed revision, owning component, file and line, relevant symbols |
| Summary | Trigger, expected behavior and observed or proven failure |
| Details | Preconditions, call chain, root cause and why existing guards do not prevent the failure |
| Impact | Affected users or services, blast radius, duration and recovery limits |
| Suggested fix | Minimal correction and regression assertions that distinguish failure from success |
| Notes | Verification method, test results, independent assessment, knowledge references and evidence limits |

Use English and redact sensitive data. Keep the review directory free of
indexes, shared reports, counts and placeholder files. Creating this task
does not start the review or imply that a critical bug exists.

## Completion

Reconcile coverage against the final revision and revisit changed paths.
Report reviewed scope, justified exclusions, outstanding gaps, verification
limits and links to confirmed findings. Any uncovered in-scope unit keeps the
review incomplete. If no critical defect is confirmed, state that result for
the reviewed scope without claiming the repository is defect-free. Do not
create an empty finding or delete open findings to finish the review.
