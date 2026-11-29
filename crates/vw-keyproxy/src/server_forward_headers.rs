//! Response header copying and representation corrections for the model proxy.
//! The forwarder calls this after route admission, before passing a body to Vibe.

use super::{dropped, is_sse};
use axum::http::header::{CONTENT_ENCODING, CONTENT_LENGTH};
use axum::response::Response;

pub(super) fn output_headers(response: &reqwest::Response) -> axum::http::response::Builder {
    let mut out = Response::builder().status(response.status());
    if let Some(out_headers) = out.headers_mut() {
        for (name, value) in response.headers() {
            if !dropped(name, false) {
                out_headers.append(name.clone(), value.clone());
            }
        }
    }
    out
}

pub(super) fn response_headers(
    response: &reqwest::Response,
    filtered_sse: bool,
) -> axum::http::response::Builder {
    let sse = is_sse(response);
    let mut out = output_headers(response);
    if sse && let Some(headers) = out.headers_mut() {
        // Filtering can remove or decode events, so upstream representation headers are stale.
        headers.remove(CONTENT_LENGTH);
        if filtered_sse {
            headers.remove(CONTENT_ENCODING);
            for name in ["etag", "digest", "content-md5", "content-range"] {
                headers.remove(name);
            }
        }
    }
    out
}
