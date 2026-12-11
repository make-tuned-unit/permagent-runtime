//! models.dev -> canonical-model conversion, shared by the build tool and the
//! runtime price refresh.
//!
//! There used to be one converter, inside the `build_canonical_models` binary.
//! A runtime refresh that re-implemented it would drift from the bundled table
//! the first time either side changed (a renamed provider, a new modality), and
//! the symptom would be two registries that disagree about what a model is
//! called, i.e. a price that resolves on one and silently misses on the other.
//! So both callers go through [`registry_from_models_dev`], and a test pins its
//! output against rows of the bundled JSON.

use super::{
    canonical_name, CanonicalModel, CanonicalModelRegistry, Limit, Modalities, Modality, Pricing,
};
use anyhow::{Context, Result};
use serde_json::Value;

/// The upstream price/metadata scrape both the bundled table and the runtime
/// refresh are built from.
pub const MODELS_DEV_API_URL: &str = "https://models.dev/api.json";

const DEFAULT_CONTEXT_LIMIT: usize = 128_000;

/// models.dev spells a few providers differently from the ids this codebase
/// (and the canonical table) use.
pub fn normalize_provider_name(provider: &str) -> &str {
    match provider {
        "llama" => "meta-llama",
        "xai" => "x-ai",
        "mistral" => "mistralai",
        _ => provider,
    }
}

fn get_string(value: &Value, field: &str) -> Option<String> {
    value.get(field).and_then(|v| v.as_str()).map(String::from)
}

fn parse_modalities(model_data: &Value, field: &str) -> Vec<Modality> {
    model_data
        .get("modalities")
        .and_then(|m| m.get(field))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter_map(|s| {
                    serde_json::from_value(serde_json::Value::String(s.to_string())).ok()
                })
                .collect()
        })
        .unwrap_or_else(|| vec![Modality::Text])
}

/// Convert one models.dev model entry. Returns the model's name within its
/// provider (the registry key) and the canonical row.
pub fn process_model(
    model_id: &str,
    model_data: &Value,
    normalized_provider: &str,
) -> Result<(String, CanonicalModel)> {
    let name = model_data["name"]
        .as_str()
        .with_context(|| format!("Model {} missing name", model_id))?;

    let canonical_id = canonical_name(normalized_provider, model_id);

    let modalities = Modalities {
        input: parse_modalities(model_data, "input"),
        output: parse_modalities(model_data, "output"),
    };

    let cost = match model_data.get("cost") {
        Some(c) if !c.is_null() => Pricing {
            input: c.get("input").and_then(|v| v.as_f64()),
            output: c.get("output").and_then(|v| v.as_f64()),
            cache_read: c.get("cache_read").and_then(|v| v.as_f64()),
            cache_write: c.get("cache_write").and_then(|v| v.as_f64()),
        },
        _ => Pricing {
            input: None,
            output: None,
            cache_read: None,
            cache_write: None,
        },
    };

    let limit = Limit {
        context: model_data
            .get("limit")
            .and_then(|l| l.get("context"))
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_CONTEXT_LIMIT as u64) as usize,
        output: model_data
            .get("limit")
            .and_then(|l| l.get("output"))
            .and_then(|v| v.as_u64())
            .map(|v| v as usize),
    };

    let canonical_model = CanonicalModel {
        id: canonical_id.clone(),
        name: name.to_string(),
        family: get_string(model_data, "family"),
        attachment: model_data.get("attachment").and_then(|v| v.as_bool()),
        reasoning: model_data.get("reasoning").and_then(|v| v.as_bool()),
        tool_call: model_data
            .get("tool_call")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        temperature: model_data.get("temperature").and_then(|v| v.as_bool()),
        knowledge: get_string(model_data, "knowledge"),
        release_date: get_string(model_data, "release_date"),
        last_updated: get_string(model_data, "last_updated"),
        modalities,
        open_weights: model_data.get("open_weights").and_then(|v| v.as_bool()),
        cost,
        limit,
    };

    let model_name = canonical_id
        .strip_prefix(&format!("{}/", normalized_provider))
        .unwrap_or(model_id)
        .to_string();

    Ok((model_name, canonical_model))
}

