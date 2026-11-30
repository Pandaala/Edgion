# Fleet sync inspection

The CLI polls one Controller and explicitly selected, directly addressable Gateway
processes. Operators declare the expected kinds with repeated `--kind` and the
fleet with repeated `--gateway` origins. These are the boundaries of the report.
Use the normal Controller credential and a separate Gateway admin credential.
The Controller requires `diagnostics` on `NonResource`. The Gateway token
comes from `EDGION_GATEWAY_ADMIN_TOKEN`. Both processes trim surrounding
whitespace and treat a blank token as absent. The CLI samples up to eight
Gateways concurrently within a 30-second window, reserving the last ten
seconds for the closing Controller read. Each request has a ten-second
timeout. The report preserves the order of the declared Gateway addresses.
Never forward a Controller token to a Gateway. No discovery or feedback RPC is
involved.

Both authenticated admin APIs serve `GET /api/v1/sync-status?sample=<uuid>`.
The success envelope contains `data.sample` echoing the validated UUID
exactly as supplied, including its spelling and case.
Responses use `Cache-Control: no-store`. Each poll has a fresh challenge.
Controller data contains `server_id` and `versions` (kind to current unsigned
version), from one serving generation. Gateway data contains `instance_id` and
`kinds` (subscribed kind to observation). Kinds without a scheduled Watch
are omitted. A subscribed kind awaiting its first List has state `syncing`.
Each observation contains `state` and nullable
`server_id` and `applied_version`. States are `watching`, `syncing` and
`failed`. Only watching is comparable. A complete List or Watch batch advances
the successful publication watermark. Partial publication or withdrawal on
failure cannot establish convergence. A malformed backend withdrawn by key can
leave the stream open. Its watermark remains failed until a complete List
reestablishes the baseline. Loss or replacement of the observed stream
invalidates watching. Idle watches do not expire merely because no updates arrive.
Cache publication does not certify listener readiness or upstream reachability.

Bracket the Gateway samples with Controller reads. Require matching generation
and stable versions for all selected kinds, a fresh response from each declared
Gateway, distinct process identities, and matching successful per-kind watermarks.
Missing kinds, failures, and incomparable observations must remain visible and
prevent a successful exit. Report the result as a sampled observation. Replica
states can change after their reads, and an undetected transport failure cannot
be distinguished from an idle stream. A load-balanced Gateway address does not
declare fleet membership.
