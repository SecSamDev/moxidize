use std::time::{SystemTime, UNIX_EPOCH};

use actix_web::{
    web::{self, Data, Json},
    HttpRequest, HttpResponse, Responder,
};
use actix_web_actors::ws;
use moxidize_core::api::auth::{AuthError, PrincipalRole, Token, TokenMetadata, TokenType};
use serde::{Deserialize, Serialize};

use crate::{actors::user::UserConnection, state::ServerState};

pub fn user_config(cfg: &mut web::ServiceConfig) {
    cfg.service(web::resource("/_user/connect").route(web::get().to(connect_user)));
    cfg.service(web::resource("/_user/auth").route(web::post().to(authenticate_user)));
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    username: String,
    password: String,
}

#[derive(Debug, Serialize)]
pub struct AuthResponse {
    token: String,
    expires_in: i64,
    user_id: String,
}

async fn connect_user(req: HttpRequest, stream: web::Payload, state: Data<ServerState>) -> impl Responder {
    let user_id = match validate_user_session(&req, state.as_ref()).await {
        Ok(v) => v,
        Err(e) => {
            log::warn!("User websocket auth failed: {}", e);
            return HttpResponse::Forbidden().finish();
        }
    };

    log::info!("User websocket connected user_id={}", user_id);
    ws::start(
        UserConnection::new(user_id, state.as_ref().clone(), state.log_server.clone()),
        &req,
        stream,
    )
}

async fn authenticate_user(req: Json<LoginRequest>, state: Data<ServerState>) -> impl Responder {
    let credentials = state.credentials.read().unwrap();
    if let Err(e) = credentials.verify_credentials(&req.username, &req.password) {
        log::warn!("Failed login attempt for user {}: {}", req.username, e);
        return HttpResponse::Unauthorized().json(serde_json::json!({
            "error": "invalid credentials"
        }));
    }
    drop(credentials);

    let random_part = format!(
        "{:x}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let token_string = format!("Session::{}", random_part);
    let token = Token::Session(token_string.clone());

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let expires_in = 24 * 60 * 60;

    let metadata = TokenMetadata {
        token_type: TokenType::Session,
        agent_id: None,
        user_id: Some(req.username.clone()),
        role: PrincipalRole::Tester,
        created_at: now,
        expires_at: Some(now + expires_in),
    };

    if let Err(e) = state.token_store.add_token(token, metadata).await {
        log::error!("Failed to create user session token: {}", e);
        return HttpResponse::InternalServerError().json(serde_json::json!({
            "error": "failed to create session"
        }));
    }

    HttpResponse::Ok().json(AuthResponse {
        token: token_string,
        expires_in,
        user_id: req.username.clone(),
    })
}

async fn validate_user_session(req: &HttpRequest, state: &ServerState) -> Result<String, AuthError> {
    let auth_header = req
        .headers()
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or(AuthError::TokenNotFound)?;

    let token_str = auth_header
        .strip_prefix("Bearer ")
        .ok_or_else(|| AuthError::InvalidFormat("expected Bearer token".to_string()))?;

    let metadata = state.token_store.validate_token(token_str).await?;
    if metadata.token_type != TokenType::Session {
        return Err(AuthError::PermissionDenied {
            reason: "token is not a session token".to_string(),
        });
    }

    metadata.user_id.ok_or(AuthError::PermissionDenied {
        reason: "session token missing user_id".to_string(),
    })
}
