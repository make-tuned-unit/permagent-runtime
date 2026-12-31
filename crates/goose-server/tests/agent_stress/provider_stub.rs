//! A scripted `Provider` for the stress suite, recorded through the existing
//! `TestProvider` (providers/testprovider.rs). No network, no model.
//!
//! Faults: `Reply(text)`, `Fail(err)`, `Empty`. Anything beyond the script is an
//! error so an unexpected extra model call fails the scenario loudly.

#![allow(dead_code)]

use async_trait::async_trait;
use permagent::conversation::message::Message;
use permagent::model::ModelConfig;
use permagent::providers::base::{
    stream_from_single_message, MessageStream, Provider, ProviderUsage, Usage,
};
use permagent::providers::errors::ProviderError;
use permagent::providers::testprovider::TestProvider;
use rmcp::model::Tool;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

pub enum Step {
    Reply(String),
    Fail(ProviderError),
    Empty,
}

pub struct ScriptedProvider {
    model: ModelConfig,
    script: Mutex<VecDeque<Step>>,
    pub calls: Mutex<Vec<String>>,
}

impl ScriptedProvider {
    pub fn new(model: &str, steps: Vec<Step>) -> Arc<Self> {
        Arc::new(Self {
            model: ModelConfig::new_or_fail(model),
            script: Mutex::new(steps.into()),
            calls: Mutex::new(Vec::new()),
        })
    }
    pub fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[async_trait]
impl Provider for ScriptedProvider {
    fn get_name(&self) -> &str {
        "scripted-stress"
    }

    fn cost_tier(&self) -> permagent::session::CostTier {
        permagent::session::CostTier::LocalFree
    }

    async fn stream(
        &self,
        _model_config: &ModelConfig,
        _session_id: &str,
        _system: &str,
        messages: &[Message],
        _tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let last = messages
            .last()
            .map(|m| m.as_concat_text())
            .unwrap_or_default();
        self.calls.lock().unwrap().push(last);
        let step = self.script.lock().unwrap().pop_front();
        match step {
            Some(Step::Reply(text)) => Ok(stream_from_single_message(
                Message::assistant().with_text(text),
                ProviderUsage::new("scripted".to_string(), Usage::default()),
            )),
            Some(Step::Empty) => Ok(stream_from_single_message(
                Message::assistant().with_text(""),
                ProviderUsage::new("scripted".to_string(), Usage::default()),
            )),
            Some(Step::Fail(e)) => Err(e),
            None => Err(ProviderError::ExecutionError(
                "ScriptedProvider: script exhausted (unexpected extra model call)".into(),
            )),
        }
    }

    fn get_model_config(&self) -> ModelConfig {
        self.model.clone()
    }
}

/// Ask the stub (through the recording TestProvider) once and return the text.
pub async fn ask(
    inner: Arc<ScriptedProvider>,
    record_to: &Path,
    prompt: &str,
) -> Result<String, ProviderError> {
    let tp = TestProvider::new_recording(inner, record_to.to_string_lossy().to_string());
    let cfg = tp.get_model_config();
    let (msg, _usage) = tp
        .complete(&cfg, "stress-session", "judge", &[Message::user().with_text(prompt)], &[])
        .await?;
    Ok(msg.as_concat_text())
}
