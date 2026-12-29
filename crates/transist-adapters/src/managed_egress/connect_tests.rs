// SPDX-License-Identifier: MPL-2.0

use base64::{Engine as _, engine::general_purpose::STANDARD};

use super::connect::{Reject, parse};

const PASSWORD: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_PASSWORD: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const TARGET: &str = "api.example.com:443";

fn allowed_pairs() -> [(String, u16); 2] {
    [
        ("other.example.com".to_owned(), 8443),
        ("api.example.com".to_owned(), 443),
    ]
}

fn basic(username: &str, password: &str) -> String {
    format!(
        "Basic {}",
        STANDARD.encode(format!("{username}:{password}"))
    )
}

fn connect_request(target: &str, headers: &str) -> String {
    format!("CONNECT {target} HTTP/1.1\r\n{headers}\r\n")
}

fn request(target: &str, host: &str, password: &str, extra_headers: &str) -> String {
    let authorization = basic("transist", password);
    connect_request(
        target,
        &format!("Host: {host}\r\nProxy-Authorization: {authorization}\r\n{extra_headers}"),
    )
}

#[test]
fn managed_connect_waits_for_the_complete_request() {
    let pairs = allowed_pairs();
    let complete = request(TARGET, TARGET, PASSWORD, "");
    let bytes = complete.as_bytes();

    for len in 0..bytes.len() {
        assert_eq!(
            parse(&bytes[..len], PASSWORD, &pairs),
            Ok(None),
            "prefix length {len}"
        );
    }

    assert_eq!(parse(bytes, PASSWORD, &pairs), Ok(Some(1)));
}

#[test]
fn managed_connect_enforces_the_header_byte_limit() {
    let pairs = allowed_pairs();
    let limit = 8 * 1024;
    let empty_padding = request(TARGET, TARGET, PASSWORD, "X-Padding: \r\n");
    let padding = "a".repeat(limit - empty_padding.len());
    let at_limit = request(
        TARGET,
        TARGET,
        PASSWORD,
        &format!("X-Padding: {padding}\r\n"),
    );
    let over_limit = request(
        TARGET,
        TARGET,
        PASSWORD,
        &format!("X-Padding: {padding}a\r\n"),
    );

    assert_eq!(at_limit.len(), limit);
    assert_eq!(over_limit.len(), limit + 1);
    assert_eq!(
        parse(&at_limit.as_bytes()[..limit - 1], PASSWORD, &pairs),
        Ok(None)
    );
    assert_eq!(parse(at_limit.as_bytes(), PASSWORD, &pairs), Ok(Some(1)));
    assert_eq!(
        parse(over_limit.as_bytes(), PASSWORD, &pairs),
        Err(Reject::Malformed)
    );

    let oversized_fragment = format!("{}{}", &at_limit[..limit - 4], "aaaaa");
    assert_eq!(
        parse(&oversized_fragment.as_bytes()[..limit], PASSWORD, &pairs),
        Err(Reject::Malformed)
    );
    assert_eq!(
        parse(oversized_fragment.as_bytes(), PASSWORD, &pairs),
        Err(Reject::Malformed)
    );
}

#[test]
fn managed_connect_enforces_the_header_field_limit() {
    let pairs = allowed_pairs();
    let extra_headers: String = (0..30)
        .map(|index| format!("X-Test-{index}: a\r\n"))
        .collect();
    let at_limit = request(TARGET, TARGET, PASSWORD, &extra_headers);
    let over_limit = request(
        TARGET,
        TARGET,
        PASSWORD,
        &format!("{extra_headers}X-Extra: a\r\n"),
    );

    assert_eq!(parse(at_limit.as_bytes(), PASSWORD, &pairs), Ok(Some(1)));
    assert_eq!(
        parse(over_limit.as_bytes(), PASSWORD, &pairs),
        Err(Reject::Malformed)
    );
}

