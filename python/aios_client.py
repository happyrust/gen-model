# -*- coding: utf-8 -*-
"""gen-model Web 服务（REST + WebSocket）的薄客户端，按 docs/specs/web-service-api.md 1:1 封装。

与 pyo3 绑定（aios_db）的分工：**服务在跑 → 用本客户端观察**（任务注册表 / 队列
快照 / 实时进度只活在服务进程内存里）；**服务停了 → 用 aios_db 深入**（直调内部
函数）。两边字段同源（同一份 serde 输出）。

REST 只用标准库；`watch_tasks()` 需要 `websocket-client`（缺了会提示安装）。

用法:
    from aios_client import AiosClient
    c = AiosClient()                     # 默认 http://127.0.0.1:8022
    print(c.health())
    print(c.update_preview())
    for ev in c.watch_tasks():
        print(ev["type"], ev.get("task_id"))
"""

from __future__ import annotations

import json
import urllib.error
import urllib.parse
import urllib.request
import warnings
from collections.abc import Iterator, Sequence
from typing import Any

# 本文件跟着走的服务端版本（= 仓库根 Cargo.toml 的 package.version）。字段面按
# docs/specs/web-service-api.md 演进，客户端与在跑服务不同版时先打个招呼——实测
# 踩过 0.1.13 的绑定对着 0.1.16 的部署包查半天的坑。只 warning 不报错：跨版本
# 多数字段仍然通用，硬拦会把「凑合能用」变成「完全不能用」。
#
# 手抄常量，靠测试自锁：`python/tests/test_client_offline.py::
# test_expected_version_tracks_the_crate_version` 会拿它跟 Cargo.toml 对表，
# release bump 忘了同步这里，CI 的离线档立刻红。
EXPECTED_SERVER_VERSION = "0.1.66"

MESH_BATCH_STREAM_MAGIC = b"PMB1"
MESH_BATCH_TRAILER_MAGIC = b"PMBE"
MESH_BATCH_STATUS_NAMES = {
    0: "found",
    1: "missing",
    2: "read_failed",
    3: "deferred",
}


class AiosVersionWarning(UserWarning):
    """在跑服务的版本与 `EXPECTED_SERVER_VERSION` 不一致。"""


class AiosApiError(RuntimeError):
    """非 2xx 响应；携带服务端错误结构 { code, message, detail }。"""

    def __init__(self, status: int, payload: Any):
        self.status = status
        self.payload = payload
        code = payload.get("code") if isinstance(payload, dict) else None
        message = payload.get("message") if isinstance(payload, dict) else payload
        super().__init__(f"HTTP {status} {code}: {message}")


def _ceil8(length: int) -> int:
    return (length + 7) & ~7


def decode_mesh_batch(raw: bytes) -> dict[str, Any]:
    """解包 `POST /api/v1/meshes/batch` 返回的 PMB1/PMBE 二进制流。"""
    if len(raw) < 8 or raw[:4] != MESH_BATCH_STREAM_MAGIC:
        raise ValueError("invalid mesh batch stream header (expected PMB1)")
    declared = int.from_bytes(raw[4:8], "little")
    at = 8
    frames: list[dict[str, Any]] = []
    truncated = False
    for _ in range(declared):
        if at + 8 > len(raw):
            truncated = True
            break
        status = raw[at]
        key_len = raw[at + 1]
        if raw[at + 2 : at + 4] != b"\x00\x00":
            raise ValueError("invalid mesh batch frame (non-zero reserved bytes)")
        if key_len == 0 or key_len > 128:
            raise ValueError(f"invalid mesh batch frame key_len={key_len}")
        payload_len = int.from_bytes(raw[at + 4 : at + 8], "little")
        key_at = at + 8
        payload_at = key_at + _ceil8(key_len)
        next_at = payload_at + _ceil8(payload_len)
        if next_at > len(raw):
            truncated = True
            break
        key = raw[key_at : key_at + key_len].decode("utf-8")
        payload = raw[payload_at : payload_at + payload_len]
        frames.append(
            {
                "key": key,
                "status": status,
                "status_name": MESH_BATCH_STATUS_NAMES.get(status, "unknown"),
                "payload": payload,
            }
        )
        at = next_at
    complete = (
        not truncated
        and len(raw) == at + 8
        and raw[at : at + 4] == MESH_BATCH_TRAILER_MAGIC
        and int.from_bytes(raw[at + 4 : at + 8], "little") == declared
    )
    return {
        "declared": declared,
        "complete": complete,
        "frames": frames,
    }


def _csv(value: Any) -> Any:
    """把序列收成服务端按字串解析的逗号分隔参数；`str` / 标量原样留下。"""
    if value is None or isinstance(value, str):
        return value
    if isinstance(value, (bytes, bytearray)):
        raise TypeError("逗号分隔参数必须是 str 或序列，不能是 bytes")
    if isinstance(value, Sequence):
        items = [str(item) for item in value]
        if not items:
            return None
        return ",".join(items)
    return value


def _path_refno(refno: str) -> str:
    """路径段里的 refno：`a/b` 收成 `a_b` 再百分号编码。

    `/spatial/rooms/{refno}/tree` 与 `/api/mbd/v2/{pipe,object}/{refno}` 的路径里不能出现 `/`，
    否则路由对不上；服务端房间树的错误信息也写明应为 `a_b`。
    """
    text = str(refno).strip().replace("/", "_")
    if not text:
        raise ValueError("refno 不能为空")
    return urllib.parse.quote(text, safe="")


def _reject_mesh_batch_key(key: str) -> None:
    """`POST /meshes/batch` 的键与 `is_valid_geo_hash` 对齐：不接受 `.`，也不剥后缀。"""
    if not isinstance(key, str):
        raise TypeError(f"meshes/batch 的 key 必须是 str: {key!r}")
    if "." in key:
        raise ValueError(
            "meshes/batch 的 keys 不能带 .mesh/.glb 后缀，也不能含 '.'："
            f"{key!r}。服务端 geo_hash 只允许字母、数字与下划线"
            "（mesh_batch.rs checked_keys），不会剥后缀；"
            "粗网格请用 mesh_bytes(..., lod=1)"
        )


