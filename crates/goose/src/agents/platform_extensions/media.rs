//! Media — image generation as an agent ability (`generate_image`).
//!
//! One tool, text-to-image only. The owner's ruling
//! (`docs/design/MEDIA_GENERATION_RESEARCH.md` §1.1.6): personal photos never
//! leave the machine, so there is no edit, inpaint or image-input path at all —
//! not gated, not built. The tool sends the prompt text and nothing else.
//!
//! Only the user can switch the extension on (Settings → Tools): it is in
//! `OWNER_ENABLED_ONLY`, so the agent's `manage_extensions` refuses to enable
//! it. What a call does, in order, and why the order:
//!
//! 1. **Validate** the arguments (prompt length, an explicit size and quality —
//!    the API's `auto` cannot be priced, so it is never sent). A **sovereign**
//!    context is refused right here, through the egress guard so the refusal
//!    is audited, before any key, price or budget check can answer instead.
//! 2. **Estimate** the cost from the vendor's own token formula plus the
//!    prompt, times [`ESTIMATE_MARGIN`], and **refuse above the per-call
//!    ceiling** (`media_image_max_cost_usd`, default [`DEFAULT_MAX_COST_USD`];
//!    `0` refuses all). Never a silent downscale: the refusal says how to raise
//!    the ceiling.
//! 3. **Key** — the OpenAI key the chat provider already uses; never sent to
//!    any host but api.openai.com.
//! 4. **Session**: only a `User` chat (nobody sees an image made in a
//!    gateway, sub-agent, scheduled, hidden, ACP or terminal session), and
//!    only the chat the user is in: a child chat (a parent link, or the
//!    durable `start_agent` marker once a delete has cleared that link) is
//!    refused, since nobody watches it and it would get a fresh per-chat cap.
//! 5. **Per-chat cap** (`media_image_session_max_usd`, default
//!    [`DEFAULT_SESSION_MAX_USD`]) over this chat's settled image spend plus
//!    open image holds, then **reserve** the margin-inclusive estimate against
//!    the session/task budget — the same hold every paid provider call takes
//!    (`council::debate` is the template), so the existing gates and hard
//!    ceilings apply. One lock spans both.
//! 6. **Egress guard** again, immediately before the request (a failed audit
//!    write still refuses, fail-closed), then the hold is marked
//!    dispatch-possible.
//! 7. **Send**, then **settle** the hold from the response's `usage` into the
//!    session cost ledger.
//! 8. **Save** the PNG as a session attachment (served by
//!    `GET /api/sessions/{id}/attachments/{aid}`), and return a text part for
//!    the model plus the image with `audience: [user]` — carrying only the
//!    attachment reference when the file was saved, so the transcript does not
//!    grow by the base64 — which is filtered out of every later model request
//!    (`MessageContent::filter_for_audience` via `observation_mask::model_view`).
//!
//! The provider is a small seam ([`ImageProvider`]); OpenAI's GPT Image 2.6 is
//! the only variant. It reports token usage, so the token-based ledger prices
//! it with no new money path. The local mflux sidecar is deliberately NOT a
//! route here (the research doc: do not ship it).

pub mod openai_images;

use std::path::PathBuf;
use std::time::Duration;

use crate::agents::extension::PlatformExtensionContext;
use crate::agents::mcp_client::{Error, McpClientTrait};
use crate::agents::tool_execution::ToolCallContext;
use crate::config::Config;
use crate::cost_router::budget::BudgetConfig;
use crate::providers::base::Usage;
use crate::providers::canonical::{cache_savings_of, cost_breakdown, maybe_get_pricing, Pricing};
use crate::session::session_manager::{
    is_start_agent_child, CallProvenance, ProviderReservationIdentity,
};
use crate::session::{
    budget_task_id, CostLedgerRow, CostReservationOutcome, CostTier, Session, SessionManager,
    SessionType,
};
use async_trait::async_trait;
use base64::Engine as _;
use rmcp::model::{
    AnnotateAble, CallToolResult, Content, Implementation, InitializeResult, JsonObject,
    ListToolsResult, Meta, RawContent, RawImageContent, Role, ServerCapabilities, Tool,
    ToolAnnotations,
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

pub static EXTENSION_NAME: &str = "media";
pub const GENERATE_IMAGE_TOOL: &str = "generate_image";

/// Config key: the most one `generate_image` call may be ESTIMATED to cost
/// (with [`ESTIMATE_MARGIN`]), in USD. `0` refuses every call. Proposal-only
/// for the agent (the `budget` class in `configure_app`): raising its own
/// spending cap is the user's decision.
pub const MAX_COST_KEY: &str = "media_image_max_cost_usd";

/// Default per-call ceiling. Chosen to separate the vendor's tiers cleanly:
/// every size at `low`..`xhigh` holds at most ~$0.125 (1024x1024 `xhigh`:
/// $0.094 of image output plus at most $0.02 for a 4,000-character prompt,
/// times the 10% margin), while `max` starts at $0.181 held (landscape) and is
/// $0.211 square before the margin — four times `high` for the same picture.
/// So the default lets every ordinary request through and makes the one tier
/// that costs several times more an explicit user decision. It is 15% of the
/// smallest task budget band (soft $1).
pub const DEFAULT_MAX_COST_USD: f64 = 0.15;

/// Config key: the most image generation may spend in ONE chat session,
/// settled spend plus open holds, in USD. `0` refuses every call. Also
/// proposal-only (`budget` class).
pub const SESSION_MAX_KEY: &str = "media_image_session_max_usd";

/// Default per-chat cap: about ten medium square images (~$0.044 each). The
/// task and session budget bands cover ALL spend; this bounds what image
/// generation alone can take from a chat even once the user has switched it
/// on, at half the smallest task band.
pub const DEFAULT_SESSION_MAX_USD: f64 = 0.50;

/// The estimate is the vendor's own token formula, but the response's usage
/// can come in slightly above it; every comparison and every budget hold uses
/// the estimate times this margin.
pub const ESTIMATE_MARGIN: f64 = 1.1;

/// Config key: which image model to use (one of the provider's supported
/// models; anything else is refused rather than sent unpriced).
pub const MODEL_KEY: &str = "media_image_model";

/// Our own cap on prompt length (the vendor allows 32,000 characters). Keeps
/// the input side of the estimate bounded at ~$0.02.
pub const MAX_PROMPT_CHARS: usize = 4_000;

/// Prompt tokens are estimated as one per character (an over-count for
/// English, about right for CJK) plus this fixed allowance.
const PROMPT_TOKEN_OVERHEAD: u64 = 64;

/// `_meta` key on the returned image part: where the daemon saved it. The
/// renderer then loads the served file instead of holding the base64 twice
/// (`TOOL_IMAGE_ATTACHMENT_META` in the command-center store).
pub const ATTACHMENT_META_KEY: &str = "permagent/attachment";

/// The vendor says complex prompts "may take up to 2 minutes".
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

/// How long the budget hold lives before reconciliation (the Council's value).
const RESERVATION_LEASE_HOURS: i64 = 2;

// ── Request ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageSize {
    Square,
    Landscape,
    Portrait,
}

impl ImageSize {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1024x1024" | "square" => Some(Self::Square),
            "1536x1024" | "landscape" => Some(Self::Landscape),
            "1024x1536" | "portrait" => Some(Self::Portrait),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Square => "1024x1024",
            Self::Landscape => "1536x1024",
            Self::Portrait => "1024x1536",
        }
    }

    pub fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Square => (1024, 1024),
            Self::Landscape => (1536, 1024),
            Self::Portrait => (1024, 1536),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageQuality {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ImageQuality {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::Xhigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

/// A validated `generate_image` call: text in, one image out.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageRequest {
    pub prompt: String,
    pub size: ImageSize,
    pub quality: ImageQuality,
    pub transparent_background: bool,
}

/// Argument names that would mean "edit or use this image". Refused with the
/// reason, so a model reaching for an edit learns it does not exist.
const IMAGE_INPUT_ARGS: &[&str] = &["image", "images", "input_image", "mask", "image_url"];

pub fn parse_request(args: Option<&JsonObject>) -> Result<ImageRequest, String> {
    let empty = JsonObject::new();
    let args = args.unwrap_or(&empty);
    if let Some(key) = IMAGE_INPUT_ARGS.iter().find(|k| args.contains_key(**k)) {
        return Err(format!(
            "generate_image takes a text prompt only (`{key}` is not accepted): it cannot \
             edit, extend or restyle an existing image or photo. Describe the picture you \
             want in words instead."
        ));
    }
    let prompt = args
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if prompt.is_empty() {
        return Err("`prompt` is required: describe the image to generate.".to_string());
    }
    let chars = prompt.chars().count();
    if chars > MAX_PROMPT_CHARS {
        return Err(format!(
            "`prompt` is {chars} characters; the limit is {MAX_PROMPT_CHARS}. Shorten it."
        ));
    }
    let size = match args.get("size") {
        None | Some(Value::Null) => ImageSize::Square,
        Some(v) => v.as_str().and_then(ImageSize::parse).ok_or_else(|| {
            "`size` must be 1024x1024 (square), 1536x1024 (landscape) or 1024x1536 \
             (portrait)."
                .to_string()
        })?,
    };
    let quality = match args.get("quality") {
        None | Some(Value::Null) => ImageQuality::Medium,
        Some(v) => v.as_str().and_then(ImageQuality::parse).ok_or_else(|| {
            "`quality` must be one of low, medium, high, xhigh, max (`auto` is not \
             accepted: its cost cannot be known before the call)."
                .to_string()
        })?,
    };
    let transparent_background = match args.get("transparent_background") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("`transparent_background` must be true or false.".to_string()),
    };
    Ok(ImageRequest {
        prompt: prompt.to_string(),
        size,
        quality,
        transparent_background,
    })
}

// ── Provider seam ───────────────────────────────────────────────────────────

/// Which vendor makes the image. One variant today; a second provider is a
/// new arm in each method below, not a rewrite of the tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageProvider {
    OpenAi,
}