#[test]
fn managed_connect_rejects_missing_or_invalid_credentials() {
    let pairs = allowed_pairs();
    let wrong_user = basic("wrong-user", PASSWORD);
    let wrong_password = basic("transist", OTHER_PASSWORD);
    let no_separator = format!("Basic {}", STANDARD.encode(PASSWORD));
    let origin_authorization = basic("transist", PASSWORD);
    let credentials = [
        ("missing", String::new()),
        (
            "origin authorization",
            format!("Authorization: {origin_authorization}\r\n"),
        ),
        (
            "unsupported scheme",
            "Proxy-Authorization: Bearer fake\r\n".to_owned(),
        ),
        (
            "invalid base64",
            "Proxy-Authorization: Basic !!!\r\n".to_owned(),
        ),
        (
            "missing separator",
            format!("Proxy-Authorization: {no_separator}\r\n"),
        ),
        (
            "wrong username",
            format!("Proxy-Authorization: {wrong_user}\r\n"),
        ),
        (
            "wrong password",
            format!("Proxy-Authorization: {wrong_password}\r\n"),
        ),
    ];

    for (label, headers) in credentials {
        let input = connect_request(TARGET, &format!("Host: {TARGET}\r\n{headers}"));
        assert_eq!(
            parse(input.as_bytes(), PASSWORD, &pairs),
            Err(Reject::Authentication),
            "{label}"
        );
    }
}

#[test]
fn managed_connect_binds_credentials_to_the_invocation() {
    let pairs = allowed_pairs();
    let first = request(TARGET, TARGET, PASSWORD, "");
    let second = request(TARGET, TARGET, OTHER_PASSWORD, "");

    assert_eq!(parse(first.as_bytes(), PASSWORD, &pairs), Ok(Some(1)));
    assert_eq!(
        parse(second.as_bytes(), OTHER_PASSWORD, &pairs),
        Ok(Some(1))
    );
    assert_eq!(
        parse(first.as_bytes(), OTHER_PASSWORD, &pairs),
        Err(Reject::Authentication)
    );
    assert_eq!(
        parse(second.as_bytes(), PASSWORD, &pairs),
        Err(Reject::Authentication)
    );
}

#[test]
fn managed_connect_requires_one_matching_host_and_one_proxy_authorization() {
    let pairs = allowed_pairs();
    let authorization = basic("transist", PASSWORD);
    let auth = format!("Proxy-Authorization: {authorization}\r\n");
    let cases = [
        ("missing host", auth.clone()),
        (
            "wrong host name",
            format!("Host: other.example.com:443\r\n{auth}"),
        ),
        (
            "wrong host port",
            format!("Host: api.example.com:8443\r\n{auth}"),
        ),
        (
            "missing host port",
            format!("Host: api.example.com\r\n{auth}"),
        ),
        (
            "duplicate host",
            format!("Host: {TARGET}\r\nhOsT: {TARGET}\r\n{auth}"),
        ),
        (
            "duplicate credentials",
            format!("Host: {TARGET}\r\n{auth}pRoXy-AuThOrIzAtIoN: {authorization}\r\n"),
        ),
        (
            "folded host",
            format!("Host: {TARGET}\r\n\tcontinued\r\n{auth}"),
        ),
        (
            "folded credentials",
            format!("Host: {TARGET}\r\n{auth}\tcontinued\r\n"),
        ),
        (
            "folded extra field",
            format!("Host: {TARGET}\r\n{auth}X-Test: value\r\n continued\r\n"),
        ),
    ];

    for (label, headers) in cases {
        let input = connect_request(TARGET, &headers);
        assert_eq!(
            parse(input.as_bytes(), PASSWORD, &pairs),
            Err(Reject::Malformed),
            "{label}"
        );
    }
}

#[test]
fn managed_connect_rejects_body_framing() {
    let pairs = allowed_pairs();
    for headers in [
        "Content-Length: 0\r\n",
        "Content-Length: 1\r\n",
        "Transfer-Encoding: chunked\r\n",
        "Transfer-Encoding: identity\r\n",
        "Trailer: X-Test\r\n",
        "Expect: 100-continue\r\n",
        "Content-Length: 0\r\nTransfer-Encoding: chunked\r\n",
    ] {
        let input = request(TARGET, TARGET, PASSWORD, headers);
        assert_eq!(
            parse(input.as_bytes(), PASSWORD, &pairs),
            Err(Reject::Malformed),
            "{headers:?}"
        );
    }
}

