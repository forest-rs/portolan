# portolan_leit

Leit-backed retrieval adapters for Portolan.

This crate lowers Portolan query envelopes into Leit textual retrieval and maps
Leit hits back into typed Portolan candidates through a host-supplied subject
mapper.

It also supports one narrow filter path today: conjunctive leaf predicates from
`portolan_filter::FilterExpr` can be lowered into Leit external filter slots
through `FilterLowerer` and `StructuredFilterLowerer`.

Use this crate when you want materialized Portolan retrieval backed by Leit.
It is the adapter layer, not the routing layer and not the projection layer.

This crate does not yet depend on Leit's native structured predicate
execution. That part of the lower layer is still moving, so Portolan keeps the
current filter seam deliberately small and host-defined.

Catalog-backed helpers can also attach projection-derived evidence and
affordances. Those helpers are convenience seams, not a claim that Portolan is
already exposing exact backend match provenance.
