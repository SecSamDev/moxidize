//! TLS material loading for the server listeners.
use std::sync::Arc;

use crate::config::TlsSource;

fn read_pem(src: &TlsSource) -> Result<(Vec<u8>, Vec<u8>), String> {
    match src {
        TlsSource::Baked => Ok((
            crate::SERVER_CERTIFICATE.to_vec(),
            crate::SERVER_KEY.to_vec(),
        )),
        TlsSource::Files { cert, key } => {
            let c = std::fs::read(cert)
                .map_err(|e| format!("cannot read certificate '{}': {e}", cert.display()))?;
            let k = std::fs::read(key)
                .map_err(|e| format!("cannot read private key '{}': {e}", key.display()))?;
            Ok((c, k))
        }
    }
}

/// Builds the rustls server configuration. The whole certificate chain in the PEM
/// is served (leaf first), not just the first certificate.
///
/// rustls 0.22 does not check that the key belongs to the certificate, so a
/// mismatched pair is accepted here and only shows up as failing TLS handshakes.
pub fn load_server_tls(src: &TlsSource) -> Result<rustls::ServerConfig, String> {
    let (cert_pem, key_pem) = read_pem(src)?;
    let chain = rustls_pemfile::certs(&mut cert_pem.as_slice())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("certificate is not valid PEM: {e}"))?;
    if chain.is_empty() {
        return Err("certificate PEM contains no X.509 certificate".into());
    }
    let key = rustls_pemfile::private_key(&mut key_pem.as_slice())
        .map_err(|e| format!("private key is not valid PEM: {e}"))?
        .ok_or_else(|| "private key PEM contains no supported private key".to_string())?;
    rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|e| format!("TLS configuration error: {e}"))
}

/// Convenience for sharing one loaded configuration between listeners.
pub fn load_shared(src: &TlsSource) -> Result<Arc<rustls::ServerConfig>, String> {
    load_server_tls(src).map(Arc::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, path::PathBuf, process::Command};

    /// Generates a CA and a leaf signed by it with openssl. Returns the directory.
    pub(crate) fn make_pki(tag: &str) -> Option<PathBuf> {
        let dir = std::env::temp_dir().join(format!("mox-tls-{}-{}", tag, std::process::id()));
        std::fs::create_dir_all(&dir).ok()?;
        let run = |args: &[&str]| {
            Command::new("openssl")
                .args(args)
                .current_dir(&dir)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        let ok = run(&[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "30",
            "-subj",
            "/CN=Test CA",
            "-keyout",
            "ca.key",
            "-out",
            "ca.crt",
        ]) && run(&[
            "req",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-subj",
            "/CN=localhost",
            "-keyout",
            "leaf.key",
            "-out",
            "leaf.csr",
        ]);
        if !ok {
            return None;
        }
        std::fs::File::create(dir.join("ext.cnf"))
            .ok()?
            .write_all(b"subjectAltName=DNS:localhost,IP:127.0.0.1\n")
            .ok()?;
        let ok = run(&[
            "x509",
            "-req",
            "-in",
            "leaf.csr",
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-days",
            "30",
            "-extfile",
            "ext.cnf",
            "-out",
            "leaf.crt",
        ]);
        ok.then_some(dir)
    }

    #[test]
    fn whole_chain_is_served_not_just_the_first_certificate() {
        let Some(dir) = make_pki("chain") else {
            eprintln!("openssl unavailable, skipping");
            return;
        };
        let leaf = std::fs::read_to_string(dir.join("leaf.crt")).unwrap();
        let ca = std::fs::read_to_string(dir.join("ca.crt")).unwrap();
        std::fs::write(dir.join("chain.pem"), format!("{leaf}{ca}")).unwrap();
        let (cert_pem, _) = read_pem(&TlsSource::Files {
            cert: dir.join("chain.pem"),
            key: dir.join("leaf.key"),
        })
        .unwrap();
        let count = rustls_pemfile::certs(&mut cert_pem.as_slice()).count();
        assert_eq!(count, 2);
        assert!(load_server_tls(&TlsSource::Files {
            cert: dir.join("chain.pem"),
            key: dir.join("leaf.key"),
        })
        .is_ok());
    }

    #[test]
    fn garbage_and_missing_files_are_errors() {
        let dir = std::env::temp_dir().join(format!("mox-tls-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bad.pem"), "not pem").unwrap();
        assert!(load_server_tls(&TlsSource::Files {
            cert: dir.join("bad.pem"),
            key: dir.join("bad.pem")
        })
        .is_err());
        assert!(load_server_tls(&TlsSource::Files {
            cert: dir.join("nope"),
            key: dir.join("nope")
        })
        .unwrap_err()
        .contains("cannot read"));
    }
}
