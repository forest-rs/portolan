// Copyright 2026 the Portolan Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Staged multi-source routing for Portolan retrieval.
//!
//! One routed pass runs several retrieval sources stage by stage under one
//! query, context, and budget, then returns the retained hits together with a
//! report that explains the pass:
//! - the host registers each source as a [`RouteSource`] with an id and a
//!   [`RouteStage`]
//! - a [`RouteRequest`] carries the query, context, budget, [`RoutePlan`],
//!   [`RoutePolicy`], how much detail to record, and optionally a
//!   [`Clock`] for timing and the time budget
//! - [`RetrievalRouter::route`] runs the pass, verifying each candidate with a
//!   [`HitVerifier`] and reconciling repeated subjects, and enforces the time
//!   budget and the per-source candidate limit
//! - the [`RouteOutcome`] holds the retained [`RoutedHit`] values, each tagged
//!   with the source that produced it, and a [`RouteReport`] with one record
//!   per source, per-stage counts, source diagnostics, timings, and any early
//!   stop
//!
//! ```
//! use portolan_core::{PortolanHit, RetrievalBudget, RetrievalContext, RetrievalOrigin, Score};
//! use portolan_query::PortolanQuery;
//! use portolan_route::{
//!     NoopHitVerifier, RetrievalRouter, RouteRequest, RouteSource, RouteStage, SourceStatus,
//! };
//! use portolan_source::{CandidateSink, RetrievalSource};
//!
//! #[derive(Clone, Debug, PartialEq, Eq, Hash)]
//! struct Command(&'static str);
//!
//! struct Commands;
//!
//! impl RetrievalSource<Command> for Commands {
//!     fn retrieve_into(
//!         &self,
//!         _query: &PortolanQuery,
//!         _context: &RetrievalContext,
//!         _budget: RetrievalBudget,
//!         out: &mut dyn CandidateSink<Command>,
//!     ) {
//!         out.push(PortolanHit::new(
//!             Command("open_camera_panel"),
//!             Score::new(1.4),
//!             RetrievalOrigin::MaterializedIndex,
//!         ));
//!     }
//! }
//!
//! let query = PortolanQuery::text("camera");
//! let context = RetrievalContext::default();
//! let sources = [RouteSource::new("commands", RouteStage::Materialized, &Commands)];
//!
//! let outcome = RetrievalRouter::new().route(
//!     &RouteRequest::new(&query, &context),
//!     &sources,
//!     &NoopHitVerifier,
//! );
//!
//! assert_eq!(outcome.hits[0].source, "commands");
//! assert_eq!(outcome.report.sources[0].status, SourceStatus::Visited);
//! assert_eq!(outcome.report.totals.admitted, 1);
//! ```

#![no_std]

extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

use alloc::vec::Vec;
use core::fmt;

use portolan_core::{
    Clock, PortolanHit, RetrievalBudget, RetrievalContext, StandardAffordance, SubjectRef,
};
use portolan_query::PortolanQuery;
use portolan_source::{CandidateSink, RetrievalSource, SourceDiagnostic};

/// Retrieval stage used for route planning.
///
/// Each [`RouteSource`] names the stage it runs in, and [`RoutePlan`]
/// determines the order in which the router visits stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RouteStage {
    /// Materialized indexed retrieval.
    Materialized,
    /// Contextual cached or visible-workset retrieval.
    Contextual,
    /// On-demand or virtual expansion.
    Virtual,
}

/// Outcome of verifying one routed hit before it reaches the routed outcome.
///
/// [`HitVerifier`] implementations return one of these values to tell the
/// router whether a candidate should continue through reconciliation and final
/// emission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationOutcome {
    /// Retain the hit and continue routing.
    Retain,
    /// Reject the hit and keep it out of the routed outcome.
    Reject,
}

/// Host-owned verifier for finalizing routed hits against canonical state.
///
/// Callers pass one verifier into [`RetrievalRouter::route`] when hits must be
/// checked against live host truth before they become final output.
pub trait HitVerifier<S: SubjectRef, Context = (), A = StandardAffordance, E = ()> {
    /// Verify one hit before it reaches the routed outcome.
    fn verify_hit(
        &self,
        hit: &mut PortolanHit<S, A, E>,
        context: &RetrievalContext<Context>,
    ) -> VerificationOutcome;
}

/// Extension helpers for composing [`HitVerifier`] values.
///
/// Most callers use this for [`HitVerifierExt::and`] when a retrieval surface
/// needs several small verification checks rather than one large verifier type.
pub trait HitVerifierExt<S: SubjectRef, Context = (), A = StandardAffordance, E = ()>:
    HitVerifier<S, Context, A, E> + Sized
{
    /// Require both verifiers to retain a hit in sequence.
    ///
    /// The right-hand verifier only runs when the left-hand verifier retains
    /// the hit.
    ///
    /// ```
    /// use portolan_core::{PortolanHit, RetrievalContext, RetrievalOrigin};
    /// use portolan_route::{
    ///     subject_verifier, HitVerifier, HitVerifierExt, VerificationOutcome,
    /// };
    ///
    /// #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    /// struct DemoSubject(&'static str);
    ///
    /// let verifier = subject_verifier(|subject: &DemoSubject, _context: &RetrievalContext| {
    ///     subject.0 != "stale"
    /// })
    /// .and(|hit: &mut PortolanHit<DemoSubject>, _context: &RetrievalContext| {
    ///     if hit.subject.0 == "hidden" {
    ///         VerificationOutcome::Reject
    ///     } else {
    ///         VerificationOutcome::Retain
    ///     }
    /// });
    ///
    /// let mut hit = PortolanHit::new(
    ///     DemoSubject("visible"),
    ///     portolan_core::Score::new(1.0),
    ///     RetrievalOrigin::ContextCache,
    /// );
    /// assert_eq!(
    ///     verifier.verify_hit(&mut hit, &RetrievalContext::default()),
    ///     VerificationOutcome::Retain
    /// );
    /// ```
    fn and<Other>(self, other: Other) -> AndVerifier<Self, Other>
    where
        Other: HitVerifier<S, Context, A, E>,
    {
        AndVerifier {
            left: self,
            right: other,
        }
    }
}

impl<S, Context, A, E, Verifier> HitVerifierExt<S, Context, A, E> for Verifier
where
    S: SubjectRef,
    Verifier: HitVerifier<S, Context, A, E> + Sized,
{
}

impl<S, Context, A, E, F> HitVerifier<S, Context, A, E> for F
where
    S: SubjectRef,
    F: Fn(&mut PortolanHit<S, A, E>, &RetrievalContext<Context>) -> VerificationOutcome,
{
    fn verify_hit(
        &self,
        hit: &mut PortolanHit<S, A, E>,
        context: &RetrievalContext<Context>,
    ) -> VerificationOutcome {
        self(hit, context)
    }
}

/// Verifier that retains a hit only when its subject satisfies a predicate.
///
/// Callers usually obtain this type by calling [`subject_verifier`] rather than
/// constructing it directly.
#[derive(Clone, Copy, Debug)]
pub struct SubjectVerifier<Predicate> {
    predicate: Predicate,
}

impl<Predicate> SubjectVerifier<Predicate> {
    /// Create a subject-level verifier from one predicate.
    ///
    /// Most callers should prefer [`subject_verifier`], which infers the type
    /// more cleanly at the call site.
    pub const fn new(predicate: Predicate) -> Self {
        Self { predicate }
    }
}

/// Create a subject-level verifier from one predicate.
///
/// This is useful when verification depends only on subject identity plus the
/// explicit retrieval context, not on mutating the full hit.
///
/// ```
/// use portolan_core::RetrievalContext;
/// use portolan_route::{subject_verifier, HitVerifier, VerificationOutcome};
///
/// #[derive(Clone, Debug, PartialEq, Eq, Hash)]
/// struct DemoSubject(&'static str);
///
/// let verifier = subject_verifier(|subject: &DemoSubject, _context: &RetrievalContext| {
///     subject.0 == "allowed"
/// });
///
/// let mut hit = portolan_core::PortolanHit::<DemoSubject>::new(
///     DemoSubject("allowed"),
///     portolan_core::Score::new(1.0),
///     portolan_core::RetrievalOrigin::ContextCache,
/// );
///
/// assert_eq!(
///     verifier.verify_hit(&mut hit, &RetrievalContext::default()),
///     VerificationOutcome::Retain
/// );
/// ```
pub const fn subject_verifier<Predicate>(predicate: Predicate) -> SubjectVerifier<Predicate> {
    SubjectVerifier::new(predicate)
}

