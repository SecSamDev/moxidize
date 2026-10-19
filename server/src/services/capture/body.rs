//! Turning raw HTTP bodies into capture fields: decoding, JSON detection,
//! truncation. Pure functions, no I/O.
use std::io::Read;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::domains::capture::{BodyKind, CaptureMessage};

/// Decodes a `Content-Encoding` (gzip, deflate, identity). Anything else is an error
/// so the caller can record the raw size without pretending to have a body.
pub fn decode_content(encoding: Option<&str>, raw: &[u8]) -> Result<Vec<u8>, String> {
    let enc = encoding.map(|e| e.trim().to_ascii_lowercase());
    match enc.as_deref() {
        None | Some("") | Some("identity") => Ok(raw.to_vec()),
        Some("gzip") | Some("x-gzip") => {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(raw)
                .read_to_end(&mut out)
                .map_err(|e| format!("gzip decode failed: {e}"))?;
            Ok(out)
        }
        Some("deflate") => {
            let mut out = Vec::new();
            // "deflate" is zlib-wrapped in practice, but some senders emit raw deflate.
            if flate2::read::ZlibDecoder::new(raw)
                .read_to_end(&mut out)
                .is_ok()
            {
                return Ok(out);
            }
            out.clear();
            flate2::read::DeflateDecoder::new(raw)
                .read_to_end(&mut out)
                .map_err(|e| format!("deflate decode failed: {e}"))?;
            Ok(out)
        }
        Some(other) => Err(format!("unsupported content-encoding '{other}'")),
    }
}

/// `application/json`, any `+json` suffix, with or without parameters (`; charset=utf-8`).
pub fn is_json_media_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else { return false };
    let media = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media == "application/json" || media.ends_with("+json")
}

/// Parses a body as JSON for scripts. `None` when it is not JSON (by media type, or
/// by sniffing a leading `{`/`[`) or does not parse.
pub fn parse_json_body(
    content_type: Option<&str>,
    content_encoding: Option<&str>,
    raw: &[u8],
) -> Option<Value> {
    if raw.is_empty() {
        return None;
    }
    let decoded = decode_content(content_encoding, raw).ok()?;
    if !is_json_media_type(content_type) && !sniffs_like_json(&decoded) {
        return None;
    }
    serde_json::from_slice(&decoded).ok()
}

fn sniffs_like_json(bytes: &[u8]) -> bool {
    matches!(
        bytes.iter().find(|b| !b.is_ascii_whitespace()),
        Some(b'{') | Some(b'[')
    )
}

