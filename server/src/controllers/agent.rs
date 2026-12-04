use actix_web::{
    web::{self, Data, Path},
    HttpRequest, HttpResponse, Responder,
};
use actix_web_actors::ws;
use moxidize_core::api::agent::{
    AgentCapabilities, AgentRole, ConnectAgent, VmTemplate, PROTOCOL_VERSION,
};
use moxidize_core::api::auth::{AuthError, PrincipalRole, Token, TokenMetadata, TokenType};

use crate::{actors, state::ServerState};

/// Largest file an agent may upload (an installer a build produced, for example). The
/// body is held in memory while it is stored, so this is also the memory cost of one upload.
const MAX_UPLOAD_BYTES: usize = 512 * 1024 * 1024;

pub fn agent_config(cfg: &mut web::ServiceConfig) {
    cfg.service(web::resource("/_agent/connect").route(web::get().to(connect_agent)))
        .service(web::resource("/_agent/enroll").route(web::post().to(enroll_agent)))
        .service(
            web::resource("/_agent/file/{filename}")
                .route(web::get().to(download_file))
                .route(web::post().to(upload_file))
                .app_data(web::PayloadConfig::new(MAX_UPLOAD_BYTES)),
        );
}

async fn connect_agent(
    req: HttpRequest,
    stream: web::Payload,
    state: Data<ServerState>,
) -> impl Responder {
    let ip = req
        .peer_addr()
        .map(|v| v.ip().to_string())
        .unwrap_or_default();

    // Validate agent token
    match validate_agent_token(&req, state.as_ref()).await {
        Err(e) => {
            log::warn!("Agent authentication failed: {:?}", e);
            return HttpResponse::Forbidden().finish();
        }
        Ok(_) => {}
    }

    // Check protocol version; warn rather than reject so rolling upgrades work.
    let agent_proto = req
        .headers()
        .get("Moxidize-Protocol-Version")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u8>().ok());
    match agent_proto {
        None => log::warn!("Agent connected without Moxidize-Protocol-Version header (expected {PROTOCOL_VERSION})"),
        Some(v) if v != PROTOCOL_VERSION => log::warn!("Agent protocol version mismatch: agent={v}, server={PROTOCOL_VERSION}"),
        _ => {}
    }

    let info = match agent_info(&req) {
        Some(v) => v,
        None => return HttpResponse::Forbidden().finish(),
    };
    log::info!(
        "Agent {} on {} connected with ip {ip}",
        info.id,
        info.hostname
    );
    ws::start(
        actors::agent::AgentConnection::new(info, state.as_ref().clone()),
        &req,
        stream,
    )
    .unwrap_or_else(|_| HttpResponse::InternalServerError().finish())
}

/// Checks the bearer token and that it belongs to the agent named in `Agent-Id`
/// (prevents ID substitution). Returns the agent id and the role the token grants.
async fn authenticate_agent(
    req: &HttpRequest,
    state: &ServerState,
) -> Result<(String, PrincipalRole), AuthError> {
    let auth_header = req
        .headers()
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or(AuthError::TokenNotFound)?;
    let token_str = auth_header
        .strip_prefix("Bearer ")
        .ok_or_else(|| AuthError::InvalidFormat("Expected 'Bearer {token}'".to_string()))?;

    let metadata = state.token_store.validate_token(token_str).await?;

    let agent_id_header = req
        .headers()
        .get("Agent-Id")
        .and_then(|v| v.to_str().ok())
        .ok_or(AuthError::TokenNotFound)?;
    let token_agent_id = metadata.agent_id.ok_or(AuthError::PermissionDenied {
        reason: "Agent token has no agent_id".to_string(),
    })?;
    if token_agent_id != agent_id_header {
        return Err(AuthError::PermissionDenied {
            reason: format!(
                "Agent-Id mismatch: token has {}, header has {}",
                token_agent_id, agent_id_header
            ),
        });
    }
    Ok((token_agent_id, metadata.role))
}

