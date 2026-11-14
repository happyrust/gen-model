"""Standard-library client for the Rust test-facing HTTP API."""

from __future__ import annotations

import json
import time
from dataclasses import dataclass
from typing import Any, Iterable, Mapping
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlencode
from urllib.request import Request, urlopen


class ApiError(RuntimeError):
    def __init__(self, message: str, *, status: int | None = None, body: Any = None):
        super().__init__(message)
        self.status = status
        self.body = body


@dataclass(frozen=True)
class ProjectIdentity:
    project: str
    mdb: str
    namespace: str

    def as_dict(self) -> dict[str, str]:
        return {
            "project": self.project,
            "mdb": self.mdb,
            "namespace": self.namespace,
        }


class GenModelClient:
    """Typed Python facade; Rust remains the authoritative implementation."""

    def __init__(
        self,
        base_url: str,
        identity: ProjectIdentity,
        *,
        timeout: float = 130.0,
    ) -> None:
        # 服务端按需生成等待预算为 120s，客户端默认超时须 >= 130s。
        self.base_url = base_url.rstrip("/")
        self.identity = identity
        self.timeout = timeout

    def _request(
        self,
        method: str,
        path: str,
        *,
        body: Mapping[str, Any] | None = None,
        query: Mapping[str, Any] | None = None,
    ) -> Any:
        query_items = {
            k: ("true" if v else "false") if isinstance(v, bool) else v
            for k, v in (query or {}).items()
            if v is not None
        }
        url = f"{self.base_url}{path}"
        if query_items:
            url += "?" + urlencode(query_items)
        payload = None if body is None else json.dumps(body).encode("utf-8")
        request = Request(
            url,
            data=payload,
            method=method,
            headers={"Accept": "application/json", "Content-Type": "application/json"},
        )
        try:
            with urlopen(request, timeout=self.timeout) as response:
                raw = response.read()
        except HTTPError as exc:
            raw = exc.read()
            parsed = self._decode(raw)
            raise ApiError(
                f"{method} {path} returned HTTP {exc.code}",
                status=exc.code,
                body=parsed,
            ) from exc
        except URLError as exc:
            raise ApiError(f"{method} {path} failed: {exc.reason}") from exc
        return self._decode(raw)

    @staticmethod
    def _decode(raw: bytes) -> Any:
        if not raw:
            return None
        text = raw.decode("utf-8", errors="replace")
        try:
            return json.loads(text)
        except json.JSONDecodeError:
            return text

    def health(self) -> Any:
        return self._request("GET", "/api/v1/health")

    def query(self, tool: str, arguments: Mapping[str, Any]) -> Any:
        return self._request(
            "POST",
            "/api/v1/query",
            body={**self.identity.as_dict(), "tool": tool, "arguments": dict(arguments)},
        )

    def preview(self) -> Any:
        return self._request("POST", "/api/v1/update/preview", body=self.identity.as_dict())

    def execute(self, dbnums: Iterable[int] | None = None) -> Any:
        body: dict[str, Any] = self.identity.as_dict()
        if dbnums is not None:
            body["dbnums"] = list(dbnums)
        return self._request("POST", "/api/v1/update/execute", body=body)

    def tasks(
        self,
        *,
        state: str | None = None,
        kind: str | None = None,
        limit: int | None = None,
        before: str | None = None,
    ) -> Any:
        return self._request(
            "GET",
            "/api/v1/tasks",
            query={"state": state, "kind": kind, "limit": limit, "before": before},
        )

    def task(self, task_id: str) -> Any:
        return self._request("GET", f"/api/v1/tasks/{quote(task_id, safe='')}")

    def task_changes(
        self,
        task_id: str,
        *,
        cursor: int | None = None,
        limit: int | None = None,
    ) -> Any:
        return self._request(
            "GET",
            f"/api/v1/tasks/{quote(task_id, safe='')}/changes",
            query={"cursor": cursor, "limit": limit},
        )

    def generate_model(self, refno: str, *, force: bool = False) -> Any:
        return self._request(
            "POST",
            "/api/v1/model/generate",
            body={**self.identity.as_dict(), "refno": refno, "force": force},
        )

    def ensure_model(self, refno: str, *, force: bool = False) -> Any:
        """向后兼容包装：服务端 `/api/v1/model/ensure` 已废弃，直接调用 `/api/v1/model/generate`。"""
        return self.generate_model(refno, force=force)

    def ensure_dbnum_models(self, dbnum: int) -> Any:
        return self._request(
            "POST",
            f"/api/v1/dbnums/{dbnum}/model/ensure",
            body=self.identity.as_dict(),
        )

    def rebuild_dbnum_models(self, dbnum: int) -> Any:
        return self._request(
            "POST",
            f"/api/v1/dbnums/{dbnum}/model/rebuild",
            body=self.identity.as_dict(),
        )

    def dbnum_model_roots(
        self,
        dbnum: int,
        *,
        task_id: str | None = None,
        ready: bool | None = None,
    ) -> Any:
        return self._request(
            "GET",
            f"/api/v1/dbnums/{dbnum}/model/roots",
            query={
                **self.identity.as_dict(),
                "task_id": task_id,
                "ready": ready,
            },
        )

    def delete_dbnum_models(
        self,
        dbnum: int,
        *,
        purge_meshes: bool = False,
        confirm: int | None = None,
    ) -> Any:
        query: dict[str, Any] = {
            **self.identity.as_dict(),
            "confirm": dbnum if confirm is None else confirm,
        }
        if purge_meshes:
            query["purge_meshes"] = True
        return self._request(
            "DELETE",
            f"/api/v1/dbnums/{dbnum}/model",
            query=query,
        )

    def delete_model_subtree(
        self,
        refno: str,
        *,
        purge_meshes: bool = False,
        confirm: str | None = None,
    ) -> Any:
        query: dict[str, Any] = {
            **self.identity.as_dict(),
            "refno": refno,
            "confirm": refno if confirm is None else confirm,
        }
        if purge_meshes:
            query["purge_meshes"] = True
        return self._request(
            "DELETE",
            "/api/v1/model/subtree",
            query=query,
        )

    def node_model_status(self, refno: str) -> Any:
        return self._request(
            "GET",
            "/api/v1/node/model-status",
            query={**self.identity.as_dict(), "refno": refno},
        )

    def model_records(
        self,
        generation_root: str | None = None,
        *,
        generation_roots: Iterable[str] | None = None,
        limit: int | None = None,
        cursor: int | None = None,
    ) -> Any:
        body: dict[str, Any] = self.identity.as_dict()
        if generation_root is not None and generation_roots is not None:
            raise ValueError("generation_root and generation_roots are mutually exclusive")
        if generation_root is not None:
            body["generation_root"] = generation_root
        elif generation_roots is not None:
            if isinstance(generation_roots, (str, bytes, bytearray)):
                raise TypeError("generation_roots must be an iterable of str, not a single str/bytes")
            body["generation_roots"] = list(generation_roots)
        else:
            raise ValueError("one of generation_root or generation_roots is required")
        if limit is not None:
            body["limit"] = limit
        if cursor is not None:
            body["cursor"] = cursor
        return self._request("POST", "/api/v1/model/records", body=body)

    def dbnums(self) -> Any:
        return self._request("GET", "/api/v1/dbnums", query=self.identity.as_dict())

    def dbnum(self, dbnum: int) -> Mapping[str, Any]:
        rows = self.dbnums()
        if isinstance(rows, dict):
            rows = rows.get("rows", rows.get("dbnums", []))
        for row in rows or []:
            if int(row.get("dbnum", -1)) == dbnum:
                return row
        raise ApiError(f"dbnum {dbnum} is absent from /api/v1/dbnums", body=rows)

    def fast_delete_dbnum(self, dbnum: int, *, confirm: int | None = None) -> Any:
        return self._request(
            "DELETE",
            f"/api/v1/dbnums/{dbnum}/data",
            query={**self.identity.as_dict(), "confirm": dbnum if confirm is None else confirm},
        )

    def reinitialize_dbnum(self, dbnum: int) -> Any:
        return self._request(
            "POST",
            f"/api/v1/dbnums/{dbnum}/data/reinitialize",
            body=self.identity.as_dict(),
        )

    def prune_above_preview(self, dbnum: int, watermark: int) -> Any:
        return self._request(
            "GET",
            f"/api/v1/dbnums/{dbnum}/data/above/{watermark}",
            query=self.identity.as_dict(),
        )

    def queue(self) -> Any:
        return self._request("GET", "/api/v1/queue")

    def pause_queue(self) -> Any:
        return self._request("POST", "/api/v1/queue/pause", body={})

    def resume_queue(self) -> Any:
        return self._request("POST", "/api/v1/queue/resume", body={})

    def wait_for_health(self, *, timeout: float = 60.0, interval: float = 0.25) -> Any:
        deadline = time.monotonic() + timeout
        last_error: Exception | None = None
        while time.monotonic() < deadline:
            try:
                return self.health()
            except ApiError as exc:
                last_error = exc
                time.sleep(interval)
        raise TimeoutError(f"service did not become healthy within {timeout}s: {last_error}")

    def wait_for_watermark(
        self,
        dbnum: int,
        expected: int,
        *,
        timeout: float = 120.0,
        interval: float = 0.5,
        fail_on_block: bool = True,
    ) -> Mapping[str, Any]:
        deadline = time.monotonic() + timeout
        last: Mapping[str, Any] | None = None
        while time.monotonic() < deadline:
            last = self.dbnum(dbnum)
            applied = int(last.get("applied_sesno", last.get("watermark", 0)))
            if applied >= expected:
                return last
            blocked = last.get("blocked") or last.get("block_reason")
            if fail_on_block and blocked:
                raise RuntimeError(f"dbnum {dbnum} is blocked before watermark {expected}: {last}")
            time.sleep(interval)
        raise TimeoutError(f"dbnum {dbnum} did not reach watermark {expected}; last={last}")

    def wait_for_task(
        self,
        task_id: str,
        *,
        timeout: float = 120.0,
        interval: float = 0.5,
        terminal_states: tuple[str, ...] = (
            "succeeded",
            "partial",
            "completed",
            "yielded",
            "failed",
            "cancelled",
        ),
    ) -> Any:
        deadline = time.monotonic() + timeout
        last: Any = None
        while time.monotonic() < deadline:
            last = self.task(task_id)
            state = str(last.get("state", last.get("status", ""))).lower()
            if state in terminal_states:
                return last
            time.sleep(interval)
        raise TimeoutError(f"task {task_id} did not finish; last={last}")
