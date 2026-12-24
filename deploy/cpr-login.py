"""One local OpenAI browser authorization for a trusted CPR origin (Python 3.9+)."""

import argparse
import re
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlencode


class Callback(BaseHTTPRequestHandler):
    timeout = 2

    def log_message(self, *args):
        # The request target may contain an authorization code.
        pass

    def reply(self, status, text="", cors=False):
        body = text.encode()
        self.send_response(status)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("X-Content-Type-Options", "nosniff")
        if cors:
            self.send_header("Access-Control-Allow-Origin", self.server.origin)
            self.send_header("Access-Control-Allow-Methods", "POST")
            self.send_header("Access-Control-Allow-Private-Network", "true")
        self.end_headers()
        self.wfile.write(body)

    def trusted(self):
        return (self.headers.get_all("Host") == ["127.0.0.1:1455"]
                and self.path == "/cpr/wait"
                and self.headers.get_all("Origin") == [self.server.origin])

    def do_OPTIONS(self):
        if not self.trusted():
            return self.reply(403)
        self.reply(204, cors=True)

    def do_POST(self):
        if not self.trusted() or self.headers.get_all("Content-Length") != ["43"]:
            return self.reply(403)
        state = self.rfile.read(43)
        if not re.fullmatch(rb"[A-Za-z0-9_-]{43}", state):
            return self.reply(400)
        if self.server.state is None:
            self.server.state = state.decode()
        if self.server.state != state.decode():
            return self.reply(409, cors=True)
        if not self.server.result:
            return self.reply(202, cors=True)
        self.reply(200, self.server.result, cors=True)
        self.server.finished = True

    def do_GET(self):
        path, _, query = self.path.partition("?")
        if (self.headers.get_all("Host") != ["127.0.0.1:1455"]
                or path != "/auth/callback" or not self.server.state):
            return self.reply(404)
        params = parse_qs(query, keep_blank_values=True)
        codes = params.get("code", [])
        if (self.server.result or params.get("state") != [self.server.state]
                or "error" in params or len(codes) != 1 or not codes[0].strip()):
            return self.reply(400, "Authorization not accepted. Return to CPR.")
        self.server.result = "http://127.0.0.1:1455/auth/callback?" + urlencode(
            {"state": self.server.state, "code": codes[0]}
        )
        self.reply(200, "已收到本次回调，请返回 CPR 确认账号并保存。")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("origin", help="Exact trusted CPR origin, e.g. https://cpr.example.com")
    origin = parser.parse_args().origin
    if not re.fullmatch(r"(?:https://[a-z0-9.-]+|http://127\.0\.0\.1)(?::[0-9]+)?", origin):
        parser.error("Use an HTTPS origin without a path or trailing slash.")
    try:
        server = HTTPServer(("127.0.0.1", 1455), Callback)
    except OSError:
        parser.error("Cannot bind 127.0.0.1:1455. Use manual callback instead.")
    with server:
        server.origin = origin
        server.state = server.result = None
        server.finished = False
        server.timeout = 1
        deadline = time.monotonic() + 600
        print(f"等待 {origin} 的单次授权，最多 10 分钟。按 Ctrl+C 停止。", flush=True)
        try:
            while not server.finished and time.monotonic() < deadline:
                server.handle_request()
        except KeyboardInterrupt:
            pass