/// For the WebSocket connection: the token and `Agent-Id` must match, and so must the
/// role the agent announces (prevents role privilege escalation). Returns the agent id.
async fn validate_agent_token(req: &HttpRequest, state: &ServerState) -> Result<String, AuthError> {
    let (agent_id, role) = authenticate_agent(req, state).await?;
    let role_header = req
        .headers()
        .get("Agent-Role")
        .and_then(|v| v.to_str().ok())
        .map(AgentRole::from)
        .unwrap_or_default();

    // Admin tokens may connect as any role; all others must match exactly
    let token_agent_role = match role {
        PrincipalRole::Admin => return Ok(agent_id),
        PrincipalRole::Tester => AgentRole::RunExecutor,
        PrincipalRole::VmSpawner => AgentRole::VmSpawner,
        PrincipalRole::VersionDetector => AgentRole::VersionDetector,
        PrincipalRole::Builder => AgentRole::Builder,
    };
    if token_agent_role != role_header {
        return Err(AuthError::PermissionDenied {
            reason: format!(
                "Agent role mismatch: token has {:?}, header has {:?}",
                token_agent_role, role_header
            ),
        });
    }
    Ok(agent_id)
}

/// Self-enrollment endpoint: an agent presents a shared enrollment token
/// (compiled into the agent binary) plus its identity headers, and receives
/// back a brand-new unique Agent token bound to its own agent_id.
async fn enroll_agent(req: HttpRequest, state: Data<ServerState>) -> impl Responder {
    let auth_header = match req
        .headers()
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
    {
        Some(v) => v,
        None => return HttpResponse::Unauthorized().finish(),
    };
    let token_str = match auth_header.strip_prefix("Bearer ") {
        Some(v) => v,
        None => {
            return HttpResponse::BadRequest()
                .json(serde_json::json!({ "error": "Expected 'Bearer {token}'" }))
        }
    };

    let info = match agent_info(&req) {
        Some(v) => v,
        None => {
            return HttpResponse::BadRequest()
                .json(serde_json::json!({ "error": "missing agent identity headers" }))
        }
    };

    let enrollment = match state.token_store.consume_enrollment_token(token_str).await {
        Ok(v) => v,
        Err(AuthError::TokenNotFound) => return HttpResponse::Unauthorized().finish(),
        Err(AuthError::TokenExpired) => {
            return HttpResponse::Gone()
                .json(serde_json::json!({ "error": "enrollment token expired" }))
        }
        Err(AuthError::EnrollmentExhausted) => {
            return HttpResponse::Gone()
                .json(serde_json::json!({ "error": "enrollment token has no remaining uses" }))
        }
        Err(e) => {
            log::warn!("enroll_agent: enrollment token validation failed: {}", e);
            return HttpResponse::Forbidden().finish();
        }
    };

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    let key_str = format!(
        "Agent::{}::{}",
        crate::services::auth::random_secret(),
        info.id.replace(' ', "_")
    );
    let token = Token::Agent(key_str.clone());
    let metadata = TokenMetadata {
        token_type: TokenType::Agent,
        agent_id: Some(info.id.clone()),
        user_id: None,
        role: enrollment.role,
        created_at: now,
        expires_at: None,
        remaining_uses: None,
    };

    if let Err(e) = state.token_store.add_token(token, metadata).await {
        log::error!("enroll_agent: failed to mint agent token: {}", e);
        return HttpResponse::InternalServerError()
            .json(serde_json::json!({ "error": "failed to mint agent token" }));
    }
    state.token_store.save().await;

    log::info!("Agent {} self-enrolled via enrollment token", info.id);

    let role_str: &str = enrollment.role.into();
    HttpResponse::Ok()
        .json(serde_json::json!({ "agent_token": key_str, "agent_id": info.id, "role": role_str }))
}

async fn download_file(
    request: HttpRequest,
    filename: Path<String>,
    state: Data<ServerState>,
) -> impl Responder {
    // Agents send no role on file requests; the token and its agent id are the check.
    if let Err(e) = authenticate_agent(&request, state.as_ref()).await {
        log::warn!("File download authentication failed: {:?}", e);
        return HttpResponse::Forbidden().finish();
    }
    if !crate::paths::is_plain_file_name(&filename) {
        log::warn!("Rejected download of {:?}: not a plain file name", filename);
        return HttpResponse::BadRequest().finish();
    }

    log::info!("Downloading file: {}", filename);
    // Curated files first, then what agents uploaded (a build's output, for example).
    let Some(file_path) = crate::paths::get().locate_download(&filename) else {
        return HttpResponse::NotFound().finish();
    };
    match actix_files::NamedFile::open_async(file_path).await {
        Ok(file) => file.into_response(&request),
        Err(_) => HttpResponse::NotFound().finish(),
    }
}

