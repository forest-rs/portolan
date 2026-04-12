# portolan_filter

Arena-based structured filter programs for Portolan.

This crate gives Portolan one small shared filter vocabulary above ad hoc
host-specific filter payloads. A filter program owns one node arena plus one
root node id, so callers can build reusable structured filters without boxed
AST nodes.

Use this crate when you want:

- one common filter shape across materialized and virtual sources
- explicit node ids and a stable root
- direct evaluation of filters against host values
- conservative lowering of supported filter shapes into backend adapters

This crate does not yet own faceting, aggregation, or a large query language.
