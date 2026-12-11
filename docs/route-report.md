# Route requests and reports

Status: implemented. Extended by [budgets-and-timing.md](budgets-and-timing.md),
which renames `SourceStatus::StoppedBeforeStage` to `NotReached` and adds
`HitCounts::over_budget`, timings and `StopReason::TimeBudget`.

## Goal

A routed retrieval pass should explain itself through data. After one call,
a host or a downstream agent can answer these questions without reading
Portolan's source:

- which source produced each hit, and in which stage;
- which sources ran, which did not, and why;
- what happened to every candidate a source offered: admitted, rejected by
  verification, suppressed as a duplicate, or used to replace an earlier hit;
- what each source reported about its own execution, such as a declined
  filter or a backend failure;
- why routing stopped early, if it did.

Today the answer to most of these is either a bare count or nothing. A
declined filter, a backend error and an empty index all look like zero hits.

## Problems with the current surface

These are observed in the repository as it stands:

1. **Eight entry points.** `RetrievalRouter` has 8 `retrieve_*` methods, one
   for each combination of traced, verified and policy. Each one forwards to
   the same private `route` function.
2. **Two source-list shapes.** Untraced methods take `&[&dyn
   StagedRetrievalSource]`. Traced methods take a parallel `&[(&str, &dyn
   StagedRetrievalSource)]`, because the label exists only for the trace.
3. **Stage is a property of the source type.** A source declares its stage
   through `StagedRetrievalSource::stage`. In practice the stage is a routing
   decision made by the host. All three routing examples define an identical
   `MaterializedSource<Inner>` wrapper just to put a stage on a Leit source.
   The workspace has 8 hand-written `StagedRetrievalSource` impls.
4. **Hits lose their source.** `PortolanHit::origin` names a kind of source
   (`MaterializedIndex`, `VisibleWorkset`, and so on), not the source that
   produced the hit. Two sources of the same kind cannot be told apart.
5. **Counts without identities.** `RetrievalTrace` counts rejected, suppressed
   and replaced hits per stage, but never says which subjects, from which
   source.
6. **Duplicated bookkeeping.** `RouteStats` and `RetrievalTrace` hold the same
   counters. The trace exists only on traced calls.
7. **No diagnostic channel.** `RetrievalSource::retrieve_into` can only push
   hits, so a source has no way to report that it declined a filter, ignored a
   scope, hit a budget limit, or failed.
8. **Fixed plan.** `RoutePlan` is a private `[RouteStage; 3]` with one
   constructor, so stages cannot be skipped or reordered.
9. **Ordering is implicit.** Output order is admission order (stage order,
   then source order, then the order each source pushed), and scores from
   different sources are not comparable. This is not stated anywhere.

## Design

### One request, one call, one outcome

```rust
let sources = [
    RouteSource::new("commands", RouteStage::Materialized, &command_index),
    RouteSource::new("recent", RouteStage::Contextual, &recent),
    RouteSource::new("visible", RouteStage::Virtual, &visible),
];

let request = RouteRequest::new(&query, &context)
    .with_budget(budget)
    .with_policy(policy)
    .with_explain(RouteExplain::Decisions);

let outcome = RetrievalRouter::new().route(&request, &sources, &verifier);

for routed in &outcome.hits {
    // routed.source == "commands", routed.stage, routed.hit
}
let report = &outcome.report;
```

`route` is the only routing method. It always produces a report: introspection
is not optional (tenet 4), and the report costs one small record per source.
Verification is always explicit. Callers with no host-truth check pass
`&NoopHitVerifier`, which documents the choice at the call site rather than
hiding it in a method name.

### Types

```rust
/// One source in a routed pass, with the host's routing decision about it.
pub struct RouteSource<'a, SourceId, S, Scope = (), Filter = (), Context = (),
                       A = StandardAffordance, E = ()> {
    pub id: SourceId,
    pub stage: RouteStage,
    pub source: &'a dyn RetrievalSource<S, Scope, Filter, Context, A, E>,
}

/// Inputs for one routed pass.
pub struct RouteRequest<'a, Scope = (), Filter = (), Context = ()> {
    pub query: &'a PortolanQuery<Scope, Filter>,
    pub context: &'a RetrievalContext<Context>,
    pub budget: RetrievalBudget,   // default: RetrievalBudget::interactive_default()
    pub plan: RoutePlan,           // default: RoutePlan::standard()
    pub policy: RoutePolicy,       // default: RoutePolicy::exhaustive()
    pub explain: RouteExplain,     // default: RouteExplain::Summary
}

/// How much per-hit detail the report records.
pub enum RouteExplain {
    /// Per-source and per-stage records only.
    Summary,
    /// Also one decision record for every hit that was not admitted as new.
    Decisions,
}

/// Result of one routed pass.
pub struct RouteOutcome<SourceId, S, A = StandardAffordance, E = ()> {
    /// Retained hits in admission order. Not ranked: see "Ordering".
    pub hits: Vec<RoutedHit<SourceId, S, A, E>>,
    pub report: RouteReport<SourceId, S>,
}

/// One retained hit and the source that produced it.
pub struct RoutedHit<SourceId, S, A = StandardAffordance, E = ()> {
    pub source: SourceId,
    pub source_index: SourceIndex,
    pub stage: RouteStage,
    pub hit: PortolanHit<S, A, E>,
}
```

