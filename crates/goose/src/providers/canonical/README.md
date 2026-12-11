# Canonical Model System

Provides a unified view of model metadata (pricing, capabilities, context limits) across different LLM providers. 
Normalizes provider-specific model names (e.g., `claude-3-5-sonnet-20241022`) 
to canonical IDs (e.g., `anthropic/claude-3.5-sonnet`).

## Build the bundled snapshot
The source builder fetches the models.dev aggregate and refreshes the checked-in
canonical model and provider metadata snapshots. This default path does not
instantiate providers. Add `--do-check` only when you intentionally want the
optional provider mapping checks, which may need account credentials.
```bash
cargo run --bin build_canonical_models              # Refresh the bundled snapshot
cargo run --bin build_canonical_models -- --do-check # Optional provider mapping checks
```

The source builder always:
1. **Builds canonical models** - Fetches from models.dev and updates the registry
   - Writes to: `src/providers/canonical/data/canonical_models.json`

With `-- --do-check`, it also **checks model mappings** by instantiating providers and tracks changes over time
   - Reports unmapped models
   - Compares with previous runs (like a lock file)
   - Shows changed/added/removed mappings
   - Writes to: `src/providers/canonical/data/canonical_mapping_report.json`

The script is located in this directory: `build_canonical_models.rs`.

## Runtime refresh and model metadata

The daemon already refreshes provider-discovered model IDs daily and refreshes
the shared models.dev metadata/pricing snapshot weekly (or when the snapshot is
older than seven days during model discovery). Both use the existing outbound
egress guard. A failed or invalid refresh leaves the prior usable snapshot in
place; sovereign mode skips remote refreshes. There is no separate cron or
workflow updater.

Runtime snapshots are written to `~/.permagent/pricing/canonical_snapshot.json`
as one atomically replaced envelope containing the model rows and a manifest:
source URL/ID, fetch time and hash basis, row/provider and raw field-presence
coverage, per-card omitted-field lists, raw-source-ID to canonical-ID mappings
and collisions, and added/removed/changed-field diffs. A
legacy row file and timestamp remain for older readers. The manifest's scope is
`aggregated_metadata_unverified`: models.dev is an aggregator, not a provider
attestation. Missing fields remain unknown in coverage accounting; no refresh
changes per-model user enablement, role graduation, or billing authorization.
Rows with missing prices remain unpriced. `canonical_models.json` is a finite
catalog snapshot and cannot enumerate arbitrary custom models or current
endpoint-local installations; those continue to come from the existing provider
discovery path.

The manifest is audit metadata; it is not yet wired into Laya's candidate
evidence. The existing converter still applies defaults for omitted fields
(including text modality, `tool_call=false`, and 128k context), and those
converted values can still be consumed by existing inventory paths. A zero
context remains zero and is treated as unavailable by the candidate's
non-zero-context check; zero limit fields are recorded as unknown in the
manifest. This update does not make missing source claims safe for automatic
routing. The provider-template endpoint also still reads bundled model rows and
reports `deprecated=false` without lifecycle evidence; changing that response
requires a typed unknown/deprecation contract. Do not interpret either result
as verified model capability or current lifecycle status.

Canonical IDs follow the existing `canonical_name` normalization, which strips
recognized version suffixes such as date and `-latest` forms. The manifest
preserves each raw source ID and lists canonical-ID collisions; it does not
assert that two versioned IDs are behaviorally equivalent.
