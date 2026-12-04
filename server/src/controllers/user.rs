use std::time::{SystemTime, UNIX_EPOCH};

use actix_web::{
    web::{self, Data, Json},
    HttpRequest, HttpResponse, Responder,
};
use actix_web_actors::ws;
use moxidize_core::api::auth::{AuthError, PrincipalRole, Token, TokenMetadata, TokenType};
use serde::{Deserialize, Serialize};

use moxidize_core::api::user_actions::QuickRunConfig;

use crate::{actors::user::UserConnection, state::ServerState};

pub fn user_config(cfg: &mut web::ServiceConfig) {
    cfg.service(web::resource("/_health").route(web::get().to(health_check)));
    cfg.service(web::resource("/_user/connect").route(web::get().to(connect_user)));
    cfg.service(web::resource("/_user/auth").route(web::post().to(authenticate_user)));
    cfg.service(web::resource("/_user/run").route(web::post().to(quick_run)));
    cfg.service(web::resource("/_user/reload").route(web::post().to(reload_scenarios)));
    cfg.service(web::resource("/_user/apikey").route(web::post().to(create_api_key)));
    cfg.service(web::resource("/_user/agenttoken").route(web::post().to(create_agent_token)));
    cfg.service(web::resource("/_user/enrolltoken").route(web::post().to(create_enrollment_token)));
    // REST query API
    cfg.service(web::resource("/_user/runs").route(web::get().to(list_runs)));
    cfg.service(web::resource("/_user/runs/{run_id}").route(web::get().to(get_run)));
    cfg.service(web::resource("/_user/runs/{run_id}/tasks").route(web::get().to(get_run_tasks)));
    cfg.service(web::resource("/_user/runs/{run_id}/stop").route(web::post().to(stop_run)));
    cfg.service(web::resource("/_user/profiles").route(web::get().to(list_profiles)));
    cfg.service(web::resource("/_user/archive").route(web::get().to(list_archive)));
    cfg.service(web::resource("/_user/runs/{run_id}/export").route(web::get().to(export_run)));
    cfg.service(web::resource("/_user/runs/{run_id}/junit").route(web::get().to(run_junit)));
    cfg.service(web::resource("/_user/agents").route(web::get().to(list_agents)));
}

