# Migrate Chrono and chrono-tz to Jiff

## Meta

| Key | Value |
|---|---|
| Created | 2026-12-29 |
| Status | blocked |
| Type | refactor |
| Priority | P2 |
| Issue | N/A |

## Blocker and resume conditions

Wait for **both** supported dependencies to ship without Chrono. Keep Kafka
enabled. Do not switch clients, add Git overrides, suppress advisories or
advance the Pingora fork for this task. The following paths remain in the
workspace lock after the Edgion migration.

- Gateway and edgion-tests → pingora-core 0.9.1 at
  `Pandaala/pingora@9eb88ed1bb5a80335e9c2c5089d03b6da8c7e75a` →
  chrono 0.4.45. Cloudflare's [HTTP date change](https://github.com/cloudflare/pingora/commit/496e1ceedf3d371ea49e170770dd592325f97e6f)
  is upstream. Resume once a separately reviewed Edgion fork update includes it.
- Gateway default `full` → `kafka` → rskafka 0.6.0 → chrono 0.4.45.
  Gateway also enables Chrono's `std` feature only under `kafka` so
  `SystemTime` can convert into `Record.timestamp`. The upstream
  [Jiff change](https://github.com/influxdata/rskafka/pull/312) is merged but
  absent from 0.6.0. When a compatible release is available, verify the Jiff
  major version, remove the Kafka-only Chrono dependency and test Kafka
  timestamp precision and delivery before rerunning acceptance.

## Migration checkpoint

Edgion uses Jiff 0.2.39 and the Jiff backend of croner 4.0.3. Controller
resolves IANA names from the bundled jiff-tzdb 0.1.10 database. The locked
workspace no longer contains chrono-tz. A single copy of chrono 0.4.45 remains
on the paths above. No new advisory exemptions were added.

The locked Controller feature trees for x86_64 and aarch64 Linux GNU both
enable `croner/jiff` and `jiff/tzdb-bundle-always`. Scheduling tests exercise
the embedded database directly, including DST gaps, overlaps and day 366.
This verifies the data source without running a release container.

Workspace checks, Clippy, repository guards and 948 focused unit tests passed.
The rebuilt Controller and Gateway passed 56 DSL cases, including invalid
`%Q` under deny and ignore, plus the dynamic query scenario. All eight HMAC
cases passed via `start_all_with_conf.sh` and `test_client` on localhost.
The HMAC wrapper required unrelated macOS loopback aliases. No broker delivery
test was run for the unchanged Kafka client.

On 2026-12-29, `cargo deny check` failed only on RUSTSEC-2026-0543.
`cargo audit --json` reported zero vulnerabilities. The strict
`--deny warnings` scan failed on that advisory and three unrelated maintenance
warnings for derivative (RUSTSEC-2024-0388), rustls-pemfile (RUSTSEC-2025-0134)
and unsafe-libyaml (RUSTSEC-2024-0449). Neither scan reported RUSTSEC-2026-0555.

## Original problem

RustSec reports [chrono](https://rustsec.org/advisories/RUSTSEC-2026-0543.html)
and [chrono-tz](https://rustsec.org/advisories/RUSTSEC-2026-0555.html) as
unmaintained across all versions. Both failed the baseline `cargo deny check`. Migrate Edgion
uses to Jiff while preserving scheduling and externally visible time formats.
Track third-party dependencies separately until both advisories disappear.

## Original scope and sequence

Baseline `b97f6557d` locks chrono 0.4.45, chrono-tz 0.10.4, croner 4.0.3
and Jiff 0.2.39. Recheck reverse dependencies and features before editing.

1. Start with the sole chrono-tz consumer in
   `edgion-controller/src/services/conf_sync_ca/cert_util.rs`. Disable croner's
   default chrono feature and enable its existing `jiff` feature. Verify IANA
   timezone data is available in release images. Keep the `OffsetDateTime`
   boundary and test invalid zones, DST gaps and overlaps, inclusive
   `last_firing`, and the 366-day `max_cron_gap` calculation.
2. Migrate remaining uses in Resources, Common, Controller, Gateway, CLI and
   edgion-tests. Follow the [time conventions](../../skills/03-coding/03-time-conventions.md).
   Keep `now_rfc3339()` at UTC seconds with a trailing `Z`, access logs in epoch
   milliseconds and pre-epoch route timestamps rounded down. Test conf_sync
   precision, certificate renewal, file rotation and Elasticsearch date patterns.
   Update Chrono-specific guidance alongside the migration. Preserve the DSL's
   [fallible formatting contract](../../skills/04-review/dsl/regression-guards/chrono-display-panic.md).
   Keep monotonic timers and unrelated `time` APIs unchanged.
3. Recheck `pingora-core` and `rskafka 0.6.0`, which both require chrono.
   Track an upstream release or a separately reviewed fork update under the
   [Pingora source policy](../../skills/04-review/supply-chain/mandatory-design/pingora-fork-branch-lock-policy.md).
   Keep Kafka enabled in supported default builds. Do not add ignores, vendor
   overrides or unrelated dependency changes.

## Acceptance

- Run workspace checks and focused scheduling, serialization, certificate,
  logging and DSL regressions. Verify Controller and Gateway behavior together,
  including Kafka timestamp handling when that dependency changes.
- Inspect `cargo tree --locked --workspace -i chrono` and the equivalent
  chrono-tz query, then check all locked copies. Run `cargo deny check`,
  `cargo audit --json` and `cargo audit --deny warnings --json`. Record unrelated
  findings separately.
- Close when neither crate remains in the lockfile and both advisory IDs are
  absent from scans. If external dependencies remain, record their exact paths
  and resume conditions and keep the task blocked.