impl<S, Context, A, E, Predicate> HitVerifier<S, Context, A, E> for SubjectVerifier<Predicate>
where
    S: SubjectRef,
    Predicate: Fn(&S, &RetrievalContext<Context>) -> bool,
{
    fn verify_hit(
        &self,
        hit: &mut PortolanHit<S, A, E>,
        context: &RetrievalContext<Context>,
    ) -> VerificationOutcome {
        if (self.predicate)(&hit.subject, context) {
            VerificationOutcome::Retain
        } else {
            VerificationOutcome::Reject
        }
    }
}

/// Verifier that retains every hit unchanged.
///
/// Pass this to [`RetrievalRouter::route`] when a retrieval surface needs no
/// host-truth check.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopHitVerifier;

impl<S, Context, A, E> HitVerifier<S, Context, A, E> for NoopHitVerifier
where
    S: SubjectRef,
{
    fn verify_hit(
        &self,
        _hit: &mut PortolanHit<S, A, E>,
        _context: &RetrievalContext<Context>,
    ) -> VerificationOutcome {
        VerificationOutcome::Retain
    }
}

/// Sequential composition of two hit verifiers.
///
/// Callers normally obtain this type from [`HitVerifierExt::and`] rather than
/// naming it directly.
#[derive(Clone, Copy, Debug)]
pub struct AndVerifier<Left, Right> {
    left: Left,
    right: Right,
}

impl<S, Context, A, E, Left, Right> HitVerifier<S, Context, A, E> for AndVerifier<Left, Right>
where
    S: SubjectRef,
    Left: HitVerifier<S, Context, A, E>,
    Right: HitVerifier<S, Context, A, E>,
{
    fn verify_hit(
        &self,
        hit: &mut PortolanHit<S, A, E>,
        context: &RetrievalContext<Context>,
    ) -> VerificationOutcome {
        match self.left.verify_hit(hit, context) {
            VerificationOutcome::Retain => self.right.verify_hit(hit, context),
            VerificationOutcome::Reject => VerificationOutcome::Reject,
        }
    }
}

/// Policy controlling how routed retrieval reconciles repeated subjects.
///
/// [`RoutePolicy`] carries one reconciliation policy for a retrieval pass.
/// Callers typically choose the most conservative option that still matches the
/// surface behavior they want.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReconciliationPolicy {
    /// Retain every hit, even when multiple sources emit the same subject.
    #[default]
    RetainAll,
    /// Keep the first retained hit for each subject and suppress later ones.
    KeepFirstBySubject,
    /// Keep the highest-scoring retained hit for each subject.
    KeepBestByScore,
}

/// Explicit policy controlling when routing may stop before exhausting the plan.
///
/// A [`RouteRequest`] carries one policy, which controls both early stopping
/// and same-subject reconciliation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RoutePolicy {
    /// Stop after any stage emits at least this many retained hits.
    pub stop_after_stage_hits: Option<u32>,
    /// Stop after total retained hits reach at least this many hits.
    pub stop_after_total_hits: Option<u32>,
    /// Policy for reconciling repeated subjects emitted by multiple sources.
    pub reconciliation_policy: ReconciliationPolicy,
}

impl RoutePolicy {
    /// Policy that always exhausts the route plan.
    ///
    /// This is the policy [`RouteRequest::new`] starts from.
    pub const fn exhaustive() -> Self {
        Self {
            stop_after_stage_hits: None,
            stop_after_total_hits: None,
            reconciliation_policy: ReconciliationPolicy::RetainAll,
        }
    }
}

/// Stage order for one retrieval pass.
///
/// A plan lists each stage at most once. Sources whose stage the plan leaves
/// out do not run, and the report marks them [`SourceStatus::StageNotInPlan`].
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RoutePlan {
    // Slots past `len` are always `RouteStage::Materialized`, so derived
    // equality and hashing only see the stages in use.
    stages: [RouteStage; 3],
    len: u8,
}

impl RoutePlan {
    /// Plan that prefers cheap materialized retrieval before more expensive work.
    ///
    /// This runs [`RouteStage::Materialized`], then [`RouteStage::Contextual`],
    /// then [`RouteStage::Virtual`], and is the usual starting point for
    /// interactive retrieval surfaces.
    pub const fn standard() -> Self {
        Self {
            stages: [
                RouteStage::Materialized,
                RouteStage::Contextual,
                RouteStage::Virtual,
            ],
            len: 3,
        }
    }

    /// Plan that runs the given stages in the given order.
    ///
    /// ```
    /// use portolan_route::{InvalidRoutePlan, RoutePlan, RouteStage};
    ///
    /// let plan = RoutePlan::from_stages(&[RouteStage::Contextual, RouteStage::Materialized])
    ///     .expect("distinct stages form a plan");
    /// assert_eq!(plan.stages(), &[RouteStage::Contextual, RouteStage::Materialized]);
    ///
    /// assert_eq!(RoutePlan::from_stages(&[]), Err(InvalidRoutePlan::Empty));
    /// ```
    pub fn from_stages(stages: &[RouteStage]) -> Result<Self, InvalidRoutePlan> {
        if stages.is_empty() {
            return Err(InvalidRoutePlan::Empty);
        }

        let mut plan = Self {
            stages: [RouteStage::Materialized; 3],
            len: 0,
        };
        for &stage in stages {
            if plan.stages().contains(&stage) {
                return Err(InvalidRoutePlan::RepeatedStage(stage));
            }
            // A plan holds at most one of each of the three stages, so a
            // fourth distinct stage cannot occur.
            plan.stages[usize::from(plan.len)] = stage;
            plan.len += 1;
        }
        Ok(plan)
    }

    /// Stages in the order this plan runs them.
    pub fn stages(&self) -> &[RouteStage] {
        &self.stages[..usize::from(self.len)]
    }

    /// Whether this plan runs `stage`.
    pub fn includes(&self, stage: RouteStage) -> bool {
        self.stages().contains(&stage)
    }
}

impl Default for RoutePlan {
    fn default() -> Self {
        Self::standard()
    }
}

impl fmt::Debug for RoutePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RoutePlan").field(&self.stages()).finish()
    }
}

/// Reason [`RoutePlan::from_stages`] rejected a stage list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InvalidRoutePlan {
    /// The stage list was empty.
    Empty,
    /// The stage list named this stage more than once.
    RepeatedStage(RouteStage),
}

impl fmt::Display for InvalidRoutePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("route plan has no stages"),
            Self::RepeatedStage(stage) => write!(f, "route plan repeats stage {stage:?}"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for InvalidRoutePlan {}

/// One retrieval source in a routed pass, with the host's routing decision
/// about it.
///
/// `id` is the host's own label for the source. The router copies it onto
/// every [`RoutedHit`] the source produces and onto the source's
/// [`SourceRecord`].
pub struct RouteSource<
    'a,
    SourceId,
    S: SubjectRef,
    Scope = (),
    Filter = (),
    Context = (),
    A = StandardAffordance,
    E = (),
> {
    /// Host-defined source identifier.
    pub id: SourceId,
    /// Stage in which this source runs.
    pub stage: RouteStage,
    /// Source to run.
    pub source: &'a dyn RetrievalSource<S, Scope, Filter, Context, A, E>,
}

impl<'a, SourceId, S: SubjectRef, Scope, Filter, Context, A, E>
    RouteSource<'a, SourceId, S, Scope, Filter, Context, A, E>
{
    /// Register one source under an id and a stage.
    pub const fn new(
        id: SourceId,
        stage: RouteStage,
        source: &'a dyn RetrievalSource<S, Scope, Filter, Context, A, E>,
    ) -> Self {
        Self { id, stage, source }
    }
}

impl<SourceId: Clone, S: SubjectRef, Scope, Filter, Context, A, E> Clone
    for RouteSource<'_, SourceId, S, Scope, Filter, Context, A, E>
{
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            stage: self.stage,
            source: self.source,
        }
    }
}

impl<SourceId: fmt::Debug, S: SubjectRef, Scope, Filter, Context, A, E> fmt::Debug
    for RouteSource<'_, SourceId, S, Scope, Filter, Context, A, E>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RouteSource")
            .field("id", &self.id)
            .field("stage", &self.stage)
            .finish_non_exhaustive()
    }
}

/// Position of a source in the slice passed to [`RetrievalRouter::route`].
///
/// This is the stable handle that joins [`RoutedHit`], [`HitDecision`], and
/// [`RouteReport::sources`]: `report.sources[index.get()]` describes the
/// source at that position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceIndex(usize);

impl SourceIndex {
    /// Create a source index from a slice position.
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    /// Slice position of the source.
    pub const fn get(self) -> usize {
        self.0
    }
}

/// How much per-hit detail a [`RouteReport`] records.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RouteExplain {
    /// Record per-source and per-stage records only.
    #[default]
    Summary,
    /// Also record one [`HitDecision`] for every candidate that was not
    /// admitted under a new subject.
    ///
    /// This clones the subject of each such candidate.
    Decisions,
}

