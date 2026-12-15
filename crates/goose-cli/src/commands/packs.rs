//! `permagent packs` — the objective model advisor AND the wiring that acts on
//! it. `recommend` prints the best-fit model per workflow role (no vendor bias);
//! `apply`/`set` PERSIST a role→model mapping the dispatch path routes by;
//! `show`/`clear` inspect and revert it; `directory` prints the capability
//! directory (D3, Round C Lane Z3) — the same per-model strengths/billing/
//! graduation data the planner and worker router now read.
//!
//! Unpinned roles use automatic routing when eligible models are available.
//! Apply fills only missing roles. Set changes a specific assignment.

use anyhow::Result;
use permagent::config::Config;
use permagent::cost_router::role_map::role_model_is_enforceable;
use permagent::cost_router::{
    clear_role_model, configured_role_models, derive_role_map_from_directory,
    discover_available_models_async, kb_is_stale, mappings_to_persist, recommend_configured_async,
    role_map::fill_role_models, role_model, set_role_model, AvailableModel, CapabilityDirectory,
    Recommendation, RoleModel, WorkflowRole, KB_SNAPSHOT_DATE,
};

/// The `ORCHESTRATOR_DECOMPOSITION_*` pin, read the SAME way
/// `resolve_planner_route` (`orchestrator.rs`) reads it — both provider and
/// model keys present and non-empty, else `None`. Kept local to this CLI seam
/// (not exported from `cost_router`) since it is the one back-compat pin name
/// that isn't a generic `PERMAGENT_ROLE_*` key `role_model` already covers.
fn decomposition_pin() -> Option<RoleModel> {
    let config = Config::global();
    let non_empty = |key: &str| {
        config
            .get_param::<String>(key)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let provider = non_empty("ORCHESTRATOR_DECOMPOSITION_PROVIDER")?;
    let model = non_empty("ORCHESTRATOR_DECOMPOSITION_MODEL")?;
    Some(RoleModel { provider, model })
}

pub async fn handle_packs_command(command: PacksCommand) -> Result<()> {
    match command {
        PacksCommand::Recommend { json, models } => recommend_cmd(json, models).await,
        PacksCommand::Apply { models, dry_run } => apply_cmd(models, dry_run).await,
        PacksCommand::Set {
            role,
            provider,
            model,
        } => set_cmd(&role, &provider, &model),
        PacksCommand::Show { json } => show_cmd(json),
        PacksCommand::Clear { role } => clear_cmd(role.as_deref()),
        PacksCommand::Directory { json, refresh } => directory_cmd(json, refresh).await,
    }
}

/// `permagent packs directory [--json] [--refresh]` — print the capability
/// directory. Without `--refresh`: a live build (current config + Ollama
/// probe, merged with any persisted evidence) rendered as `explain()`, or
/// with `--json` the raw persisted FILE (so `--json` alone never triggers a
/// live probe). With `--refresh`: rebuild from current config + Ollama probe,
/// WRITE the file, then print it.
async fn directory_cmd(json: bool, refresh: bool) -> Result<()> {
    if refresh {
        let dir = CapabilityDirectory::refresh()
            .await
            .map_err(|e| anyhow::anyhow!("failed to refresh the capability directory: {e}"))?;
        if json {
            println!("{}", serde_json::to_string_pretty(&dir)?);
        } else {
            let available = discover_available_models_async().await;
            let derived = derive_role_map_from_directory(&available, &dir);
            println!("{}", dir.explain(&derived, decomposition_pin(), role_model));
            println!("\nWrote {}", CapabilityDirectory::default_path().display());
        }
        return Ok(());
    }

    if json {
        match CapabilityDirectory::load_persisted(&CapabilityDirectory::default_path()) {
            Some(dir) => println!("{}", serde_json::to_string_pretty(&dir)?),
            None => println!(
                "{}",
                serde_json::json!({
                    "schema": null,
                    "cards": [],
                    "note": "no persisted directory yet — run `permagent packs directory --refresh`",
                })
            ),
        }
        return Ok(());
    }

    let available = discover_available_models_async().await;
    let dir = CapabilityDirectory::build(&available);
    // Use the SAME directory (cards + any persisted evidence) to compute the
    // "current assignment" section, so the table and the assignment can never
    // disagree with each other.
    let derived = derive_role_map_from_directory(&available, &dir);
    println!("{}", dir.explain(&derived, decomposition_pin(), role_model));
    Ok(())
}

/// Parse a `--models provider/model,provider/model` spec into declared models.
/// A malformed segment (no `/`, or an empty provider/model side) is a hard error
/// naming the offending segment — previously it was silently dropped, so a user
/// who passed `--models` could still get "no models detected, pass --models" (F7).
/// Blank segments (a trailing or doubled comma) are tolerated.
fn parse_declared_models(spec: &str) -> Result<Vec<AvailableModel>> {
    let mut out = Vec::new();
    for raw in spec.split(',') {
        let seg = raw.trim();
        if seg.is_empty() {
            continue;
        }
        let (provider, model) = seg.split_once('/').ok_or_else(|| {
            anyhow::anyhow!(
                "invalid --models segment '{}': expected 'provider/model' \
                 (e.g. anthropic/claude-sonnet-5)",
                seg
            )
        })?;
        let (provider, model) = (provider.trim(), model.trim());
        if provider.is_empty() || model.is_empty() {
            anyhow::bail!(
                "invalid --models segment '{}': both provider and model must be non-empty \
                 (expected 'provider/model')",
                seg
            );
        }
        out.push(AvailableModel::new(provider, model));
    }
    Ok(out)
}

/// Resolve a recommendation from either declared `--models` or auto-detection
/// (configured keys + a live probe of the local Ollama daemon for pulled models).
async fn resolve_recommendation(models: Option<String>) -> Result<Recommendation> {
    match models {
        Some(spec) => {
            let available = parse_declared_models(&spec)?;
            let directory = CapabilityDirectory::build(&available);
            Ok(derive_role_map_from_directory(&available, &directory).recommendation(&available))
        }
        None => Ok(recommend_configured_async().await),
    }
}

/// Parse an operator-supplied role tag, erroring with the accepted set.
fn parse_role(tag: &str) -> Result<WorkflowRole> {
    WorkflowRole::from_tag(tag).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown role '{}' — expected one of: orchestrate (alias: hard), edit, mechanical, \
             review, local",
            tag
        )
    })
}

