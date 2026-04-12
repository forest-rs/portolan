// Copyright 2026 the Portolan Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Arena-based structured filter programs for Portolan.
//!
//! [`FilterExpr`] is the main type in this crate. It owns one node arena plus
//! one root node id, so callers can build reusable structured filters without
//! boxed AST nodes.
//!
//! Hosts typically use this crate in one of two ways:
//! - build one [`FilterExpr`] and carry it through `portolan_query` as the
//!   structured filter payload for retrieval
//! - evaluate that same filter program directly against virtual or contextual
//!   sources through [`PredicateMatcher`]

#![no_std]

extern crate alloc;

#[cfg(feature = "std")]
extern crate std;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// One node identifier inside a [`FilterArena`].
///
/// [`FilterExpr`] stores children by `FilterNodeId` instead of boxed pointers,
/// so filters remain one compact arena plus one root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FilterNodeId(u32);

impl FilterNodeId {
    /// Create one node id from a raw `u32`.
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Return the raw integer value for this node id.
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

/// Scalar filter value for the common first slice.
///
/// Hosts may also use [`FilterExpr`] with their own value type instead of this
/// enum when they need a more specific filter value vocabulary.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ScalarValue {
    /// Boolean scalar.
    Bool(bool),
    /// Unsigned integer scalar.
    U64(u64),
    /// Signed integer scalar.
    I64(i64),
    /// String scalar.
    Str(String),
}

/// One leaf predicate inside a [`FilterExpr`].
///
/// A predicate names one host-defined field and the value or existence check
/// that field must satisfy.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FilterPredicate<Field, Value = ScalarValue> {
    /// Field equality check.
    Eq {
        /// Host-defined filter field.
        field: Field,
        /// Expected field value.
        value: Value,
    },
    /// Membership in a fixed set of values.
    InSet {
        /// Host-defined filter field.
        field: Field,
        /// Allowed field values.
        values: Vec<Value>,
    },
    /// Field existence check.
    Exists {
        /// Host-defined filter field.
        field: Field,
    },
}

/// One node in a [`FilterArena`].
///
/// Boolean operators point at child node ids in the same arena.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FilterNode<Field, Value = ScalarValue> {
    /// Logical conjunction of children.
    All(Vec<FilterNodeId>),
    /// Logical disjunction of children.
    Any(Vec<FilterNodeId>),
    /// Logical negation of one child.
    Not(FilterNodeId),
    /// One leaf predicate.
    Predicate(FilterPredicate<Field, Value>),
}

/// Arena storage for filter nodes.
///
/// Callers usually build an arena through [`FilterArena::predicate`],
/// [`FilterArena::all`], [`FilterArena::any`], and [`FilterArena::not`], then
/// promote it into a validated [`FilterExpr`] with [`FilterExpr::try_from_parts`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterArena<Field, Value = ScalarValue> {
    nodes: Vec<FilterNode<Field, Value>>,
}

impl<Field, Value> FilterArena<Field, Value> {
    /// Create an empty filter arena.
    pub const fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    /// Return whether the arena currently stores no nodes.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Return the number of stored nodes.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Push one node and return its assigned id.
    pub fn push(&mut self, node: FilterNode<Field, Value>) -> FilterNodeId {
        let node_id = FilterNodeId::new(
            u32::try_from(self.nodes.len()).expect("filter node count exceeded u32"),
        );
        self.nodes.push(node);
        node_id
    }

    /// Push one leaf predicate node.
    pub fn predicate(&mut self, predicate: FilterPredicate<Field, Value>) -> FilterNodeId {
        self.push(FilterNode::Predicate(predicate))
    }

    /// Push one conjunction node.
    pub fn all(&mut self, children: impl Into<Vec<FilterNodeId>>) -> FilterNodeId {
        self.push(FilterNode::All(children.into()))
    }

