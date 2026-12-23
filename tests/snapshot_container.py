#!/usr/bin/env python3
"""Exercise the published protocol with a standalone plugin and a loopback GraphQL fixture."""

import argparse
import json
import secrets
import socket
import subprocess
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

FIXTURES = Path(__file__).parent / "fixtures"
SCHEMA = json.loads((FIXTURES / "collection-shape.json").read_text())
DENIAL = json.loads((FIXTURES / "anonymous-viewer.json").read_text())
SERVICE = "suyori.plugin.v1.LibraryPluginService/"
BASE = "suyori.plugin.v1.PluginService/"


def entry(idx, **extra):
    return {
        "id": 12000 + idx,
        "mediaId": idx,
        "status": "CURRENT",
        "progress": 3,
        "repeat": 0,
        "updatedAt": 1770000000 + idx,
        "private": True,
        **extra,
    }


def group(entries, custom=False):
    return {
        "name": "Favorites" if custom else "Watching",
        "isCustomList": custom,
        "entries": entries,
    }


def page(mode, number):
    complete = {"hasNextChunk": False, "lists": []}
    if mode == "empty":
        return complete
    if mode == "limit":
        start = (number - 1) * 500 + 1
        return {
            "hasNextChunk": number < 22,
            "lists": [group([entry(i) for i in range(start, start + 500)])],
        }
    shared = entry(3, notes="keep", score=70, customLists={"Favorites": True})
    if number == 1:
        return {
            "hasNextChunk": True,
            "lists": [
                group([entry(1), entry(2, notes=None, score=0, customLists=[]), shared])
            ],
        }
    if number != 2:
        return None
    invalid = {
        "missing": {},
        "no-more-flag": {"lists": []},
        "no-entries": {"hasNextChunk": False, "lists": [{"isCustomList": False}]},
        "stalled": complete,
        "inconsistent": {**complete, "lists": [group([entry(3, progress=14)], True)]},
        "score": {**complete, "lists": [group([entry(4, score=101)])]},
    }
    return invalid.get(
        mode,
        {
            **complete,
            "lists": [group([shared, entry(4, notes="", customLists=[])], True)],
        },
    )


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send_json(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        if status == 429:
            self.send_header("Retry-After", "1")
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        query = req["query"]
        mode = self.server.mode
        if mode == "outage":
            return self.send_json(503, {})
        if mode == "limited":
            return self.send_json(429, {})
        if "HealthPing" in query:
            return self.send_json(200, {"data": {"__typename": "Query"}})
        if self.headers.get("Authorization") != "Bearer " + self.server.test_key:
            return self.send_json(401, DENIAL)
        if "ViewerInfo" in query:
            return self.send_json(
                200,
                {
                    "data": {
                        "Viewer": {"id": 42, "name": "linked", "updatedAt": 1770000004}
                    }
                },
            )
        if "MediaListCollection" not in query:
            return self.send_json(400, {})
        args = req["variables"]
        if (
            args.get("userId") != 42
            or args.get("perChunk") != 500
            or "userName" in args
        ):
            return self.send_json(400, {})
        num = args["chunk"]
        self.server.chunks.append(num)
        collection = page(mode, num)
        response = {"data": {"MediaListCollection": collection}}
        if mode == "partial" and num == 2:
            response["errors"] = [{"message": self.server.test_key, "status": 500}]
        return self.send_json(200, response)


def call(origin, path, body=None, expected=200):
    req = Request(
        origin + "/" + path,
        data=json.dumps(body).encode() if body is not None else None,
        headers={"Content-Type": "application/json", "Connect-Protocol-Version": "1"},
    )
    try:
        with urlopen(req, timeout=8) as resp:
            data = resp.read()
            status = resp.status
    except HTTPError as err:
        data = err.read()
        status = err.code
    if status != expected:
        raise AssertionError(f"{path} returned HTTP {status}, expected {expected}")
    return json.loads(data)


def ready(origin):
    for _ in range(120):
        try:
            if call(origin, "healthz")["state"] == "healthy":
                return
        except (OSError, URLError, AssertionError):
            pass
        time.sleep(0.1)
    raise AssertionError("Service did not become healthy")


@contextmanager
def service(args, upstream):
    def engine(*cmd):
        return subprocess.check_output(
            [args.engine, *cmd],
            text=True,
            stderr=subprocess.STDOUT if cmd[0] == "logs" else None,
        ).strip()

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    origin = f"http://127.0.0.1:{port}"
    cid = engine(
        "run",
        "--detach",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--network=host",
        "-e",
        f"SUYORI_LISTEN_ADDR=127.0.0.1:{port}",
        "-e",
        f"ANILIST_GRAPHQL_URL=http://127.0.0.1:{upstream.server_port}/graphql",
        args.image,
    )
    try:
        ready(origin)
        yield origin
        engine("restart", "--time", "3", cid)
        ready(origin)
        assert len(delta(origin, upstream)["upserted"]) == 4
        if upstream.test_key in engine("logs", cid):
            raise AssertionError("Credential reached container logs")
        print("Restart recovered the same authenticated snapshot")
    finally:
        engine("rm", "-f", cid)


def auth(upstream):
    return {"accountHandle": "linked", "accessToken": upstream.test_key}


def delta(origin, upstream, status=200, **override):
    upstream.chunks.clear()
    data = {"auth": auth(upstream), "domain": "MEDIA_DOMAIN_ANIME", **override}
    result = call(origin, SERVICE + "ListRemoteDelta", data, status)
    if upstream.test_key in json.dumps(result):
        raise AssertionError("Credential echoed in Connect response")
    if status != 200:
        assert not (
            {"upserted", "deleted", "isFullSnapshot", "nextCursor"} & result.keys()
        )
    return result


def verify(origin, upstream):
    assert call(origin, BASE + "GetManifest", {})["manifest"]["id"] == "library_anilist"
    caps = call(origin, SERVICE + "GetLibraryCapabilities", {})["capabilities"]
    assert caps["nativeIdProvider"] == "anilist"
    assert caps["supportedIdProviders"] == ["anilist"]
    snapshot = delta(origin, upstream)
    assert (
        upstream.chunks == [1, 2]
        and snapshot["isFullSnapshot"]
        and snapshot["nextCursor"] == "1770000004"
    )
    entries = snapshot["upserted"]
    assert [x["externalId"]["value"] for x in entries] == ["1", "2", "3", "4"]
    flags = ("clearScore", "clearNotes", "clearCustomLists")
    assert not any(entries[0].get(k) for k in flags)
    assert all(entries[1].get(k) for k in flags)
    assert entries[2]["notes"] == "keep" and entries[2]["scoreNormalized"] == 70
    assert all(
        x["customLists"] == ["Favorites"] and not x.get("clearCustomLists")
        for x in entries[2:]
    )
    assert entries[3]["clearNotes"]
    assert set(entry(1, score=5, notes="", customLists=[])).issubset(SCHEMA["entry"])
    assert set(group([])).issubset(SCHEMA["group"])
    assert set(page("empty", 1)).issubset(SCHEMA["collection"])
    assert SCHEMA["arguments"] == {"score": ["format"], "customLists": ["asArray"]}
    print(
        "Two chunks, four unique entries, explicit clears, unknown fields and custom-only membership verified"
    )
    first = {
        "auth": auth(upstream),
        "domain": "MEDIA_DOMAIN_ANIME",
        "page": {"pageSize": 2},
    }
    res = call(origin, SERVICE + "ListRemoteEntries", first)
    assert res["entries"] == entries[:2]
    first["page"]["pageToken"] = res["page"]["nextPageToken"]
    assert call(origin, SERVICE + "ListRemoteEntries", first)["entries"] == entries[2:]
    for bad in [
        {"accountHandle": "linked"},
        {**auth(upstream), "accountHandle": "other"},
        {**auth(upstream), "accessToken": "invalid"},
    ]:
        delta(origin, upstream, 401, auth=bad)
        assert not upstream.chunks
    delta(origin, upstream, 400, domain="MEDIA_DOMAIN_MOVIE")
    delta(origin, upstream, 400, pageToken="unexpected")
    for upstream.mode in (
        "missing",
        "no-more-flag",
        "no-entries",
        "stalled",
        "inconsistent",
        "score",
        "partial",
    ):
        delta(origin, upstream, 503)
        assert upstream.chunks == [1, 2]
    upstream.mode = "limit"
    delta(origin, upstream, 400)
    assert upstream.chunks == list(range(1, 23))
    upstream.mode = "empty"
    empty = delta(origin, upstream)
    assert empty["isFullSnapshot"] and not empty.get("upserted")
    print(
        "Wrong owner and incomplete snapshots rejected, including 11,000-entry truncation boundary"
    )
    upstream.mode = "outage"
    assert call(origin, "healthz", expected=503)["state"] == "unhealthy"
    delta(origin, upstream, 503)
    upstream.mode = "limited"
    delta(origin, upstream, 429)
    assert call(origin, "healthz")["state"] == "degraded"
    time.sleep(1.1)
    upstream.mode = "normal"
    ready(origin)
    assert delta(origin, upstream) == snapshot
    print("Outage, throttling, recovery and private-field redaction verified")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine", choices=("docker", "podman"), default="docker")
    parser.add_argument("image")
    args = parser.parse_args()
    with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as upstream:
        upstream.test_key = secrets.token_hex(16)
        upstream.chunks = []
        upstream.mode = "normal"
        thread = threading.Thread(target=upstream.serve_forever, daemon=True)
        thread.start()
        try:
            with service(args, upstream) as origin:
                verify(origin, upstream)
        finally:
            upstream.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
