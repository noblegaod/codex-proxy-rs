"""One local OpenAI browser authorization for a trusted CPR origin (Python 3.9+)."""

import argparse
import getpass
import json
import re
import select
import shutil
import subprocess
import tempfile
import threading
import time
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, HTTPServer, ThreadingHTTPServer
from urllib.parse import parse_qs, urlencode, urlsplit


def official_state(url):
    outer = urlsplit(url)
    if (outer.scheme, outer.netloc, outer.path) != ("https", "chatgpt.com", "/codex/desktop-auth"):
        return None
    targets = parse_qs(outer.query, keep_blank_values=True).get("authorize_url", [])
    if len(targets) != 1:
        return None
    inner = urlsplit(targets[0])
    if (inner.scheme, inner.netloc, inner.path) != ("https", "auth.openai.com", "/oauth/authorize"):
        return None
    query = parse_qs(inner.query, keep_blank_values=True)
    states = query.get("state", [])
    if (query.get("redirect_uri") == ["http://127.0.0.1:1455/auth/callback"]
            and query.get("code_challenge_method") == ["S256"]
            and len(states) == 1 and re.fullmatch(r"[A-Za-z0-9_-]{43}", states[0])):
        return states[0]
    return None


def socks_browser_proxy(stack, proxy):
    # Chromium 不支持带认证的 SOCKS5，只转发官方登录站点的加密连接
    try:
        import socks
    except ImportError:
        raise SystemExit("带认证的 SOCKS5 需要在本机安装 PySocks")
    username = getpass.getpass("代理用户名（隐藏输入）: ")
    password = getpass.getpass("代理密码（隐藏输入）: ")
    if not username or not password:
        raise SystemExit("未提供代理认证信息")

    class Tunnel(BaseHTTPRequestHandler):
        timeout = 15
        def log_message(self, *args):
            pass

        def do_CONNECT(self):
            host, _, port = self.path.lower().rpartition(":")
            if port != "443" or not re.fullmatch(
                r"(?:[a-z0-9-]+\.)*(?:openai\.com|chatgpt\.com|oaistatic\.com|oaiusercontent\.com)|challenges\.cloudflare\.com",
                host,
            ):
                return self.send_error(403)
            with socks.socksocket() as remote:
                remote.set_proxy(socks.SOCKS5, proxy.hostname, proxy.port, rdns=True,
                                 username=username, password=password)
                remote.settimeout(15)
                try:
                    remote.connect((host, 443))
                except OSError:
                    return self.send_error(502)
                self.send_response_only(200)
                self.end_headers()
                try:
                    while True:
                        ready, _, _ = select.select([self.connection, remote], [], [], 90)
                        if not ready:
                            return
                        for source in ready:
                            chunk = source.recv(65536)
                            if not chunk:
                                return
                            (remote if source is self.connection else self.connection).sendall(chunk)
                except OSError:
                    return

    tunnel = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Tunnel))
    threading.Thread(target=tunnel.serve_forever, daemon=True).start()
    stack.callback(tunnel.shutdown)
    return f"http://127.0.0.1:{tunnel.server_port}"


