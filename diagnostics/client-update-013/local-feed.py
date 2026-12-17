"""Serve the signed candidate on the disposable runner's loopback interface."""
import base64
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import shutil
import ssl
import sys

root = Path(sys.argv[1])
installer = Path(sys.argv[2])
host = "osirclaw.com"
platform = os.environ.get("OSIR_ACCEPTANCE_PLATFORM", "windows-x86_64")
candidate_name = "setup.exe" if platform == "windows-x86_64" else "candidate.app.tar.gz"
candidate_path = f"/acceptance/0.1.16/{candidate_name}"
signature = os.environ["UPDATER_SIGNATURE"]
base64.b64decode(signature, validate=True)
feed = json.dumps(
    {
        "version": "0.1.16",
        "notes": "此版本未经 Apple 公证。首次打开若被 macOS 阻止，请前往“系统设置 → 隐私与安全”，允许打开。\n\n此 Windows 安装包未使用 Authenticode 签名；系统可能提示未知发布者。\n\n登录后点右上角“快速配置”，安装工具并选择密钥和模型。切换分组会影响共用这把密钥的所有工具，可用模型和计费规则可能变化。\n改进 Codex 和 WorkBuddy 安装，修复部分升级、连接状态误报和配置保存问题。使用中的供应商也可确认后删除。\nOSIR Anywhere 已停用。请保存工作，更新后重新打开工具。",
        "platforms": {
            platform: {
                "url": f"https://{host}{candidate_path}",
                "signature": signature,
            }
        },
    }
).encode()


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.headers.get("Host") != host:
            self.send_error(421)
        elif self.path == "/api/v1/osir-client/updater/prod.json":
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(feed)))
            self.end_headers()
            self.wfile.write(feed)
        elif self.path == candidate_path and os.environ.get("OSIR_BASELINE_PREFLIGHT") != "1":
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(installer.stat().st_size))
            self.end_headers()
            with installer.open("rb") as contents:
                shutil.copyfileobj(contents, self.wfile)
            print("candidate fully sent", flush=True)
        else:
            self.send_error(404)


context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.minimum_version = ssl.TLSVersion.TLSv1_2
context.load_cert_chain(root / "server.pem", root / "server-key.pem")
with ThreadingHTTPServer(("127.0.0.1", 443), Handler) as server:
    server.socket = context.wrap_socket(server.socket, server_side=True)
    if sys.platform == "darwin":
        (root / "feed.pid").write_text(f"{os.getpid()}\n")
    server.serve_forever()
