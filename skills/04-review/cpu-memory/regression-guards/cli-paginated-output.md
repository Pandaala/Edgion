---
name: cli-paginated-output
description: Review resource ownership and cursor handling in edgion-cli get --all output.
knowledge_type: regression-guards
---

# CLI paginated output moves selected resources

## Conclusion and scope

For [get --all](../../../01-architecture/04-ctl/01-commands.md#get), JSON and YAML
collect selected resources in page order and emit a single array or sequence after
the last successful page. Table and Wide print each nonempty page immediately.
Single-resource and ordinary single-page queries use separate paths.

## Rationale and evidence

`list_all_paginated` in `edgion-cli/src/cli/commands/get.rs` owns the parsed page.
After `filter_list_page`, the old `items.iter().cloned()` duplicated every selected
JSON tree while the original was still live. The aggregate now takes those values
with `Vec::append` from the mutable `data` array. Missing or non-array data contributes
no items. The sibling `continue_token` remains available even after an empty page.
Only a nonempty string continues the loop.

## Alternatives and limits

`print_resource_list_all` in `edgion-cli/src/cli/output.rs` still needs the full
aggregate. Streaming JSON or YAML would change what reaches stdout on a later
failure. The ownership change avoids recursive copies during accumulation only.

## Verification and re-evaluation

`cargo test -p edgion-cli --lib` and `cargo test -p edgion-cli --test get_pagination`
passed. The binary tests use synthetic cache cursors to exercise namespace filtering
across an empty middle page, nested values, ordering, and HTTP 410 after two pages.
The cache endpoints currently return a single page. A local mock of the center API
also verified 25 ordered items across three pages in all four formats. The Kubernetes
pagination script skipped because the local Controller was unreachable.

Output tests cover behavior. Check ownership directly in the loop if filtering,
cursor extraction, or output timing changes. No allocation benchmark was run.

## Resolution references

- `IMPROVE-CLI-01` — confirmed and fixed in the JSON/YAML aggregation branch.
