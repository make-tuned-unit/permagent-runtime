//! Keep the same listener, TLS setup and peer address through startup. Pick
//! the router per request, including on a connection opened before handover.
use axum::extract::Request;
use axum::handler::Handler;
use axum::http::{header, StatusCode};
use axum::routing::{any_service, MethodRouter};
use axum::{middleware, Json, Router};
use std::sync::{Arc, OnceLock};
use tower_http::cors::CorsLayer;

#[derive(Clone)]
pub struct StartGate {
    starting: MethodRouter,
    ready: Arc<OnceLock<MethodRouter>>,
}

impl StartGate {
    pub fn new(cors: CorsLayer) -> Self {
        let starting = Router::new()
            .fallback(|| async {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::CACHE_CONTROL, "no-store")],
                    Json(serde_json::json!({
                        "status": "starting",
                        "step": permagent::start_progress::step()
                    })),
                )
            })
            .layer(middleware::from_fn(
                crate::middleware::origin_guard::require_allowed_origin,
            ))
            .layer(cors);
        Self {
            starting: any_service(starting),
            ready: Arc::default(),
        }
    }

    pub fn publish(&self, routes: Router) {
        self.ready.get_or_init(|| any_service(routes));
    }

    pub async fn respond(self, request: Request) -> axum::response::Response {
        let routes = self.ready.get().unwrap_or(&self.starting).clone();
        routes.call(request, ()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::handler::HandlerWithoutStateExt;
    use axum::routing::get;
    use std::net::SocketAddr;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn one_listener_answers_through_handover() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let allowed = axum::http::HeaderValue::from_static("tauri://localhost");
        let gate = StartGate::new(CorsLayer::new().allow_origin(allowed.clone()));
        let dispatch = gate.clone();
        let service = (move |req: Request| dispatch.respond(req))
            .into_make_service_with_connect_info::<SocketAddr>();
        let server = tokio::spawn(async move {
            axum_server::Server::<SocketAddr>::from_listener(listener)
                .serve(service)
                .await
                .unwrap()
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");
        for path in ["/status", "/config/startup", "/api/version", "/anything"] {
            let res = client
                .get(format!("{base}{path}"))
                .header(header::ORIGIN, allowed.clone())
                .send()
                .await
                .unwrap();
            assert_eq!(res.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], allowed);
            assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
            let body: serde_json::Value = res.json().await.unwrap();
            assert_eq!(body.as_object().unwrap().len(), 2);
            assert_eq!(body["status"], "starting");
            assert!(matches!(
                body["step"].as_str(),
                Some("opening" | "copying_database" | "updating_database")
            ));
        }
        let denied = client
            .post(format!("{base}/private"))
            .header("origin", "https://foreign.invalid")
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        // Read a full response and start a second request on this very
        // socket. Its headers finish only after the routes are published.
        let mut during = BufReader::new(tokio::net::TcpStream::connect(addr).await.unwrap());
        during
            .get_mut()
            .write_all(b"GET /status HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut line = String::new();
        during.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("HTTP/1.1 503"));
        let mut length = None;
        loop {
            line.clear();
            assert_ne!(during.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':') {
                if key.eq_ignore_ascii_case("content-length") {
                    length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
        }
        let mut body = vec![0; length.unwrap()];
        during.read_exact(&mut body).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["status"],
            "starting"
        );
        during
            .get_mut()
            .write_all(b"GET /status HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n")
            .await
            .unwrap();
        gate.publish(Router::new().route("/status", get(|axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>| async move {
            assert!(peer.ip().is_loopback());
            "ready"
        })));
        during.get_mut().write_all(b"\r\n").await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            during.read_to_string(&mut response),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("ready"));
        let ready = client.get(format!("{base}/status")).send().await.unwrap();
        assert_eq!(ready.text().await.unwrap(), "ready");
        server.abort();
    }
}
