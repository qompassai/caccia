#!/usr/bin/env python3
"""Live probe of the caccia binary: modern-era discover,
tools/list, and the legacy-initialize refusal. Protocol only —
the end-to-end search against the real instance is exercised
separately (scripts/e2e.py) because it needs the service up.

Fleet probe shape: every request carries params._meta with the
2026-07-28 protocol version."""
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

checks = []


def check(name, ok, detail=""):
    checks.append((name, ok))
    print(f"{'PASS' if ok else 'FAIL'}  {name}  {detail}")


def main():
    proc = subprocess.Popen(
        [BIN],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    responses = {}

    def send(obj):
        proc.stdin.write(json.dumps(obj) + "\n")
        proc.stdin.flush()

    def read_until(want_ids, limit=40):
        for _ in range(limit):
            line = proc.stdout.readline()
            if not line:
                break
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            if "id" in msg:
                responses[msg["id"]] = msg
            if want_ids <= set(responses):
                return

    send({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {"_meta": META}})
    send({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {"_meta": META}})
    send({"jsonrpc": "2.0", "id": 3, "method": "initialize",
          "params": {"protocolVersion": "2024-11-05", "capabilities": {},
                     "clientInfo": {"name": "probe", "version": "0"}}})
    read_until({1, 2, 3})
    proc.stdin.close()
    proc.wait(timeout=10)

    r1 = responses.get(1, {})
    result = r1.get("result", {})
    check("server/discover answers", bool(result), json.dumps(r1)[:160])
    check("discover era is 2026-07-28",
          result.get("supportedVersions") == ["2026-07-28"],
          str(result.get("supportedVersions")))
    server_info = result.get("_meta", {}).get("io.modelcontextprotocol/serverInfo", {})
    check("discover serverInfo is caccia 0.1.0",
          server_info.get("name") == "caccia" and server_info.get("version") == "0.1.0",
          json.dumps(server_info))

    tools = responses.get(2, {}).get("result", {}).get("tools", [])
    check("tools/list returns 3 tools", len(tools) == 3, f"got {len(tools)}")
    names = {t.get("name") for t in tools}
    check("tool names are the catalog",
          names == {"caccia_search", "caccia_engines", "caccia_health"},
          str(sorted(n for n in names if n)))
    for t in tools:
        schema = t.get("inputSchema", {})
        check(f"{t.get('name')} schema is an object",
              schema.get("type") == "object" and "properties" in schema,
              json.dumps(schema)[:80])

    r3 = responses.get(3, {})
    err = r3.get("error", {})
    check("legacy initialize refused with -32022",
          err.get("code") == -32022, json.dumps(r3)[:160])
    check("refusal names the supported era",
          err.get("data", {}).get("supported") == ["2026-07-28"],
          json.dumps(err.get("data")))

    failed = [n for n, ok in checks if not ok]
    print(f"\n{len(checks) - len(failed)}/{len(checks)} checks passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
