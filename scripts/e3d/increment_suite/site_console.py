"""Local, single-operator SITE selector. The HTTP interface accepts no paths or macros."""
import argparse
from copy import deepcopy
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import secrets
from threading import Lock, Thread
import webbrowser

from site_inventory import Rejected, require
from site_runner import Design, HERE
from site_session import SiteSession

ACTIONS = {
    "scan": (), "preview_copy": ("selected", "db"), "preview_change": ("copy", "member", "op"),
    "cancel": (), "confirm": ("confirmation",), "refresh": (), "recover": (),
}
STATIC = {"/": ("site_console.html", "text/html"), "/console.css": ("site_console.css", "text/css"),
          "/console.js": ("site_console.js", "text/javascript")}


class Console:
    def __init__(self, design, review=None):
        self.lock = Lock()
        self.session = SiteSession(design, self.progress, review)
        self.busy = False
        self.message = self.error = ""
        self.revision = 0
        self.snapshot = deepcopy(self.session.state())
        self.secret = secrets.token_urlsafe(32)

    def progress(self, message):
        with self.lock:
            self.message = message

    def state(self):
        with self.lock:
            return dict(self.snapshot, revision=self.revision, busy=self.busy,
                        message=self.message, error=self.error)

    def submit(self, data):
        require(isinstance(data, dict), "请求无效")
        name = data.get("action")
        require(isinstance(name, str) and name in ACTIONS and
                set(data) == {"action", "revision", *ACTIONS[name]}, "操作或参数无效")
        require(not self.session.read_only or name == "refresh", "历史会话仅可刷新核对报告")
        args = {key: data[key] for key in ACTIONS[name]}
        with self.lock:
            require(type(data["revision"]) is int and data["revision"] == self.revision
                    and not self.busy, "操作已执行或界面已过期，请刷新")
            self.busy = True
            self.error = ""
            self.message = "准备执行"
            self.revision += 1

        def execute():
            error = ""
            try:
                getattr(self.session, name)(**args)
            except Rejected as exc:
                error = str(exc)
            except Exception:
                error = "无法完成操作，请在本机检查配置与回执。最近任务 " + str(self.session.design.last or "无")
            finally:
                with self.lock:
                    self.snapshot = deepcopy(self.session.state())
                    self.busy = False
                    self.message = ""
                    self.error = error
                    self.revision += 1
        if name in ("scan", "confirm", "refresh", "recover"):
            Thread(target=execute, daemon=False).start()
        else:
            execute()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def setup(self):
        super().setup()
        self.connection.settimeout(10)

    def respond(self, code, body, mime="application/json"):
        if isinstance(body, dict):
            body = json.dumps(body, ensure_ascii=False, allow_nan=False).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", mime + "; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Content-Security-Policy", "default-src 'self'; object-src 'none'; "
                         "frame-ancestors 'none'; base-uri 'none'; form-action 'none'")
        self.end_headers()
        self.wfile.write(body)

    def allowed(self):
        return (self.headers.get_all("Host") == [self.server.authority] and
                self.headers.get("Origin", self.server.origin) == self.server.origin)

    def authenticated(self):
        token = self.headers.get("X-Site-Session", "")
        return self.allowed() and token.isascii() and secrets.compare_digest(token, self.server.console.secret)

    def do_GET(self):
        if self.path in STATIC and self.allowed():
            name, mime = STATIC[self.path]
            self.respond(200, (HERE / name).read_bytes(), mime)
        elif self.path == "/state" and self.authenticated():
            self.respond(200, self.server.console.state())
        else:
            self.respond(403, {"error": "请使用本次启动时生成的本机链接"})

    def do_POST(self):
        if not (self.path == "/action" and self.authenticated()
                and self.headers.get_all("Origin") == [self.server.origin]
                and self.headers.get_content_type() == "application/json"
                and not self.headers.get("Transfer-Encoding")):
            return self.respond(403, {"error": "请求来源或会话无效"})
        try:
            require(len(self.headers.get_all("Content-Length", [])) == 1, "请求长度无效")
            size = int(self.headers["Content-Length"])
            require(0 < size <= 65536, "请求大小不合法")
            self.server.console.submit(json.loads(self.rfile.read(size)))
            self.respond(200, self.server.console.state())
        except Rejected as exc:
            self.respond(409, {"error": str(exc)})
        except (ValueError, TypeError, RecursionError):
            self.respond(400, {"error": "请求无效"})


def local_server(design, review=None):
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.authority = "%s:%s" % server.server_address
    server.origin = "http://" + server.authority
    server.console = Console(design, review)
    server.link = server.origin + "/#" + server.console.secret
    return server


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", required=True, type=Path)
    parser.add_argument("--target", required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--review", help="Only review a local session ID, without allowing Design actions")
    mode.add_argument("--scan", action="store_true", help="Run read-only TTY inventory on startup")
    parser.add_argument("--no-browser", action="store_true")
    args = parser.parse_args()
    with local_server(Design(args.config, args.target), args.review) as server:
        if args.review and server.console.session.verification:
            server.console.submit(dict(action="refresh", revision=0))
        if args.scan:
            server.console.submit(dict(action="scan", revision=0))
        print(server.link, flush=True)
        if not args.no_browser:
            webbrowser.open(server.link)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