async fn recommend_cmd(json: bool, models: Option<String>) -> Result<()> {
    let result = resolve_recommendation(models).await?;

    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }

    println!("Permagent  /  Model recommendations");
    println!("Model data from {KB_SNAPSHOT_DATE}. Prices are estimates for comparing roles.\n");

    if !result.excluded_models.is_empty() {
        println!("Excluded from comparison due to missing or inconsistent rates or unsupported tools · {}",result.excluded_models.join(", "));
    }
    if result.considered.is_empty() {
        println!("No eligible models to compare.");
        if !result.unknown_models.is_empty() {
            println!(
                "Configured but not in the knowledge base: {}",
                result.unknown_models.join(", ")
            );
        }
        println!(
            "\nSet a provider's API key (auto-detected), or pass \
             `--models provider/model,provider/model` to declare what you have."
        );
        return Ok(());
    }

    println!("Considered: {}\n", result.considered.join(", "));
    for r in &result.recommendations {
        let role = format!("{:<11}", r.role.as_str().to_uppercase());
        if r.model.is_empty() {
            println!("  {role} (none) — {}", r.reason);
        } else {
            let fit = if r.floor_met {
                ""
            } else {
                "  (below capability floor)"
            };
            println!(
                "  {role} {}/{}  [{}]  ${:.2} for 1M input + 1M output tokens{fit}",
                r.provider, r.model, r.display_name, r.blended_cost_per_mtok
            );
            println!("              {} — {}", r.role.description(), r.reason);
        }
        for w in &r.warnings {
            println!("              ! {w}");
        }
    }

    if !result.estimated_models.is_empty() {
        println!(
            "\nEstimated from related models in the same family · {}",
            result.estimated_models.join(", ")
        );
    }
    if !result.unknown_models.is_empty() {
        println!(
            "\nNot in the knowledge base (add a row to include in the recommendation): {}",
            result.unknown_models.join(", ")
        );
    }
    if kb_is_stale(chrono::Utc::now().date_naive()) {
        println!(
            "\nThe model data is over three months old. Confirm current prices before starting a large run."
        );
    }
    println!(
        "\nRun `permagent packs apply --dry-run` to preview eligible unassigned roles. \
         Use `permagent packs set --role <r> --provider <p> --model <m>` to change an assignment."
    );
    Ok(())
}

