#!/usr/bin/env python3
"""G5 站外告警中继：接收 Alertmanager webhook，经专用验收 Bot 发送到
受控测试频道，并把发送回执（message_id、时间戳、发送结果）记入
external-receipts.jsonl。只监听 127.0.0.1:9096；唯一的出站调用是
Telegram Bot API sendMessage。凭据来自环境变量（0600 env 文件），
不写入回执与日志。"""
import json
import os
import signal
import sys
import urllib.parse
import urllib.request

# 可选出站代理；目标机直连不稳定时经代理发送（回环回执不受影响）
PROXY = os.environ.get("TGM_ALERT_HTTPS_PROXY", "")
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

BIND = ("127.0.0.1", 9096)
STATE_DIR = Path.home() / ".local/state/tgm-alert-receipt"
RECEIPTS = STATE_DIR / "external-receipts.jsonl"
API_TIMEOUT = 15


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


def append_receipt(record: dict) -> None:
    fd = os.open(RECEIPTS, os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as stream:
        stream.write(json.dumps(record, ensure_ascii=False) + "\n")


def send_telegram(text: str) -> dict:
    token = os.environ.get("TGM_ALERT_BOT_TOKEN", "")
    chat = os.environ.get("TGM_ALERT_CHAT_ID", "")
    if not token or not chat:
        return {"ok": False, "error": "missing-credentials"}
    data = urllib.parse.urlencode({"chat_id": chat, "text": text}).encode()
    request = urllib.request.Request(
        f"https://api.telegram.org/bot{token}/sendMessage",
        data=data,
        headers={"Content-Type": "application/x-www-form-urlencoded"},
    )
    try:
        opener = None
        if PROXY:
            opener = urllib.request.build_opener(
                urllib.request.ProxyHandler({"https": PROXY, "http": PROXY}))
        context = opener.open(request, timeout=API_TIMEOUT) if opener else \
            urllib.request.urlopen(request, timeout=API_TIMEOUT)
        with context as response:
            payload = json.loads(response.read().decode())
            if payload.get("ok"):
                return {"ok": True, "message_id": payload["result"]["message_id"],
                        "date": payload["result"].get("date")}
            return {"ok": False, "error": "api-not-ok"}
    except Exception as error:  # noqa: BLE001 - 回执必须记录失败而不是抛出
        return {"ok": False, "error": f"{type(error).__name__}: {error}"}


def format_message(payload: dict) -> str:
    status = payload.get("status", "unknown")
    lines = [f"[TGM-G5] alert {status}"]
    for alert in payload.get("alerts", []):
        labels = alert.get("labels", {})
        annotations = alert.get("annotations", {})
        name = labels.get("alertname", "unnamed")
        tenant = labels.get("tenant_id")
        suffix = f" tenant={tenant}" if tenant else ""
        summary = annotations.get("summary", "")
        lines.append(f"- {labels.get('status', alert.get('status', '?'))}: {name}{suffix} {summary}")
    return "\n".join(lines)[:3500]


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/alerts":
            self.send_response(404)
            self.end_headers()
            return
        length = int(self.headers.get("Content-Length", "0"))
        try:
            payload = json.loads(self.rfile.read(length))
        except json.JSONDecodeError:
            self.send_response(400)
            self.end_headers()
            return
        result = send_telegram(format_message(payload))
        append_receipt({"received_at_utc": utc_now(),
                        "source": "alertmanager-webhook-external",
                        "status": payload.get("status"),
                        "alertnames": [a.get("labels", {}).get("alertname")
                                       for a in payload.get("alerts", [])],
                        "send_result": result})
        self.send_response(200 if result["ok"] else 502)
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
    ThreadingHTTPServer(BIND, Handler).serve_forever()


if __name__ == "__main__":
    main()
