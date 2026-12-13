use crate::error::ConfigError;
use serde::Deserialize;
use std::net::{IpAddr, SocketAddr};

#[derive(Debug, Default, Deserialize)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub tls: bool,
    pub tls_cert_path: Option<String>,
    pub tls_key_path: Option<String>,
    /// Opt-in LAN voice-only listener for the standalone watch
    /// (`daemon.voice_gateway`). Default OFF.
    #[serde(default)]
    pub voice_gateway: crate::voice_gateway::GatewaySettings,
}

impl Settings {
    pub fn socket_addr(&self) -> Result<SocketAddr, ConfigError> {
        if let Ok(ip) = self.host.parse::<IpAddr>() {
            return Ok(SocketAddr::new(ip, self.port));
        }
        // Retain bracketed IPv6 literals accepted by previous configurations.
        format!("{}:{}", self.host, self.port)
            .parse()
            .map_err(|_| ConfigError::Other(format!("invalid daemon bind address: {}", self.host)))
    }

    pub fn new() -> Result<Self, ConfigError> {
        Self::load_and_validate()
    }

    /// Apply CLI flag overrides (highest priority).
    pub fn with_overrides(mut self, host: Option<String>, port: Option<u16>) -> Self {
        if let Some(h) = host {
            self.host = h;
        }
        if let Some(p) = port {
            self.port = p;
        }
        self
    }

    fn load_and_validate() -> Result<Self, ConfigError> {
        // ── Defaults ──
        let mut settings = Settings {
            host: default_host(),
            port: default_port(),
            tls: default_tls(),
            tls_cert_path: None,
            tls_key_path: None,
            voice_gateway: Default::default(),
        };

        // ── Layer 1: config.yaml daemon section (PERMAGENT_CONFIG) ──
        if let Ok(config_path) = std::env::var("PERMAGENT_CONFIG") {
            if let Ok(content) = std::fs::read_to_string(&config_path) {
                if let Ok(yaml) = serde_yaml::from_str::<serde_yaml::Value>(&content) {
                    if let Some(daemon) = yaml.get("daemon") {
                        if let Some(h) = daemon.get("host").and_then(|v| v.as_str()) {
                            settings.host = h.to_string();
                        }
                        if let Some(p) = daemon.get("port").and_then(|v| v.as_u64()) {
                            settings.port = p as u16;
                        }
                        if let Some(t) = daemon.get("tls").and_then(|v| v.as_bool()) {
                            settings.tls = t;
                        }
                        if let Some(g) = daemon.get("voice_gateway") {
                            match serde_yaml::from_value(g.clone()) {
                                Ok(g) => settings.voice_gateway = g,
                                Err(e) => tracing::warn!(
                                    "ignoring invalid daemon.voice_gateway config: {e}"
                                ),
                            }
                        }
                    }
                }
            }
        }

        // ── Layer 2: env vars (HOST/PORT override config.yaml) ──
        if let Ok(h) = std::env::var("HOST") {
            settings.host = h;
        }
        if let Ok(p) = std::env::var("PORT") {
            if let Ok(p) = p.parse() {
                settings.port = p;
            }
        }

        // GOOSE_* prefixed vars for backwards compatibility
        if let Ok(h) = std::env::var("GOOSE_HOST") {
            settings.host = h;
        }
        if let Ok(p) = std::env::var("GOOSE_PORT") {
            if let Ok(p) = p.parse() {
                settings.port = p;
            }
        }
        if let Ok(t) = std::env::var("GOOSE_TLS") {
            if let Ok(t) = t.parse() {
                settings.tls = t;
            }
        }

        settings.tls_cert_path = std::env::var("GOOSE_TLS_CERT_PATH").ok();
        settings.tls_key_path = std::env::var("GOOSE_TLS_KEY_PATH").ok();

        Ok(settings)
    }
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    3001
}

fn default_tls() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_socket_addr_conversion() {
        let server_settings = Settings {
            host: "127.0.0.1".to_string(),
            port: 3001,
            tls: false,
            tls_cert_path: None,
            tls_key_path: None,
            voice_gateway: Default::default(),
        };
        let addr = server_settings.socket_addr().unwrap();
        assert_eq!(addr.to_string(), "127.0.0.1:3001");
        for host in ["::1", "[::1]"] {
            assert_eq!(
                Settings {
                    host: host.into(),
                    port: 3001,
                    ..Settings::default()
                }
                .socket_addr()
                .unwrap()
                .to_string(),
                "[::1]:3001"
            );
        }
        assert!(Settings {
            host: "invalid".into(),
            ..Settings::default()
        }
        .socket_addr()
        .is_err());
    }
}
