//! Clients for `HttpCall`. One blocking client per distinct TLS/proxy/redirect setup: building
//! one starts a hidden runtime thread, so they are cached for the life of the process.

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use moxidize_core::{
    action::http::{HttpCallSpec, ProxyMode, TlsCa},
    err::{MoxidizeError, MoxidizeResult},
};

static CLIENTS: OnceLock<Mutex<HashMap<String, reqwest::blocking::Client>>> = OnceLock::new();

pub fn client_for(spec: &HttpCallSpec) -> MoxidizeResult<reqwest::blocking::Client> {
    let key = format!(
        "{:?}|{}|{:?}|{}",
        spec.tls_ca, spec.tls_insecure, spec.proxy, spec.follow_redirects
    );
    let cache = CLIENTS.get_or_init(Default::default);
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = cache.get(&key) {
        return Ok(c.clone());
    }
    let client = build(spec)?;
    cache.insert(key, client.clone());
    Ok(client)
}

fn build(spec: &HttpCallSpec) -> MoxidizeResult<reqwest::blocking::Client> {
    let err = |m: String| MoxidizeError::InvalidInput(format!("HttpCall: {m}"));
    let mut b = reqwest::blocking::ClientBuilder::new()
        .user_agent("moxidize-agent/1.0.0")
        .use_rustls_tls()
        .connect_timeout(Duration::from_secs(15));
    let pem: Option<Vec<u8>> = match &spec.tls_ca {
        TlsCa::Default => None,
        TlsCa::Moxidize => Some(crate::api::ca_cert_pem().to_vec()),
        TlsCa::File(p) => {
            Some(std::fs::read(p).map_err(|e| err(format!("cannot read tls_ca `{p}`: {e}")))?)
        }
        TlsCa::Base64(v) => {
            Some(super::base64_decode(v).ok_or_else(|| err("tls_ca is not valid base64".into()))?)
        }
    };
    if let Some(pem) = pem {
        let cert = reqwest::Certificate::from_pem(&pem)
            .map_err(|e| err(format!("tls_ca is not a valid PEM certificate: {e}")))?;
        b = b.add_root_certificate(cert);
    }
    if spec.tls_insecure {
        b = b.danger_accept_invalid_certs(true);
    }
    b = match &spec.proxy {
        ProxyMode::Env => b,
        ProxyMode::None => b.no_proxy(),
        ProxyMode::Url(u) => b.proxy(
            reqwest::Proxy::all(u.as_str()).map_err(|e| err(format!("invalid proxy: {e}")))?,
        ),
    };
    if !spec.follow_redirects {
        b = b.redirect(reqwest::redirect::Policy::none());
    }
    b.build()
        .map_err(|e| MoxidizeError::Other(format!("HttpCall: cannot build the client: {e}")))
}

/// The URL for logs and errors: no credentials and no query string (it may carry tokens).
pub fn loggable_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut u) => {
            u.set_query(None);
            u.set_fragment(None);
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.to_string()
        }
        Err(_) => "<invalid url>".into(),
    }
}
