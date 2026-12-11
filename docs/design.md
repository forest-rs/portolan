# Portolan Design

## Overview

Portolan is a structured retrieval substrate for navigating and acting within a
live, partially materialized world.

It sits between:

- canonical system state
- retrieval engines such as `leit_*`
- interaction surfaces such as palettes, pickers, inspectors, and automation

Portolan is not a UI component and not a search engine. It is the layer that
turns queries into typed, actionable, explainable candidates drawn from both
materialized and on-demand sources.

Concretely, that means a host can issue a query such as `"camera"` and retrieve
results from:

- a materialized index of commands or documents
- recent history
- a visible workset or other live scan

and receive one routed stream of typed hits that still knows:

- what subject each result refers to
- where it came from
- why it matched
- what the surface can do with it

## Fence

Portolan owns typed candidate retrieval over host-defined subjects, including
query envelopes, one explicit host-defined context snapshot, budgets,
provenance, affordance description, and source composition. It does not own
lexical indexing, canonical world state, or host action execution.

## Invariants

- Portolan never hardcodes one global subject universe.
- Subjects remain host-defined at the edges.
- Hits carry provenance and affordances, not only scores.
- Retrieval context is explicit input, not hidden ambient state.
- Portolan transports one host context snapshot rather than hard-coding
  multiple semantic lanes such as selection or focus.
- Expensive work is budgeted and staged.
- Portolan may resolve affordances into host actions, but never executes those
  actions itself.

## Glossary

- `subject`
  - A host-defined retrievable thing with stable identity, such as a command,
    object, document, setting, or trace.
- `query`
  - The Portolan retrieval request, including raw user input plus any small
    parsed structure such as scopes or filters.
- `context`
  - One explicit host-defined snapshot carried alongside a query so retrieval
    can depend on live state without reading hidden ambient globals.
- `source`
  - A producer of retrieval candidates. Sources may be materialized,
    contextual, or virtual.
- `hit`
  - A typed candidate emitted by retrieval, including subject identity, score,
    origin, evidence, and affordances.
- `evidence`
  - Structured explanation attached to a hit describing why it matched or where
    its score came from.
- `affordance`
  - A structured description of what a host or surface can do with one hit,
    such as open, inspect, focus, or execute.
- `origin`
  - Provenance for how a hit entered the pipeline, such as materialized index,
    context cache, visible workset, virtual scan, or derived result.
- `route`
  - The staged execution of multiple sources under one plan, policy, query, and
    context. Each source is registered with a host-chosen id and the stage it
    runs in.
- `route report`
  - The structured account of one route: per source, whether it ran, what it
    offered, what was admitted, invalidated, over budget, rejected,
    suppressed, or replacing, the diagnostics it reported, and how long it
    took; per stage, the same counts; and why routing stopped. Optionally, the
    individual decisions behind those counts.
- `budget`
  - The limits on one retrieval pass. The router enforces the time budget
    (for the whole pass, given a clock) and the per-source candidate limit;
    sources enforce expansion and scan limits and report when they hit them.
    See [budgets-and-timing.md](budgets-and-timing.md).
- `clock`
  - A host-supplied monotonic time source. Portolan never reads ambient time,
    so timings and the time budget exist only when the host passes a clock.
- `source diagnostic`
  - A typed statement a source makes about its own retrieval, such as
    declining a filter or exhausting a budget, so that an empty or short result
    is never silent.
- `verification`
  - A host-owned finalization step that retains or rejects routed hits against
    canonical truth before they are admitted.
- `reconciliation`
  - The policy Portolan applies when multiple sources emit the same subject,
    such as retaining all hits, keeping the first, or keeping the best score.
- `projection`
  - A host-authored materialized view of one subject used to feed retrieval
    backends such as Leit.
- `filter program`
  - One arena-based structured filter expression, typically represented by
    `portolan_filter::FilterExpr`, that can be shared across several source
    kinds.

## Current crate map

