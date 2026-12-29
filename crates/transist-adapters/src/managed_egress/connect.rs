// SPDX-License-Identifier: MPL-2.0
//! Parse one CONNECT request without opening sockets or retaining client headers.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use subtle::ConstantTimeEq;
use transist_protocol::network_policy::is_managed_dns_name;

pub(super) const MAX_HEADER: usize = 8192;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Reject {
    Malformed,
    Authentication,
    Authority(String, u16),
}

impl Reject {
    /// Returns a fixed response. No request bytes are safe to echo.
    pub(super) fn response(&self) -> &'static [u8] {
        match self {
            Self::Malformed => b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            Self::Authentication => b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"transist\"\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            Self::Authority(..) => b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        }
    }
}

/// Returns the index of the approved pair, or `None` if more bytes are needed.
/// The caller closes the connection after any rejection.
pub(super) fn parse(
    bytes: &[u8],
    password: &str,
    pairs: &[(String, u16)],
) -> Result<Option<usize>, Reject> {
    if bytes.len() > MAX_HEADER || bytes.first().is_some_and(|b| *b != b'C') {
        return Err(Reject::Malformed);
    }
    // httparse also accepts LF and leading empty lines. Require strict CRLF.
    if bytes.windows(2).any(|w| {
        (w[1] == b'\n' && w[0] != b'\r')
            || (w[0] == b'\r' && w[1] != b'\n')
            || (w[0] == b'\n' && matches!(w[1], b' ' | b'\t'))
    }) {
        return Err(Reject::Malformed);
    }
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut request = httparse::Request::new(&mut headers);
    match request.parse(bytes).map_err(|_| Reject::Malformed)? {
        httparse::Status::Partial if bytes.len() < MAX_HEADER => return Ok(None),
        httparse::Status::Complete(n) if n == bytes.len() => {}
        _ => return Err(Reject::Malformed),
    }
    if request.method != Some("CONNECT") || request.version != Some(1) {
        return Err(Reject::Malformed);
    }
    let target = request.path.ok_or(Reject::Malformed)?;
    let (name, port) = target.rsplit_once(':').ok_or(Reject::Malformed)?;
    if !is_managed_dns_name(name)
        || port.starts_with('0')
        || !port.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(Reject::Malformed);
    }
    let port = port.parse::<u16>().map_err(|_| Reject::Malformed)?;
    let mut host = None;
    let mut auth = None;
    for header in request.headers {
        let name = header.name;
        if name.eq_ignore_ascii_case("host") {
            if host.replace(header.value).is_some() {
                return Err(Reject::Malformed);
            }
        } else if name.eq_ignore_ascii_case("proxy-authorization") {
            if auth.replace(header.value).is_some() {
                return Err(Reject::Malformed);
            }
        } else if [
            "content-length",
            "transfer-encoding",
            "trailer",
            "expect",
            "upgrade",
        ]
        .iter()
        .any(|field| name.eq_ignore_ascii_case(field))
        {
            return Err(Reject::Malformed);
        }
    }
    if host != Some(target.as_bytes()) {
        return Err(Reject::Malformed);
    }
    let auth = auth.ok_or(Reject::Authentication)?;
    let expected = STANDARD.encode(format!("transist:{password}"));
    if password.len() != 64
        || !password
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || !auth
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"Basic "))
        || !bool::from(auth[6..].ct_eq(expected.as_bytes()))
    {
        return Err(Reject::Authentication);
    }
    pairs
        .iter()
        .position(|(h, p)| h == name && *p == port)
        .map(Some)
        .ok_or_else(|| Reject::Authority(name.to_owned(), port))
}
