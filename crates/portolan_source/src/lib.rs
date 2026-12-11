// Copyright 2026 the Portolan Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Source and sink traits for Portolan retrieval.
//!
//! The first slice is synchronous and explicit:
//! sources receive a query, context, and budget, then push candidates into a
//! caller-provided sink. Later crates may add routing, staging, and deferred
//! execution on top of these seams.
//!
//! Callers usually implement [`RetrievalSource`] for one host data source,
//! collect results in a [`CandidateBuffer`], and later compose several sources
//! through Portolan's routing layer.
//!
//! Besides hits, a source can report facts about its own execution, such as a
//! declined filter or a backend failure, as [`SourceDiagnostic`] values pushed
//! into the same sink.

#![no_std]

extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

use alloc::vec::Vec;

use portolan_core::{PortolanHit, RetrievalBudget, RetrievalContext, SubjectRef};
use portolan_query::PortolanQuery;

/// Budget limit named by [`SourceDiagnostic::BudgetExhausted`].
///
/// Each variant corresponds to one field of [`RetrievalBudget`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BudgetLimit {
    /// [`RetrievalBudget::max_candidates_per_source`].
    CandidatesPerSource,
    /// [`RetrievalBudget::max_virtual_expansions`].
    VirtualExpansions,
    /// [`RetrievalBudget::max_nodes_scanned`].
    NodesScanned,
    /// [`RetrievalBudget::max_time_us`].
    Time,
}

/// Fact a retrieval source reports about its own execution.
///
/// Sources push diagnostics into their [`CandidateSink`] alongside hits, so a
/// caller can tell "no matches" apart from "could not run the query as asked".
/// The routing layer attributes each diagnostic to the source that reported
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceDiagnostic {
    /// The source could not evaluate the query's structured filter and
    /// returned no candidates rather than ignore the filter.
    FilterDeclined,
    /// The source ignored the query's scope.
    ScopeIgnored,
    /// The source stopped early because it reached a budget limit.
    BudgetExhausted {
        /// Limit the source reached.
        limit: BudgetLimit,
    },
    /// The source's backend failed.
    BackendFailed {
        /// Short static description of the failure, chosen by the adapter.
        reason: &'static str,
        /// Whether candidates pushed before the failure are still valid.
        partial: bool,
    },
}

/// Sink for retrieval candidates and source diagnostics.
///
/// Retrieval sources receive one sink per request and push [`PortolanHit`]
/// values and [`SourceDiagnostic`] values into it. Most callers use
/// [`CandidateBuffer`] directly unless they need custom collection or
/// reconciliation behavior.
pub trait CandidateSink<S: SubjectRef, A = portolan_core::StandardAffordance, E = ()> {
    /// Push one candidate into the sink.
    fn push(&mut self, hit: PortolanHit<S, A, E>);

    /// Record one fact the source reports about its own execution.
    ///
    /// Implementations must keep or forward diagnostics: dropping them hides
    /// why a source produced fewer candidates than expected.
    fn diagnose(&mut self, diagnostic: SourceDiagnostic);
}

/// A simple growable candidate sink backed by a [`Vec`].
///
/// This is the usual collector type for direct source calls and tests. Routers
/// also emit their final retained hits into a caller-provided sink of this
/// shape.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CandidateBuffer<S: SubjectRef, A = portolan_core::StandardAffordance, E = ()> {
    hits: Vec<PortolanHit<S, A, E>>,
    diagnostics: Vec<SourceDiagnostic>,
}

impl<S: SubjectRef, A, E> CandidateBuffer<S, A, E> {
    /// Create an empty candidate buffer.
    pub fn new() -> Self {
        Self {
            hits: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    /// Number of retained hits.
    pub fn len(&self) -> usize {
        self.hits.len()
    }

    /// Whether the buffer contains no hits.
    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    /// Borrow retained hits.
    ///
    /// This is useful after a retrieval pass when you want to inspect results
    /// without taking ownership.
    pub fn as_slice(&self) -> &[PortolanHit<S, A, E>] {
        &self.hits
    }

    /// Consume the buffer and return the retained hits.
    ///
    /// This is useful when a retrieval pass is complete and the caller wants
    /// to transform or render the hits directly. Use [`Self::diagnostics`]
    /// first if the source's diagnostics matter.
    pub fn into_hits(self) -> Vec<PortolanHit<S, A, E>> {
        self.hits
    }

    /// Diagnostics the source reported, in the order it reported them.
    pub fn diagnostics(&self) -> &[SourceDiagnostic] {
        &self.diagnostics
    }
}

impl<S: SubjectRef, A, E> CandidateSink<S, A, E> for CandidateBuffer<S, A, E> {
    fn push(&mut self, hit: PortolanHit<S, A, E>) {
        self.hits.push(hit);
    }

    fn diagnose(&mut self, diagnostic: SourceDiagnostic) {
        self.diagnostics.push(diagnostic);
    }
}

/// A retrieval source in the first synchronous Portolan slice.
///
/// Hosts implement this trait for anything that can produce retrieval
/// candidates from a [`PortolanQuery`] plus [`RetrievalContext`] under a
/// [`RetrievalBudget`]. Simple callers invoke sources directly; multi-source
/// callers usually compose them through Portolan's routing layer.
pub trait RetrievalSource<
    S: SubjectRef,
    Scope = (),
    Filter = (),
    Context = (),
    A = portolan_core::StandardAffordance,
    E = (),
>
{
    /// Retrieve candidates into the caller-provided sink.
    fn retrieve_into(
        &self,
        query: &PortolanQuery<Scope, Filter>,
        context: &RetrievalContext<Context>,
        budget: RetrievalBudget,
        out: &mut dyn CandidateSink<S, A, E>,
    );
}

#[cfg(test)]
mod tests {
    use super::{BudgetLimit, CandidateBuffer, CandidateSink, SourceDiagnostic};
    use portolan_core::{PortolanHit, RetrievalOrigin, Score};

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    struct DemoSubject(&'static str);

    #[test]
    fn candidate_buffer_keeps_hits_and_diagnostics_in_order() {
        let mut buffer = CandidateBuffer::<DemoSubject>::new();
        buffer.push(PortolanHit::new(
            DemoSubject("camera.main"),
            Score::new(1.0),
            RetrievalOrigin::VisibleWorkset,
        ));
        buffer.diagnose(SourceDiagnostic::BudgetExhausted {
            limit: BudgetLimit::VirtualExpansions,
        });
        buffer.diagnose(SourceDiagnostic::ScopeIgnored);

        assert_eq!(buffer.len(), 1);
        assert_eq!(
            buffer.diagnostics(),
            &[
                SourceDiagnostic::BudgetExhausted {
                    limit: BudgetLimit::VirtualExpansions,
                },
                SourceDiagnostic::ScopeIgnored,
            ]
        );
    }
}