- `portolan`
  - Owns the curated facade and canonical entry path into the Portolan family.
  - Explicitly does not replace the ownership boundaries of the lower-level crates.
- `portolan_core`
  - Owns hits, evidence, affordances, retrieval origin, budgets, context
    envelopes, and affordance-resolution seams.
  - Explicitly does not own query parsing, source orchestration, or execution.
- `portolan_query`
  - Owns the small common query envelope.
  - Explicitly does not own a rich global query language or host-specific
    semantics.
- `portolan_filter`
  - Owns the small arena-based structured filter program shared across source
    kinds.
  - Explicitly does not own faceting, aggregation, or backend-specific
    planning.
- `portolan_source`
  - Owns the first retrieval seam: sources push candidates into sinks under an
    explicit context and budget, and report typed diagnostics (declined
    filters, ignored scopes, exhausted budgets, backend failures) through the
    same sink.
  - Explicitly does not own async runtimes, fusion policy, or materialization.
- `portolan_ingest`
  - Owns projection-to-index materialization workflows.
  - Explicitly does not own query execution or routing.
- `portolan_live`
  - Owns live query sessions, patch/event vocabulary, snapshot lifting, and
    one calm coordinated observation model over several sources.
  - Explicitly does not own async runtimes, remote transport, or merged-hit
    fusion semantics.
- `portolan_schema`
  - Owns host projection records and the materialized field contract used by
    ingest or index-building layers.
  - Explicitly does not own routing or retrieval execution.
- `portolan_route`
  - Owns staged multi-source orchestration over object-safe retrieval sources,
    and the route report that accounts for every candidate by source and
    stage. See [route-report.md](route-report.md).
  - Explicitly does not own source-specific lowering or host action execution.
- `portolan_leit`
  - Owns lowering from Portolan query envelopes into `leit_*` textual retrieval
    plus the first external-filter seam for host-defined structured query
    filters, along with adapter seams from projection catalogs back into typed
    Portolan hits.
  - Explicitly does not own routing policy or Portolan-wide query semantics.
- `portolan_integration_tests`
  - Owns cross-crate verification only.

## Planned areas

- richer structured filters and faceting above the current filter program
- incremental ingest updates beyond the current catalog-to-index helpers

## Dependency rules

- `portolan` depends inward on the main Portolan crates and may expose
  optional modules for heavier layers such as schema, ingest, and Leit-backed
  retrieval.
- `portolan_core` depends on `leit_common` for shared score and field vocabulary.
- `portolan_filter` depends only on `alloc`.
- `portolan_schema` depends on `portolan_core` and `leit_common`.
- `portolan_query` has no Portolan crate dependencies.
- `portolan_source` depends on `portolan_core` and `portolan_query`.
- `portolan_ingest` depends on `portolan_schema` and specific backend crates such as `leit_*`.
- `portolan_route` depends on `portolan_core`, `portolan_query`, and `portolan_source`.
- Adapter crates such as `portolan_leit` depend inward on Portolan core crates
  and outward on `leit_*`.
- Core crates must not depend on UI, async runtimes, or host application code.

## First slice

The first implementation slice should prove four things:

1. Host-defined subjects fit cleanly through the system.
2. Hits can carry evidence, affordances, and provenance without becoming
   application-specific.
3. Sources can retrieve synchronously under explicit context and budgets.
4. The seams leave room for staged or async retrieval later without forcing it
   into every trait now.

## Risks

- If the common query model grows too early, Portolan will become
  application-shaped.
- If helper evidence is mistaken for true backend match provenance, Portolan
  will overclaim explainability before the lower layers can actually support it.
- If affordances collapse into opaque strings, actionability becomes weak.
- If async is forced into the first trait boundary, the calm core becomes heavy.
- If Portolan redefines too much of Leit's retrieval vocabulary, the layering
  will become blurry.
- If Portolan assumes Leit's native structured predicates are ready before the
  in-memory backend can execute them, it will lock the query model to a lower
  layer that is still moving.
