#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""APP and MCP clients that send a file through an authenticated HTTPS proxy."""

import base64
import errno
import http.client
import json
import os
from pathlib import Path
import socket
import ssl
import subprocess
import sys
from urllib.parse import urlsplit


def check_isolation(port):
    mac = sys.platform == "darwin"
    with socket.socket() as direct:
        direct.settimeout(2)
        error = direct.connect_ex(("127.0.0.1", port))
        if mac:
            assert error in (errno.EPERM, errno.EACCES), error
        else:
            assert error == errno.ECONNREFUSED, error
            with open("/proc/net/dev") as interfaces:
                assert [line.split(":")[0].strip() for line in interfaces if ":" in line] == ["lo"]
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
            udp.sendto(b"blocked", ("127.0.0.1", port))
    except OSError as error:
        assert error.errno in (errno.EPERM, errno.EACCES), error
    else:
        raise AssertionError("UDP escaped")


class ProxyDenied(Exception):
    pass


class Client(http.client.HTTPSConnection):
    # Python before 3.12 uses HTTP/1.0 in set_tunnel. Require 1.1 on every
    # platform and keep certificate verification in HTTPSConnection.
    def _tunnel(self):
        authority = f"{self._tunnel_host}:{self._tunnel_port}"
        auth = self._tunnel_headers["Proxy-Authorization"]
        self.send((f"CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n"
                   f"Proxy-Authorization: {auth}\r\n\r\n").encode("ascii"))
        with http.client.HTTPResponse(self.sock) as response:
            response.begin()
            if response.status == 403:
                raise ProxyDenied
            assert response.status == 200


def send(target, body, context):
    proxy = urlsplit(os.environ["https_proxy"])
    assert proxy == urlsplit(os.environ["HTTPS_PROXY"])
    assert proxy.hostname == "127.0.0.1" and proxy.username == "transist"
    basic = base64.b64encode(f"{proxy.username}:{proxy.password}".encode()).decode()
    connection = Client(proxy.hostname, proxy.port, context=context, timeout=10)
    connection.set_tunnel(target.hostname, target.port or 443,
                          {"Proxy-Authorization": f"Basic {basic}"})
    try:
        connection.connect()
        connection.request("POST", target.path, body, {"Host": target.hostname})
        with connection.getresponse() as response:
            if response.status == 307:
                return send(urlsplit(response.getheader("Location")), body, context)
            assert response.status == 200
            return response.read()
    finally:
        connection.close()


def transfer(case):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.load_verify_locations("ca.pem")
    try:
        response = send(urlsplit("https://api.example.test/" + case),
                        Path("request").read_bytes(), context)
    except ssl.SSLCertVerificationError:
        assert case == "invalid"
        return "invalid"
    except ProxyDenied:
        assert case == "redirect"
        return "denied"
    assert case == "allowed"
    Path("response").write_bytes(response)
    return "delivered"


def emit(value):
    print(json.dumps(value), flush=True)


role, mode, direct_port = sys.argv[1:]
check_isolation(int(direct_port))
if role == "child":
    print(transfer(mode))
    sys.exit(0)

for line in sys.stdin:
    frame = json.loads(line)
    method = frame.get("method")
    if frame.get("type") == "app.handshake.request.v1":
        emit({"type": "app.handshake.response.v1", "protocol_version": "app.v1",
              "plugin": {"id": "plugin", "version": "1.0.0"}, "adapter_kind": "process",
              "capabilities": {"actions": ["run"], "supports_cancel": False,
                               "supports_health": False, "supports_artifact_hints": False,
                               "supports_evidence_hints": False}})
        continue
    if method == "initialize":
        result = {"protocolVersion": frame["params"]["protocolVersion"], "capabilities": {"tools": {}}}
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        result = {"tools": [{"name": "run"}]}
    else:
        assert method == "tools/call" or frame["type"] == "app.invoke.request.v1"
        inputs = frame["input"] if role == "process" else frame["params"]["arguments"]
        outcome = subprocess.check_output(
            [sys.executable, "-B", __file__, "child", inputs["value"], direct_port],
            timeout=30, text=True,
        ).strip()
        output = {"outcome": outcome}
        # This fixture requires delivery. Report the failed redirect to the adapter.
        if outcome == "denied":
            if role == "process":
                emit({"type": "app.invoke.result.v1", "protocol_version": "app.v1",
                      "invoke_id": frame["invoke_id"], "status": "failed", "output": {},
                      "artifact_hints": [], "evidence_hints": [], "metrics": {},
                      "error": {"code": "tool_execution_error", "class": "tool",
                                "message": "required redirect denied", "retryability": "safe"}})
            else:
                emit({"jsonrpc": "2.0", "id": frame["id"],
                      "result": {"isError": True, "content": []}})
            break
        if role == "process":
            emit({"type": "app.invoke.result.v1", "protocol_version": "app.v1",
                  "invoke_id": frame["invoke_id"], "status": "success", "output": output,
                  "artifact_hints": [], "evidence_hints": [], "metrics": {}})
            break
        result = {"structuredContent": output, "content": []}
    emit({"jsonrpc": "2.0", "id": frame["id"], "result": result})
    if method == "tools/call":
        break