/// Inputs for one routed retrieval pass.
///
/// [`Self::new`] starts from [`RetrievalBudget::interactive_default`],
/// [`RoutePlan::standard`], [`RoutePolicy::exhaustive`],
/// [`RouteExplain::Summary`], and no clock; the `with_*` methods replace one
/// input each.
pub struct RouteRequest<'a, Scope = (), Filter = (), Context = ()> {
    /// Query to route.
    pub query: &'a PortolanQuery<Scope, Filter>,
    /// Host context passed to every source and to the verifier.
    pub context: &'a RetrievalContext<Context>,
    /// Budget for the pass.
    ///
    /// [`RetrievalBudget::max_time_us`] covers the whole pass and is enforced
    /// only when [`Self::clock`] is set. The router also enforces
    /// [`RetrievalBudget::max_candidates_per_source`]. The other limits are
    /// passed to sources to enforce.
    pub budget: RetrievalBudget,
    /// Stage order.
    pub plan: RoutePlan,
    /// Early-stop and reconciliation policy.
    pub policy: RoutePolicy,
    /// How much per-hit detail to record.
    pub explain: RouteExplain,
    /// Clock used to time the pass and enforce its time budget.
    ///
    /// Without a clock nothing is timed, the time budget is not enforced,
    /// and every elapsed time in the report is `None`.
    pub clock: Option<&'a dyn Clock>,
}

impl<'a, Scope, Filter, Context> RouteRequest<'a, Scope, Filter, Context> {
    /// Create a request with default budget, plan, policy, and detail.
    pub const fn new(
        query: &'a PortolanQuery<Scope, Filter>,
        context: &'a RetrievalContext<Context>,
    ) -> Self {
        Self {
            query,
            context,
            budget: RetrievalBudget::interactive_default(),
            plan: RoutePlan::standard(),
            policy: RoutePolicy::exhaustive(),
            explain: RouteExplain::Summary,
            clock: None,
        }
    }

    /// Replace the budget.
    #[must_use]
    pub const fn with_budget(mut self, budget: RetrievalBudget) -> Self {
        self.budget = budget;
        self
    }

    /// Replace the stage plan.
    #[must_use]
    pub const fn with_plan(mut self, plan: RoutePlan) -> Self {
        self.plan = plan;
        self
    }

    /// Replace the early-stop and reconciliation policy.
    #[must_use]
    pub const fn with_policy(mut self, policy: RoutePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Replace how much per-hit detail the report records.
    #[must_use]
    pub const fn with_explain(mut self, explain: RouteExplain) -> Self {
        self.explain = explain;
        self
    }

    /// Time the pass with `clock` and enforce its time budget.
    #[must_use]
    pub const fn with_clock(mut self, clock: &'a dyn Clock) -> Self {
        self.clock = Some(clock);
        self
    }
}

impl<Scope, Filter, Context> fmt::Debug for RouteRequest<'_, Scope, Filter, Context>
where
    PortolanQuery<Scope, Filter>: fmt::Debug,
    RetrievalContext<Context>: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RouteRequest")
            .field("query", self.query)
            .field("context", self.context)
            .field("budget", &self.budget)
            .field("plan", &self.plan)
            .field("policy", &self.policy)
            .field("explain", &self.explain)
            .field("clock", &self.clock.map(|_| "dyn Clock"))
            .finish()
    }
}

impl<Scope, Filter, Context> Clone for RouteRequest<'_, Scope, Filter, Context> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Scope, Filter, Context> Copy for RouteRequest<'_, Scope, Filter, Context> {}

/// One retained hit together with the source that produced it.
#[derive(Clone, Debug, PartialEq)]
pub struct RoutedHit<SourceId, S: SubjectRef, A = StandardAffordance, E = ()> {
    /// Id of the source that produced the hit.
    pub source: SourceId,
    /// Position of that source in the routed source slice.
    pub source_index: SourceIndex,
    /// Stage in which the source ran.
    pub stage: RouteStage,
    /// The hit as the source produced it, after verification.
    pub hit: PortolanHit<S, A, E>,
}

/// What happened to the candidates offered during part of a routed pass.
///
/// Every offered candidate is counted exactly once in one of the other
/// fields, so `offered == admitted + invalidated + over_budget + rejected +
/// suppressed + replacing`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct HitCounts {
    /// Candidates the source pushed.
    pub offered: u32,
    /// Candidates retained under a subject that was not retained before.
    pub admitted: u32,
    /// Candidates the source itself invalidated by reporting
    /// [`SourceDiagnostic::BackendFailed`] with `partial: false` after
    /// offering them. They never reach verification or reconciliation.
    pub invalidated: u32,
    /// Candidates dropped because the source had already offered
    /// [`RetrievalBudget::max_candidates_per_source`] eligible candidates.
    pub over_budget: u32,
    /// Candidates the verifier rejected.
    pub rejected: u32,
    /// Candidates dropped because their subject was already retained.
    pub suppressed: u32,
    /// Candidates that replaced an earlier retained hit for the same subject.
    pub replacing: u32,
}

impl HitCounts {
    fn accumulate(&mut self, other: Self) {
        add(&mut self.offered, other.offered);
        add(&mut self.admitted, other.admitted);
        add(&mut self.invalidated, other.invalidated);
        add(&mut self.over_budget, other.over_budget);
        add(&mut self.rejected, other.rejected);
        add(&mut self.suppressed, other.suppressed);
        add(&mut self.replacing, other.replacing);
    }
}

fn add(counter: &mut u32, amount: u32) {
    *counter = counter
        .checked_add(amount)
        .expect("route hit counter overflow");
}

/// Whether and why one source ran during a routed pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceStatus {
    /// The source ran.
    Visited,
    /// The plan does not include the source's stage, so the source did not run.
    StageNotInPlan,
    /// Routing stopped before the source ran. [`RouteReport::stop`] says
    /// why.
    NotReached,
}

/// Report for one source passed to [`RetrievalRouter::route`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRecord<SourceId> {
    /// Host-defined source identifier.
    pub id: SourceId,
    /// Stage the source was registered in.
    pub stage: RouteStage,
    /// Whether and why the source ran.
    pub status: SourceStatus,
    /// What happened to the candidates the source offered.
    pub counts: HitCounts,
    /// Diagnostics the source reported, in the order it reported them.
    pub diagnostics: Vec<SourceDiagnostic>,
    /// Time budget the source received, in microseconds: the time remaining
    /// in the pass when it started.
    ///
    /// `None` when the request had no clock or the source did not run.
    pub time_given_us: Option<u64>,
    /// Time the source spent in `retrieve_into`, in microseconds.
    ///
    /// Verification and reconciliation of its offers are not included; they
    /// count toward [`RouteReport::elapsed_us`]. A value above
    /// [`Self::time_given_us`] means the source overran its deadline. `None`
    /// when the request had no clock or the source did not run.
    pub elapsed_us: Option<u64>,
}

/// Report for one stage the router entered.
///
/// A stage is entered when at least one source registered in it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StageRecord {
    /// Stage that ran.
    pub stage: RouteStage,
    /// Number of sources that ran in this stage.
    pub sources_visited: u32,
    /// What happened to the candidates offered during this stage.
    pub counts: HitCounts,
}

/// Reason routing stopped before exhausting the plan.
///
/// Hit limits are checked after each entered stage and count admitted hits
/// only. The time budget is checked before each source runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StopReason {
    /// A stage admitted at least [`RoutePolicy::stop_after_stage_hits`] hits.
    StageHitLimit {
        /// Stage that reached the limit.
        stage: RouteStage,
        /// Hits that stage admitted.
        admitted: u32,
    },
    /// The pass admitted at least [`RoutePolicy::stop_after_total_hits`] hits.
    TotalHitLimit {
        /// Stage after which the limit was reached.
        stage: RouteStage,
        /// Hits admitted so far.
        admitted: u32,
    },
    /// The pass used up [`RetrievalBudget::max_time_us`] before the next
    /// source could run.
    TimeBudget {
        /// Stage of the first source that did not run.
        stage: RouteStage,
        /// Microseconds the pass had used.
        elapsed_us: u64,
    },
}

/// What happened to one candidate that was not admitted under a new subject.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DecisionKind {
    /// The source reported [`SourceDiagnostic::BackendFailed`] with
    /// `partial: false` after offering the candidate, so the candidate never
    /// reached verification or reconciliation.
    Invalidated,
    /// The source had already offered
    /// [`RetrievalBudget::max_candidates_per_source`] eligible candidates, so
    /// the router dropped this one.
    OverBudget,
    /// The verifier rejected the candidate.
    Rejected,
    /// The candidate's subject was already retained from the source `kept`.
    Suppressed {
        /// Source whose hit was kept.
        kept: SourceIndex,
    },
    /// The candidate replaced the hit previously retained from the source
    /// `displaced`.
    Replacing {
        /// Source whose hit was replaced.
        displaced: SourceIndex,
    },
}

