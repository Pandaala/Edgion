---
name: grpc-json-status
description: Optional bounded conversion of unary backend errors into REST status JSON.
---

# REST error conversion for GrpcJsonTranscoder

## Contract

`convertGrpcStatus` is a per-plugin boolean, default false. A compiled generation
pins this choice for each exchange. Enable it only for backends whose error text
and structured details are public to every caller of the route.

Following [Envoy's conversion conditions](https://www.envoyproxy.io/docs/envoy/latest/api-v3/extensions/filters/http/grpc_json_transcoder/v3/transcoder.proto),
only convert a validated nonzero backend status before any response message.
Edgion restricts the JSON replacement to unary RPCs because streaming headers
already select SSE or NDJSON. Keep their existing terminal frames, including
numeric status when valid. Keep fixed errors for gateway failures, invalid
transport, conflicting evidence, missing status and default-mode exchanges.
Retain existing HTTP mapping, content length, output credit, deadlines and
access-log outcome. Never emit raw status metadata in headers or logs.

## Data flow and limits

Pin original trailers before mutable companions or use the original end-stream
headers alone. Accept at most one value per optional field. Bound the encoded
message at 4 KiB and standard padded or unpadded base64 status at 8 KiB before
copying. Prefer a valid google.rpc.Status with matching numeric code. Otherwise
use the transport code and percent-decoded UTF-8 grpc-message (empty on malformed
percent escapes, invalid UTF-8 or unavailable input). Serialize code and message
as JSON, omitting empty details. Release pinned headers on cancellation as well
as normal settlement. The 8 KiB base64 cap bounds binary status to 6 KiB
independently of the framed DATA limit. After successful trailer processing
of an opted-in unary RPC error, remove the three consumed gRPC status fields
before Pingora charges retained metadata. All other fields remain subject to
the existing aggregate Hold budget.
An unresolved or invalid detail drops the details array. Use a code/message
fallback on output overflow, then the fixed failure path if necessary.

Decode the Status and Any envelopes privately. Resolve detail payloads only
against the admitted descriptor pool, with no network lookup, descriptor
admission changes or general Any support. Require a canonical descriptor name
in the final path segment of a visible ASCII type URL. Reject queries, fragments,
backslashes and authority-only URLs. Apply bounded wire preflight before reflection.
Check proto2 required fields on the merged detail and validate Timestamp and
Duration seconds and nanos before formatting, including nested messages.
For Duration, nonzero seconds and nonzero nanos must have matching signs.
Zero seconds permit either sign of fractional nanos.
Process details sequentially, cap their count at 16 and cap the
complete JSON at the smaller of 64 KiB and maxResponseJsonSize. Keep the
existing per-exchange reservation through output release. No response cache.

## Acceptance

Exercise default and enabled generations, header-only and true trailers,
percent encoding and JSON escaping, matching and mismatched binary status,
known and unknown detail types, malformed and oversized inputs, companion
mutation, post-message errors, streaming and gateway failures. Verify public
wire output and reload without logging backend strings.