`RoutedHit` mirrors `portolan_live::SessionResult`, which already pairs a hit
with its source id and stage. The one-shot and live paths therefore describe
results the same way.

`SourceIndex` is the position of the source in the caller's slice. It is the
stable handle that joins hits, decisions and source records. `SourceId` is the
caller's own label, cloned onto each hit for convenience, so it must be
`Clone`. `&'static str` is the expected common case.

### Report

```rust
pub struct RouteReport<SourceId, S> {
    pub plan: RoutePlan,
    pub policy: RoutePolicy,
    pub budget: RetrievalBudget,
    /// One record per source passed in, in the caller's order:
    /// report.sources[i] describes sources[i].
    pub sources: Vec<SourceRecord<SourceId>>,
    /// One record per stage the plan entered, in execution order.
    pub stages: Vec<StageRecord>,
    pub totals: HitCounts,
    pub stop: Option<StopReason>,
    /// Empty unless the request asked for RouteExplain::Decisions.
    pub decisions: Vec<HitDecision<S>>,
}

pub struct SourceRecord<SourceId> {
    pub id: SourceId,
    pub stage: RouteStage,
    pub status: SourceStatus,
    pub counts: HitCounts,
    pub diagnostics: Vec<SourceDiagnostic>,
}

pub enum SourceStatus {
    Visited,
    /// The plan does not include this source's stage.
    StageNotInPlan,
    /// A stop policy ended routing before this source's stage ran.
    StoppedBeforeStage,
}

pub struct StageRecord {
    pub stage: RouteStage,
    pub sources_visited: u32,
    pub counts: HitCounts,
}

/// What happened to the candidates offered during part of a pass.
///
/// Invariant:
/// offered == admitted + invalidated + rejected + suppressed + replacing.
pub struct HitCounts {
    /// Candidates a source pushed.
    pub offered: u32,
    /// Candidates retained under a subject not seen before.
    pub admitted: u32,
    /// Candidates the source invalidated by a non-partial backend failure.
    pub invalidated: u32,
    /// Candidates the verifier rejected.
    pub rejected: u32,
    /// Candidates dropped because their subject was already retained.
    pub suppressed: u32,
    /// Candidates that replaced an earlier retained hit for the same subject.
    pub replacing: u32,
}

pub enum StopReason {
    StageHitLimit { stage: RouteStage, admitted: u32 },
    TotalHitLimit { stage: RouteStage, admitted: u32 },
}

pub struct HitDecision<S> {
    pub source: SourceIndex,
    pub subject: S,
    pub kind: DecisionKind,
}

pub enum DecisionKind {
    /// The source invalidated the candidate by a non-partial backend failure.
    Invalidated,
    /// The verifier rejected the candidate.
    Rejected,
    /// The subject was already retained from `kept`.
    Suppressed { kept: SourceIndex },
    /// The candidate replaced the hit previously retained from `displaced`.
    Replacing { displaced: SourceIndex },
}
```

Stop policies keep their current meaning: they count admitted hits, at stage
boundaries.

### Source diagnostics

A source reports facts about its own execution through the sink it already
receives:

```rust
pub trait CandidateSink<S, A = StandardAffordance, E = ()> {
    fn push(&mut self, hit: PortolanHit<S, A, E>);
    fn diagnose(&mut self, diagnostic: SourceDiagnostic);
}

pub enum SourceDiagnostic {
    /// The source could not evaluate the query's structured filter and
    /// returned no candidates rather than ignore it.
    FilterDeclined,
    /// The source ignored the query's scope.
    ScopeIgnored,
    /// The source stopped early because it reached a budget limit.
    BudgetExhausted { limit: BudgetLimit },
    /// The backend failed. `partial` says whether candidates pushed before
    /// the failure are still valid. See "Failed sources".
    BackendFailed { reason: &'static str, partial: bool },
}

pub enum BudgetLimit {
    CandidatesPerSource,
    VirtualExpansions,
    NodesScanned,
    Time,
}
```

`SourceDiagnostic` and `BudgetLimit` live in `portolan_source`, next to the
sink. `CandidateBuffer` collects diagnostics as well as hits, so a source
called directly, outside the router, reports through the same vocabulary.

### Failed sources

`BackendFailed { partial: false }` means the candidates the source pushed
before it are invalid. That is only useful if invalid candidates never take
effect, so the router does not act on a source's offers while the source is
still running:

- The router stages one source's offers in a reusable buffer until
  `retrieve_into` returns.
- `BackendFailed { partial: false }` invalidates the offers staged up to that
  point. Offers pushed after it stay eligible, so a source that recovers is
  not penalized for its later results.
- `BackendFailed { partial: true }` and every other diagnostic leave staged
  offers eligible.
- Only eligible offers reach the verifier, reconciliation and stop checks.
  An invalidated offer cannot displace a hit from a reliable source, cannot
  suppress a later fallback's hit for the same subject, and cannot count
  toward a stop limit that would keep a fallback stage from running.
