# Investigate Gateway exit during local cache residue validation

An unfiltered local run (`testing_20261218_164247`) completed wipe-all for
2,013 objects with zero reported errors. The validator then failed to read
Gateway store stats (exit 2). The Gateway log ended with inbound PROXY
protocol `ListenerPolicyTransition` for `edgion-test/tcp-geo-gw`, listener
`tcp` on `0.0.0.0:31951/TCP`. The targeted ResponseCache run passed.

Reproduce the unfiltered cleanup, correlate listener and policy removal
with the failed stats read, and check whether teardown order matters.
Preserve fail-closed listener transitions. Require successful residue
collection after wipe-all without suppressing validator errors.
