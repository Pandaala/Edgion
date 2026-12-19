---
name: rbac-lint-watch-dangerous-grant
description: Use when reviewing lint_rbac_policy / RBAC dangerous-grant findings claiming "watch" on Secret or kinds:["*"] passes lint with no advisory warning.
knowledge_type: regression-guards
---

# `lint_rbac_policy` dangerous-grant check covers `watch` — FIXED (m1-01, 2026-05-29)

## Conclusion

`lint_rbac_policy` (`edgion-controller/src/authz/lint.rs`) now treats `watch` as a
read verb for the advisory dangerous-grant WARNs. A `watch Secret` or `watch *`
grant trips the same warning as `get`/`list`/`list-keys`. Re-reports of the form
"`has_read_verb` omits `watch`, so a `watch Secret` / `watch *` policy passes
lint silently" are **not accepted** — verify the `matches!` arm still includes
`"watch"` before re-reporting.

## Core Rationale

**1. Why `watch` belongs in the read-verb set**

`watch` is a valid `Verb` (`authz/mod.rs`). The pre-fix advisory set
(`get | list | list-keys`) missed it. The lint checks configured grants,
including those the current transport cannot serve. [Controller HTTP views](../../admin-api/regression-guards/controller-secret-views.md)
mask Secret values while retaining sensitive metadata.

**2. The advisory is warn-only; enforcement was always fail-closed**

This is a missing *advisory WARN*, not a missing enforcement check. The
enforcement path is fail-closed (an unmatched verb/kind grants nothing) and was
never affected. The fix only widens which grants the operator is warned about; it
touches no `authorize()` decision.

**3. Current federation boundary**

The original assessment assumed federation read the generic conf_sync store.
The dedicated `fed_sync/fed_client/center_watch.rs` now checks for the exact
`RegionRoute` view before authorization. A Secret subscription returns
`Forbidden` even with a wildcard policy, independently of `conf_sync.no_sync_kinds`.
The Controller tests `generic_kinds_are_denied_even_with_wildcard_policy_and_faulted_store`
and `default_watch_is_dedicated_regionroute_only` passed alongside both lint
warning tests when checking the [write delegation decision](../../admin-api/intentional-design/controller-secret-write-delegation.md).

## Fix Suggestions Not Accepted

- The original decision keeps lint advisory at load time (`lint.rs` module doc).
  The dedicated Watch handler enforces the supported view at runtime.
- Keep the Secret and wildcard warnings. They flag broad read grants
  and help operators spot unnecessary permissions, including subscriptions
  that the current Watch handler rejects.

## Re-evaluation Triggers

Re-open this decision only if:

- A new read-class verb is added to `Verb` (it must be added to the
  `has_read_verb` `matches!` arm at the same time).
- Federation Watch accepts additional views or starts reading generic conf_sync data again.

## Reference Cases

- m1-01 (2026-05-29) — original finding; P3 missing advisory warning.
- `edgion-controller/src/authz/lint.rs` — `lint_rbac_policy`, dangerous-grant block
  + `watch_secret_emits_dangerous_grant_warn` / `watch_wildcard_emits_dangerous_grant_warn` regression tests.
- [Sensitive data in read responses](../../../../docs/en/ops-guide/federation-rbac.md#sensitive-data-in-read-responses).

## Resolution references

- `m1-01` — 2026-05-29.
