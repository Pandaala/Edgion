# GRPCRoute authorization on shared listeners

## Problem and decision

Two logical Gateway listeners may share one address, protocol and port. A parentRef without sectionName asks to attach to all matching listeners of that parent. The Controller may accept the parent because one listener permits the route namespace while another denies it. A socket key, the parent condition and the union of listener hostnames each lose the identity of the listener that granted access. Using them to dispatch traffic can send a known RPC to the wrong route or suppress a valid HTTPRoute on a method miss.

For both HTTPRoute and GRPCRoute, retain the authorized logical listeners in the Controller-to-Gateway projection. Operators can continue to omit Route hostnames and parentRef.sectionName. The Gateway API hostname wildcard is a leading wildcard label such as `*.example.com`. An omitted hostname expresses unrestricted hostname selection within the applicable listener. A literal bare star in manifest hostnames is invalid.

## Control plane

For each authored parent, evaluate eligibility against one Gateway snapshot, including parent group/kind, section, port, protocol, supported route kind, hostname intersection and allowed namespace. Emit an internal grant only for each eligible logical listener. Each grant identifies the Gateway namespace and name, listener name, physical listener key, and a fixed-size digest of the evaluated allowedRoutes policy. The policy itself travels only with the Gateway. Build transport fields from trusted controller state on every evaluation, including when operator status writes are disabled. Derive any physical-key buckets from the grants. The diagnostic annotation `edgion.io/hostname-resolution` summarizes hostname intersections before namespace authorization. Only grants authorize dispatch. Duplicate parents must not widen the set. Continue reporting one parent condition for each authored parent reference.

Register each authored Gateway dependency before reading the Gateway or Namespace for authorization. Otherwise a concurrent label change on first apply or after a parent move can miss the new route. Retain dependencies for denied routes so that later policy changes can grant access. Gateway listener changes must recompute affected routes. Namespace label changes must also re-evaluate HTTPRoutes and GRPCRoutes referencing selector-bearing published Gateways, including a route whose last grant was revoked. Enqueue deduplicated route keys through the existing per-kind workqueue. Use the published listener even if a pending raw Gateway update temporarily removes its selector. With `from: Selector`, an omitted selector denies attachment; an explicitly empty selector matches any observed Namespace. In Kubernetes mode a missing or deleted Namespace cannot authorize either route kind through a namespace selector, including for a route in the Gateway namespace. Sources without a Namespace watch retain the existing same-namespace fallback for missing labels. A status-only Gateway publication must not invalidate a grant.

## Data plane

Known RPC selection and native miss handling must consult the same eligibility predicate on the captured routing publication. The authored Route hostname must match. At least one grant must identify a live listener on this socket whose hostname matches the request and whose allowedRoutes policy still agrees. Apply ordinary listener hostname specificity and shadowing, including when a more specific listener denies the parent. A grant for a sibling listener cannot authorize that listener. An absent grant confers no access. The Controller and Gateway compute the policy identity using SHA-256 over canonical JSON with recursively sorted object keys. The default policy hashes JSON null. Each grant carries the digest as 64 hex digits. A missing digest cannot authorize any listener. The request path compares fixed-size identities. Delegation children inherit access through a matched root and cannot independently claim a hostname.

Gateway and Route publications can arrive in either order. If their listener policies disagree, ignore that grant until consistent state arrives. A namespace label change does not change the listener policy snapshot. Its forwarding effect starts when the recomputed Route reaches the Gateway. This is eventual propagation through the existing configuration channel. HTTPRoute fallback checks its own grants on the same captured publication, including for a hostless route with a sectionless parent.

## Observable behavior

Take a hostless GRPCRoute B with one sectionless parent. Its only matching rule is SayHello. On that parent, a named listener for rpc.example.com admits B and a catch-all listener on the same socket denies B's namespace. An HTTPRoute A serves web.example.com through the catch-all listener.

| Native request | Expected outcome |
| --- | --- |
| rpc.example.com / known method | B handles the RPC |
| rpc.example.com / unknown method | HTTP 200 with gRPC status 12 |
| web.example.com / known method | HTTPRoute A handles the RPC |
| web.example.com / unknown method | HTTPRoute matching runs; the HTTP backend determines the outcome |
| web.example.com / either method after removing A | HTTPRoute miss; native gRPC receives UNIMPLEMENTED (12) |

Only a compiled root with at least one active match unit participates. A method match followed by backend failure remains a GRPCRoute outcome. Unmatched gRPC-Web retains its HTTPRoute fallback. Match errors retain the existing local error path.

## Acceptance

- Exercise grant creation for mixed allowed/denied listeners, hostless and wildcard routes, explicit section and port, and namespace grant/revoke/restore.
- Verify both publication orders after a same-name listener policy change. A stale grant must never widen access. Also cover named-listener shadowing of an authorized wildcard or catch-all.
- Prove known RPC forwarding through the selected route on the wire using a route-specific marker. A backend-generated status 12 alone cannot distinguish HTTPRoute fallback from local GRPCRoute termination.
- Preserve existing gRPC-Web fallback, delegation, hostname precedence and method/header behavior.
- Keep the internal projection outside the operator schema. The change requires no operator configuration, cross-kind conflict policy or status extension.

The upstream attachment and hostname definitions are in the [Gateway API reference](https://gateway-api.sigs.k8s.io/reference/api-spec/). Native miss handling above describes Edgion's dispatch policy.
