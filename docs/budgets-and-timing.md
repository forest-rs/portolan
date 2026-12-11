# Budgets and timing

Status: proposed, to be implemented in the same PR.

## Goal

A routed pass should stay inside its budget where Portolan can enforce it,
say plainly where it cannot, and report how long each part took. After one
call, a host or a downstream agent can answer:

- how long the pass took, and how long each source took;
- how much time each source was given, and whether it overran;
- whether routing stopped because time ran out, and which sources never ran;
- how many offers the router dropped because a source exceeded its candidate
  limit;
- which budget limits the router enforces and which it only passes on.

## Problems with the current surface

These are observed in the repository as it stands:

1. **The router never reads the budget.** `RetrievalRouter::route` copies
   `RouteRequest::budget` into the report and hands it to every source
   unchanged. Enforcement is entirely up to each source.
2. **Most limits are honored by nobody.** `LeitSource` uses
   `max_candidates_per_source` as its top-k, and the example sources use
   `max_candidates_per_source` and `max_virtual_expansions`. Nothing in the
   workspace reads `max_time_us` or `max_nodes_scanned`.
3. **`max_time_us` has no defined scope.** "Wall-clock work budget" does not
   say whether it applies per source or per pass, and every source receives
   the full amount.
4. **No time is measured.** The report has no elapsed time for the pass or
   for any source. Tenet 4 names time as the first thing every system
   exposes.
5. **A source that ignores its candidate limit is unbounded.** The router
   stages, verifies and reconciles every offer, so one misbehaving source can
   flood the pass.
6. **Enforced and advisory limits look the same.** The budget is one struct
   with four fields, and nothing tells a caller which of them anything
   actually enforces.

## Design

### Who enforces which limit

| Limit | Enforced by | Scope |
| --- | --- | --- |
| `max_time_us` | the router between sources, and sources that honor the deadline they receive | one routed pass |
| `max_candidates_per_source` | the router as a backstop, and sources that honor it | each source |
| `max_virtual_expansions` | sources only | each source |
| `max_nodes_scanned` | sources only | each source |

The router cannot observe expansions or scanned nodes, so those stay with the
source, which reports `SourceDiagnostic::BudgetExhausted` when it hits one.
The rustdoc on `RetrievalBudget` carries this table.

### Clock

The core crates are `no_std`, and `std::time::Instant` panics on
`wasm32-unknown-unknown`. Time therefore comes from a host-supplied clock:

```rust
// portolan_core
/// Monotonic time source for budgets and timing.
pub trait Clock {
    /// Microseconds since an arbitrary origin fixed for this clock's
    /// lifetime. Must not decrease.
    fn now_us(&self) -> u64;
}

/// Clock backed by `std::time::Instant`. Not usable on
/// wasm32-unknown-unknown, where hosts supply their own clock.
#[cfg(feature = "std")]
pub struct StdClock { /* origin: Instant */ }
```

The request carries the clock explicitly:

```rust
let clock = StdClock::new();
let request = RouteRequest::new(&query, &context).with_clock(&clock);
```

`RouteRequest::clock` is `Option<&dyn Clock>` and defaults to `None`. Without
a clock nothing is timed, the time budget is not enforced, and every elapsed
time in the report is `None`, so the report never shows a measured zero that
was not measured. Tests supply a fake clock and get deterministic results.

### Time budget

`max_time_us` is the budget for one routed pass.

- Before each source runs, the router reads the clock. If the time used so far
  has reached `max_time_us`, routing stops with `StopReason::TimeBudget`, and
  that source and every later one are reported as `SourceStatus::NotReached`.
- Each source that runs receives the request budget with `max_time_us`
  replaced by the time remaining, so a source that honors its deadline
  shares the pass's budget rather than receiving the full amount each time.
- The router cannot interrupt a running source. A source that overruns is
  visible in the report: its `elapsed_us` exceeds its `time_given_us`.

Unlike the hit limits, which are checked at stage boundaries, the time budget
is checked before every source, because time keeps running inside a stage.

### Candidate limit

