---
name: cli-configuration-views
description: Review the CLI vocabulary for selecting Controller source, Controller published cache and Gateway instance cache.
knowledge_type: intentional-design
---

# CLI configuration views

The accepted common-05 decision (`cli-target-names`) keeps the three values of
`--target` / `-t`. Both help forms identify the operator-visible configuration
stage. The [operator examples](../../../../docs/en/ops-guide/edgion-cli.md#target-types)
follow one named route through the three views.

| Value | Resource view | Default destination |
| --- | --- | --- |
| `center` (default) | Controller source configuration, including writes | Controller Admin on port 12101, `/api/v1/` |
| `server` | Controller published cache, read-only | Controller Admin on port 12101, `/configserver/` |
| `client` | Selected Gateway instance cache, read-only | Gateway Admin on port 12001, `/configclient/` |

Explicit stage names such as `source`, `controller-cache` and `gateway-cache`
would explain the view at the call site. Keeping the short values lets existing
operator commands, troubleshooting guides and script assertions keep working.
The cost is that someone encountering a bare `-t client` still needs context.
The [CLI help test](../../../../edgion-cli/tests/unit/cli/mod_test/target_help_tests.rs)
checks that each spelling is paired with its meaning in short and long help.
It passed alongside the target incompatibility script. Running both language
editions' examples against local HTTP fixtures confirmed the three named GET
paths, the `prod/my-route` identity and the separate Gateway bearer selection.

The [target incompatibility script](../../../../edgion-tests/integration/scripts/integration/cli-get-target-incompat.sh)
passes `--target server` and checks the guidance for the default target. The
[standalone deployment test](../../../../cicd/deploy/standalone/tests/lifecycle.sh)
passes a Controller address and relies on the default view. External usage
volume is unknown. Revisit the names if operator reports show confusion despite
the help, or if the [target routing](../../../../edgion-cli/src/cli/client.rs)
changes which configuration stage a value represents.
