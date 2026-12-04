use std::{net::TcpStream, sync::Arc, time::Duration};

use moxidize_core::api::user_actions::{UserAction, UserActionResponse};
use reqwest::blocking::Client;
use reqwest::Certificate;
use rustls::{ClientConfig, RootCertStore};
use serde::Deserialize;
use tungstenite::{stream::MaybeTlsStream, WebSocket};

const SERVER_ADDRESS: &str = env!("SERVER_ADDRESS");
const SERVER_PORT: &str = env!("SERVER_PORT");
pub const SERVER_CERTIFICATE: &[u8] = include_bytes!(env!("CA_CERT"));

pub type WsClient = WebSocket<MaybeTlsStream<TcpStream>>;

#[derive(Debug, Deserialize)]
pub struct AuthResponse {
    pub token: String,
    pub expires_in: i64,
    pub user_id: String,
}

pub fn connect_client(read_timeout: Duration) -> Result<WsClient, String> {
    let route = format!("wss://{}:{}/_user/connect", SERVER_ADDRESS, SERVER_PORT);
    let token = crate::auth::load_session_token()?;

    let mut root_store = RootCertStore::empty();
    let cert = rustls_pemfile::read_one_from_slice(SERVER_CERTIFICATE)
        .map_err(|e| format!("invalid CA certificate: {e:?}"))?
        .ok_or("empty CA certificate".to_string())?
        .0;
    let cert = match cert {
        rustls_pemfile::Item::X509Certificate(v) => v,
        _ => return Err("invalid CA certificate format".into()),
    };
    root_store
        .add(cert)
        .map_err(|e| format!("failed to add CA certificate: {e}"))?;
    let config = Arc::new(
        ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth(),
    );
    let sock = TcpStream::connect(format!("{}:{}", SERVER_ADDRESS, SERVER_PORT))
        .map_err(|e| format!("tcp connection failed: {e}"))?;

    let request = tungstenite::http::Request::builder()
        .uri(&route)
        .header("Host", format!("{}:{}", SERVER_ADDRESS, SERVER_PORT))
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header(
            "Sec-WebSocket-Key",
            tungstenite::handshake::client::generate_key(),
        )
        .header("Authorization", format!("Bearer {}", token))
        .body(())
        .map_err(|e| format!("failed to build websocket request: {e}"))?;

    let (client, _response) = tungstenite::client_tls_with_config(
        request,
        sock,
        None,
        Some(tungstenite::Connector::Rustls(config)),
    )
    .map_err(|e| format!("websocket handshake failed: {e}"))?;
    if let MaybeTlsStream::Rustls(stream) = client.get_ref() {
        let _ = stream.sock.set_read_timeout(Some(read_timeout));
        let _ = stream
            .sock
            .set_write_timeout(Some(Duration::from_secs_f32(2.0)));
    }
    Ok(client)
}