impl ImageProvider {
    /// Canonical provider id, as the price table and the ledger spell it.
    pub fn id(self) -> &'static str {
        match self {
            Self::OpenAi => openai_images::PROVIDER_ID,
        }
    }

    pub fn endpoint(self) -> &'static str {
        match self {
            Self::OpenAi => openai_images::GENERATIONS_URL,
        }
    }

    pub fn api_key_secret(self) -> &'static str {
        match self {
            Self::OpenAi => openai_images::API_KEY_SECRET,
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            Self::OpenAi => openai_images::DEFAULT_MODEL,
        }
    }

    pub fn supported_models(self) -> &'static [&'static str] {
        match self {
            Self::OpenAi => openai_images::SUPPORTED_MODELS,
        }
    }

    pub fn build_request(self, model: &str, req: &ImageRequest) -> Value {
        match self {
            Self::OpenAi => openai_images::build_request(model, req),
        }
    }

    pub fn parse_success(self, body: &str) -> Result<openai_images::GeneratedImage, String> {
        match self {
            Self::OpenAi => openai_images::parse_success(body),
        }
    }

    pub fn error_message(self, status: u16, body: &str) -> String {
        match self {
            Self::OpenAi => openai_images::error_message(status, body),
        }
    }

    pub fn estimate_output_tokens(self, req: &ImageRequest) -> u64 {
        let (w, h) = req.size.dimensions();
        match self {
            Self::OpenAi => openai_images::estimate_output_tokens(w, h, req.quality),
        }
    }
}

/// What a call is estimated to cost before it is sent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostEstimate {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// The vendor-formula estimate.
    pub usd: f64,
    /// `usd` times [`ESTIMATE_MARGIN`]: what is compared and held.
    pub hold_usd: f64,
}

/// `None` only when the model has no input or output rate — such a call is
/// refused, never sent unpriced.
pub fn estimate_cost(
    provider: ImageProvider,
    req: &ImageRequest,
    pricing: &Pricing,
) -> Option<CostEstimate> {
    let input_rate = pricing.input?;
    let output_rate = pricing.output?;
    let input_tokens = req.prompt.chars().count() as u64 + PROMPT_TOKEN_OVERHEAD;
    let output_tokens = provider.estimate_output_tokens(req);
    let usd = (input_tokens as f64 * input_rate + output_tokens as f64 * output_rate) / 1.0e6;
    Some(CostEstimate {
        input_tokens,
        output_tokens,
        usd,
        hold_usd: usd * ESTIMATE_MARGIN,
    })
}

/// The refusal for a call estimated above the ceiling: what it would cost, what
/// the ceiling is, how to get the image cheaper, and how to raise the ceiling.
pub fn ceiling_refusal(req: &ImageRequest, estimate: &CostEstimate, ceiling_usd: f64) -> String {
    format!(
        "NOT GENERATED — this image ({size}, {quality} quality) is estimated at \
         ${cost:.3} (the vendor's token count plus a 10% margin for usage above the \
         estimate), above the per-image cost ceiling of ${ceiling:.2}. Nothing was sent and \
         nothing was charged. Tell the user, and offer a cheaper setting (a lower `quality`; \
         landscape and portrait cost less than square). To allow it, the user can raise \
         `{key}` (USD per image) in Permagent's config.yaml or the MEDIA_IMAGE_MAX_COST_USD \
         environment variable, or ask you to propose the change with configure_propose \
         (class budget), which they approve in the Decision Inbox.",
        size = req.size.as_str(),
        quality = req.quality.as_str(),
        cost = estimate.hold_usd,
        ceiling = ceiling_usd,
        key = MAX_COST_KEY,
    )
}

/// The resolved settings for one call.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaSettings {
    pub provider: ImageProvider,
    pub model: String,
    pub max_cost_usd: f64,
    pub session_max_usd: f64,
}

/// A configured cap, or `default` when unset, NaN, infinite or negative.
/// `0` is kept: it means "refuse every call".
pub fn sanitize_cap(configured: Option<f64>, default: f64) -> f64 {
    configured
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(default)
}

/// Read the settings from config. Refuses (rather than guesses) when the model
/// is not one the price table covers, or when `OPENAI_HOST` points somewhere
/// other than OpenAI: the key the user configured for that host must not be
/// sent to api.openai.com, nor the image request to a host we cannot price.
pub fn load_settings() -> Result<MediaSettings, String> {
    let config = Config::global();
    let provider = ImageProvider::OpenAi;
    let model = config
        .get_param::<String>(MODEL_KEY)
        .ok()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| provider.default_model().to_string());
    if !provider.supported_models().contains(&model.as_str()) {
        return Err(format!(
            "`{MODEL_KEY}` is set to `{model}`, which image generation does not support. \
             Supported: {}.",
            provider.supported_models().join(", ")
        ));
    }
    if let Ok(host) = config.get_param::<String>("OPENAI_HOST") {
        if !is_openai_host(&host) {
            return Err(
                "Image generation calls api.openai.com directly, but OPENAI_HOST points at a \
                 different host, so the OpenAI key configured here may belong to that host. \
                 Not sending it. Unset OPENAI_HOST (or point it at https://api.openai.com) to \
                 use image generation."
                    .to_string(),
            );
        }
    }
    let max_cost = config.get_param::<f64>(MAX_COST_KEY).ok();
    let session_max = config.get_param::<f64>(SESSION_MAX_KEY).ok();
    Ok(MediaSettings {
        provider,
        model,
        max_cost_usd: sanitize_cap(max_cost, DEFAULT_MAX_COST_USD),
        session_max_usd: sanitize_cap(session_max, DEFAULT_SESSION_MAX_USD),
    })
}

/// Exact hostname match, the same rule the OpenAI provider uses.
fn is_openai_host(host: &str) -> bool {
    url::Url::parse(host.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .is_some_and(|h| h == openai_images::API_HOST)
}

/// The council's rule: media calls are not yet covered by the process-shared
/// spend governor, so refuse whenever one is configured (including malformed
/// config) rather than spend outside it.
fn shared_governor_stop() -> Option<String> {
    match crate::cost_router::spend_governor::SpendGovernorConfig::from_env() {
        Ok(None) => None,
        Ok(Some(_)) => Some(
            "SPEND_GOVERNOR_STOP: image generation is not yet covered by the shared spend \
             governor"
                .to_string(),
        ),
        Err(error) => Some(format!("SPEND_GOVERNOR_STOP: {error}")),
    }
}

// ── Transport and egress seams (faked in tests) ─────────────────────────────

/// A response from the provider: status and raw body.
#[derive(Debug, Clone)]
pub struct HttpReply {
    pub status: u16,
    pub body: String,
}

/// Why no reply arrived. `NotSent` is provably unbilled (the budget hold is
/// released); `Unknown` may have reached the provider (the hold is kept).
#[derive(Debug, Clone)]
pub enum TransportError {
    NotSent(String),
    Unknown(String),
}

#[async_trait]
pub trait ImageTransport: Send + Sync {
    async fn post_json(
        &self,
        url: &str,
        api_key: &str,
        headers: &[(String, String)],
        body: &Value,
    ) -> Result<HttpReply, TransportError>;
}

/// The real HTTP client.
pub struct ReqwestTransport;

#[async_trait]
impl ImageTransport for ReqwestTransport {
    async fn post_json(
        &self,
        url: &str,
        api_key: &str,
        headers: &[(String, String)],
        body: &Value,
    ) -> Result<HttpReply, TransportError> {
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| TransportError::NotSent(e.to_string()))?;
        let mut request = client.post(url).bearer_auth(api_key).json(body);
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        match request.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                let body = response
                    .text()
                    .await
                    .map_err(|e| TransportError::Unknown(e.to_string()))?;
                Ok(HttpReply { status, body })
            }
            // A connect failure never reached the provider: provably unbilled.
            Err(e) if e.is_connect() => Err(TransportError::NotSent(e.to_string())),
            Err(e) => Err(TransportError::Unknown(e.to_string())),
        }
    }
}

/// The sovereignty boundary, as the tool sees it.
#[async_trait]
pub trait EgressGate: Send + Sync {
    /// Is this context local-only (global sovereign mode, or the session)?
    fn context_sovereign(&self, session_id: &str) -> bool;

    /// `true` only if the prompt may leave AND the audit row was written.
    /// Called for a sovereign context too, so the refusal is audited.
    async fn allow(&self, session_id: &str, destination: &str, label: &str, prompt: &str) -> bool;
}

/// The real gate: [`crate::sovereignty::guard_session_egress`].
pub struct SovereigntyGate;

#[async_trait]
impl EgressGate for SovereigntyGate {
    fn context_sovereign(&self, session_id: &str) -> bool {
        crate::sovereignty::is_context_sovereign(session_id)
    }

    async fn allow(&self, session_id: &str, destination: &str, label: &str, prompt: &str) -> bool {
        crate::sovereignty::guard_session_egress(
            crate::sovereignty::EgressKind::MediaGeneration,
            session_id,
            destination,
            label,
            prompt,
        )
        .await
    }
}

// ── The call ────────────────────────────────────────────────────────────────

/// Everything one call needs from outside, so tests can run the whole path
/// against a temp database with a fake transport and gate.
pub struct GenerateEnv<'a> {
    pub sessions: &'a SessionManager,
    pub transport: &'a dyn ImageTransport,
    pub egress: &'a dyn EgressGate,
    /// `<data>/uploads` — attachments land at `<base>/<session>/<id>/<id>`,
    /// the layout the upload route writes and the attachment route serves.
    pub uploads_base: PathBuf,
    pub api_key: Option<String>,
    pub extra_headers: Vec<(String, String)>,
    pub settings: MediaSettings,
    pub budget: BudgetConfig,
    pub governor_stop: Option<String>,
}

fn refuse(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![Content::text(message.into())])
}

