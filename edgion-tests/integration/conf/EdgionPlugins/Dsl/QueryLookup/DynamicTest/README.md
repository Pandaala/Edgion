# DSL query-ID integration fixtures

The shared topology loads LinkSys/Redis, ResponseCache base Service/EndpointSlice,
and Dsl fixtures. Static Dsl appends one sequential contract case using fixed
id dsl-query-lookup-static; DslQueryLookupDynamic owns its separate namespace and
id dsl-query-lookup-dynamic. Every request carries x-response-cache-fixture at
entry, including negative publication/auth/method probes; trusted DSL overwrites
the same literal. This tag is instrumentation, never tenant authority.

The origin ingress counter counts tagged arrivals before method/path dispatch.
/response-cache/observations/{id} and POST reset are direct test-origin-only APIs.
GraphQL replies expose bounded original-byte digest/length, fixed method/path,
credential-absence boolean and backend port without query text or DOM rounding.

Run static with run_integration.sh --no-prepare -r EdgionPlugins -i Dsl, or dynamic
with -r EdgionPlugins -i DslQueryLookupDynamic. Preserve one shared stack with
--keep-alive before direct test_client -g --dynamic-scenario DslQueryLookupDynamic.
No second topology or server is created. Invalid updates stay in updates/invalid
and are excluded from preload. The executor in edgion-default uses default/redis-test.
After publication, an invalid update or a fresh invalid owner must return 500
without reaching the origin. Scenario polling uses wait_phase and cleans
owned routes first, then known Redis keys and owned plugins/Secrets on all exits.
Shared Redis credentials, LinkSys, Service and processes are never deleted.