/// One recorded routing decision, present when the request asked for
/// [`RouteExplain::Decisions`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HitDecision<S> {
    /// Source that offered the candidate.
    pub source: SourceIndex,
    /// Subject of the candidate.
    pub subject: S,
    /// What happened to the candidate.
    pub kind: DecisionKind,
}

/// Structured explanation of one routed pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteReport<SourceId, S> {
    /// Stage plan the pass used.
    pub plan: RoutePlan,
    /// Policy the pass used.
    pub policy: RoutePolicy,
    /// Budget of the pass. With a clock, each source received it with
    /// [`RetrievalBudget::max_time_us`] replaced by
    /// [`SourceRecord::time_given_us`].
    pub budget: RetrievalBudget,
    /// Time the whole pass took, in microseconds. `None` without a clock.
    pub elapsed_us: Option<u64>,
    /// One record per source passed in, in the caller's order:
    /// `sources[i]` describes the source at position `i`.
    pub sources: Vec<SourceRecord<SourceId>>,
    /// One record per entered stage, in execution order.
    pub stages: Vec<StageRecord>,
    /// What happened to every candidate offered during the pass.
    pub totals: HitCounts,
    /// Why routing stopped before exhausting the plan, if it did.
    pub stop: Option<StopReason>,
    /// Per-candidate decisions, in the order they were made.
    ///
    /// Empty unless the request asked for [`RouteExplain::Decisions`].
    pub decisions: Vec<HitDecision<S>>,
}

/// Retained hits and the report for one routed pass.
///
/// `hits` are in admission order: plan stage order, then source order within
/// a stage, then the order each source pushed them. Under
/// [`ReconciliationPolicy::KeepBestByScore`] a replacing hit takes the slot of
/// the hit it replaced. Hits are not ranked, and scores from different sources
/// are not normalized, so they are not comparable across sources.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteOutcome<SourceId, S: SubjectRef, A = StandardAffordance, E = ()> {
    /// Retained hits in admission order.
    pub hits: Vec<RoutedHit<SourceId, S, A, E>>,
    /// Explanation of the pass.
    pub report: RouteReport<SourceId, S>,
}

/// Router that executes staged retrieval sources in order.
///
/// [`Self::route`] is the single entry point for multi-source routed
/// retrieval.
#[derive(Clone, Copy, Debug, Default)]
pub struct RetrievalRouter;

impl RetrievalRouter {
    /// Create a new retrieval router.
    pub const fn new() -> Self {
        Self
    }

    /// Run one routed retrieval pass.
    ///
    /// For each stage in `request.plan`, every source registered in that
    /// stage runs in slice order. A source's candidates are held until its
    /// `retrieve_into` returns. If the source reports
    /// [`SourceDiagnostic::BackendFailed`] with `partial: false`, the
    /// candidates it offered before that diagnostic are invalidated: they are
    /// counted in [`HitCounts::invalidated`] and never verified, reconciled,
    /// or counted toward stop limits. Candidates offered after the failure
    /// remain eligible. At most
    /// [`RetrievalBudget::max_candidates_per_source`] eligible candidates are
    /// kept per source, the first ones offered; the rest are counted in
    /// [`HitCounts::over_budget`]. The remaining candidates are then verified
    /// with `verifier` and reconciled under `request.policy`, in the order
    /// the source offered them. After each entered stage the hit limits of
    /// `request.policy` are checked.
    ///
    /// With a clock in `request.clock`, the pass and each source are timed.
    /// Before each source runs, the router stops with
    /// [`StopReason::TimeBudget`] if the pass has used
    /// [`RetrievalBudget::max_time_us`]; otherwise the source receives the
    /// budget with `max_time_us` set to the time remaining. A running source
    /// cannot be interrupted.
    ///
    /// Pass [`NoopHitVerifier`] when no host-truth check is needed.
    pub fn route<SourceId, S, Scope, Filter, Context, A, E, Verifier>(
        &self,
        request: &RouteRequest<'_, Scope, Filter, Context>,
        sources: &[RouteSource<'_, SourceId, S, Scope, Filter, Context, A, E>],
        verifier: &Verifier,
    ) -> RouteOutcome<SourceId, S, A, E>
    where
        SourceId: Clone,
        S: SubjectRef,
        Verifier: HitVerifier<S, Context, A, E>,
    {
        let mut records: Vec<SourceRecord<SourceId>> = sources
            .iter()
            .map(|source| SourceRecord {
                id: source.id.clone(),
                stage: source.stage,
                status: if request.plan.includes(source.stage) {
                    SourceStatus::NotReached
                } else {
                    SourceStatus::StageNotInPlan
                },
                counts: HitCounts::default(),
                diagnostics: Vec::new(),
                time_given_us: None,
                elapsed_us: None,
            })
            .collect();
        let started_us = request.clock.map(Clock::now_us);
        let candidate_limit =
            usize::try_from(request.budget.max_candidates_per_source).unwrap_or(usize::MAX);
        let mut hits = Vec::new();
        let mut stages = Vec::new();
        let mut totals = HitCounts::default();
        let mut decisions = Vec::new();
        let mut stop = None;
        // One buffer, reused by every source, holds a source's offers until
        // its retrieval returns.
        let mut staged = Vec::new();

        for &stage in request.plan.stages() {
            let mut stage_counts = HitCounts::default();
            let mut sources_visited = 0_u32;

            for (position, source) in sources.iter().enumerate() {
                if source.stage != stage {
                    continue;
                }

                // Read the clock once: it decides whether the source may
                // start and is the source's start time.
                let timing = match (request.clock, started_us) {
                    (Some(clock), Some(started_us)) => {
                        let now_us = clock.now_us();
                        let used_us = now_us.saturating_sub(started_us);
                        if used_us >= request.budget.max_time_us {
                            stop = Some(StopReason::TimeBudget {
                                stage,
                                elapsed_us: used_us,
                            });
                            break;
                        }
                        Some((clock, now_us, request.budget.max_time_us - used_us))
                    }
                    _ => None,
                };
                let budget = match timing {
                    Some((_, _, remaining_us)) => RetrievalBudget {
                        max_time_us: remaining_us,
                        ..request.budget
                    },
                    None => request.budget,
                };

                let record = &mut records[position];
                record.status = SourceStatus::Visited;
                let source_index = SourceIndex::new(position);
                let mut counts = HitCounts::default();

                let mut staging = StagingSink {
                    staged: &mut staged,
                    diagnostics: &mut record.diagnostics,
                    decisions: decision_log(request.explain, &mut decisions),
                    source_index,
                    candidate_limit,
                    counts: &mut counts,
                };
                source
                    .source
                    .retrieve_into(request.query, request.context, budget, &mut staging);
                if let Some((clock, source_started_us, remaining_us)) = timing {
                    record.time_given_us = Some(remaining_us);
                    record.elapsed_us = Some(clock.now_us().saturating_sub(source_started_us));
                }

                let mut admission = Admission {
                    hits: &mut hits,
                    decisions: decision_log(request.explain, &mut decisions),
                    source_id: &source.id,
                    source_index,
                    stage,
                    context: request.context,
                    verifier,
                    reconciliation: request.policy.reconciliation_policy,
                    counts: &mut counts,
                };
                for hit in staged.drain(..) {
                    admission.offer(hit);
                }

                record.counts = counts;
                stage_counts.accumulate(counts);
                add(&mut sources_visited, 1);
            }

            if sources_visited > 0 {
                totals.accumulate(stage_counts);
                stages.push(StageRecord {
                    stage,
                    sources_visited,
                    counts: stage_counts,
                });
            }
            if stop.is_some() {
                // The time budget ran out inside this stage.
                break;
            }
            if sources_visited == 0 {
                continue;
            }

            stop = stop_reason(
                request.policy,
                stage,
                stage_counts.admitted,
                totals.admitted,
            );
            if stop.is_some() {
                break;
            }
        }

        RouteOutcome {
            hits,
            report: RouteReport {
                plan: request.plan,
                policy: request.policy,
                budget: request.budget,
                elapsed_us: match (request.clock, started_us) {
                    (Some(clock), Some(started_us)) => {
                        Some(clock.now_us().saturating_sub(started_us))
                    }
                    _ => None,
                },
                sources: records,
                stages,
                totals,
                stop,
                decisions,
            },
        }
    }
}

fn stop_reason(
    policy: RoutePolicy,
    stage: RouteStage,
    stage_admitted: u32,
    total_admitted: u32,
) -> Option<StopReason> {
    if let Some(limit) = policy.stop_after_stage_hits
        && stage_admitted >= limit
    {
        return Some(StopReason::StageHitLimit {
            stage,
            admitted: stage_admitted,
        });
    }

    if let Some(limit) = policy.stop_after_total_hits
        && total_admitted >= limit
    {
        return Some(StopReason::TotalHitLimit {
            stage,
            admitted: total_admitted,
        });
    }

    None
}

fn decision_log<S>(
    explain: RouteExplain,
    decisions: &mut Vec<HitDecision<S>>,
) -> Option<&mut Vec<HitDecision<S>>> {
    match explain {
        RouteExplain::Summary => None,
        RouteExplain::Decisions => Some(decisions),
    }
}

/// Sink handed to one source during a routed pass.
///
/// It holds the source's offers until the source returns, so that a
/// [`SourceDiagnostic::BackendFailed`] with `partial: false` can invalidate
/// the offers before it without any of them having been verified or
/// admitted.
struct StagingSink<'a, S: SubjectRef, A, E> {
    staged: &'a mut Vec<PortolanHit<S, A, E>>,
    diagnostics: &'a mut Vec<SourceDiagnostic>,
    decisions: Option<&'a mut Vec<HitDecision<S>>>,
    source_index: SourceIndex,
    /// Most eligible offers kept from this source.
    candidate_limit: usize,
    counts: &'a mut HitCounts,
}