    /// Push one disjunction node.
    pub fn any(&mut self, children: impl Into<Vec<FilterNodeId>>) -> FilterNodeId {
        self.push(FilterNode::Any(children.into()))
    }

    /// Push one negation node.
    pub fn not(&mut self, child: FilterNodeId) -> FilterNodeId {
        self.push(FilterNode::Not(child))
    }

    /// Borrow one node by id.
    pub fn node(&self, node_id: FilterNodeId) -> Option<&FilterNode<Field, Value>> {
        self.nodes.get(node_id.as_u32() as usize)
    }
}

impl<Field, Value> Default for FilterArena<Field, Value> {
    fn default() -> Self {
        Self::new()
    }
}

/// Validation failure when building a [`FilterExpr`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidFilterExpr {
    /// One referenced node id was not present in the arena.
    MissingNode(FilterNodeId),
    /// The arena contained a cycle reachable from the chosen root.
    Cycle(FilterNodeId),
}

/// Structured filter program stored as one arena plus one root node.
///
/// This is the common Portolan filter payload type. Callers usually construct
/// one program, carry it through `portolan_query`, and then either evaluate it
/// directly or lower a supported subset into one retrieval backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterExpr<Field, Value = ScalarValue> {
    arena: FilterArena<Field, Value>,
    root: FilterNodeId,
}

impl<Field, Value> FilterExpr<Field, Value> {
    /// Create a one-node filter expression from a leaf predicate.
    pub fn from_predicate(predicate: FilterPredicate<Field, Value>) -> Self {
        let mut arena = FilterArena::new();
        let root = arena.predicate(predicate);
        Self { arena, root }
    }

    /// Create a conjunction from several leaf predicates.
    pub fn all_of(predicates: impl IntoIterator<Item = FilterPredicate<Field, Value>>) -> Self {
        let mut arena = FilterArena::new();
        let children: Vec<_> = predicates
            .into_iter()
            .map(|predicate| arena.predicate(predicate))
            .collect();
        let root = arena.all(children);
        Self { arena, root }
    }

    /// Build one validated filter expression from parts.
    pub fn try_from_parts(
        arena: FilterArena<Field, Value>,
        root: FilterNodeId,
    ) -> Result<Self, InvalidFilterExpr> {
        Self::validate(&arena, root)?;
        Ok(Self { arena, root })
    }

    /// Borrow the underlying arena.
    pub fn arena(&self) -> &FilterArena<Field, Value> {
        &self.arena
    }

    /// Return the root node id.
    pub const fn root(&self) -> FilterNodeId {
        self.root
    }

    /// Borrow one node in the expression arena.
    pub fn node(&self, node_id: FilterNodeId) -> Option<&FilterNode<Field, Value>> {
        self.arena.node(node_id)
    }

    /// Split the expression back into its arena and root node id.
    pub fn into_parts(self) -> (FilterArena<Field, Value>, FilterNodeId) {
        (self.arena, self.root)
    }

    /// Evaluate this filter program against one host item.
    ///
    /// Callers usually use this in contextual or virtual sources where the
    /// filter can be checked directly against live host values.
    pub fn matches<Item, Matcher>(&self, item: &Item, matcher: &Matcher) -> bool
    where
        Matcher: PredicateMatcher<Item, Field, Value>,
    {
        self.matches_node(self.root, item, matcher)
    }

    /// Collect the leaf predicates when this expression is a conjunction.
    ///
    /// This is the conservative lowering helper used by backends such as the
    /// current Portolan-Leit adapter. It only succeeds for a single predicate
    /// or an `All(...)` of predicate children.
    pub fn collect_conjunctive_predicates(
        &self,
    ) -> Result<Vec<&FilterPredicate<Field, Value>>, UnsupportedFilterShape> {
        let mut predicates = Vec::new();

        match self.node(self.root) {
            Some(FilterNode::Predicate(predicate)) => predicates.push(predicate),
            Some(FilterNode::All(children)) => {
                for &child in children {
                    match self.node(child) {
                        Some(FilterNode::Predicate(predicate)) => predicates.push(predicate),
                        Some(_) => return Err(UnsupportedFilterShape::NestedBoolean(child)),
                        None => return Err(UnsupportedFilterShape::MissingNode(child)),
                    }
                }
            }
            Some(_) => return Err(UnsupportedFilterShape::UnsupportedRoot(self.root)),
            None => return Err(UnsupportedFilterShape::MissingNode(self.root)),
        }

        Ok(predicates)
    }