async fn health_check() -> impl Responder {
    HttpResponse::Ok().json(serde_json::json!({ "status": "ok" }))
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

async fn connect_user(
    req: HttpRequest,
    stream: web::Payload,
    state: Data<ServerState>,
) -> impl Responder {
    let (user_id, role) = match validate_user_session(&req, state.as_ref()).await {
        Ok(v) => v,
        Err(e) => {
            log::warn!("User websocket auth failed: {}", e);
            return HttpResponse::Forbidden().finish();
        }
    };

    log::info!("User websocket connected user_id={}", user_id);
    ws::start(
        UserConnection::new(
            user_id,
            role,
            state.as_ref().clone(),
            state.log_server.clone(),
        ),
        &req,
        stream,
    )
    .unwrap_or_else(|_| HttpResponse::InternalServerError().finish())
}

#[tracing::instrument(skip_all, fields(username = %req.username))]
async fn authenticate_user(req: Json<LoginRequest>, state: Data<ServerState>) -> impl Responder {
    let verify = state
        .credentials
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .verifier(&req.username, &req.password);
    // bcrypt takes a few hundred milliseconds; keep it off the async worker.
    let verified = match web::block(verify).await {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    if let Err(e) = verified {
        log::warn!("Failed login attempt for user {}: {}", req.username, e);
        return HttpResponse::Unauthorized().json(serde_json::json!({
            "error": "invalid credentials"
        }));
    }

    let token_string = format!("Session::{}", crate::services::auth::random_secret());
    let token = Token::Session(token_string.clone());

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let expires_in = 24 * 60 * 60;

    let role = if state.is_admin_user(&req.username) {
        PrincipalRole::Admin
    } else {
        PrincipalRole::Tester
    };
    let metadata = TokenMetadata {
        token_type: TokenType::Session,
        agent_id: None,
        user_id: Some(req.username.clone()),
        role,
        created_at: now,
        expires_at: Some(now + expires_in),
        remaining_uses: None,
    };

    if let Err(e) = state.token_store.add_token(token, metadata).await {
        log::error!("Failed to create user session token: {}", e);
        return HttpResponse::InternalServerError().json(serde_json::json!({
            "error": "failed to create session"
        }));
    }
    state.token_store.save().await;

    HttpResponse::Ok().json(AuthResponse {
        token: token_string,
        expires_in,
        user_id: req.username.clone(),
    })
}

async fn reload_scenarios(req: HttpRequest, state: Data<ServerState>) -> impl Responder {
    if let Err(e) = validate_user_token_role(&req, state.as_ref(), PrincipalRole::Admin).await {
        log::warn!("reload_scenarios auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }
    match state.services.reload_file_scenarios() {
        Ok(outcome) => HttpResponse::Ok().json(outcome),
        Err(e) => {
            HttpResponse::InternalServerError().json(serde_json::json!({ "error": e.to_string() }))
        }
    }
}

#[tracing::instrument(skip_all, fields(scenario_id = ?body.scenario_id))]
async fn quick_run(
    req: HttpRequest,
    body: Json<QuickRunConfig>,
    state: Data<ServerState>,
) -> impl Responder {
    let user = match validate_user_token(&req, state.as_ref()).await {
        Ok(user) => user,
        Err(e) => {
            log::warn!("quick_run auth failed: {}", e);
            return HttpResponse::Forbidden().finish();
        }
    };
    match state.services.quick_run(body.into_inner()) {
        Ok(run_id) => {
            state.services.set_run_owner(&run_id, &user);
            push_to_idle_agents(state.as_ref());
            HttpResponse::Ok().json(serde_json::json!({ "run_id": run_id }))
        }
        Err(e) => HttpResponse::BadRequest().json(serde_json::json!({ "error": e.to_string() })),
    }
}

#[derive(Debug, Deserialize)]
struct ListRunsQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

/// Archived runs (evidence bundles), newest first. Unlike `/_user/runs` these outlive
/// the in-memory run.
async fn list_profiles(req: HttpRequest, state: Data<ServerState>) -> impl Responder {
    if let Err(e) = validate_user_token(&req, state.as_ref()).await {
        log::warn!("list_profiles auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }
    HttpResponse::Ok().json(state.services.list_profiles())
}

async fn list_archive(req: HttpRequest, state: Data<ServerState>) -> impl Responder {
    if let Err(e) = validate_user_token(&req, state.as_ref()).await {
        log::warn!("list_archive auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }
    match &state.evidence {
        Some(store) => HttpResponse::Ok().json(store.list()),
        None => HttpResponse::NotFound()
            .json(serde_json::json!({"error": "evidence archive is disabled"})),
    }
}

/// The run's evidence bundle as a gzipped tar.
async fn export_run(
    req: HttpRequest,
    run_id: web::Path<String>,
    state: Data<ServerState>,
) -> impl Responder {
    if let Err(e) = validate_user_token(&req, state.as_ref()).await {
        log::warn!("export_run auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }
    let Some(store) = state.evidence.clone() else {
        return HttpResponse::NotFound()
            .json(serde_json::json!({"error": "evidence archive is disabled"}));
    };
    let id = run_id.into_inner();
    let name = crate::services::evidence::safe_component(&id);
    let result = web::block(move || store.export_tar_gz(&id)).await;
    match result {
        Ok(Ok(bytes)) => HttpResponse::Ok()
            .content_type("application/gzip")
            .insert_header((
                "content-disposition",
                format!("attachment; filename=\"{name}.tar.gz\""),
            ))
            .body(bytes),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            HttpResponse::NotFound().json(serde_json::json!({"error": "run is not archived (yet)"}))
        }
        Ok(Err(e)) => {
            log::error!("export of {name} failed: {e}");
            HttpResponse::InternalServerError().finish()
        }
        Err(e) => {
            log::error!("export of {name} failed: {e}");
            HttpResponse::InternalServerError().finish()
        }
    }
}

async fn list_runs(
    req: HttpRequest,
    query: web::Query<ListRunsQuery>,
    state: Data<ServerState>,
) -> impl Responder {
    if let Err(e) = validate_user_token(&req, state.as_ref()).await {
        log::warn!("list_runs auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }
    let run_ids = state.services.list_runs();
    let total = run_ids.len();
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit;
    let summaries: Vec<_> = run_ids
        .iter()
        .skip(offset)
        .take(limit.unwrap_or(usize::MAX))
        .filter_map(|id| state.services.get_run_summary(id))
        .collect();
    HttpResponse::Ok().json(serde_json::json!({
        "total": total,
        "offset": offset,
        "limit": limit,
        "items": summaries,
    }))
}

/// The run's `junit.xml` from its evidence bundle; 404 until the run is archived.
async fn run_junit(
    req: HttpRequest,
    run_id: web::Path<String>,
    state: Data<ServerState>,
) -> impl Responder {
    if let Err(e) = validate_user_token(&req, state.as_ref()).await {
        log::warn!("run_junit auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }
    let Some(store) = state.evidence.clone() else {
        return HttpResponse::NotFound()
            .json(serde_json::json!({"error": "evidence archive is disabled"}));
    };
    let id = run_id.into_inner();
    match web::block(move || store.read_bundle_file(&id, "junit.xml")).await {
        Ok(Some(bytes)) => HttpResponse::Ok()
            .content_type("application/xml")
            .body(bytes),
        Ok(None) => {
            HttpResponse::NotFound().json(serde_json::json!({"error": "run is not archived (yet)"}))
        }
        Err(e) => {
            log::error!("junit read failed: {e}");
            HttpResponse::InternalServerError().finish()
        }
    }
}
async fn get_run(
    req: HttpRequest,
    run_id: web::Path<String>,
    state: Data<ServerState>,
) -> impl Responder {
    if let Err(e) = validate_user_token(&req, state.as_ref()).await {
        log::warn!("get_run auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }
    match state.services.get_run_summary(&run_id) {
        Some(summary) => HttpResponse::Ok().json(summary),
        None => HttpResponse::NotFound().json(serde_json::json!({ "error": "run not found" })),
    }
}

async fn get_run_tasks(
    req: HttpRequest,
    run_id: web::Path<String>,
    state: Data<ServerState>,
) -> impl Responder {
    if let Err(e) = validate_user_token(&req, state.as_ref()).await {
        log::warn!("get_run_tasks auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }
    match state.services.get_run_tasks(&run_id) {
        Some(tasks) => HttpResponse::Ok().json(tasks),
        None => HttpResponse::NotFound().json(serde_json::json!({ "error": "run not found" })),
    }
}

async fn stop_run(
    req: HttpRequest,
    run_id: web::Path<String>,
    state: Data<ServerState>,
) -> impl Responder {
    let user = match validate_user_token(&req, state.as_ref()).await {
        Ok(user) => user,
        Err(e) => {
            log::warn!("stop_run auth failed: {}", e);
            return HttpResponse::Forbidden().finish();
        }
    };
    let admin = validate_user_token_role(&req, state.as_ref(), PrincipalRole::Admin)
        .await
        .is_ok();
    if !state.may_stop_run(&run_id, &user, admin) {
        log::warn!("{user} tried to stop run {run_id} started by someone else");
        return HttpResponse::Forbidden()
            .json(serde_json::json!({ "error": "only the user who started the run or an admin can stop it" }));
    }
    match state.services.stop_run(&run_id) {
        Ok(()) => HttpResponse::Ok().json(serde_json::json!({ "stopped": run_id.as_str() })),
        Err(_) => HttpResponse::NotFound().json(serde_json::json!({ "error": "run not found" })),
    }
}

async fn list_agents(req: HttpRequest, state: Data<ServerState>) -> impl Responder {
    if let Err(e) = validate_user_token(&req, state.as_ref()).await {
        log::warn!("list_agents auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }
    let agents = state.services.list_agent_info();
    HttpResponse::Ok().json(agents)
}

fn push_to_idle_agents(state: &crate::state::ServerState) {
    let idle_ids = state.services.get_idle_executor_agent_ids();
    if idle_ids.is_empty() {
        return;
    }
    let registry = state
        .agent_registry
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    for id in &idle_ids {
        if let Some(sender) = registry.get(id) {
            sender.send();
        }
    }
}

#[derive(Debug, Deserialize)]
struct CreateApiKeyRequest {
    label: String,
    /// Optional role for the key: "tester" (default), "admin", "builder", "vm_spawner", "version_detector"
    #[serde(default)]
    role: Option<String>,
}

async fn create_api_key(
    req: HttpRequest,
    body: Json<CreateApiKeyRequest>,
    state: Data<ServerState>,
) -> impl Responder {
    if let Err(e) = validate_user_token_role(&req, state.as_ref(), PrincipalRole::Admin).await {
        log::warn!("create_api_key auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    let role = match parse_role(body.role.as_deref()) {
        Ok(role) => role,
        Err(response) => return response,
    };

    let key_str = format!(
        "ApiKey::{}::{}",
        crate::services::auth::random_secret(),
        body.label.replace(' ', "_")
    );
    let token = Token::ApiKey(key_str.clone());
    let metadata = TokenMetadata {
        token_type: TokenType::ApiKey,
        agent_id: None,
        user_id: Some(body.label.clone()),
        role,
        created_at: now,
        expires_at: None,
        remaining_uses: None,
    };

    if let Err(e) = state.token_store.add_token(token, metadata).await {
        log::error!("Failed to create API key: {}", e);
        return HttpResponse::InternalServerError()
            .json(serde_json::json!({ "error": "failed to create API key" }));
    }
    state.token_store.save().await;

    let role_str: &str = role.into();
    HttpResponse::Ok().json(serde_json::json!({ "api_key": key_str, "role": role_str }))
}

#[derive(Debug, Deserialize)]
struct CreateAgentTokenRequest {
    /// Agent identifier the token will be bound to. Must match the
    /// `Agent-Id` header the agent sends when connecting (its system UUID:
    /// `/etc/machine-id` on Linux, SMBIOS firmware UUID on Windows).
    agent_id: String,
    /// Optional role for the agent: "tester" (default), "admin", "builder", "vm_spawner", "version_detector"
    #[serde(default)]
    role: Option<String>,
}

async fn create_agent_token(
    req: HttpRequest,
    body: Json<CreateAgentTokenRequest>,
    state: Data<ServerState>,
) -> impl Responder {
    if let Err(e) = validate_user_token_role(&req, state.as_ref(), PrincipalRole::Admin).await {
        log::warn!("create_agent_token auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }

    if body.agent_id.trim().is_empty() {
        return HttpResponse::BadRequest()
            .json(serde_json::json!({ "error": "agent_id must not be empty" }));
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    let role = match parse_role(body.role.as_deref()) {
        Ok(role) => role,
        Err(response) => return response,
    };

    let key_str = format!(
        "Agent::{}::{}",
        crate::services::auth::random_secret(),
        body.agent_id.replace(' ', "_")
    );
    let token = Token::Agent(key_str.clone());
    let metadata = TokenMetadata {
        token_type: TokenType::Agent,
        agent_id: Some(body.agent_id.clone()),
        user_id: None,
        role,
        created_at: now,
        expires_at: None,
        remaining_uses: None,
    };

    if let Err(e) = state.token_store.add_token(token, metadata).await {
        log::error!("Failed to create agent token: {}", e);
        return HttpResponse::InternalServerError()
            .json(serde_json::json!({ "error": "failed to create agent token" }));
    }
    state.token_store.save().await;

    let role_str: &str = role.into();
    HttpResponse::Ok().json(
        serde_json::json!({ "agent_token": key_str, "agent_id": body.agent_id, "role": role_str }),
    )
}

#[derive(Debug, Deserialize)]
struct CreateEnrollmentTokenRequest {
    /// Optional role granted to agents that self-enroll with this token: "tester" (default), "admin", "builder", "vm_spawner", "version_detector"
    #[serde(default)]
    role: Option<String>,
    /// Optional maximum number of agents that may enroll with this token. None = unlimited.
    #[serde(default)]
    max_uses: Option<u32>,
    /// Optional lifetime of the enrollment token in seconds. None = never expires.
    #[serde(default)]
    expires_in_secs: Option<i64>,
}

async fn create_enrollment_token(
    req: HttpRequest,
    body: Json<CreateEnrollmentTokenRequest>,
    state: Data<ServerState>,
) -> impl Responder {
    if let Err(e) = validate_user_token_role(&req, state.as_ref(), PrincipalRole::Admin).await {
        log::warn!("create_enrollment_token auth failed: {}", e);
        return HttpResponse::Forbidden().finish();
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    let role = match parse_role(body.role.as_deref()) {
        Ok(role) => role,
        Err(response) => return response,
    };

    let expires_at = match expiry_after(now, body.expires_in_secs) {
        Ok(at) => at,
        Err(response) => return response,
    };

    let key_str = format!("Enroll::{}", crate::services::auth::random_secret());
    let token = Token::Enrollment(key_str.clone());
    let metadata = TokenMetadata {
        token_type: TokenType::Enrollment,
        agent_id: None,
        user_id: None,
        role,
        created_at: now,
        expires_at,
        remaining_uses: body.max_uses,
    };

    if let Err(e) = state.token_store.add_token(token, metadata).await {
        log::error!("Failed to create enrollment token: {}", e);
        return HttpResponse::InternalServerError()
            .json(serde_json::json!({ "error": "failed to create enrollment token" }));
    }
    state.token_store.save().await;

    let role_str: &str = role.into();
    HttpResponse::Ok().json(serde_json::json!({
        "enrollment_token": key_str,
        "role": role_str,
        "max_uses": body.max_uses,
        "expires_at": expires_at,
    }))
}

/// The role a token request asks for; `tester` when none is given. An unknown name is
/// a 400 rather than a quiet downgrade to `tester`.
fn parse_role(name: Option<&str>) -> Result<PrincipalRole, HttpResponse> {
    match name {
        None | Some("tester") => Ok(PrincipalRole::Tester),
        Some("admin") => Ok(PrincipalRole::Admin),
        Some("builder") => Ok(PrincipalRole::Builder),
        Some("vm_spawner") => Ok(PrincipalRole::VmSpawner),
        Some("version_detector") => Ok(PrincipalRole::VersionDetector),
        Some(other) => Err(HttpResponse::BadRequest().json(serde_json::json!({
            "error": format!(
                "unknown role '{other}': use tester, admin, builder, vm_spawner or version_detector"
            )
        }))),
    }
}

/// When a token that lives `secs` seconds from `now` expires; never when no lifetime is
/// given. A lifetime that is not positive or does not fit in a timestamp is a 400.
fn expiry_after(now: i64, secs: Option<i64>) -> Result<Option<i64>, HttpResponse> {
    let Some(secs) = secs else { return Ok(None) };
    match now.checked_add(secs).filter(|_| secs > 0) {
        Some(at) => Ok(Some(at)),
        None => Err(HttpResponse::BadRequest().json(serde_json::json!({
            "error": "expires_in_secs must be a positive number of seconds"
        }))),
    }
}

/// Validate token and require the principal to satisfy `required_role`.
async fn validate_user_token_role(
    req: &HttpRequest,
    state: &ServerState,
    required_role: PrincipalRole,
) -> Result<String, AuthError> {
    let token_str = extract_bearer_token(req)?;
    let metadata = state.token_store.validate_token(token_str).await?;
    match metadata.token_type {
        TokenType::Session | TokenType::ApiKey => {}
        _ => {
            return Err(AuthError::PermissionDenied {
                reason: "expected Session or ApiKey token".to_string(),
            })
        }
    }
    if !metadata.role.satisfies(required_role) {
        return Err(AuthError::PermissionDenied {
            reason: format!(
                "required role {:?}, token has {:?}",
                required_role, metadata.role
            ),
        });
    }
    metadata.user_id.ok_or(AuthError::PermissionDenied {
        reason: "token missing user_id".to_string(),
    })
}

async fn validate_user_session(
    req: &HttpRequest,
    state: &ServerState,
) -> Result<(String, PrincipalRole), AuthError> {
    let token_str = extract_bearer_token(req)?;
    let metadata = state.token_store.validate_token(token_str).await?;
    user_principal(metadata)
}

/// Who a validated token speaks for on the user websocket: a login session (interactive
/// users) or an API key (CI/CD, its label is the user). Agent and enrollment tokens are
/// not user credentials. What the principal may then do is decided per action by its role
/// (`actors::user::required_role`).
fn user_principal(metadata: TokenMetadata) -> Result<(String, PrincipalRole), AuthError> {
    match metadata.token_type {
        TokenType::Session | TokenType::ApiKey => {}
        _ => {
            return Err(AuthError::PermissionDenied {
                reason: "expected Session or ApiKey token".to_string(),
            })
        }
    }
    let user = metadata.user_id.ok_or(AuthError::PermissionDenied {
        reason: "token missing user_id".to_string(),
    })?;
    Ok((user, metadata.role))
}

/// Accepts both Session tokens (interactive users) and ApiKey tokens (CI/CD).
async fn validate_user_token(req: &HttpRequest, state: &ServerState) -> Result<String, AuthError> {
    let token_str = extract_bearer_token(req)?;
    let metadata = state.token_store.validate_token(token_str).await?;
    match metadata.token_type {
        TokenType::Session | TokenType::ApiKey => {}
        _ => {
            return Err(AuthError::PermissionDenied {
                reason: "expected Session or ApiKey token".to_string(),
            })
        }
    }
    metadata.user_id.ok_or(AuthError::PermissionDenied {
        reason: "token missing user_id".to_string(),
    })
}

fn extract_bearer_token(req: &HttpRequest) -> Result<&str, AuthError> {
    req.headers()
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(AuthError::TokenNotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(token_type: TokenType, user: Option<&str>, role: PrincipalRole) -> TokenMetadata {
        TokenMetadata {
            token_type,
            agent_id: None,
            user_id: user.map(String::from),
            role,
            created_at: 0,
            expires_at: None,
            remaining_uses: None,
        }
    }

    #[test]
    fn should_let_a_session_and_an_api_key_connect_as_a_user() {
        let session = meta(TokenType::Session, Some("ana"), PrincipalRole::Admin);
        assert_eq!(
            user_principal(session).unwrap(),
            ("ana".to_string(), PrincipalRole::Admin)
        );
        let key = meta(TokenType::ApiKey, Some("ci"), PrincipalRole::Tester);
        assert_eq!(
            user_principal(key).unwrap(),
            ("ci".to_string(), PrincipalRole::Tester)
        );
    }

    #[test]
    fn should_not_let_agent_or_enrollment_tokens_connect_as_a_user() {
        for t in [TokenType::Agent, TokenType::Enrollment] {
            let refused = user_principal(meta(t, Some("x"), PrincipalRole::Tester));
            assert!(refused.is_err());
        }
    }

    #[test]
    fn should_refuse_a_token_without_a_user() {
        assert!(user_principal(meta(TokenType::ApiKey, None, PrincipalRole::Tester)).is_err());
    }

    #[test]
    fn should_refuse_an_unknown_role_instead_of_downgrading_it() {
        assert_eq!(parse_role(None).unwrap(), PrincipalRole::Tester);
        assert_eq!(parse_role(Some("builder")).unwrap(), PrincipalRole::Builder);
        let refused = parse_role(Some("adm1n")).unwrap_err();
        assert_eq!(refused.status().as_u16(), 400);
    }

    #[test]
    fn should_refuse_a_lifetime_that_overflows_or_is_not_positive() {
        assert_eq!(expiry_after(100, None).unwrap(), None);
        assert_eq!(expiry_after(100, Some(60)).unwrap(), Some(160));
        for secs in [i64::MAX, 0, -5] {
            let refused = expiry_after(100, Some(secs)).unwrap_err();
            assert_eq!(refused.status().as_u16(), 400, "{secs}");
        }
    }
}