impl<S: SubjectRef, A, E> StagingSink<'_, S, A, E> {
    fn decide(&mut self, subject: S, kind: DecisionKind) {
        if let Some(decisions) = &mut self.decisions {
            decisions.push(HitDecision {
                source: self.source_index,
                subject,
                kind,
            });
        }
    }
}

impl<S: SubjectRef, A, E> CandidateSink<S, A, E> for StagingSink<'_, S, A, E> {
    fn push(&mut self, hit: PortolanHit<S, A, E>) {
        add(&mut self.counts.offered, 1);
        if self.staged.len() >= self.candidate_limit {
            add(&mut self.counts.over_budget, 1);
            self.decide(hit.subject, DecisionKind::OverBudget);
            return;
        }
        self.staged.push(hit);
    }

    fn diagnose(&mut self, diagnostic: SourceDiagnostic) {
        if let SourceDiagnostic::BackendFailed { partial: false, .. } = diagnostic {
            // Freeing the staged offers also frees their places under the
            // candidate limit, so a source that recovers can still offer up
            // to the limit.
            for hit in self.staged.drain(..) {
                add(&mut self.counts.invalidated, 1);
                if let Some(decisions) = &mut self.decisions {
                    decisions.push(HitDecision {
                        source: self.source_index,
                        subject: hit.subject,
                        kind: DecisionKind::Invalidated,
                    });
                }
            }
        }
        self.diagnostics.push(diagnostic);
    }
}

/// Verifies and reconciles one source's valid offers against the hits
/// retained so far, and attributes counts and decisions to that source.
struct Admission<'a, SourceId, S: SubjectRef, Context, A, E, Verifier> {
    hits: &'a mut Vec<RoutedHit<SourceId, S, A, E>>,
    decisions: Option<&'a mut Vec<HitDecision<S>>>,
    source_id: &'a SourceId,
    source_index: SourceIndex,
    stage: RouteStage,
    context: &'a RetrievalContext<Context>,
    verifier: &'a Verifier,
    reconciliation: ReconciliationPolicy,
    counts: &'a mut HitCounts,
}

impl<SourceId, S: SubjectRef, Context, A, E, Verifier>
    Admission<'_, SourceId, S, Context, A, E, Verifier>
