# -*- coding: utf-8 -*-
"""HTTP 薄客户端的离线用例：对着打桩服务跑，不需要真的 gen-model 服务。

打桩模式与仓内 `tests/python/test_gen_model_testing.py` 同款（ThreadingHTTPServer
录请求）。这一档钉的是**路由与报文形状**：方法、路径、查询串、请求体——
`docs/specs/web-service-api.md` 改了而客户端没跟上时在这里红，而不是等到对着
真服务调试时才发现。
"""

from __future__ import annotations

import json
import re
import threading
import urllib.parse
import warnings
from collections.abc import Sequence
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

from aios_client import (
    EXPECTED_SERVER_VERSION,
    AiosApiError,
    AiosClient,
    AiosVersionWarning,
    decode_mesh_batch,
)

pytestmark = pytest.mark.offline

REPO_ROOT = Path(__file__).resolve().parents[2]


def _crate_version() -> str:
    """仓库根 `Cargo.toml` 的 `package.version`——就是 /health 报的那个 version。"""
    text = (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")
    try:
        import tomllib  # 3.11+
    except ImportError:
        # abi3 wheel 支持到 3.10，那边没有 tomllib：退回只扫 [package] 段。
        section = text.split("[package]", 1)[1].split("\n[", 1)[0]
        match = re.search(r'^version\s*=\s*"([^"]+)"', section, re.MULTILINE)
        assert match, "Cargo.toml 的 [package] 段里找不到 version"
        return match.group(1)
    return tomllib.loads(text)["package"]["version"]


class _CustomSequence(Sequence[str]):
    """非 list/tuple 的自定义 collections.abc.Sequence 实现。"""

    def __init__(self, items: list[str]):
        self._items = list(items)

    def __getitem__(self, index):
        return self._items[index]

    def __len__(self) -> int:
        return len(self._items)


def _encode_mesh_batch_stream(frames: list[tuple[int, str, bytes]]) -> bytes:
    """按 src/web_service/mesh_batch.rs 的 PMB1/PMBE 布局构造桩响应。"""
    chunks = [b"PMB1" + len(frames).to_bytes(4, "little")]
    for status, key, payload in frames:
        key_bytes = key.encode("utf-8")
        key_pad = ((len(key_bytes) + 7) & ~7) - len(key_bytes)
        payload_pad = ((len(payload) + 7) & ~7) - len(payload)
        chunks.append(
            bytes([status, len(key_bytes), 0, 0])
            + len(payload).to_bytes(4, "little")
            + key_bytes
            + (b"\x00" * key_pad)
            + payload
            + (b"\x00" * payload_pad)
        )
    chunks.append(b"PMBE" + len(frames).to_bytes(4, "little"))
    return b"".join(chunks)


class _StubHandler(BaseHTTPRequestHandler):
    requests: list[dict] = []
    version: str = EXPECTED_SERVER_VERSION

    def log_message(self, *_args):  # 不往 pytest 输出里灌访问日志
        pass

    def _handle(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length) if length else b""
        body = json.loads(raw) if raw else None
        headers = {k.lower(): v for k, v in self.headers.items()}
        type(self).requests.append(
            {
                "method": self.command,
                "path": self.path,
                "body": body,
                "headers": headers,
            }
        )

        geometry = self.path.startswith("/api/v1/model/history/geometry")
        if isinstance(body, dict) and body.get("refno") == "boom":
            status, content_type, payload_bytes = (
                409,
                "application/json",
                json.dumps({"code": "conflict", "message": "夹具冲突"}).encode("utf-8"),
            )
        elif geometry and headers.get("if-none-match") == '"g:deadbeef"':
            self.send_response(304)
            self.send_header("ETag", '"g:deadbeef"')
            self.send_header("X-Sesno", "81")
            self.send_header("X-Session-Time", "2026-10-20T09:12:03+08:00")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        elif self.path == "/api/v1/meshes/batch":
            encoded = _encode_mesh_batch_stream(
                [(0, "1", b"unit box"), (1, "nope", b"")]
            )
            status, content_type, payload_bytes = (
                200,
                "application/octet-stream",
                encoded,
            )
        elif self.path.startswith("/api/v1/meshes/"):
            status, content_type, payload_bytes = (
                200,
                "application/octet-stream",
                b"MESH-RAW-BYTES",
            )
        elif (
            self.path.startswith("/api/v1/rvm-check/runs/")
            and "/files/" in self.path
        ):
            status, content_type, payload_bytes = (
                200,
                "application/octet-stream",
                b"RVM-FILE-BYTES",
            )
        elif self.path.startswith("/api/v1/health"):
            status, content_type, payload_bytes = (
                200,
                "application/json",
                json.dumps(
                    {
                        "status": "ok",
                        "project": "AvevaMarineSample",
                        "version": type(self).version,
                    }
                ).encode("utf-8"),
            )
        else:
            status, content_type, payload_bytes = (
                200,
                "application/json",
                json.dumps({"ok": True}).encode("utf-8"),
            )
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        if geometry and status == 200:
            self.send_header("ETag", '"g:cafebabe"')
            self.send_header("X-Sesno", "81")
            self.send_header("X-Session-Time", "2026-10-20T09:12:03+08:00")
            self.send_header("Cache-Control", "no-cache")
        self.send_header("Content-Length", str(len(payload_bytes)))
        self.end_headers()
        self.wfile.write(payload_bytes)

    do_GET = _handle
    do_POST = _handle
    do_DELETE = _handle


@pytest.fixture()
def stub():
    """起一个随机端口的打桩服务，yield (base_url, handler 类)。"""
    _StubHandler.requests = []
    _StubHandler.version = EXPECTED_SERVER_VERSION
    server = ThreadingHTTPServer(("127.0.0.1", 0), _StubHandler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_address[1]}", _StubHandler
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def test_default_timeout_covers_server_generation_budget():
    client = AiosClient("http://127.0.0.1:8022")
    assert client.timeout >= 130.0


def test_rest_methods_hit_documented_routes(stub):
    base, handler = stub
    client = AiosClient(base, timeout=10)

    client.health()
    client.update_preview("AMS")
    client.update_execute("AMS", [7997, 7998])
    client.tasks(
        state="yielded",
        kind="data_batch",
        limit=5,
        before="2026-11-14T00:00:00Z",
    )
    client.task("task-1")
    client.task_changes("task-1", cursor=10, limit=50)
    client.model_generate(
        "24381_100677",
        force=True,
        project="AMS",
        mdb="/ALL",
        namespace="ams",
    )
    client.dbnums("AMS")
    client.queue()
    client.queue_pause()
    client.queue_resume()

    assert [(r["method"], r["path"]) for r in handler.requests] == [
        ("GET", "/api/v1/health"),
        ("POST", "/api/v1/update/preview"),
        ("POST", "/api/v1/update/execute"),
        (
            "GET",
            "/api/v1/tasks?state=yielded&kind=data_batch&limit=5&before=2026-11-14T00%3A00%3A00Z",
        ),
        ("GET", "/api/v1/tasks/task-1"),
        ("GET", "/api/v1/tasks/task-1/changes?cursor=10&limit=50"),
        ("POST", "/api/v1/model/generate"),
        ("GET", "/api/v1/dbnums?project=AMS"),
        ("GET", "/api/v1/queue"),
        ("POST", "/api/v1/queue/pause"),
        ("POST", "/api/v1/queue/resume"),
    ]
    bodies = {r["path"]: r["body"] for r in handler.requests}
    assert bodies["/api/v1/update/preview"] == {"project": "AMS"}
    assert bodies["/api/v1/update/execute"] == {
        "project": "AMS",
        "dbnums": [7997, 7998],
    }
    assert bodies["/api/v1/model/generate"] == {
        "refno": "24381_100677",
        "force": True,
        "project": "AMS",
        "mdb": "/ALL",
        "namespace": "ams",
    }


def test_model_generate_supports_refnos_list_and_validates_args(stub):
    base, handler = stub
    client = AiosClient(base, timeout=10)

    res = client.model_generate(
        refnos=["24381/1", "24381/2"],
        force=True,
        project="AMS",
    )
    assert isinstance(res, list) and len(res) == 2
    assert [(r["method"], r["path"], r["body"]) for r in handler.requests] == [
        (
            "POST",
            "/api/v1/model/generate",
            {"refno": "24381/1", "project": "AMS", "force": True},
        ),
        (
            "POST",
            "/api/v1/model/generate",
            {"refno": "24381/2", "project": "AMS", "force": True},
        ),
    ]

    with pytest.raises(ValueError):
        client.model_generate()
    with pytest.raises(ValueError):
        client.model_generate("24381/1", refnos=["24381/2"])
    with pytest.raises(ValueError):
        client.model_generate(refnos=[])
    with pytest.raises(TypeError):
        client.model_generate(refnos="24381/1")


def test_custom_sequence_parameters_are_not_treated_as_single_strings(stub):
    base, handler = stub
    client = AiosClient(base, timeout=10)

    res_pos = client.model_generate(_CustomSequence(["24381/10", "24381/11"]), project="AMS")
    res_kw = client.model_generate(refnos=_CustomSequence(["24381/12"]), force=True)
    client.model_records(_CustomSequence(["24381/10", "24381/11"]), limit=20)
    client.model_records(generation_roots=_CustomSequence(["24381/12"]), cursor=5)
    client.tree_roots(_CustomSequence(["SITE", "APPLDW"]), project="AMS")
    batch = client.meshes_batch(_CustomSequence(["1", "nope"]))

    assert isinstance(res_pos, list) and len(res_pos) == 2
    assert isinstance(res_kw, list) and len(res_kw) == 1
    assert batch["declared"] == 2
    assert [(r["method"], r["path"], r["body"]) for r in handler.requests] == [
        ("POST", "/api/v1/model/generate", {"refno": "24381/10", "project": "AMS"}),
        ("POST", "/api/v1/model/generate", {"refno": "24381/11", "project": "AMS"}),
        ("POST", "/api/v1/model/generate", {"refno": "24381/12", "force": True}),
        (
            "POST",
            "/api/v1/model/records",
            {"generation_roots": ["24381/10", "24381/11"], "limit": 20},
        ),
        (
            "POST",
            "/api/v1/model/records",
            {"generation_roots": ["24381/12"], "cursor": 5},
        ),
        ("GET", "/api/v1/tree/roots?nouns=SITE%2CAPPLDW&project=AMS", None),
        ("POST", "/api/v1/meshes/batch", {"keys": ["1", "nope"]}),
    ]

    with pytest.raises(TypeError):
        client.model_records(generation_roots="24381/1")
    with pytest.raises(TypeError):
        client.meshes_batch("1")


def test_model_ensure_is_deprecated_and_forwards_to_model_generate(stub):
    base, handler = stub
    client = AiosClient(base, timeout=10)

    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        client.model_ensure("24381_100677", force=True)

    assert any(issubclass(w.category, DeprecationWarning) for w in caught)
    assert handler.requests == [
        {
            "method": "POST",
            "path": "/api/v1/model/generate",
            "body": {"refno": "24381_100677", "force": True},
            "headers": handler.requests[0]["headers"],
        }
    ]


def test_optional_arguments_are_dropped_not_sent_as_null(stub):
    """None 的查询参数要整个不出现——服务端把 `project=` 当空字符串会走错分支。"""
    base, handler = stub
    client = AiosClient(base, timeout=10)
    client.dbnums()
    client.tasks()
    client.update_preview()
    assert [r["path"] for r in handler.requests] == [
        "/api/v1/dbnums",
        "/api/v1/tasks",
        "/api/v1/update/preview",
    ]
    assert handler.requests[-1]["body"] == {}


def test_model_delete_subtree_uses_delete_with_exact_confirmation_query(stub):
    base, handler = stub
    client = AiosClient(base, timeout=10)

    client.model_delete_subtree("24381/100677")
    client.model_delete_subtree("24381/100677", purge_meshes=True, project="AMS")

    assert [
        (r["method"], r["path"], r["body"]) for r in handler.requests
    ] == [
        (
            "DELETE",
            "/api/v1/model/subtree?refno=24381%2F100677&confirm=24381%2F100677",
            None,
        ),
        (
            "DELETE",
            "/api/v1/model/subtree?refno=24381%2F100677&confirm=24381%2F100677&project=AMS&purge_meshes=true",
            None,
        ),
    ]


def test_dbnum_and_maintenance_endpoints(stub):
    base, handler = stub
    client = AiosClient(base, timeout=10)

    client.model_ensure_dbnum(7997, project="AMS", mdb="/ALL", namespace="ams")
    client.model_rebuild_dbnum(7997, project="AMS")
    client.model_delete_dbnum(7997, purge_meshes=True, project="AMS")
    client.data_reinitialize(8000, project="AMS")
    client.data_delete_dbnum(8000, project="AMS")
    client.data_prune_above_preview(8000, 24, project="AMS")
    client.rooms_rebuild()
    client.storage_version_upgrade([7997, 8000], project="AMS", mdb="/ALL")

    assert [(r["method"], r["path"], r["body"]) for r in handler.requests] == [
        (
            "POST",
            "/api/v1/dbnums/7997/model/ensure",
            {"project": "AMS", "mdb": "/ALL", "namespace": "ams"},
        ),
        ("POST", "/api/v1/dbnums/7997/model/rebuild", {"project": "AMS"}),
        (
            "DELETE",
            "/api/v1/dbnums/7997/model?confirm=7997&project=AMS&purge_meshes=true",
            None,
        ),
        ("POST", "/api/v1/dbnums/8000/data/reinitialize", {"project": "AMS"}),
        (
            "DELETE",
            "/api/v1/dbnums/8000/data?confirm=8000&project=AMS",
            None,
        ),
        ("GET", "/api/v1/dbnums/8000/data/above/24?project=AMS", None),
        ("POST", "/api/v1/rooms/rebuild", {}),
        (
            "POST",
            "/api/v1/storage-version/upgrade",
            {"project": "AMS", "mdb": "/ALL", "dbnums": [7997, 8000]},
        ),
    ]


def test_model_records_and_status_queries(stub):
    base, handler = stub
    client = AiosClient(base, timeout=10)

    client.model_records("24381/100677", limit=100, cursor=0, project="AMS")
    client.model_records(generation_roots=["24381/1", "24381/2"], limit=50)
    client.node_model_status("24381/535", project="AMS")
    client.dbnum_model_roots(7997, task_id="task-7", ready=True, project="AMS")

    assert [(r["method"], r["path"], r["body"]) for r in handler.requests] == [
        (
            "POST",
            "/api/v1/model/records",
            {
                "project": "AMS",
                "generation_root": "24381/100677",
                "limit": 100,
                "cursor": 0,
            },
        ),
        (
            "POST",
            "/api/v1/model/records",
            {"generation_roots": ["24381/1", "24381/2"], "limit": 50},
        ),
        (
            "GET",
            "/api/v1/node/model-status?refno=24381%2F535&project=AMS",
            None,
        ),
        (
            "GET",
            "/api/v1/dbnums/7997/model/roots?task_id=task-7&ready=true&project=AMS",
            None,
        ),
    ]

    with pytest.raises(ValueError):
        client.model_records()
    with pytest.raises(ValueError):
        client.model_records("24381/1", generation_roots=["24381/2"])


def test_version_views_and_history_endpoints(stub):
    base, handler = stub
    client = AiosClient(base, timeout=10)

    client.model_versions(7997, "24381/100677", since_sesno=10, limit=100)
    client.element_versions(7997, "24381/100690", since_sesno=10, limit=50)
    client.node_versions(7997, "24381/2", scope="subtree", since_sesno=5, limit=200)
    client.node_versions_resolve(
        7997,
        "24381/2",
        "2026-10-20T09:12:03+08:00",
        scope="self",
    )
    client.node_diff_summary(7997, "24381/2", 81, 88, scope="subtree")
    client.model_history_generate(7997, "24381/100677", sesno=81, project="AMS")
    client.model_history_generate(
        7997,
        "24381/100677",
        time="2026-10-20T09:12:03+08:00",
        project="AMS",
    )
    client.model_history_generate(7997, "24381/100677")
    client.model_history_query(
        "24381_100677@81",
        "attributes",
        {"refno": "24381/100677"},
    )
    hit = client.model_history_geometry(7997, "24381_100677", sesno=81)
    not_modified = client.model_history_geometry(
        7997,
        "24381_100677",
        sesno=81,
        if_none_match='"g:deadbeef"',
    )
    client.model_history_get("24381_100677@81")
    client.model_history_drop("24381_100677@81")

    assert hit == b'{"ok": true}'
    assert not_modified is None
    assert [(r["method"], r["path"], r["body"]) for r in handler.requests] == [
        (
            "GET",
            "/api/v1/model/versions?dbnum=7997&refno=24381%2F100677&since_sesno=10&limit=100",
            None,
        ),
        (
            "GET",
            "/api/v1/element/versions?dbnum=7997&refno=24381%2F100690&since_sesno=10&limit=50",
            None,
        ),
        (
            "GET",
            "/api/v1/node/versions?dbnum=7997&refno=24381%2F2&scope=subtree&since_sesno=5&limit=200",
            None,
        ),
        (
            "GET",
            "/api/v1/node/versions/resolve?dbnum=7997&refno=24381%2F2&scope=self&at=2026-10-20T09%3A12%3A03%2B08%3A00",
            None,
        ),
        (
            "GET",
            "/api/v1/node/diff-summary?dbnum=7997&refno=24381%2F2&a=81&b=88&scope=subtree",
            None,
        ),
        (
            "POST",
            "/api/v1/model/history/generate",
            {"dbnum": 7997, "refno": "24381/100677", "project": "AMS", "sesno": 81},
        ),
        (
            "POST",
            "/api/v1/model/history/generate",
            {
                "dbnum": 7997,
                "refno": "24381/100677",
                "project": "AMS",
                "time": "2026-10-20T09:12:03+08:00",
            },
        ),
        (
            "POST",
            "/api/v1/model/history/generate",
            {"dbnum": 7997, "refno": "24381/100677"},
        ),
        (
            "POST",
            "/api/v1/model/history/query",
            {
                "snapshot_key": "24381_100677@81",
                "tool": "attributes",
                "arguments": {"refno": "24381/100677"},
            },
        ),
        (
            "GET",
            "/api/v1/model/history/geometry?dbnum=7997&unit_refno=24381_100677&sesno=81",
            None,
        ),
        (
            "GET",
            "/api/v1/model/history/geometry?dbnum=7997&unit_refno=24381_100677&sesno=81",
            None,
        ),
        ("GET", "/api/v1/model/history/24381_100677%4081", None),
        ("DELETE", "/api/v1/model/history/24381_100677%4081", None),
    ]
    assert handler.requests[10]["headers"].get("if-none-match") == '"g:deadbeef"'

    with pytest.raises(ValueError):
        client.model_history_generate(
            7997,
            "24381/100677",
            sesno=81,
            time="2026-10-20T09:12:03+08:00",
        )


def test_direct_tree_mesh_and_rvm_check_endpoints(stub):
    base, handler = stub
    client = AiosClient(base, timeout=10)

    client.tree_roots(["SITE", "APPLDW"], project="AMS")
    client.tree_children("24381/2", resolved=True)
    client.tree_ancestors("24381/100677")
    mesh_raw = client.mesh_bytes("abc_1", lod=1)
    mesh_l0 = client.mesh_bytes("abc_1", lod=0)
    glb_raw = client.mesh_bytes("abc_1.glb")
    batch = client.meshes_batch(["1", "nope"], lod=0)
    batch_raw = client.meshes_batch(["1", "nope"], decode=False)
    client.rvm_check_defaults()
    client.rvm_check_runs("rvm-1")
    client.rvm_check_runs(
        refno="24381/100",
        root_refno="24381/2",
        unit="zone",
        dbnum=7997,
        verdict="pass",
        status="ok",
        source="cli",
        batch_id="b-0",
        project="AMS",
        before=1700000100,
        limit=10,
    )
    client.rvm_check_history(
        refno="24381/101",
        root_refno="24381/2",
        unit="root",
        dbnum=7997,
        verdict="fail",
        status="done",
        source="web",
        batch_id="b-1",
        project="AMS",
        before=1700000000,
        limit=20,
    )
    client.rvm_check_rollup(
        refno="24381/102",
        root_refno="24381/2",
        unit="zone",
        dbnum=7997,
        verdict="pass",
        status="ok",
        source="batch",
        batch_id="b-1",
        project="AMS",
        before=1700000000,
        limit=5,
    )
    client.rvm_check_mismatches(
        run_id="r-1",
        refno="24381/10",
        root_refno="24381/2",
        dbnum=7997,
        batch_id="b-1",
        source="web",
        category="geometry",
        reason_kind="bbox_diff",
        noun="ELBO",
        severity="error",
        limit=50,
        offset=10,
    )
    client.rvm_check_reasons(
        run_id="r-1",
        refno="24381/10",
        root_refno="24381/2",
        dbnum=7997,
        batch_id="b-1",
        source="web",
        category="geometry",
        reason_kind="missing_mesh",
        noun="VALV",
        severity="warning",
        limit=25,
        offset=5,
    )
    client.rvm_check_elements(
        refno="24381/10",
        unit_refno="24381/5",
        root_refno="24381/2",
        dbnum=7997,
        batch_id="b-1",
        run_id="r-1",
        source="cli",
        noun="PIPE",
        grade="exact",
        severity="ok",
        passed=True,
        kind_match=True,
        derived=False,
        refno_resolved=True,
        limit=100,
        offset=0,
    )
    client.rvm_check_element_grades(
        refno="24381/10",
        unit_refno="24381/5",
        root_refno="24381/2",
        dbnum=7997,
        batch_id="b-1",
        run_id="r-1",
        source="cli",
        noun="PIPE",
        grade="chord",
        severity="info",
        passed=False,
        kind_match=False,
        derived=True,
        refno_resolved=False,
        limit=50,
        offset=20,
    )

    assert mesh_raw == b"MESH-RAW-BYTES"
    assert mesh_l0 == b"MESH-RAW-BYTES"
    assert glb_raw == b"MESH-RAW-BYTES"
    assert batch == {
        "declared": 2,
        "complete": True,
        "frames": [
            {"key": "1", "status": 0, "status_name": "found", "payload": b"unit box"},
            {"key": "nope", "status": 1, "status_name": "missing", "payload": b""},
        ],
    }
    assert decode_mesh_batch(batch_raw) == batch

    assert [(r["method"], r["path"].split("?")[0], r["body"]) for r in handler.requests] == [
        ("GET", "/api/v1/tree/roots", None),
        ("GET", "/api/v1/tree/children", None),
        ("GET", "/api/v1/tree/ancestors", None),
        ("GET", "/api/v1/meshes/abc_1.mesh", None),
        ("GET", "/api/v1/meshes/abc_1.mesh", None),
        ("GET", "/api/v1/meshes/abc_1.glb", None),
        ("POST", "/api/v1/meshes/batch", {"keys": ["1", "nope"], "lod": 0}),
        ("POST", "/api/v1/meshes/batch", {"keys": ["1", "nope"]}),
        ("GET", "/api/v1/rvm-check/defaults", None),
        ("GET", "/api/v1/rvm-check/runs/rvm-1", None),
        ("GET", "/api/v1/rvm-check/history", None),
        ("GET", "/api/v1/rvm-check/history", None),
        ("GET", "/api/v1/rvm-check/rollup", None),
        ("GET", "/api/v1/rvm-check/mismatches", None),
        ("GET", "/api/v1/rvm-check/reasons", None),
        ("GET", "/api/v1/rvm-check/elements", None),
        ("GET", "/api/v1/rvm-check/element-grades", None),
    ]

    queries = [
        {k: v[0] for k, v in urllib.parse.parse_qs(urllib.parse.urlparse(r["path"]).query).items()}
        for r in handler.requests
    ]
    assert queries[0] == {"nouns": "SITE,APPLDW", "project": "AMS"}
    assert queries[1] == {"refno": "24381/2", "resolved": "true"}
    assert queries[2] == {"refno": "24381/100677"}
    assert queries[3] == {"lod": "1"}
    assert queries[4] == {"lod": "0"}
    assert queries[5] == {}
    assert queries[10] == {
        "refno": "24381/100",
        "root_refno": "24381/2",
        "unit": "zone",
        "dbnum": "7997",
        "verdict": "pass",
        "status": "ok",
        "source": "cli",
        "batch_id": "b-0",
        "project": "AMS",
        "before": "1700000100",
        "limit": "10",
    }
    assert queries[11] == {
        "refno": "24381/101",
        "root_refno": "24381/2",
        "unit": "root",
        "dbnum": "7997",
        "verdict": "fail",
        "status": "done",
        "source": "web",
        "batch_id": "b-1",
        "project": "AMS",
        "before": "1700000000",
        "limit": "20",
    }
    assert queries[12] == {
        "refno": "24381/102",
        "root_refno": "24381/2",
        "unit": "zone",
        "dbnum": "7997",
        "verdict": "pass",
        "status": "ok",
        "source": "batch",
        "batch_id": "b-1",
        "project": "AMS",
        "before": "1700000000",
        "limit": "5",
    }
    assert queries[13] == {
        "run_id": "r-1",
        "refno": "24381/10",
        "root_refno": "24381/2",
        "dbnum": "7997",
        "batch_id": "b-1",
        "source": "web",
        "category": "geometry",
        "reason_kind": "bbox_diff",
        "noun": "ELBO",
        "severity": "error",
        "limit": "50",
        "offset": "10",
    }
    assert queries[14] == {
        "run_id": "r-1",
        "refno": "24381/10",
        "root_refno": "24381/2",
        "dbnum": "7997",
        "batch_id": "b-1",
        "source": "web",
        "category": "geometry",
        "reason_kind": "missing_mesh",
        "noun": "VALV",
        "severity": "warning",
        "limit": "25",
        "offset": "5",
    }
    assert queries[15] == {
        "refno": "24381/10",
        "unit_refno": "24381/5",
        "root_refno": "24381/2",
        "dbnum": "7997",
        "batch_id": "b-1",
        "run_id": "r-1",
        "source": "cli",
        "noun": "PIPE",
        "grade": "exact",
        "severity": "ok",
        "passed": "true",
        "kind_match": "true",
        "derived": "false",
        "refno_resolved": "true",
        "limit": "100",
        "offset": "0",
    }
    assert queries[16] == {
        "refno": "24381/10",
        "unit_refno": "24381/5",
        "root_refno": "24381/2",
        "dbnum": "7997",
        "batch_id": "b-1",
        "run_id": "r-1",
        "source": "cli",
        "noun": "PIPE",
        "grade": "chord",
        "severity": "info",
        "passed": "false",
        "kind_match": "false",
        "derived": "true",
        "refno_resolved": "false",
        "limit": "50",
        "offset": "20",
    }


def _query_map(path: str) -> dict[str, str]:
    parsed = urllib.parse.urlparse(path)
    return {
        key: values[0]
        for key, values in urllib.parse.parse_qs(parsed.query, keep_blank_values=True).items()
    }


def test_mesh_batch_lod_suffix_and_geometry_headers(stub):
    base, handler = stub
    client = AiosClient(base, timeout=10)

    with pytest.raises(ValueError, match="mesh_bytes"):
        client.meshes_batch(["abc"], lod=1)
    with pytest.raises(ValueError, match="不能带 .mesh/.glb"):
        client.meshes_batch(["abc.mesh"])
    with pytest.raises(ValueError, match="不能带 .mesh/.glb"):
        client.meshes_batch(["abc.GLB"])
    with pytest.raises(ValueError, match="不能带 .mesh/.glb"):
        client.meshes_batch(["a.b"])
    with pytest.raises(ValueError, match="互斥"):
        client.model_history_geometry(
            7997,
            "24381_100677",
            sesno=81,
            time="2026-10-20T09:12:03+08:00",
        )
    assert handler.requests == []

    meta = client.model_history_geometry_with_meta(7997, "24381_100677", sesno=81)
    assert meta == {
        "data": b'{"ok": true}',
        "etag": '"g:cafebabe"',
        "sesno": "81",
        "session_time": "2026-10-20T09:12:03+08:00",
        "not_modified": False,
    }
    stale = client.model_history_geometry(
        7997,
        "24381_100677",
        time="2026-10-20T09:12:03+08:00",
        if_none_match='"g:deadbeef"',
        include_headers=True,
    )
    assert stale == {
        "data": None,
        "etag": '"g:deadbeef"',
        "sesno": "81",
        "session_time": "2026-10-20T09:12:03+08:00",
        "not_modified": True,
    }
    assert handler.requests[0]["path"] == (
        "/api/v1/model/history/geometry?dbnum=7997&unit_refno=24381_100677&sesno=81"
    )
    assert handler.requests[1]["headers"].get("if-none-match") == '"g:deadbeef"'
    assert "sesno=" not in handler.requests[1]["path"]
    assert "time=" in handler.requests[1]["path"]


def test_added_endpoints_match_server_contracts(stub):
    base, handler = stub
    client = AiosClient(base, timeout=10)
    identity = {"project": "AMS", "mdb": "/ALL", "namespace": "ams"}

    client.search("PIPE", limit=5, cursor=0, **identity)
    client.query("attributes", {"refno": "24381/1"}, **identity)
    client.spatial_nearby(
        refno="24381/100677",
        source_mode="bran_centerline",
        x=1.5,
        y=2,
        z=3,
        radius=5000,
        shape="sphere",
        nouns=["PIPE", "ELBO"],
        keyword="cup",
        sort="distance",
        include_self=False,
        include_negative=True,
        dbnums=[7997, 8000],
        rooms=["24381/9", "24381_10"],
        spec_values=[0, 2],
        page=2,
        per_page=100,
        **identity,
    )
    client.spatial_nearby_branches(
        refno="24381/100",
        radius=3000,
        page=1,
        per_page=50,
        project="AMS",
    )
    client.spatial_nearby_refnos(
        refno="24381/100",
        source_mode="aabb",
        project="AMS",
    )
    client.spatial_nearby_tree(
        refno="24381/100",
        rooms="24381/9",
        radius=1000,
        unit="24381/55",
        other_noun="PIPE",
        tubes=True,
        project="AMS",
    )
    client.spatial_rooms(**identity)
    client.spatial_room_tree(
        "24381/42",
        radius=0,
        shape="cube",
        nouns="WALL",
        keyword="room",
        sort="name",
        include_negative=False,
        dbnums="7997",
        spec_values="1",
        page=1,
        per_page=20,
        unit="24381/7",
        other_noun="EQUI",
        tubes=False,
        project="AMS",
    )
    client.spatial_nearest_clearance(
        source_refno="24381/100",
        source_mode="bran_centerline",
        target_groups=["wall", "column"],
        target_nouns=["WALL", "COLU"],
        group_by="target_groups",
        exclude_nouns="ATTA",
        radius=5000,
        scope="all_loaded",
        dbnums=[7997],
        max_per_group=1,
        include_self=False,
        surface=True,
        debug=False,
        project="AMS",
    )
    client.spatial_centerline("24381/100", project="AMS")
    client.spatial_surface_clearance(
        source_refno="24381/1",
        target_refno="24381/2",
        target_kind="wall",
        perpendicular=True,
        max_distance_mm=50000,
        debug=False,
        project="AMS",
    )
    client.spatial_negative_nouns(project="AMS")
    client.element_attributes("24381/100677", **identity)
    client.element_attribute_history(
        7997,
        "24381/100677",
        since_sesno=10,
        limit=100,
        project="AMS",
    )
    client.element_attribute_diff(7997, "24381/100677", 81, 88, project="AMS")
    client.element_attributes_at(7997, "24381/100677", 81, project="AMS")
    client.element_ptset("24381/145031", include_members=True, project="AMS")
    client.element_plines("24381/177301", project="AMS")
    client.element_ensure("24381/100677", depth=2, project="AMS")
    client.mesh_lod1_backfill([7997, 8000], **identity)
    client.mesh_lod1_backfill_status("mesh-lod1-1")
    client.rvm_check_preflight(
        install_dir=r"C:\e3d",
        projects_dir=r"D:\proj",
        project_name="AMS",
        e3d_project="SAM",
        username="user",
        password="secret",
        e3d_mdb="ALL",
        try_login=True,
        **identity,
    )
    client.rvm_check_start_run(
        "user",
        "secret",
        "24381/100677",
        install_dir=r"C:\e3d",
        projects_dir=r"D:\proj",
        project_name="AMS",
        e3d_project="SAM",
        e3d_mdb="ALL",
        **identity,
    )
    artifact = client.rvm_check_run_file("rvm-1", "compare.json")
    client.group_write(
        [
            {"kind": "create_world", "world": "24381/1", "name": "WL-1"},
            {"kind": "create_set", "gpwl": "existing:24381/2", "name": "SET-1"},
            {
                "kind": "add_member",
                "gpset": "in_batch:1",
                "target": "24381/3",
                "at": {"kind": "after", "anchor": "24381/4"},
            },
            {"kind": "set_rules", "gpset": "existing:24381/5", "scosel": [1, 2]},
        ],
        project="AMS",
    )
    client.mbd_pipe("24383/99996")
    client.mbd_object("24381/100677")

    assert artifact == b"RVM-FILE-BYTES"
    assert [(item["method"], item["path"].split("?", 1)[0], item["body"]) for item in handler.requests] == [
        ("GET", "/api/v1/search", None),
        (
            "POST",
            "/api/v1/query",
            {
                "tool": "attributes",
                "arguments": {"refno": "24381/1"},
                **identity,
            },
        ),
        ("GET", "/api/v1/spatial/nearby", None),
        ("GET", "/api/v1/spatial/nearby/branches", None),
        ("GET", "/api/v1/spatial/nearby/refnos", None),
        ("GET", "/api/v1/spatial/nearby/tree", None),
        ("GET", "/api/v1/spatial/rooms", None),
        ("GET", "/api/v1/spatial/rooms/24381_42/tree", None),
        ("GET", "/api/v1/spatial/nearest-clearance", None),
        ("GET", "/api/v1/spatial/centerline", None),
        ("GET", "/api/v1/spatial/surface-clearance", None),
        ("GET", "/api/v1/spatial/negative-nouns", None),
        ("POST", "/api/v1/element/attributes", {"refno": "24381/100677", **identity}),
        ("GET", "/api/v1/element/attribute-history", None),
        ("GET", "/api/v1/element/attribute-diff", None),
        ("GET", "/api/v1/element/attributes-at", None),
        (
            "POST",
            "/api/v1/element/ptset",
            {"refno": "24381/145031", "include_members": True, "project": "AMS"},
        ),
        (
            "POST",
            "/api/v1/element/plines",
            {"refno": "24381/177301", "project": "AMS"},
        ),
        (
            "POST",
            "/api/v1/element/ensure",
            {"refno": "24381/100677", "depth": 2, "project": "AMS"},
        ),
        (
            "POST",
            "/api/v1/mesh-lod1/backfill",
            {"dbnums": [7997, 8000], **identity},
        ),
        ("GET", "/api/v1/mesh-lod1/backfill/mesh-lod1-1", None),
        (
            "POST",
            "/api/v1/rvm-check/preflight",
            {
                "install_dir": r"C:\e3d",
                "projects_dir": r"D:\proj",
                "project_name": "AMS",
                "e3d_project": "SAM",
                "username": "user",
                "password": "secret",
                "e3d_mdb": "ALL",
                "try_login": True,
                **identity,
            },
        ),
        (
            "POST",
            "/api/v1/rvm-check/runs",
            {
                "username": "user",
                "password": "secret",
                "refno": "24381/100677",
                "install_dir": r"C:\e3d",
                "projects_dir": r"D:\proj",
                "project_name": "AMS",
                "e3d_project": "SAM",
                "e3d_mdb": "ALL",
                **identity,
            },
        ),
        ("GET", "/api/v1/rvm-check/runs/rvm-1/files/compare.json", None),
        (
            "POST",
            "/api/v1/group/write",
            {
                "ops": [
                    {"kind": "create_world", "world": "24381/1", "name": "WL-1"},
                    {"kind": "create_set", "gpwl": "existing:24381/2", "name": "SET-1"},
                    {
                        "kind": "add_member",
                        "gpset": "in_batch:1",
                        "target": "24381/3",
                        "at": {"kind": "after", "anchor": "24381/4"},
                    },
                    {"kind": "set_rules", "gpset": "existing:24381/5", "scosel": [1, 2]},
                ],
                "project": "AMS",
            },
        ),
        ("GET", "/api/mbd/v2/pipe/24383_99996", None),
        ("GET", "/api/mbd/v2/object/24381_100677", None),
    ]

    queries = [_query_map(item["path"]) for item in handler.requests]
    assert queries[0] == {
        "query": "PIPE",
        "limit": "5",
        "cursor": "0",
        **identity,
    }
    assert queries[2] == {
        "refno": "24381/100677",
        "source_mode": "bran_centerline",
        "x": "1.5",
        "y": "2",
        "z": "3",
        "radius": "5000",
        "shape": "sphere",
        "nouns": "PIPE,ELBO",
        "keyword": "cup",
        "sort": "distance",
        "include_self": "false",
        "include_negative": "true",
        "dbnums": "7997,8000",
        "rooms": "24381/9,24381_10",
        "spec_values": "0,2",
        "page": "2",
        "per_page": "100",
        **identity,
    }
    assert queries[3] == {
        "refno": "24381/100",
        "radius": "3000",
        "page": "1",
        "per_page": "50",
        "project": "AMS",
    }
    assert queries[4] == {
        "refno": "24381/100",
        "source_mode": "aabb",
        "project": "AMS",
    }
    assert queries[5] == {
        "refno": "24381/100",
        "rooms": "24381/9",
        "radius": "1000",
        "unit": "24381/55",
        "other_noun": "PIPE",
        "tubes": "true",
        "project": "AMS",
    }
    assert queries[6] == identity
    assert queries[7] == {
        "radius": "0",
        "shape": "cube",
        "nouns": "WALL",
        "keyword": "room",
        "sort": "name",
        "include_negative": "false",
        "dbnums": "7997",
        "spec_values": "1",
        "page": "1",
        "per_page": "20",
        "unit": "24381/7",
        "other_noun": "EQUI",
        "tubes": "false",
        "project": "AMS",
    }
    assert queries[8] == {
        "source_refno": "24381/100",
        "source_mode": "bran_centerline",
        "target_groups": "wall,column",
        "target_nouns": "WALL,COLU",
        "group_by": "target_groups",
        "exclude_nouns": "ATTA",
        "radius": "5000",
        "scope": "all_loaded",
        "dbnums": "7997",
        "max_per_group": "1",
        "include_self": "false",
        "surface": "true",
        "debug": "false",
        "project": "AMS",
    }
    assert queries[9] == {"refno": "24381/100", "project": "AMS"}
    assert queries[10] == {
        "source_refno": "24381/1",
        "target_refno": "24381/2",
        "target_kind": "wall",
        "perpendicular": "true",
        "max_distance_mm": "50000",
        "debug": "false",
        "project": "AMS",
    }
    assert queries[11] == {"project": "AMS"}
    assert queries[13] == {
        "dbnum": "7997",
        "refno": "24381/100677",
        "since_sesno": "10",
        "limit": "100",
        "project": "AMS",
    }
    assert queries[14] == {
        "dbnum": "7997",
        "refno": "24381/100677",
        "a": "81",
        "b": "88",
        "project": "AMS",
    }
    assert queries[15] == {
        "dbnum": "7997",
        "refno": "24381/100677",
        "sesno": "81",
        "project": "AMS",
    }


def test_decode_mesh_batch_statuses_truncation_and_invalid_frames():
    stream = _encode_mesh_batch_stream(
        [
            (0, "k0", b"payload-0"),
            (1, "k1", b""),
            (2, "k2", b""),
            (3, "k3", b""),
            (99, "k4", b""),
        ]
    )
    decoded = decode_mesh_batch(stream)
    assert decoded["declared"] == 5
    assert decoded["complete"] is True
    assert [(f["key"], f["status"], f["status_name"], f["payload"]) for f in decoded["frames"]] == [
        ("k0", 0, "found", b"payload-0"),
        ("k1", 1, "missing", b""),
        ("k2", 2, "read_failed", b""),
        ("k3", 3, "deferred", b""),
        ("k4", 99, "unknown", b""),
    ]

    # 仅缺少流尾：已有帧保留，complete=False
    missing_trailer = decode_mesh_batch(stream[:-8])
    assert missing_trailer["complete"] is False
    assert len(missing_trailer["frames"]) == 5

    # 流尾魔数或帧数不对：complete=False
    bad_trailer_magic = decode_mesh_batch(stream[:-8] + b"BAD!" + (5).to_bytes(4, "little"))
    assert bad_trailer_magic["complete"] is False
    bad_trailer_count = decode_mesh_batch(stream[:-8] + b"PMBE" + (4).to_bytes(4, "little"))
    assert bad_trailer_count["complete"] is False

    # 在最后一帧内容/帧头中间截断：仅保留已完整收到的帧，complete=False
    two_frames = _encode_mesh_batch_stream([(0, "a", b"12345678"), (0, "b", b"abcdefgh")])
    mid_second_payload = decode_mesh_batch(two_frames[:-12])
    assert mid_second_payload["complete"] is False
    assert [f["key"] for f in mid_second_payload["frames"]] == ["a"]

    mid_second_header = decode_mesh_batch(two_frames[: 8 + 24 + 4])
    assert mid_second_header["complete"] is False
    assert [f["key"] for f in mid_second_header["frames"]] == ["a"]

    # 无效流头 / 非法帧头字段 / 非 UTF-8 键应明确报错
    for bad_header in (b"", b"PMB", b"XXXX\x00\x00\x00\x00"):
        with pytest.raises(ValueError):
            decode_mesh_batch(bad_header)

    nonzero_reserved = b"PMB1" + (1).to_bytes(4, "little") + bytes([0, 1, 1, 0]) + (0).to_bytes(4, "little") + b"a\x00\x00\x00\x00\x00\x00\x00" + b"PMBE" + (1).to_bytes(4, "little")
    with pytest.raises(ValueError):
        decode_mesh_batch(nonzero_reserved)

    zero_key_len = b"PMB1" + (1).to_bytes(4, "little") + bytes([1, 0, 0, 0]) + (0).to_bytes(4, "little") + b"PMBE" + (1).to_bytes(4, "little")
    with pytest.raises(ValueError):
        decode_mesh_batch(zero_key_len)

    invalid_utf8_key = b"PMB1" + (1).to_bytes(4, "little") + bytes([1, 2, 0, 0]) + (0).to_bytes(4, "little") + b"\xff\xfe" + (b"\x00" * 6) + b"PMBE" + (1).to_bytes(4, "little")
    with pytest.raises(ValueError):
        decode_mesh_batch(invalid_utf8_key)


def test_non_2xx_raises_api_error_with_payload(stub):
    base, _handler = stub
    client = AiosClient(base, timeout=10)
    with pytest.raises(AiosApiError) as caught:
        client.model_generate("boom")
    assert caught.value.status == 409
    assert caught.value.payload["code"] == "conflict"
    assert "409" in str(caught.value)


def test_version_mismatch_warns_once(stub):
    base, handler = stub
    handler.version = "0.1.13"
    client = AiosClient(base, timeout=10)
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        client.health()
        client.health()
    drift = [w for w in caught if issubclass(w.category, AiosVersionWarning)]
    assert len(drift) == 1, "同一个 client 反复 health 不该刷屏"
    assert "0.1.13" in str(drift[0].message)
    assert EXPECTED_SERVER_VERSION in str(drift[0].message)


def test_matching_version_is_silent(stub):
    base, _handler = stub
    client = AiosClient(base, timeout=10)
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        client.health()
    assert [w for w in caught if issubclass(w.category, AiosVersionWarning)] == []


def test_version_check_can_be_disabled(stub):
    base, handler = stub
    handler.version = "9.9.9"
    client = AiosClient(base, timeout=10, expected_version=None)
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        client.health()
    assert [w for w in caught if issubclass(w.category, AiosVersionWarning)] == []


def test_expected_version_tracks_the_crate_version():
    """护栏自己不许漂。

    `EXPECTED_SERVER_VERSION` 是手抄常量：`chore(release)` 把 `Cargo.toml` 升上去
    而没人同步它的话，护栏会拿旧版本号去对表，从「提醒你版本不一致」退化成
    「对着新服务端瞎报警 / 对着老服务端不报警」。让 CI 在 bump 那一刻就红，
    比事后对着 0.1.13 的部署包查半天便宜得多（那正是加这条护栏的起因）。
    """
    crate = _crate_version()
    assert EXPECTED_SERVER_VERSION == crate, (
        f"aios_client.EXPECTED_SERVER_VERSION={EXPECTED_SERVER_VERSION!r} 与 "
        f"Cargo.toml 的 {crate!r} 对不上——升版本时同步改 python/aios_client.py 的常量"
    )