/// What [`registry_from_models_dev`] built, and how much of the input it could
/// not use.
pub struct ModelsDevConversion {
    pub registry: CanonicalModelRegistry,
    pub converted: usize,
    /// Entries dropped for lacking a `name`. One malformed upstream row must not
    /// block every future refresh, so it is counted rather than fatal; the
    /// caller's row-count validation is what catches a scrape that is wrong
    /// wholesale.
    pub skipped: usize,
}

/// Convert a whole models.dev `api.json` document into a registry.
pub fn registry_from_models_dev(json: &Value) -> Result<ModelsDevConversion> {
    let providers_obj = json
        .as_object()
        .context("Expected object in models.dev response")?;

    let mut registry = CanonicalModelRegistry::new();
    let mut converted = 0;
    let mut skipped = 0;

    for (provider_key, provider_data) in providers_obj {
        let Some(models) = provider_data.get("models").and_then(|v| v.as_object()) else {
            continue;
        };
        let normalized_provider = normalize_provider_name(provider_key);
        for (model_id, model_data) in models {
            match process_model(model_id, model_data, normalized_provider) {
                Ok((model_name, canonical_model)) => {
                    registry.register(normalized_provider, &model_name, canonical_model);
                    converted += 1;
                }
                Err(_) => skipped += 1,
            }
        }
    }

    Ok(ModelsDevConversion {
        registry,
        converted,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// The converter must reproduce what the bundled table already holds for
    /// the same upstream entry. Each fixture is built FROM a bundled row by
    /// inverting the id mapping (so the test follows the data through every
    /// regeneration instead of pinning one scrape's values), converted, and
    /// compared field for field. A change to the conversion that alters any
    /// field (cost columns, modalities, limits, provider renames) fails here
    /// instead of silently shifting prices.
    #[test]
    fn conversion_reproduces_bundled_rows() {
        let bundled = CanonicalModelRegistry::bundled().unwrap();
        // (canonical provider, model, the provider key models.dev uses for it)
        let samples = [
            ("zai", "glm-5.3", "zai"),
            ("anthropic", "claude-haiku-4.5", "anthropic"),
            ("x-ai", "grok-4.5", "xai"),
            ("deepseek", "deepseek-flash", "deepseek"),
        ];

        let mut doc = serde_json::Map::new();
        for (provider, model, upstream_key) in samples {
            let row = bundled
                .get(provider, model)
                .unwrap_or_else(|| panic!("{provider}/{model} left the bundled table"));
            let mut entry = serde_json::to_value(row).unwrap();
            entry.as_object_mut().unwrap().remove("id");
            doc.insert(
                upstream_key.to_string(),
                json!({ "models": { model: entry } }),
            );
        }

        let converted = registry_from_models_dev(&Value::Object(doc)).unwrap();
        assert_eq!((converted.converted, converted.skipped), (samples.len(), 0));
        for (provider, model, _) in samples {
            let ours = converted
                .registry
                .get(provider, model)
                .unwrap_or_else(|| panic!("{provider}/{model} was not produced"));
            assert_eq!(
                serde_json::to_value(ours).unwrap(),
                serde_json::to_value(bundled.get(provider, model).unwrap()).unwrap(),
                "{provider}/{model}"
            );
        }
    }

    #[test]
    fn an_entry_without_a_name_is_skipped_not_fatal() {
        let doc = json!({"zai": {"models": {
            "nameless": {"cost": {"input": 1.0, "output": 2.0}},
            "ok": {"name": "Ok"}
        }}});
        let converted = registry_from_models_dev(&doc).unwrap();
        assert_eq!((converted.converted, converted.skipped), (1, 1));
        assert!(converted.registry.get("zai", "ok").is_some());
    }

    #[test]
    fn a_document_that_is_not_an_object_is_an_error() {
        assert!(registry_from_models_dev(&json!([])).is_err());
    }
}
