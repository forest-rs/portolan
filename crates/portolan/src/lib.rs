// Copyright 2026 the Portolan Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Curated facade crate for Portolan structured retrieval.
//!
//! A portolan was a mariner's chart: a practical map for navigation, routes,
//! landmarks, and making progress through a world too large to hold all at
//! once.
//!
//! Portolan helps hosts build command palettes, omniboxes, object pickers,
//! inspector search, and similar surfaces that need to search live things and
//! act on them.
//!
//! It sits between canonical host state, retrieval engines such as `leit_*`,
//! and interaction surfaces such as palettes, pickers, inspectors, or
//! automation systems. It is not a UI crate and not a retrieval kernel. It is
//! the layer that turns queries plus live host context into typed, actionable,
//! explainable candidates.
//!
//! In a typical flow, a host:
//! - defines its own subject type, such as commands or objects
//! - exposes one or more retrieval sources, such as a materialized
//!   [`crate::leit`] index, recents, or a visible workset
//! - routes one [`PortolanQuery`] plus one host-defined [`RetrievalContext`]
//! - receives [`PortolanHit`] values that carry score, provenance, evidence,
//!   and affordances
//! - resolves selected [`Affordance`] values back into host actions
//!
//! When the `leit` feature is enabled, materialized sources can also carry
//! small host-defined structured filters through Portolan and lower them into
//! Leit's current external filter evaluator.
//!
//! If you already have a search backend but still need to combine it with live
//! application state, verification, and surface-facing actions, this crate is
//! the layer above that backend.
//!
//! This facade crate is the preferred way into the Portolan workspace when you
//! want the main retrieval path without importing many `portolan_*` crates
//! directly.
//!
//! It provides:
//! - top-level re-exports for the common retrieval workflow
//! - nested modules for lower-level or backend-specific layers
//! - explicit features for heavier integrations such as schema, ingest, and
//!   Leit-backed retrieval
//!
//! The intended top-level workflow is:
//! - optionally construct one [`FilterExpr`] for structured retrieval
//! - construct a [`PortolanQuery`]
//! - package one host-defined [`RetrievalContext`]
//! - register each source as a [`RouteSource`] with an id and a [`RouteStage`]
//! - run one [`RouteRequest`] through [`RetrievalRouter::route`]
//! - receive [`RoutedHit`] values, each carrying a typed [`PortolanHit`] with
//!   [`Evidence`] and [`Affordance`] plus the source that produced it, and a
//!   [`RouteReport`] that explains what every source did
//!
//! For progressive or revisable retrieval, Portolan also exposes a live query
//! path:
//! - open a [`LiveCoordinator`] session
//! - poll coordinated [`SearchEvent`] values
//! - apply [`SessionPatchOp`] updates using stable [`SessionResultId`] values
//!
//! For a fuller end-to-end example, see the workspace examples:
//! - `examples/command_palette`
//! - `examples/basic_routing`
//! - `examples/live_session`
//! - `examples/virtual_workset`
//!
//! ```
//! use portolan::{
//!     CandidateSink, NoopHitVerifier, PortolanHit, PortolanQuery, RetrievalBudget,
//!     RetrievalContext, RetrievalOrigin, RetrievalRouter, RetrievalSource, RouteRequest,
//!     RouteSource, RouteStage, Score,
//! };
//!
//! #[derive(Clone, Debug, PartialEq, Eq, Hash)]
//! struct Object(&'static str);
//!
//! struct VisibleObjects;
//!
//! impl RetrievalSource<Object> for VisibleObjects {
//!     fn retrieve_into(
//!         &self,
//!         query: &PortolanQuery,
//!         _context: &RetrievalContext,
//!         _budget: RetrievalBudget,
//!         out: &mut dyn CandidateSink<Object>,
//!     ) {
//!         if "camera.main".contains(query.raw.as_str()) {
//!             out.push(PortolanHit::new(
//!                 Object("camera.main"),
//!                 Score::new(0.6),
//!                 RetrievalOrigin::VisibleWorkset,
//!             ));
//!         }
//!     }
//! }
//!
//! let query = PortolanQuery::text("camera");
//! let context = RetrievalContext::default();
//! let sources = [RouteSource::new("visible", RouteStage::Contextual, &VisibleObjects)];
//!
//! let outcome = RetrievalRouter::new().route(
//!     &RouteRequest::new(&query, &context),
//!     &sources,
//!     &NoopHitVerifier,
//! );
//!
//! assert_eq!(outcome.hits.len(), 1);
//! assert_eq!(outcome.hits[0].source, "visible");
//! assert_eq!(outcome.report.sources[0].counts.offered, 1);
//! ```

