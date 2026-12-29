#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""APP and MCP child for the native managed execution tests."""

import base64
import errno
import json
import os
import re
import signal
import socket
import sys
from urllib.parse import urlsplit


signal.alarm(12)
role, mode, direct_port = sys.argv[1:]
proxy_keys = {name for name in os.environ if name.lower().endswith("_proxy")}
assert proxy_keys == {"HTTPS_PROXY", "https_proxy"}
proxy_url = os.environ["HTTPS_PROXY"]
assert proxy_url == os.environ["https_proxy"]
assert re.fullmatch(r"http://transist:[0-9a-f]{64}@127\.0\.0\.1:[0-9]+", proxy_url)
proxy = urlsplit(proxy_url)
auth = base64.b64encode(f"{proxy.username}:{proxy.password}".encode()).decode()


def assert_no_credentials(text):
    # Do not echo the offending bytes on failure.
    assert not any(token in text for token in (proxy_url, proxy.password, auth))


for argument in sys.argv:
    assert_no_credentials(argument)
with open("proxy-port", "w") as marker:
    marker.write(str(proxy.port))
with open("fixture-pid", "w") as marker:
    marker.write(str(os.getpid()))


def note(phase):
    with open("phases", "a") as log:
        log.write(phase + "\n")


def receive():
    line = sys.stdin.readline()
    assert_no_credentials(line)
    return json.loads(line)


def emit(frame):
    print(json.dumps(frame), flush=True)


def reply(message, payload):
    emit({"jsonrpc": "2.0", "id": message["id"], "result": payload})


def direct_is_blocked():
    with socket.socket() as client:
        client.settimeout(1)
        assert client.connect_ex(("127.0.0.1", int(direct_port))) in (
            errno.EPERM, errno.EACCES,
        )


def connect(pair, authenticated):
    headers = f"CONNECT {pair} HTTP/1.1\r\nHost: {pair}\r\n"
    if authenticated:
        headers += f"Proxy-Authorization: Basic {auth}\r\n"
    return (headers + "\r\n").encode()


def broker_is_closed(phase):
    direct_is_blocked()
    with socket.create_connection((proxy.hostname, proxy.port), timeout=1) as client:
        try:
            client.sendall(connect("api.example.test:443", authenticated=True))
            assert client.recv(1) == b"", "broker answered before the call"
        except (BrokenPipeError, ConnectionResetError):
            pass
    note(phase)


def assert_tunnel_accepted(response):
    assert response.readline() == b"HTTP/1.1 200 Connection Established\r\n"
    assert response.readline() == b"\r\n"


def emit_success(message):
    output = {"value": "fixture-success"}
    if role == "process":
        emit({"type": "app.invoke.result.v1", "protocol_version": "app.v1",
              "invoke_id": message["invoke_id"], "status": "success",
              "output": output, "artifact_hints": [], "evidence_hints": [],
              "metrics": {}, "usage": None, "error": None})
    else:
        reply(message, {"content": [], "structuredContent": output})


broker_is_closed("startup")
message = receive()
if role == "process":
    assert message["type"] == "app.handshake.request.v1"
    broker_is_closed("handshake")
    emit({
        "type": "app.handshake.response.v1", "protocol_version": "app.v1",
        "plugin": {"id": "plugin", "version": "1.0.0"}, "adapter_kind": "process",
        "capabilities": {"actions": ["run"], "supports_cancel": False,
                         "supports_health": False, "supports_artifact_hints": False,
                         "supports_evidence_hints": False},
    })
    message = receive()
    assert message["type"] == "app.invoke.request.v1"
    assert message["input"] == {"value": "fixture-input"}
else:
    assert role == "mcp" and message["method"] == "initialize"
    broker_is_closed("initialize")
    reply(message, {"protocolVersion": message["params"]["protocolVersion"],
                    "capabilities": {"tools": {}}})
    assert receive()["method"] == "notifications/initialized"
    message = receive()
    assert message["method"] == "tools/list"
    broker_is_closed("discovery")
    reply(message, {"tools": [{"name": "run"}]})
    message = receive()
    assert message["method"] == "tools/call"
    assert message["params"] == {"name": "run", "arguments": {"value": "fixture-input"}}

direct_is_blocked()
if mode == "optional":
    with socket.create_connection((proxy.hostname, proxy.port), timeout=1) as client:
        client.sendall(connect("telemetry.example.test:443", authenticated=True))
        with client.makefile("rb") as response:
            assert response.read().startswith(b"HTTP/1.1 403 ")
with socket.create_connection((proxy.hostname, proxy.port), timeout=1) as client:
    if mode in ("transport", "terminal", "optional"):
        if mode == "optional":
            client.settimeout(8)  # Wait for the broker's five-second DNS deadline.
        client.sendall(connect("api.example.test:443", authenticated=True))
        with client.makefile("rb") as response:
            assert_tunnel_accepted(response)
            if mode == "terminal":
                # The child cannot exit normally before the broker closes
                # this live connection. Never send a ClientHello.
                note("invoke")
                emit_success(message)
                assert response.read() == b""
                open("tunnel-revoked", "w").close()
                sys.exit(0)
            with open("hello.bin", "rb") as hello:
                client.sendall(hello.read())
            assert response.read() == b""
    else:
        # Only the valid credential turns the wrong port into a policy denial.
        denied = mode in ("denied", "timeout", "cancel")
        client.sendall(connect("api.example.test:8443", authenticated=denied))
        with client.makefile("rb") as response:
            # EOF means the broker has finished recording the denial.
            status = response.read().split(b"\r\n", 1)[0].split()[1]
        assert status == (b"403" if denied else b"407")
note("invoke")

if mode == "malformed":
    print("{malformed-json", flush=True)
    sys.exit(0)
if mode == "crash":
    sys.exit(7)
if mode in ("timeout", "cancel"):
    if mode == "cancel":
        open("cancel-ready", "w").close()
    while True:
        signal.pause()

if mode == "success":
    print(f"fixture-redaction: {proxy_url}", file=sys.stderr, flush=True)
emit_success(message)
