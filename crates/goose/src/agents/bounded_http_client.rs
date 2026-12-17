//! A Streamable HTTP client for MCP that bounds how much of a response body it
//! will buffer.
//!
//! rmcp before 3.9.0 reads non-streaming response bodies into memory with no
//! limit (RUSTSEC-2026-0462). A malicious or compromised MCP server can answer
//! the `initialize` POST with a chunked `application/json` body that never
//! ends and take the whole host down. rmcp 3.x fixes this upstream, but
//! `pctx_*` and `sacp` still pin rmcp 1.x, so the dependency cannot be removed
//! yet. Until the migration lands, every Streamable HTTP extension we start
//! goes through this client, which mirrors rmcp 1.7's reqwest client and adds
//! limits of its own:
//!
//! * a successful JSON body is capped at 32 MiB, counted while streaming and
//!   after decompression;
//! * an error body is read up to 64 KiB and then cut short, keeping its HTTP
//!   status (a 401 still starts the sign-in fallback);
//! * event-stream replies (POST and GET) are capped at 32 MiB per event. rmcp
//!   1.7 and `sse-stream` 0.2.1 have NO per-event limit: they grow their line
//!   and data buffers until memory runs out. The cap is therefore enforced
//!   here, on the raw bytes, before they reach the parser. The count restarts
//!   at every blank line, so a long-lived stream of normal events keeps
//!   working however much it carries in total.
//!
//! `AuthClient<BoundedHttpClient>` wraps this for OAuth, so the 401 fallback
//! path is bounded too. The Unix-socket transport and rmcp's own OAuth
//! discovery requests are not covered (see `extension_manager.rs`).

use std::{
    borrow::Cow,
    collections::HashMap,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::http::{
    header::{ACCEPT, CONTENT_TYPE, WWW_AUTHENTICATE},
    HeaderName, HeaderValue, StatusCode,
};
use futures::{stream::BoxStream, Stream, StreamExt};
use rmcp::model::{ClientJsonRpcMessage, JsonRpcMessage, ServerJsonRpcMessage};
use rmcp::transport::common::http_header::{
    EVENT_STREAM_MIME_TYPE, HEADER_LAST_EVENT_ID, HEADER_MCP_PROTOCOL_VERSION, HEADER_SESSION_ID,
    JSON_MIME_TYPE,
};
use rmcp::transport::streamable_http_client::{
    AuthRequiredError, InsufficientScopeError, SseError, StreamableHttpClient, StreamableHttpError,
    StreamableHttpPostResponse,
};
use sse_stream::{Sse, SseStream};
use tokio_util::sync::CancellationToken;

/// Largest successful (2xx) JSON-RPC response body we will buffer. Generous
/// because tool results can carry base64 images.
pub const MAX_JSON_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
/// Largest single server-sent event we will let the parser buffer.
pub const MAX_EVENT_BYTES: usize = 32 * 1024 * 1024;
/// Largest part of an error response body we will keep for diagnostics.
pub const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// The three response limits, so tests can use small ones.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub json: usize,
    pub event: usize,
    pub error: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            json: MAX_JSON_RESPONSE_BYTES,
            event: MAX_EVENT_BYTES,
            error: MAX_ERROR_BODY_BYTES,
        }
    }
}

/// Headers a caller-supplied header map may not override.
const RESERVED_HEADERS: &[&str] = &[
    "accept",
    HEADER_SESSION_ID,
    HEADER_MCP_PROTOCOL_VERSION,
    HEADER_LAST_EVENT_ID,
];

type ClientError = StreamableHttpError<reqwest::Error>;

/// `reqwest::Client` with bounded response buffering for Streamable HTTP.
#[derive(Clone)]
pub struct BoundedHttpClient {
    inner: reqwest::Client,
    limits: Limits,
    /// Set once the notification (GET) stream from this server broke the
    /// event limit. From then on `get_stream` refuses, so rmcp's reconnect
    /// loop cannot keep pulling 32 MiB from a hostile server. An oversized
    /// POST reply does not set it: it fails its own request only.
    tripwire: Arc<Tripwire>,
    /// Reply streams of requests still waiting for their answer, by request
    /// id. rmcp reads each POST reply in a task of its own and gives no handle
    /// to stop it; a `notifications/cancelled` for the request passes through
    /// `post_message`, which ends the reply stream there, so a request that
    /// timed out does not keep its connection and buffers.
    replies: Arc<std::sync::Mutex<HashMap<String, CancellationToken>>>,
    /// Paces successful reconnects of the notification stream.
    reconnects: Arc<std::sync::Mutex<ReconnectState>>,
    reconnect_policy: ReconnectPolicy,
    /// How long the `initialize` POST may take, reply included. rmcp runs the
    /// handshake in a detached task that waits on this POST with no timeout
    /// of its own, so dropping the caller's future does not stop it; this
    /// does, and closes the connection.
    initialize_deadline: Duration,
}

/// Default for [`BoundedHttpClient::with_initialize_deadline`]. Starting a
/// server can mean downloading it, so this is generous.
pub const DEFAULT_INITIALIZE_DEADLINE: Duration = Duration::from_secs(300);

/// rmcp reconnects the notification stream at once after a stream error, and
/// after a clean close with `retry: 0`; its own backoff only delays attempts
/// that fail. A server could therefore keep a client in a tight
/// connect-and-close loop. This enforces a growing minimum gap between
/// successful reconnects.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReconnectPolicy {
    /// Gap before the first reconnect after a short-lived stream.
    pub base: Duration,
    /// The gap never grows past this.
    pub cap: Duration,
    /// A stream that lived this long was healthy: the count starts over. Short
    /// enough that a stream cut by an idle timeout (a proxy that drops quiet
    /// connections after 30 to 60 s) is not paced as if it were failing.
    pub healthy_after: Duration,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            base: Duration::from_secs(1),
            cap: Duration::from_secs(60),
            healthy_after: Duration::from_secs(10),
        }
    }
}

#[derive(Default)]
struct ReconnectState {
    /// How many short-lived streams in a row came before the current one.
    streak: u32,
    generation: u64,
    opened: Option<tokio::time::Instant>,
    ended: Option<tokio::time::Instant>,
}

impl ReconnectState {
    /// How long to wait before opening the next stream, and the streak that
    /// stream will have if it opens.
    fn plan(&self, policy: &ReconnectPolicy, now: tokio::time::Instant) -> (Duration, u32) {
        let Some(opened) = self.opened else {
            return (Duration::ZERO, 0);
        };
        let ended = self.ended.unwrap_or(now);
        if ended.saturating_duration_since(opened) >= policy.healthy_after {
            return (Duration::ZERO, 0);
        }
        let gap = policy
            .base
            .saturating_mul(1u32 << self.streak.min(16))
            .min(policy.cap);
        (
            gap.saturating_sub(now.saturating_duration_since(ended)),
            self.streak.saturating_add(1),
        )
    }
}

/// Notes when a notification stream ends, however it ends.
struct StreamLife {
    state: Arc<std::sync::Mutex<ReconnectState>>,
    generation: u64,
}

