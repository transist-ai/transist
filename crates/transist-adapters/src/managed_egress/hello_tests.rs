// SPDX-License-Identifier: MPL-2.0

use super::{
    EARLY_DATA, ECH_OUTER_EXTENSIONS, ENCRYPTED_CLIENT_HELLO, ENCRYPTED_SERVER_NAME, MAX_HELLO,
    MAX_PLAINTEXT, RECORD_HEADER_LEN, SERVER_NAME, check, fixture,
};

const NAME: &str = "example.com";

fn vector(data: &[u8]) -> Vec<u8> {
    let mut bytes = u16::try_from(data.len()).unwrap().to_be_bytes().to_vec();
    bytes.extend_from_slice(data);
    bytes
}

fn record(fragment: &[u8]) -> Vec<u8> {
    let mut bytes = vec![22, 3, 1];
    bytes.extend(vector(fragment));
    bytes
}

fn extension(kind: u16, data: &[u8]) -> Vec<u8> {
    let mut bytes = kind.to_be_bytes().to_vec();
    bytes.extend(vector(data));
    bytes
}

fn host_entry(name: &str) -> Vec<u8> {
    let mut bytes = vec![0];
    bytes.extend(vector(name.as_bytes()));
    bytes
}

fn handshake(extensions: &[u8]) -> Vec<u8> {
    let mut body = vec![3, 3];
    body.extend([0; 32]);
    // Empty session ID, one cipher suite, and null compression.
    body.extend([0, 0, 2, 0, 0x9c, 1, 0]);
    body.extend(vector(extensions));
    let len = u32::try_from(body.len()).unwrap().to_be_bytes();
    let mut message = vec![1, len[1], len[2], len[3]];
    message.extend(body);
    message
}

pub(super) fn client_hello(name: &str, extra_extensions: &[u8]) -> Vec<u8> {
    let mut extensions = extension(SERVER_NAME, &vector(&host_entry(name)));
    extensions.extend_from_slice(extra_extensions);
    record(&handshake(&extensions))
}

#[test]
fn managed_hello_matches_only_the_approved_dns_name() {
    assert_eq!(check(&fixture(NAME), NAME), Ok(true));
    assert_eq!(check(&fixture("Example.COM"), NAME), Ok(true));
    for rejected in ["other.com", "example.com.", "www.example.com", "127.0.0.1"] {
        assert_eq!(check(&fixture(rejected), NAME), Err(()));
    }
    assert_eq!(check(&record(&handshake(&[])), NAME), Err(()));
}

#[test]
fn managed_hello_accepts_all_prefixes_and_record_split_points() {
    let whole = fixture(NAME);
    for prefix in 0..whole.len() {
        assert_eq!(check(&whole[..prefix], NAME), Ok(false), "prefix {prefix}");
    }
    let message = &whole[RECORD_HEADER_LEN..];
    for split in 1..message.len() {
        let mut wire = record(&message[..split]);
        let first = wire.len();
        wire.extend(record(&message[split..]));
        for prefix in first..wire.len() {
            assert_eq!(
                check(&wire[..prefix], NAME),
                Ok(false),
                "split {split}, prefix {prefix}"
            );
        }
        assert_eq!(check(&wire, NAME), Ok(true), "split {split}");
    }
}

#[test]
fn managed_hello_rejects_bad_record_and_handshake_headers() {
    let message = fixture(NAME);
    for (offset, value) in [(0, 23), (2, 0), (3, 0x40), (5, 2), (6, 1), (8, 0)] {
        let mut bad = message.clone();
        bad[offset] = value;
        assert_eq!(check(&bad, NAME), Err(()), "offset {offset}");
    }

    assert_eq!(check(&record(&[]), NAME), Err(()));
    let mut interrupted = record(&message[RECORD_HEADER_LEN..RECORD_HEADER_LEN + 10]);
    interrupted.extend([20, 3, 3, 0, 1, 1]);
    assert_eq!(check(&interrupted, NAME), Err(()));
}

