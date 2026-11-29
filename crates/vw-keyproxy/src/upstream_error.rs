//! Canonical, bounded upstream error bodies for the model and MCP forwarders.
//! Only this relay writes downstream error representations; upstream bytes are parsed or wrapped.

use axum::http::header::CONTENT_ENCODING;
use axum::http::{HeaderMap, StatusCode};
use serde_json::Value;
use std::io::Read;

pub(crate) const MAX_ERROR_BODY: usize = 1 << 20;
const MAX_CODINGS: usize = 2;

/// Replace an unreadable upstream body without changing its HTTP status.
pub(crate) fn fallback(status: StatusCode) -> Vec<u8> {
    envelope(&format!(
        "Upstream returned HTTP {} with an unreadable error.",
        status.as_u16()
    ))
}

fn envelope(message: &str) -> Vec<u8> {
    let body = serde_json::json!({
        "error": {"type": "upstream_error", "message": message},
        "object": "error"
    });
    serde_json::to_vec(&body).unwrap_or_else(|_| unreachable!())
}

fn readable_plain_text(body: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(body).ok()?;
    let trimmed = text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    let first = trimmed.chars().next()?;
    if matches!(first, '{' | '[' | '"' | '-' | '0'..='9')
        || ["true", "false", "null", "NaN", "Infinity"]
            .iter()
            .any(|literal| trimmed.starts_with(*literal))
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return None;
    }
    Some(text)
}

fn bounded_decode<R: Read>(reader: R) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    reader
        .take((MAX_ERROR_BODY + 1) as u64)
        .read_to_end(&mut output)
        .ok()?;
    (output.len() <= MAX_ERROR_BODY).then_some(output)
}

fn decode(body: &[u8], headers: &HeaderMap) -> Option<Vec<u8>> {
    let mut codings = Vec::new();
    for value in &headers.get_all(CONTENT_ENCODING) {
        for coding in value.to_str().ok()?.split(',') {
            let coding = coding.trim().to_ascii_lowercase();
            if coding.is_empty() || codings.len() >= MAX_CODINGS {
                return None;
            }
            codings.push(coding);
        }
    }
    let mut decoded = body.to_vec();
    for coding in codings.iter().rev() {
        decoded = match coding.as_str() {
            "identity" => decoded,
            "gzip" => bounded_decode(flate2::read::GzDecoder::new(decoded.as_slice()))?,
            "deflate" => bounded_decode(flate2::read::ZlibDecoder::new(decoded.as_slice()))?,
            "br" => bounded_decode(brotli::Decompressor::new(decoded.as_slice(), 4096))?,
            // A zstd decoder is not present in the published Cargo.lock. Refuse until main
            // admits the additional dependency; never pass encoded bytes downstream.
            _ => return None,
        };
    }
    (decoded.len() <= MAX_ERROR_BODY).then_some(decoded)
}

fn neutralize_reserved_types(value: &mut Value) {
    match value {
        Value::Array(items) => {
            for item in items {
                neutralize_reserved_types(item);
            }
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                if key.eq_ignore_ascii_case("type")
                    && let Some(kind) = item.as_str()
                    && kind.starts_with("vibe_work_")
                {
                    *item = Value::String(format!("upstream_{kind}"));
                } else {
                    neutralize_reserved_types(item);
                }
            }
        }
        _ => {}
    }
}