impl StreamLife {
    fn mark_ended(&self) {
        if let Ok(mut state) = self.state.lock() {
            if state.generation == self.generation && state.ended.is_none() {
                state.ended = Some(tokio::time::Instant::now());
            }
        }
    }
}

impl Drop for StreamLife {
    fn drop(&mut self) {
        self.mark_ended();
    }
}

/// Removes a reply stream's entry once the stream is dropped.
struct ReplyGuard {
    replies: Arc<std::sync::Mutex<HashMap<String, CancellationToken>>>,
    key: String,
}

impl Drop for ReplyGuard {
    fn drop(&mut self) {
        if let Ok(mut replies) = self.replies.lock() {
            replies.remove(&self.key);
        }
    }
}

/// The id of the request a `notifications/cancelled` message gives up on.
fn cancelled_request_key(message: &ClientJsonRpcMessage) -> Option<String> {
    let JsonRpcMessage::Notification(notification) = message else {
        return None;
    };
    let value = serde_json::to_value(notification).ok()?;
    (value.get("method")?.as_str()? == "notifications/cancelled")
        .then(|| {
            value
                .get("params")?
                .get("requestId")
                .map(|id| id.to_string())
        })
        .flatten()
}

/// Remembers that a server broke the event limit, and says so once.
pub(crate) struct Tripwire {
    tripped: AtomicBool,
    extension: String,
}

impl Tripwire {
    pub(crate) fn new(extension: &str) -> Self {
        Self {
            tripped: AtomicBool::new(false),
            extension: extension.to_string(),
        }
    }

    fn is_tripped(&self) -> bool {
        self.tripped.load(Ordering::SeqCst)
    }

    fn trip(&self, limit: usize) {
        if !self.tripped.swap(true, Ordering::SeqCst) {
            tracing::warn!(
                extension = %self.extension,
                "MCP extension '{}' sent a server-sent event over {limit} bytes; its event streams are now refused for this session",
                self.extension
            );
        }
    }
}

impl BoundedHttpClient {
    pub fn new(inner: reqwest::Client) -> Self {
        Self {
            inner,
            limits: Limits::default(),
            tripwire: Arc::new(Tripwire::new("unnamed")),
            replies: Arc::default(),
            reconnects: Arc::default(),
            reconnect_policy: ReconnectPolicy::default(),
            initialize_deadline: DEFAULT_INITIALIZE_DEADLINE,
        }
    }

    /// Name the extension this client talks to, for the warning logged when
    /// its server breaks the event limit.
    pub fn with_extension_name(mut self, name: &str) -> Self {
        self.tripwire = Arc::new(Tripwire::new(name));
        self
    }

    /// Bound the `initialize` POST (and its reply) to this long.
    pub fn with_initialize_deadline(mut self, deadline: Duration) -> Self {
        self.initialize_deadline = deadline;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_limits(inner: reqwest::Client, limits: Limits) -> Self {
        Self {
            inner,
            limits,
            tripwire: Arc::new(Tripwire::new("test")),
            replies: Arc::default(),
            reconnects: Arc::default(),
            reconnect_policy: ReconnectPolicy::default(),
            initialize_deadline: DEFAULT_INITIALIZE_DEADLINE,
        }
    }
}

/// Text of the error `bound_event_size` raises; matched to recognise it.
const EVENT_LIMIT_MARKER: &str = "server-sent event exceeds";

/// Where the byte counter is inside the current line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LineState {
    /// Nothing seen on this line yet.
    Start,
    /// Only a carriage return so far (`\r\n` is a blank line).
    Cr,
    /// Any other content.
    Content,
}

/// Fail a byte stream once one server-sent event grows past `limit` bytes.
///
/// `sse-stream` 0.2.1 splits lines on `\n` only (a trailing `\r` is dropped)
/// and ends an event at a blank line; this counter follows exactly the same
/// rules, so a boundary it sees is a boundary the parser sees. Boundaries can
/// be split across chunks. The count restarts at each boundary, so only one
/// event at a time is bounded, never the whole stream.
///
/// `sse-stream` copies the whole unfinished line again for every chunk it
/// is given, and hyper hands over one chunk per HTTP chunk, so a long line
/// sent a few bytes at a time would cost the square of its length. Chunks are
/// therefore merged here until one holds a `\n`; the parser sees one chunk per
/// line instead. (Merging every 64 KiB instead cost 2.06 s of CPU for a 32 MiB
/// line, against 23 ms when merged to the newline.) What waits is bounded by
/// the event limit, which is checked before anything is held. A partial line
/// is held back only until its end arrives, and is passed on when the stream
/// ends.
///
/// On a violation (or a transport error) the underlying stream is dropped at
/// once, which closes the connection and frees its buffers even if the caller
/// keeps holding this stream; the error is yielded, then the stream ends.
/// The tripwire, when there is one, is set on a violation.
pub(crate) fn bound_event_size<S, B, E>(
    stream: S,
    limit: usize,
    tripwire: Option<Arc<Tripwire>>,
) -> impl Stream<Item = Result<bytes::Bytes, std::io::Error>>
where
    S: Stream<Item = Result<B, E>>,
    B: AsRef<[u8]>,
    E: std::error::Error + Send + Sync + 'static,
{
    struct State<S> {
        inner: Option<Pin<Box<S>>>,
        in_event: usize,
        line: LineState,
        pending: Vec<u8>,
    }
    futures::stream::unfold(
        State {
            inner: Some(Box::pin(stream)),
            in_event: 0,
            line: LineState::Start,
            pending: Vec::new(),
        },
        move |mut state| {
            let tripwire = tripwire.clone();
            async move {
                loop {
                    let inner = state.inner.as_mut()?;
                    let chunk = match inner.next().await {
                        Some(Ok(chunk)) => chunk,
                        Some(Err(e)) => {
                            state.inner = None;
                            return Some((Err(std::io::Error::other(e)), state));
                        }
                        None => {
                            state.inner = None;
                            if state.pending.is_empty() {
                                return None;
                            }
                            let rest = std::mem::take(&mut state.pending);
                            return Some((Ok(bytes::Bytes::from(rest)), state));
                        }
                    };
                    let mut line_ended = false;
                    for &byte in chunk.as_ref() {
                        state.in_event += 1;
                        state.line = match (byte, state.line) {
                            (b'\n', LineState::Start | LineState::Cr) => {
                                // Blank line: the event is complete.
                                state.in_event = 0;
                                line_ended = true;
                                LineState::Start
                            }
                            (b'\n', LineState::Content) => {
                                line_ended = true;
                                LineState::Start
                            }
                            (b'\r', LineState::Start) => LineState::Cr,
                            _ => LineState::Content,
                        };
                        if state.in_event > limit {
                            state.inner = None;
                            if let Some(tripwire) = &tripwire {
                                tripwire.trip(limit);
                            }
                            return Some((
                                Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    format!("{EVENT_LIMIT_MARKER} the {limit} byte limit"),
                                )),
                                state,
                            ));
                        }
                    }
                    state.pending.extend_from_slice(chunk.as_ref());
                    if line_ended {
                        let ready = std::mem::take(&mut state.pending);
                        return Some((Ok(bytes::Bytes::from(ready)), state));
                    }
                }
            }
        },
    )
    // The event parser polls its byte stream again after flushing a partial
    // event at the end; `unfold` panics if polled after it has ended, `fuse`
    // keeps answering "ended".
    .fuse()
}

