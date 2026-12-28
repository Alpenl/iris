use std::io::{Cursor, Read};
use std::time::Instant;

use iris_api::v2::ErrorCode;

use super::{
    Connection, Headers, RawRequest, ReceiveError, Response, io_error,
    parse_content_length_headers, unique_strict_header,
};
use iris_base::net::http_client::{ChunkedReader, HttpBody};

fn allows_keep_alive(version: Option<u8>, headers: &Headers) -> bool {
    if version != Some(1) {
        return false;
    }
    !headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("connection")
            && value
                .split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("close"))
    })
}

pub(super) fn receive(
    mut connection: Connection,
    request: &RawRequest,
    deadline: Instant,
) -> Result<Response, ReceiveError> {
    connection
        .transport
        .set_body_deadline(Some(deadline))
        .map_err(|e| ReceiveError::Error(io_error(e, &connection.grant, &connection.cancel)))?;
    let (version, status, headers, prefix) = head(&mut connection, deadline)?;
    if let Some(jar) = &request.cookies {
        jar.receive(&request.url, &headers)
            .map_err(ReceiveError::Error)?;
    }
    // RFC 9110 §9.3.2 / RFC 9112 §6.3: HEAD, 204, and 304 responses never carry
    // a message body regardless of Content-Length or Transfer-Encoding headers.
    let header_only = request.method == "HEAD" || matches!(status, 204 | 304);
    let (content_len, had_duplicate_cl) =
        parse_content_length_headers(&headers).map_err(ReceiveError::Error)?;
    let transfer =
        unique_strict_header(&headers, "transfer-encoding").map_err(ReceiveError::Error)?;
    let te_and_cl = transfer.is_some() && content_len.is_some();
    if te_and_cl && !header_only {
        log::warn!("raw http invalid argument: reason=te_and_cl_conflict status={status}");
        return Err(ReceiveError::Error(ErrorCode::InvalidArgument));
    }
    if transfer.is_some_and(|v| !v.eq_ignore_ascii_case("chunked")) {
        return Err(ReceiveError::Error(ErrorCode::Unsupported));
    }
    // Never recycle a socket after ambiguous TE+CL on a header-only response or
    // duplicate Content-Length headers, eliminating any keep-alive desync risk.
    let keep_alive_meta = if !te_and_cl && !had_duplicate_cl && allows_keep_alive(version, &headers)
    {
        connection.pool_meta.take()
    } else {
        None
    };
    let empty_body = header_only || (transfer.is_none() && content_len == Some(0));
    if empty_body {
        if let Some(meta) = keep_alive_meta
            && prefix.is_empty()
            && connection.grant.check_live().is_ok()
            && !connection.cancel.is_cancelled()
        {
            drop(connection.registration);
            connection.grant.return_pooled(
                &meta.url,
                meta.proxy,
                connection.transport,
                meta.peer_addr,
            );
        }
        return Ok(Response {
            status,
            url: request.url.clone(),
            headers,
            body: super::ResponseBody::Network(HttpBody::Empty),
            grant: connection.grant,
            cancel: connection.cancel,
            _registration: None,
            keep_alive: None,
        });
    }
    let chained = Cursor::new(prefix).chain(connection.transport);
    let (body, keep_alive) = if transfer.is_some() {
        (
            HttpBody::Chunked(Box::new(ChunkedReader::new(chained))),
            keep_alive_meta,
        )
    } else if let Some(len) = content_len {
        (HttpBody::Fixed(chained, len), keep_alive_meta)
    } else {
        (HttpBody::CloseDelimited(chained), None)
    };
    Ok(Response {
        status,
        url: request.url.clone(),
        headers,
        body: super::ResponseBody::Network(body),
        grant: connection.grant,
        cancel: connection.cancel,
        _registration: Some(connection.registration),
        keep_alive,
    })
}

