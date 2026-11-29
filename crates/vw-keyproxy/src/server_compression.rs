//! Bounded push decoding before model SSE and error provenance checks.
//! Only filtered responses use this module; other paths retain their transport.

use axum::body::Bytes;
use futures_util::stream::{BoxStream, StreamExt as _, TryStreamExt as _};
use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, TRANSFER_ENCODING};
use std::io::{self, Write as _};

/// Also bounds long replies consisting of many individually small SSE events.
const MAX_DECODED_REPLY: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Coding {
    Identity,
    Gzip,
    Deflate,
    Brotli,
    Stacked(Codec, Codec),
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Codec {
    Gzip,
    Deflate,
    Brotli,
}

pub(super) fn valid_stream_type(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(CONTENT_TYPE).iter();
    let Some(value) = values.next() else {
        return false;
    };
    if values.next().is_some() {
        return false;
    }
    value
        .to_str()
        .ok()
        .and_then(|value| value.parse::<mime::Mime>().ok())
        .is_some_and(|media| media.essence_str() == "text/event-stream")
}

fn valid_transfer_encoding(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(TRANSFER_ENCODING).iter();
    let Some(value) = values.next() else {
        return true;
    };
    values.next().is_none()
        && value
            .to_str()
            .is_ok_and(|value| value.trim().eq_ignore_ascii_case("chunked"))
}

impl Coding {
    pub(super) fn from_headers(headers: &HeaderMap) -> Self {
        let mut layers = Vec::new();
        for header in headers.get_all(CONTENT_ENCODING) {
            let Ok(text) = header.to_str() else {
                return Self::Unsupported;
            };
            for part in text.split(',') {
                let token = part.trim();
                let codec = if token.eq_ignore_ascii_case("identity") {
                    continue;
                } else if token.eq_ignore_ascii_case("gzip") {
                    Codec::Gzip
                } else if token.eq_ignore_ascii_case("deflate") {
                    Codec::Deflate
                } else if token.eq_ignore_ascii_case("br") {
                    Codec::Brotli
                } else {
                    return Self::Unsupported;
                };
                layers.push(codec);
                if layers.len() > 2 {
                    return Self::Unsupported;
                }
            }
        }
        match layers.as_slice() {
            [] => Self::Identity,
            [Codec::Gzip] => Self::Gzip,
            [Codec::Deflate] => Self::Deflate,
            [Codec::Brotli] => Self::Brotli,
            [first, second] => Self::Stacked(*first, *second),
            _ => Self::Unsupported,
        }
    }

    pub(super) fn encoded(self) -> bool {
        !matches!(self, Self::Identity | Self::Unsupported)
    }

    pub(super) fn checked_stream(headers: &HeaderMap, streamed_sse: bool) -> Option<(Self, bool)> {
        let coding = Self::from_headers(headers);
        if streamed_sse && (coding == Self::Unsupported || !valid_transfer_encoding(headers)) {
            return None;
        }
        Some((coding, streamed_sse && coding.encoded()))
    }

    fn decoder_layers(self) -> Vec<Codec> {
        match self {
            Self::Identity | Self::Unsupported => Vec::new(),
            Self::Gzip => vec![Codec::Gzip],
            Self::Deflate => vec![Codec::Deflate],
            Self::Brotli => vec![Codec::Brotli],
            Self::Stacked(first, second) => vec![second, first],
        }
    }
}

/// Enforce the cap inside the decoder output sink, before output allocation.
struct BoundedSink {
    bytes: Vec<u8>,
    total: usize,
}

impl BoundedSink {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            total: 0,
        }
    }
    fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes)
    }
}

impl io::Write for BoundedSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_DECODED_REPLY.saturating_sub(self.total) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "decoded reply limit",
            ));
        }
        self.total += bytes.len();
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum Decoder {
    Gzip(flate2::write::GzDecoder<BoundedSink>),
    DeflateProbe(Vec<u8>),
    Zlib(flate2::write::ZlibDecoder<BoundedSink>),
    RawDeflate(flate2::write::DeflateDecoder<BoundedSink>),
    Brotli(Box<brotli::DecompressorWriter<BoundedSink>>),
}

