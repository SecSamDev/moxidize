use std::{net::TcpStream, sync::Arc, time::Duration};

use moxidize_core::api::user_actions::{UserAction, UserActionResponse};
use reqwest::blocking::Client;
use reqwest::Certificate;
use rustls::{ClientConfig, RootCertStore};
use tungstenite::{stream::MaybeTlsStream, WebSocket};
use serde::Deserialize;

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
        .header("Sec-WebSocket-Key", tungstenite::handshake::client::generate_key())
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

pub fn process_message(client: &mut WsClient) -> Result<UserActionResponse, Box<tungstenite::Error>> {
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
