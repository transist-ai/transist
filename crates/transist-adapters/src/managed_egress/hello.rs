// SPDX-License-Identifier: MPL-2.0
//! Check the first TLS ClientHello before the broker resolves the name.

use std::collections::HashSet;

use tls_parser::{
    TlsCompressionID, TlsHandshakeType, TlsRecordType, parse_tls_handshake_client_hello,
    parse_tls_record_header,
};
use transist_protocol::network_policy::is_managed_dns_name;

/// Maximum buffered wire bytes, including all TLS record headers.
pub(super) const MAX_HELLO: usize = 65536;
const RECORD_HEADER_LEN: usize = 5;
const MAX_PLAINTEXT: usize = 1 << 14;
const HANDSHAKE_HEADER_LEN: usize = 4;

const SERVER_NAME: u16 = 0;
const EARLY_DATA: u16 = 42;
const ECH_OUTER_EXTENSIONS: u16 = 0xfd00;
const ENCRYPTED_CLIENT_HELLO: u16 = 0xfe0d;
const ENCRYPTED_SERVER_NAME: u16 = 0xffce;

/// Returns `Ok(false)` when more wire bytes are needed and `Ok(true)` when
/// the buffer contains exactly one matching ClientHello. An error denies it.
pub(super) fn check(bytes: &[u8], name: &str) -> Result<bool, ()> {
    if bytes.len() > MAX_HELLO || !is_managed_dns_name(name) {
        return Err(());
    }

    let mut remaining = bytes;
    let mut handshake = Vec::new();
    loop {
        let payload_start = bytes.len() - remaining.len() + RECORD_HEADER_LEN;
        if payload_start >= MAX_HELLO
            || remaining
                .first()
                .is_some_and(|&kind| kind != TlsRecordType::Handshake.0)
        {
            return Err(());
        }
        if remaining.len() < RECORD_HEADER_LEN {
            return Ok(false);
        }

        let (payload, header) = parse_tls_record_header(remaining).map_err(|_| ())?;
        let len = usize::from(header.len);
        if !matches!(header.version.0, 0x0301..=0x0303)
            || !(1..=MAX_PLAINTEXT).contains(&len)
            || payload_start + len > MAX_HELLO
        {
            return Err(());
        }
        let Some((fragment, rest)) = payload.split_at_checked(len) else {
            return Ok(false);
        };
        handshake.extend_from_slice(fragment);
        remaining = rest;

        if handshake[0] != TlsHandshakeType::ClientHello.0 {
            return Err(());
        }
        let [_, high, middle, low, ..] = handshake.as_slice() else {
            continue;
        };
        let message_len =
            HANDSHAKE_HEADER_LEN + u32::from_be_bytes([0, *high, *middle, *low]) as usize;
        let missing = message_len.checked_sub(handshake.len()).ok_or(())?;
        if missing == 0 {
            if !remaining.is_empty() {
                return Err(());
            }
            check_message(&handshake[HANDSHAKE_HEADER_LEN..], name)?;
            return Ok(true);
        }
        if payload_start + len + missing + RECORD_HEADER_LEN > MAX_HELLO {
            return Err(());
        }
    }
}

fn check_message(body: &[u8], name: &str) -> Result<(), ()> {
    let (rest, hello) = parse_tls_handshake_client_hello(body).map_err(|_| ())?;
    if !rest.is_empty()
        || !matches!(hello.version.0, 0x0301..=0x0303)
        || hello.ciphers.is_empty()
        || !hello.comp.contains(&TlsCompressionID::Null)
    {
        return Err(());
    }

    // Check extension framing directly. The library's SNI parser can skip bytes
    // left inside a declared list or after it.
    let mut extensions = hello.ext.ok_or(())?;
    let mut seen = HashSet::new();
    while !extensions.is_empty() {
        let [type_high, type_low, len_high, len_low, rest @ ..] = extensions else {
            return Err(());
        };
        let kind = u16::from_be_bytes([*type_high, *type_low]);
        let len = usize::from(u16::from_be_bytes([*len_high, *len_low]));
        let (data, rest) = rest.split_at_checked(len).ok_or(())?;
        if !seen.insert(kind) {
            return Err(());
        }
        match kind {
            SERVER_NAME => check_sni(data, name)?,
            EARLY_DATA | ECH_OUTER_EXTENSIONS | ENCRYPTED_CLIENT_HELLO | ENCRYPTED_SERVER_NAME => {
                return Err(());
            }
            _ => {}
        }
        extensions = rest;
    }
    seen.contains(&SERVER_NAME).then_some(()).ok_or(())
}

fn check_sni(data: &[u8], name: &str) -> Result<(), ()> {
    let [list_high, list_low, 0, name_high, name_low, host @ ..] = data else {
        return Err(());
    };
    let list_len = usize::from(u16::from_be_bytes([*list_high, *list_low]));
    let name_len = usize::from(u16::from_be_bytes([*name_high, *name_low]));
    if list_len != data.len() - 2
        || name_len != host.len()
        || !host.eq_ignore_ascii_case(name.as_bytes())
    {
        return Err(());
    }
    Ok(())
}

#[cfg(test)]
#[path = "hello_tests.rs"]
mod tests;

/// Builds a complete TLS 1.2 ClientHello record with one SNI entry.
#[cfg(test)]
pub(super) fn fixture(name: &str) -> Vec<u8> {
    tests::client_hello(name, &[])
}