/// Run one `generate_image` call end to end. Never panics; every refusal is a
/// tool error the model can relay.
pub async fn generate_image(
    env: &GenerateEnv<'_>,
    session_id: &str,
    tool_call_id: Option<&str>,
    args: Option<&JsonObject>,
    cancel: Option<&CancellationToken>,
) -> CallToolResult {
    let req = match parse_request(args) {
        Ok(req) => req,
        Err(why) => return refuse(why),
    };
    let provider = env.settings.provider;
    let model = env.settings.model.as_str();
    let label = format!("{}/{model}", provider.id());
    // A sovereign context is refused before anything else (key, price, budget)
    // so the user always gets the sovereignty answer, with its audit row.
    if env.egress.context_sovereign(session_id) {
        let _recorded_blocked = env
            .egress
            .allow(session_id, provider.endpoint(), &label, &req.prompt)
            .await;
        return refuse(sovereign_refusal());
    }
    let Some(pricing) = maybe_get_pricing(provider.id(), model) else {
        return refuse(format!(
            "NOT GENERATED — {}/{model} has no recorded price, so its cost cannot be checked. \
             Nothing was sent.",
            provider.id()
        ));
    };
    let Some(estimate) = estimate_cost(provider, &req, &pricing) else {
        return refuse(format!(
            "NOT GENERATED — {}/{model} has no complete price. Nothing was sent.",
            provider.id()
        ));
    };
    if estimate.hold_usd > env.settings.max_cost_usd {
        return refuse(ceiling_refusal(&req, &estimate, env.settings.max_cost_usd));
    }
    if let Some(stop) = &env.governor_stop {
        return refuse(format!("NOT GENERATED — {stop}"));
    }
    let Some(api_key) = env.api_key.as_deref().filter(|k| !k.trim().is_empty()) else {
        return refuse(
            "NOT GENERATED — no OpenAI API key is set. The user can add one in Settings → API \
             keys (OpenAI). Nothing was sent.",
        );
    };
    let session = match env.sessions.get_session(session_id, false).await {
        Ok(session) => session,
        Err(e) => {
            return refuse(format!(
                "NOT GENERATED — session context is unavailable: {e}"
            ))
        }
    };
    // Only a chat the user is looking at: a gateway, sub-agent, scheduled,
    // hidden, ACP or terminal session would pay for an image nobody sees.
    if session.session_type != SessionType::User {
        return refuse(format!(
            "NOT GENERATED — image generation runs only in a chat the user is looking at; \
             this is a {:?} session, where nobody would see the image. Nothing was sent.",
            session.session_type
        ));
    }
    // A child chat (orchestrator `start_agent`, fan-out) is a User session with
    // a parent: nobody is watching it, and each one would get a fresh per-chat
    // cap. Only the chat the user is actually in may generate. Session delete
    // clears the parent link of a child it keeps, so a `start_agent` child is
    // also known by its durable marker.
    if session.parent_session_id.is_some() || is_start_agent_child(&session.extension_data) {
        return refuse(
            "NOT GENERATED — image generation runs only in the chat the user is in, not in a \
             child session started from it. Nothing was sent.",
        );
    }

    // Budget: the per-chat image cap, then the same hold every paid provider
    // call takes (task and session gates and hard ceilings). One lock across
    // both, so two concurrent calls cannot each pass the cap on the same headroom.
    let invocation_id = uuid::Uuid::new_v4().to_string();
    let reservation_id = {
        let _spend_guard = MEDIA_SPEND_LOCK.lock().await;
        let exposure = match session_image_exposure(env.sessions, session_id, provider).await {
            Ok(exposure) => exposure,
            Err(e) => return refuse(format!("NOT GENERATED — the image spend check failed: {e}")),
        };
        if exposure + estimate.hold_usd > env.settings.session_max_usd {
            let cap = env.settings.session_max_usd;
            return refuse(session_cap_refusal(exposure, &estimate, cap));
        }
        let task_id = budget_task_id(&session.extension_data);
        let lease_until =
            (chrono::Utc::now() + chrono::Duration::hours(RESERVATION_LEASE_HOURS)).to_rfc3339();
        let identity = ProviderReservationIdentity {
            goal_attempt_id: None,
            provider: provider.id().to_string(),
            model: model.to_string(),
        };
        let reservation = env
            .sessions
            .reserve_provider_invocation_with_identity(
                &invocation_id,
                session_id,
                task_id.as_deref(),
                estimate.hold_usd,
                &lease_until,
                &env.budget,
                &identity,
            )
            .await;
        match reservation {
            Ok(CostReservationOutcome::Granted { reservation_id })
            | Ok(CostReservationOutcome::AlreadyReserved { reservation_id }) => reservation_id,
            Ok(other) => return refuse(budget_refusal(&other, &estimate)),
            Err(e) => return refuse(format!("NOT GENERATED — the budget check failed: {e}")),
        }
    };

    // The guard again, immediately before sending: refused only if sovereignty
    // switched on mid-call or its audit row could not be written (fail closed
    // either way). An "allowed" row records that the guard permitted the send;
    // a transport failure after it can still mean nothing left.
    if !env
        .egress
        .allow(session_id, provider.endpoint(), &label, &req.prompt)
        .await
    {
        release_hold(env.sessions, &reservation_id).await;
        return refuse(sovereign_refusal());
    }
    match env
        .sessions
        .mark_provider_invocation_dispatch_possible(&reservation_id)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            return refuse(
                "NOT GENERATED — the budget hold disappeared before sending. Nothing was sent.",
            )
        }
        Err(e) => {
            release_hold(env.sessions, &reservation_id).await;
            return refuse(format!(
                "NOT GENERATED — the budget hold could not be marked for dispatch ({e}). \
                 Nothing was sent."
            ));
        }
    }

    let body = provider.build_request(model, &req);
    let send = env
        .transport
        .post_json(provider.endpoint(), api_key, &env.extra_headers, &body);
    let reply = match cancel {
        Some(token) => tokio::select! {
            reply = send => reply,
            _ = token.cancelled() => Err(TransportError::Unknown("cancelled".to_string())),
        },
        None => send.await,
    };
    let reply = match reply {
        Ok(reply) => reply,
        Err(TransportError::NotSent(e)) => {
            release_hold(env.sessions, &reservation_id).await;
            return refuse(format!(
                "NOT GENERATED — could not reach the image service ({e}). Nothing was charged."
            ));
        }
        Err(TransportError::Unknown(e)) => {
            keep_hold_unknown(env.sessions, &reservation_id).await;
            return refuse(format!(
                "NOT GENERATED — the image request failed after it was sent ({e}). It may \
                 have been billed; ${:.3} stays held against the budget.",
                estimate.hold_usd
            ));
        }
    };
    if !(200..300).contains(&reply.status) {
        // The provider answered with an error: not billed. Its message is
        // relayed verbatim (a content-policy refusal included).
        release_hold(env.sessions, &reservation_id).await;
        return refuse(provider.error_message(reply.status, &reply.body));
    }
    let image = match provider.parse_success(&reply.body) {
        Ok(image) => image,
        Err(why) => {
            keep_hold_unknown(env.sessions, &reservation_id).await;
            return refuse(format!(
                "NOT GENERATED — {why}. The request may have been billed; the hold stays \
                 against the budget."
            ));
        }
    };

    // Settle from the reported usage (the estimate only when none came back).
    let (usage, is_estimated) = match image.usage {
        Some(u) => (
            Usage::new(
                Some(clamp_i32(u.input_tokens)),
                Some(clamp_i32(u.output_tokens)),
                Some(clamp_i32(u.total_tokens)),
            ),
            false,
        ),
        None => (
            Usage::new(
                Some(clamp_i32(estimate.input_tokens as i64)),
                Some(clamp_i32(estimate.output_tokens as i64)),
                None,
            ),
            true,
        ),
    };
    let image_tokens = image
        .usage
        .and_then(|u| u.image_tokens)
        .unwrap_or_else(|| i64::from(usage.output_tokens.unwrap_or(0)));
    let mut notes: Vec<String> = Vec::new();
    let cost_usd = match ledger_row(
        &session,
        session_id,
        provider.id(),
        model,
        &usage,
        &pricing,
        &invocation_id,
        is_estimated,
        tool_call_id,
    ) {
        Some(row) => {
            let cost = row.cost_usd;
            let settled = env
                .sessions
                .settle_provider_invocation(
                    &reservation_id,
                    &row,
                    session.schedule_id.clone(),
                    session.total_tokens,
                    session.input_tokens,
                    session.output_tokens,
                    usage.total_tokens.unwrap_or(0),
                    usage.input_tokens.unwrap_or(0),
                    usage.output_tokens.unwrap_or(0),
                )
                .await;
            if let Err(e) = settled {
                keep_hold_unknown(env.sessions, &reservation_id).await;
                notes.push(format!(
                    "The cost could not be written to the session ledger ({e}); the hold \
                     stays against the budget."
                ));
            }
            cost
        }
        None => {
            keep_hold_unknown(env.sessions, &reservation_id).await;
            notes.push("The cost could not be priced; the hold stays.".to_string());
            estimate.hold_usd
        }
    };

    let engine = &base64::engine::general_purpose::STANDARD;
    let bytes = match engine.decode(image.b64.as_bytes()) {
        Ok(bytes) => bytes,
        Err(e) => {
            return refuse(format!(
                "The image was generated and charged (${cost_usd:.4}) but its data could not \
                 be decoded ({e})."
            ))
        }
    };
    let saved = save_attachment(env, session_id, image.mime_type, &bytes).await;
    let (w, h) = req.size.dimensions();
    let mut summary = format!(
        "Generated one {w}x{h} image ({quality} quality) with {label}. Cost: ${cost_usd:.4}{est} \
         ({image_tokens} image tokens, {inp} prompt tokens).",
        quality = req.quality.as_str(),
        est = if is_estimated { " (estimated)" } else { "" },
        inp = usage.input_tokens.unwrap_or(0),
    );
    match &saved {
        Ok(att) => summary.push_str(&format!(
            " Saved as session attachment {} ({}, {}).",
            att.id,
            att.filename,
            human_bytes(bytes.len())
        )),
        Err(e) => notes.push(format!("It could not be saved as an attachment ({e}).")),
    }
    summary.push_str(
        " The user sees the image in the chat; you do not, so do not describe details you \
         were not told.",
    );
    for note in notes {
        summary.push(' ');
        summary.push_str(&note);
    }

    // When the file was saved, the transcript carries only the reference: the
    // chat loads the served attachment, and the stored conversation (re-sent
    // to the UI on every reload) does not grow by megabytes of base64 per
    // image. Inline bytes only when there is nothing to point at.
    let mut image_meta = serde_json::Map::new();
    let data = match &saved {
        Ok(att) => {
            image_meta.insert(
                ATTACHMENT_META_KEY.to_string(),
                serde_json::json!({ "session_id": session_id, "attachment_id": att.id }),
            );
            String::new()
        }
        Err(_) => image.b64,
    };
    let image_part = RawContent::Image(RawImageContent {
        data,
        mime_type: image.mime_type.to_string(),
        meta: (!image_meta.is_empty()).then_some(Meta(image_meta)),
    })
    .no_annotation()
    .with_audience(vec![Role::User]);
    CallToolResult::success(vec![Content::text(summary), image_part])
}

