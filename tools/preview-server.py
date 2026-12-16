"""Serve the UI and forward read-only preview requests to the debug Tauri app."""
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import URLError
from urllib.request import Request, urlopen
import re

ROOT = Path(__file__).resolve().parents[1] / "src"


class PreviewHandler(SimpleHTTPRequestHandler):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, directory=str(ROOT), **kwargs)

    def do_GET(self):
        if self.path.startswith("/api/"):
            if not re.fullmatch(r"/api/[a-z_]+", self.path):
                self.send_error(400)
                return
            request = Request("http://127.0.0.1:8766" + self.path,
                              headers={"Origin": "http://127.0.0.1:8765"})
            try:
                with urlopen(request, timeout=30) as response:
                    body = response.read()
            except (URLError, TimeoutError, OSError):
                self.send_error(503, "Debug backend unavailable")
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        super().do_GET()


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", 8765), PreviewHandler).serve_forever()
