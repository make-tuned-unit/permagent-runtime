mod acp_tooling;
pub mod amp_acp;
pub mod anthropic;
pub mod api_client;
pub mod apple_fm;
pub mod avian;
pub mod azure;
pub mod azureauth;
pub mod base;
#[cfg(feature = "aws-providers")]
pub mod bedrock;
pub mod canonical;
pub mod cassette;
pub mod catalog;
pub mod chatgpt_codex;
pub mod claude_acp;
pub mod claude_code;
pub(crate) mod cli_common;
pub mod codex;
pub mod codex_acp;
pub mod configured;
pub mod copilot_acp;
pub mod credentials;
pub mod cursor_agent;
pub mod databricks;
pub mod embedding;
pub mod errors;
pub mod formats;
mod gcpauth;
pub mod gcpvertexai;
pub mod gemini_cli;
pub mod gemini_oauth;
pub mod githubcopilot;
pub mod google;
pub mod inflight;
mod init;
pub mod inventory;
pub mod kimicode;
pub mod litellm;
#[cfg(feature = "local-inference")]
pub mod local_inference;
pub mod model_family;
pub mod nanogpt;
pub mod oauth;
pub mod oauth_device_flow;
pub mod ollama;
pub mod openai;
pub mod openai_compatible;
mod openai_pacing;
pub mod openrouter;
pub mod pi_acp;
pub mod provider_registry;
pub mod provider_test;
pub mod refusal;
mod retry;
#[cfg(feature = "aws-providers")]
pub mod sagemaker_tgi;
pub mod shared_pacer;
pub mod snowflake;
pub mod sovereign_guard;
pub mod stream_budget;
pub mod testprovider;
pub mod tetrate;
pub mod toolshim;
pub mod usage_estimator;
pub mod utils;
pub mod venice;
pub mod wait_status;
pub mod xai;
pub mod zai;

pub use init::{
    cleanup_provider, create, create_with_default_model, create_with_named_model,
    get_from_registry, inventory_identity, providers, refresh_custom_providers,
    registered_adapters, RegisteredAdapter,
};
#[cfg(test)]
pub(crate) use retry::ProviderRetry;
pub use retry::{retry_operation, RetryConfig};

#[cfg(test)]
mod provenance_tests;