/// Serialises the per-chat cap check with the hold it guards.
static MEDIA_SPEND_LOCK: once_cell::sync::Lazy<tokio::sync::Mutex<()>> =
    once_cell::sync::Lazy::new(|| tokio::sync::Mutex::new(()));

async fn release_hold(sessions: &SessionManager, reservation_id: &str) {
    let _ = sessions.release_provider_invocation(reservation_id).await;
}

async fn keep_hold_unknown(sessions: &SessionManager, reservation_id: &str) {
    let _ = sessions
        .mark_provider_invocation_unknown(reservation_id)
        .await;
}

/// This chat's settled image spend (cost ledger) plus its open image holds,
/// for the provider's supported image models.
async fn session_image_exposure(
    sessions: &SessionManager,
    session_id: &str,
    provider: ImageProvider,
) -> anyhow::Result<f64> {
    let pool = sessions.pool_clone().await?;
    // One literal statement per supported model: sqlx only takes static SQL,
    // and a model list of any length must not build a query. One statement
    // reads one snapshot, and a settle moves a hold into the ledger in one
    // transaction, so a hold settling meanwhile is counted exactly once (two
    // reads, spent first, could miss it altogether).
    let mut settled = 0.0_f64;
    let mut held = 0.0_f64;
    for model in provider.supported_models() {
        let (model_settled, model_held): (f64, f64) = sqlx::query_as(
            "SELECT
                 (SELECT CAST(COALESCE(SUM(cost_usd), 0.0) AS REAL) FROM cost_ledger
                  WHERE session_id = ? AND provider = ? AND model = ?),
                 (SELECT CAST(COALESCE(SUM(amount_usd), 0.0) AS REAL) FROM cost_reservations
                  WHERE session_id = ? AND provider = ? AND model = ?
                    AND state IN ('pending', 'unknown'))",
        )
        .bind(session_id)
        .bind(provider.id())
        .bind(*model)
        .bind(session_id)
        .bind(provider.id())
        .bind(*model)
        .fetch_one(&pool)
        .await?;
        settled += model_settled;
        held += model_held;
    }
    anyhow::ensure!(
        settled.is_finite() && held.is_finite() && settled >= 0.0 && held >= 0.0,
        "image spend for this session is unreadable"
    );
    Ok(settled + held)
}

fn session_cap_refusal(exposure: f64, estimate: &CostEstimate, cap_usd: f64) -> String {
    format!(
        "NOT GENERATED — image generation in this chat has used ${exposure:.3} (spent plus \
         held); this image (~${hold:.3}) would pass the per-chat image cap of ${cap_usd:.2}. \
         Nothing was sent. Tell the user. To allow more, they can raise `{key}` (USD per chat) \
         in Permagent's config.yaml or the MEDIA_IMAGE_SESSION_MAX_USD environment variable, or \
         ask you to propose it with configure_propose (class budget); a new chat starts fresh.",
        hold = estimate.hold_usd,
        key = SESSION_MAX_KEY,
    )
}

fn sovereign_refusal() -> String {
    format!(
        "{} cloud image generation refused: this context is sovereign (local-only), or its \
         egress audit record could not be written, so the prompt did not leave this machine \
         and nothing was charged. The attempt is in the egress audit log (Settings → Privacy & \
         data). There is no local image model yet; generating images needs the user to allow \
         cloud egress.",
        crate::sovereignty::SOVEREIGN_BLOCK_PREFIX
    )
}

fn budget_refusal(outcome: &CostReservationOutcome, estimate: &CostEstimate) -> String {
    match outcome {
        CostReservationOutcome::NeedsGate {
            scope,
            spent_usd,
            held_usd,
            ceiling_usd,
            ..
        } => format!(
            "NOT GENERATED — this image (~${:.3}) would pass the {} budget gate (spent \
             ${spent_usd:.2}, held ${held_usd:.2}, gate ${ceiling_usd:.2}). The user decides \
             whether to spend more; nothing was sent.",
            estimate.hold_usd,
            scope.word()
        ),
        CostReservationOutcome::Refused {
            scope,
            spent_usd,
            held_usd,
            ceiling_usd,
            ..
        } => format!(
            "NOT GENERATED — the {} budget is used up (spent ${spent_usd:.2}, held \
             ${held_usd:.2}, ceiling ${ceiling_usd:.2}); this image (~${:.3}) was refused and \
             nothing was sent.",
            scope.word(),
            estimate.hold_usd
        ),
        CostReservationOutcome::Unknown { reason } => {
            format!("NOT GENERATED — the budget could not be checked ({reason}); nothing was sent.")
        }
        other => format!("NOT GENERATED — unexpected budget state ({other:?}); nothing was sent."),
    }
}

fn clamp_i32(v: i64) -> i32 {
    i32::try_from(v.max(0)).unwrap_or(i32::MAX)
}

/// One ledger row for the call, mirroring `council::debate::council_ledger_row`
/// (the primary agent's builder): every money field comes from
/// [`cost_breakdown`], so the ledger cannot disagree with the live meter.
#[allow(clippy::too_many_arguments)]
fn ledger_row(
    session: &Session,
    session_id: &str,
    provider: &str,
    model: &str,
    usage: &Usage,
    pricing: &Pricing,
    invocation_id: &str,
    is_estimated: bool,
    tool_call_id: Option<&str>,
) -> Option<CostLedgerRow> {
    let b = cost_breakdown(usage, pricing)?;
    let tok = |value: Option<i32>| i64::from(value.unwrap_or(0).max(0));
    Some(CostLedgerRow {
        call_id: invocation_id.to_string(),
        ts: chrono::Utc::now().to_rfc3339(),
        session_id: session_id.to_string(),
        parent_session_id: session.parent_session_id.clone(),
        task_id: budget_task_id(&session.extension_data),
        goal_id: crate::session::goal_id(&session.extension_data),
        goal_attempt_id: None,
        subagent_id: None,
        provider: Some(provider.to_string()),
        model: Some(model.to_string()),
        cost_tier: CostTier::PaidApi,
        is_headless: !session.session_type.is_interactive(),
        input_tokens: tok(usage.input_tokens),
        output_tokens: tok(usage.output_tokens),
        cache_read_tokens: tok(usage.cache_read_input_tokens),
        cache_write_tokens: tok(usage.cache_write_input_tokens),
        input_cost: b.input_cost,
        output_cost: b.output_cost,
        cache_read_cost: b.cache_read_cost,
        cache_write_cost: b.cache_write_cost,
        cost_usd: b.total_cost,
        cache_savings_usd: cache_savings_of(usage, pricing),
        is_estimated,
        provenance: CallProvenance {
            trigger_ref: tool_call_id.map(|id| format!("tool_result:{id}")),
            ..Default::default()
        },
        outcome: Default::default(),
    })
}

/// A saved image's attachment row.
#[derive(Debug, Clone)]
pub struct SavedAttachment {
    pub id: String,
    pub filename: String,
    pub path: PathBuf,
}

/// A session id is a path component here; anything else is not written.
fn is_safe_component(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn extension_for(mime: &str) -> &'static str {
    match mime {
        "image/webp" => "webp",
        "image/jpeg" => "jpg",
        _ => "png",
    }
}

/// Write the bytes where the upload route would and insert the attachment row
/// the attachment route serves. The file is removed again if the row fails.
async fn save_attachment(
    env: &GenerateEnv<'_>,
    session_id: &str,
    mime_type: &str,
    bytes: &[u8],
) -> Result<SavedAttachment, String> {
    if !is_safe_component(session_id) {
        return Err("the session id is not a safe path component".to_string());
    }
    let id = uuid::Uuid::now_v7().to_string();
    let tail: Vec<char> = id.chars().rev().take(8).collect();
    let short: String = tail.into_iter().rev().collect();
    let filename = format!("generated-image-{short}.{}", extension_for(mime_type));
    let dir = env.uploads_base.join(session_id).join(&id);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let path = dir.join(&id);
    tokio::fs::write(&path, bytes)
        .await
        .map_err(|e| format!("could not write the image: {e}"))?;
    let pool = env
        .sessions
        .pool_clone()
        .await
        .map_err(|e| format!("no database: {e}"))?;
    let size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
    let path_str = path.to_string_lossy().to_string();
    if let Err(e) = crate::attachments::insert_attachment(
        &pool, &id, session_id, &filename, mime_type, size, &path_str,
    )
    .await
    {
        let _ = tokio::fs::remove_file(&path).await;
        let _ = tokio::fs::remove_dir(&dir).await;
        return Err(format!("could not record the attachment: {e}"));
    }
    Ok(SavedAttachment { id, filename, path })
}

fn human_bytes(n: usize) -> String {
    let n = n as f64;
    if n >= 1024.0 * 1024.0 {
        format!("{:.1} MB", n / (1024.0 * 1024.0))
    } else if n >= 1024.0 {
        format!("{:.0} KB", n / 1024.0)
    } else {
        format!("{n} bytes")
    }
}

// ── The extension ───────────────────────────────────────────────────────────

pub struct MediaClient {
    info: InitializeResult,
    context: PlatformExtensionContext,
}