def stop_browser(browser):
    if browser.poll() is None:
        browser.terminate()
        try:
            browser.wait(timeout=5)
        except subprocess.TimeoutExpired:
            browser.kill()
            browser.wait()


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
                and self.path in ("/cpr/wait", "/cpr/ready", "/cpr/open")
                and self.headers.get_all("Origin") == [self.server.origin])

    def do_OPTIONS(self):
        if not self.trusted():
            return self.reply(403)
        self.reply(204, cors=True)

    def do_POST(self):
        if not self.trusted():
            return self.reply(403)
        if self.path != "/cpr/wait":
            return self.launch()
        if self.headers.get_all("Content-Length") != ["43"]:
            return self.reply(400)
        state = self.rfile.read(43)
        if not re.fullmatch(rb"[A-Za-z0-9_-]{43}", state):
            return self.reply(400)
        if self.server.state is None and not self.server.proxy:
            self.server.state = state.decode()
        if self.server.state != state.decode():
            return self.reply(409, cors=True)
        if not self.server.result:
            return self.reply(202, cors=True)
        self.reply(200, self.server.result, cors=True)
        self.server.finished = True

    def launch(self):
        if not self.server.proxy or self.server.state:
            return self.reply(409, cors=True)
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 16384:
                return self.reply(400, cors=True)
            body = self.rfile.read(size).decode()
            if self.path == "/cpr/ready":
                return self.reply(204 if body == self.server.proxy else 409, cors=True)
            data = json.loads(body)
            url = data["url"]
            if data["proxy"] != self.server.proxy or not url.isascii() or re.search(r"[\x00-\x20\x7f]", url):
                return self.reply(400, cors=True)
            state = official_state(url)
        except (ValueError, TypeError, KeyError, AttributeError):
            return self.reply(400, cors=True)
        if not state:
            return self.reply(400, cors=True)
        # 命令行只传本地入口，OAuth 地址和回调只留在本次进程内
        browser = subprocess.Popen(self.server.browser_args, stdout=subprocess.DEVNULL,
                                   stderr=subprocess.DEVNULL)
        self.server.stack.callback(stop_browser, browser)
        self.server.state = state
        self.server.redirect = url
        self.reply(202, cors=True)

    def do_GET(self):
        if (self.path == "/cpr/sign-in" and self.server.redirect
                and self.headers.get_all("Host") == ["127.0.0.1:1455"]):
            self.send_response(302)
            self.send_header("Location", self.server.redirect)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Referrer-Policy", "no-referrer")
            self.end_headers()
            self.server.redirect = None
            return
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
    parser.add_argument("--proxy", help="Selected CPR proxy endpoint, without credentials")
    parser.add_argument("--socks-auth", action="store_true", help="Prompt locally for SOCKS5 authentication")
    args = parser.parse_args()
    origin = args.origin
    if not re.fullmatch(r"(?:https://[a-z0-9.-]+|http://127\.0\.0\.1)(?::[0-9]+)?", origin):
        parser.error("Use an HTTPS origin without a path or trailing slash.")
    try:
        server = HTTPServer(("127.0.0.1", 1455), Callback)
    except OSError:
        parser.error("Cannot bind 127.0.0.1:1455. Use manual callback instead.")
    with server, ExitStack() as stack:
        server.stack = stack
        server.proxy = args.proxy
        server.redirect = None
        if args.proxy:
            proxy = urlsplit(args.proxy)
            if (proxy.scheme not in ("http", "https", "socks5", "socks5h")
                    or not proxy.hostname or proxy.username is not None or proxy.password is not None
                    or proxy.query or proxy.fragment or proxy.path not in ("", "/")
                    or not re.fullmatch(r"[a-zA-Z0-9.:\[\]-]+", proxy.netloc)
                    or (proxy.scheme.startswith("socks") and not proxy.port)):
                parser.error("请选择不含凭据的代理地址")
            browser = next((path for name in [
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
                "google-chrome", "chromium", "msedge", "chrome",
            ] if (path := shutil.which(name))), None)
            if not browser:
                parser.error("请安装 Chrome 或 Edge")
            endpoint = args.proxy.replace("socks5h://", "socks5://").rstrip("/")
            if args.socks_auth:
                if not proxy.scheme.startswith("socks"):
                    parser.error("--socks-auth 仅用于 SOCKS5")
                endpoint = socks_browser_proxy(stack, proxy)
            profile = stack.enter_context(tempfile.TemporaryDirectory(prefix="cpr-login-"))
            server.browser_args = [
                browser, "--incognito", "--no-first-run", "--no-default-browser-check",
                "--disable-background-networking", "--disable-quic", f"--user-data-dir={profile}",
                f"--proxy-server={endpoint}", "--proxy-bypass-list=127.0.0.1;localhost",
                "http://127.0.0.1:1455/cpr/sign-in",
            ]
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