pub fn authenticate_user(username: &str, password: &str) -> Result<AuthResponse, String> {
    let cert = Certificate::from_pem(SERVER_CERTIFICATE)
        .map_err(|e| format!("invalid CA certificate: {e}"))?;

    let client = Client::builder()
        .https_only(true)
        .use_rustls_tls()
        .add_root_certificate(cert)
        .build()
        .map_err(|e| format!("failed to build auth client: {e}"))?;

    let route = format!("https://{}:{}/_user/auth", SERVER_ADDRESS, SERVER_PORT);
    let response = client
        .post(route)
        .json(&serde_json::json!({
            "username": username,
            "password": password,
        }))
        .send()
        .map_err(|e| format!("authentication request failed: {e}"))?;

    let response = response
        .error_for_status()
        .map_err(|e| format!("authentication failed: {e}"))?;

    response
        .json::<AuthResponse>()
        .map_err(|e| format!("failed to parse auth response: {e}"))
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct CreateApiKeyResponse {
    pub api_key: String,
    pub role: String,
}

pub enum ApiKeyError {
    Forbidden,
    Other(String),
}

pub fn create_api_key(
    session_token: &str,
    label: &str,
    role: &str,
) -> Result<CreateApiKeyResponse, ApiKeyError> {
    let cert = Certificate::from_pem(SERVER_CERTIFICATE)
        .map_err(|e| ApiKeyError::Other(format!("invalid CA certificate: {e}")))?;

    let client = Client::builder()
        .https_only(true)
        .use_rustls_tls()
        .add_root_certificate(cert)
        .build()
        .map_err(|e| ApiKeyError::Other(format!("failed to build client: {e}")))?;

    let route = format!("https://{}:{}/_user/apikey", SERVER_ADDRESS, SERVER_PORT);
    let response = client
        .post(route)
        .header("Authorization", format!("Bearer {session_token}"))
        .json(&serde_json::json!({ "label": label, "role": role }))
        .send()
        .map_err(|e| ApiKeyError::Other(format!("request failed: {e}")))?;

    if response.status() == reqwest::StatusCode::FORBIDDEN {
        return Err(ApiKeyError::Forbidden);
    }

    let response = response
        .error_for_status()
        .map_err(|e| ApiKeyError::Other(format!("request failed: {e}")))?;

    response
        .json::<CreateApiKeyResponse>()
        .map_err(|e| ApiKeyError::Other(format!("failed to parse response: {e}")))
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct CreateAgentTokenResponse {
    pub agent_token: String,
    pub agent_id: String,
    pub role: String,
}

pub fn create_agent_token(
    session_token: &str,
    agent_id: &str,
    role: &str,
) -> Result<CreateAgentTokenResponse, ApiKeyError> {
    let cert = Certificate::from_pem(SERVER_CERTIFICATE)
        .map_err(|e| ApiKeyError::Other(format!("invalid CA certificate: {e}")))?;

    let client = Client::builder()
        .https_only(true)
        .use_rustls_tls()
        .add_root_certificate(cert)
        .build()
        .map_err(|e| ApiKeyError::Other(format!("failed to build client: {e}")))?;

    let route = format!(
        "https://{}:{}/_user/agenttoken",
        SERVER_ADDRESS, SERVER_PORT
    );
    let response = client
        .post(route)
        .header("Authorization", format!("Bearer {session_token}"))
        .json(&serde_json::json!({ "agent_id": agent_id, "role": role }))
        .send()
        .map_err(|e| ApiKeyError::Other(format!("request failed: {e}")))?;

    if response.status() == reqwest::StatusCode::FORBIDDEN {
        return Err(ApiKeyError::Forbidden);
    }

    let response = response
        .error_for_status()
        .map_err(|e| ApiKeyError::Other(format!("request failed: {e}")))?;

    response
        .json::<CreateAgentTokenResponse>()
        .map_err(|e| ApiKeyError::Other(format!("failed to parse response: {e}")))
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct CreateEnrollmentTokenResponse {
    pub enrollment_token: String,
    pub role: String,
    pub max_uses: Option<u32>,
    pub expires_at: Option<i64>,
}

pub fn create_enrollment_token(
    session_token: &str,
    role: &str,
    max_uses: Option<u32>,
    expires_in_secs: Option<i64>,
) -> Result<CreateEnrollmentTokenResponse, ApiKeyError> {
    let cert = Certificate::from_pem(SERVER_CERTIFICATE)
        .map_err(|e| ApiKeyError::Other(format!("invalid CA certificate: {e}")))?;

    let client = Client::builder()
        .https_only(true)
        .use_rustls_tls()
        .add_root_certificate(cert)
        .build()
        .map_err(|e| ApiKeyError::Other(format!("failed to build client: {e}")))?;

    let route = format!(
        "https://{}:{}/_user/enrolltoken",
        SERVER_ADDRESS, SERVER_PORT
    );
    let response = client
        .post(route)
        .header("Authorization", format!("Bearer {session_token}"))
        .json(&serde_json::json!({ "role": role, "max_uses": max_uses, "expires_in_secs": expires_in_secs }))
        .send()
        .map_err(|e| ApiKeyError::Other(format!("request failed: {e}")))?;

    if response.status() == reqwest::StatusCode::FORBIDDEN {
        return Err(ApiKeyError::Forbidden);
    }

    let response = response
        .error_for_status()
        .map_err(|e| ApiKeyError::Other(format!("request failed: {e}")))?;

    response
        .json::<CreateEnrollmentTokenResponse>()
        .map_err(|e| ApiKeyError::Other(format!("failed to parse response: {e}")))
}

pub fn process_message(
    client: &mut WsClient,
) -> Result<UserActionResponse, Box<tungstenite::Error>> {
    let msg = match client.read() {
        Ok(v) => v,
        Err(e) => match e {
            tungstenite::Error::Io(e) => match e.kind() {
                std::io::ErrorKind::WouldBlock => return Ok(UserActionResponse::None),
                _ => return Err(Box::new(tungstenite::Error::Io(e))),
            },
            _ => return Err(Box::new(e)),
        },
    };
    let res: UserActionResponse = match msg {
        tungstenite::Message::Text(v) => serde_json::from_str(&v).unwrap_or_default(),
        tungstenite::Message::Binary(v) => serde_json::from_slice(&v).unwrap_or_default(),
        _ => return Ok(UserActionResponse::None),
    };
    Ok(res)
}

pub fn send_action(client: &mut WsClient, action: &UserAction) -> bool {
    client.send(user_action_to_message(action)).is_ok()
}

fn user_action_to_message(action: &UserAction) -> tungstenite::Message {
    tungstenite::Message::Binary(serde_json::to_vec(action).unwrap())
}

fn rest_client() -> Result<Client, String> {
    let cert = Certificate::from_pem(SERVER_CERTIFICATE)
        .map_err(|e| format!("invalid CA certificate: {e}"))?;
    Client::builder()
        .https_only(true)
        .use_rustls_tls()
        .add_root_certificate(cert)
        .build()
        .map_err(|e| format!("failed to build client: {e}"))
}

/// Archived runs (evidence bundles), as the server lists them.
pub fn list_archive(session_token: &str) -> Result<Vec<serde_json::Value>, String> {
    let route = format!("https://{}:{}/_user/archive", SERVER_ADDRESS, SERVER_PORT);
    let response = rest_client()?
        .get(route)
        .bearer_auth(session_token)
        .send()
        .map_err(|e| format!("archive request failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("archive request failed: {e}"))?;
    response
        .json()
        .map_err(|e| format!("failed to parse archive listing: {e}"))
}

/// The run's evidence bundle as a gzipped tar.
pub fn export_run(session_token: &str, run_id: &str) -> Result<Vec<u8>, String> {
    let route = format!(
        "https://{}:{}/_user/runs/{}/export",
        SERVER_ADDRESS,
        SERVER_PORT,
        // The id is a path segment: encode anything that is not unreserved.
        run_id
            .bytes()
            .map(
                |b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            )
            .collect::<String>()
    );
    let response = rest_client()?
        .get(route)
        .bearer_auth(session_token)
        .send()
        .map_err(|e| format!("export request failed: {e}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(format!(
            "run '{run_id}' has no evidence bundle (it may still be running, or the id is wrong; see `archive`)"
        ));
    }
    response
        .error_for_status()
        .map_err(|e| format!("export request failed: {e}"))?
        .bytes()
        .map(|b| b.to_vec())
        .map_err(|e| format!("export download failed: {e}"))
}

fn path_segment(id: &str) -> String {
    id.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The live summary of a run; `None` when the server no longer (or not yet) has it.
pub fn get_run_summary(
    session_token: &str,
    run_id: &str,
) -> Result<Option<moxidize_core::api::run::RunSummary>, String> {
    let route = format!(
        "https://{}:{}/_user/runs/{}",
        SERVER_ADDRESS,
        SERVER_PORT,
        path_segment(run_id)
    );
    let response = rest_client()?
        .get(route)
        .bearer_auth(session_token)
        .timeout(Duration::from_secs(15))
        .send()
        .map_err(|e| format!("run request failed: {e}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    response
        .error_for_status()
        .map_err(|e| format!("run request failed: {e}"))?
        .json()
        .map(Some)
        .map_err(|e| format!("failed to parse run summary: {e}"))
}

/// The run's `junit.xml`; `None` while the run is not archived yet.
pub fn get_run_junit(session_token: &str, run_id: &str) -> Result<Option<String>, String> {
    let route = format!(
        "https://{}:{}/_user/runs/{}/junit",
        SERVER_ADDRESS,
        SERVER_PORT,
        path_segment(run_id)
    );
    let response = rest_client()?
        .get(route)
        .bearer_auth(session_token)
        .timeout(Duration::from_secs(30))
        .send()
        .map_err(|e| format!("junit request failed: {e}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    response
        .error_for_status()
        .map_err(|e| format!("junit request failed: {e}"))?
        .text()
        .map(Some)
        .map_err(|e| format!("junit download failed: {e}"))
}
