#!/usr/bin/env python3
"""Validate Web DDNS saves and worker deletion/retry using a local DNSPod mock."""
import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from runtime_repairs import http


class DnsPod(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        action = self.headers["X-TC-Action"]
        self.server.calls.append((action, payload))
        assert payload["Domain"] == "example.test"
        if action == "DescribeRecordList":
            response = {"RecordList": [
                record for record in self.server.records
                if record["Type"] == "AAAA" and record["Line"] == "默认"
            ]}
        elif action == "DeleteRecord":
            if self.server.fail_delete:
                self.server.fail_delete = False
                response = {"Error": {"Code": "InternalError", "Message": "injected failure"}}
            else:
                self.server.records = [
                    record for record in self.server.records
                    if record["RecordId"] != payload["RecordId"]
                ]
                response = {}
        else:
            raise AssertionError(f"unexpected cloud action {action}")
        data = json.dumps({"Response": response}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def wait_for(check, seconds=8):
    deadline = time.monotonic() + seconds
    last_error = None
    while time.monotonic() < deadline:
        try:
            value = check()
            if value:
                return value
        except (OSError, AssertionError) as error:
            last_error = error
        time.sleep(0.05)
    raise AssertionError(f"condition timed out: {last_error}")


def run(binary):
    with tempfile.TemporaryDirectory(prefix="camera-hub-ddns-api-") as temporary:
        root = Path(temporary)
        state_dir = root / "camera-hub-state"
        state_dir.mkdir()
        config_path = state_dir / "ddns.json"
        config_path.write_text(json.dumps({
            "enabled": False, "domain": "example.test",
            "secret_id": "test-id", "secret_key": "test-key",
            "interface": "nonexistent", "interval_seconds": 10,
            "records": [{"name": "phone", "iid": "1"}],
        }))
        dns = ThreadingHTTPServer(("127.0.0.1", 0), DnsPod)
        dns.records = [
            {"RecordId": 1, "Name": "phone", "Type": "AAAA", "Line": "默认",
             "Value": "2001:db8::1", "TTL": 600},
            {"RecordId": 2, "Name": "_acme-challenge.phone", "Type": "TXT",
             "Line": "默认", "Value": "keep-this-challenge", "TTL": 600},
        ]
        dns.calls = []
        dns.fail_delete = True
        threading.Thread(target=dns.serve_forever, daemon=True).start()
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        base = f"http://127.0.0.1:{port}"
        environment = {key: value for key, value in os.environ.items()
                       if not key.startswith("CAMERA_HUB_")}
        environment.update({
            "CAMERA_HUB_BIND": f"127.0.0.1:{port}",
            "CAMERA_HUB_AI_ENABLED": "false",
            "CAMERA_HUB_MOQ_ENABLED": "false",
            "CAMERA_HUB_COMPONENT_MANAGER_ENABLED": "false",
            "CAMERA_HUB_WEB_USERNAME": "test",
            "CAMERA_HUB_WEB_PASSWORD": "isolated-test",
            "CAMERA_HUB_DDNS_CONFIG_FILE": str(config_path),
            "CAMERA_HUB_DDNS_STATUS_FILE": str(state_dir / "ddns-status.json"),
            "CAMERA_HUB_DDNS_STATE_FILE": str(state_dir / "ddns.state"),
        })
        processes = []
        with (root / "server.log").open("w+") as log:
            try:
                processes.append(subprocess.Popen(
                    [str(binary), "server"], cwd=root, env=environment, stdout=log, stderr=log))
                wait_for(lambda: http(base, "/health")[0] == 200)
                code, _, headers = http(base, "/api/v1/auth/login",
                                        {"username": "test", "password": "isolated-test"})
                assert code == 200
                cookie = headers["Set-Cookie"].split(";", 1)[0]

                def api(path="/api/v1/ddns", body=None, method=None):
                    code, result, _ = http(base, path, body, method, cookie)
                    assert code == 200, (code, result)
                    return result

                processes.append(subprocess.Popen([
                    str(binary), "worker", "ddns", "--endpoint",
                    f"http://127.0.0.1:{dns.server_port}/",
                ], cwd=root, env=environment, stdout=log, stderr=log))

                def status_is(phase):
                    status = api()["ddns"]["status"]
                    return status if status["state"] == phase else None

                wait_for(lambda: status_is("disabled"))
                config = api()["ddns"]["config"]
                assert "secret_key" not in config
                config["records"].append({"name": "never-created", "iid": "2"})
                config = api(body=config, method="PUT")["config"]
                wait_for(lambda: api()["ddns"]["status"]["config_revision"] == config["revision"])
                assert not dns.calls, "disabled worker must not access DNSPod"
                config["records"] = []
                config = api(body=config, method="PUT")["config"]
                persisted = json.loads(config_path.read_text())
                assert {item["name"] for item in persisted["pending_deletions"]} == {"phone", "never-created"}
                config["enabled"] = True
                config = api(body=config, method="PUT")["config"]
                wait_for(lambda: status_is("retrying"))
                assert any(record["RecordId"] == 1 for record in dns.records)
                assert json.loads(config_path.read_text())["pending_deletions"]
                api("/api/v1/ddns/reconcile", method="POST")
                status = wait_for(lambda: status_is("online"))
                assert status["deleted_count"] == 1 and not status["last_error"]
                assert dns.records == [{"RecordId": 2, "Name": "_acme-challenge.phone",
                                        "Type": "TXT", "Line": "默认",
                                        "Value": "keep-this-challenge", "TTL": 600}]
                previous_revision = status["config_revision"]
                api("/api/v1/ddns/reconcile", method="POST")
                wait_for(lambda: api()["ddns"]["status"]["config_revision"] > previous_revision
                         and status_is("online"))
                assert sum(action == "DeleteRecord" for action, _ in dns.calls) == 2
                # The next Web save removes acknowledged deletion entries.
                config = api()["ddns"]["config"]
                api(body=config, method="PUT")
                assert not json.loads(config_path.read_text()).get("pending_deletions")
                print("PASS: authenticated Web saves, disabled pause, durable deletions, "
                      "worker retry, delete-last without IPv6, idempotence, TXT preservation")
            except BaseException:
                log.flush()
                log.seek(0)
                print(log.read())
                raise
            finally:
                for process in reversed(processes):
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
                dns.shutdown()
                dns.server_close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/camera-hub"))
    run(parser.parse_args().binary.resolve())
