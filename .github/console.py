"""Drives the real chat in a real terminal (a pty here, a console on Windows) against a fake model."""
import http.server, json, os, pathlib, subprocess, sys, tempfile, threading, time
import pyte

WINDOWS = os.name == "nt"
program = sys.argv[1]
asked = []  # every request to the model


class Model(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *_): pass
    def do_GET(self): self.answer(404, b"{}", "application/json")
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        if not self.path.endswith("/chat/completions"):
            return self.answer(404, b"{}", "application/json")
        asked.append(body)
        last = body["messages"][-1]
        if last["role"] == "user" and "run it" in str(last["content"]):
            call = {"index": 0, "id": "c1", "type": "function", "function": {"name": "bash", "arguments": json.dumps({"command": "uname -o; echo done > made.txt; echo OUT-$((40+2))"})}}
            delta, why = {"tool_calls": [call]}, "tool_calls"
        else:
            delta, why = {"content": "all good" if last["role"] == "tool" else "hi from the model"}, "stop"
        chunks = [{"choices": [{"index": 0, "delta": delta}]}, {"choices": [{"index": 0, "delta": {}, "finish_reason": why}], "usage": {"prompt_tokens": 5, "completion_tokens": 2}}]
        text = "".join(f"data: {json.dumps(c)}\n\n" for c in chunks) + "data: [DONE]\n\n"
        self.answer(200, text.encode(), "text/event-stream")
    def answer(self, status, body, kind):
        self.send_response(status); self.send_header("content-type", kind)
        self.send_header("content-length", str(len(body))); self.end_headers(); self.wfile.write(body)


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
threading.Thread(target=server.serve_forever, daemon=True).start()
place = pathlib.Path(tempfile.mkdtemp())
project = place / "project"; project.mkdir()
subprocess.run(["git", "init", "-q", str(project)], check=True)
env = dict(os.environ, OLLAMA_HOST=f"127.0.0.1:{server.server_port}", VARUNA_HOME=str(place / "home"), TERM="xterm-256color")
argv = [program, "-C", str(project), "--model", "ollama/fake"]
if WINDOWS:
    from winpty import PtyProcess
    term = PtyProcess.spawn(argv, env=env, dimensions=(30, 100)); read = lambda: term.read(65536)
else:
    from ptyprocess import PtyProcessUnicode
    term = PtyProcessUnicode.spawn(argv, env=env, dimensions=(30, 100)); read = lambda: term.read(65536)
screen = pyte.Screen(100, 30); stream = pyte.Stream(screen); raw = []


def follow():
    try:
        while True:
            text = read()
            raw.append(text)
            # pyte does not know these two.
            stream.feed(text.replace("\x1b[>1u", "").replace("\x1b[<1u", ""))
    except EOFError:
        pass


reader = threading.Thread(target=follow, daemon=True); reader.start()
show = lambda: "\n".join(l.rstrip() for l in screen.display if l.strip())


def check(what, ok, limit=15):
    end = time.time() + limit
    while not ok() and time.time() < end: time.sleep(0.05)
    good = ok(); print("ok  " if good else "FAIL", what, flush=True)
    if not good:
        print(show()); print(repr("".join(raw))[-1500:]); print(json.dumps(asked[-1:])[-600:]); term.terminate(force=True); sys.exit(1)


def type_(text):
    for c in text: term.write(c); time.sleep(0.06)


check("the chat opens", lambda: "Do you trust" in show())
time.sleep(1.5); type_("n"); time.sleep(0.5)
if "Do you trust" in show().split("❯")[0][-600:]: type_("\r")
check("it is ready", lambda: "fake" in show())
time.sleep(1)
type_("hello\r")
check("an answer is shown", lambda: "hi from the model" in show())
time.sleep(1); before = len(asked)
paste = "first\rsecond\rthird" if WINDOWS else "\x1b[200~first\rsecond\rthird\x1b[201~"
term.write(paste)
check("a paste is shown", lambda: "third" in show())
time.sleep(1)
check("a paste is not sent by itself", lambda: len(asked) == before, 1)
type_("\r")
check("it is sent as one message", lambda: len(asked) > before and "first\nsecond\nthird" in json.dumps(asked[-1]["messages"][-1]["content"]).replace("\\n", "\n"))
time.sleep(1.5); before = len(asked)
type_("run it\r")
check("a command is asked about", lambda: "uname" in show() and len(asked) > before)
time.sleep(1.5); before = len(asked)
term.write("y\r" if WINDOWS else "\x1b[200~y\r\x1b[201~"); time.sleep(1.5)
check("a pasted yes does not allow it", lambda: len(asked) == before and not (project / "made.txt").exists(), 1)
print(show())
for _ in range(6): type_("\x7f")
time.sleep(1.5); type_("y"); time.sleep(0.5)
if len(asked) == before: type_("\r")
check("a typed yes does", lambda: "all good" in show())
result = str(asked[-1]["messages"][-1]["content"])
check("its output is read: " + " ".join(result.split())[:120], lambda: "OUT-42" in result and ("Msys" in result) == WINDOWS, 1)
print(show())
time.sleep(1); type_("/exit\r"); time.sleep(0.5)
end = time.time() + 10
while term.isalive() and time.time() < end: time.sleep(0.1)
check("it ends", lambda: not term.isalive(), 1)
time.sleep(0.5); text = "".join(raw)
check("the cursor is back", lambda: text.rfind("\x1b[?25h") > text.rfind("\x1b[?25l"), 1)