#[test]
fn managed_connect_rejects_invalid_authority_syntax() {
    let pairs = allowed_pairs();
    for target in [
        "api.example.com",
        "api.example.com:",
        "api.example.com:0",
        "api.example.com:0443",
        "api.example.com:+443",
        "api.example.com:443x",
        "api.example.com:65536",
        "https://api.example.com:443",
        "api.example.com:443/path",
        "user@api.example.com:443",
        "127.0.0.1:443",
        "[::1]:443",
        "api.example.com.:443",
    ] {
        let input = request(target, target, PASSWORD, "");
        assert_eq!(
            parse(input.as_bytes(), PASSWORD, &pairs),
            Err(Reject::Malformed),
            "{target}"
        );
    }
}

#[test]
fn managed_connect_requires_an_exact_allowed_host_port_pair() {
    let pairs = allowed_pairs();
    for target in [
        "api.example.com:8443",
        "other.example.com:443",
        "api.example.com:65535",
    ] {
        let input = request(target, target, PASSWORD, "");
        assert_eq!(
            parse(input.as_bytes(), PASSWORD, &pairs),
            Err({
                let (host, port) = target.split_once(':').unwrap();
                Reject::Authority(host.into(), port.parse().unwrap())
            }),
            "{target}"
        );
    }
}

#[test]
fn managed_connect_rejects_invalid_request_lines() {
    let pairs = allowed_pairs();
    let valid = request(TARGET, TARGET, PASSWORD, "");
    for (label, input) in [
        ("method", valid.replacen("CONNECT", "GET", 1)),
        ("HTTP/1.0", valid.replacen("HTTP/1.1", "HTTP/1.0", 1)),
        ("HTTP/2", valid.replacen("HTTP/1.1", "HTTP/2.0", 1)),
        ("bare LF", valid.replace("\r\n", "\n")),
        ("mixed line endings", valid.replacen("\r\n", "\n", 1)),
    ] {
        assert_eq!(
            parse(input.as_bytes(), PASSWORD, &pairs),
            Err(Reject::Malformed),
            "{label}"
        );
    }
}

#[test]
fn managed_connect_rejects_bytes_after_the_header() {
    let pairs = allowed_pairs();
    let valid = request(TARGET, TARGET, PASSWORD, "");
    for trailing in ["x", "\r\n", valid.as_str()] {
        let input = format!("{valid}{trailing}");
        assert_eq!(
            parse(input.as_bytes(), PASSWORD, &pairs),
            Err(Reject::Malformed)
        );
    }
}

#[test]
fn managed_connect_error_responses_use_fixed_status_and_do_not_echo_input() {
    let pairs = allowed_pairs();
    let target = "private-destination.example.com:443";
    let extra_headers = "X-Test: private-header-value\r\n";
    let authorization = basic("transist", PASSWORD);
    let encoded = authorization.strip_prefix("Basic ").unwrap();
    let denied = request(target, target, PASSWORD, extra_headers);
    let malformed = format!("{denied}private-trailing-data");

    for (input, password, expected, status) in [
        (&malformed, PASSWORD, Reject::Malformed, "400"),
        (&denied, OTHER_PASSWORD, Reject::Authentication, "407"),
        (
            &denied,
            PASSWORD,
            Reject::Authority("private-destination.example.com".into(), 443),
            "403",
        ),
    ] {
        let reject = parse(input.as_bytes(), password, &pairs).unwrap_err();
        assert_eq!(reject, expected);
        let response = std::str::from_utf8(reject.response()).unwrap();
        assert_eq!(response.split_ascii_whitespace().nth(1), Some(status));
        assert!(
            response
                .split("\r\n")
                .any(|line| line.eq_ignore_ascii_case("Connection: close"))
        );

        for marker in [
            target,
            PASSWORD,
            OTHER_PASSWORD,
            encoded,
            "private-header-value",
            "private-trailing-data",
        ] {
            assert!(!response.contains(marker), "response echoed request data");
        }
    }
}
