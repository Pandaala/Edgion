# RateLimitLocal Dynamic Test

Scenario: verify RateLimitLocal plugin applies `onKeyMiss` config change at runtime without state pollution.

## Phases

| Phase | `onKeyMiss` | Request without `X-Rate-Key` |
|-------|----------------|-------------------------------|
| initial | `Allow` | 200 |
| invalid (`interval: 0ms`) | `Allow` | 500 |
| update  | `Deny`  | 429 |
| restored initial | `Allow` | 200 |

The scenario applies the initial fixtures before testing. It restores the initial
plugin and waits for HTTP 200 after success or a returned error.

Host: `rate-limit-dynamic.example.com`

Why `onKeyMiss` rather than counter exhaustion:
Fixed-window rotation makes counter exhaustion timing-dependent. The invalid phase
checks that a zero interval seals the resource before missing-key bypass.
`onKeyMiss` is a pure logic-branch toggle — deterministic and cheap to assert.