impl MediaClient {
    pub fn new(context: PlatformExtensionContext) -> Result<Self, anyhow::Error> {
        // No `instructions`: the tool description carries everything, and the
        // extension stays out of the system prompt's per-extension section.
        let info = InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new(EXTENSION_NAME.to_string(), "1.0.0".to_string())
                    .with_title("Image generation"),
            );
        Ok(Self { info, context })
    }

    /// `_meta.ui.visibility: ["model"]`: refused by any app-facing tool path
    /// (`is_tool_visible_to_app`), which would skip tool confirmation — a paid
    /// call must not be reachable that way (the `configure_app` hardening).
    /// `POST /agent/call_tool` was such a path until it was removed.
    fn model_only() -> Meta {
        Meta(
            serde_json::json!({ "ui": { "visibility": ["model"] } })
                .as_object()
                .expect("visibility meta is an object")
                .clone(),
        )
    }

    pub(crate) fn get_tools() -> Vec<Tool> {
        let schema: JsonObject = serde_json::from_value(serde_json::json!({
            "type": "object",
            "required": ["prompt"],
            "additionalProperties": false,
            "properties": {
                "prompt": {
                    "type": "string",
                    "description": "What to draw, in plain words (up to 4,000 characters). Put \
                        any text that must appear in the image in quotes."
                },
                "size": {
                    "type": "string",
                    "enum": ["1024x1024", "1536x1024", "1024x1536"],
                    "description": "Square (default), landscape or portrait. Landscape and \
                        portrait cost less than square."
                },
                "quality": {
                    "type": "string",
                    "enum": ["low", "medium", "high", "xhigh", "max"],
                    "description": "Default medium (about $0.04 square). low for quick drafts \
                        (about $0.02); high about $0.05; xhigh about $0.09; max about $0.21 and \
                        over the default per-image ceiling."
                },
                "transparent_background": {
                    "type": "boolean",
                    "description": "A PNG with a transparent background (icons, stickers, \
                        overlays). Default false."
                }
            }
        }))
        .expect("static schema");

        vec![Tool::new(
            GENERATE_IMAGE_TOOL.to_string(),
            "Generate ONE new image from a text prompt with a cloud image model (OpenAI GPT \
             Image) and show it to the user in the chat. Text to image only: it cannot edit, \
             extend or restyle an existing image or photo and takes no image input — say so \
             if asked. Each call costs real money (see `quality`); a call estimated above the \
             user's per-image ceiling is refused, never downgraded. Only the prompt is sent, to \
             OpenAI; refused in sovereign mode. Returns the cost and the saved attachment; you \
             do not see the image yourself."
                .to_string(),
            schema,
        )
        .annotate(ToolAnnotations::from_raw(
            Some("Generate an image".to_string()),
            Some(false),
            Some(false),
            Some(false),
            Some(true),
        ))
        .with_meta(Self::model_only())]
    }
}

#[async_trait]
impl McpClientTrait for MediaClient {
    async fn list_tools(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> Result<ListToolsResult, Error> {
        Ok(ListToolsResult {
            tools: Self::get_tools(),
            next_cursor: None,
            meta: None,
        })
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }

    async fn call_tool(
        &self,
        ctx: &ToolCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        if name != GENERATE_IMAGE_TOOL {
            return Ok(refuse(format!("Unknown tool: {name}")));
        }
        let settings = match load_settings() {
            Ok(settings) => settings,
            Err(why) => return Ok(refuse(format!("NOT GENERATED — {why}"))),
        };
        let config = Config::global();
        let api_key = config
            .get_secret::<String>(settings.provider.api_key_secret())
            .ok();
        let mut extra_headers = Vec::new();
        if let Ok(org) = config.get_param::<String>("OPENAI_ORGANIZATION") {
            extra_headers.push(("OpenAI-Organization".to_string(), org));
        }
        if let Ok(project) = config.get_param::<String>("OPENAI_PROJECT") {
            extra_headers.push(("OpenAI-Project".to_string(), project));
        }
        let env = GenerateEnv {
            sessions: &self.context.session_manager,
            transport: &ReqwestTransport,
            egress: &SovereigntyGate,
            uploads_base: crate::config::paths::Paths::in_data_dir("uploads"),
            api_key,
            extra_headers,
            settings,
            budget: crate::cost_router::budget::load_budget_config(),
            governor_stop: shared_governor_stop(),
        };
        Ok(generate_image(
            &env,
            &ctx.session_id,
            ctx.tool_call_request_id.as_deref(),
            arguments.as_ref(),
            Some(&cancel_token),
        )
        .await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::reply_parts::{is_tool_visible_to_app, is_tool_visible_to_model};
    use crate::config::GooseMode;
    use crate::conversation::message::{Message, MessageContent};
    use crate::session::SessionType;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// A real 1x1 PNG.
    const PNG_B64: &str = concat!(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQ",
        "AAAABJRU5ErkJggg=="
    );

    fn args(value: Value) -> JsonObject {
        value.as_object().expect("object").clone()
    }

    fn text_of(result: &CallToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    struct FakeTransport {
        reply: Mutex<Option<Result<HttpReply, TransportError>>>,
        calls: AtomicUsize,
        seen: Mutex<Option<(String, String, Value)>>,
    }

    impl FakeTransport {
        fn replying(reply: Result<HttpReply, TransportError>) -> Self {
            Self {
                reply: Mutex::new(Some(reply)),
                calls: AtomicUsize::new(0),
                seen: Mutex::new(None),
            }
        }

        fn ok(body: &str) -> Self {
            Self::replying(Ok(HttpReply {
                status: 200,
                body: body.to_string(),
            }))
        }
    }

    #[async_trait]
    impl ImageTransport for FakeTransport {
        async fn post_json(
            &self,
            url: &str,
            api_key: &str,
            _headers: &[(String, String)],
            body: &Value,
        ) -> Result<HttpReply, TransportError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.seen.lock().unwrap() = Some((url.to_string(), api_key.to_string(), body.clone()));
            self.reply
                .lock()
                .unwrap()
                .take()
                .expect("the fake transport answers once")
        }
    }

    struct FakeGate {
        sovereign: bool,
        allow: bool,
        calls: AtomicUsize,
    }

    #[async_trait]
    impl EgressGate for FakeGate {
        fn context_sovereign(&self, _sid: &str) -> bool {
            self.sovereign
        }

        async fn allow(&self, _sid: &str, destination: &str, label: &str, _prompt: &str) -> bool {
            assert_eq!(destination, openai_images::GENERATIONS_URL);
            assert_eq!(label, "openai/gpt-image-2.6-flare");
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.allow
        }
    }

    fn gate(allow: bool) -> FakeGate {
        FakeGate {
            sovereign: false,
            allow,
            calls: AtomicUsize::new(0),
        }
    }

    fn sovereign_gate() -> FakeGate {
        FakeGate {
            sovereign: true,
            allow: false,
            calls: AtomicUsize::new(0),
        }
    }

    fn settings(max_cost_usd: f64) -> MediaSettings {
        MediaSettings {
            provider: ImageProvider::OpenAi,
            model: openai_images::DEFAULT_MODEL.to_string(),
            max_cost_usd,
            session_max_usd: DEFAULT_SESSION_MAX_USD,
        }
    }

    /// A temp database with one interactive session and a live budget task,
    /// exactly what a chat turn has when it calls a tool.
    async fn fixture() -> (tempfile::TempDir, Arc<SessionManager>, String) {
        fixture_with(SessionType::User, true).await
    }

    async fn fixture_with(
        session_type: SessionType,
        budget_task: bool,
    ) -> (tempfile::TempDir, Arc<SessionManager>, String) {
        let temp = tempfile::tempdir().unwrap();
        let manager = Arc::new(SessionManager::new(temp.path().to_path_buf()));
        let session = manager
            .create_session(
                temp.path().to_path_buf(),
                "media".to_string(),
                session_type,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        if budget_task {
            manager.begin_budget_task(&session.id).await.unwrap();
        }
        (temp, manager, session.id)
    }

    fn env<'a>(
        manager: &'a SessionManager,
        transport: &'a FakeTransport,
        gate: &'a FakeGate,
        uploads: PathBuf,
        max_cost_usd: f64,
    ) -> GenerateEnv<'a> {
        GenerateEnv {
            sessions: manager,
            transport,
            egress: gate,
            uploads_base: uploads,
            api_key: Some("sk-test-not-a-real-key".to_string()),
            extra_headers: Vec::new(),
            settings: settings(max_cost_usd),
            budget: BudgetConfig::default(),
            governor_stop: None,
        }
    }

    fn success_body(input: i64, output: i64) -> String {
        serde_json::json!({
            "created": 1,
            "data": [{ "b64_json": PNG_B64 }],
            "output_format": "png",
            "usage": { "input_tokens": input, "output_tokens": output,
                       "total_tokens": input + output },
        })
        .to_string()
    }

    async fn reservation_states(manager: &SessionManager) -> Vec<String> {
        let pool = manager.pool_clone().await.unwrap();
        sqlx::query_scalar("SELECT state FROM cost_reservations")
            .fetch_all(&pool)
            .await
            .unwrap()
    }

    async fn ledger_count(manager: &SessionManager) -> i64 {
        let pool = manager.pool_clone().await.unwrap();
        sqlx::query_scalar("SELECT COUNT(*) FROM cost_ledger")
            .fetch_one(&pool)
            .await
            .unwrap()
    }

    // ── Arguments ──

    #[test]
    fn a_bare_prompt_gets_explicit_defaults() {
        let req = parse_request(Some(&args(serde_json::json!({ "prompt": "  a fox  " })))).unwrap();
        assert_eq!(
            req,
            ImageRequest {
                prompt: "a fox".to_string(),
                size: ImageSize::Square,
                quality: ImageQuality::Medium,
                transparent_background: false,
            }
        );
    }

    #[test]
    fn image_inputs_and_unpriceable_settings_are_refused() {
        for key in IMAGE_INPUT_ARGS {
            let mut with_image = args(serde_json::json!({ "prompt": "make it bluer" }));
            with_image.insert(key.to_string(), Value::from("data:image/png;base64,AAAA"));
            let err = parse_request(Some(&with_image)).unwrap_err();
            assert!(err.contains("text prompt only"), "{key}: {err}");
        }
        let auto = parse_request(Some(&args(serde_json::json!({
            "prompt": "x", "quality": "auto"
        }))))
        .unwrap_err();
        assert!(auto.contains("auto"), "{auto}");
        assert!(parse_request(Some(&args(serde_json::json!({
            "prompt": "x", "size": "auto"
        }))))
        .is_err());
        assert!(parse_request(Some(&args(serde_json::json!({ "prompt": "   " })))).is_err());
        assert!(parse_request(None).is_err());
        let long = "a".repeat(MAX_PROMPT_CHARS + 1);
        assert!(parse_request(Some(&args(serde_json::json!({ "prompt": long })))).is_err());
        assert!(parse_request(Some(&args(serde_json::json!({
            "prompt": "x", "transparent_background": "yes"
        }))))
        .is_err());
    }

    // ── Cost ──

    #[test]
    fn the_estimate_is_the_vendor_token_count_at_the_published_rates() {
        let pricing = maybe_get_pricing("openai", openai_images::DEFAULT_MODEL).unwrap();
        let req = parse_request(Some(&args(serde_json::json!({ "prompt": "a fox" })))).unwrap();
        let est = estimate_cost(ImageProvider::OpenAi, &req, &pricing).unwrap();
        assert_eq!(est.output_tokens, 1449, "1024x1024 medium");
        assert_eq!(est.input_tokens, 5 + PROMPT_TOKEN_OVERHEAD);
        let expected = (69.0 * 5.0 + 1449.0 * 30.0) / 1.0e6;
        assert!(
            (est.usd - expected).abs() < 1e-12,
            "{} vs {expected}",
            est.usd
        );
    }

    /// The default ceiling's stated reason, checked: every size up to `xhigh`
    /// passes even with the longest prompt, and `max` never does.
    #[test]
    fn the_default_ceiling_admits_up_to_xhigh_and_refuses_max() {
        let pricing = maybe_get_pricing("openai", openai_images::DEFAULT_MODEL).unwrap();
        let long_prompt = "a".repeat(MAX_PROMPT_CHARS);
        for size in [ImageSize::Square, ImageSize::Landscape, ImageSize::Portrait] {
            for quality in [
                ImageQuality::Low,
                ImageQuality::Medium,
                ImageQuality::High,
                ImageQuality::Xhigh,
                ImageQuality::Max,
            ] {
                let req = ImageRequest {
                    prompt: long_prompt.clone(),
                    size,
                    quality,
                    transparent_background: false,
                };
                let est = estimate_cost(ImageProvider::OpenAi, &req, &pricing).unwrap();
                let short = ImageRequest {
                    prompt: "x".to_string(),
                    ..req.clone()
                };
                let short_est = estimate_cost(ImageProvider::OpenAi, &short, &pricing).unwrap();
                assert!((est.hold_usd - est.usd * ESTIMATE_MARGIN).abs() < 1e-12);
                if quality == ImageQuality::Max {
                    assert!(short_est.hold_usd > DEFAULT_MAX_COST_USD, "{size:?} max");
                } else {
                    assert!(est.hold_usd <= DEFAULT_MAX_COST_USD, "{size:?} {quality:?}");
                }
            }
        }
    }

    #[test]
    fn zero_is_kept_and_only_an_invalid_cap_falls_back() {
        let d = DEFAULT_MAX_COST_USD;
        assert_eq!(sanitize_cap(None, d), d);
        assert_eq!(sanitize_cap(Some(0.0), d), 0.0, "0 means refuse every call");
        assert_eq!(sanitize_cap(Some(-1.0), d), d);
        assert_eq!(sanitize_cap(Some(f64::NAN), d), d);
        assert_eq!(sanitize_cap(Some(f64::INFINITY), d), d);
        assert_eq!(sanitize_cap(Some(0.5), d), 0.5);
    }

    /// The settings refusals, through the real config reader (env vars are
    /// read before config.yaml; the data dir is pinned to a temp root).
    #[test]
    fn load_settings_refuses_a_foreign_openai_host_and_an_unsupported_model() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().display().to_string();
        {
            let _env = env_lock::lock_env([
                ("PERMAGENT_PATH_ROOT", Some(root.as_str())),
                ("OPENAI_HOST", Some("http://localhost:4000")),
                ("MEDIA_IMAGE_MODEL", None),
            ]);
            let err = load_settings().unwrap_err();
            assert!(err.contains("OPENAI_HOST"), "{err}");
        }
        {
            let _env = env_lock::lock_env([
                ("PERMAGENT_PATH_ROOT", Some(root.as_str())),
                ("OPENAI_HOST", None),
                ("MEDIA_IMAGE_MODEL", Some("gpt-image-1")),
            ]);
            let err = load_settings().unwrap_err();
            assert!(
                err.contains("gpt-image-1") && err.contains("Supported"),
                "{err}"
            );
        }
        {
            let _env = env_lock::lock_env([
                ("PERMAGENT_PATH_ROOT", Some(root.as_str())),
                ("OPENAI_HOST", Some("https://api.openai.com")),
                ("MEDIA_IMAGE_MODEL", Some("gpt-image-2.6-sunburst")),
                ("MEDIA_IMAGE_MAX_COST_USD", Some("0")),
            ]);
            let ok = load_settings().unwrap();
            assert_eq!(ok.model, "gpt-image-2.6-sunburst");
            assert_eq!(ok.max_cost_usd, 0.0);
        }
    }

    #[test]
    fn only_the_openai_host_is_accepted() {
        assert!(is_openai_host("https://api.openai.com"));
        assert!(is_openai_host("https://API.openai.com/"));
        assert!(!is_openai_host("https://api.openai.com.evil.example"));
        assert!(!is_openai_host("http://localhost:4000"));
    }

    // ── Tool hygiene ──

    #[test]
    fn the_tool_is_model_only_paid_and_takes_no_image() {
        let tools = MediaClient::get_tools();
        assert_eq!(tools.len(), 1);
        let tool = &tools[0];
        assert_eq!(tool.name.as_ref(), GENERATE_IMAGE_TOOL);
        assert!(
            !is_tool_visible_to_app(tool),
            "a paid call must not be reachable through an app-facing tool path"
        );
        assert!(is_tool_visible_to_model(tool));
        let ann = tool.annotations.as_ref().expect("annotated");
        assert_eq!(
            ann.read_only_hint,
            Some(false),
            "never masked or auto-allowed"
        );
        assert_eq!(ann.open_world_hint, Some(true));
        let props = tool
            .input_schema
            .get("properties")
            .unwrap()
            .as_object()
            .unwrap();
        for key in IMAGE_INPUT_ARGS {
            assert!(!props.contains_key(*key), "{key} must not be a parameter");
        }
    }

    // ── The call, end to end against a temp database ──

    #[tokio::test]
    async fn a_call_over_the_ceiling_is_refused_before_any_hold_or_request() {
        let (temp, manager, sid) = fixture().await;
        let transport = FakeTransport::ok(&success_body(1, 1));
        let gate = gate(true);
        let env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.01,
        );
        let result = generate_image(
            &env,
            &sid,
            Some("call-1"),
            Some(&args(
                serde_json::json!({ "prompt": "a fox", "quality": "high" }),
            )),
            None,
        )
        .await;
        assert_eq!(result.is_error, Some(true));
        let text = text_of(&result);
        assert!(text.contains("per-image cost ceiling of $0.01"), "{text}");
        assert!(
            text.contains(MAX_COST_KEY),
            "the refusal says how to raise it: {text}"
        );
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
        assert_eq!(gate.calls.load(Ordering::SeqCst), 0);
        assert!(reservation_states(&manager).await.is_empty());
        assert_eq!(ledger_count(&manager).await, 0);
    }