impl Decoder {
    fn new(codec: Codec) -> Self {
        match codec {
            Codec::Gzip => Self::Gzip(flate2::write::GzDecoder::new(BoundedSink::new())),
            Codec::Deflate => Self::DeflateProbe(Vec::new()),
            Codec::Brotli => Self::Brotli(Box::new(brotli::DecompressorWriter::new(
                BoundedSink::new(),
                4096,
            ))),
        }
    }
    fn push(&mut self, bytes: &[u8]) -> io::Result<Vec<u8>> {
        if let Self::DeflateProbe(prefix) = self {
            prefix.extend_from_slice(bytes);
            if prefix.len() < 2 {
                return Ok(Vec::new());
            }
            let bytes = std::mem::take(prefix);
            let header = u16::from_be_bytes([bytes[0], bytes[1]]);
            let zlib = bytes[0] & 0x0f == 8 && bytes[0] >> 4 <= 7 && header.is_multiple_of(31);
            *self = if zlib {
                Self::Zlib(flate2::write::ZlibDecoder::new(BoundedSink::new()))
            } else {
                Self::RawDeflate(flate2::write::DeflateDecoder::new(BoundedSink::new()))
            };
            return self.push(&bytes);
        }
        match self {
            Self::Gzip(decoder) => {
                decoder.write_all(bytes)?;
                Ok(decoder.get_mut().take())
            }
            Self::Zlib(decoder) => {
                decoder.write_all(bytes)?;
                Ok(decoder.get_mut().take())
            }
            Self::RawDeflate(decoder) => {
                decoder.write_all(bytes)?;
                Ok(decoder.get_mut().take())
            }
            Self::Brotli(decoder) => {
                decoder.write_all(bytes)?;
                Ok(decoder.get_mut().take())
            }
            Self::DeflateProbe(_) => {
                Err(io::Error::new(io::ErrorKind::InvalidData, "decoder state"))
            }
        }
    }
    fn finish(self) -> io::Result<Vec<u8>> {
        match self {
            Self::Gzip(decoder) => Ok(decoder.finish()?.bytes),
            Self::Zlib(decoder) => Ok(decoder.finish()?.bytes),
            Self::RawDeflate(decoder) => Ok(decoder.finish()?.bytes),
            Self::Brotli(mut decoder) => {
                decoder.close()?;
                Ok(decoder.get_mut().take())
            }
            Self::DeflateProbe(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated deflate reply",
            )),
        }
    }
}

fn decode_part(decoders: &mut [Option<Decoder>], mut bytes: Vec<u8>) -> io::Result<Vec<u8>> {
    for decoder in decoders {
        let Some(decoder) = decoder.as_mut() else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "decoder state"));
        };
        bytes = decoder.push(&bytes)?;
    }
    Ok(bytes)
}

fn finish_decoders(decoders: &mut [Option<Decoder>]) -> io::Result<Vec<u8>> {
    let mut final_bytes = Vec::new();
    for index in 0..decoders.len() {
        let Some(decoder) = decoders[index].take() else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "decoder state"));
        };
        let mut bytes = decoder.finish()?;
        for decoder in &mut decoders[index + 1..] {
            let Some(decoder) = decoder.as_mut() else {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "decoder state"));
            };
            bytes = decoder.push(&bytes)?;
        }
        if bytes.len() > MAX_DECODED_REPLY.saturating_sub(final_bytes.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "decoded reply limit",
            ));
        }
        final_bytes.extend(bytes);
    }
    Ok(final_bytes)
}

pub(super) fn body_stream(
    response: reqwest::Response,
    coding: Coding,
) -> BoxStream<'static, Result<Bytes, io::Error>> {
    let raw = response.bytes_stream().map_err(io::Error::other).boxed();
    if matches!(coding, Coding::Identity | Coding::Unsupported) {
        return raw;
    }
    let decoders: Vec<_> = coding
        .decoder_layers()
        .into_iter()
        .map(|codec| Some(Decoder::new(codec)))
        .collect();
    futures_util::stream::unfold(
        (raw, decoders, 0_usize, false),
        |(mut raw, mut decoders, mut total, done)| async move {
            if done {
                return None;
            }
            loop {
                let (bytes, finished) = match raw.next().await {
                    Some(Ok(bytes)) => (decode_part(&mut decoders, bytes.to_vec()), false),
                    Some(Err(error)) => (Err(error), true),
                    None => (finish_decoders(&mut decoders), true),
                };
                let result = bytes.and_then(|bytes| {
                    if bytes.len() > MAX_DECODED_REPLY.saturating_sub(total) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "decoded reply limit",
                        ));
                    }
                    total += bytes.len();
                    Ok(bytes)
                });
                match result {
                    Ok(bytes) if bytes.is_empty() => {
                        if finished {
                            return None;
                        }
                    }
                    Ok(bytes) => {
                        return Some((Ok(Bytes::from(bytes)), (raw, decoders, total, finished)));
                    }
                    Err(error) => return Some((Err(error), (raw, decoders, total, true))),
                }
            }
        },
    )
    .boxed()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Codec, Decoder};
    use std::io::Write as _;

    #[test]
    fn zlib_and_raw_deflate_decode_with_the_header_split_across_bytes() {
        let body = b"data: {}\n\n";
        for raw in [false, true] {
            let encoded = if raw {
                let mut writer =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
                writer.write_all(body).unwrap();
                writer.finish().unwrap()
            } else {
                let mut writer =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
                writer.write_all(body).unwrap();
                writer.finish().unwrap()
            };
            let mut decoder = Decoder::new(Codec::Deflate);
            let mut output = Vec::new();
            for byte in &encoded {
                output.extend(decoder.push(std::slice::from_ref(byte)).unwrap());
            }
            output.extend(decoder.finish().unwrap());
            assert_eq!(output, body);
        }
    }
}