- Invalidated offers are counted in `HitCounts::invalidated`, separately from
  verifier rejections, and recorded as `DecisionKind::Invalidated` when
  decisions are requested. The diagnostic stays on its source's record.

Without staging, a failing source's offers would already have been verified
and reconciled when the failure arrives, and a reliable hit it displaced
could not be restored from the finished report.

`CandidateBuffer` applies the same rule: it discards the hits pushed before a
non-partial failure and counts them in `CandidateBuffer::invalidated`. The
`CandidateSink::diagnose` contract requires every sink to honor it.

`diagnose` is a required method. A default no-op would let a custom sink drop
diagnostics silently, which is the failure this design removes. The only sink
implementations in the workspace are `CandidateBuffer` and the router's
internal sink.

`reason` is `&'static str` so the type stays `no_std`, `Copy` and free of a
further generic parameter. Adapters map their backend's error kinds onto
static reasons. The Leit adapter starts emitting `FilterDeclined` and
`BackendFailed` in the Leit diagnostics PR, after the Leit re-pin.

### Route plans

```rust
impl RoutePlan {
    pub const fn standard() -> Self;
    /// Fails on an empty list or a repeated stage.
    pub fn from_stages(stages: &[RouteStage]) -> Result<Self, InvalidRoutePlan>;
    pub fn stages(&self) -> &[RouteStage];
}
```

The plan stays a small `Copy` value. Sources whose stage the plan leaves out
are reported as `StageNotInPlan`, not silently skipped.

### Ordering

`RouteOutcome::hits` is in admission order: plan stage order, then source
order within a stage, then the order each source pushed. Under
`KeepBestByScore`, a replacing hit takes the slot of the hit it replaces.
Scores from different sources are not normalized and are not comparable.
Ranking and fusion are a later PR. The rustdoc for `RouteOutcome` and the
README say this explicitly.

## What is removed

| Removed | Replacement |
| --- | --- |
| The 8 `RetrievalRouter::retrieve_*` methods | `RetrievalRouter::route` |
| `StagedRetrievalSource` | `RouteSource { id, stage, source }` |
| `RouteStats` | `RouteReport::totals` and `RouteReport::stages` |
| `portolan_observe::RetrievalTrace`, `SourceVisit`, `StageRecord<Stage>`, `StopReason<Stage>` | `RouteReport`, `SourceRecord`, `StageRecord`, `StopReason` in `portolan_route` |
| The `portolan_observe` crate | Folded into `portolan_route` |

`portolan_observe` exists so that the trace types can be generic over a stage
type without `portolan_route` depending on a crate that depends on it. Its
only consumer is `portolan_route`. With the report owning route-specific
types (`RoutePlan`, `RoutePolicy`, `RouteStage`), the indirection no longer
pays for itself. Removing the crate drops one workspace member and one layer
of generics.

`portolan_live` keeps `StagedLiveSource` for now. Live sessions adopt
`RouteSource`-style registration when the live and one-shot pipelines merge.

## Migration

- `retrieve_traced_verified_with_policy(plan, policy, &labeled, &query,
  &context, budget, &verifier, &mut sink)` becomes
  `route(&RouteRequest::new(&query, &context).with_plan(plan).with_policy(policy).with_budget(budget), &sources, &verifier)`,
  and the hits come from `outcome.hits` instead of the sink.
- A type that implemented `StagedRetrievalSource` keeps its
  `RetrievalSource` impl. Its stage moves to the `RouteSource` at the call
  site, and wrapper types that existed only to add a stage are deleted.
- Code that read `trace.visits` reads `report.sources`, filtered on
  `SourceStatus::Visited`.

## Verification

- **Unit tests in `portolan_route`:**
  - the `HitCounts` invariant holds per source, per stage and in total;
  - `report.sources[i]` describes `sources[i]` for visited, out-of-plan and
    stopped-before sources;
  - every `DecisionKind` is produced, with the right indices;
  - a non-partial failure's offers never reach the verifier, never displace a
    reliable hit, never trip a stop limit, and are counted as invalidated,
    with and without a stop limit; a partial failure leaves offers eligible;
    offers after a failure survive; summary and detailed reports agree on
    counts and winners;
  - `RoutePlan::from_stages` rejects an empty list and repeated stages;
  - diagnostics pushed by a source land on that source's record.
- **Integration tests** in `route_and_leit.rs` keep their current behavior
  assertions, rewritten against `route`. They also assert per-hit source ids.
- **Examples:** `command_palette`, `basic_routing` and `virtual_workset` lose
  their stage wrappers and print per-source records from the report.
  `command_palette` turns on `RouteExplain::Decisions` and prints why a stale
  subject was rejected.

## Out of scope

- **Budget enforcement and timing:** the next PR. `SourceRecord` gains an
  elapsed time and the router enforces per-source limits there.
- **Ranking and fusion.**
- **Grouping the six generic parameters** (`S`, `Scope`, `Filter`, `Context`,
  `A`, `E`) behind one associated-type trait. That would remove most type
  aliases in the examples, but it touches every crate and deserves its own
  design.
