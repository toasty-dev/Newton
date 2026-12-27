"""smoke.py NEWTON [--app]: drives the built program over MCP, and with --app reaches a design open in the window too."""
import json, os, pathlib, subprocess, sys, tempfile, time

newton = [os.path.abspath(sys.argv[1])]
if os.name != "nt" and newton[0].endswith(".exe"):
    newton.insert(0, "wine")
# Agent programs start servers with little more than this.
KEPT = ("PATH", "HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "SYSTEMROOT", "TEMP", "WINEPREFIX", "WINEDEBUG")
bare = {name: value for name, value in os.environ.items() if name.upper() in KEPT}


class Server:
    def __init__(self):
        self.sent = 0
        self.process = subprocess.Popen([*newton, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, encoding="utf-8", env=bare)
        about = {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "smoke", "version": "1"}}
        assert self.ask("initialize", about)["serverInfo"]
        self.send({"method": "notifications/initialized"})

    def send(self, message):
        self.process.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
        self.process.stdin.flush()

    def ask(self, method, params):
        self.sent += 1
        self.send({"id": self.sent, "method": method, "params": params})
        for line in self.process.stdout:
            answer = json.loads(line)
            if answer.get("id") == self.sent:
                return answer["result"]
        raise SystemExit("the server closed")

    def call(self, tool, **arguments):
        result = self.ask("tools/call", {"name": tool, "arguments": arguments})
        assert not result.get("isError"), result
        return json.dumps(result["content"])


with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
    file = str(pathlib.Path(folder, "smoke.newton"))
    shown = "Z:" + file.replace("/", "\\") if newton[0] == "wine" else file
    server = Server()
    server.call("create_document", file=shown)
    server.call("create_nodes", file=shown, nodes=[{"type": "rectangle", "name": "Card", "width": 80, "height": 40}])
    assert "Card" in server.call("get_tree", file=shown)
    print("file editing works")
    if "--app" in sys.argv:
        server.process.stdin.close()
        server.process.wait(20)
        app = subprocess.Popen([*newton, shown], env={**os.environ, "NEWTON_HOME": folder})
        try:
            server = Server()
            for _ in range(120):
                assert app.poll() is None, f"the app closed with {app.returncode}"
                if "smoke" in server.call("list_documents"):
                    break
                time.sleep(0.5)
            else:
                raise SystemExit("the open design never appeared")
            # Without a file, the call can only reach the open window.
            server.call("create_nodes", nodes=[{"type": "ellipse", "name": "Dot", "width": 20, "height": 20}])
            assert "Dot" in server.call("get_tree")
            assert "image/png" in server.call("screenshot")
            print("live editing works")
        finally:
            app.kill()
            app.wait()
    server.process.stdin.close()
    server.process.wait(20)