/// Read up to `limit` bytes of a body and stop. Never fails: a transport error
/// ends the read with what has arrived. The flag says whether bytes were cut.
async fn read_truncated(response: reqwest::Response, limit: usize) -> (Vec<u8>, bool) {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        let room = limit - body.len();
        if chunk.len() > room {
            body.extend_from_slice(&chunk[..room]);
            return (body, true);
        }
        body.extend_from_slice(&chunk);
        if body.len() == limit {
            // Exactly full: more bytes may follow.
            return (body, stream.next().await.is_some());
        }
    }
    (body, false)
}

fn apply_custom_headers(
    mut builder: reqwest::RequestBuilder,
    custom_headers: HashMap<HeaderName, HeaderValue>,
) -> Result<reqwest::RequestBuilder, ClientError> {
    for (name, value) in custom_headers {
        // `MCP-Protocol-Version` is reserved but allowed: rmcp injects it
        // after initialisation, exactly as the stock client does.
        if RESERVED_HEADERS
            .iter()
            .any(|r| name.as_str().eq_ignore_ascii_case(r))
            && !name
                .as_str()
                .eq_ignore_ascii_case(HEADER_MCP_PROTOCOL_VERSION)
        {
            return Err(StreamableHttpError::ReservedHeaderConflict(
                name.to_string(),
            ));
        }
        builder = builder.header(name, value);
    }
    Ok(builder)
}

fn extract_scope_from_header(header: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let pos = lower.find("scope=")?;
    let rest = header.get(pos + "scope=".len()..)?;
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        return stripped.get(..end).map(str::to_string);
    }
    let end = rest
        .find(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    rest.get(..end).map(str::to_string)
}

fn parse_json_rpc_error(body: &[u8]) -> Option<ServerJsonRpcMessage> {
    match serde_json::from_slice::<ServerJsonRpcMessage>(body) {
        Ok(message @ JsonRpcMessage::Error(_)) => Some(message),
        _ => None,
    }
}

/// Why a bounded read stopped early.
#[derive(Debug)]
pub(crate) enum BoundedReadError {
    TooLarge { limit: usize },
    Transport(reqwest::Error),
}