    /// Sovereign: refused first — before the key, price and budget checks —
    /// with the guard consulted so a blocked audit row is written, and nothing
    /// sent or held. Shown here with no key at all, which would otherwise be
    /// the refusal.
    #[tokio::test]
    async fn a_sovereign_session_is_refused_and_audited_before_anything_else() {
        let (temp, manager, sid) = fixture().await;
        let transport = FakeTransport::ok(&success_body(1, 1));
        let gate = sovereign_gate();
        let mut env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.15,
        );
        env.api_key = None;
        let result = generate_image(
            &env,
            &sid,
            None,
            Some(&args(
                serde_json::json!({ "prompt": "a fox", "quality": "max" }),
            )),
            None,
        )
        .await;
        assert_eq!(result.is_error, Some(true));
        let text = text_of(&result);
        assert!(
            text.starts_with(crate::sovereignty::SOVEREIGN_BLOCK_PREFIX),
            "{text}"
        );
        assert_eq!(
            gate.calls.load(Ordering::SeqCst),
            1,
            "the guard records the refusal"
        );
        assert_eq!(
            transport.calls.load(Ordering::SeqCst),
            0,
            "nothing left the machine"
        );
        assert!(reservation_states(&manager).await.is_empty());
        assert_eq!(ledger_count(&manager).await, 0);
    }

    /// The guard can still refuse at send time (its audit row could not be
    /// written): fail closed, nothing sent, the budget hold released.
    #[tokio::test]
    async fn a_refusal_at_send_time_sends_nothing_and_releases_the_hold() {
        let (temp, manager, sid) = fixture().await;
        let transport = FakeTransport::ok(&success_body(1, 1));
        let gate = gate(false);
        let env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.15,
        );
        let result = generate_image(
            &env,
            &sid,
            None,
            Some(&args(serde_json::json!({ "prompt": "a fox" }))),
            None,
        )
        .await;
        assert_eq!(result.is_error, Some(true));
        assert!(text_of(&result).starts_with(crate::sovereignty::SOVEREIGN_BLOCK_PREFIX));
        assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            transport.calls.load(Ordering::SeqCst),
            0,
            "nothing left the machine"
        );
        assert_eq!(
            reservation_states(&manager).await,
            vec!["released".to_string()]
        );
        assert_eq!(ledger_count(&manager).await, 0);
    }

    #[tokio::test]
    async fn a_missing_key_is_refused_without_a_request() {
        let (temp, manager, sid) = fixture().await;
        let transport = FakeTransport::ok(&success_body(1, 1));
        let gate = gate(true);
        let mut env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.15,
        );
        env.api_key = None;
        let result = generate_image(
            &env,
            &sid,
            None,
            Some(&args(serde_json::json!({ "prompt": "a fox" }))),
            None,
        )
        .await;
        assert_eq!(result.is_error, Some(true));
        assert!(text_of(&result).contains("Settings → API keys"));
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
    }

    /// The whole happy path: the request is text only, the usage settles into
    /// the session ledger at the published rates, the PNG is a served session
    /// attachment, and the image part is for the user only.
    #[tokio::test]
    async fn a_generated_image_is_charged_saved_and_shown_to_the_user_only() {
        let (temp, manager, sid) = fixture().await;
        let uploads = temp.path().join("uploads");
        let transport = FakeTransport::ok(&success_body(20, 1449));
        let gate = gate(true);
        let env = env(&manager, &transport, &gate, uploads.clone(), 0.15);
        let result = generate_image(
            &env,
            &sid,
            Some("toolu_1"),
            Some(&args(serde_json::json!({
                "prompt": "a lighthouse at dusk", "transparent_background": true
            }))),
            None,
        )
        .await;
        assert_ne!(result.is_error, Some(true), "{}", text_of(&result));

        // What was sent: the prompt and settings, to OpenAI, with the key.
        let (url, key, body) = transport.seen.lock().unwrap().clone().unwrap();
        assert_eq!(url, openai_images::GENERATIONS_URL);
        assert_eq!(key, "sk-test-not-a-real-key");
        assert_eq!(body["prompt"], "a lighthouse at dusk");
        assert_eq!(body["background"], "transparent");
        assert_eq!(body["size"], "1024x1024");
        assert_eq!(body["quality"], "medium");

        // Ledger: the reported usage at $5 / $30 per million.
        let pool = manager.pool_clone().await.unwrap();
        let (provider, model, input, output, cost, estimated): (
            String,
            String,
            i64,
            i64,
            f64,
            i64,
        ) = sqlx::query_as(
            "SELECT provider, model, input_tokens, output_tokens, cost_usd, is_estimated
             FROM cost_ledger WHERE session_id = ?",
        )
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
        let expected = (20.0 * 5.0 + 1449.0 * 30.0) / 1.0e6;
        assert_eq!(
            (provider.as_str(), model.as_str()),
            ("openai", "gpt-image-2.6-flare")
        );
        assert_eq!((input, output, estimated), (20, 1449, 0));
        assert!((cost - expected).abs() < 1e-9, "{cost} vs {expected}");
        assert_eq!(
            reservation_states(&manager).await,
            vec!["settled".to_string()]
        );
        let session_cost: f64 =
            sqlx::query_scalar("SELECT accumulated_cost_usd FROM sessions WHERE id = ?")
                .bind(&sid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            (session_cost - expected).abs() < 1e-9,
            "the session meter moved"
        );

        // Attachment: a row the attachment route serves, and the real bytes.
        let (att_id, att_path, mime, size): (String, String, String, i64) = sqlx::query_as(
            "SELECT id, path, mime_type, size_bytes FROM attachments WHERE session_id = ?",
        )
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
        let engine = &base64::engine::general_purpose::STANDARD;
        let png = base64::Engine::decode(engine, PNG_B64).unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(size, png.len() as i64);
        assert_eq!(std::fs::read(&att_path).unwrap(), png);
        assert!(std::path::Path::new(&att_path).starts_with(uploads.join(&sid)));

        // The reply: text for the model, the image for the user only.
        let text = text_of(&result);
        assert!(text.contains(&att_id), "{text}");
        assert!(text.contains(&format!("${expected:.4}")), "{text}");
        assert_eq!(result.content.len(), 2);
        let image = &result.content[1];
        assert_eq!(image.audience(), Some(&vec![Role::User]));
        let RawContent::Image(raw) = &image.raw else {
            panic!("second part is the image");
        };
        assert!(
            raw.data.is_empty(),
            "saved: the transcript carries the reference only"
        );
        assert_eq!(
            gate.calls.load(Ordering::SeqCst),
            1,
            "exactly one egress decision"
        );
        let reference = &raw.meta.as_ref().expect("attachment meta").0[ATTACHMENT_META_KEY];
        assert_eq!(reference["attachment_id"], att_id.as_str());
        assert_eq!(reference["session_id"], sid.as_str());
    }

    #[tokio::test]
    async fn a_provider_refusal_is_relayed_verbatim_and_not_charged() {
        let (temp, manager, sid) = fixture().await;
        let transport = FakeTransport::replying(Ok(HttpReply {
            status: 400,
            body: r#"{"error":{"message":"Your request was rejected by the safety system.",
                "type":"image_generation_user_error","code":"moderation_blocked"}}"#
                .to_string(),
        }));
        let gate = gate(true);
        let env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.15,
        );
        let result = generate_image(
            &env,
            &sid,
            None,
            Some(&args(
                serde_json::json!({ "prompt": "something disallowed" }),
            )),
            None,
        )
        .await;
        assert_eq!(result.is_error, Some(true));
        assert!(text_of(&result).contains("Your request was rejected by the safety system."));
        assert_eq!(
            reservation_states(&manager).await,
            vec!["released".to_string()]
        );
        assert_eq!(ledger_count(&manager).await, 0);
    }

    async fn run(env: &GenerateEnv<'_>, sid: &str, args_json: Value) -> CallToolResult {
        generate_image(env, sid, None, Some(&args(args_json)), None).await
    }

    fn ceilings(soft: f64, gate: f64, hard: f64) -> crate::cost_router::budget::BudgetCeilings {
        crate::cost_router::budget::BudgetCeilings { soft, gate, hard }
    }

    /// Every budget outcome but a grant stops before the network.
    #[tokio::test]
    async fn a_budget_gate_refusal_or_unknown_never_reaches_the_transport() {
        let roomy = ceilings(100.0, 200.0, 300.0);
        for (case, budget, with_task) in [
            (
                "needs gate",
                BudgetConfig {
                    task: ceilings(0.001, 0.002, 100.0),
                    session: roomy,
                },
                true,
            ),
            (
                "refused",
                BudgetConfig {
                    task: ceilings(0.001, 0.002, 0.003),
                    session: roomy,
                },
                true,
            ),
            ("unknown (no budget task)", BudgetConfig::default(), false),
        ] {
            let (temp, manager, sid) = fixture_with(SessionType::User, with_task).await;
            let transport = FakeTransport::ok(&success_body(1, 1));
            let gate = gate(true);
            let mut env = env(
                &manager,
                &transport,
                &gate,
                temp.path().join("uploads"),
                0.15,
            );
            env.budget = budget;
            let result = run(&env, &sid, serde_json::json!({ "prompt": "a fox" })).await;
            assert_eq!(result.is_error, Some(true), "{case}");
            assert!(text_of(&result).starts_with("NOT GENERATED"), "{case}");
            assert_eq!(transport.calls.load(Ordering::SeqCst), 0, "{case}");
            assert_eq!(
                gate.calls.load(Ordering::SeqCst),
                0,
                "{case}: no egress either"
            );
            assert_eq!(ledger_count(&manager).await, 0, "{case}");
        }
    }

    #[tokio::test]
    async fn a_shared_spend_governor_stops_the_call() {
        let (temp, manager, sid) = fixture().await;
        let transport = FakeTransport::ok(&success_body(1, 1));
        let gate = gate(true);
        let mut env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.15,
        );
        env.governor_stop = Some("SPEND_GOVERNOR_STOP: test".to_string());
        let result = run(&env, &sid, serde_json::json!({ "prompt": "a fox" })).await;
        assert!(text_of(&result).contains("SPEND_GOVERNOR_STOP"));
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
        assert!(reservation_states(&manager).await.is_empty());
    }

    #[tokio::test]
    async fn a_ceiling_of_zero_refuses_every_call() {
        let (temp, manager, sid) = fixture().await;
        let transport = FakeTransport::ok(&success_body(1, 1));
        let gate = gate(true);
        let env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.0,
        );
        let result = run(
            &env,
            &sid,
            serde_json::json!({ "prompt": "a fox", "quality": "low", "size": "1536x1024" }),
        )
        .await;
        assert!(
            text_of(&result).contains("ceiling of $0.00"),
            "{}",
            text_of(&result)
        );
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
    }

    /// Only a chat the user is looking at may pay for an image.
    #[tokio::test]
    async fn a_session_that_is_not_a_user_chat_is_refused() {
        for session_type in [
            SessionType::Hidden,
            SessionType::Scheduled,
            SessionType::SubAgent,
        ] {
            let (temp, manager, sid) = fixture_with(session_type, false).await;
            let transport = FakeTransport::ok(&success_body(1, 1));
            let gate = gate(true);
            let env = env(
                &manager,
                &transport,
                &gate,
                temp.path().join("uploads"),
                0.15,
            );
            let result = run(&env, &sid, serde_json::json!({ "prompt": "a fox" })).await;
            assert!(
                text_of(&result).contains("only in a chat the user is looking at"),
                "{session_type:?}"
            );
            assert_eq!(
                transport.calls.load(Ordering::SeqCst),
                0,
                "{session_type:?}"
            );
            assert!(
                reservation_states(&manager).await.is_empty(),
                "{session_type:?}"
            );
        }
    }

    /// A child chat (a User session with a parent, as orchestrator
    /// `start_agent` creates) is refused: nobody watches it, and it would get
    /// a fresh per-chat cap.
    #[tokio::test]
    async fn a_child_session_of_the_user_chat_is_refused() {
        let (temp, manager, parent) = fixture().await;
        let child = manager
            .create_session_with_parent(
                Some(&parent),
                temp.path().to_path_buf(),
                "child".to_string(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        let transport = FakeTransport::ok(&success_body(1, 1));
        let gate = gate(true);
        let env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.15,
        );
        let result = run(&env, &child.id, serde_json::json!({ "prompt": "a fox" })).await;
        let text = text_of(&result);
        assert!(text.contains("only in the chat the user is in"), "{text}");
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
        assert!(reservation_states(&manager).await.is_empty());
    }

    /// Session delete keeps a `User` child of a deleted chat and clears its
    /// parent link. A `start_agent` child is still refused, by its durable
    /// marker: otherwise it would pass, with a fresh per-chat cap.
    #[tokio::test]
    async fn a_detached_former_child_is_still_refused() {
        let (temp, manager, parent) = fixture().await;
        let uploads = temp.path().join("uploads");
        let child = manager
            .create_session_with_parent(
                Some(&parent),
                temp.path().to_path_buf(),
                "child".to_string(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        manager
            .mark_start_agent_child(&child.id, Some(&parent))
            .await
            .unwrap();
        manager
            .delete_session_with_uploads_root(&parent, &uploads)
            .await
            .unwrap();
        let detached = manager.get_session(&child.id, false).await.unwrap();
        assert!(detached.parent_session_id.is_none(), "detached");

        let transport = FakeTransport::ok(&success_body(1, 1));
        let gate = gate(true);
        let env = env(&manager, &transport, &gate, uploads, 0.15);
        let result = run(&env, &child.id, serde_json::json!({ "prompt": "a fox" })).await;
        let text = text_of(&result);
        assert!(text.contains("only in the chat the user is in"), "{text}");
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
        assert!(reservation_states(&manager).await.is_empty());
    }

    /// The exposure the per-chat cap checks: for every supported model, the
    /// chat's settled spend plus its open (`pending` or `unknown`) holds. A
    /// hold on the second model counts; a settled or released hold (its spend
    /// is in the ledger, or was never made), another model and another chat
    /// do not.
    #[tokio::test]
    async fn image_exposure_sums_spend_and_open_holds_over_every_model() {
        let (_temp, manager, sid) = fixture().await;
        let pool = manager.pool_clone().await.unwrap();
        let sunburst = openai_images::SUPPORTED_MODELS[1];
        assert_eq!(sunburst, "gpt-image-2.6-sunburst");
        for (id, session, model, amount, state) in [
            ("hold-pending", sid.as_str(), sunburst, 0.07, "pending"),
            ("hold-unknown", sid.as_str(), sunburst, 0.02, "unknown"),
            ("hold-settled", sid.as_str(), sunburst, 0.5, "settled"),
            ("hold-released", sid.as_str(), sunburst, 0.6, "released"),
            ("hold-text", sid.as_str(), "gpt-5", 0.8, "pending"),
            ("hold-other-chat", "other-chat", sunburst, 0.9, "pending"),
        ] {
            sqlx::query(
                "INSERT INTO cost_reservations (reservation_id, invocation_id, session_id,
                     provider, model, amount_usd, state, lease_until, created_at, updated_at)
                 VALUES (?, ?, ?, 'openai', ?, ?, ?, '2999-01-01T00:00:00Z',
                         '2026-11-17T00:00:00Z', '2026-11-17T00:00:00Z')",
            )
            .bind(id)
            .bind(id)
            .bind(session)
            .bind(model)
            .bind(amount)
            .bind(state)
            .execute(&pool)
            .await
            .unwrap();
        }
        let held = session_image_exposure(&manager, &sid, ImageProvider::OpenAi)
            .await
            .unwrap();
        assert!((held - 0.09).abs() < 1e-9, "held: {held}");

        for (call, model, cost) in [
            ("call-flare", openai_images::DEFAULT_MODEL, 0.04),
            ("call-sunburst", sunburst, 0.03),
        ] {
            sqlx::query(
                "INSERT INTO cost_ledger (call_id, ts, session_id, provider, model, cost_usd)
                 VALUES (?, '2026-11-17T00:00:00Z', ?, 'openai', ?, ?)",
            )
            .bind(call)
            .bind(&sid)
            .bind(model)
            .bind(cost)
            .execute(&pool)
            .await
            .unwrap();
        }
        let total = session_image_exposure(&manager, &sid, ImageProvider::OpenAi)
            .await
            .unwrap();
        assert!((total - 0.16).abs() < 1e-9, "total: {total}");
    }

    /// The per-chat cap counts settled image spend plus open image holds:
    /// the first medium image fits a $0.06 cap, the second does not.
    #[tokio::test]
    async fn the_per_chat_image_cap_refuses_once_spend_plus_holds_would_pass_it() {
        let (temp, manager, sid) = fixture().await;
        let transport = FakeTransport::ok(&success_body(20, 1449));
        let gate = gate(true);
        let mut env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.15,
        );
        env.settings.session_max_usd = 0.06;
        let first = run(&env, &sid, serde_json::json!({ "prompt": "a fox" })).await;
        assert_ne!(first.is_error, Some(true), "{}", text_of(&first));
        let second = run(&env, &sid, serde_json::json!({ "prompt": "another fox" })).await;
        let text = text_of(&second);
        assert!(text.contains("per-chat image cap of $0.06"), "{text}");
        assert!(
            text.contains(SESSION_MAX_KEY),
            "the refusal says how to raise it: {text}"
        );
        assert_eq!(
            transport.calls.load(Ordering::SeqCst),
            1,
            "the second call sent nothing"
        );
        assert_eq!(
            reservation_states(&manager).await,
            vec!["settled".to_string()]
        );
    }

    #[tokio::test]
    async fn a_connection_that_never_reached_the_provider_releases_the_hold() {
        let (temp, manager, sid) = fixture().await;
        let transport =
            FakeTransport::replying(Err(TransportError::NotSent("connect refused".to_string())));
        let gate = gate(true);
        let env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.15,
        );
        let result = run(&env, &sid, serde_json::json!({ "prompt": "a fox" })).await;
        assert!(text_of(&result).contains("Nothing was charged"));
        assert_eq!(
            reservation_states(&manager).await,
            vec!["released".to_string()]
        );
    }

    /// A transport that never answers, cancelled by the user: the request may
    /// have reached the provider, so the hold is kept as unknown.
    struct HangingTransport;

    #[async_trait]
    impl ImageTransport for HangingTransport {
        async fn post_json(
            &self,
            _url: &str,
            _api_key: &str,
            _headers: &[(String, String)],
            _body: &Value,
        ) -> Result<HttpReply, TransportError> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn a_cancelled_request_keeps_the_hold_as_unknown() {
        let (temp, manager, sid) = fixture().await;
        let gate = gate(true);
        let unused = FakeTransport::ok("{}");
        let mut env = env(&manager, &unused, &gate, temp.path().join("uploads"), 0.15);
        env.transport = &HangingTransport;
        let token = CancellationToken::new();
        token.cancel();
        let prompt = args(serde_json::json!({ "prompt": "a fox" }));
        let result = generate_image(&env, &sid, None, Some(&prompt), Some(&token)).await;
        assert!(
            text_of(&result).contains("cancelled"),
            "{}",
            text_of(&result)
        );
        assert_eq!(
            reservation_states(&manager).await,
            vec!["unknown".to_string()]
        );
    }

    #[tokio::test]
    async fn a_request_lost_after_sending_keeps_the_hold() {
        let (temp, manager, sid) = fixture().await;
        let transport =
            FakeTransport::replying(Err(TransportError::Unknown("timed out".to_string())));
        let gate = gate(true);
        let env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.15,
        );
        let result = generate_image(
            &env,
            &sid,
            None,
            Some(&args(serde_json::json!({ "prompt": "a fox" }))),
            None,
        )
        .await;
        assert_eq!(result.is_error, Some(true));
        assert_eq!(
            reservation_states(&manager).await,
            vec!["unknown".to_string()]
        );
    }

    /// What the dispatch pipeline does to every tool result before it is
    /// stored — `large_response_handler::process_tool_response` — must keep the
    /// image part, its `audience` and its attachment `_meta`; and the wire
    /// spelling must be what the command-center store reads
    /// (`type`/`mimeType`/`annotations.audience`/`_meta`).
    #[tokio::test]
    async fn the_image_part_survives_dispatch_with_its_audience_and_wire_shape() {
        let (temp, manager, sid) = fixture().await;
        let transport = FakeTransport::ok(&success_body(20, 1449));
        let gate = gate(true);
        let env = env(
            &manager,
            &transport,
            &gate,
            temp.path().join("uploads"),
            0.15,
        );
        let result = generate_image(
            &env,
            &sid,
            Some("toolu_2"),
            Some(&args(serde_json::json!({ "prompt": "a fox" }))),
            None,
        )
        .await;
        assert_ne!(result.is_error, Some(true), "{}", text_of(&result));

        let processed = crate::agents::large_response_handler::process_tool_response(
            Ok(result),
            GENERATE_IMAGE_TOOL,
            "toolu_2",
            &sid,
        )
        .unwrap();
        assert_eq!(
            processed.content.len(),
            2,
            "the spill threshold counts text, not image bytes"
        );
        assert_eq!(processed.content[1].audience(), Some(&vec![Role::User]));

        let wire = serde_json::to_value(&processed).unwrap();
        let image = &wire["content"][1];
        assert_eq!(image["type"], "image");
        assert_eq!(image["mimeType"], "image/png");
        assert_eq!(image["data"], "", "saved: no base64 in the transcript");
        assert_eq!(
            image["annotations"]["audience"],
            serde_json::json!(["user"])
        );
        assert_eq!(
            image["_meta"][ATTACHMENT_META_KEY]["session_id"],
            sid.as_str()
        );
        assert!(image["_meta"][ATTACHMENT_META_KEY]["attachment_id"].is_string());
        assert_eq!(wire["content"][0]["type"], "text");
    }

    /// The user-only image must never be re-sent to the model: the reply path
    /// builds every request from `observation_mask::model_view`, which filters
    /// tool-result content by audience. The unfiltered message WOULD carry the
    /// base64 to the provider (OpenAI-format tool results add an image part),
    /// which is what makes this test bite.
    #[test]
    fn the_user_only_image_is_kept_out_of_the_model_request() {
        let sentinel = format!("{PNG_B64}SENTINEL");
        let image = RawContent::Image(RawImageContent {
            data: sentinel.clone(),
            mime_type: "image/png".to_string(),
            meta: None,
        })
        .no_annotation()
        .with_audience(vec![Role::User]);
        let result = CallToolResult::success(vec![
            Content::text("Generated one image. Cost: $0.0436."),
            image,
        ]);
        let message = Message::user().with_tool_response("toolu_1", Ok(result));

        let view = crate::agents::observation_mask::model_view(std::slice::from_ref(&message));
        let MessageContent::ToolResponse(response) = &view[0].content[0] else {
            panic!("the tool response survives, filtered");
        };
        let kept = response.tool_result.as_ref().unwrap();
        assert_eq!(
            kept.content.len(),
            1,
            "only the text part reaches the model"
        );
        assert!(kept.content[0].as_text().is_some());

        let image_format = crate::providers::utils::ImageFormat::OpenAi;
        let to_model = serde_json::to_string(&crate::providers::formats::openai::format_messages(
            &view,
            &image_format,
        ))
        .unwrap();
        assert!(
            !to_model.contains("SENTINEL"),
            "the base64 must not be sent"
        );
        assert!(to_model.contains("Cost: $0.0436"), "the text part is sent");

        let unfiltered =
            serde_json::to_string(&crate::providers::formats::openai::format_messages(
                std::slice::from_ref(&message),
                &image_format,
            ))
            .unwrap();
        assert!(
            unfiltered.contains("SENTINEL"),
            "without the audience filter the image would be re-sent every turn"
        );
    }
}
