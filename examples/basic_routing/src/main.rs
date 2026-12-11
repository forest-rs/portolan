// Copyright 2026 the Portolan Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Example showing Portolan routing over projected subjects.

use leit_common::FieldId;
use leit_index::SearchScorer;
use leit_text::{Analyzer, FieldAnalyzers, UnicodeNormalizer, WhitespaceTokenizer};
use portolan_core::{
    Affordance, PortolanHit, RetrievalBudget, RetrievalContext, RetrievalOrigin, StandardAffordance,
};
use portolan_ingest::{FieldAlias, build_leit_index};
use portolan_leit::{CatalogHitEnricher, CatalogSubjectMapper, LeitSource};
use portolan_query::{ParsedQuery, PortolanQuery};
use portolan_route::{
    NoopHitVerifier, RetrievalRouter, RouteRequest, RouteSource, RouteStage, SourceStatus,
};
use portolan_schema::{MaterializedField, ProjectSubject, ProjectionCatalog, SubjectProjection};
use portolan_source::{CandidateSink, RetrievalSource};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum DemoSubject {
    Command(&'static str),
    Recent(&'static str),
}

#[derive(Clone, Debug)]
struct CommandRecord {
    id: &'static str,
    title: &'static str,
    description: &'static str,
}

#[derive(Clone, Debug)]
struct CommandMetadata {
    title: &'static str,
}

type DemoRouteSource<'a> =
    RouteSource<'a, &'static str, DemoSubject, (), (), (), StandardAffordance, &'static str>;

struct CommandProjector;

impl ProjectSubject<CommandRecord, DemoSubject, StandardAffordance, CommandMetadata>
    for CommandProjector
{
    fn project(
        &self,
        value: &CommandRecord,
    ) -> SubjectProjection<DemoSubject, StandardAffordance, CommandMetadata> {
        SubjectProjection::new(
            DemoSubject::Command(value.id),
            vec![
                MaterializedField::new(FieldId::new(1), value.title),
                MaterializedField::new(FieldId::new(2), value.description),
            ],
        )
        .with_affordances(vec![Affordance::new(StandardAffordance::Execute)])
        .with_metadata(CommandMetadata { title: value.title })
    }
}

struct ContextSource;

impl RetrievalSource<DemoSubject, (), (), (), StandardAffordance, &'static str> for ContextSource {
    fn retrieve_into(
        &self,
        query: &PortolanQuery,
        _context: &RetrievalContext,
        _budget: RetrievalBudget,
        out: &mut dyn CandidateSink<DemoSubject, StandardAffordance, &'static str>,
    ) {
        let should_match = match &query.parsed {
            ParsedQuery::Text { text }
            | ParsedQuery::Scoped { text, .. }
            | ParsedQuery::Structured { text, .. } => text.contains("open"),
        };

        if should_match {
            out.push(
                PortolanHit::new(
                    DemoSubject::Recent("recent.scene"),
                    leit_common::Score::new(0.2),
                    RetrievalOrigin::ContextCache,
                )
                .with_affordances(vec![Affordance::new(StandardAffordance::Open)]),
            );
        }
    }
}

fn subject_label(subject: &DemoSubject) -> &'static str {
    match subject {
        DemoSubject::Command(id) | DemoSubject::Recent(id) => id,
    }
}

fn stage_label(stage: RouteStage) -> &'static str {
    match stage {
        RouteStage::Materialized => "materialized",
        RouteStage::Contextual => "contextual",
        RouteStage::Virtual => "virtual",
    }
}

fn origin_label(origin: RetrievalOrigin) -> &'static str {
    match origin {
        RetrievalOrigin::MaterializedIndex => "materialized_index",
        RetrievalOrigin::ContextCache => "context_cache",
        RetrievalOrigin::VisibleWorkset => "visible_workset",
        RetrievalOrigin::VirtualScan => "virtual_scan",
        RetrievalOrigin::Derived => "derived",
    }
}

fn affordance_label(affordance: StandardAffordance) -> &'static str {
    match affordance {
        StandardAffordance::Execute => "execute",
        StandardAffordance::Open => "open",
        StandardAffordance::Focus => "focus",
        StandardAffordance::Inspect => "inspect",
        StandardAffordance::Reveal => "reveal",
        StandardAffordance::Toggle => "toggle",
        StandardAffordance::Preview => "preview",
        StandardAffordance::RefineQuery => "refine_query",
    }
}

