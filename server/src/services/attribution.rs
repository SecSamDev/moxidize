//! Telling which of a run's agents sent a proxied request.
//!
//! The source address alone is a weak identity: it breaks behind NAT, behind the
//! application's own proxy, with containers or several interfaces, and says nothing
//! about which of two runs a node belongs to. A scenario can therefore declare an
//! `attribution_script` (Rhai) that looks at the request and returns `#{agent: ..,
//! session: ..}`: `agent` is an id, hostname or IP of one of the run's agents, `session`
//! a key (a client id, a token) later requests can be recognised by. `()` means the
//! request is not this run's. This module holds the pure parts; the production service
//! owns the run state.
use rhai::Scope;
use sha2::{Digest, Sha256};

use super::{
    expectations::{compiled_ast, headers_to_rhai_map, json_to_rhai, rhai_engine},
    mock::MockRequest,
};

/// What a script said about a request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Claim {
    /// Id, hostname or IP of the agent that sent it.
    pub agent: Option<String>,
    /// Key to recognise the sender by later.
    pub session: Option<String>,
}

/// Runs `script` on the request. `Ok(None)` is "not mine"; an error is reported by the
/// caller and also counts as "not mine".
pub fn run_script(script: &str, peer_ip: &str, req: &MockRequest) -> Result<Option<Claim>, String> {
    let ast = compiled_ast(script).map_err(|e| format!("Rhai compile error: {e}"))?;
    let mut scope = Scope::new();
    scope.push("method", req.method.clone());
    scope.push("path", req.path.clone());
    scope.push("query", req.query.clone().unwrap_or_default());
    scope.push("peer_ip", peer_ip.to_string());
    scope.push("headers", headers_to_rhai_map(req.headers.clone()));
    if let Some(b) = &req.json {
        scope.push("body", json_to_rhai(b.clone()));
    }
    let out: rhai::Dynamic = rhai_engine()
        .eval_ast_with_scope(&mut scope, &ast)
        .map_err(|e| e.to_string())?;
    if out.is_unit() {
        return Ok(None);
    }
    let map = out
        .try_cast::<rhai::Map>()
        .ok_or("the script must return () or a map like #{agent: \"host\", session: \"key\"}")?;
    let text = |key: &str| -> Result<Option<String>, String> {
        match map.get(key) {
            None => Ok(None),
            Some(v) if v.is_unit() => Ok(None),
            Some(v) => v
                .clone()
                .try_cast::<String>()
                .filter(|s| !s.is_empty())
                .map(Some)
                .ok_or_else(|| format!("'{key}' must be text")),
        }
    };
    let claim = Claim {
        agent: text("agent")?,
        session: text("session")?,
    };
    Ok((claim != Claim::default()).then_some(claim))
}

/// What is stored for a session key: its digest, so a token never sits in the run state.
pub fn session_key(session: &str) -> String {
    let digest = Sha256::digest(session.as_bytes());
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn req() -> MockRequest {
        MockRequest {
            method: "POST".into(),
            path: "/api/register".into(),
            query: None,
            headers: [("x-client-id".to_string(), "abc".to_string())].into(),
            json: Some(json!({"hostname": "W10-01"})),
        }
    }

    #[test]
    fn unit_is_not_mine() {
        assert_eq!(run_script("()", "1.2.3.4", &req()), Ok(None));
        assert_eq!(
            run_script(
                "if path == \"/other\" { #{agent: \"x\"} }",
                "1.2.3.4",
                &req()
            ),
            Ok(None)
        );
    }

    #[test]
    fn a_map_names_the_agent_and_session() {
        let claim = run_script(
            "#{agent: body.hostname, session: headers[\"x-client-id\"]}",
            "1.2.3.4",
            &req(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(claim.agent.as_deref(), Some("W10-01"));
        assert_eq!(claim.session.as_deref(), Some("abc"));
    }

    #[test]
    fn peer_ip_is_in_scope_and_session_only_is_a_claim() {
        let claim = run_script("#{session: peer_ip}", "9.9.9.9", &req())
            .unwrap()
            .unwrap();
        assert_eq!(claim.agent, None);
        assert_eq!(claim.session.as_deref(), Some("9.9.9.9"));
    }

    #[test]
    fn bad_scripts_and_values_are_errors() {
        assert!(run_script("1 +", "1.2.3.4", &req()).is_err());
        assert!(run_script("42", "1.2.3.4", &req()).is_err());
        assert!(run_script("#{agent: 5}", "1.2.3.4", &req()).is_err());
    }

    #[test]
    fn session_keys_are_digests() {
        let k = session_key("secret-token");
        assert_eq!(k.len(), 32);
        assert!(!k.contains("secret"));
        assert_eq!(k, session_key("secret-token"));
        assert_ne!(k, session_key("other"));
    }
}
