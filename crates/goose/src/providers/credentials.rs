//! Which built providers hold credentials that were changed since.
//!
//! A provider reads its key once, when it is built. After a key was stored,
//! removed or given another source, [`mark_changed`] is called for its
//! provider. Whoever keeps a provider from one turn to the next asks
//! [`Provider::credentials_stale`] and builds it again with [`rebuild`].
//!
//! Only a change made by the person counts. A provider that renews a token of
//! its own while it works stores it too, and must not go stale by that.

use super::base::Provider;
use super::configured::is_provider_configured;
use crate::agents::ExtensionConfig;
use crate::model::ModelConfig;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

static CHANGES: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Default::default);

/// Reading a key can wait this long for the person to answer macOS.
const REBUILD_TIMEOUT: Duration = Duration::from_secs(30);

pub fn mark_changed(provider: &str) {
    let mut changes = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    *changes.entry(provider.to_string()).or_default() += 1;
}

fn changes_of(provider: &str) -> u64 {
    let changes = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    changes.get(provider).copied().unwrap_or_default()
}

/// How often a provider's credentials had changed when it was built.
pub struct CredentialStamp {
    provider: String,
    changes: u64,
}

impl CredentialStamp {
    /// Taken before the provider is built, so that a change in the middle of
    /// building counts.
    pub fn take(provider: &str) -> Self {
        Self {
            provider: provider.to_string(),
            changes: changes_of(provider),
        }
    }

    pub fn is_stale(&self) -> bool {
        changes_of(&self.provider) != self.changes
    }
}

/// Build a provider again with the credentials that are stored now. The error
/// is the sentence for the person.
pub async fn rebuild(
    name: &str,
    model: ModelConfig,
    extensions: Vec<ExtensionConfig>,
) -> Result<Arc<dyn Provider>, String> {
    let entry = super::get_from_registry(name).await.ok();
    let shown = entry
        .as_ref()
        .map_or(name, |entry| entry.metadata().display_name.as_str())
        .to_string();
    let runtime = tokio::runtime::Handle::current();
    // Not on an async thread: a read of the keychain blocks.
    let work = tokio::task::spawn_blocking(move || {
        let entry = entry?;
        // Some providers can be built without their key and fail only when used.
        let metadata = entry.metadata();
        let has_key = metadata.config_keys.iter().any(|k| k.secret && k.primary);
        if has_key && !is_provider_configured(metadata, entry.provider_type()) {
            return None;
        }
        runtime.block_on(entry.create(model, extensions)).ok()
    });
    match tokio::time::timeout(REBUILD_TIMEOUT, work).await {
        Ok(Ok(Some(provider))) => Ok(provider),
        _ => {
            tracing::warn!(
                provider = %name,
                "The provider could not be built again after its credentials changed"
            );
            Err(format!(
                "{shown} cannot be used now: its key was removed or cannot be read. \
                 Add a key in Settings → Models, or choose another model for this chat."
            ))
        }
    }
}