async fn apply_cmd(models: Option<String>, dry_run: bool) -> Result<()> {
    let result = resolve_recommendation(models).await?;
    let configured = configured_role_models();
    let mut to_persist = mappings_to_persist(&result.recommendations);
    to_persist.retain(|(role, _, _)| !configured.iter().any(|(pin, _)| role == pin));
    if to_persist.is_empty() {
        println!("No eligible unconfigured roles to fill. Existing assignments are unchanged.");
        return Ok(());
    }
    if dry_run {
        println!("Would fill these roles (no changes written)");
    } else {
        if !fill_role_models(&to_persist)? {
            anyhow::bail!("A role changed or has a partial configuration. Review `permagent packs show` before applying again.");
        }
        println!("Saved these assignments");
    }
    for (role, provider, model) in &to_persist {
        println!(
            "  {:<11} → {}/{}",
            role.as_str().to_uppercase(),
            provider,
            model
        );
    }
    if dry_run {
        println!("\n(dry run — re-run without --dry-run to persist)");
    } else {
        println!("\nReview all assignments with `permagent packs show`.");
    }
    Ok(())
}

fn assignment(provider: &str, model: &str) -> Result<RoleModel> {
    if provider.trim().is_empty() || model.trim().is_empty() {
        anyhow::bail!("--provider and --model must both be non-empty");
    }
    let pin = RoleModel {
        provider: provider.trim().into(),
        model: model.trim().into(),
    };
    if !role_model_is_enforceable(&pin) {
        if matches!(
            pin.provider.to_ascii_lowercase().as_str(),
            "codex-acp" | "claude-acp"
        ) {
            anyhow::bail!("This ACP worker selects its own model. Use --model current.");
        }
        anyhow::bail!("This provider cannot enforce worker permissions. Choose another provider.");
    }
    Ok(pin)
}

fn set_cmd(role: &str, provider: &str, model: &str) -> Result<()> {
    let role = parse_role(role)?;
    let pin = assignment(provider, model)?;
    set_role_model(role, &pin.provider, &pin.model)
        .map_err(|e| anyhow::anyhow!("failed to persist {}: {}", role.as_str(), e))?;
    println!(
        "Saved {} → {}/{}. Check the dispatch receipt for the model used.",
        role.as_str().to_uppercase(),
        pin.provider,
        pin.model
    );
    Ok(())
}

fn show_cmd(json: bool) -> Result<()> {
    let configured = configured_role_models();
    for (role, rm) in &configured {
        if let Err(why) = assignment(&rm.provider, &rm.model) {
            eprintln!(
                "Warning: {} assignment cannot be honored. {why}",
                role.as_str()
            );
        }
    }

    if json {
        let map: serde_json::Map<String, serde_json::Value> = configured
            .iter()
            .map(|(role, rm)| {
                (
                    role.as_str().to_string(),
                    serde_json::json!({ "provider": rm.provider, "model": rm.model }),
                )
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&map)?);
        return Ok(());
    }

    if configured.is_empty() {
        println!(
            "No saved role assignments. Delegated work can use automatic routing. \
             Run `permagent packs recommend` to see candidate models."
        );
        return Ok(());
    }
    println!("Configured role → model routing:");
    for (role, rm) in &configured {
        println!(
            "  {:<11} → {}/{}",
            role.as_str().to_uppercase(),
            rm.provider,
            rm.model
        );
    }
    let unset: Vec<&str> = WorkflowRole::all()
        .iter()
        .filter(|r| !configured.iter().any(|(cr, _)| cr == *r))
        .map(|r| r.as_str())
        .collect();
    if !unset.is_empty() {
        println!("  Automatic routing available for {}", unset.join(", "));
    }
    Ok(())
}

fn clear_cmd(role: Option<&str>) -> Result<()> {
    match role {
        Some(tag) => {
            let role = parse_role(tag)?;
            clear_role_model(role)
                .map_err(|e| anyhow::anyhow!("failed to clear {}: {}", role.as_str(), e))?;
            println!(
                "Cleared the saved {} assignment. Automatic routing can apply.",
                role.as_str().to_uppercase()
            );
        }
        None => {
            for role in WorkflowRole::all() {
                clear_role_model(role)
                    .map_err(|e| anyhow::anyhow!("failed to clear {}: {}", role.as_str(), e))?;
            }
            println!("Cleared all saved assignments. Automatic routing can apply.");
        }
    }
    Ok(())
}