fn analyzers() -> FieldAnalyzers {
    let mut analyzers = FieldAnalyzers::new();
    let analyzer =
        Analyzer::new(WhitespaceTokenizer::new()).with_normalizer(UnicodeNormalizer::new());
    analyzers.set(FieldId::new(1), analyzer);
    let analyzer =
        Analyzer::new(WhitespaceTokenizer::new()).with_normalizer(UnicodeNormalizer::new());
    analyzers.set(FieldId::new(2), analyzer);
    analyzers
}

fn main() {
    let records = [
        CommandRecord {
            id: "command.open_scene",
            title: "Open Scene",
            description: "Open the current scene in the active editor",
        },
        CommandRecord {
            id: "command.inspect_selection",
            title: "Inspect Selection",
            description: "Inspect the currently selected object",
        },
    ];
    let projector = CommandProjector;
    let catalog =
        ProjectionCatalog::from_projections(records.iter().map(|record| projector.project(record)))
            .expect("example should not contain duplicate subjects");

    println!("Portolan basic routing example");
    println!();
    println!("1. Project host records into retrievable subjects");
    for (_, projection) in catalog.iter() {
        println!("   - subject: {}", subject_label(&projection.subject));
        for field in &projection.materialized_fields {
            println!("     field {} => {}", field.field.as_u32(), field.text);
        }
        println!(
            "     affordances: {}",
            projection
                .affordances
                .iter()
                .map(|affordance| affordance_label(affordance.action))
                .collect::<Vec<_>>()
                .join(", ")
        );
        println!("     metadata title: {}", projection.metadata.title);
    }
    println!();

    let index = build_leit_index(
        &catalog,
        analyzers(),
        &[
            FieldAlias::new(FieldId::new(1), "title"),
            FieldAlias::new(FieldId::new(2), "description"),
        ],
    )
    .expect("catalog should materialize into a Leit index");
    let materialized = LeitSource::new(
        &index,
        CatalogSubjectMapper::new(&catalog),
        SearchScorer::bm25(),
    )
    .with_enricher(CatalogHitEnricher::new(&catalog).with_first_field_evidence("title_projection"));
    let contextual = ContextSource;
    let sources: [DemoRouteSource<'_>; 2] = [
        RouteSource::new("leit.materialized", RouteStage::Materialized, &materialized),
        RouteSource::new("context.recent", RouteStage::Contextual, &contextual),
    ];
    let query = PortolanQuery::<(), ()>::text("open");
    let context = RetrievalContext::default();
    let request = RouteRequest::new(&query, &context);

    println!("2. Register a Leit-backed materialized source and one contextual source");
    for source in &sources {
        println!("   - {}: stage {}", source.id, stage_label(source.stage));
    }
    println!();
    println!("3. Route query {:?}", query.raw);
    println!(
        "   - stage order: {}",
        request
            .plan
            .stages()
            .iter()
            .map(|stage| stage_label(*stage))
            .collect::<Vec<_>>()
            .join(" -> ")
    );
    println!(
        "   - budget: {} candidates/source, {} virtual expansions, {} nodes, {}us",
        request.budget.max_candidates_per_source,
        request.budget.max_virtual_expansions,
        request.budget.max_nodes_scanned,
        request.budget.max_time_us
    );
    println!();

    let outcome = RetrievalRouter::new().route(&request, &sources, &NoopHitVerifier);

    println!("4. Report");
    for record in &outcome.report.sources {
        let ran = if record.status == SourceStatus::Visited {
            "ran"
        } else {
            "did not run"
        };
        println!(
            "   - {} ({}) {}: offered={} admitted={} diagnostics={:?}",
            record.id,
            stage_label(record.stage),
            ran,
            record.counts.offered,
            record.counts.admitted,
            record.diagnostics
        );
    }
    println!();
    println!("5. Results");
    for (index, routed) in outcome.hits.iter().enumerate() {
        let hit = &routed.hit;
        println!(
            "   {}. {} | score={:.3} | source={} | origin={}",
            index + 1,
            subject_label(&hit.subject),
            hit.score.as_f32(),
            routed.source,
            origin_label(hit.origin)
        );
        if !hit.affordances.is_empty() {
            println!(
                "      affordances: {}",
                hit.affordances
                    .iter()
                    .map(|affordance| affordance_label(affordance.action))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        if !hit.evidence.is_empty() {
            for evidence in &hit.evidence {
                println!(
                    "      evidence: field={:?} contribution={:.3} kind={}",
                    evidence.field.map(FieldId::as_u32),
                    evidence.contribution.as_f32(),
                    evidence.kind
                );
            }
        }
    }
}
