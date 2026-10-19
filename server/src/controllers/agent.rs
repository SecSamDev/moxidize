use actix_web::{
    web::{self, Data, Path},
    HttpRequest, HttpResponse, Responder,
};
use actix_web_actors::ws;
use moxidize_core::api::agent::{
    AgentCapabilities, AgentRole, ConnectAgent, VmTemplate, PROTOCOL_VERSION,
};
use moxidize_core::api::auth::{AuthError, Token, TokenMetadata, TokenType};

use crate::{actors, state::ServerState};

pub fn agent_config(cfg: &mut web::ServiceConfig) {
    cfg.service(web::resource("/_agent/connect").route(web::get().to(connect_agent)))
        .service(web::resource("/_agent/enroll").route(web::post().to(enroll_agent)))
        .service(
            web::resource("/_agent/file/{filename}")
                .route(web::get().to(download_file))
                .route(web::post().to(upload_file)),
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
    let id = info.id.clone();
    state.services.register_new_agent(info);
    ws::start(
        actors::agent::AgentConnection::new(id, state.as_ref().clone()),
        &req,
        stream,
    )
    .unwrap_or_else(|_| HttpResponse::InternalServerError().finish())
}

/// Validate the agent's authentication token
/// Validates the agent's token and identity headers; returns the agent id.
async fn validate_agent_token(req: &HttpRequest, state: &ServerState) -> Result<String, AuthError> {
    // Extract Authorization header
    let auth_header = req
        .headers()
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or(AuthError::TokenNotFound)?;

    // Parse "Bearer {token}"
    let token_str = if auth_header.starts_with("Bearer ") {
        &auth_header[7..]
    } else {
        return Err(AuthError::InvalidFormat(
            "Expected 'Bearer {token}'".to_string(),
        ));
    };

    // Validate token against store
    let metadata = state.token_store.validate_token(token_str).await?;

    // Verify agent_id matches (prevent ID substitution attack)
    let agent_id_header = req
        .headers()
        .get("Agent-Id")
        .and_then(|v| v.to_str().ok())
        .ok_or(AuthError::TokenNotFound)?;

    let token_agent_id = metadata
        .agent_id
        .as_ref()
        .ok_or(AuthError::PermissionDenied {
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

    // Verify role matches (prevent role privilege escalation)
    let role_header = req
        .headers()
        .get("Agent-Role")
        .and_then(|v| v.to_str().ok())
        .map(AgentRole::from)
        .unwrap_or_default();

    // Admin tokens may connect as any role; all others must match exactly
    if metadata.role != moxidize_core::api::auth::PrincipalRole::Admin {
        let token_agent_role: AgentRole = match metadata.role {
            moxidize_core::api::auth::PrincipalRole::Tester => AgentRole::RunExecutor,
            moxidize_core::api::auth::PrincipalRole::VmSpawner => AgentRole::VmSpawner,
            moxidize_core::api::auth::PrincipalRole::VersionDetector => AgentRole::VersionDetector,
            moxidize_core::api::auth::PrincipalRole::Builder => AgentRole::Builder,
            moxidize_core::api::auth::PrincipalRole::Admin => unreachable!(),
        };
        if token_agent_role != role_header {
            return Err(AuthError::PermissionDenied {
                reason: format!(
                    "Agent role mismatch: token has {:?}, header has {:?}",
                    token_agent_role, role_header
                ),
            });
        }
    }

    Ok(token_agent_id.clone())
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

    let info = match agent_info(&req) {
        Some(v) => v,
        None => {
            return HttpResponse::BadRequest()
                .json(serde_json::json!({ "error": "missing agent identity headers" }))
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
    // Validate agent token for file download
    if let Err(e) = validate_agent_token(&request, state.as_ref()).await {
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
    let agent_id = match validate_agent_token(&request, state.as_ref()).await {
        Ok(id) => id,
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