fn prefix_utf8(bytes: &[u8], max: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= max {
        return text.into_owned();
    }
    // Do not cut a multi-byte character in half.
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Fills the body-related fields of a [`CaptureMessage`]. `max` limits what is
/// stored (decoded bytes); larger bodies are kept as a text prefix with
/// `truncated` set.
pub fn describe_body(
    content_type: Option<&str>,
    content_encoding: Option<&str>,
    raw: &[u8],
    max: usize,
) -> CaptureMessage {
    let mut m = CaptureMessage {
        content_type: content_type.map(str::to_string),
        content_encoding: content_encoding.map(str::to_string),
        size_wire: raw.len(),
        size_decoded: raw.len(),
        sha256: format!("{:x}", Sha256::digest(raw)),
        ..Default::default()
    };
    if raw.is_empty() {
        return m;
    }
    let decoded = match decode_content(content_encoding, raw) {
        Ok(d) => d,
        Err(e) => {
            m.body_kind = BodyKind::Binary;
            m.json_error = is_json_media_type(content_type).then_some(e);
            return m;
        }
    };
    m.size_decoded = decoded.len();
    let claims_json = is_json_media_type(content_type);
    let parsed: Result<Value, serde_json::Error> = if claims_json || sniffs_like_json(&decoded) {
        serde_json::from_slice(&decoded)
    } else {
        Err(serde::de::Error::custom("not json"))
    };
    match parsed {
        Ok(v) => {
            m.body_kind = BodyKind::Json;
            if decoded.len() > max {
                // A cut-off JSON document cannot be redacted by key, so no part of
                // it is kept: only sizes and the hash.
                m.truncated = true;
            } else {
                m.body_json = Some(v);
            }
        }
        Err(e) => {
            if claims_json {
                m.json_error = Some(e.to_string());
            }
            match std::str::from_utf8(&decoded) {
                Ok(_) => {
                    m.body_kind = BodyKind::Text;
                    m.truncated = decoded.len() > max;
                    // Text that was supposed to be JSON may still hold secrets that
                    // key-based redaction cannot find, so it is not stored.
                    if !claims_json {
                        m.body_text = Some(prefix_utf8(&decoded, max));
                    }
                }
                Err(_) => m.body_kind = BodyKind::Binary,
            }
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = GzEncoder::new(Vec::new(), Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn json_media_types_with_parameters_are_recognised() {
        assert!(is_json_media_type(Some("application/json")));
        assert!(is_json_media_type(Some("application/json; charset=utf-8")));
        assert!(is_json_media_type(Some("application/vnd.api+json")));
        assert!(!is_json_media_type(Some("text/plain")));
        assert!(!is_json_media_type(None));
    }

    #[test]
    fn json_body_is_parsed_and_hashed() {
        let m = describe_body(Some("application/json"), None, br#"{"a":1}"#, 1024);
        assert_eq!(m.body_kind, BodyKind::Json);
        assert_eq!(m.body_json.unwrap()["a"], 1);
        assert_eq!(m.size_wire, 7);
        assert_eq!(m.sha256.len(), 64);
        assert!(m.json_error.is_none() && !m.truncated);
    }

    #[test]
    fn gzip_body_is_decoded_but_wire_size_is_kept() {
        let payload = format!(r#"{{"data":"{}"}}"#, "x".repeat(2000));
        let wire = gzip(payload.as_bytes());
        let m = describe_body(Some("application/json"), Some("gzip"), &wire, 1 << 20);
        assert_eq!(m.body_json.unwrap()["data"].as_str().unwrap().len(), 2000);
        assert_eq!(m.size_wire, wire.len());
        assert_eq!(m.size_decoded, payload.len());
        assert!(m.size_wire < m.size_decoded);
    }

    #[test]
    fn invalid_json_with_json_content_type_sets_json_error() {
        let m = describe_body(Some("application/json"), None, b"{not json", 1024);
        assert!(m.json_error.is_some());
        assert_eq!(m.body_kind, BodyKind::Text);
        assert!(
            m.body_text.is_none(),
            "unparseable JSON may hold secrets and is not stored"
        );
    }

    #[test]
    fn non_json_text_is_not_a_json_error() {
        let m = describe_body(Some("text/plain"), None, b"hello", 1024);
        assert_eq!(m.body_kind, BodyKind::Text);
        assert!(m.json_error.is_none());
    }

    #[test]
    fn json_without_content_type_is_sniffed() {
        let m = describe_body(None, None, br#"[1,2]"#, 1024);
        assert_eq!(m.body_kind, BodyKind::Json);
    }

    #[test]
    fn binary_body_keeps_only_size_and_hash() {
        let m = describe_body(
            Some("application/octet-stream"),
            None,
            &[0xff, 0xfe, 0x00, 0x80],
            1024,
        );
        assert_eq!(m.body_kind, BodyKind::Binary);
        assert!(m.body_text.is_none() && m.body_json.is_none());
        assert_eq!(m.size_wire, 4);
    }

    #[test]
    fn oversized_json_is_not_stored_but_flagged() {
        let payload = format!(r#"{{"token":"{}"}}"#, "y".repeat(500));
        let m = describe_body(Some("application/json"), None, payload.as_bytes(), 100);
        assert!(m.truncated);
        assert!(m.body_json.is_none());
        assert!(
            m.body_text.is_none(),
            "a cut-off document cannot be redacted, so none is kept"
        );
        assert_eq!(m.size_decoded, payload.len());
        assert!(m.json_error.is_none());
    }

    #[test]
    fn truncation_does_not_split_a_multibyte_character() {
        let text = "é".repeat(100); // 2 bytes each
        let m = describe_body(Some("text/plain"), None, text.as_bytes(), 51);
        let stored = m.body_text.unwrap();
        assert!(m.truncated);
        assert!(stored.chars().all(|c| c == 'é'));
    }

    #[test]
    fn empty_body_is_empty() {
        let m = describe_body(Some("application/json"), None, b"", 1024);
        assert_eq!(m.body_kind, BodyKind::Empty);
        assert!(m.json_error.is_none());
    }

    #[test]
    fn unsupported_encoding_is_reported_for_json() {
        let m = describe_body(Some("application/json"), Some("br"), b"abc", 1024);
        assert_eq!(m.body_kind, BodyKind::Binary);
        assert!(m.json_error.unwrap().contains("unsupported"));
    }

    #[test]
    fn parse_json_body_handles_charset_and_gzip() {
        let wire = gzip(br#"{"x":5}"#);
        let v =
            parse_json_body(Some("application/json; charset=utf-8"), Some("gzip"), &wire).unwrap();
        assert_eq!(v["x"], 5);
        assert!(parse_json_body(Some("text/plain"), None, b"plain").is_none());
        assert!(parse_json_body(Some("application/json"), None, b"{bad").is_none());
    }
}
