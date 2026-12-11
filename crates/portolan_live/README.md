# portolan_live

Live query sessions and incremental search updates for Portolan.

This crate adds a session-based retrieval protocol on top of the calm one-shot
`portolan_source` seam. It is for sources that need to:

- stream partial results
- revise or retract earlier results
- report progress or lifecycle changes
- remain tied to one live query session over time

It also includes a small staged coordinator that can normalize several live or
lifted snapshot sources into one event stream.

When a coordinated session is canceled, sources that advertise cancellation are
reported as `Canceled`. Sources that do not are marked `Stale` so the
coordinator can stop observing them without claiming stronger guarantees than
the source provides.

Cancellation is cooperative. A source that sets `can_cancel = true` is expected
to stop background work promptly, avoid emitting further non-terminal events,
and converge on a terminal canceled state when polled directly after
cancellation. The coordinator's guarantee is narrower: it records the outcome
in the coordinated event stream and stops observing that source after the
terminal status is emitted. It does not prove that source-side work truly
halted.

When a source breaks the live protocol (for example a stale revision, an
unknown result id, or an update its declared capabilities do not allow), the
coordinator marks it `Failed` and names the broken rule as a typed
`ProtocolViolation` on that status event.

The coordinator publishes exactly one terminal status per source, and nothing
for that source after it. A source's terminal status must be the last event it
emits: if more events follow it in the same poll, the coordinator publishes
`Failed` with `ProtocolViolation::EventAfterTerminal` instead, naming the
terminal state the source reported, and drops the trailing events.

A terminal status never retracts a source's earlier results. When a source
fails, including when the coordinator fails it for breaking the live protocol,
the coordinator sends no removals for what it already delivered. Surfaces that
must not show results from a failed or stale source should drop that source's
results when they see that status.

`SnapshotLiveSource` is the bridge for existing one-shot sources. In this first
slice, it wraps cloneable `'static` sources and lifts them into one-shot live
sessions. Successful runs emit `Begin`, `ApplyPatch`, and terminal
`StatusChanged` events. Sessions canceled before retrieval emit `Begin` and a
terminal canceled status instead.