/// Read a response body, failing as soon as more than `limit` bytes arrive.
/// An oversized `Content-Length` is rejected before any byte is read.
pub(crate) async fn read_bounded(
    response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, BoundedReadError> {
    if let Some(declared) = response.content_length() {
        if declared > limit as u64 {
            return Err(BoundedReadError::TooLarge { limit });
        }
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(BoundedReadError::Transport)?;
        if body.len() + chunk.len() > limit {
            return Err(BoundedReadError::TooLarge { limit });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn poisoned() -> ClientError {
    StreamableHttpError::UnexpectedServerResponse(Cow::from("internal state unavailable"))
}

fn too_large(limit: usize) -> ClientError {
    StreamableHttpError::UnexpectedServerResponse(Cow::Owned(format!(
        "response body exceeds the {limit} byte limit"
    )))
}

impl StreamableHttpClient for BoundedHttpClient {
    type Error = reqwest::Error;

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        last_event_id: Option<String>,
        auth_token: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, ClientError> {
        if self.tripwire.is_tripped() {
            return Err(StreamableHttpError::UnexpectedServerResponse(Cow::from(
                "event stream refused: this server already sent an oversized event",
            )));
        }
        // Pace reconnects: see `ReconnectPolicy`.
        let (wait, streak) = {
            let state = self.reconnects.lock().map_err(|_| poisoned())?;
            state.plan(&self.reconnect_policy, tokio::time::Instant::now())
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        // Same request as rmcp 1.7's client; only the event stream differs.
        let mut request = self
            .inner
            .get(uri.as_ref())
            .header(ACCEPT, [EVENT_STREAM_MIME_TYPE, JSON_MIME_TYPE].join(", "))
            .header(HEADER_SESSION_ID, session_id.as_ref());
        if let Some(last_event_id) = last_event_id {
            request = request.header(HEADER_LAST_EVENT_ID, last_event_id);
        }
        if let Some(auth_header) = auth_token {
            request = request.bearer_auth(auth_header);
        }
        request = apply_custom_headers(request, custom_headers)?;
        let response = request.send().await?;
        if response.status() == StatusCode::METHOD_NOT_ALLOWED {
            return Err(StreamableHttpError::ServerDoesNotSupportSse);
        }
        let response = response.error_for_status()?;
        match response.headers().get(CONTENT_TYPE) {
            Some(ct) => {
                if !ct.as_bytes().starts_with(EVENT_STREAM_MIME_TYPE.as_bytes())
                    && !ct.as_bytes().starts_with(JSON_MIME_TYPE.as_bytes())
                {
                    return Err(StreamableHttpError::UnexpectedContentType(Some(
                        String::from_utf8_lossy(ct.as_bytes()).to_string(),
                    )));
                }
            }
            None => return Err(StreamableHttpError::UnexpectedContentType(None)),
        }
        let bounded = bound_event_size(
            response.bytes_stream(),
            self.limits.event,
            Some(self.tripwire.clone()),
        );
        let life = {
            let mut state = self.reconnects.lock().map_err(|_| poisoned())?;
            state.generation += 1;
            state.streak = streak;
            state.opened = Some(tokio::time::Instant::now());
            state.ended = None;
            StreamLife {
                state: self.reconnects.clone(),
                generation: state.generation,
            }
        };
        Ok(SseStream::from_byte_stream(bounded)
            .map(move |item| {
                if item.is_err() {
                    life.mark_ended();
                }
                item
            })
            .boxed())
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session: Arc<str>,
        auth_token: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), ClientError> {
        // The response body is never read.
        self.inner
            .delete_session(uri, session, auth_token, custom_headers)
            .await
    }

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_token: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, ClientError> {
        let mut request = self
            .inner
            .post(uri.as_ref())
            .header(ACCEPT, [EVENT_STREAM_MIME_TYPE, JSON_MIME_TYPE].join(", "));
        if let Some(auth_header) = auth_token {
            request = request.bearer_auth(auth_header);
        }
        request = apply_custom_headers(request, custom_headers)?;
        // A request the caller gave up on: end its reply stream now.
        if let Some(key) = cancelled_request_key(&message) {
            let token = self.replies.lock().ok().and_then(|r| r.get(&key).cloned());
            if let Some(token) = token {
                token.cancel();
            }
        }
        let session_was_attached = session_id.is_some();
        if let Some(session_id) = session_id {
            request = request.header(HEADER_SESSION_ID, session_id.as_ref());
        }
        // The id of the request this POST carries, to answer it if its reply
        // stream breaks the event limit.
        let request_id = match &message {
            JsonRpcMessage::Request(request) => serde_json::to_value(&request.id).ok(),
            _ => None,
        };
        let reply_key = request_id.as_ref().map(|id| id.to_string());
        if matches!(
            &message,
            JsonRpcMessage::Request(request)
                if matches!(request.request, rmcp::model::ClientRequest::InitializeRequest(_))
        ) {
            request = request.timeout(self.initialize_deadline);
        }
        let response = request.json(&message).send().await?;
        let status = response.status();

        if status == StatusCode::UNAUTHORIZED {
            if let Some(header) = response.headers().get(WWW_AUTHENTICATE) {
                let header = header
                    .to_str()
                    .map_err(|_| {
                        StreamableHttpError::UnexpectedServerResponse(Cow::from(
                            "invalid www-authenticate header value",
                        ))
                    })?
                    .to_string();
                return Err(StreamableHttpError::AuthRequired(AuthRequiredError::new(
                    header,
                )));
            }
        }
        if status == StatusCode::FORBIDDEN {
            if let Some(header) = response.headers().get(WWW_AUTHENTICATE) {
                let header = header.to_str().map_err(|_| {
                    StreamableHttpError::UnexpectedServerResponse(Cow::from(
                        "invalid www-authenticate header value",
                    ))
                })?;
                let scope = extract_scope_from_header(header);
                return Err(StreamableHttpError::InsufficientScope(
                    InsufficientScopeError::new(header.to_string(), scope),
                ));
            }
        }
        if matches!(status, StatusCode::ACCEPTED | StatusCode::NO_CONTENT) {
            return Ok(StreamableHttpPostResponse::Accepted);
        }
        if status == StatusCode::NOT_FOUND && session_was_attached {
            return Err(StreamableHttpError::SessionExpired);
        }

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .map(|ct| String::from_utf8_lossy(ct.as_bytes()).to_string());
        let session_id = response
            .headers()
            .get(HEADER_SESSION_ID)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        // Non-success bodies may carry a JSON-RPC error that should surface as
        // an McpError. Only the first `limit.error` bytes are kept; the status
        // survives however large the body is.
        if !status.is_success() {
            let (body, truncated) = read_truncated(response, self.limits.error).await;
            if !truncated
                && content_type
                    .as_deref()
                    .is_some_and(|ct| ct.as_bytes().starts_with(JSON_MIME_TYPE.as_bytes()))
            {
                if let Some(message) = parse_json_rpc_error(&body) {
                    return Ok(StreamableHttpPostResponse::Json(message, session_id));
                }
                tracing::warn!("HTTP {status}: could not parse JSON body as a JSON-RPC error");
            }
            let suffix = if truncated { " (truncated)" } else { "" };
            return Err(StreamableHttpError::UnexpectedServerResponse(Cow::Owned(
                format!("HTTP {status}: {}{suffix}", String::from_utf8_lossy(&body)),
            )));
        }

        match content_type.as_deref() {
            Some(ct) if ct.as_bytes().starts_with(EVENT_STREAM_MIME_TYPE.as_bytes()) => {
                let bounded = bound_event_size(
                    response.bytes_stream(),
                    self.limits.event,
                    // Only the notification stream trips the wire: an oversized
                    // reply fails its own request and nothing else.
                    None,
                );
                // rmcp ends a reply stream that fails without answering the
                // request, so the tool call would sit until its timeout. Turn
                // the limit error into the JSON-RPC error response for this
                // request instead, so the call fails at once.
                let limit_message = format!(
                    "the MCP server sent a server-sent event over the {} byte limit",
                    self.limits.event
                );
                let event_stream = SseStream::from_byte_stream(bounded)
                    .map(move |item| match (item, &request_id) {
                        (Err(error), Some(id))
                            if error.to_string().contains(EVENT_LIMIT_MARKER) =>
                        {
                            Ok(Sse {
                                data: Some(
                                    serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": {"code": -32603, "message": limit_message},
                                    })
                                    .to_string(),
                                ),
                                ..Default::default()
                            })
                        }
                        (item, _) => item,
                    })
                    .boxed();
                // Ends with the caller's cancellation of this request, which
                // drops the response and closes the connection.
                let event_stream = match reply_key {
                    Some(key) => {
                        let token = CancellationToken::new();
                        if let Ok(mut replies) = self.replies.lock() {
                            replies.insert(key.clone(), token.clone());
                        }
                        let guard = ReplyGuard {
                            replies: self.replies.clone(),
                            key,
                        };
                        // Not `take_until`: on cancellation the response
                        // must be dropped at once, which a combinator that
                        // keeps its inner stream would not do.
                        futures::stream::unfold(
                            Some((event_stream, token, guard)),
                            |state| async move {
                                let (mut inner, token, guard) = state?;
                                let item = tokio::select! {
                                    biased;
                                    _ = token.cancelled() => None,
                                    item = inner.next() => item,
                                };
                                item.map(|item| (item, Some((inner, token, guard))))
                            },
                        )
                        .fuse()
                        .boxed()
                    }
                    None => event_stream,
                };
                Ok(StreamableHttpPostResponse::Sse(event_stream, session_id))
            }
            Some(ct) if ct.as_bytes().starts_with(JSON_MIME_TYPE.as_bytes()) => {
                let body = match read_bounded(response, self.limits.json).await {
                    Ok(body) => body,
                    Err(BoundedReadError::TooLarge { limit }) => return Err(too_large(limit)),
                    Err(BoundedReadError::Transport(e)) => return Err(e.into()),
                };
                // Same leniency as the stock client: a 200 without a valid
                // JSON-RPC message (e.g. a reply to a notification) is treated
                // as accepted.
                match serde_json::from_slice::<ServerJsonRpcMessage>(&body) {
                    Ok(message) => Ok(StreamableHttpPostResponse::Json(message, session_id)),
                    Err(e) => {
                        tracing::warn!(
                            "could not parse JSON response as ServerJsonRpcMessage, treating as accepted: {e}"
                        );
                        Ok(StreamableHttpPostResponse::Accepted)
                    }
                }
            }
            _ => {
                tracing::error!("unexpected content type: {:?}", content_type);
                Err(StreamableHttpError::UnexpectedContentType(content_type))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn ping() -> ClientJsonRpcMessage {
        serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "ping"
        }))
        .unwrap()
    }

    /// Serve one connection with `respond`, after swallowing the request head.
    async fn serve_once<F, Fut>(respond: F) -> String
    where
        F: FnOnce(tokio::net::TcpStream) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Read until the end of the request head and its small JSON body.
            let mut buf = vec![0u8; 8192];
            let _ = stream.read(&mut buf).await;
            respond(stream).await;
        });
        uri
    }

    async fn post(uri: String) -> Result<StreamableHttpPostResponse, ClientError> {
        post_with(uri, Limits::default()).await
    }

    async fn post_with(
        uri: String,
        limits: Limits,
    ) -> Result<StreamableHttpPostResponse, ClientError> {
        let client = BoundedHttpClient::with_limits(reqwest::Client::new(), limits);
        tokio::time::timeout(
            Duration::from_secs(60),
            client.post_message(uri.into(), ping(), None, None, HashMap::new()),
        )
        .await
        .expect("post_message must not hang on an endless body")
    }

    #[tokio::test]
    async fn endless_chunked_json_body_is_cut_off() {
        let (sent_tx, sent_rx) = tokio::sync::oneshot::channel::<usize>();
        let uri = serve_once(|mut stream| async move {
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .await
                .unwrap();
            // Never-ending whitespace, 64 KiB per chunk, until the client
            // hangs up. The client must hang up long before this finishes.
            let chunk = vec![b' '; 64 * 1024];
            let header = format!("{:x}\r\n", chunk.len());
            let mut sent: usize = 0;
            for _ in 0..4096 {
                let ok = stream.write_all(header.as_bytes()).await.is_ok()
                    && stream.write_all(&chunk).await.is_ok()
                    && stream.write_all(b"\r\n").await.is_ok();
                if !ok {
                    break;
                }
                sent += chunk.len();
            }
            let _ = sent_tx.send(sent);
        })
        .await;
        let err = post(uri).await.unwrap_err();
        assert!(err.to_string().contains("byte limit"), "{err}");
        let sent = tokio::time::timeout(Duration::from_secs(60), sent_rx)
            .await
            .expect("server must see the client hang up")
            .unwrap();
        assert!(
            sent < 4096 * 64 * 1024,
            "client kept reading an unbounded body ({sent} bytes)"
        );
    }

    #[tokio::test]
    async fn oversized_content_length_is_rejected_before_reading() {
        let uri = serve_once(|mut stream| async move {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                MAX_JSON_RESPONSE_BYTES + 1
            );
            let _ = stream.write_all(head.as_bytes()).await;
            // The body is never sent.
            tokio::time::sleep(Duration::from_secs(5)).await;
        })
        .await;
        let err = post(uri).await.unwrap_err();
        assert!(err.to_string().contains("byte limit"), "{err}");
    }

    #[tokio::test]
    async fn oversized_error_body_is_cut_short_but_keeps_its_status() {
        let uri = serve_once(|mut stream| async move {
            let body = vec![b'x'; MAX_ERROR_BODY_BYTES * 2];
            let head = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&body).await;
        })
        .await;
        let message = post(uri).await.unwrap_err().to_string();
        assert!(message.contains("HTTP 500"), "{message}");
        assert!(message.contains("(truncated)"), "{message}");
        assert!(
            message.len() < MAX_ERROR_BODY_BYTES + 200,
            "{}",
            message.len()
        );
    }

    #[tokio::test]
    async fn oversized_unauthorized_body_still_starts_sign_in() {
        let uri = serve_once(|mut stream| async move {
            let body = vec![b'x'; MAX_ERROR_BODY_BYTES * 4];
            let head = format!(
                "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer realm=\"mcp\"\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&body).await;
        })
        .await;
        assert!(matches!(
            post(uri).await.unwrap_err(),
            StreamableHttpError::AuthRequired(_)
        ));
    }

    #[tokio::test]
    async fn oversized_unauthorized_body_without_challenge_keeps_its_status() {
        let uri = serve_once(|mut stream| async move {
            let body = vec![b'x'; MAX_ERROR_BODY_BYTES * 4];
            let head = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&body).await;
        })
        .await;
        let message = post(uri).await.unwrap_err().to_string();
        assert!(message.contains("HTTP 401"), "{message}");
    }

    #[tokio::test]
    async fn small_error_body_is_still_reported() {
        let uri = serve_once(|mut stream| async move {
            let body = b"upstream exploded";
            let head = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(body).await;
        })
        .await;
        let err = post(uri).await.unwrap_err();
        assert!(err.to_string().contains("upstream exploded"), "{err}");
    }

    #[tokio::test]
    async fn normal_json_response_is_parsed() {
        let uri = serve_once(|mut stream| async move {
            let body = br#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(body).await;
        })
        .await;
        match post(uri).await.unwrap() {
            StreamableHttpPostResponse::Json(_, _) => {}
            other => panic!("expected a JSON response, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn accepted_response_is_passed_through() {
        let uri = serve_once(|mut stream| async move {
            let _ = stream
                .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n")
                .await;
        })
        .await;
        assert!(matches!(
            post(uri).await.unwrap(),
            StreamableHttpPostResponse::Accepted
        ));
    }

    #[tokio::test]
    async fn unauthorized_with_challenge_requests_auth() {
        let uri = serve_once(|mut stream| async move {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer realm=\"mcp\"\r\nContent-Length: 0\r\n\r\n",
                )
                .await;
        })
        .await;
        assert!(matches!(
            post(uri).await.unwrap_err(),
            StreamableHttpError::AuthRequired(_)
        ));
    }

    #[test]
    fn scope_is_extracted_from_challenges() {
        assert_eq!(
            extract_scope_from_header(r#"Bearer error="insufficient_scope", scope="a b""#),
            Some("a b".to_string())
        );
        assert_eq!(
            extract_scope_from_header("Bearer scope=read:data, x=y"),
            Some("read:data".to_string())
        );
        assert_eq!(extract_scope_from_header("Bearer"), None);
    }

    const SSE_HEAD: &[u8] =
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";

    fn small_events(event: usize) -> Limits {
        Limits {
            event,
            ..Limits::default()
        }
    }

    /// Write `chunk` as HTTP chunks until the client hangs up; report how
    /// many bytes went out.
    async fn write_forever(
        stream: &mut tokio::net::TcpStream,
        chunk: &[u8],
        rounds: usize,
    ) -> usize {
        let header = format!("{:x}\r\n", chunk.len());
        let mut sent = 0;
        for _ in 0..rounds {
            let ok = stream.write_all(header.as_bytes()).await.is_ok()
                && stream.write_all(chunk).await.is_ok()
                && stream.write_all(b"\r\n").await.is_ok();
            if !ok {
                break;
            }
            sent += chunk.len();
        }
        sent
    }

    type Events = BoxStream<'static, Result<Sse, SseError>>;

    fn into_events(response: StreamableHttpPostResponse) -> Events {
        match response {
            StreamableHttpPostResponse::Sse(events, _) => events,
            other => panic!("expected an event stream, got {other:?}"),
        }
    }

    async fn next_event(events: &mut Events) -> Option<Result<Sse, SseError>> {
        tokio::time::timeout(Duration::from_secs(60), events.next())
            .await
            .expect("the event stream must not hang")
    }

    /// The server must see the client hang up WHILE the caller still holds the
    /// event stream: the guard has to drop the response itself.
    async fn assert_hung_up(sent_rx: tokio::sync::oneshot::Receiver<usize>, chunk_len: usize) {
        let sent = tokio::time::timeout(Duration::from_secs(60), sent_rx)
            .await
            .expect("server must see the client hang up while the stream is still held")
            .unwrap();
        assert!(
            sent < 100_000 * chunk_len,
            "client kept reading an endless event ({sent} bytes)"
        );
    }

    async fn assert_endless_event_is_cut(chunk: &'static [u8]) {
        let (sent_tx, sent_rx) = tokio::sync::oneshot::channel::<usize>();
        let uri = serve_once(move |mut stream| async move {
            stream.write_all(SSE_HEAD).await.unwrap();
            let sent = write_forever(&mut stream, chunk, 100_000).await;
            let _ = sent_tx.send(sent);
        })
        .await;
        let mut events = into_events(post_with(uri, small_events(256 * 1024)).await.unwrap());
        // The request is answered at once with a JSON-RPC error carrying its
        // id, so the tool call fails instead of waiting for its timeout.
        let first = next_event(&mut events)
            .await
            .expect("an answer, not a clean end")
            .expect("the limit error is turned into a JSON-RPC error event");
        let data = first.data.expect("data");
        assert!(data.contains("byte limit"), "{data}");
        assert!(data.contains("\"id\":1"), "{data}");
        assert!(data.contains("\"error\""), "{data}");
        match serde_json::from_str::<ServerJsonRpcMessage>(&data).expect("a JSON-RPC message") {
            JsonRpcMessage::Error(error) => {
                assert_eq!(
                    serde_json::to_value(&error.id).unwrap(),
                    serde_json::json!(1)
                );
                assert!(error.error.message.contains("byte limit"), "{error:?}");
            }
            other => panic!("expected a JSON-RPC error, got {other:?}"),
        }
        // The stream is over (the parser may flush the one partial event it
        // already holds, bounded by the limit), and the connection is already
        // closed although `events` is still alive.
        let mut flushed = 0;
        while next_event(&mut events).await.is_some() {
            flushed += 1;
            assert!(flushed <= 1, "stream kept yielding after the error");
        }
        assert_hung_up(sent_rx, chunk.len()).await;
        drop(events);
    }

    #[tokio::test]
    async fn endless_data_line_in_a_post_reply_is_cut_off() {
        assert_endless_event_is_cut(&[b'a'; 16 * 1024]).await;
    }

    #[tokio::test]
    async fn endless_data_lines_without_a_blank_line_are_cut_off() {
        // Many short lines, never a blank one: one event that never ends.
        const LINES: &[u8] = &{
            let mut buf = [b'x'; 16 * 1024];
            let mut i = 0;
            while i + 16 <= buf.len() {
                let line = b"data: abcdefghi\n";
                let mut j = 0;
                while j < 16 {
                    buf[i + j] = line[j];
                    j += 1;
                }
                i += 16;
            }
            buf
        };
        assert_endless_event_is_cut(LINES).await;
    }

    #[tokio::test]
    async fn long_healthy_event_stream_is_not_cut_off() {
        // 3000 events of about 40 bytes: far more than the 1 KiB event limit
        // in total, but no single event is large.
        const EVENTS: usize = 3000;
        let uri = serve_once(|mut stream| async move {
            stream.write_all(SSE_HEAD).await.unwrap();
            for i in 0..EVENTS {
                let eol = if i % 2 == 0 { "\n\n" } else { "\r\n\r\n" };
                let event = format!("id: {i}\ndata: {{\"n\":{i}}}{eol}");
                let _ = stream
                    .write_all(format!("{:x}\r\n{event}\r\n", event.len()).as_bytes())
                    .await;
            }
            let _ = stream.write_all(b"0\r\n\r\n").await;
        })
        .await;
        let response = post_with(uri, small_events(1024)).await.unwrap();
        let StreamableHttpPostResponse::Sse(mut events, _) = response else {
            panic!("expected an event stream");
        };
        let mut seen = 0;
        while let Some(event) = tokio::time::timeout(Duration::from_secs(60), events.next())
            .await
            .unwrap()
        {
            event.expect("a healthy stream must not fail");
            seen += 1;
        }
        assert_eq!(seen, EVENTS);
    }

    #[tokio::test]
    async fn endless_event_on_the_get_stream_is_cut_off() {
        let (sent_tx, sent_rx) = tokio::sync::oneshot::channel::<usize>();
        let uri = serve_once(|mut stream| async move {
            stream.write_all(SSE_HEAD).await.unwrap();
            let sent = write_forever(&mut stream, &[b'a'; 16 * 1024], 100_000).await;
            let _ = sent_tx.send(sent);
        })
        .await;
        let client =
            BoundedHttpClient::with_limits(reqwest::Client::new(), small_events(64 * 1024));
        let mut events = tokio::time::timeout(
            Duration::from_secs(60),
            client.get_stream(uri.into(), "session".into(), None, None, HashMap::new()),
        )
        .await
        .expect("get_stream must not hang")
        .unwrap();
        let err = next_event(&mut events)
            .await
            .expect("an error, not a clean end")
            .unwrap_err();
        assert!(err.to_string().contains("byte limit"), "{err}");
        assert!(next_event(&mut events).await.is_none());
        assert_hung_up(sent_rx, 16 * 1024).await;

        // A server that broke the limit gets no second event stream, so
        // rmcp's immediate reconnect cannot loop on 64 KiB reads. No server
        // is listening any more: the refusal must come from the client.
        let again = tokio::time::timeout(
            Duration::from_secs(60),
            client.get_stream(
                "http://127.0.0.1:9/mcp".into(),
                "session".into(),
                None,
                None,
                HashMap::new(),
            ),
        )
        .await
        .expect("must not hang");
        let message = again.err().expect("must refuse").to_string();
        assert!(message.contains("oversized event"), "{message}");
        drop(events);
    }

    #[tokio::test]
    async fn get_stream_reports_servers_without_sse() {
        let uri = serve_once(|mut stream| async move {
            let _ = stream
                .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
                .await;
        })
        .await;
        let client = BoundedHttpClient::new(reqwest::Client::new());
        let result = client
            .get_stream(uri.into(), "session".into(), None, None, HashMap::new())
            .await;
        assert!(matches!(
            result.err(),
            Some(StreamableHttpError::ServerDoesNotSupportSse)
        ));
    }

    fn feed(limit: usize, chunks: &[&[u8]]) -> Vec<Result<usize, String>> {
        let items: Vec<Result<Vec<u8>, std::io::Error>> =
            chunks.iter().map(|c| Ok(c.to_vec())).collect();
        futures::executor::block_on(
            bound_event_size(
                futures::stream::iter(items),
                limit,
                Some(Arc::new(Tripwire::new("test"))),
            )
            .map(|r| r.map(|b| b.len()).map_err(|e| e.to_string()))
            .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn event_counter_restarts_at_every_kind_of_blank_line() {
        // Each event is 8 bytes ("data: a\n") plus its blank line.
        for eol in ["\n", "\r\n"] {
            let event = format!("data: a{eol}{eol}");
            let stream: Vec<u8> = event.as_bytes().repeat(1000);
            let out = feed(20, &[&stream]);
            assert!(out.iter().all(Result::is_ok), "{eol:?}: {out:?}");
        }
    }

    #[test]
    fn event_counter_sees_boundaries_split_across_chunks() {
        let out = feed(
            20,
            &[
                b"data: a\r",
                b"\n\r",
                b"\ndata: b\n",
                b"\n",
                b"data: c\r\n\r",
                b"\n",
                b"data: d\n\r\n",
            ],
        );
        assert!(out.iter().all(Result::is_ok), "{out:?}");
    }

    #[test]
    fn event_counter_does_not_treat_a_bare_cr_as_a_boundary() {
        // sse-stream splits on LF only, so these CRs do not end the event
        // and the buffered data keeps growing.
        let flood = b"data: a\r\r".repeat(100);
        let out = feed(64, &[&flood]);
        assert!(out.last().unwrap().is_err(), "{out:?}");
        // CR CR LF is not a blank line either.
        let flood = b"data: a\n\r\r\n".repeat(100);
        let out = feed(64, &[&flood]);
        assert!(out.last().unwrap().is_err(), "{out:?}");
    }

    #[test]
    fn event_counter_stops_the_stream_after_the_error() {
        let out = feed(8, &[b"data: way too long\n", b"data: x\n\n"]);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(out[0].as_ref().unwrap_err().contains("byte limit"));
    }

    #[test]
    fn event_counter_accepts_an_event_of_exactly_the_limit() {
        let out = feed(9, &[b"data: a\n\n"]);
        assert!(out.iter().all(Result::is_ok), "{out:?}");
        let out = feed(7, &[b"data: a\n\n"]);
        assert!(out.iter().any(Result::is_err), "{out:?}");
    }

    #[tokio::test]
    async fn a_long_line_in_tiny_chunks_is_not_quadratic() {
        // 1 MiB on one line, one byte per chunk. Without merging the parser
        // copies the unfinished line for every chunk (about 5 * 10^11 bytes).
        let mut body = b"data: ".to_vec();
        body.extend(std::iter::repeat_n(b'a', 1 << 20));
        body.extend_from_slice(b"\n\n");
        let chunks: Vec<Result<Vec<u8>, std::io::Error>> =
            body.iter().map(|b| Ok(vec![*b])).collect();
        let started = std::time::Instant::now();
        let bounded = bound_event_size(futures::stream::iter(chunks), 4 << 20, None);
        let events: Vec<_> = SseStream::from_byte_stream(bounded).collect().await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
        assert_eq!(events.len(), 1);
        let event = events.into_iter().next().unwrap().unwrap();
        assert_eq!(event.data.unwrap().len(), 1 << 20);
    }

    #[test]
    fn merged_chunks_keep_their_bytes_and_flush_at_the_end() {
        let items: Vec<Result<Vec<u8>, std::io::Error>> = [&b"da"[..], b"ta: x", b"\nid", b": 1"]
            .iter()
            .map(|c| Ok(c.to_vec()))
            .collect();
        let out: Vec<Vec<u8>> = futures::executor::block_on(
            bound_event_size(futures::stream::iter(items), 1024, None)
                .map(|r| r.unwrap().to_vec())
                .collect(),
        );
        // Held until a chunk completes a line, then the tail on stream end.
        assert_eq!(out, vec![b"data: x\nid".to_vec(), b": 1".to_vec()]);
        let joined: Vec<u8> = out.concat();
        assert_eq!(joined, b"data: x\nid: 1");
    }

    #[tokio::test]
    async fn an_oversized_post_reply_does_not_switch_off_notifications() {
        // The reply to one request breaks the event limit ...
        let uri = serve_once(|mut stream| async move {
            stream.write_all(SSE_HEAD).await.unwrap();
            let _ = write_forever(&mut stream, &[b'a'; 16 * 1024], 100_000).await;
        })
        .await;
        let client =
            BoundedHttpClient::with_limits(reqwest::Client::new(), small_events(64 * 1024));
        let response = client
            .post_message(uri.into(), ping(), None, None, HashMap::new())
            .await
            .unwrap();
        let mut replies = into_events(response);
        let first = next_event(&mut replies).await.unwrap().unwrap();
        assert!(first.data.unwrap().contains("byte limit"));
        drop(replies);

        // ... and the notification stream still opens.
        let uri = serve_once(|mut stream| async move {
            stream.write_all(SSE_HEAD).await.unwrap();
            let event = "data: {}\n\n";
            let _ = stream
                .write_all(format!("{:x}\r\n{event}\r\n0\r\n\r\n", event.len()).as_bytes())
                .await;
        })
        .await;
        let mut events = client
            .get_stream(uri.into(), "session".into(), None, None, HashMap::new())
            .await
            .expect("the notification stream must not be refused");
        let event = next_event(&mut events).await.unwrap().unwrap();
        assert_eq!(event.data.as_deref(), Some("{}"));
    }

    #[tokio::test]
    async fn cancelling_a_request_ends_its_reply_stream_and_closes_the_connection() {
        let (sent_tx, sent_rx) = tokio::sync::oneshot::channel::<usize>();
        let uri = serve_once(|mut stream| async move {
            stream.write_all(SSE_HEAD).await.unwrap();
            // A reply that never completes: slow, steady keep-alive comments.
            let sent = write_forever(&mut stream, b": keep-alive\n", 100_000).await;
            let _ = sent_tx.send(sent);
        })
        .await;
        let client = BoundedHttpClient::new(reqwest::Client::new());
        let mut events = into_events(
            client
                .post_message(uri.into(), ping(), None, None, HashMap::new())
                .await
                .unwrap(),
        );
        // What mcp_client sends when a request times out.
        let cancel: ClientJsonRpcMessage = serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 1, "reason": "timed out"}
        }))
        .unwrap();
        let ack = serve_once(|mut stream| async move {
            let _ = stream
                .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n")
                .await;
        })
        .await;
        client
            .post_message(ack.into(), cancel, None, None, HashMap::new())
            .await
            .unwrap();
        // The reply stream is over, although the caller still holds it ...
        assert!(next_event(&mut events).await.is_none());
        // ... and the server sees the connection close.
        assert_hung_up(sent_rx, 14).await;
        drop(events);
        assert!(client.replies.lock().unwrap().is_empty());
    }

    /// Serve every connection with a short event stream that then closes.
    async fn serve_short_streams() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let _ = stream.read(&mut buf).await;
                    stream.write_all(SSE_HEAD).await.unwrap();
                    let event = "retry: 0\ndata: {}\n\n";
                    let _ = stream
                        .write_all(format!("{:x}\r\n{event}\r\n0\r\n\r\n", event.len()).as_bytes())
                        .await;
                });
            }
        });
        uri
    }

    async fn open_and_drain(client: &BoundedHttpClient, uri: &str) -> Duration {
        let started = std::time::Instant::now();
        let mut events = client
            .get_stream(uri.into(), "session".into(), None, None, HashMap::new())
            .await
            .unwrap();
        while next_event(&mut events).await.is_some() {}
        started.elapsed()
    }

    #[tokio::test]
    async fn quick_reconnects_of_the_notification_stream_are_spaced_and_grow() {
        let uri = serve_short_streams().await;
        let mut client = BoundedHttpClient::new(reqwest::Client::new());
        client.reconnect_policy = ReconnectPolicy {
            base: Duration::from_millis(300),
            cap: Duration::from_millis(1200),
            healthy_after: Duration::from_secs(3600),
        };
        // Lower bounds are exact (a sleep never ends early); upper bounds
        // leave a loaded build machine 200 ms of slack.
        let first = open_and_drain(&client, &uri).await;
        assert!(
            first < Duration::from_millis(250),
            "first is immediate: {first:?}"
        );
        let second = open_and_drain(&client, &uri).await;
        assert!(second >= Duration::from_millis(270), "gap 1: {second:?}");
        let third = open_and_drain(&client, &uri).await;
        assert!(
            third >= Duration::from_millis(550),
            "gap 2 doubles: {third:?}"
        );
        let fourth = open_and_drain(&client, &uri).await;
        let fifth = open_and_drain(&client, &uri).await;
        assert!(fourth >= Duration::from_millis(1100), "gap 3: {fourth:?}");
        assert!(fifth >= Duration::from_millis(1100), "capped: {fifth:?}");
        assert!(fifth < Duration::from_millis(3000), "capped: {fifth:?}");
    }

    #[tokio::test]
    async fn a_stream_that_lived_long_enough_resets_the_spacing() {
        let uri = serve_short_streams().await;
        let mut client = BoundedHttpClient::new(reqwest::Client::new());
        client.reconnect_policy = ReconnectPolicy {
            base: Duration::from_millis(300),
            cap: Duration::from_millis(1200),
            healthy_after: Duration::from_millis(150),
        };
        open_and_drain(&client, &uri).await;
        open_and_drain(&client, &uri).await;
        // Hold this one open past `healthy_after` before it ends.
        let mut events = client
            .get_stream(uri.as_str().into(), "s".into(), None, None, HashMap::new())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        while next_event(&mut events).await.is_some() {}
        drop(events);
        let after = open_and_drain(&client, &uri).await;
        assert!(after < Duration::from_millis(250), "reset: {after:?}");
    }

    #[test]
    fn a_stream_cut_by_an_idle_timeout_is_not_paced_as_failing() {
        // Behind a proxy that drops quiet connections after 55 s the stream
        // always dies before a minute. With the default policy that is still
        // a healthy stream, so the next one opens at once.
        let policy = ReconnectPolicy::default();
        let now = tokio::time::Instant::now();
        let Some(opened) = now.checked_sub(Duration::from_secs(55)) else {
            return; // the clock started less than a minute ago
        };
        let state = ReconnectState {
            streak: 6,
            generation: 1,
            opened: Some(opened),
            ended: Some(now),
        };
        assert_eq!(state.plan(&policy, now), (Duration::ZERO, 0));
        // A stream that dies in a second is still paced, and the gap grows.
        let quick = ReconnectState {
            streak: 2,
            generation: 1,
            opened: Some(now),
            ended: Some(now),
        };
        let (wait, streak) = quick.plan(&policy, now);
        assert_eq!(wait, Duration::from_secs(4));
        assert_eq!(streak, 3);
        assert!(policy.healthy_after <= Duration::from_secs(10));
    }

    #[tokio::test]
    async fn chunks_are_merged_to_the_newline_not_every_64_kib() {
        // Chunks are merged to the newline only; a held partial line never
        // outlives its stream.
        let chunks: Vec<Result<Vec<u8>, std::io::Error>> =
            (0..4).map(|_| Ok(vec![b'a'; 64 * 1024])).collect();
        let merged: Vec<_> = bound_event_size(futures::stream::iter(chunks), 1 << 20, None)
            .collect()
            .await;
        // Four 64 KiB chunks without a newline are passed on as one piece
        // when the stream ends, not as four.
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].as_ref().unwrap().len(), 256 * 1024);
    }

    fn initialize_message() -> ClientJsonRpcMessage {
        serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"}
            }
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn an_initialize_that_is_never_answered_is_cut_off_at_the_http_level() {
        // A real socket that accepts the request and then says nothing.
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel::<()>();
        let uri = serve_once(|mut stream| async move {
            // The client hanging up is what this waits for.
            let mut buf = [0u8; 64];
            while let Ok(n) = stream.read(&mut buf).await {
                if n == 0 {
                    break;
                }
            }
            let _ = closed_tx.send(());
        })
        .await;
        let client = BoundedHttpClient::new(reqwest::Client::new())
            .with_initialize_deadline(Duration::from_millis(300));
        let started = std::time::Instant::now();
        let result = client
            .post_message(uri.into(), initialize_message(), None, None, HashMap::new())
            .await;
        let error = result.err().expect("an unanswered initialize must fail");
        assert!(
            matches!(&error, StreamableHttpError::Client(e) if e.is_timeout()),
            "{error:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        // ... and the connection is closed, so the server end sees it.
        tokio::time::timeout(Duration::from_secs(10), closed_rx)
            .await
            .expect("the connection must be closed after the deadline")
            .unwrap();
    }

    #[tokio::test]
    async fn an_initialize_reply_that_trickles_is_cut_off_at_the_http_level() {
        let (sent_tx, sent_rx) = tokio::sync::oneshot::channel::<usize>();
        let uri = serve_once(|mut stream| async move {
            stream.write_all(SSE_HEAD).await.unwrap();
            // One tiny comment every 50 ms, for ever.
            let mut sent = 0;
            for _ in 0..2000 {
                let ok = stream.write_all(b"4\r\n:\n\n\n\r\n").await.is_ok();
                if !ok {
                    break;
                }
                sent += 1;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let _ = sent_tx.send(sent);
        })
        .await;
        let client = BoundedHttpClient::new(reqwest::Client::new())
            .with_initialize_deadline(Duration::from_millis(500));
        let response = client
            .post_message(uri.into(), initialize_message(), None, None, HashMap::new())
            .await
            .unwrap();
        let mut events = into_events(response);
        let finished = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(item) = next_event(&mut events).await {
                if item.is_err() {
                    return true;
                }
            }
            true
        })
        .await;
        assert!(
            finished.is_ok(),
            "the reply stream must end at the deadline"
        );
        drop(events);
        let sent = tokio::time::timeout(Duration::from_secs(10), sent_rx)
            .await
            .expect("the server must see the client hang up")
            .unwrap();
        assert!(sent < 1000, "client kept reading: {sent}");
    }

    #[tokio::test]
    async fn the_initialize_deadline_does_not_apply_to_other_requests() {
        let uri = serve_once(|mut stream| async move {
            tokio::time::sleep(Duration::from_millis(700)).await;
            let body = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
        })
        .await;
        let client = BoundedHttpClient::new(reqwest::Client::new())
            .with_initialize_deadline(Duration::from_millis(200));
        client
            .post_message(uri.into(), ping(), None, None, HashMap::new())
            .await
            .expect("a slow tool call is not an initialize");
    }
}