#[test]
fn managed_hello_rejects_trailing_bytes_in_or_after_the_final_record() {
    let mut outside = fixture(NAME);
    outside.push(22);
    assert_eq!(check(&outside, NAME), Err(()));

    let mut fragment = fixture(NAME)[RECORD_HEADER_LEN..].to_vec();
    fragment.extend([0, 0, 0, 0]);
    assert_eq!(check(&record(&fragment), NAME), Err(()));
}

#[test]
fn managed_hello_checks_extension_block_and_entry_lengths() {
    let sni = extension(SERVER_NAME, &vector(&host_entry(NAME)));
    let mut truncated = sni.clone();
    truncated.pop();
    assert_eq!(check(&record(&handshake(&truncated)), NAME), Err(()));

    let mut dangling = sni.clone();
    dangling.push(0);
    assert_eq!(check(&record(&handshake(&dangling)), NAME), Err(()));

    // Keep the handshake and record lengths correct while changing the
    // declared extensions block length inside the ClientHello.
    let mut message = handshake(&sni);
    let extensions_len_low = message.len() - sni.len() - 1;
    for length in [sni.len() - 1, sni.len() + 1] {
        message[extensions_len_low] = u8::try_from(length).unwrap();
        assert_eq!(check(&record(&message), NAME), Err(()));
    }
}

#[test]
fn managed_hello_requires_one_sni_extension_with_one_dns_entry() {
    let host = host_entry(NAME);
    let duplicate = extension(SERVER_NAME, &vector(&host));
    assert_eq!(check(&client_hello(NAME, &duplicate), NAME), Err(()));

    let mut wrong_type = host.clone();
    wrong_type[0] = 1;
    let mut two_names = host.clone();
    two_names.extend(host_entry("other.com"));
    let mut wrong_host_len = host.clone();
    wrong_host_len[2] -= 1;
    let mut wrong_list_len = vector(&host);
    wrong_list_len[1] -= 1;
    let mut trailing_byte = vector(&host);
    trailing_byte.push(0);

    for data in [
        vector(&[]),
        vector(&wrong_type),
        vector(&two_names),
        vector(&wrong_host_len),
        wrong_list_len,
        trailing_byte,
    ] {
        let ext = extension(SERVER_NAME, &data);
        assert_eq!(check(&record(&handshake(&ext)), NAME), Err(()));
    }
}

#[test]
fn managed_hello_rejects_early_data_and_encrypted_names() {
    for kind in [
        EARLY_DATA,
        ECH_OUTER_EXTENSIONS,
        ENCRYPTED_CLIENT_HELLO,
        ENCRYPTED_SERVER_NAME,
    ] {
        let wire = client_hello(NAME, &extension(kind, &[]));
        assert_eq!(check(&wire, NAME), Err(()), "type {kind:#06x}");
    }
}

#[test]
fn managed_hello_bounds_wire_bytes_across_records() {
    let mut extensions = extension(SERVER_NAME, &vector(&host_entry(NAME)));
    let padding_len = MAX_HELLO - 4 * RECORD_HEADER_LEN - handshake(&extensions).len() - 4;
    extensions.extend(extension(21, &vec![0; padding_len]));
    let message = handshake(&extensions);
    let wire: Vec<_> = message.chunks(MAX_PLAINTEXT).flat_map(record).collect();
    assert_eq!(wire.len(), MAX_HELLO);
    assert_eq!(check(&wire[..wire.len() - 1], NAME), Ok(false));
    assert_eq!(check(&wire, NAME), Ok(true));

    // One extra record header puts the same ClientHello over the cap.
    let mut too_large = record(&message[..1]);
    too_large.extend(message[1..].chunks(MAX_PLAINTEXT).flat_map(record));
    assert_eq!(too_large.len(), MAX_HELLO + RECORD_HEADER_LEN);
    assert_eq!(check(&too_large[..MAX_HELLO], NAME), Err(()));
    assert_eq!(check(&too_large, NAME), Err(()));
}