async fn upload_file(
    request: HttpRequest,
    filename: Path<String>,
    body: web::Bytes,
    state: Data<ServerState>,
) -> impl Responder {
    use crate::paths::UploadError;
    let agent_id = match authenticate_agent(&request, state.as_ref()).await {
        Ok((id, _)) => id,
        Err(e) => {
            log::warn!("File upload authentication failed: {:?}", e);
            return HttpResponse::Forbidden().finish();
        }
    };
    let run = state
        .services
        .run_for_agent(&agent_id)
        .unwrap_or_else(|| "unassigned".to_string());
    match crate::paths::get().store_upload(&run, &filename, &body) {
        Ok(_) => {}
        Err(UploadError::BadName) => {
            log::warn!("Rejected upload of {:?}: not a plain file name", filename);
            return HttpResponse::BadRequest().finish();
        }
        Err(UploadError::Curated) => {
            log::warn!(
                "Agent {} tried to overwrite the curated file '{}'",
                agent_id,
                filename
            );
            return HttpResponse::Conflict().json(serde_json::json!({
                "error": "a file with this name is managed on the server and cannot be overwritten"
            }));
        }
        Err(UploadError::Io(e)) => {
            log::error!("Cannot save uploaded file {}: {}", filename, e);
            return HttpResponse::InternalServerError().finish();
        }
    }
    let url = format!("/_agent/file/{}", filename);
    state.services.record_artifact(filename.as_str(), &url);
    log::info!(
        "Stored artifact '{}' ({} bytes) for run {}",
        filename,
        body.len(),
        run
    );
    HttpResponse::Ok().finish()
}

