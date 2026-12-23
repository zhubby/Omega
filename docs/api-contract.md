# Public API contract

Omega 1.0 uses explicit contract markers so an embedding host can record the
interface it compiled against. The markers are independent from Cargo package
versions and from the Agent Client Protocol wire version.

| Surface | Marker | Current value | Scope |
| --- | --- | ---: | --- |
| `omega` facade | `omega::API_VERSION` | `1` | Types and traits re-exported by the SDK facade |
| Core state machine | `omega_core::API_VERSION` | `1` | `Call`, `Reply`, `Outcome`, `Event`, `State`, and `RunLogic` |
| Runtime | `omega_runtime::API_VERSION` | `1` | Runtime builders, ports, stores, handles, reports, and lifecycle APIs |
| Protocol helpers | `omega_protocol::API_VERSION` | `1` | Rust types and helper functions in the protocol crate |
| Rig adapters | `omega_rig::API_VERSION` | `1` | OpenAI Chat and Anthropic Messages provider adapters |
| MCP adapter | `omega_mcp::API_VERSION` | `1` | MCP connection, catalog, and tool registration APIs |
| SQLite adapter | `omega_sqlite::API_VERSION` | `1` | SQLite persistence, paging, recovery, and verification APIs |
| ACP wire protocol | `omega_protocol::ACP_PROTOCOL_VERSION` | `1` | Negotiated `protocolVersion` value |

## Compatibility rules

The `API_VERSION` values are a coarse release gate. A breaking change to a
public Rust type, trait, method signature, or required serialization field
requires a new major contract version and a corresponding migration note.
Additive APIs can be introduced while the contract remains at version 1 when
existing callers continue to compile and existing serialized forms remain
readable.

The ACP wire protocol has its own version. A compatible SDK implementation can
change without changing `ACP_PROTOCOL_VERSION`, and a wire-level incompatible
change requires an ACP protocol version decision. Existing initialization
fields, error numbers, CLI exit codes, and stable status names are covered by
the contract tests in the workspace.

These markers do not claim that Omega has been published to a registry. The
release still requires an approved license, distribution channel, supported
platform matrix, MSRV, and external ACP/model acceptance evidence. See the
[release readiness checklist](release-readiness.md).
