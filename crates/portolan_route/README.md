# portolan_route

Staged multi-source routing for Portolan retrieval.

This crate owns simple orchestration over object-safe Portolan retrieval
sources. It executes sources in explicit stages so Portolan can stay budgeted
and incremental without forcing async into the first slice.

This is the main entry point once a host has more than one retrieval source.
Most surfaces should feel like “a request and staged sources in, typed hits
and a report out.”

Each source is registered as a `RouteSource` with a host-chosen id and the
stage it runs in, so one source type can be used in different stages by
different routes. `RetrievalRouter::route` takes a `RouteRequest` (query,
context, budget, plan, policy, and how much to explain) and returns a
`RouteOutcome`:

- `hits`, in admission order, each tagged with its source id, source index,
  and stage. Admission order is not a ranking.
- `report`, a `RouteReport` that accounts for every offered candidate by source
  and by stage, carries the diagnostics each source reported about itself, and
  says why routing stopped early, if it did. With `RouteExplain::Decisions` it
  also lists each invalidated, over-budget, rejected, suppressed, or replacing
  hit by subject.

The router enforces the parts of `RetrievalBudget` it can observe:

- `max_time_us` covers the whole pass. With a clock
  (`RouteRequest::with_clock`, for example `portolan_core::StdClock`), the
  router stops before a source when the time is used up, hands each source
  only the time remaining, and records how long the pass and each source
  took. Without a clock nothing is timed and the time budget is not enforced.
- `max_candidates_per_source` keeps the first offers from each source; the
  rest are counted as over budget.
- `max_virtual_expansions` and `max_nodes_scanned` are passed to sources,
  which report `BudgetExhausted` when they reach them.

A source's offers are held until it returns. If it reports
`BackendFailed { partial: false }`, the offers before that diagnostic are
invalidated: they never reach verification, reconciliation, or stop limits,
so a failing source cannot displace hits from reliable sources or stop a
fallback stage from running.

Route policy stays explicit. Callers choose whether to exhaust the full plan,
stop early after enough retained hits, and reconcile same-subject hits across
sources by retaining all of them, keeping the first, or keeping the best score.

Callers also provide a verifier that finalizes routed hits against host truth
before they are admitted; `NoopHitVerifier` retains everything.

For common host checks, `subject_verifier(...)` lets callers verify by subject
identity and explicit retrieval context without mutating the full hit. Verifier
composition stays small and explicit through `HitVerifierExt::and(...)`.

That retrieval context is now one host-defined snapshot per surface, so routing
and verification do not force callers to thread placeholder selection, focus,
or view types when one calmer host context is enough.