fn agent_info(req: &HttpRequest) -> Option<ConnectAgent> {
    let agent_id = req.headers().get("Agent-Id")?.to_str().ok()?;
    let agent_host = req.headers().get("Agent-Host")?.to_str().ok()?;
    let arch = req.headers().get("Agent-Arch")?.to_str().ok()?;
    let os = req.headers().get("Agent-Os")?.to_str().ok()?;
    let os_version = req
        .headers()
        .get("Agent-Os-Version")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let tags = req
        .headers()
        .get("Agent-Tags")
        .and_then(|v| v.to_str().ok())
        .map(|value| {
            value
                .split(',')
                .map(|tag| tag.trim().to_string())
                .filter(|tag| !tag.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let role = req
        .headers()
        .get("Agent-Role")
        .and_then(|v| v.to_str().ok())
        .map(AgentRole::from)
        .unwrap_or_default();
    let vm_templates = req
        .headers()
        .get("Agent-Vm-Templates")
        .and_then(|v| v.to_str().ok())
        .map(parse_vm_templates)
        .unwrap_or_default();
    Some(ConnectAgent {
        id: agent_id.to_string(),
        hostname: agent_host.to_string(),
        arch: arch.into(),
        os: os.into(),
        os_version: os_version.to_string(),
        ip: req
            .connection_info()
            .peer_addr()
            .unwrap_or_default()
            .to_string(),
        tags,
        role,
        capabilities: AgentCapabilities {
            vm_templates,
            ..Default::default()
        },
    })
}

fn parse_vm_templates(data: &str) -> Vec<VmTemplate> {
    // Format: "template-id:Windows;template-id-2:Linux"
    data.split(';')
        .filter_map(|entry| {
            let mut parts = entry.split(':');
            let id = parts.next()?.trim();
            let os = parts.next()?.trim();
            if id.is_empty() || os.is_empty() {
                return None;
            }
            Some(VmTemplate {
                id: id.to_string(),
                os: os.into(),
                tags: Vec::new(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        actors::logs::LogServer,
        controllers::proxy_test::MockServerServices,
        services::{
            auth::{InMemoryTokenStore, TokenStore},
            credentials::CredentialStore,
        },
        state::{ProxyRuntime, ServerState},
    };
    use actix::Actor;
    use actix_web::{test, App};
    use moxidize_core::api::auth::PrincipalRole;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, RwLock};

    fn state_with(store: Arc<InMemoryTokenStore>) -> ServerState {
        ServerState {
            log_server: LogServer::new().start(),
            services: Arc::new(MockServerServices::new()),
            scenarios: Arc::new(RwLock::new(vec![])),
            token_store: store,
            credentials: Arc::new(RwLock::new(CredentialStore::new())),
            agent_registry: Arc::new(Mutex::new(BTreeMap::new())),
            log_dir: Arc::new(PathBuf::from(".")),
            admin_users: Vec::new(),
            proxy: ProxyRuntime::build(Default::default()).unwrap(),
            evidence: None,
        }
    }

    fn meta(token_type: TokenType, agent: Option<&str>, role: PrincipalRole) -> TokenMetadata {
        TokenMetadata {
            token_type,
            agent_id: agent.map(str::to_string),
            user_id: None,
            role,
            created_at: 0,
            expires_at: None,
            remaining_uses: None,
        }
    }

    async fn store_with_agent_token(role: PrincipalRole) -> Arc<InMemoryTokenStore> {
        let store = Arc::new(InMemoryTokenStore::new());
        store
            .add_token(
                Token::Agent("Agent::t".into()),
                meta(TokenType::Agent, Some("agent-1"), role),
            )
            .await
            .unwrap();
        store
    }

    #[actix_web::test]
    async fn should_allow_builder_token_to_download_file() {
        let state = state_with(store_with_agent_token(PrincipalRole::Builder).await);
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(state))
                .configure(agent_config),
        )
        .await;
        // The agent's download request carries no Agent-Role header.
        let req = test::TestRequest::get()
            .uri("/_agent/file/no-such-file.bin")
            .insert_header(("Authorization", "Bearer Agent::t"))
            .insert_header(("Agent-Id", "agent-1"))
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(resp.status().as_u16(), 404, "authenticated, file missing");
    }

    #[actix_web::test]
    async fn should_reject_file_download_with_another_agents_id() {
        let state = state_with(store_with_agent_token(PrincipalRole::Builder).await);
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(state))
                .configure(agent_config),
        )
        .await;
        let req = test::TestRequest::get()
            .uri("/_agent/file/no-such-file.bin")
            .insert_header(("Authorization", "Bearer Agent::t"))
            .insert_header(("Agent-Id", "agent-2"))
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(resp.status().as_u16(), 403);
    }

    #[actix_web::test]
    async fn should_still_refuse_websocket_connect_with_a_mismatched_role() {
        let state = state_with(store_with_agent_token(PrincipalRole::Builder).await);
        let req = test::TestRequest::get()
            .insert_header(("Authorization", "Bearer Agent::t"))
            .insert_header(("Agent-Id", "agent-1"))
            .insert_header(("Agent-Role", "RunExecutor"))
            .to_http_request();
        assert!(validate_agent_token(&req, &state).await.is_err());
        let req = test::TestRequest::get()
            .insert_header(("Authorization", "Bearer Agent::t"))
            .insert_header(("Agent-Id", "agent-1"))
            .insert_header(("Agent-Role", "Builder"))
            .to_http_request();
        assert!(validate_agent_token(&req, &state).await.is_ok());
    }

    #[actix_web::test]
    async fn should_accept_an_upload_larger_than_the_default_body_limit() {
        let state = state_with(store_with_agent_token(PrincipalRole::Builder).await);
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(state))
                .configure(agent_config),
        )
        .await;
        let name = format!("upload-limit-test-{}.bin", std::process::id());
        let req = test::TestRequest::post()
            .uri(&format!("/_agent/file/{name}"))
            .insert_header(("Authorization", "Bearer Agent::t"))
            .insert_header(("Agent-Id", "agent-1"))
            .set_payload(vec![7u8; 600 * 1024])
            .to_request();
        let resp = test::call_service(&app, req).await;
        let _ = std::fs::remove_dir_all(crate::paths::get().uploads_dir.join("unassigned"));
        assert_eq!(resp.status().as_u16(), 200);
    }

    #[actix_web::test]
    async fn should_not_use_an_enrollment_token_when_identity_headers_are_missing() {
        let store = Arc::new(InMemoryTokenStore::new());
        let mut enrollment = meta(TokenType::Enrollment, None, PrincipalRole::Tester);
        enrollment.remaining_uses = Some(1);
        store
            .add_token(Token::Enrollment("Enroll::e".into()), enrollment)
            .await
            .unwrap();
        let state = state_with(store.clone());
        let app = test::init_service(
            App::new()
                .app_data(web::Data::new(state))
                .configure(agent_config),
        )
        .await;
        let req = test::TestRequest::post()
            .uri("/_agent/enroll")
            .insert_header(("Authorization", "Bearer Enroll::e"))
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(resp.status().as_u16(), 400);
        assert_eq!(
            store
                .get_metadata("Enroll::e")
                .await
                .unwrap()
                .remaining_uses,
            Some(1),
            "a request that cannot enroll must not burn a use"
        );
    }
}