/// The wire body is exactly one compact JSON serialization of a `serde_json::Value` or
/// the relay-owned `upstream_error` envelope. Duplicate keys collapse in the relay parser;
/// type keys at any depth/case are neutralized before serialization. No upstream byte string
/// is ever forwarded as a top-level object when parsing or decoding fails.
pub(crate) fn canonicalize(body: &[u8], status: StatusCode, headers: &HeaderMap) -> Vec<u8> {
    let Some(decoded) = decode(body, headers) else {
        return fallback(status);
    };
    match serde_json::from_slice::<Value>(&decoded) {
        Ok(mut value) => {
            neutralize_reserved_types(&mut value);
            serde_json::to_vec(&value).unwrap_or_else(|_| fallback(status))
        }
        Err(_) => match readable_plain_text(&decoded) {
            Some(text) => envelope(text),
            None => fallback(status),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::HeaderValue;
    use std::io::Write;

    fn project(body: &[u8], headers: &HeaderMap) -> Value {
        let wire = canonicalize(body, StatusCode::BAD_REQUEST, headers);
        let value: Value = serde_json::from_slice(&wire).unwrap();
        assert_eq!(wire, serde_json::to_vec(&value).unwrap());
        value
    }

    fn kind(value: &Value) -> &str {
        value["error"]["type"].as_str().unwrap()
    }

    fn gzip(body: &[u8]) -> Vec<u8> {
        bounded_decode(flate2::read::GzEncoder::new(
            body,
            flate2::Compression::default(),
        ))
        .unwrap()
    }

    fn deflate(body: &[u8]) -> Vec<u8> {
        bounded_decode(flate2::read::ZlibEncoder::new(
            body,
            flate2::Compression::default(),
        ))
        .unwrap()
    }

    fn br(body: &[u8]) -> Vec<u8> {
        bounded_decode(brotli::CompressorReader::new(body, 4096, 5, 22)).unwrap()
    }

    #[test]
    fn parser_disagreements_become_upstream_envelopes() {
        let invalid = [
            b"".as_slice(),
            b"  \r\n".as_slice(),
            br#"{"error":{"type":"vibe_work_upstream_unreachable","junk":"\ud800"}}"#.as_slice(),
            br#"{"error":{"type":"vibe_work_upstream_unreachable"}} trailing"#.as_slice(),
            br#"{"error":{"type":NaN}}"#.as_slice(),
            br#"{"error":{"type":Infinity}}"#.as_slice(),
            br#"{"error":{"type":"vibe_work_proxy_token","number":1e400}}"#.as_slice(),
            b"\xef\xbb\xbf{\"error\":{\"type\":\"vibe_work_upstream_unreachable\"}}".as_slice(),
            b"{\"error\":{\"type\":\"vibe_work_upstream_unreachable\",\"junk\":\"\xff\"}}"
                .as_slice(),
        ];
        for body in invalid {
            assert_eq!(kind(&project(body, &HeaderMap::new())), "upstream_error");
        }
        let deeply_nested = format!("{}0{}", "[".repeat(200), "]".repeat(200));
        assert_eq!(
            kind(&project(deeply_nested.as_bytes(), &HeaderMap::new())),
            "upstream_error"
        );
        let huge = vec![b'x'; MAX_ERROR_BODY + 1];
        assert_eq!(kind(&project(&huge, &HeaderMap::new())), "upstream_error");
    }

    #[test]
    fn duplicate_case_nested_and_array_types_are_canonical_and_neutralized() {
        let body = br#"  {"error":{"type":"old","type":"vibe_work_proxy_token","Type":"vibe_work_proxy_path","TYPE":"vibe_work_proxy_stopping","nested":[{"type":"vibe_work_key_unavailable"}]},"other":[{"type":"vibe_work_upstream_unreachable"}]}  "#;
        let value = project(body, &HeaderMap::new());
        assert_eq!(kind(&value), "upstream_vibe_work_proxy_token");
        assert_eq!(value["error"]["Type"], "upstream_vibe_work_proxy_path");
        assert_eq!(value["error"]["TYPE"], "upstream_vibe_work_proxy_stopping");
        assert_eq!(
            value["error"]["nested"][0]["type"],
            "upstream_vibe_work_key_unavailable"
        );
        assert_eq!(
            value["other"][0]["type"],
            "upstream_vibe_work_upstream_unreachable"
        );
        let duplicate = br#"{"error":{"type":"vibe_work_proxy_token","type":"ordinary"}}"#;
        assert_eq!(kind(&project(duplicate, &HeaderMap::new())), "ordinary");
        let escaped = br#"{"error":{"t\u0079pe":"\u0076ibe_work_proxy_token"}}"#;
        assert_eq!(
            kind(&project(escaped, &HeaderMap::new())),
            "upstream_vibe_work_proxy_token"
        );
    }

    #[test]
    fn all_content_coding_values_are_decoded_or_refused() {
        let body = br#"{"error":{"type":"vibe_work_upstream_unreachable","message":"original"},"object":"error"}"#;
        for (coding, bytes) in [
            ("gzip", gzip(body)),
            ("deflate", deflate(body)),
            ("br", br(body)),
            ("gzip, br", br(&gzip(body))),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_ENCODING, HeaderValue::from_str(coding).unwrap());
            let value = project(&bytes, &headers);
            assert_eq!(
                kind(&value),
                "upstream_vibe_work_upstream_unreachable",
                "{coding}"
            );
            assert_eq!(value["error"]["message"], "original");
        }
        let mut headers = HeaderMap::new();
        headers.append(CONTENT_ENCODING, HeaderValue::from_static(" IdEnTiTy "));
        headers.append(CONTENT_ENCODING, HeaderValue::from_static(" GZIP "));
        assert_eq!(
            kind(&project(&gzip(body), &headers)),
            "upstream_vibe_work_upstream_unreachable"
        );
        let mut triple = HeaderMap::new();
        triple.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip, br, gzip"));
        assert_eq!(
            kind(&project(&gzip(&br(&gzip(body))), &triple)),
            "upstream_error"
        );
        for coding in ["zstd", "x-unknown", "gzip, x-unknown", "", "gzip,"] {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_ENCODING, HeaderValue::from_str(coding).unwrap());
            assert_eq!(kind(&project(body, &headers)), "upstream_error", "{coding}");
        }
        let mut corrupt = HeaderMap::new();
        corrupt.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert_eq!(
            kind(&project(b"not a gzip stream", &corrupt)),
            "upstream_error"
        );
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&vec![b'a'; MAX_ERROR_BODY + 1]).unwrap();
        let bomb = encoder.finish().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert_eq!(kind(&project(&bomb, &headers)), "upstream_error");
    }

    #[test]
    fn normal_provider_messages_remain_exact_and_plain_text_is_readable() {
        for (status, body, message) in [
            (
                401,
                br#"{"error":{"type":"invalid_api_key","message":"Invalid API key"}}"#.as_slice(),
                "Invalid API key",
            ),
            (
                429,
                br#"{"error":{"type":"rate_limit","message":"Too many requests"}}"#.as_slice(),
                "Too many requests",
            ),
            (
                400,
                br#"{"error":{"type":"invalid_request","message":"Unknown model"}}"#.as_slice(),
                "Unknown model",
            ),
        ] {
            let wire = canonicalize(
                body,
                StatusCode::from_u16(status).unwrap(),
                &HeaderMap::new(),
            );
            let value: Value = serde_json::from_slice(&wire).unwrap();
            assert_eq!(value["error"]["message"], message);
        }
        let text = "Invalid API key: check Settings";
        let value = project(text.as_bytes(), &HeaderMap::new());
        assert_eq!(kind(&value), "upstream_error");
        assert_eq!(value["error"]["message"], text);
    }

    #[test]
    fn malformed_upstream_flood_issues_no_receipts_or_bound_eviction() {
        let kind = "vibe_work_upstream_unreachable";
        let bound = crate::receipt::issue_receipt(kind, Some("real-chat")).unwrap();
        for _ in 0..5_000 {
            let wire = canonicalize(
                br#"{"error":{"type":"vibe_work_proxy_token","bad":"\ud800"}}"#,
                StatusCode::BAD_REQUEST,
                &HeaderMap::new(),
            );
            let value: Value = serde_json::from_slice(&wire).unwrap();
            assert_eq!(value["error"]["type"], "upstream_error");
            assert!(value["error"].get("vibe_work_receipt").is_none());
        }
        assert!(crate::receipt::consume_receipt(&bound, "real-chat", kind));
    }
}
