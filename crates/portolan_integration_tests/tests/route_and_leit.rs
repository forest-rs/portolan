// Copyright 2026 the Portolan Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Integration tests covering staged routing and the Leit adapter seam.

use leit_common::{FieldId, Score};
use leit_index::{InMemoryIndex, InMemoryIndexBuilder, SearchScorer};
use leit_text::{Analyzer, FieldAnalyzers, UnicodeNormalizer, WhitespaceTokenizer};
use portolan_core::{
    Affordance, Evidence, PortolanHit, RetrievalBudget, RetrievalContext, RetrievalOrigin,
    StandardAffordance,
};
use portolan_filter::{FilterExpr, FilterPredicate, ScalarValue};
use portolan_leit::{DocPredicateMatcher, LeitSource, StructuredFilterLowerer};
use portolan_query::PortolanQuery;
use portolan_route::{
    HitCounts, HitVerifier, NoopHitVerifier, ReconciliationPolicy, RetrievalRouter, RouteOutcome,
    RoutePolicy, RouteReport, RouteRequest, RouteSource, RouteStage, SourceStatus, StopReason,
    VerificationOutcome,
};
use portolan_source::{CandidateSink, RetrievalSource};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DemoSubject(&'static str);

type DemoFilter = FilterExpr<DemoFilterField>;
type DemoRouteSource<'a, Filter = ()> = RouteSource<'a, &'static str, DemoSubject, (), Filter>;

struct ContextSource;

impl RetrievalSource<DemoSubject> for ContextSource {
    fn retrieve_into(
        &self,
        _query: &PortolanQuery,
        _context: &RetrievalContext,
        _budget: RetrievalBudget,
        out: &mut dyn CandidateSink<DemoSubject>,
    ) {
        out.push(PortolanHit {
            subject: DemoSubject("context.recent"),
            score: Score::new(0.25),
            evidence: Vec::new(),
            affordances: vec![Affordance::new(StandardAffordance::Inspect)],
            origin: RetrievalOrigin::ContextCache,
        });
    }
}

struct DuplicateContextSource;

impl RetrievalSource<DemoSubject> for DuplicateContextSource {
    fn retrieve_into(
        &self,
        _query: &PortolanQuery,
        _context: &RetrievalContext,
        _budget: RetrievalBudget,
        out: &mut dyn CandidateSink<DemoSubject>,
    ) {
        out.push(PortolanHit {
            subject: DemoSubject("command.open_scene"),
            score: Score::new(0.20),
            evidence: Vec::new(),
            affordances: vec![Affordance::new(StandardAffordance::Inspect)],
            origin: RetrievalOrigin::ContextCache,
        });
    }
}

struct UniqueContextSource;

impl RetrievalSource<DemoSubject> for UniqueContextSource {
    fn retrieve_into(
        &self,
        _query: &PortolanQuery,
        _context: &RetrievalContext,
        _budget: RetrievalBudget,
        out: &mut dyn CandidateSink<DemoSubject>,
    ) {
        out.push(PortolanHit {
            subject: DemoSubject("context.unique"),
            score: Score::new(0.18),
            evidence: Vec::new(),
            affordances: vec![Affordance::new(StandardAffordance::Inspect)],
            origin: RetrievalOrigin::ContextCache,
        });
    }
}

struct BetterContextSource;

impl RetrievalSource<DemoSubject> for BetterContextSource {
    fn retrieve_into(
        &self,
        _query: &PortolanQuery,
        _context: &RetrievalContext,
        _budget: RetrievalBudget,
        out: &mut dyn CandidateSink<DemoSubject>,
    ) {
        out.push(PortolanHit {
            subject: DemoSubject("command.open_scene"),
            score: Score::new(1.80),
            evidence: Vec::new(),
            affordances: vec![Affordance::new(StandardAffordance::Inspect)],
            origin: RetrievalOrigin::ContextCache,
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DemoFilterField {
    DocId,
}

#[derive(Clone, Copy, Debug, Default)]
struct DemoDocMatcher;

impl DocPredicateMatcher<DemoFilterField, ScalarValue> for DemoDocMatcher {
    fn matches_doc(
        &self,
        predicate: &FilterPredicate<DemoFilterField, ScalarValue>,
        doc_id: u32,
    ) -> bool {
        match predicate {
            FilterPredicate::Eq {
                field: DemoFilterField::DocId,
                value: ScalarValue::U64(expected),
            } => *expected == u64::from(doc_id),
            _ => false,
        }
    }
}

fn test_index() -> InMemoryIndex {
    let mut analyzers = FieldAnalyzers::new();
    let analyzer =
        Analyzer::new(WhitespaceTokenizer::new()).with_normalizer(UnicodeNormalizer::new());
    analyzers.set(FieldId::new(1), analyzer);

    let mut builder = InMemoryIndexBuilder::new(analyzers);
    builder.register_field_alias(FieldId::new(1), "title");
    builder
        .index_document(1, &[(FieldId::new(1), "open scene")])
        .expect("document should index");
    builder
        .index_document(2, &[(FieldId::new(1), "inspect object")])
        .expect("document should index");
    builder.build_index()
}

fn demo_leit(index: &InMemoryIndex) -> LeitSource<'_, impl Fn(u32) -> Option<DemoSubject> + use<>> {
    LeitSource::new(
        index,
        |doc_id| match doc_id {
            1 => Some(DemoSubject("command.open_scene")),
            2 => Some(DemoSubject("command.inspect_object")),
            _ => None,
        },
        SearchScorer::bm25(),
    )
}

fn policy(reconciliation_policy: ReconciliationPolicy) -> RoutePolicy {
    RoutePolicy {
        reconciliation_policy,
        ..RoutePolicy::exhaustive()
    }
}

fn route<Filter>(
    sources: &[DemoRouteSource<'_, Filter>],
    query: &PortolanQuery<(), Filter>,
    policy: RoutePolicy,
    verifier: &impl HitVerifier<DemoSubject>,
) -> RouteOutcome<&'static str, DemoSubject> {
    let context = RetrievalContext::default();
    let outcome = RetrievalRouter::new().route(
        &RouteRequest::new(query, &context).with_policy(policy),
        sources,
        verifier,
    );
    assert_report_balanced(&outcome.report);
    outcome
}

/// Every offered candidate is accounted for exactly once, per source, per
/// stage, and in total.
fn assert_report_balanced(report: &RouteReport<&'static str, DemoSubject>) {
    let balanced = |counts: &HitCounts| {
        counts.offered
            == counts.admitted
                + counts.invalidated
                + counts.over_budget
                + counts.rejected
                + counts.suppressed
                + counts.replacing
    };
    assert!(report.sources.iter().all(|record| balanced(&record.counts)));
    assert!(report.stages.iter().all(|stage| balanced(&stage.counts)));
    assert!(balanced(&report.totals));
}

fn visited(report: &RouteReport<&'static str, DemoSubject>) -> Vec<&'static str> {
    report
        .sources
        .iter()
        .filter(|record| record.status == SourceStatus::Visited)
        .map(|record| record.id)
        .collect()
}

fn routed_subjects(
    outcome: &RouteOutcome<&'static str, DemoSubject>,
) -> Vec<(&'static str, &'static str)> {
    outcome
        .hits
        .iter()
        .map(|routed| (routed.source, routed.hit.subject.0))
        .collect()
}

#[test]
fn routes_materialized_sources_before_contextual_sources() {
    let index = test_index();
    let leit = demo_leit(&index).with_enricher(|doc_id, hit: &mut PortolanHit<DemoSubject>| {
        hit.affordances = vec![Affordance::new(StandardAffordance::Execute)];
        hit.push_evidence(Evidence::new(hit.score, ()).with_field(FieldId::new(1)));
        if doc_id == 1 {
            hit.origin = RetrievalOrigin::Derived;
        }
    });
    let context = ContextSource;
    let sources: [DemoRouteSource<'_>; 2] = [
        RouteSource::new("leit.materialized", RouteStage::Materialized, &leit),
        RouteSource::new("context.recent", RouteStage::Contextual, &context),
    ];

    let outcome = route(
        &sources,
        &PortolanQuery::text("open"),
        RoutePolicy::exhaustive(),
        &NoopHitVerifier,
    );
    let report = &outcome.report;

    assert_eq!(visited(report), ["leit.materialized", "context.recent"]);
    assert_eq!(report.totals.admitted, 2);
    assert_eq!(report.totals.rejected, 0);
    assert!(report.stop.is_none());
    assert_eq!(report.stages.len(), 2);
    assert_eq!(report.stages[0].stage, RouteStage::Materialized);
    assert_eq!(report.stages[0].sources_visited, 1);
    assert_eq!(report.stages[0].counts.admitted, 1);
    assert_eq!(report.stages[1].stage, RouteStage::Contextual);
    assert_eq!(report.stages[1].sources_visited, 1);
    assert_eq!(report.stages[1].counts.admitted, 1);
    assert_eq!(
        routed_subjects(&outcome),
        [
            ("leit.materialized", "command.open_scene"),
            ("context.recent", "context.recent"),
        ]
    );
    let first = &outcome.hits[0];
    assert_eq!(first.stage, RouteStage::Materialized);
    assert_eq!(first.hit.origin, RetrievalOrigin::Derived);
    assert_eq!(first.hit.affordances.len(), 1);
    assert_eq!(first.hit.evidence.len(), 1);
    assert_eq!(outcome.hits[1].stage, RouteStage::Contextual);
    assert_eq!(outcome.hits[1].hit.origin, RetrievalOrigin::ContextCache);
}

#[test]
fn stops_after_stage_hit_limit_before_later_stages() {
    let index = test_index();
    let leit = demo_leit(&index).with_enricher(|_doc_id, hit: &mut PortolanHit<DemoSubject>| {
        hit.affordances = vec![Affordance::new(StandardAffordance::Execute)];
    });
    let context = ContextSource;
    let sources: [DemoRouteSource<'_>; 2] = [
        RouteSource::new("leit.materialized", RouteStage::Materialized, &leit),
        RouteSource::new("context.recent", RouteStage::Contextual, &context),
    ];

    let outcome = route(
        &sources,
        &PortolanQuery::text("open"),
        RoutePolicy {
            stop_after_stage_hits: Some(1),
            ..RoutePolicy::exhaustive()
        },
        &NoopHitVerifier,
    );
    let report = &outcome.report;

    assert_eq!(visited(report), ["leit.materialized"]);
    assert_eq!(report.sources[1].status, SourceStatus::NotReached);
    assert_eq!(report.stages.len(), 1);
    assert_eq!(report.stages[0].stage, RouteStage::Materialized);
    assert_eq!(report.totals.admitted, 1);
    assert_eq!(
        report.stop,
        Some(StopReason::StageHitLimit {
            stage: RouteStage::Materialized,
            admitted: 1,
        })
    );
    assert_eq!(
        routed_subjects(&outcome),
        [("leit.materialized", "command.open_scene")]
    );
}

#[test]
fn deduplicates_subjects_across_stages_when_requested() {
    let index = test_index();
    let leit = demo_leit(&index);
    let duplicate_context = DuplicateContextSource;
    let sources: [DemoRouteSource<'_>; 2] = [
        RouteSource::new("leit.materialized", RouteStage::Materialized, &leit),
        RouteSource::new(
            "context.duplicate",
            RouteStage::Contextual,
            &duplicate_context,
        ),
    ];

    let outcome = route(
        &sources,
        &PortolanQuery::text("open"),
        policy(ReconciliationPolicy::KeepFirstBySubject),
        &NoopHitVerifier,
    );
    let report = &outcome.report;

    assert_eq!(visited(report), ["leit.materialized", "context.duplicate"]);
    assert_eq!(report.stages.len(), 2);
    assert_eq!(
        report.totals,
        HitCounts {
            offered: 2,
            admitted: 1,
            invalidated: 0,
            over_budget: 0,
            rejected: 0,
            suppressed: 1,
            replacing: 0,
        }
    );
    assert_eq!(report.stages[0].counts.admitted, 1);
    assert_eq!(report.stages[0].counts.suppressed, 0);
    assert_eq!(report.stages[1].counts.admitted, 0);
    assert_eq!(report.stages[1].counts.suppressed, 1);
    assert_eq!(report.sources[1].counts.suppressed, 1);
    assert!(report.stop.is_none());
    assert_eq!(
        routed_subjects(&outcome),
        [("leit.materialized", "command.open_scene")]
    );
    assert_eq!(
        outcome.hits[0].hit.origin,
        RetrievalOrigin::MaterializedIndex
    );
}

#[test]
fn later_stage_can_trigger_total_hit_stop_after_empty_earlier_stage() {
    let context = ContextSource;
    let sources: [DemoRouteSource<'_>; 1] = [RouteSource::new(
        "context.recent",
        RouteStage::Contextual,
        &context,
    )];

    let outcome = route(
        &sources,
        &PortolanQuery::text("open"),
        RoutePolicy {
            stop_after_total_hits: Some(1),
            ..RoutePolicy::exhaustive()
        },
        &NoopHitVerifier,
    );
    let report = &outcome.report;

    assert_eq!(visited(report), ["context.recent"]);
    assert_eq!(report.stages.len(), 1);
    assert_eq!(report.stages[0].stage, RouteStage::Contextual);
    assert_eq!(report.totals.admitted, 1);
    assert_eq!(
        report.stop,
        Some(StopReason::TotalHitLimit {
            stage: RouteStage::Contextual,
            admitted: 1,
        })
    );
    assert_eq!(outcome.hits.len(), 1);
}

#[test]
fn verification_rejects_hits_before_they_pollute_duplicate_tracking() {
    let index = test_index();
    let leit = demo_leit(&index);
    let duplicate_context = DuplicateContextSource;
    let sources: [DemoRouteSource<'_>; 2] = [
        RouteSource::new("leit.materialized", RouteStage::Materialized, &leit),
        RouteSource::new(
            "context.duplicate",
            RouteStage::Contextual,
            &duplicate_context,
        ),
    ];
    let reject_materialized_open_scene =
        |hit: &mut PortolanHit<DemoSubject>, _context: &RetrievalContext| {
            if hit.subject == DemoSubject("command.open_scene")
                && hit.origin == RetrievalOrigin::MaterializedIndex
            {
                VerificationOutcome::Reject
            } else {
                VerificationOutcome::Retain
            }
        };

    let outcome = route(
        &sources,
        &PortolanQuery::text("open"),
        policy(ReconciliationPolicy::KeepFirstBySubject),
        &reject_materialized_open_scene,
    );
    let report = &outcome.report;

    assert_eq!(visited(report), ["leit.materialized", "context.duplicate"]);
    assert_eq!(
        report.totals,
        HitCounts {
            offered: 2,
            admitted: 1,
            invalidated: 0,
            over_budget: 0,
            rejected: 1,
            suppressed: 0,
            replacing: 0,
        }
    );
    assert_eq!(report.sources[0].counts.rejected, 1);
    assert_eq!(report.sources[1].counts.admitted, 1);
    assert_eq!(
        routed_subjects(&outcome),
        [("context.duplicate", "command.open_scene")]
    );
    assert_eq!(outcome.hits[0].hit.origin, RetrievalOrigin::ContextCache);
}

#[test]
fn suppressed_duplicates_do_not_count_toward_total_hit_stops() {
    let index = test_index();
    let leit = demo_leit(&index);
    let duplicate_context = DuplicateContextSource;
    let unique_context = UniqueContextSource;
    let sources: [DemoRouteSource<'_>; 3] = [
        RouteSource::new("leit.materialized", RouteStage::Materialized, &leit),
        RouteSource::new(
            "context.duplicate",
            RouteStage::Contextual,
            &duplicate_context,
        ),
        RouteSource::new("context.unique", RouteStage::Contextual, &unique_context),
    ];

    let outcome = route(
        &sources,
        &PortolanQuery::text("open"),
        RoutePolicy {
            stop_after_total_hits: Some(2),
            ..policy(ReconciliationPolicy::KeepFirstBySubject)
        },
        &NoopHitVerifier,
    );
    let report = &outcome.report;

    assert_eq!(
        visited(report),
        ["leit.materialized", "context.duplicate", "context.unique"]
    );
    assert_eq!(report.stages.len(), 2);
    assert_eq!(report.totals.admitted, 2);
    assert_eq!(report.totals.suppressed, 1);
    assert_eq!(report.stages[1].counts.admitted, 1);
    assert_eq!(report.stages[1].counts.suppressed, 1);
    assert_eq!(
        report.stop,
        Some(StopReason::TotalHitLimit {
            stage: RouteStage::Contextual,
            admitted: 2,
        })
    );
    assert_eq!(
        routed_subjects(&outcome),
        [
            ("leit.materialized", "command.open_scene"),
            ("context.unique", "context.unique"),
        ]
    );
}

#[test]
fn keeps_higher_scoring_subject_when_requested() {
    let index = test_index();
    let leit = demo_leit(&index);
    let better_context = BetterContextSource;
    let sources: [DemoRouteSource<'_>; 2] = [
        RouteSource::new("leit.materialized", RouteStage::Materialized, &leit),
        RouteSource::new("context.better", RouteStage::Contextual, &better_context),
    ];

    let outcome = route(
        &sources,
        &PortolanQuery::text("open"),
        policy(ReconciliationPolicy::KeepBestByScore),
        &NoopHitVerifier,
    );
    let report = &outcome.report;

    assert_eq!(visited(report), ["leit.materialized", "context.better"]);
    assert_eq!(
        report.totals,
        HitCounts {
            offered: 2,
            admitted: 1,
            invalidated: 0,
            over_budget: 0,
            rejected: 0,
            suppressed: 0,
            replacing: 1,
        }
    );
    assert_eq!(report.stages[0].counts.admitted, 1);
    assert_eq!(report.stages[1].counts.replacing, 1);
    assert_eq!(
        routed_subjects(&outcome),
        [("context.better", "command.open_scene")]
    );
    assert_eq!(outcome.hits[0].stage, RouteStage::Contextual);
    assert_eq!(outcome.hits[0].hit.origin, RetrievalOrigin::ContextCache);
    assert_eq!(outcome.hits[0].hit.score, Score::new(1.80));
}

#[test]
fn leit_source_applies_structured_query_filters_via_external_slots() {
    let index = test_index();
    let leit = demo_leit(&index).with_filter_lowerer(StructuredFilterLowerer::new(DemoDocMatcher));
    let sources: [DemoRouteSource<'_, DemoFilter>; 1] = [RouteSource::new(
        "leit.materialized",
        RouteStage::Materialized,
        &leit,
    )];
    let query = PortolanQuery::<(), DemoFilter>::structured(
        FilterExpr::from_predicate(FilterPredicate::Eq {
            field: DemoFilterField::DocId,
            value: ScalarValue::U64(2),
        }),
        "inspect",
    );

    let outcome = route(
        &sources,
        &query,
        RoutePolicy::exhaustive(),
        &NoopHitVerifier,
    );

    assert_eq!(visited(&outcome.report), ["leit.materialized"]);
    assert_eq!(outcome.report.totals.admitted, 1);
    assert_eq!(
        routed_subjects(&outcome),
        [("leit.materialized", "command.inspect_object")]
    );
}

#[test]
fn unsupported_structured_filter_shape_declines_leit_source() {
    let index = test_index();
    let leit = demo_leit(&index).with_filter_lowerer(StructuredFilterLowerer::new(DemoDocMatcher));
    let sources: [DemoRouteSource<'_, DemoFilter>; 1] = [RouteSource::new(
        "leit.materialized",
        RouteStage::Materialized,
        &leit,
    )];
    let mut arena = portolan_filter::FilterArena::new();
    let left = arena.predicate(FilterPredicate::Eq {
        field: DemoFilterField::DocId,
        value: ScalarValue::U64(1),
    });
    let right = arena.predicate(FilterPredicate::Eq {
        field: DemoFilterField::DocId,
        value: ScalarValue::U64(2),
    });
    let root = arena.any([left, right]);
    let query = PortolanQuery::<(), DemoFilter>::structured(
        FilterExpr::try_from_parts(arena, root).expect("filter should validate"),
        "inspect",
    );

    let outcome = route(
        &sources,
        &query,
        RoutePolicy::exhaustive(),
        &NoopHitVerifier,
    );

    assert_eq!(visited(&outcome.report), ["leit.materialized"]);
    assert_eq!(outcome.report.totals.offered, 0);
    assert!(outcome.hits.is_empty());
}
