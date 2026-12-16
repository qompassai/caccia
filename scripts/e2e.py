#!/usr/bin/env python3
"""End-to-end check: a real search through the caccia MCP face
against the real local SearXNG instance. Exercises the modern-era
session shape (server/discover, then tools/call) and prints the
search answer's shape: result count, engines that contributed,
engines that did not answer, and the provenance block."""
import json
import os
import subprocess
import sys

BIN = os.environ.get(
    "CACCIA_BIN",
    os.path.join(
        os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
        "target",
        "release",
        "caccia",
    ),
)
META = {
    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
    "io.modelcontextprotocol/clientCapabilities": {},
}
QUERY = sys.argv[1] if len(sys.argv) > 1 else "post-quantum cryptography NIST"


def main():
    proc = subprocess.Popen(
        [BIN],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )

    def send(obj):
        proc.stdin.write(json.dumps(obj) + "\n")
        proc.stdin.flush()

    def read_for(want_id, limit=200):
        for _ in range(limit):
            line = proc.stdout.readline()
            if not line:
                return None
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            if msg.get("id") == want_id:
                return msg
        return None

    send({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {"_meta": META}})
    disc = read_for(1)
    if not disc or "result" not in disc:
        print("FAIL  discover", json.dumps(disc)[:200])
        return 1
    print("PASS  discover")

    send({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
          "params": {"name": "caccia_search",
                     "arguments": {"query": QUERY, "max_results": 5},
                     "_meta": META}})
    resp = read_for(2)
    if not resp:
        print("FAIL  no response to tools/call")
        return 1
    result = resp.get("result", {})
    if result.get("isError"):
        print("FAIL  search answered isError:", json.dumps(result)[:400])
        return 1
    text = result["content"][0]["text"]
    answer = json.loads(text)
    results = answer.get("results", [])
    engines_seen = sorted({r.get("engine") for r in results})
    print(f"PASS  search returned {len(results)} results; engines contributing: {engines_seen}")
    print(f"      unresponsive: {answer.get('unresponsive_engines')}")
    print(f"      provenance: {json.dumps(answer.get('provenance'))}")
    for r in results[:3]:
        print(f"      - [{r.get('engine')}] {r.get('title')[:80]} :: {r.get('url')}")
    ok = len(results) > 0 and "bing" in engines_seen
    print("PASS  bing-attributed results present" if ok else "FAIL  no bing-attributed results")
    proc.stdin.close()
    proc.wait(timeout=10)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