    fn matches_node<Item, Matcher>(
        &self,
        node_id: FilterNodeId,
        item: &Item,
        matcher: &Matcher,
    ) -> bool
    where
        Matcher: PredicateMatcher<Item, Field, Value>,
    {
        match self
            .node(node_id)
            .expect("validated filter expression should contain all referenced nodes")
        {
            FilterNode::All(children) => children
                .iter()
                .all(|&child| self.matches_node(child, item, matcher)),
            FilterNode::Any(children) => children
                .iter()
                .any(|&child| self.matches_node(child, item, matcher)),
            FilterNode::Not(child) => !self.matches_node(*child, item, matcher),
            FilterNode::Predicate(predicate) => matcher.matches(item, predicate),
        }
    }

    fn validate(
        arena: &FilterArena<Field, Value>,
        root: FilterNodeId,
    ) -> Result<(), InvalidFilterExpr> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum VisitState {
            NotVisited,
            Visiting,
            Visited,
        }

        fn validate_node<Field, Value>(
            arena: &FilterArena<Field, Value>,
            node_id: FilterNodeId,
            states: &mut [VisitState],
        ) -> Result<(), InvalidFilterExpr> {
            let index = node_id.as_u32() as usize;
            let Some(state) = states.get_mut(index) else {
                return Err(InvalidFilterExpr::MissingNode(node_id));
            };

            match *state {
                VisitState::Visited => return Ok(()),
                VisitState::Visiting => return Err(InvalidFilterExpr::Cycle(node_id)),
                VisitState::NotVisited => *state = VisitState::Visiting,
            }

            let Some(node) = arena.node(node_id) else {
                return Err(InvalidFilterExpr::MissingNode(node_id));
            };

            match node {
                FilterNode::All(children) | FilterNode::Any(children) => {
                    for &child in children {
                        validate_node(arena, child, states)?;
                    }
                }
                FilterNode::Not(child) => validate_node(arena, *child, states)?,
                FilterNode::Predicate(_) => {}
            }

            states[index] = VisitState::Visited;
            Ok(())
        }

        let mut states = vec![VisitState::NotVisited; arena.len()];
        validate_node(arena, root, &mut states)
    }
}

/// Unsupported filter shape for one conservative lowering path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsupportedFilterShape {
    /// The selected root node shape is not supported by the requested lowering.
    UnsupportedRoot(FilterNodeId),
    /// The selected lowering only accepts leaf predicates at this position.
    NestedBoolean(FilterNodeId),
    /// One referenced child node id was missing from the arena.
    MissingNode(FilterNodeId),
}

/// Predicate evaluator over host values.
///
/// This is the direct evaluation seam for virtual or contextual sources that
/// want to apply one [`FilterExpr`] without lowering it into another backend.
pub trait PredicateMatcher<Item, Field, Value> {
    /// Return whether one predicate matches one host item.
    fn matches(&self, item: &Item, predicate: &FilterPredicate<Field, Value>) -> bool;
}

