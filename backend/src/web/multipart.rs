use std::{error::Error, pin::Pin};

use axum::{
    RequestExt,
    body::Bytes,
    extract::Request,
    http::{StatusCode, header},
};
use futures_lite::{Stream, StreamExt};
use http_body_util::LengthLimitError;
use s3s_multipart::{Boundary, Error as ParseError, parse_content_disposition};

use super::error::{ApiError, Result};

const MAX_HEADER_BYTES: usize = 8 * 1024;

type Input = Pin<Box<dyn Stream<Item = std::result::Result<Bytes, ParseError>> + Send>>;
pub(crate) type Multipart = s3s_multipart::Multipart<Input>;
pub(crate) type Part<'a> = s3s_multipart::Part<'a, Input>;

pub(crate) fn open(request: Request) -> Result<Multipart> {
    let invalid = || ApiError::invalid("Send the manifest and files as multipart form data.");
    let content_type: mime::Mime = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .filter(|value: &mime::Mime| {
            value.type_() == mime::MULTIPART && value.subtype() == mime::FORM_DATA
        })
        .ok_or_else(invalid)?;
    let boundary = content_type.get_param(mime::BOUNDARY).ok_or_else(invalid)?;
    let boundary = Boundary::new(boundary.as_str().as_bytes()).map_err(|_| invalid())?;
    let stream = async_stream::try_stream! {
        let mut body = request.into_limited_body().into_data_stream();
        let mut tail = [0; 2];
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(ParseError::stream_read_failed)?;
            match chunk.as_ref() {
                [] => continue,
                [byte] => tail = [tail[1], *byte],
                bytes => tail.copy_from_slice(&bytes[bytes.len() - 2..]),
            }
            yield chunk;
        }
        // RFC 2046 permits EOF immediately after a complete closing delimiter.
        // Supply the parser's expected line ending only after clean body EOF.
        if tail != *b"\r\n" {
            yield Bytes::from_static(b"\r\n");
        }
    };
    Ok(Multipart::new(
        Box::pin(stream),
        &boundary,
        MAX_HEADER_BYTES,
    ))
}

pub(crate) async fn part_name(part: &mut Part<'_>) -> Result<String> {
    let mut name = None;
    while let Some(header) = part.next_header().await.map_err(parse_error)? {
        if header.name.eq_ignore_ascii_case("content-disposition") {
            if name.is_some() {
                return Err(ApiError::invalid(
                    "A multipart part has duplicate content disposition headers.",
                ));
            }
            name = Some(
                parse_content_disposition(header.value)
                    .and_then(|disposition| disposition.name)
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .ok_or_else(|| ApiError::invalid("A multipart part needs a valid field name."))?
                    .to_owned(),
            );
        }
    }
    name.ok_or_else(|| ApiError::invalid("A multipart part needs a valid field name."))
}

pub(crate) fn parse_error(error: ParseError) -> ApiError {
    match error {
        ParseError::HeaderSizeExceeded { .. } => {
            ApiError::limit("The multipart part headers exceed the size limit.")
        }
        ParseError::StreamReadFailed(source) => {
            if std::iter::successors(Some(source.as_ref() as &dyn Error), |&error| error.source())
                .any(|error| error.is::<LengthLimitError>())
            {
                return ApiError::limit("The multipart request exceeds the upload limit.");
            }
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "upload_interrupted",
                "The upload connection was interrupted.",
            )
            .retryable()
        }
        _ => ApiError::invalid("The multipart upload is incomplete or malformed."),
    }
}