#![no_std]

#[cfg(feature = "std")]
extern crate std;

/// Lower-level core vocabulary.
///
/// Reach for this module when you want the narrower `portolan_core` surface
/// rather than the curated top-level re-exports.
pub mod core {
    pub use portolan_core::*;
}

/// Arena-based structured filter programs.
///
/// This module exposes the shared `portolan_filter` vocabulary directly for
/// callers that want one common filter shape across several source kinds.
pub mod filter {
    pub use portolan_filter::*;
}

/// Live query sessions and incremental updates.
///
/// This module exposes the `portolan_live` crate for callers that need
/// progressive, revisable retrieval instead of one-shot source execution.
pub mod live {
    pub use portolan_live::*;
}

/// Query envelope types.
///
/// This module exposes the smaller `portolan_query` surface directly.
pub mod query {
    pub use portolan_query::*;
}

/// Staged routing, verification, and reconciliation.
///
/// This module exposes the routing layer directly when callers want the full
/// `portolan_route` API.
pub mod route {
    pub use portolan_route::*;
}

/// Source and sink seams.
///
/// This module exposes the lower-level source traits and sink helpers from
/// `portolan_source`.
pub mod source {
    pub use portolan_source::*;
}

#[cfg(feature = "schema")]
/// Subject projection and schema contracts.
///
/// Enable the `schema` feature to use these lower-level projection types.
pub mod schema {
    pub use portolan_schema::*;
}

#[cfg(feature = "ingest")]
/// Projection materialization helpers.
///
/// Enable the `ingest` feature to materialize projection catalogs into backend
/// indexes.
pub mod ingest {
    pub use portolan_ingest::*;
}

#[cfg(feature = "leit")]
/// Leit-backed retrieval adapters.
///
/// Enable the `leit` feature to use these materialized retrieval adapters.
pub mod leit {
    pub use portolan_leit::*;
}

#[cfg(feature = "std")]
pub use portolan_core::StdClock;
pub use portolan_core::{
    Affordance, AffordanceResolver, Clock, Evidence, FieldId, PortolanHit, RetrievalBudget,
    RetrievalContext, RetrievalOrigin, Score, StandardAffordance, SubjectRef,
};
pub use portolan_filter::{
    FilterArena, FilterExpr, FilterNode, FilterNodeId, FilterPredicate, InvalidFilterExpr,
    PredicateMatcher, ScalarValue, UnsupportedFilterShape,
};
pub use portolan_live::{
    LiveCoordinator, LiveCoordinatorSession, LiveSession, LiveSource, LocalResultId, PollOutcome,
    ProtocolViolation, QuerySessionId, Revision, SearchEvent, SearchEventBuffer, SessionPatchOp,
    SessionResultId, SnapshotLiveSource, SourceCapabilities, SourceCapability, SourceEventBuffer,
    SourcePatchOp, SourceSearchEvent, SourceState, StagedLiveSource, StagedSnapshotSource,
    StatusUpdate,
};
pub use portolan_query::{ParsedQuery, PortolanQuery};
pub use portolan_route::{
    DecisionKind, HitCounts, HitDecision, HitVerifier, HitVerifierExt, InvalidRoutePlan,
    NoopHitVerifier, ReconciliationPolicy, RetrievalRouter, RouteExplain, RouteOutcome, RoutePlan,
    RoutePolicy, RouteReport, RouteRequest, RouteSource, RouteStage, RoutedHit, SourceIndex,
    SourceRecord, SourceStatus, StageRecord, StopReason, SubjectVerifier, VerificationOutcome,
    subject_verifier,
};
pub use portolan_source::{
    BudgetLimit, CandidateBuffer, CandidateSink, RetrievalSource, SourceDiagnostic,
};