The router keeps at most `max_candidates_per_source` eligible offers from one
source. Offers beyond that are dropped as they are pushed, counted in
`HitCounts::over_budget`, and recorded as `DecisionKind::OverBudget` when
decisions are requested. The first offers win: choosing the best offers by
score is ranking, which a later PR covers.

The limit counts eligible offers. When a non-partial backend failure
invalidates staged offers, their places are freed, so a source that recovers
can still offer up to the limit.

### Report changes

```rust
pub struct HitCounts {
    pub offered: u32,
    pub admitted: u32,
    pub invalidated: u32,
    /// Offers dropped because the source had already made
    /// max_candidates_per_source eligible offers.
    pub over_budget: u32,
    pub rejected: u32,
    pub suppressed: u32,
    pub replacing: u32,
}
// offered == admitted + invalidated + over_budget + rejected + suppressed
//            + replacing

pub enum DecisionKind {
    Invalidated,
    OverBudget,
    Rejected,
    Suppressed { kept: SourceIndex },
    Replacing { displaced: SourceIndex },
}

pub struct SourceRecord<SourceId> {
    pub id: SourceId,
    pub stage: RouteStage,
    pub status: SourceStatus,
    pub counts: HitCounts,
    pub diagnostics: Vec<SourceDiagnostic>,
    /// Time budget the source received. None without a clock or if the
    /// source did not run.
    pub time_given_us: Option<u64>,
    /// Time the source took. None without a clock or if it did not run.
    pub elapsed_us: Option<u64>,
}

pub enum SourceStatus {
    Visited,
    StageNotInPlan,
    /// Routing stopped before this source ran. RouteReport::stop says why.
    NotReached,
}

pub enum StopReason {
    StageHitLimit { stage: RouteStage, admitted: u32 },
    TotalHitLimit { stage: RouteStage, admitted: u32 },
    /// The time budget ran out before the next source in `stage` could run.
    TimeBudget { stage: RouteStage, elapsed_us: u64 },
}

pub struct RouteReport<SourceId, S> {
    // existing fields, plus:
    /// Time the whole pass took. None without a clock.
    pub elapsed_us: Option<u64>,
}
```

`SourceStatus::StoppedBeforeStage` becomes `NotReached`, because a time stop
can happen in the middle of a stage, and the reason belongs in one place,
`RouteReport::stop`.

## Migration

- `SourceStatus::StoppedBeforeStage` is renamed `SourceStatus::NotReached`.
- Code that matches exhaustively on `StopReason` or `DecisionKind` handles the
  new variants.
- Code that builds `HitCounts` literally adds `over_budget`.
- Hosts that want timing or a time budget pass a clock with
  `RouteRequest::with_clock`. Without one, behavior is unchanged except for
  the candidate limit.
- A source that pushed more than `max_candidates_per_source` offers now has
  the excess dropped. Sources that honor the limit see no change.

## Verification

- **Unit tests in `portolan_route`, using a fake clock that sources advance:**
  - per-source and total elapsed times come from the clock;
  - each source receives the time remaining, not the full budget;
  - when time runs out mid-stage, the rest of that stage and later stages are
    `NotReached` and the stop is `TimeBudget`;
  - a source that overruns is still recorded, with `elapsed_us` above
    `time_given_us`;
  - without a clock, every elapsed time is `None` and no time stop happens;
  - offers past the candidate limit are counted as `over_budget`, the first
    offers win, and the counts invariant holds;
  - an invalidating failure frees candidate slots for a recovering source;
  - summary and detailed reports agree.
- **`portolan_core`:** `StdClock` never goes backwards.
- **Examples:** `command_palette` routes with a `StdClock` and prints the time
  each source took.

## Out of scope

- **Live sessions.** The live coordinator keeps passing the budget through
  unchanged. It adopts the clock when the live and one-shot pipelines merge.
- **The Leit adapter** honoring the time deadline: Leit diagnostics PR, after
  the Leit re-pin.
- **Keeping the best offers** instead of the first: ranking and fusion PR.
- **Preempting a running source.** Sources are synchronous; the router can
  only decide whether the next one starts.