where
    SourceId: Clone,
    Verifier: HitVerifier<S, Context, A, E>,
{
    /// Position of the retained hit for `subject`.
    ///
    /// Under the subject-reconciling policies each subject is retained at most
    /// once, so the first match is the only one.
    fn retained_index(&self, subject: &S) -> Option<usize> {
        self.hits
            .iter()
            .position(|routed| &routed.hit.subject == subject)
    }

    fn routed(&self, hit: PortolanHit<S, A, E>) -> RoutedHit<SourceId, S, A, E> {
        RoutedHit {
            source: self.source_id.clone(),
            source_index: self.source_index,
            stage: self.stage,
            hit,
        }
    }

    fn decide(&mut self, subject: &S, kind: DecisionKind) {
        if let Some(decisions) = &mut self.decisions {
            decisions.push(HitDecision {
                source: self.source_index,
                subject: subject.clone(),
                kind,
            });
        }
    }

    /// Verify and reconcile one valid offer. The offer was already counted
    /// as offered while it was staged.
    fn offer(&mut self, mut hit: PortolanHit<S, A, E>) {
        if self.verifier.verify_hit(&mut hit, self.context) == VerificationOutcome::Reject {
            add(&mut self.counts.rejected, 1);
            self.decide(&hit.subject, DecisionKind::Rejected);
            return;
        }

        let existing = match self.reconciliation {
            ReconciliationPolicy::RetainAll => None,
            ReconciliationPolicy::KeepFirstBySubject | ReconciliationPolicy::KeepBestByScore => {
                self.retained_index(&hit.subject)
            }
        };
        let Some(index) = existing else {
            let routed = self.routed(hit);
            self.hits.push(routed);
            add(&mut self.counts.admitted, 1);
            return;
        };

        let retained = &self.hits[index];
        let previous = retained.source_index;
        let replaces = self.reconciliation == ReconciliationPolicy::KeepBestByScore
            && hit.score > retained.hit.score;
        if replaces {
            self.decide(
                &hit.subject,
                DecisionKind::Replacing {
                    displaced: previous,
                },
            );
            self.hits[index] = self.routed(hit);
            add(&mut self.counts.replacing, 1);
        } else {
            self.decide(&hit.subject, DecisionKind::Suppressed { kept: previous });
            add(&mut self.counts.suppressed, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DecisionKind, HitCounts, HitDecision, HitVerifier, HitVerifierExt, InvalidRoutePlan,
        NoopHitVerifier, ReconciliationPolicy, RetrievalRouter, RouteExplain, RoutePlan,
        RoutePolicy, RouteRequest, RouteSource, RouteStage, SourceIndex, SourceStatus, StopReason,
        VerificationOutcome, subject_verifier,
    };
    use alloc::vec::Vec;
    use core::cell::{Cell, RefCell};
    use portolan_core::{
        Clock, PortolanHit, RetrievalBudget, RetrievalContext, RetrievalOrigin, Score,
    };
    use portolan_query::PortolanQuery;
    use portolan_source::{BudgetLimit, CandidateSink, RetrievalSource, SourceDiagnostic};

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    struct DemoSubject(&'static str);

    #[test]
    fn subject_verifier_rejects_missing_subjects() {
        let verifier = subject_verifier(|subject: &DemoSubject, _context: &RetrievalContext| {
            subject.0 == "ok"
        });
        let mut hit = PortolanHit::<DemoSubject>::new(
            DemoSubject("stale"),
            Score::new(1.0),
            RetrievalOrigin::ContextCache,
        );

        assert_eq!(
            verifier.verify_hit(&mut hit, &RetrievalContext::default()),
            VerificationOutcome::Reject
        );
    }

    #[test]
    fn and_verifier_short_circuits_on_reject() {
        let verifier = subject_verifier(|subject: &DemoSubject, _context: &RetrievalContext| {
            subject.0 == "ok"
        })
        .and(
            |hit: &mut PortolanHit<DemoSubject>, _context: &RetrievalContext| {
                hit.score = Score::new(2.0);
                VerificationOutcome::Retain
            },
        );
        let mut hit = PortolanHit::new(
            DemoSubject("stale"),
            Score::new(1.0),
            RetrievalOrigin::ContextCache,
        );

        assert_eq!(
            verifier.verify_hit(&mut hit, &RetrievalContext::default()),
            VerificationOutcome::Reject
        );
        assert_eq!(hit.score, Score::new(1.0));
    }

    /// Source that pushes a fixed list of `(subject, score)` hits and then a
    /// fixed list of diagnostics.
    struct ListSource {
        hits: &'static [(&'static str, f32)],
        diagnostics: &'static [SourceDiagnostic],
    }

    impl ListSource {
        const fn hits(hits: &'static [(&'static str, f32)]) -> Self {
            Self {
                hits,
                diagnostics: &[],
            }
        }
    }

    impl RetrievalSource<DemoSubject> for ListSource {
        fn retrieve_into(
            &self,
            _query: &PortolanQuery,
            _context: &RetrievalContext,
            _budget: RetrievalBudget,
            out: &mut dyn CandidateSink<DemoSubject>,
        ) {
            for &(subject, score) in self.hits {
                out.push(PortolanHit::new(
                    DemoSubject(subject),
                    Score::new(score),
                    RetrievalOrigin::ContextCache,
                ));
            }
            for &diagnostic in self.diagnostics {
                out.diagnose(diagnostic);
            }
        }
    }

    fn assert_balanced(counts: HitCounts, what: &str) {
        assert_eq!(
            counts.offered,
            counts.admitted
                + counts.invalidated
                + counts.over_budget
                + counts.rejected
                + counts.suppressed
                + counts.replacing,
            "{what}: every offered candidate is counted exactly once in {counts:?}"
        );
    }

    #[test]
    fn report_accounts_for_every_candidate_by_source_and_stage() {
        let index = ListSource::hits(&[("camera", 1.0), ("light", 0.5), ("stale", 0.9)]);
        let recent = ListSource::hits(&[("camera", 2.0), ("light", 0.1), ("mesh", 0.3)]);
        let remote = ListSource::hits(&[("camera", 9.0)]);
        let sources = [
            RouteSource::new("index", RouteStage::Materialized, &index),
            RouteSource::new("recent", RouteStage::Contextual, &recent),
            RouteSource::new("remote", RouteStage::Virtual, &remote),
        ];
        let plan = RoutePlan::from_stages(&[RouteStage::Materialized, RouteStage::Contextual])
            .expect("distinct stages form a plan");
        let policy = RoutePolicy {
            reconciliation_policy: ReconciliationPolicy::KeepBestByScore,
            ..RoutePolicy::exhaustive()
        };
        let query = PortolanQuery::text("c");
        let context = RetrievalContext::default();
        let request = RouteRequest::new(&query, &context)
            .with_plan(plan)
            .with_policy(policy)
            .with_explain(RouteExplain::Decisions);
        let verifier = subject_verifier(|subject: &DemoSubject, _context: &RetrievalContext| {
            subject.0 != "stale"
        });

        let outcome = RetrievalRouter::new().route(&request, &sources, &verifier);
        let report = &outcome.report;

        let retained: Vec<_> = outcome
            .hits
            .iter()
            .map(|routed| (routed.source, routed.hit.subject.0))
            .collect();
        assert_eq!(
            retained,
            [("recent", "camera"), ("index", "light"), ("recent", "mesh")],
            "camera is replaced in place by the higher-scoring recent hit"
        );
        assert_eq!(outcome.hits[0].source_index, SourceIndex::new(1));
        assert_eq!(outcome.hits[0].stage, RouteStage::Contextual);

        let statuses: Vec<_> = report.sources.iter().map(|record| record.status).collect();
        assert_eq!(
            statuses,
            [
                SourceStatus::Visited,
                SourceStatus::Visited,
                SourceStatus::StageNotInPlan
            ]
        );
        assert_eq!(
            report.sources[0].counts,
            HitCounts {
                offered: 3,
                admitted: 2,
                invalidated: 0,
                over_budget: 0,
                rejected: 1,
                suppressed: 0,
                replacing: 0,
            }
        );
        assert_eq!(
            report.sources[1].counts,
            HitCounts {
                offered: 3,
                admitted: 1,
                invalidated: 0,
                over_budget: 0,
                rejected: 0,
                suppressed: 1,
                replacing: 1,
            }
        );
        assert_eq!(report.sources[2].counts, HitCounts::default());

        for record in &report.sources {
            assert_balanced(record.counts, record.id);
        }
        for stage in &report.stages {
            assert_balanced(stage.counts, "stage");
        }
        assert_balanced(report.totals, "totals");
        assert_eq!(
            report.stages.len(),
            2,
            "only the planned stages are entered"
        );
        assert_eq!(report.totals.admitted, 3);
        assert_eq!(report.stop, None);

        assert_eq!(
            report.decisions,
            [
                HitDecision {
                    source: SourceIndex::new(0),
                    subject: DemoSubject("stale"),
                    kind: DecisionKind::Rejected,
                },
                HitDecision {
                    source: SourceIndex::new(1),
                    subject: DemoSubject("camera"),
                    kind: DecisionKind::Replacing {
                        displaced: SourceIndex::new(0),
                    },
                },
                HitDecision {
                    source: SourceIndex::new(1),
                    subject: DemoSubject("light"),
                    kind: DecisionKind::Suppressed {
                        kept: SourceIndex::new(0),
                    },
                },
            ]
        );
    }

    #[test]
    fn summary_requests_record_no_decisions() {
        let index = ListSource::hits(&[("camera", 1.0)]);
        let recent = ListSource::hits(&[("camera", 1.0)]);
        let sources = [
            RouteSource::new("index", RouteStage::Materialized, &index),
            RouteSource::new("recent", RouteStage::Contextual, &recent),
        ];
        let query = PortolanQuery::text("c");
        let context = RetrievalContext::default();
        let request = RouteRequest::new(&query, &context).with_policy(RoutePolicy {
            reconciliation_policy: ReconciliationPolicy::KeepFirstBySubject,
            ..RoutePolicy::exhaustive()
        });

        let outcome = RetrievalRouter::new().route(&request, &sources, &NoopHitVerifier);

        assert_eq!(outcome.report.totals.suppressed, 1);
        assert!(outcome.report.decisions.is_empty());
    }

    #[test]
    fn stop_policy_marks_later_sources_stopped_before_their_stage() {
        let index = ListSource::hits(&[("camera", 1.0), ("light", 0.5)]);
        let recent = ListSource::hits(&[("mesh", 0.3)]);
        let sources = [
            RouteSource::new("index", RouteStage::Materialized, &index),
            RouteSource::new("recent", RouteStage::Contextual, &recent),
        ];
        let query = PortolanQuery::text("c");
        let context = RetrievalContext::default();
        let request = RouteRequest::new(&query, &context).with_policy(RoutePolicy {
            stop_after_stage_hits: Some(2),
            ..RoutePolicy::exhaustive()
        });

        let outcome = RetrievalRouter::new().route(&request, &sources, &NoopHitVerifier);

        assert_eq!(
            outcome.report.stop,
            Some(StopReason::StageHitLimit {
                stage: RouteStage::Materialized,
                admitted: 2,
            })
        );
        assert_eq!(outcome.report.sources[1].status, SourceStatus::NotReached);
        assert_eq!(outcome.report.stages.len(), 1);
    }

    #[test]
    fn source_diagnostics_land_on_the_reporting_source() {
        let index = ListSource {
            hits: &[],
            diagnostics: &[SourceDiagnostic::FilterDeclined],
        };
        let visible = ListSource {
            hits: &[("camera", 1.0)],
            diagnostics: &[SourceDiagnostic::BudgetExhausted {
                limit: BudgetLimit::VirtualExpansions,
            }],
        };
        let sources = [
            RouteSource::new("index", RouteStage::Materialized, &index),
            RouteSource::new("visible", RouteStage::Virtual, &visible),
        ];
        let query = PortolanQuery::text("c");
        let context = RetrievalContext::default();

        let outcome = RetrievalRouter::new().route(
            &RouteRequest::new(&query, &context),
            &sources,
            &NoopHitVerifier,
        );

        assert_eq!(
            outcome.report.sources[0].diagnostics,
            [SourceDiagnostic::FilterDeclined]
        );
        assert_eq!(
            outcome.report.sources[1].diagnostics,
            [SourceDiagnostic::BudgetExhausted {
                limit: BudgetLimit::VirtualExpansions,
            }]
        );
    }

    /// One thing a [`ScriptSource`] does, in order.
    #[derive(Clone, Copy)]
    enum Step {
        Offer(&'static str, f32),
        Fail { partial: bool },
    }

    /// Source that replays a fixed script of offers and backend failures.
    struct ScriptSource(&'static [Step]);

    impl RetrievalSource<DemoSubject> for ScriptSource {
        fn retrieve_into(
            &self,
            _query: &PortolanQuery,
            _context: &RetrievalContext,
            _budget: RetrievalBudget,
            out: &mut dyn CandidateSink<DemoSubject>,
        ) {
            for &step in self.0 {
                match step {
                    Step::Offer(subject, score) => out.push(PortolanHit::new(
                        DemoSubject(subject),
                        Score::new(score),
                        RetrievalOrigin::ContextCache,
                    )),
                    Step::Fail { partial } => out.diagnose(SourceDiagnostic::BackendFailed {
                        reason: "backend unavailable",
                        partial,
                    }),
                }
            }
        }
    }

    const RELIABLE: ScriptSource = ScriptSource(&[Step::Offer("a", 0.4)]);
    const FAILING: ScriptSource = ScriptSource(&[
        Step::Offer("a", 0.9),
        Step::Offer("b", 0.8),
        Step::Fail { partial: false },
    ]);
    const PARTIAL: ScriptSource = ScriptSource(&[
        Step::Offer("a", 0.9),
        Step::Offer("b", 0.8),
        Step::Fail { partial: true },
    ]);
    const FALLBACK: ScriptSource = ScriptSource(&[Step::Offer("b", 0.6)]);

    /// What a routed pass kept and what the verifier was shown, for comparing
    /// passes that differ only in [`RouteExplain`].
    struct Observed {
        winners: Vec<(&'static str, &'static str, f32)>,
        verified: Vec<(&'static str, f32)>,
        report: super::RouteReport<&'static str, DemoSubject>,
    }

    fn route_observed(
        sources: &[RouteSource<'_, &'static str, DemoSubject>],
        stop_after_total_hits: Option<u32>,
        explain: RouteExplain,
    ) -> Observed {
        let verified = RefCell::new(Vec::new());
        let recording = |hit: &mut PortolanHit<DemoSubject>, _context: &RetrievalContext| {
            verified
                .borrow_mut()
                .push((hit.subject.0, hit.score.as_f32()));
            VerificationOutcome::Retain
        };
        let query = PortolanQuery::text("q");
        let context = RetrievalContext::default();
        let request = RouteRequest::new(&query, &context)
            .with_policy(RoutePolicy {
                stop_after_total_hits,
                reconciliation_policy: ReconciliationPolicy::KeepBestByScore,
                ..RoutePolicy::exhaustive()
            })
            .with_explain(explain);

        let outcome = RetrievalRouter::new().route(&request, sources, &recording);

        for record in &outcome.report.sources {
            assert_balanced(record.counts, record.id);
        }
        for stage in &outcome.report.stages {
            assert_balanced(stage.counts, "stage");
        }
        assert_balanced(outcome.report.totals, "totals");
        Observed {
            winners: outcome
                .hits
                .iter()
                .map(|routed| {
                    (
                        routed.source,
                        routed.hit.subject.0,
                        routed.hit.score.as_f32(),
                    )
                })
                .collect(),
            verified: verified.into_inner(),
            report: outcome.report,
        }
    }

    /// Route under both explain levels and check they agree on everything but
    /// the decision list.
    fn route_both(
        sources: &[RouteSource<'_, &'static str, DemoSubject>],
        stop_after_total_hits: Option<u32>,
    ) -> Observed {
        let summary = route_observed(sources, stop_after_total_hits, RouteExplain::Summary);
        let detailed = route_observed(sources, stop_after_total_hits, RouteExplain::Decisions);
        assert!(summary.report.decisions.is_empty());
        assert_eq!(summary.winners, detailed.winners);
        assert_eq!(summary.verified, detailed.verified);
        assert_eq!(summary.report.sources, detailed.report.sources);
        assert_eq!(summary.report.stages, detailed.report.stages);
        assert_eq!(summary.report.totals, detailed.report.totals);
        assert_eq!(summary.report.stop, detailed.report.stop);
        detailed
    }

    fn invalidated_by_failing_source() -> [HitDecision<DemoSubject>; 2] {
        [
            HitDecision {
                source: SourceIndex::new(1),
                subject: DemoSubject("a"),
                kind: DecisionKind::Invalidated,
            },
            HitDecision {
                source: SourceIndex::new(1),
                subject: DemoSubject("b"),
                kind: DecisionKind::Invalidated,
            },
        ]
    }

    #[test]
    fn failed_source_offers_never_displace_reliable_hits_or_trip_stop_limits() {
        let sources = [
            RouteSource::new("reliable", RouteStage::Materialized, &RELIABLE),
            RouteSource::new("failing", RouteStage::Materialized, &FAILING),
            RouteSource::new("fallback", RouteStage::Contextual, &FALLBACK),
        ];

        let observed = route_both(&sources, Some(2));
        let report = &observed.report;

        assert_eq!(
            observed.winners,
            [("reliable", "a", 0.4), ("fallback", "b", 0.6)]
        );
        assert_eq!(
            observed.verified,
            [("a", 0.4), ("b", 0.6)],
            "invalidated offers never reach the verifier"
        );
        assert_eq!(
            report.stop,
            Some(StopReason::TotalHitLimit {
                stage: RouteStage::Contextual,
                admitted: 2,
            })
        );
        assert_eq!(
            report.sources[1].counts,
            HitCounts {
                offered: 2,
                invalidated: 2,
                ..HitCounts::default()
            }
        );
        assert_eq!(
            report.sources[1].diagnostics,
            [SourceDiagnostic::BackendFailed {
                reason: "backend unavailable",
                partial: false,
            }]
        );
        assert_eq!(report.sources[2].status, SourceStatus::Visited);
        assert_eq!(report.totals.invalidated, 2);
        assert_eq!(report.totals.rejected, 0);
        assert_eq!(report.decisions, invalidated_by_failing_source());
    }

    #[test]
    fn failed_source_offers_lose_to_fallbacks_without_a_stop_limit() {
        let sources = [
            RouteSource::new("reliable", RouteStage::Materialized, &RELIABLE),
            RouteSource::new("failing", RouteStage::Materialized, &FAILING),
            RouteSource::new("fallback", RouteStage::Contextual, &FALLBACK),
        ];

        let observed = route_both(&sources, None);

        assert_eq!(
            observed.winners,
            [("reliable", "a", 0.4), ("fallback", "b", 0.6)]
        );
        assert_eq!(observed.verified, [("a", 0.4), ("b", 0.6)]);
        assert_eq!(observed.report.stop, None);
        assert_eq!(observed.report.decisions, invalidated_by_failing_source());
    }

    #[test]
    fn partial_failures_leave_earlier_offers_eligible() {
        let sources = [
            RouteSource::new("reliable", RouteStage::Materialized, &RELIABLE),
            RouteSource::new("partial", RouteStage::Materialized, &PARTIAL),
            RouteSource::new("fallback", RouteStage::Contextual, &FALLBACK),
        ];

        let observed = route_both(&sources, Some(2));
        let report = &observed.report;

        assert_eq!(
            observed.winners,
            [("partial", "a", 0.9), ("partial", "b", 0.8)]
        );
        assert_eq!(observed.verified, [("a", 0.4), ("a", 0.9), ("b", 0.8)]);
        assert_eq!(
            report.stop,
            Some(StopReason::TotalHitLimit {
                stage: RouteStage::Materialized,
                admitted: 2,
            })
        );
        assert_eq!(report.sources[2].status, SourceStatus::NotReached);
        assert_eq!(report.totals.invalidated, 0);
        assert_eq!(
            report.sources[1].counts,
            HitCounts {
                offered: 2,
                admitted: 1,
                invalidated: 0,
                replacing: 1,
                ..HitCounts::default()
            }
        );
    }

    #[test]
    fn offers_after_a_failure_survive_when_the_source_recovers() {
        const RECOVERING: ScriptSource = ScriptSource(&[
            Step::Offer("a", 0.9),
            Step::Fail { partial: false },
            Step::Offer("b", 0.8),
            Step::Offer("c", 0.7),
        ]);
        let sources = [RouteSource::new(
            "recovering",
            RouteStage::Materialized,
            &RECOVERING,
        )];

        let observed = route_both(&sources, None);

        assert_eq!(
            observed.winners,
            [("recovering", "b", 0.8), ("recovering", "c", 0.7)]
        );
        assert_eq!(observed.verified, [("b", 0.8), ("c", 0.7)]);
        assert_eq!(
            observed.report.sources[0].counts,
            HitCounts {
                offered: 3,
                admitted: 2,
                invalidated: 1,
                ..HitCounts::default()
            }
        );
        assert_eq!(
            observed.report.decisions,
            [HitDecision {
                source: SourceIndex::new(0),
                subject: DemoSubject("a"),
                kind: DecisionKind::Invalidated,
            }]
        );
    }

    /// Clock that only moves when a test source advances it.
    struct ManualClock(Cell<u64>);

    impl Clock for ManualClock {
        fn now_us(&self) -> u64 {
            self.0.get()
        }
    }

    /// Source that takes a fixed time on a [`ManualClock`], records the time
    /// budget it was given, and offers one hit.
    struct TimedSource<'c> {
        clock: &'c ManualClock,
        subject: &'static str,
        takes_us: u64,
        given_us: Cell<Option<u64>>,
    }

    impl<'c> TimedSource<'c> {
        fn new(clock: &'c ManualClock, subject: &'static str, takes_us: u64) -> Self {
            Self {
                clock,
                subject,
                takes_us,
                given_us: Cell::new(None),
            }
        }
    }

    impl RetrievalSource<DemoSubject> for TimedSource<'_> {
        fn retrieve_into(
            &self,
            _query: &PortolanQuery,
            _context: &RetrievalContext,
            budget: RetrievalBudget,
            out: &mut dyn CandidateSink<DemoSubject>,
        ) {
            self.given_us.set(Some(budget.max_time_us));
            self.clock.0.set(self.clock.0.get() + self.takes_us);
            out.push(PortolanHit::new(
                DemoSubject(self.subject),
                Score::new(1.0),
                RetrievalOrigin::ContextCache,
            ));
        }
    }

    fn time_budget(max_time_us: u64) -> RetrievalBudget {
        RetrievalBudget {
            max_time_us,
            ..RetrievalBudget::interactive_default()
        }
    }

    #[test]
    fn timings_come_from_the_clock_and_sources_share_the_pass_budget() {
        let clock = ManualClock(Cell::new(1_000));
        let first = TimedSource::new(&clock, "first", 30);
        let second = TimedSource::new(&clock, "second", 20);
        let sources = [
            RouteSource::new("first", RouteStage::Materialized, &first),
            RouteSource::new("second", RouteStage::Contextual, &second),
        ];
        let query = PortolanQuery::text("q");
        let context = RetrievalContext::default();
        let request = RouteRequest::new(&query, &context)
            .with_budget(time_budget(100))
            .with_clock(&clock);

        let outcome = RetrievalRouter::new().route(&request, &sources, &NoopHitVerifier);
        let report = &outcome.report;

        assert_eq!(first.given_us.get(), Some(100));
        assert_eq!(second.given_us.get(), Some(70), "only the time remaining");
        assert_eq!(report.sources[0].time_given_us, Some(100));
        assert_eq!(report.sources[0].elapsed_us, Some(30));
        assert_eq!(report.sources[1].time_given_us, Some(70));
        assert_eq!(report.sources[1].elapsed_us, Some(20));
        assert_eq!(report.elapsed_us, Some(50));
        assert_eq!(
            report.budget.max_time_us, 100,
            "the report keeps the pass budget"
        );
        assert_eq!(report.stop, None);
        assert_eq!(outcome.hits.len(), 2);
    }

    #[test]
    fn running_out_of_time_mid_stage_stops_before_the_next_source() {
        let clock = ManualClock(Cell::new(0));
        let quick = TimedSource::new(&clock, "quick", 30);
        let slow = TimedSource::new(&clock, "slow", 30);
        let skipped = TimedSource::new(&clock, "skipped", 1);
        let later = TimedSource::new(&clock, "later", 1);
        let sources = [
            RouteSource::new("quick", RouteStage::Materialized, &quick),
            RouteSource::new("slow", RouteStage::Materialized, &slow),
            RouteSource::new("skipped", RouteStage::Materialized, &skipped),
            RouteSource::new("later", RouteStage::Contextual, &later),
        ];
        let query = PortolanQuery::text("q");
        let context = RetrievalContext::default();
        let request = RouteRequest::new(&query, &context)
            .with_budget(time_budget(50))
            .with_clock(&clock);

        let outcome = RetrievalRouter::new().route(&request, &sources, &NoopHitVerifier);
        let report = &outcome.report;

        assert_eq!(
            report.stop,
            Some(StopReason::TimeBudget {
                stage: RouteStage::Materialized,
                elapsed_us: 60,
            })
        );
        assert_eq!(
            report
                .sources
                .iter()
                .map(|record| record.status)
                .collect::<Vec<_>>(),
            [
                SourceStatus::Visited,
                SourceStatus::Visited,
                SourceStatus::NotReached,
                SourceStatus::NotReached,
            ]
        );
        assert_eq!(
            (
                report.sources[1].time_given_us,
                report.sources[1].elapsed_us
            ),
            (Some(20), Some(30)),
            "an overrunning source is recorded with its overrun"
        );
        assert_eq!(report.sources[2].elapsed_us, None);
        assert_eq!(skipped.given_us.get(), None, "the skipped source never ran");
        assert_eq!(report.stages.len(), 1);
        assert_eq!(report.stages[0].sources_visited, 2);
        assert_eq!(report.totals.admitted, 2);
        assert_eq!(outcome.hits.len(), 2, "hits from sources that ran are kept");
    }

    #[test]
    fn without_a_clock_nothing_is_timed_and_time_never_stops_routing() {
        let clock = ManualClock(Cell::new(0));
        let first = TimedSource::new(&clock, "first", 30);
        let second = TimedSource::new(&clock, "second", 30);
        let sources = [
            RouteSource::new("first", RouteStage::Materialized, &first),
            RouteSource::new("second", RouteStage::Contextual, &second),
        ];
        let query = PortolanQuery::text("q");
        let context = RetrievalContext::default();
        let request = RouteRequest::new(&query, &context).with_budget(time_budget(0));

        let outcome = RetrievalRouter::new().route(&request, &sources, &NoopHitVerifier);
        let report = &outcome.report;

        assert_eq!(report.stop, None);
        assert_eq!(report.elapsed_us, None);
        assert!(report.sources.iter().all(|record| {
            record.status == SourceStatus::Visited
                && record.elapsed_us.is_none()
                && record.time_given_us.is_none()
        }));
        assert_eq!(
            first.given_us.get(),
            Some(0),
            "the budget passes through unchanged"
        );
        assert_eq!(outcome.hits.len(), 2);
    }

    fn route_with_candidate_limit(
        sources: &[RouteSource<'_, &'static str, DemoSubject>],
        max_candidates_per_source: u32,
    ) -> (
        Vec<&'static str>,
        super::RouteReport<&'static str, DemoSubject>,
    ) {
        let query = PortolanQuery::text("q");
        let context = RetrievalContext::default();
        let request = |explain| {
            RouteRequest::new(&query, &context)
                .with_budget(RetrievalBudget {
                    max_candidates_per_source,
                    ..RetrievalBudget::interactive_default()
                })
                .with_explain(explain)
        };
        let summary = RetrievalRouter::new().route(
            &request(RouteExplain::Summary),
            sources,
            &NoopHitVerifier,
        );
        let detailed = RetrievalRouter::new().route(
            &request(RouteExplain::Decisions),
            sources,
            &NoopHitVerifier,
        );
        let winners = |outcome: &super::RouteOutcome<&'static str, DemoSubject>| {
            outcome
                .hits
                .iter()
                .map(|routed| routed.hit.subject.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(winners(&summary), winners(&detailed));
        assert_eq!(summary.report.sources, detailed.report.sources);
        assert_eq!(summary.report.totals, detailed.report.totals);
        for record in &detailed.report.sources {
            assert_balanced(record.counts, record.id);
        }
        assert_balanced(detailed.report.totals, "totals");
        (winners(&detailed), detailed.report)
    }

    #[test]
    fn offers_past_the_candidate_limit_are_dropped_and_counted() {
        const FLOODING: ScriptSource = ScriptSource(&[
            Step::Offer("first", 0.1),
            Step::Offer("second", 0.2),
            Step::Offer("third", 0.9),
        ]);
        let sources = [RouteSource::new(
            "flooding",
            RouteStage::Materialized,
            &FLOODING,
        )];

        let (winners, report) = route_with_candidate_limit(&sources, 2);

        assert_eq!(winners, ["first", "second"], "the first offers win");
        assert_eq!(
            report.sources[0].counts,
            HitCounts {
                offered: 3,
                admitted: 2,
                over_budget: 1,
                ..HitCounts::default()
            }
        );
        assert_eq!(
            report.decisions,
            [HitDecision {
                source: SourceIndex::new(0),
                subject: DemoSubject("third"),
                kind: DecisionKind::OverBudget,
            }]
        );
    }

    #[test]
    fn invalidated_offers_free_their_places_under_the_candidate_limit() {
        const RECOVERING: ScriptSource = ScriptSource(&[
            Step::Offer("lost.1", 0.9),
            Step::Offer("lost.2", 0.9),
            Step::Fail { partial: false },
            Step::Offer("kept.1", 0.5),
            Step::Offer("kept.2", 0.5),
            Step::Offer("dropped", 0.5),
        ]);
        let sources = [RouteSource::new(
            "recovering",
            RouteStage::Materialized,
            &RECOVERING,
        )];

        let (winners, report) = route_with_candidate_limit(&sources, 2);

        assert_eq!(winners, ["kept.1", "kept.2"]);
        assert_eq!(
            report.sources[0].counts,
            HitCounts {
                offered: 5,
                admitted: 2,
                invalidated: 2,
                over_budget: 1,
                ..HitCounts::default()
            }
        );
    }

    #[test]
    fn route_plans_reject_empty_and_repeated_stage_lists() {
        assert_eq!(RoutePlan::from_stages(&[]), Err(InvalidRoutePlan::Empty));
        assert_eq!(
            RoutePlan::from_stages(&[RouteStage::Virtual, RouteStage::Virtual]),
            Err(InvalidRoutePlan::RepeatedStage(RouteStage::Virtual))
        );
        assert_eq!(
            RoutePlan::from_stages(&[
                RouteStage::Materialized,
                RouteStage::Contextual,
                RouteStage::Virtual,
            ]),
            Ok(RoutePlan::standard())
        );
    }
}
