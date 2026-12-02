# Managed outbound destination health

This specification applies to attributable destinations selected by
`ManagedOutboundClient`, including ForwardAuth and Webhook calls. A Service
pool tracks its ready endpoints individually. A URL or ClusterIP target has
one destination. Service authority-mode calls use their pool's active verdict.

## Admission and recovery

| Event | Required behavior |
| --- | --- |
| Selection or retry | Skip an actively unhealthy destination or one with a passive deadline in the future. If all dialable destinations are unavailable, return `Unhealthy`. |
| Ordinary success | Break the consecutive failure streak. A success arriving during cooldown preserves the deadline. |
| Counted failure | Outside cooldown, advance one streak across configured statuses, transport errors and counted timeouts. At threshold, apply the existing pool ejection cap. During cooldown, keep the existing deadline. |
| Ejection | Round the configured base and maximum down to whole seconds and raise the maximum to at least the base. Set a monotonic deadline using the base multiplied by the ejection count, capped at that maximum. |
| Deadline reached | Resume normal concurrent selection immediately, subject to active health. Start the next failure streak from zero and retain the backoff count. Expired deadlines consume no pool ejection capacity, even before another request selects the destination. |
| Active probe | Apply its configured consecutive thresholds. Reaching the healthy threshold also permits early passive recovery. |
| Cancellation or local limit | Leave passive health unchanged. |

Selection and cap arbitration must agree about the deadline. The component
that records an ejection or active recovery owns its publication. Readers
must never clear a more recent ejection. Normal admission stays lock-free.
Every retry checks availability after the retry delay and attributes its
outcome to the selected destination. A Service retry selects from the current
ready set, including a previously attempted endpoint only while it is still a
member. An empty ready set returns the usual connection error. Static and
authority retries check the health of their retained destination.

At expiry several requests can reach a still-failing destination before the
failure threshold is met again. This is the accepted cost of timed recovery.
AI credential cooldowns and Service endpoint metric settlement have their own
recovery contracts.
