//! A Streamable HTTP client for MCP that bounds how much of a response body it
//! will buffer.
//!
//! rmcp before 3.9.0 reads non-streaming response bodies into memory with no
//! limit (RUSTSEC-2026-0462). A malicious or compromised MCP server can answer
//! the `initialize` POST with a chunked `application/json` body that never
//! ends and take the whole host down. rmcp 3.x fixes this upstream, but
//! `pctx_*` and `sacp` still pin rmcp 1.x, so the dependency cannot be removed
//! yet. Until the migration lands, every Streamable HTTP extension we start
//! goes through this client, which mirrors rmcp 1.7's reqwest client and
//! enforces the same limits rmcp 3.9 uses: 16 MiB for a successful JSON body
//! and 64 KiB for an error body, counted while streaming and after
//! decompression. SSE streams are unaffected (each event is capped by rmcp).
//!
//! `AuthClient<BoundedHttpClient>` wraps this for OAuth, so the 401 fallback
//! path is bounded too. The Unix-socket transport is not covered (see
//! `extension_manager.rs`).

use std::{borrow::Cow, collections::HashMap, sync::Arc};

use futures::{stream::BoxStream, StreamExt};
use axum::http::{
    header::{ACCEPT, CONTENT_TYPE, WWW_AUTHENTICATE},
    HeaderName, HeaderValue, StatusCode,
};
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

/// Largest successful (2xx) JSON-RPC response body we will buffer.
pub const MAX_JSON_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Largest error response body we will buffer for diagnostics.
pub const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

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
}

impl BoundedHttpClient {
    pub fn new(inner: reqwest::Client) -> Self {
        Self { inner }
    }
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
        // SSE streams are not buffered and rmcp caps each event, so the stock
        // implementation is already bounded.
        self.inner
            .get_stream(uri, session_id, last_event_id, auth_token, custom_headers)
            .await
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
        let session_was_attached = session_id.is_some();
        if let Some(session_id) = session_id {
            request = request.header(HEADER_SESSION_ID, session_id.as_ref());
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
        // an McpError, but they are read through the small error cap.
        if !status.is_success() {
            let body = match read_bounded(response, MAX_ERROR_BODY_BYTES).await {
                Ok(body) => body,
                Err(BoundedReadError::TooLarge { limit }) => return Err(too_large(limit)),
                Err(BoundedReadError::Transport(_)) => b"<failed to read response body>".to_vec(),
            };
            if content_type
                .as_deref()
                .is_some_and(|ct| ct.as_bytes().starts_with(JSON_MIME_TYPE.as_bytes()))
            {
                if let Some(message) = parse_json_rpc_error(&body) {
                    return Ok(StreamableHttpPostResponse::Json(message, session_id));
                }
                tracing::warn!("HTTP {status}: could not parse JSON body as a JSON-RPC error");
            }
            return Err(StreamableHttpError::UnexpectedServerResponse(Cow::Owned(
                format!("HTTP {status}: {}", String::from_utf8_lossy(&body)),
            )));
        }

        match content_type.as_deref() {
            Some(ct) if ct.as_bytes().starts_with(EVENT_STREAM_MIME_TYPE.as_bytes()) => {
                let event_stream = SseStream::from_byte_stream(response.bytes_stream()).boxed();
                Ok(StreamableHttpPostResponse::Sse(event_stream, session_id))
            }
            Some(ct) if ct.as_bytes().starts_with(JSON_MIME_TYPE.as_bytes()) => {
                let body = match read_bounded(response, MAX_JSON_RESPONSE_BYTES).await {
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
        let client = BoundedHttpClient::new(reqwest::Client::new());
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
    async fn oversized_error_body_is_rejected() {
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
        let err = post(uri).await.unwrap_err();
        assert!(err.to_string().contains("byte limit"), "{err}");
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
}
