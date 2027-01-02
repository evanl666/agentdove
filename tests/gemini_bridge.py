#!/usr/bin/env python3
"""Lets Gemini CLI use a model on an OpenAI-compatible server (for
tests/real_others.py: no Google account needed).

usage: gemini_bridge.py <openai base url> <model>     prints its own port, then serves
"""
import json
import sys
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

URL, MODEL = sys.argv[1:3]


def plain_schema(s):
    """Gemini writes JSON Schema types in capitals."""
    if isinstance(s, dict):
        return {k: v.lower() if k == "type" and isinstance(v, str) else plain_schema(v) for k, v in s.items()}
    return [plain_schema(x) for x in s] if isinstance(s, list) else s


def to_openai(req):
    text = lambda parts: "\n".join(p["text"] for p in parts if p.get("text") and not p.get("thought"))
    messages, calls = [], {}
    system = req.get("systemInstruction") or req.get("system_instruction")
    if system:
        messages.append({"role": "system", "content": text(system.get("parts", []))})
    for c in req.get("contents", []):
        parts = c.get("parts", [])
        made = [p["functionCall"] for p in parts if "functionCall" in p]
        answers = [p["functionResponse"] for p in parts if "functionResponse" in p]
        if made:
            out = []
            for f in made:
                calls.setdefault(f["name"], []).append(f"call_{len(messages)}_{len(out)}")
                out.append({"id": calls[f["name"]][-1], "type": "function", "function": {"name": f["name"], "arguments": json.dumps(f.get("args") or {})}})
            messages.append({"role": "assistant", "content": text(parts), "tool_calls": out})
            continue
        for r in answers:
            ids = calls.get(r["name"]) or ["call_x"]
            messages.append({"role": "tool", "tool_call_id": ids.pop(0), "content": json.dumps(r.get("response"))})
        if text(parts):
            messages.append({"role": "assistant" if c.get("role") == "model" else "user", "content": text(parts)})
    tools = [{"type": "function", "function": {"name": f["name"], "description": f.get("description", ""),
                                               "parameters": plain_schema(f.get("parametersJsonSchema") or f.get("parameters") or {"type": "object", "properties": {}})}}
             for t in req.get("tools") or [] for f in t.get("functionDeclarations", [])]
    config = req.get("generationConfig") or {}
    out = {"model": MODEL, "messages": messages, "stream": False}
    if tools:
        out["tools"] = tools
    if config.get("responseMimeType") == "application/json":
        out["response_format"] = {"type": "json_object"}
        schema = config.get("responseJsonSchema") or config.get("responseSchema")
        if schema:
            out["response_format"] = {"type": "json_schema", "json_schema": {"name": "answer", "schema": plain_schema(schema)}}
    return out


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def reply(self, body):
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers.get("content-length") or 0)) or b"{}")
        if "countTokens" in self.path:
            return self.reply(json.dumps({"totalTokens": len(json.dumps(req)) // 4}).encode())
        stream = "stream" in self.path
        if stream:
            # Right away: a slow model must not look like a dead server.
            self.send_response(200)
            self.send_header("content-type", "text/event-stream")
            self.send_header("connection", "close")
            self.end_headers()
            self.wfile.flush()
        r = urllib.request.Request(URL + "/v1/chat/completions", json.dumps(to_openai(req)).encode(), {"content-type": "application/json"})
        with urllib.request.urlopen(r, timeout=600) as f:
            d = json.load(f)
        m, used = d["choices"][0]["message"], d.get("usage") or {}
        parts = [{"text": m["content"]}] if m.get("content") else []
        parts += [{"functionCall": {"name": c["function"]["name"], "args": json.loads(c["function"]["arguments"] or "{}")}} for c in m.get("tool_calls") or []]
        out = {"candidates": [{"content": {"role": "model", "parts": parts or [{"text": " "}]}, "finishReason": "STOP", "index": 0}],
               "usageMetadata": {"promptTokenCount": used.get("prompt_tokens", 1), "candidatesTokenCount": used.get("completion_tokens", 1), "totalTokenCount": used.get("total_tokens", 2)}, "modelVersion": MODEL}
        if stream:
            self.wfile.write(b"data: " + json.dumps(out).encode() + b"\n\n")
            self.close_connection = True
        else:
            self.reply(json.dumps(out).encode())


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
print(server.server_port, flush=True)
server.serve_forever()