#[derive(clap::Subcommand, Debug)]
pub enum PacksCommand {
    /// Recommend the best-fit model per workflow role among your configured models
    Recommend {
        /// Print the recommendation as JSON (for tooling / the Build tab)
        #[arg(long)]
        json: bool,
        /// Override auto-detection with a comma-separated list of provider/model pairs
        #[arg(long, value_name = "PROVIDER/MODEL,...")]
        models: Option<String>,
    },
    /// Fill eligible unassigned roles and preserve existing pins
    Apply {
        /// Override auto-detection with a comma-separated list of provider/model pairs
        #[arg(long, value_name = "PROVIDER/MODEL,...")]
        models: Option<String>,
        /// Print what would change without writing anything
        #[arg(long)]
        dry_run: bool,
    },
    /// Pin one role's model explicitly (overrides the recommendation for that role)
    Set {
        /// Role: orchestrate (alias: hard), edit, mechanical, review, or local
        #[arg(long)]
        role: String,
        /// Provider id (e.g. anthropic, openai, ollama)
        #[arg(long)]
        provider: String,
        /// Model id (e.g. claude-sonnet-5)
        #[arg(long)]
        model: String,
    },
    /// Show the currently saved role assignments
    Show {
        /// Print the mapping as JSON
        #[arg(long)]
        json: bool,
    },
    /// Print the capability directory: per-model billing/cost/strengths,
    /// per-role graduated/unrated, and the current role assignment with why
    Directory {
        /// Print the directory as JSON (without --refresh, prints the last
        /// persisted file — never triggers a live probe)
        #[arg(long)]
        json: bool,
        /// Rebuild from current config + a live Ollama probe, and persist it
        #[arg(long)]
        refresh: bool,
    },
    /// Clear one or all saved role assignments to allow automatic routing
    Clear {
        /// Role to clear; omit to clear every role
        #[arg(long)]
        role: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assignments_match_worker_dispatch_rules() {
        for provider in [" cursor-agent ", "Cursor_Agent"] {
            assert!(assignment(provider, "anything").is_err());
        }
        for provider in ["claude-acp", "codex-acp"] {
            assert!(assignment(provider, "arbitrary").is_err());
            assert!(assignment(provider, " current ").is_ok());
        }
        assert!(assignment("ollama", " ").is_err());
        assert_eq!(
            assignment(" ollama ", " local:tag ").unwrap().model,
            "local:tag"
        );
    }

    #[test]
    fn parse_declared_models_parses_and_trims_valid_pairs() {
        let out = parse_declared_models(" anthropic/claude-sonnet-5 , ollama/qwen3-coder ")
            .expect("valid spec must parse");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], AvailableModel::new("anthropic", "claude-sonnet-5"));
        assert_eq!(out[1], AvailableModel::new("ollama", "qwen3-coder"));
    }

    #[test]
    fn parse_declared_models_tolerates_blank_segments() {
        // Trailing / doubled commas are ignored, not errors.
        let out =
            parse_declared_models("anthropic/claude-sonnet-5,,").expect("blanks are tolerated");
        assert_eq!(out.len(), 1);
    }

    /// F7: a segment with no `/` is a hard error naming it — NOT silently dropped
    /// (which previously produced a misleading "no models detected" for a user who
    /// clearly passed `--models`).
    #[test]
    fn parse_declared_models_errors_on_missing_slash_naming_the_segment() {
        let err = parse_declared_models("anthropic/claude-sonnet-5,gpt-5.6")
            .expect_err("a segment without '/' must error");
        let msg = err.to_string();
        assert!(
            msg.contains("gpt-5.6"),
            "error must name the bad segment: {msg}"
        );
        assert!(
            msg.contains("provider/model"),
            "error must state the format: {msg}"
        );
    }

    /// F7: an empty provider or model side is a hard error naming the segment.
    #[test]
    fn parse_declared_models_errors_on_empty_side() {
        let err = parse_declared_models("/claude-sonnet-5").expect_err("empty provider must error");
        assert!(err.to_string().contains("/claude-sonnet-5"));

        let err = parse_declared_models("anthropic/").expect_err("empty model must error");
        assert!(err.to_string().contains("anthropic/"));
    }
}
