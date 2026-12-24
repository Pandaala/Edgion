---
name: resource-dependency
description: Quick reference for inter-resource dependencies — spec references, Controller-side Store queries, requeue cascades.
---

# Inter-resource dependencies

> Field identity and permission contracts are documented in [ReferenceGrant](11-reference-grant.md) and the owning resource pages. This index distinguishes material dependencies from authorization.

## Dependency relationship index

```mermaid
flowchart LR
    subgraph SecretDeps
        Secret -- "on_change requeue\nSecretRefManager registrants" --> Gateway
        Secret -- "certificateRef\nsecretRef / credentials" --> EdgionTls
        Secret --> EdgionPlugins
        Secret --> BackendTLSPolicy
        Secret --> EdgionAcme
        Secret --> EdgionBackend
    end

    subgraph ConfigMapDeps
        ConfigMap -- "on_change requeue\nSecretRefManager registrants" --> Gateway2[Gateway]
        ConfigMap -- "frontend CA\nbackend CA" --> BackendTLSPolicy2[BackendTLSPolicy]
    end

    subgraph ServiceDeps
        Service -- "after_publish / after_unpublish\nServiceRefManager registrants" --> Routes["Route family\n(HTTP/GRPC/TCP/TLS/UDP)"]
        Service -- "Declared target" --> ServicePolicies["BackendTLSPolicy / EdgionBackendTrafficPolicy"]
        Service -- "RequestMirror target\nService change" --> MirrorPlugins[EdgionPlugins]
        Service -- "Gateway address Service" --> Gateway3["Gateway\n(derives status address)"]
    end

    subgraph ReferenceGrantDeps
        ReferenceGrant -- "on_change requeue\ncross-ns referrers" --> Gateway4["Gateway\n(cross-ns Secret/CA)"]
        ReferenceGrant -- "cross-ns gatewayRef" --> EdgionAcmeGrant[EdgionAcme]
        EdgionConfigData -- "ProxyProtocolTrust change/delete\nworkqueue requeue" --> Gateway4
        ReferenceGrant -- "cross-ns authorization check" --> Routes2["Route family\n(cross-ns backendRef)"]
        ReferenceGrant -- "cross-ns dns-resolver-ref" --> ServiceGrant[Service]
        ReferenceGrant -- "grant-gated ConfigMap CA" --> ConfigConsumers["EdgionGatewayConfig / EdgionPlugins"]
    end

    subgraph NamespaceDeps
        Namespace -- "label-change requeue\nSelector Gateway" --> Routes3["Route family\n(does the listener allow this namespace)"]
    end

    subgraph GatewayDeps
        GW[Gateway] -- "listener change after publication or withdrawal\ngateway_route_index" --> Routes4["Route family\n(verifies listener match)"]
        GW -- "parentRef" --> EdgionTls2[EdgionTls]
        GW -- "gatewayRef / listener changes" --> EdgionAcme2[EdgionAcme]
        Routes4 -- "changed attachment counts or dropped parents" --> GW
    end

    subgraph BackendDeps
        HTTPRouteBackend[HTTPRoute] -- "typed backendRef\nexistence / ReferenceGrant / variant" --> EdgionBackend
        EBTP[EdgionBackendTrafficPolicy] -- "typed same-namespace targetRef" --> EdgionBackend
        EdgionBackend -- "apply/delete requeue\nbackend_ref_mgr" --> HTTPRouteBackend
        EdgionBackend -- "apply/delete requeue\nbackend_ref_mgr" --> EBTP
        AiProxy[Rule-level EdgionPlugins / AiProxy] -- "selection algorithm only" --> HTTPRouteBackend
    end
```

## Stores: writers and readers

