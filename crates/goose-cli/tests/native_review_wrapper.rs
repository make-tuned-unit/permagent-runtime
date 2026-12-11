use async_trait::async_trait;
use permagent::conversation::message::Message;
use permagent::model::ModelConfig;
use permagent::providers::base::{MessageStream, Provider};
use permagent::providers::errors::ProviderError;
use permagent::providers::sovereign_guard::SovereignGuardProvider;
use rmcp::model::Tool;
use std::sync::Arc;

struct Adapter {
    audited: bool,
}

#[async_trait]
impl Provider for Adapter {
    fn supports_native_pretransport_gate(&self) -> bool {
        self.audited
    }
    fn get_name(&self) -> &str {
        "review-test"
    }
    fn get_model_config(&self) -> ModelConfig {
        ModelConfig::new("review-test-model").unwrap()
    }
    async fn stream(
        &self,
        _: &ModelConfig,
        _: &str,
        _: &str,
        _: &[Message],
        _: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        panic!("capability inspection must never send a request")
    }
}

#[test]
fn audited_review_adapter_survives_factory_guard() {
    let wrapped = SovereignGuardProvider::wrap(Arc::new(Adapter { audited: true }));
    assert!(wrapped.supports_native_pretransport_gate());
    // Nested guards must preserve the same capability without unwrapping egress protection.
    assert!(SovereignGuardProvider::wrap(wrapped).supports_native_pretransport_gate());
}

#[test]
fn wrapping_does_not_authorize_unaudited_transport() {
    let wrapped = SovereignGuardProvider::wrap(Arc::new(Adapter { audited: false }));
    assert!(!wrapped.supports_native_pretransport_gate());
    assert!(!SovereignGuardProvider::wrap(wrapped).supports_native_pretransport_gate());
}
