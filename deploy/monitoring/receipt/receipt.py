#!/usr/bin/env python3
"""G5 告警回执接收服务：只监听 127.0.0.1:9095，把 Alertmanager webhook
载荷逐行追加到 receipts.jsonl。不对外暴露、不转发、不调用任何外部服务。"""
import json
import os
import signal
import sys
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

BIND = ("127.0.0.1", 9095)
STATE_DIR = Path.home() / ".local/state/tgm-alert-receipt"
RECEIPTS = STATE_DIR / "receipts.jsonl"


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/alerts":
            self.send_response(404)
            self.end_headers()
            return
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length)
        try:
            payload = json.loads(body)
        except json.JSONDecodeError:
            self.send_response(400)
            self.end_headers()
            return
        record = {"received_at_utc": datetime.now(timezone.utc).isoformat(),
                  "source": "alertmanager-webhook",
                  "payload": payload}
        fd = os.open(RECEIPTS, os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_NOFOLLOW, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            stream.write(json.dumps(record, ensure_ascii=False) + "\n")
        self.send_response(200)
        self.end_headers()

    def do_GET(self):
        if self.path == "/healthz":
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"ok")
            return
        self.send_response(404)
        self.end_headers()

    def log_message(self, fmt, *args):
        pass


def main():
    STATE_DIR.mkdir(parents=True, exist_ok=True)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    server = ThreadingHTTPServer(BIND, Handler)
    server.serve_forever()


if __name__ == "__main__":
    main()