| Store | Writer | Reader |
|-------|--------|--------|
| **SecretStore** | SecretHandler | Gateway, EdgionTls, EdgionPlugins, BackendTLSPolicy, EdgionAcme, EdgionBackend, LinkSys, and EdgionGatewayConfig material acquisition |
| **ConfigMapStore** | ConfigMapHandler | Gateway (frontend CA), BackendTLSPolicy (policy-local backend CA), EdgionPlugins (field-specific outbound CA), and EdgionGatewayConfig (explicit cluster-administrative selection) |
| **NamespaceStore** | K8s Namespace informer | Route family (allowedRoutes Selector) |
| **ReferenceGrantStore** | ReferenceGrantHandler | Gateway, Route family, Service, EdgionAcme, LinkSys, EdgionPlugins, EdgionStreamPlugins and EdgionBackend under their field-specific cross-namespace policies. EdgionGatewayConfig material selection does not derive authority from this store |
| **SecretRefManager** | Gateway certificate/EdgionTls/EdgionPlugins/BackendTLSPolicy/EdgionAcme/EdgionBackend/LinkSys/EdgionGatewayConfig (register material dependencies during parse; ConfigMap material uses `ConfigMap/ns/name` keys to preserve kind; Gateway frontend CA uses the separate manager below) | SecretHandler/ConfigMapHandler (look up dependents on on_change using their kind-specific key) |
| **FrontendCaRefManager** (`frontend_ca_ref_manager`) | Gateway frontend CA acquisition (kind-qualified Secret/ConfigMap keys) | SecretHandler/ConfigMapHandler requeue registered Gateways on source changes/deletes |
| **ServiceRefManager** | Route family (register forwarding and mirror targets during parse), EdgionPlugins (register enabled mirror targets during parse), BackendTLSPolicy and EdgionBackendTrafficPolicy (subscribe even before target resolution) | ServiceHandler (look up dependents after Service publication or withdrawal), BackendTLSPolicy (read forwarding-only keys in resolve_ancestor_gateways) |
| **CrossNsRefManager** | Gateway / Route family / Service / EdgionTls / EdgionAcme / LinkSys / EdgionPlugins / EdgionStreamPlugins / EdgionBackend (clear-before-add and register applicable cross-ns references during parse. EGC clears obsolete registrations but its administrative material selection adds no Grant source) | ReferenceGrantHandler (look up dependents on on_change) |
| **EdgionConfigDataRefManager** | Gateway, plugin and EdgionConfigData WafPolicy owners (typed ResourceRef, clear-before-add during parse) | EdgionConfigData handler (requeue dependents on apply/delete) |
| **ProxyProtocolListenerPolicyManager** | Gateway (atomic whole-Gateway contribution replacement) | Gateway handler (requeue only peers affected by a net physical-listener declaration change) |
| **GatewayRouteIndex** | Route family / EdgionTls / EdgionAcme (write on reconcile) | GatewayHandler (refresh registered routes, TLS attachments and ACME selections), BackendTLSPolicy (read in resolve_ancestor_gateways) |
| **DelegationGraph** (`http_route_delegation_graph`, participants only) | HTTPRoute (`sync_http_delegation_graph` during parse: own delegating targets + masks, declared route-kind parents, root flag, minimum level) | HTTPRoute (parse requeues target children, declared parents and level dependents; on_change `parents_naming` and on_delete `on_route_deleted` requeue affected participants; update_status reads confirmed edges and levels for child entries and parent `BackendNotFound`/`RefNotPermitted`; child `resolved_delegation_keys` from `confirmed_keys`) |
| **DelegationGraph** (`grpc_route_delegation_graph`, second instance, same type, `kind: GRPCRoute` keys) | GRPCRoute (same as HTTPRoute) | GRPCRoute (same as HTTPRoute) |
| **BackendTLSPolicyTargetManager** | BackendTLSPolicy (register targetRef during parse) | BackendTLSPolicy (conflict detection in update_status) |
| **BackendRefManager** (`backend_ref_mgr`) | HTTPRoute, BackendTLSPolicy, and EdgionBackendTrafficPolicy (clear-before-add typed refs during parse) | EdgionBackend handler (requeue typed dependents on apply/delete); HTTPRoute recomputes current AI capability semantics |
| **PluginRefManager** | Gateway, HTTPRoute, and GRPCRoute (register rule- and backend-level EdgionPlugins ExtensionRefs during parse) | EdgionPlugins handler (requeue typed dependents on apply/delete) |
| **AiBackendStore** (Gateway ArcSwap runtime store) | EdgionBackend ConfigClient handler | AI attempt planner (single-snapshot typed backend lookup) |

Material registration follows successful field/source and dependency-owner validation,
and precedes authorization/lookup for valid missing or denied targets. Clearing old
registrations and material happens earlier where required for generation replacement.
Grant authorization remains field-specific: same-namespace needs no Grant, BTP
material is policy-local, EGC requires explicit administrative targets, and
Cluster-visible ConfigData needs no matching Grant even if a reader consults the
store. Apply/delete events requeue through existing per-kind workers; this adds no
queue or direct handler invocation.

`HTTPRoute.backendRefs` is the only typed EdgionBackend destination graph. Route reconcile validates
supported kind, object existence, cross-namespace authorization, and current variant semantics.
AI rules additionally enforce homogeneous AI forwarding and exactly one rule-level AiProxy.
Under delegation each route validates and registers only its own backendRefs
(the leaf owns the terminal targets). Plugins do not own a service reference or a second dependency graph.

An existing EdgionBackend satisfies the route's `ResolvedRefs` independently of the service's
credential status. The service reports partial-good or zero-good credential resolution on its own
conditions; the Gateway fails closed per request if the captured runtime snapshot has no usable
credential.

## Resources without external dependencies

ConfigMap, EndpointSlice, Namespace

EdgionConfigData provides Gateway inbound PROXY protocol `resourceRef` policies and plugin data.
Provider changes/deletes requeue its registered consumers. Those incoming dependencies do not
by themselves establish whether a particular ConfigData variant has outgoing references.
