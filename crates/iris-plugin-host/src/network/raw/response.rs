use std::io::{Cursor, Read};
use std::time::Instant;

use iris_api::v2::ErrorCode;

use super::{Connection, Headers, RawRequest, ReceiveError, Response, io_error, unique_header};
use iris_base::net::http_client::{ChunkedReader, HttpBody, parse_decimal_u64};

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
    let content_len = unique_header(&headers, "content-length")
        .map_err(ReceiveError::Error)?
        .map(|v| parse_decimal_u64(v).ok_or(ErrorCode::InvalidArgument))
        .transpose()
        .map_err(ReceiveError::Error)?;
    let transfer = unique_header(&headers, "transfer-encoding").map_err(ReceiveError::Error)?;
    if transfer.is_some() && content_len.is_some() {
        return Err(ReceiveError::Error(ErrorCode::InvalidArgument));
    }
    if transfer.is_some_and(|v| !v.eq_ignore_ascii_case("chunked")) {
        return Err(ReceiveError::Error(ErrorCode::Unsupported));
    }
    let keep_alive_meta = if allows_keep_alive(version, &headers) {
        connection.pool_meta.take()
    } else {
        None
    };
    let empty_body = request.method == "HEAD"
        || matches!(status, 204 | 304)
        || (transfer.is_none() && content_len == Some(0));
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
            body: HttpBody::Empty,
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
        body,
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
        if !response
            .parse(&raw[start..end])
            .map_err(|_| ReceiveError::Error(ErrorCode::InvalidArgument))?
            .is_complete()
        {
            return Err(ReceiveError::Error(ErrorCode::InvalidArgument));
        }
        let status = response
            .code
            .ok_or(ReceiveError::Error(ErrorCode::InvalidArgument))?;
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
            return Err(ReceiveError::Error(ErrorCode::InvalidArgument));
        }
        let mut headers = Vec::with_capacity(response.headers.len());
        for header in response.headers {
            if header
                .value
                .iter()
                .any(|&b| b == 0x7f || (b < 0x20 && b != b'\t'))
            {
                return Err(ReceiveError::Error(ErrorCode::InvalidArgument));
            }
            let value: String = header.value.iter().map(|&b| char::from(b)).collect();
            headers.push((header.name.to_ascii_lowercase(), value));
        }
        return Ok((response.version, status, headers, raw[end..].to_vec()));
    }
}