impl<Item, Field, Value, F> PredicateMatcher<Item, Field, Value> for F
where
    F: Fn(&Item, &FilterPredicate<Field, Value>) -> bool,
{
    fn matches(&self, item: &Item, predicate: &FilterPredicate<Field, Value>) -> bool {
        self(item, predicate)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FilterArena, FilterExpr, FilterNodeId, FilterPredicate, InvalidFilterExpr,
        PredicateMatcher, ScalarValue, UnsupportedFilterShape,
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum DemoField {
        Kind,
        Visible,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct DemoItem {
        kind: &'static str,
        visible: bool,
    }

    struct DemoMatcher;

    impl PredicateMatcher<DemoItem, DemoField, ScalarValue> for DemoMatcher {
        fn matches(
            &self,
            item: &DemoItem,
            predicate: &FilterPredicate<DemoField, ScalarValue>,
        ) -> bool {
            match predicate {
                FilterPredicate::Eq {
                    field: DemoField::Kind,
                    value: ScalarValue::Str(value),
                } => item.kind == value,
                FilterPredicate::Eq {
                    field: DemoField::Visible,
                    value: ScalarValue::Bool(value),
                } => item.visible == *value,
                FilterPredicate::InSet {
                    field: DemoField::Kind,
                    values,
                } => values
                    .iter()
                    .any(|value| matches!(value, ScalarValue::Str(kind) if kind == item.kind)),
                FilterPredicate::Exists {
                    field: DemoField::Kind,
                } => true,
                FilterPredicate::Exists {
                    field: DemoField::Visible,
                } => true,
                _ => false,
            }
        }
    }

    #[test]
    fn evaluates_nested_filter_expressions() {
        let mut arena = FilterArena::<DemoField, ScalarValue>::new();
        let camera = arena.predicate(FilterPredicate::Eq {
            field: DemoField::Kind,
            value: ScalarValue::Str("camera".into()),
        });
        let visible = arena.predicate(FilterPredicate::Eq {
            field: DemoField::Visible,
            value: ScalarValue::Bool(true),
        });
        let root = arena.all([camera, visible]);
        let filter = FilterExpr::try_from_parts(arena, root).expect("filter should validate");

        assert!(filter.matches(
            &DemoItem {
                kind: "camera",
                visible: true,
            },
            &DemoMatcher
        ));
        assert!(!filter.matches(
            &DemoItem {
                kind: "camera",
                visible: false,
            },
            &DemoMatcher
        ));
    }

    #[test]
    fn collects_conjunctive_leaf_predicates() {
        let filter = FilterExpr::all_of([
            FilterPredicate::Eq {
                field: DemoField::Kind,
                value: ScalarValue::Str("camera".into()),
            },
            FilterPredicate::Exists {
                field: DemoField::Visible,
            },
        ]);

        let predicates = filter
            .collect_conjunctive_predicates()
            .expect("all-of predicates should lower conjunctively");

        assert_eq!(predicates.len(), 2);
    }

    #[test]
    fn rejects_nested_boolean_conjunctive_collection() {
        let mut arena = FilterArena::<DemoField, ScalarValue>::new();
        let left = arena.predicate(FilterPredicate::Exists {
            field: DemoField::Kind,
        });
        let right = arena.predicate(FilterPredicate::Exists {
            field: DemoField::Visible,
        });
        let nested = arena.any([left, right]);
        let root = arena.all([nested]);
        let filter = FilterExpr::try_from_parts(arena, root).expect("filter should validate");

        assert_eq!(
            filter.collect_conjunctive_predicates(),
            Err(UnsupportedFilterShape::NestedBoolean(nested))
        );
    }

    #[test]
    fn rejects_missing_root_nodes() {
        let arena = FilterArena::<DemoField>::new();

        assert_eq!(
            FilterExpr::try_from_parts(arena, FilterNodeId::new(7)),
            Err(InvalidFilterExpr::MissingNode(FilterNodeId::new(7)))
        );
    }

    #[test]
    fn rejects_cycles() {
        let mut arena = FilterArena::<DemoField>::new();
        let root = arena.all([FilterNodeId::new(0)]);

        assert_eq!(
            FilterExpr::try_from_parts(arena, root),
            Err(InvalidFilterExpr::Cycle(root))
        );
    }
}