fn head(
    conn: &mut Connection,
    deadline: Instant,
) -> Result<(Option<u8>, u16, Headers, Vec<u8>), ReceiveError> {
    let mut raw = Vec::with_capacity(4096);
    let mut start = 0;
    let mut scan = 0;
    let mut informational = 0;
    loop {
        conn.grant.check_live().map_err(ReceiveError::Error)?;
        if conn.cancel.is_cancelled() {
            return Err(ReceiveError::Error(ErrorCode::Cancelled));
        }
        if Instant::now() >= deadline {
            return Err(ReceiveError::Error(ErrorCode::Timeout));
        }
        let Some(at) = raw[scan..].windows(4).position(|w| w == b"\r\n\r\n") else {
            if raw.len() >= 65536 {
                return Err(ReceiveError::Error(ErrorCode::QuotaExceeded));
            }
            scan = raw.len().saturating_sub(3).max(start);
            let mut buf = [0; 4096];
            let cap = buf.len().min(65536 - raw.len());
            let n = match conn.transport.read(&mut buf[..cap]) {
                Ok(n) => n,
                Err(e) => {
                    let code = io_error(e, &conn.grant, &conn.cancel);
                    if conn.reused && raw.is_empty() && code == ErrorCode::IoError {
                        return Err(ReceiveError::StalePooled);
                    }
                    return Err(ReceiveError::Error(code));
                }
            };
            if n == 0 {
                if conn.reused && raw.is_empty() {
                    return Err(ReceiveError::StalePooled);
                }
                return Err(ReceiveError::Error(ErrorCode::IoError));
            }
            raw.extend_from_slice(&buf[..n]);
            continue;
        };
        let end = scan + at + 4;
        let mut slots = [httparse::EMPTY_HEADER; 128];
        let mut response = httparse::Response::new(&mut slots);
        let parsed = response.parse(&raw[start..end]).map_err(|err| {
            let reason = match err {
                httparse::Error::HeaderName => "httparse_header_name",
                httparse::Error::HeaderValue => "httparse_header_value",
                httparse::Error::NewLine => "httparse_new_line",
                httparse::Error::Status => "httparse_status",
                httparse::Error::Token => "httparse_token",
                httparse::Error::TooManyHeaders => "httparse_too_many_headers",
                httparse::Error::Version => "httparse_version",
            };
            log::warn!("raw http invalid argument: reason={reason}");
            ReceiveError::Error(ErrorCode::InvalidArgument)
        })?;
        if !parsed.is_complete() {
            log::warn!("raw http invalid argument: reason=httparse_incomplete");
            return Err(ReceiveError::Error(ErrorCode::InvalidArgument));
        }
        let status = response.code.ok_or_else(|| {
            log::warn!("raw http invalid argument: reason=missing_status_code");
            ReceiveError::Error(ErrorCode::InvalidArgument)
        })?;
        if (100..200).contains(&status) {
            informational += 1;
            if status == 101 || informational > 8 {
                return Err(ReceiveError::Error(ErrorCode::Unsupported));
            }
            start = end;
            scan = end;
            continue;
        }
        if !(200..=599).contains(&status) {
            log::warn!("raw http invalid argument: reason=invalid_status_code status={status}");
            return Err(ReceiveError::Error(ErrorCode::InvalidArgument));
        }
        let mut headers = Vec::with_capacity(response.headers.len());
        for header in response.headers {
            if header
                .value
                .iter()
                .any(|&b| b == 0x7f || (b < 0x20 && b != b'\t'))
            {
                log::warn!(
                    "raw http invalid argument: reason=invalid_control_byte status={status}"
                );
                return Err(ReceiveError::Error(ErrorCode::InvalidArgument));
            }
            let value: String = header.value.iter().map(|&b| char::from(b)).collect();
            headers.push((header.name.to_ascii_lowercase(), value));
        }
        return Ok((response.version, status, headers, raw[end..].to_vec()));
    }
}
