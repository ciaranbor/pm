#!/usr/bin/env python3
"""The sandbox's `tailscale`: a fake tailnet kept as files under
$HOME/tailscale, so nothing reaches the user's own. Every call is appended
to $HOME/log/tailscale.argv.

  $HOME/tailscale/status.json  `tailscale status --json`; absent, the
                               machine reads as not connected (exit 1).
                               `connect` writes a connected one.
  $HOME/tailscale/serve.json   `tailscale serve status --json`; edit it to
                               put something else on a port.

`tailscale serve --bg --https=<port> <target>` and
`tailscale serve --https=<port> off` change serve.json as the real CLI
does. Anything else exits 1 naming the unsupported call.

  tailscale-shim.py connect    (run with the sandbox's HOME) write a
                               connected status.json, MagicDNS and HTTPS
                               certificates on, named mac.tailnet.ts.net
"""

import json
import os
import sys

home = os.environ["HOME"]
store = os.path.join(home, "tailscale")
status_file = os.path.join(store, "status.json")
serve_file = os.path.join(store, "serve.json")
NAME = "mac.tailnet.ts.net"


def load(path, default):
    try:
        with open(path) as f:
            return json.load(f)
    except FileNotFoundError:
        return default


def save(path, value):
    os.makedirs(store, exist_ok=True)
    with open(path, "w") as f:
        json.dump(value, f, indent=2)


def fail(msg):
    print(f"tailscale (sandbox shim): {msg}", file=sys.stderr)
    sys.exit(1)


def name():
    return load(status_file, {}).get("Self", {}).get("DNSName", "").rstrip(".")


def https_port(args):
    for a in args:
        if a.startswith("--https="):
            return a.split("=", 1)[1]
    fail(f"unsupported: tailscale {' '.join(sys.argv[1:])}")


def target(t):
    if t.isdigit():
        return f"http://127.0.0.1:{t}"
    return t if "://" in t else f"http://{t}"


def main():
    args = sys.argv[1:]
    os.makedirs(os.path.join(home, "log"), exist_ok=True)
    with open(os.path.join(home, "log", "tailscale.argv"), "a") as f:
        f.write(" ".join(args) + "\n")

    if args == ["connect"]:
        save(
            status_file,
            {
                "BackendState": "Running",
                "Self": {"DNSName": f"{NAME}."},
                "CertDomains": [NAME],
                "CurrentTailnet": {"MagicDNSEnabled": True},
            },
        )
        return
    if not os.path.exists(status_file):
        fail("not connected")
    if args == ["status", "--json"]:
        print(json.dumps(load(status_file, {})))
        return
    if args == ["serve", "status", "--json"]:
        print(json.dumps(load(serve_file, {})))
        return
    if args[:1] != ["serve"]:
        fail(f"unsupported: tailscale {' '.join(args)}")

    rest = [a for a in args[1:] if a != "--bg"]
    port = https_port(rest)
    rest = [a for a in rest if not a.startswith("--https=")]
    serve = load(serve_file, {})
    tcp = serve.setdefault("TCP", {})
    web = serve.setdefault("Web", {})
    host = f"{name()}:{port}"
    if rest == ["off"]:
        if port not in tcp:
            fail(f"error: failed to remove web serve: port {port} is not serving")
        del tcp[port]
        web.pop(host, None)
    elif len(rest) == 1 and "--bg" in args:
        tcp[port] = {"HTTPS": True}
        web[host] = {"Handlers": {"/": {"Proxy": target(rest[0])}}}
    else:
        fail(f"unsupported: tailscale {' '.join(args)}")
    save(serve_file, serve)


main()