class AiosClient:
    def __init__(
        self,
        base: str = "http://127.0.0.1:8022",
        timeout: float = 130.0,
        expected_version: str | None = EXPECTED_SERVER_VERSION,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ):
        # timeout 默认 130s：/model/generate 的服务端等待预算是 120s，客户端不能更短。
        self.base = base.rstrip("/")
        self.timeout = timeout
        # 传 None 关掉版本告警（明知在连老部署包时用）。
        self.expected_version = expected_version
        self._version_warned = False
        self.project = project
        self.mdb = mdb
        self.namespace = namespace

    # ── 基础设施 ────────────────────────────────────────────────────────────

    @staticmethod
    def _encode_query_value(value: Any) -> Any:
        if isinstance(value, bool):
            return "true" if value else "false"
        return value

    @staticmethod
    def _response_headers(message: Any) -> dict[str, str]:
        if message is None:
            return {}
        return {str(key).lower(): str(value) for key, value in message.items()}

    def _with_query(self, url: str, query: dict[str, Any] | None) -> str:
        if not query:
            return url
        filtered = {
            key: self._encode_query_value(value)
            for key, value in query.items()
            if value is not None
        }
        if not filtered:
            return url
        joiner = "&" if "?" in url else "?"
        return url + joiner + urllib.parse.urlencode(filtered)

    def _exchange(
        self,
        method: str,
        url: str,
        body: Any = None,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        *,
        timeout: float | None = None,
        allow_not_modified: bool = False,
    ) -> tuple[int, bytes, dict[str, str]]:
        target = self._with_query(url, query)
        data = json.dumps(body).encode("utf-8") if body is not None else None
        req_headers = {"Content-Type": "application/json; charset=utf-8"}
        if headers:
            req_headers.update(headers)
        request = urllib.request.Request(
            target,
            data=data,
            method=method,
            headers=req_headers,
        )
        effective_timeout = self.timeout if timeout is None else timeout
        try:
            with urllib.request.urlopen(request, timeout=effective_timeout) as response:
                return (
                    response.status,
                    response.read(),
                    self._response_headers(response.headers),
                )
        except urllib.error.HTTPError as error:
            response_headers = self._response_headers(error.headers)
            if allow_not_modified and error.code == 304:
                return 304, error.read(), response_headers
            raw = error.read()
            try:
                payload = json.loads(raw) if raw else {}
            except json.JSONDecodeError:
                payload = raw.decode("utf-8", "replace")
            raise AiosApiError(error.code, payload) from None

    def _identity(
        self,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, str]:
        identity: dict[str, str] = {}
        for key, explicit, default in (
            ("project", project, self.project),
            ("mdb", mdb, self.mdb),
            ("namespace", namespace, self.namespace),
        ):
            chosen = explicit if explicit is not None else default
            if chosen is not None:
                identity[key] = chosen
        return identity

    def _raw_request(
        self,
        method: str,
        path: str,
        body: Any = None,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        *,
        timeout: float | None = None,
        allow_not_modified: bool = False,
    ) -> tuple[int, bytes, dict[str, str]]:
        """请求 `/api/v1` 下的路径。`path` 形如 `/health`，不会再拼第二次前缀。"""
        return self._exchange(
            method,
            f"{self.base}/api/v1{path}",
            body=body,
            query=query,
            headers=headers,
            timeout=timeout,
            allow_not_modified=allow_not_modified,
        )

    def _request_url(
        self,
        method: str,
        full_url: str,
        body: Any = None,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        *,
        timeout: float | None = None,
        allow_not_modified: bool = False,
        raw: bool = False,
    ) -> Any:
        """请求不在 `/api/v1` 下的路径，或一条完整 URL。

        `full_url` 可以是 `https://host/api/mbd/v2/pipe/1_2`，也可以是以 `/` 开头的
        路径（例如 `/api/mbd/v2/pipe/1_2`，拼在 `self.base` 后面）。既有 `/api/v1`
        方法仍走 `_request`，不会改到这里。
        """
        if full_url.startswith(("http://", "https://")):
            url = full_url
        else:
            if not full_url.startswith("/"):
                raise ValueError(
                    "full_url 必须是绝对 URL，或以 / 开头的路径"
                    "（例如 /api/mbd/v2/pipe/1_2）"
                )
            url = f"{self.base}{full_url}"
        status, payload, _response_headers = self._exchange(
            method,
            url,
            body=body,
            query=query,
            headers=headers,
            timeout=timeout,
            allow_not_modified=allow_not_modified,
        )
        if raw or status == 304 or not payload:
            return None if status == 304 else payload
        return json.loads(payload)

    def _request(
        self,
        method: str,
        path: str,
        body: Any = None,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        *,
        timeout: float | None = None,
        allow_not_modified: bool = False,
    ) -> Any:
        status, raw, _response_headers = self._raw_request(
            method,
            path,
            body=body,
            query=query,
            headers=headers,
            timeout=timeout,
            allow_not_modified=allow_not_modified,
        )
        if status == 304 or not raw:
            return None
        return json.loads(raw)

    def _request_bytes(
        self,
        method: str,
        path: str,
        body: Any = None,
        query: dict[str, Any] | None = None,
        headers: dict[str, str] | None = None,
        *,
        timeout: float | None = None,
    ) -> bytes:
        _status, raw, _response_headers = self._raw_request(
            method,
            path,
            body=body,
            query=query,
            headers=headers,
            timeout=timeout,
        )
        return raw

    def _merge_body(
        self,
        fields: dict[str, Any],
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        body = {key: value for key, value in fields.items() if value is not None}
        body.update(self._identity(project, mdb, namespace))
        return body

    # ── REST 端点（§4）──────────────────────────────────────────────────────

    def health(self) -> dict:
        payload = self._request("GET", "/health")
        self._check_version(payload)
        return payload

    def _check_version(self, health: Any) -> None:
        """版本漂移只告警一次（同一 client 反复 health 不刷屏）。"""
        if self._version_warned or not self.expected_version:
            return
        actual = health.get("version") if isinstance(health, dict) else None
        if actual and actual != self.expected_version:
            self._version_warned = True
            warnings.warn(
                f"{self.base} 在跑的是 {actual}，本客户端跟的是 "
                f"{EXPECTED_SERVER_VERSION}——字段面可能有出入，对不上时先核版本",
                AiosVersionWarning,
                stacklevel=3,
            )

    def update_preview(
        self,
        project: str | None = None,
        *,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "POST",
            "/update/preview",
            self._identity(project, mdb, namespace),
        )

    def update_execute(
        self,
        project: str | None = None,
        dbnums: list[int] | None = None,
        *,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        body: dict[str, Any] = self._identity(project, mdb, namespace)
        if dbnums is not None:
            body["dbnums"] = list(dbnums)
        return self._request("POST", "/update/execute", body)

    def tasks(
        self,
        state: str | None = None,
        kind: str | None = None,
        limit: int | None = None,
        before: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            "/tasks",
            query={"state": state, "kind": kind, "limit": limit, "before": before},
        )

    def task(self, task_id: str) -> dict:
        return self._request("GET", f"/tasks/{urllib.parse.quote(task_id, safe='')}")

    def task_changes(
        self,
        task_id: str,
        cursor: int | None = None,
        limit: int | None = None,
    ) -> dict:
        return self._request(
            "GET",
            f"/tasks/{urllib.parse.quote(task_id, safe='')}/changes",
            query={"cursor": cursor, "limit": limit},
        )

    # ── 模型生成 / 维护 / 状态 / 记录（§4.5 – §4.5.3, §4.7.3）───────────────

    def model_generate(
        self,
        refno: str | Sequence[str] | None = None,
        force: bool = False,
        *,
        refnos: Sequence[str] | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict | list[dict]:
        """调用 `POST /api/v1/model/generate`。

        服务端 `EnsureModelReq` 只收单条 `refno`、`force` 与身份三元组；传入 `refnos`
        （或将列表传给第一个参数）时按序逐根请求并返回结果列表。
        """
        identity = self._identity(project, mdb, namespace)
        if isinstance(refno, Sequence) and not isinstance(
            refno, (str, bytes, bytearray)
        ):
            if refnos is not None:
                raise ValueError("refno 与 refnos 互斥，只能传一个")
            items = list(refno)
            single = False
        elif refno is not None:
            if refnos is not None:
                raise ValueError("refno 与 refnos 互斥，只能传一个")
            if isinstance(refno, (bytes, bytearray)):
                raise TypeError("refno 必须是 str 或 str 序列，不能是 bytes/bytearray")
            items = [refno]
            single = True
        elif refnos is not None:
            if isinstance(refnos, (str, bytes, bytearray)):
                raise TypeError("refnos 必须是 str 序列，不能是单个 str/bytes")
            items = list(refnos)
            single = False
        else:
            raise ValueError("model_generate 需要提供 refno 或非空 refnos")

        if not items:
            raise ValueError("refnos 不能为空")

        results: list[dict] = []
        for item in items:
            body: dict[str, Any] = {"refno": item, **identity}
            if force:
                body["force"] = True
            results.append(self._request("POST", "/model/generate", body))
        return results[0] if single else results

    def model_ensure(
        self,
        refno: str,
        force: bool = False,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        """向后兼容别名：旧路由 `/api/v1/model/ensure` 已废弃，本方法直接转发至 `/api/v1/model/generate`。"""
        warnings.warn(
            "model_ensure 已废弃（服务端 /api/v1/model/ensure 将在下个版本移除），"
            "请改用 model_generate（/api/v1/model/generate）",
            DeprecationWarning,
            stacklevel=2,
        )
        result = self.model_generate(
            refno,
            force=force,
            project=project,
            mdb=mdb,
            namespace=namespace,
        )
        assert isinstance(result, dict)
        return result

    def model_rebuild_dbnum(
        self,
        dbnum: int,
        project: str | None = None,
        *,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "POST",
            f"/dbnums/{dbnum}/model/rebuild",
            self._identity(project, mdb, namespace),
        )

    def model_ensure_dbnum(
        self,
        dbnum: int,
        project: str | None = None,
        *,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "POST",
            f"/dbnums/{dbnum}/model/ensure",
            self._identity(project, mdb, namespace),
        )

    def model_delete_subtree(
        self,
        refno: str,
        purge_meshes: bool = False,
        *,
        confirm: str | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        query: dict[str, Any] = {
            "refno": refno,
            "confirm": refno if confirm is None else confirm,
            **self._identity(project, mdb, namespace),
        }
        if purge_meshes:
            query["purge_meshes"] = True
        return self._request("DELETE", "/model/subtree", query=query)

    def model_delete_dbnum(
        self,
        dbnum: int,
        purge_meshes: bool = False,
        *,
        confirm: int | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        query: dict[str, Any] = {
            "confirm": dbnum if confirm is None else confirm,
            **self._identity(project, mdb, namespace),
        }
        if purge_meshes:
            query["purge_meshes"] = True
        return self._request("DELETE", f"/dbnums/{dbnum}/model", query=query)

    def data_reinitialize(
        self,
        dbnum: int,
        project: str | None = None,
        *,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "POST",
            f"/dbnums/{dbnum}/data/reinitialize",
            self._identity(project, mdb, namespace),
        )

    def data_delete_dbnum(
        self,
        dbnum: int,
        *,
        confirm: int | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "DELETE",
            f"/dbnums/{dbnum}/data",
            query={
                "confirm": dbnum if confirm is None else confirm,
                **self._identity(project, mdb, namespace),
            },
        )

    def data_prune_above_preview(
        self,
        dbnum: int,
        watermark: int,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            f"/dbnums/{dbnum}/data/above/{watermark}",
            query=self._identity(project, mdb, namespace),
        )

    def rooms_rebuild(self) -> dict:
        return self._request("POST", "/rooms/rebuild", {})

    def storage_version_upgrade(
        self,
        dbnums: Sequence[int] | None = None,
        project: str | None = None,
        *,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        body: dict[str, Any] = self._identity(project, mdb, namespace)
        if dbnums is not None:
            if isinstance(dbnums, (str, bytes, bytearray)):
                raise TypeError("dbnums 必须是 int 序列，不能是 str/bytes")
            body["dbnums"] = list(dbnums)
        return self._request("POST", "/storage-version/upgrade", body)

    def model_records(
        self,
        generation_root: str | Sequence[str] | None = None,
        *,
        generation_roots: Sequence[str] | None = None,
        limit: int | None = None,
        cursor: int | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        body: dict[str, Any] = self._identity(project, mdb, namespace)
        if isinstance(generation_root, Sequence) and not isinstance(
            generation_root, (str, bytes, bytearray)
        ):
            if generation_roots is not None:
                raise ValueError("generation_root 与 generation_roots 互斥")
            body["generation_roots"] = list(generation_root)
        elif generation_root is not None:
            if generation_roots is not None:
                raise ValueError("generation_root 与 generation_roots 互斥")
            if isinstance(generation_root, (bytes, bytearray)):
                raise TypeError(
                    "generation_root 必须是 str 或 str 序列，不能是 bytes/bytearray"
                )
            body["generation_root"] = generation_root
        elif generation_roots is not None:
            if isinstance(generation_roots, (str, bytes, bytearray)):
                raise TypeError(
                    "generation_roots 必须是 str 序列，不能是单个 str/bytes"
                )
            body["generation_roots"] = list(generation_roots)
        else:
            raise ValueError("必须提供 generation_root 或 generation_roots")

        if limit is not None:
            body["limit"] = limit
        if cursor is not None:
            body["cursor"] = cursor
        return self._request("POST", "/model/records", body)

    def node_model_status(
        self,
        refno: str,
        project: str | None = None,
        *,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            "/node/model-status",
            query={"refno": refno, **self._identity(project, mdb, namespace)},
        )

    def dbnum_model_roots(
        self,
        dbnum: int,
        *,
        task_id: str | None = None,
        ready: bool | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            f"/dbnums/{dbnum}/model/roots",
            query={
                "task_id": task_id,
                "ready": ready,
                **self._identity(project, mdb, namespace),
            },
        )

    # ── 版本视图与历史模型快照（§4.15 – §4.16）───────────────────────────────

    def model_versions(
        self,
        dbnum: int,
        refno: str,
        *,
        since_sesno: int | None = None,
        limit: int | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            "/model/versions",
            query={
                "dbnum": dbnum,
                "refno": refno,
                "since_sesno": since_sesno,
                "limit": limit,
                **self._identity(project, mdb, namespace),
            },
        )

    def element_versions(
        self,
        dbnum: int,
        refno: str,
        *,
        since_sesno: int | None = None,
        limit: int | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            "/element/versions",
            query={
                "dbnum": dbnum,
                "refno": refno,
                "since_sesno": since_sesno,
                "limit": limit,
                **self._identity(project, mdb, namespace),
            },
        )

    def node_versions(
        self,
        dbnum: int,
        refno: str,
        *,
        scope: str | None = None,
        since_sesno: int | None = None,
        limit: int | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            "/node/versions",
            query={
                "dbnum": dbnum,
                "refno": refno,
                "scope": scope,
                "since_sesno": since_sesno,
                "limit": limit,
                **self._identity(project, mdb, namespace),
            },
        )

    def node_versions_resolve(
        self,
        dbnum: int,
        refno: str,
        at: str,
        *,
        scope: str | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            "/node/versions/resolve",
            query={
                "dbnum": dbnum,
                "refno": refno,
                "scope": scope,
                "at": at,
                **self._identity(project, mdb, namespace),
            },
        )

    def node_diff_summary(
        self,
        dbnum: int,
        refno: str,
        a: int,
        b: int,
        *,
        scope: str | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            "/node/diff-summary",
            query={
                "dbnum": dbnum,
                "refno": refno,
                "a": a,
                "b": b,
                "scope": scope,
                **self._identity(project, mdb, namespace),
            },
        )

    def model_history_generate(
        self,
        dbnum: int,
        refno: str,
        *,
        sesno: int | None = None,
        time: str | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        if sesno is not None and time is not None:
            raise ValueError("sesno 与 time 互斥，不能同时传入")
        body: dict[str, Any] = {
            "dbnum": dbnum,
            "refno": refno,
            **self._identity(project, mdb, namespace),
        }
        if sesno is not None:
            body["sesno"] = sesno
        if time is not None:
            body["time"] = time
        return self._request("POST", "/model/history/generate", body)

    def model_history_query(
        self,
        snapshot_key: str,
        tool: str,
        arguments: dict[str, Any] | None = None,
    ) -> Any:
        body: dict[str, Any] = {"snapshot_key": snapshot_key, "tool": tool}
        if arguments is not None:
            body["arguments"] = arguments
        return self._request("POST", "/model/history/query", body)

    def model_history_geometry(
        self,
        dbnum: int,
        unit_refno: str,
        *,
        sesno: int | None = None,
        time: str | None = None,
        if_none_match: str | None = None,
        include_headers: bool = False,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> bytes | None | dict[str, Any]:
        """`GET /api/v1/model/history/geometry`。

        默认返回响应体原始字节；304 返回 `None`。`sesno` 与 `time` 与
        `model_history_generate` 一样互斥。`include_headers=True` 时改为返回
        `{data, etag, sesno, session_time, not_modified}`，其中 `etag` / `sesno` /
        `session_time` 来自响应头 `ETag` / `X-Sesno` / `X-Session-Time`。
        """
        if sesno is not None and time is not None:
            raise ValueError("sesno 与 time 互斥，不能同时传入")
        headers = {"If-None-Match": if_none_match} if if_none_match else None
        status, raw, response_headers = self._raw_request(
            "GET",
            "/model/history/geometry",
            query={
                "dbnum": dbnum,
                "unit_refno": unit_refno,
                "sesno": sesno,
                "time": time,
                **self._identity(project, mdb, namespace),
            },
            headers=headers,
            allow_not_modified=True,
        )
        not_modified = status == 304
        data = None if not_modified else raw
        if not include_headers:
            return data
        return {
            "data": data,
            "etag": response_headers.get("etag"),
            "sesno": response_headers.get("x-sesno"),
            "session_time": response_headers.get("x-session-time"),
            "not_modified": not_modified,
        }

    def model_history_geometry_with_meta(
        self,
        dbnum: int,
        unit_refno: str,
        *,
        sesno: int | None = None,
        time: str | None = None,
        if_none_match: str | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        """同 `model_history_geometry(..., include_headers=True)`。"""
        meta = self.model_history_geometry(
            dbnum,
            unit_refno,
            sesno=sesno,
            time=time,
            if_none_match=if_none_match,
            include_headers=True,
            project=project,
            mdb=mdb,
            namespace=namespace,
        )
        assert isinstance(meta, dict)
        return meta

    def model_history_get(self, snapshot_key: str) -> dict:
        return self._request(
            "GET",
            f"/model/history/{urllib.parse.quote(snapshot_key, safe='')}",
        )

    def model_history_drop(self, snapshot_key: str) -> dict:
        return self._request(
            "DELETE",
            f"/model/history/{urllib.parse.quote(snapshot_key, safe='')}",
        )

    # ── Direct 树与网格（§4.10, §4.11, §4.11.4）─────────────────────────────

    def tree_roots(
        self,
        nouns: str | Sequence[str] | None = None,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        if isinstance(nouns, Sequence) and not isinstance(
            nouns, (str, bytes, bytearray)
        ):
            nouns_param: str | None = ",".join(nouns)
        elif isinstance(nouns, (bytes, bytearray)):
            raise TypeError("nouns 必须是 str 或 str 序列，不能是 bytes/bytearray")
        else:
            nouns_param = nouns
        return self._request(
            "GET",
            "/tree/roots",
            query={"nouns": nouns_param, **self._identity(project, mdb, namespace)},
        )

    def tree_children(
        self,
        refno: str,
        *,
        resolved: bool | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            "/tree/children",
            query={
                "refno": refno,
                "resolved": resolved,
                **self._identity(project, mdb, namespace),
            },
        )

    def tree_ancestors(
        self,
        refno: str,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            "/tree/ancestors",
            query={"refno": refno, **self._identity(project, mdb, namespace)},
        )

    def mesh_bytes(
        self,
        file_or_hash: str,
        *,
        fmt: str = "mesh",
        lod: int | None = None,
    ) -> bytes:
        if file_or_hash.endswith((".mesh", ".glb")):
            filename = file_or_hash
        else:
            if fmt not in ("mesh", "glb"):
                raise ValueError(f"fmt 只支持 'mesh' 或 'glb': {fmt!r}")
            filename = f"{file_or_hash}.{fmt}"
        return self._request_bytes(
            "GET",
            f"/meshes/{urllib.parse.quote(filename, safe='')}",
            query={"lod": lod},
        )

    def meshes_batch(
        self,
        keys: Sequence[str],
        *,
        lod: int | None = None,
        decode: bool = True,
    ) -> dict[str, Any] | bytes:
        """`POST /api/v1/meshes/batch`。服务端只接受缺省或 `lod=0`。

        键必须是 geo_hash 本身。`mesh_batch.rs` 的 `checked_keys` 走
        `is_valid_geo_hash`，只放行字母、数字与下划线，不会剥 `.mesh` / `.glb`。
        """
        if isinstance(keys, (str, bytes, bytearray)):
            raise TypeError("keys 必须是 str 序列，不能是单个 str/bytes")
        if lod is not None and lod != 0:
            raise ValueError(
                f"meshes/batch 只接受缺省或 lod=0（收到 lod={lod}）；"
                "粗网格请用 mesh_bytes(..., lod=1)"
            )
        materialized: list[str] = []
        for key in keys:
            _reject_mesh_batch_key(key)
            materialized.append(key)
        body: dict[str, Any] = {"keys": materialized}
        if lod is not None:
            body["lod"] = lod
        raw = self._request_bytes("POST", "/meshes/batch", body=body)
        return decode_mesh_batch(raw) if decode else raw

    # ── RVM 核查读口（web_service::rvm_check）──────────────────────────────

    def rvm_check_defaults(self) -> dict:
        return self._request("GET", "/rvm-check/defaults")

    def rvm_check_run(self, task_id: str) -> dict:
        return self._request(
            "GET",
            f"/rvm-check/runs/{urllib.parse.quote(task_id, safe='')}",
        )

    def rvm_check_runs(
        self,
        task_id: str | None = None,
        *,
        refno: str | None = None,
        root_refno: str | None = None,
        unit: str | None = None,
        dbnum: int | None = None,
        verdict: str | None = None,
        status: str | None = None,
        source: str | None = None,
        batch_id: str | None = None,
        project: str | None = None,
        before: int | None = None,
        limit: int | None = None,
    ) -> Any:
        """查询 RVM 核查运行记录。

        服务端只挂了 `GET /rvm-check/runs/{id}` 与 `GET /rvm-check/history`：
        传 `task_id` 时取单次任务详情，不传时按过滤条件查询 `/rvm-check/history`。
        """
        if task_id is not None:
            return self.rvm_check_run(task_id)
        return self.rvm_check_history(
            refno=refno,
            root_refno=root_refno,
            unit=unit,
            dbnum=dbnum,
            verdict=verdict,
            status=status,
            source=source,
            batch_id=batch_id,
            project=project,
            before=before,
            limit=limit,
        )

    def rvm_check_history(
        self,
        *,
        refno: str | None = None,
        root_refno: str | None = None,
        unit: str | None = None,
        dbnum: int | None = None,
        verdict: str | None = None,
        status: str | None = None,
        source: str | None = None,
        batch_id: str | None = None,
        project: str | None = None,
        before: int | None = None,
        limit: int | None = None,
    ) -> Any:
        return self._request(
            "GET",
            "/rvm-check/history",
            query={
                "refno": refno,
                "root_refno": root_refno,
                "unit": unit,
                "dbnum": dbnum,
                "verdict": verdict,
                "status": status,
                "source": source,
                "batch_id": batch_id,
                "project": project,
                "before": before,
                "limit": limit,
            },
        )

    def rvm_check_rollup(
        self,
        *,
        refno: str | None = None,
        root_refno: str | None = None,
        unit: str | None = None,
        dbnum: int | None = None,
        verdict: str | None = None,
        status: str | None = None,
        source: str | None = None,
        batch_id: str | None = None,
        project: str | None = None,
        before: int | None = None,
        limit: int | None = None,
    ) -> Any:
        return self._request(
            "GET",
            "/rvm-check/rollup",
            query={
                "refno": refno,
                "root_refno": root_refno,
                "unit": unit,
                "dbnum": dbnum,
                "verdict": verdict,
                "status": status,
                "source": source,
                "batch_id": batch_id,
                "project": project,
                "before": before,
                "limit": limit,
            },
        )

    def rvm_check_mismatches(
        self,
        *,
        run_id: str | None = None,
        refno: str | None = None,
        root_refno: str | None = None,
        dbnum: int | None = None,
        batch_id: str | None = None,
        source: str | None = None,
        category: str | None = None,
        reason_kind: str | None = None,
        noun: str | None = None,
        severity: str | None = None,
        limit: int | None = None,
        offset: int | None = None,
    ) -> Any:
        return self._request(
            "GET",
            "/rvm-check/mismatches",
            query={
                "run_id": run_id,
                "refno": refno,
                "root_refno": root_refno,
                "dbnum": dbnum,
                "batch_id": batch_id,
                "source": source,
                "category": category,
                "reason_kind": reason_kind,
                "noun": noun,
                "severity": severity,
                "limit": limit,
                "offset": offset,
            },
        )

    def rvm_check_reasons(
        self,
        *,
        run_id: str | None = None,
        refno: str | None = None,
        root_refno: str | None = None,
        dbnum: int | None = None,
        batch_id: str | None = None,
        source: str | None = None,
        category: str | None = None,
        reason_kind: str | None = None,
        noun: str | None = None,
        severity: str | None = None,
        limit: int | None = None,
        offset: int | None = None,
    ) -> Any:
        return self._request(
            "GET",
            "/rvm-check/reasons",
            query={
                "run_id": run_id,
                "refno": refno,
                "root_refno": root_refno,
                "dbnum": dbnum,
                "batch_id": batch_id,
                "source": source,
                "category": category,
                "reason_kind": reason_kind,
                "noun": noun,
                "severity": severity,
                "limit": limit,
                "offset": offset,
            },
        )

    def rvm_check_elements(
        self,
        *,
        refno: str | None = None,
        unit_refno: str | None = None,
        root_refno: str | None = None,
        dbnum: int | None = None,
        batch_id: str | None = None,
        run_id: str | None = None,
        source: str | None = None,
        noun: str | None = None,
        grade: str | None = None,
        severity: str | None = None,
        passed: bool | None = None,
        kind_match: bool | None = None,
        derived: bool | None = None,
        refno_resolved: bool | None = None,
        limit: int | None = None,
        offset: int | None = None,
    ) -> Any:
        return self._request(
            "GET",
            "/rvm-check/elements",
            query={
                "refno": refno,
                "unit_refno": unit_refno,
                "root_refno": root_refno,
                "dbnum": dbnum,
                "batch_id": batch_id,
                "run_id": run_id,
                "source": source,
                "noun": noun,
                "grade": grade,
                "severity": severity,
                "passed": passed,
                "kind_match": kind_match,
                "derived": derived,
                "refno_resolved": refno_resolved,
                "limit": limit,
                "offset": offset,
            },
        )

    def rvm_check_element_grades(
        self,
        *,
        refno: str | None = None,
        unit_refno: str | None = None,
        root_refno: str | None = None,
        dbnum: int | None = None,
        batch_id: str | None = None,
        run_id: str | None = None,
        source: str | None = None,
        noun: str | None = None,
        grade: str | None = None,
        severity: str | None = None,
        passed: bool | None = None,
        kind_match: bool | None = None,
        derived: bool | None = None,
        refno_resolved: bool | None = None,
        limit: int | None = None,
        offset: int | None = None,
    ) -> Any:
        return self._request(
            "GET",
            "/rvm-check/element-grades",
            query={
                "refno": refno,
                "unit_refno": unit_refno,
                "root_refno": root_refno,
                "dbnum": dbnum,
                "batch_id": batch_id,
                "run_id": run_id,
                "source": source,
                "noun": noun,
                "grade": grade,
                "severity": severity,
                "passed": passed,
                "kind_match": kind_match,
                "derived": derived,
                "refno_resolved": refno_resolved,
                "limit": limit,
                "offset": offset,
            },
        )

    # ── 搜索 / 只读 query（handlers::search / handlers::query）──────────────

    def search(
        self,
        query: str,
        *,
        limit: int | None = None,
        cursor: int | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`GET /api/v1/search`。Query：`query`、`limit`、`cursor` 与身份三元组。"""
        return self._request(
            "GET",
            "/search",
            query={
                "query": query,
                "limit": limit,
                "cursor": cursor,
                **self._identity(project, mdb, namespace),
            },
        )

    def query(
        self,
        tool: str,
        arguments: dict[str, Any] | None = None,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`POST /api/v1/query`。体：`tool`、`arguments` 与身份三元组。"""
        body = self._merge_body(
            {"tool": tool, "arguments": {} if arguments is None else arguments},
            project,
            mdb,
            namespace,
        )
        return self._request("POST", "/query", body)

    # ── 空间查询（handlers 的 spatial_*，字段名对齐 Raw*Query）──────────────

    def _spatial_filters(
        self,
        *,
        refno: str | None = None,
        source_mode: str | None = None,
        x: float | None = None,
        y: float | None = None,
        z: float | None = None,
        radius: float | None = None,
        shape: str | None = None,
        nouns: str | Sequence[str] | None = None,
        keyword: str | None = None,
        sort: str | None = None,
        include_self: bool | None = None,
        include_negative: bool | None = None,
        dbnums: str | Sequence[Any] | None = None,
        rooms: str | Sequence[str] | None = None,
        spec_values: str | Sequence[Any] | None = None,
        page: int | None = None,
        per_page: int | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return {
            "refno": refno,
            "source_mode": source_mode,
            "x": x,
            "y": y,
            "z": z,
            "radius": radius,
            "shape": shape,
            "nouns": _csv(nouns),
            "keyword": keyword,
            "sort": sort,
            "include_self": include_self,
            "include_negative": include_negative,
            "dbnums": _csv(dbnums),
            "rooms": _csv(rooms),
            "spec_values": _csv(spec_values),
            "page": page,
            "per_page": per_page,
            **self._identity(project, mdb, namespace),
        }

    def spatial_nearby(self, **kwargs: Any) -> Any:
        """`GET /api/v1/spatial/nearby`。参数即 `RawSpatialQuery` 加身份三元组。"""
        return self._request(
            "GET",
            "/spatial/nearby",
            query=self._spatial_filters(**kwargs),
        )

    def spatial_nearby_branches(self, **kwargs: Any) -> Any:
        """`GET /api/v1/spatial/nearby/branches`。Query 与 `nearby` 同一套字段。"""
        return self._request(
            "GET",
            "/spatial/nearby/branches",
            query=self._spatial_filters(**kwargs),
        )

    def spatial_nearby_refnos(self, **kwargs: Any) -> Any:
        """`GET /api/v1/spatial/nearby/refnos`。Query 与 `nearby` 同一套字段。"""
        return self._request(
            "GET",
            "/spatial/nearby/refnos",
            query=self._spatial_filters(**kwargs),
        )

    def spatial_nearby_tree(
        self,
        *,
        unit: str | None = None,
        other_noun: str | None = None,
        tubes: bool | None = None,
        **kwargs: Any,
    ) -> Any:
        """`GET /api/v1/spatial/nearby/tree`。另加 `unit`、`other_noun`、`tubes`。"""
        query = self._spatial_filters(**kwargs)
        query.update(unit=unit, other_noun=other_noun, tubes=tubes)
        return self._request("GET", "/spatial/nearby/tree", query=query)

    def spatial_rooms(
        self,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`GET /api/v1/spatial/rooms`。只带身份三元组。"""
        return self._request(
            "GET",
            "/spatial/rooms",
            query=self._identity(project, mdb, namespace),
        )

    def spatial_room_tree(
        self,
        refno: str,
        *,
        unit: str | None = None,
        other_noun: str | None = None,
        tubes: bool | None = None,
        **kwargs: Any,
    ) -> Any:
        """`GET /api/v1/spatial/rooms/{refno}/tree`。路径 refno 规范为 `a_b`。"""
        query = self._spatial_filters(**kwargs)
        query.update(unit=unit, other_noun=other_noun, tubes=tubes)
        return self._request(
            "GET",
            f"/spatial/rooms/{_path_refno(refno)}/tree",
            query=query,
        )

    def spatial_nearest_clearance(
        self,
        *,
        source_refno: str | None = None,
        source_mode: str | None = None,
        target_groups: str | Sequence[str] | None = None,
        target_nouns: str | Sequence[str] | None = None,
        group_by: str | None = None,
        exclude_nouns: str | Sequence[str] | None = None,
        radius: float | None = None,
        scope: str | None = None,
        dbnums: str | Sequence[Any] | None = None,
        max_per_group: int | None = None,
        include_self: bool | None = None,
        surface: bool | None = None,
        debug: bool | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`GET /api/v1/spatial/nearest-clearance`。字段对齐 `RawClearanceQuery`。"""
        return self._request(
            "GET",
            "/spatial/nearest-clearance",
            query={
                "source_refno": source_refno,
                "source_mode": source_mode,
                "target_groups": _csv(target_groups),
                "target_nouns": _csv(target_nouns),
                "group_by": group_by,
                "exclude_nouns": _csv(exclude_nouns),
                "radius": radius,
                "scope": scope,
                "dbnums": _csv(dbnums),
                "max_per_group": max_per_group,
                "include_self": include_self,
                "surface": surface,
                "debug": debug,
                **self._identity(project, mdb, namespace),
            },
        )

    def spatial_centerline(
        self,
        refno: str,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`GET /api/v1/spatial/centerline`。Query 只有 `refno` 与身份三元组。"""
        return self._request(
            "GET",
            "/spatial/centerline",
            query={"refno": refno, **self._identity(project, mdb, namespace)},
        )

    def spatial_surface_clearance(
        self,
        *,
        source_refno: str | None = None,
        target_refno: str | None = None,
        target_kind: str | None = None,
        perpendicular: bool | None = None,
        max_distance_mm: float | None = None,
        debug: bool | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`GET /api/v1/spatial/surface-clearance`。字段对齐 `RawSurfaceClearanceQuery`。"""
        return self._request(
            "GET",
            "/spatial/surface-clearance",
            query={
                "source_refno": source_refno,
                "target_refno": target_refno,
                "target_kind": target_kind,
                "perpendicular": perpendicular,
                "max_distance_mm": max_distance_mm,
                "debug": debug,
                **self._identity(project, mdb, namespace),
            },
        )

    def spatial_negative_nouns(
        self,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`GET /api/v1/spatial/negative-nouns`。只带身份三元组。"""
        return self._request(
            "GET",
            "/spatial/negative-nouns",
            query=self._identity(project, mdb, namespace),
        )

    # ── 构件属性 / 点集 / 型材线 / ensure ──────────────────────────────────

    def element_attributes(
        self,
        refno: str,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`POST /api/v1/element/attributes`。体：`refno` 与身份三元组。"""
        return self._request(
            "POST",
            "/element/attributes",
            self._merge_body({"refno": refno}, project, mdb, namespace),
        )

    def element_attribute_history(
        self,
        dbnum: int,
        refno: str,
        *,
        since_sesno: int | None = None,
        limit: int | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`GET /api/v1/element/attribute-history`。Query 同 `ModelVersionsReq`。"""
        return self._request(
            "GET",
            "/element/attribute-history",
            query={
                "dbnum": dbnum,
                "refno": refno,
                "since_sesno": since_sesno,
                "limit": limit,
                **self._identity(project, mdb, namespace),
            },
        )

    def element_attribute_diff(
        self,
        dbnum: int,
        refno: str,
        a: int,
        b: int,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`GET /api/v1/element/attribute-diff`。Query：`dbnum`、`refno`、`a`、`b`。"""
        return self._request(
            "GET",
            "/element/attribute-diff",
            query={
                "dbnum": dbnum,
                "refno": refno,
                "a": a,
                "b": b,
                **self._identity(project, mdb, namespace),
            },
        )

    def element_attributes_at(
        self,
        dbnum: int,
        refno: str,
        sesno: int,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`GET /api/v1/element/attributes-at`。Query：`dbnum`、`refno`、`sesno`。"""
        return self._request(
            "GET",
            "/element/attributes-at",
            query={
                "dbnum": dbnum,
                "refno": refno,
                "sesno": sesno,
                **self._identity(project, mdb, namespace),
            },
        )

    def element_ptset(
        self,
        refno: str,
        *,
        include_members: bool | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`POST /api/v1/element/ptset`。体：`refno`、`include_members` 与身份三元组。"""
        return self._request(
            "POST",
            "/element/ptset",
            self._merge_body(
                {"refno": refno, "include_members": include_members},
                project,
                mdb,
                namespace,
            ),
        )

    def element_plines(
        self,
        refno: str,
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`POST /api/v1/element/plines`。体：`refno` 与身份三元组。"""
        return self._request(
            "POST",
            "/element/plines",
            self._merge_body({"refno": refno}, project, mdb, namespace),
        )

    def element_ensure(
        self,
        refno: str,
        *,
        depth: int | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`POST /api/v1/element/ensure`。体：`refno`、`depth` 与身份三元组。"""
        return self._request(
            "POST",
            "/element/ensure",
            self._merge_body(
                {"refno": refno, "depth": depth},
                project,
                mdb,
                namespace,
            ),
        )

    # ── 粗网格回填 / 分组写 ────────────────────────────────────────────────

    def mesh_lod1_backfill(
        self,
        dbnums: Sequence[int],
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`POST /api/v1/mesh-lod1/backfill`。体：`dbnums` 与身份三元组。"""
        if isinstance(dbnums, (str, bytes, bytearray)):
            raise TypeError("dbnums 必须是整数序列，不能是单个 str/bytes")
        return self._request(
            "POST",
            "/mesh-lod1/backfill",
            self._merge_body({"dbnums": list(dbnums)}, project, mdb, namespace),
        )

    def mesh_lod1_backfill_status(self, task_id: str) -> Any:
        """`GET /api/v1/mesh-lod1/backfill/{id}`。"""
        return self._request(
            "GET",
            f"/mesh-lod1/backfill/{urllib.parse.quote(task_id, safe='')}",
        )

    def group_write(
        self,
        ops: Sequence[dict[str, Any]],
        *,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`POST /api/v1/group/write`。体：`ops`（`kind` 为 snake_case）与身份三元组。"""
        if isinstance(ops, (str, bytes, bytearray)) or not isinstance(ops, Sequence):
            raise TypeError("ops 必须是对象序列")
        return self._request(
            "POST",
            "/group/write",
            self._merge_body({"ops": list(ops)}, project, mdb, namespace),
        )

    # ── RVM 预检 / 开跑 / 产物文件 ─────────────────────────────────────────

    def rvm_check_preflight(
        self,
        *,
        install_dir: str | None = None,
        projects_dir: str | None = None,
        project_name: str | None = None,
        e3d_project: str | None = None,
        username: str | None = None,
        password: str | None = None,
        e3d_mdb: str | None = None,
        try_login: bool | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`POST /api/v1/rvm-check/preflight`。字段对齐 `PreflightReq`。"""
        return self._request(
            "POST",
            "/rvm-check/preflight",
            self._merge_body(
                {
                    "install_dir": install_dir,
                    "projects_dir": projects_dir,
                    "project_name": project_name,
                    "e3d_project": e3d_project,
                    "username": username,
                    "password": password,
                    "e3d_mdb": e3d_mdb,
                    "try_login": try_login,
                },
                project,
                mdb,
                namespace,
            ),
        )

    def rvm_check_start_run(
        self,
        username: str,
        password: str,
        refno: str,
        *,
        install_dir: str | None = None,
        projects_dir: str | None = None,
        project_name: str | None = None,
        e3d_project: str | None = None,
        e3d_mdb: str | None = None,
        project: str | None = None,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> Any:
        """`POST /api/v1/rvm-check/runs`。字段对齐 `RunReq`。"""
        return self._request(
            "POST",
            "/rvm-check/runs",
            self._merge_body(
                {
                    "username": username,
                    "password": password,
                    "refno": refno,
                    "install_dir": install_dir,
                    "projects_dir": projects_dir,
                    "project_name": project_name,
                    "e3d_project": e3d_project,
                    "e3d_mdb": e3d_mdb,
                },
                project,
                mdb,
                namespace,
            ),
        )

    def rvm_check_run_file(self, task_id: str, filename: str) -> bytes:
        """`GET /api/v1/rvm-check/runs/{id}/files/{name}`，原样返回字节。"""
        task = urllib.parse.quote(str(task_id), safe="")
        name = urllib.parse.quote(str(filename), safe="")
        return self._request_bytes("GET", f"/rvm-check/runs/{task}/files/{name}")

    # ── MBD（不在 /api/v1 下）──────────────────────────────────────────────

    def mbd_pipe(self, refno: str) -> Any:
        """`GET /api/mbd/v2/pipe/{refno}`。路径 refno 规范为 `a_b`。"""
        return self._request_url("GET", f"/api/mbd/v2/pipe/{_path_refno(refno)}")

    def mbd_object(self, refno: str) -> Any:
        """`GET /api/mbd/v2/object/{refno}`。路径 refno 规范为 `a_b`。"""
        return self._request_url("GET", f"/api/mbd/v2/object/{_path_refno(refno)}")

    # ── 水位与队列（§4.7 – §4.8）────────────────────────────────────────────

    def dbnums(
        self,
        project: str | None = None,
        *,
        mdb: str | None = None,
        namespace: str | None = None,
    ) -> dict:
        return self._request(
            "GET",
            "/dbnums",
            query=self._identity(project, mdb, namespace),
        )

    # `realign_dbnum`（POST /dbnums/{dbnum}/realign）随 ADR-021 移除：回退由服务
    # 自动入队重建批次并在 worker 复核后整库重建，无需客户端动作。

    def queue(self) -> dict:
        return self._request("GET", "/queue")

    def queue_pause(self) -> dict:
        return self._request("POST", "/queue/pause", {})

    def queue_resume(self) -> dict:
        return self._request("POST", "/queue/resume", {})

    # ── WebSocket（§5）──────────────────────────────────────────────────────

    def watch_tasks(
        self,
        topics: list[str] | None = None,
        ping_interval: float = 30.0,
    ) -> Iterator[dict]:
        """订阅 tasks 主题事件，逐条 yield 信封 dict（type/seq/ts/task_id/payload）。

        阻塞迭代器：Ctrl+C 退出。服务端 90s 无入站消息会断开，这里按
        `ping_interval` 自动发心跳（pong 事件不往外抛）。
        """
        try:
            import websocket  # websocket-client
        except ImportError as error:
            raise RuntimeError(
                "watch_tasks 需要 websocket-client：uv pip install websocket-client"
            ) from error

        ws_url = self.base.replace("http://", "ws://").replace("https://", "wss://")
        conn = websocket.create_connection(f"{ws_url}/api/v1/ws", timeout=ping_interval)
        try:
            conn.send(json.dumps({"type": "subscribe", "topics": topics or ["tasks"]}))
            while True:
                try:
                    raw = conn.recv()
                except websocket.WebSocketTimeoutException:
                    conn.send(json.dumps({"type": "ping"}))
                    continue
                if not raw:
                    break
                event = json.loads(raw)
                if event.get("type") == "pong":
                    continue
                yield event
        finally:
            conn.close()
