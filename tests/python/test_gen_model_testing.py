from __future__ import annotations

import json
import os
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts" / "python"))

from gen_model_testing import (  # noqa: E402
    ApiError,
    GenModelClient,
    ProjectIdentity,
    RustToolError,
    RustTools,
    ToolResult,
    normalize_macro,
)


class RecordingHandler(BaseHTTPRequestHandler):
    requests: list[dict[str, object]] = []

    def log_message(self, *_args: object) -> None:
        pass

    def _handle(self) -> None:
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length)
        body = json.loads(raw) if raw else None
        type(self).requests.append({"method": self.command, "path": self.path, "body": body})
        if self.path.startswith("/api/v1/fail"):
            self.send_response(409)
            payload = {"error": "fixture conflict"}
        elif self.path.startswith("/api/v1/dbnums") and self.command == "GET":
            self.send_response(200)
            payload = {"rows": [{"dbnum": 8000, "applied_sesno": 26, "blocked": False}]}
        elif self.path.startswith("/api/v1/tasks/"):
            self.send_response(200)
            task_id = self.path.rsplit("/", 1)[1]
            state = "partial" if task_id == "partial-task" else "succeeded"
            payload = {"id": task_id, "state": state}
        else:
            self.send_response(200)
            payload = {"ok": True}
        encoded = json.dumps(payload).encode()
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)

    do_GET = _handle
    do_POST = _handle
    do_DELETE = _handle


class ClientTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        RecordingHandler.requests.clear()
        cls.server = ThreadingHTTPServer(("127.0.0.1", 0), RecordingHandler)
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()
        cls.client = GenModelClient(
            f"http://127.0.0.1:{cls.server.server_port}",
            ProjectIdentity("AMS", "/ALL", "ams"),
        )

    @classmethod
    def tearDownClass(cls) -> None:
        cls.server.shutdown()
        cls.thread.join()
        cls.server.server_close()

    def test_default_timeout_covers_server_generation_budget(self) -> None:
        self.assertGreaterEqual(self.client.timeout, 130.0)

    def test_retired_routes_are_removed(self) -> None:
        self.assertFalse(hasattr(self.client, "pending_units"))
        self.assertFalse(hasattr(self.client, "retry_pending_unit"))
        self.assertFalse(hasattr(self.client, "prune_above"))

    def test_execute_sends_identity_and_dbnums(self) -> None:
        self.client.execute([8000])
        request = RecordingHandler.requests[-1]
        self.assertEqual(request["method"], "POST")
        self.assertEqual(request["path"], "/api/v1/update/execute")
        self.assertEqual(
            request["body"],
            {"project": "AMS", "mdb": "/ALL", "namespace": "ams", "dbnums": [8000]},
        )

    def test_routes_cover_query_queue_prune_preview_and_reinitialize(self) -> None:
        self.client.query("owner", {"refno": "1/2"})
        self.client.pause_queue()
        self.client.resume_queue()
        self.client.prune_above_preview(8000, 24)
        self.client.reinitialize_dbnum(8000)
        self.client.tasks(state="succeeded", kind="data_batch", limit=10, before="2026-11-14T00:00:00Z")
        self.client.task_changes("task-1", cursor=0, limit=50)
        recent = RecordingHandler.requests[-7:]
        self.assertEqual(recent[0]["path"], "/api/v1/query")
        self.assertEqual(recent[3]["method"], "GET")
        self.assertIn("/api/v1/dbnums/8000/data/above/24?", str(recent[3]["path"]))
        self.assertEqual(recent[4]["method"], "POST")
        self.assertEqual(recent[4]["path"], "/api/v1/dbnums/8000/data/reinitialize")
        self.assertEqual(
            recent[4]["body"],
            {"project": "AMS", "mdb": "/ALL", "namespace": "ams"},
        )
        self.assertIn("before=2026-11-14T00%3A00%3A00Z", str(recent[5]["path"]))
        self.assertEqual(recent[6]["path"], "/api/v1/tasks/task-1/changes?cursor=0&limit=50")

    def test_model_generation_and_dbnum_model_routes(self) -> None:
        self.client.generate_model("24381/100677", force=True)
        self.client.ensure_model("24381/100677", force=False)
        self.client.ensure_dbnum_models(7997)
        self.client.rebuild_dbnum_models(7997)
        self.client.dbnum_model_roots(7997, task_id="t-1", ready=True)
        self.client.delete_dbnum_models(7997, purge_meshes=True)
        self.client.delete_model_subtree("24381/100677", purge_meshes=True)
        self.client.node_model_status("24381/535")
        self.client.model_records("24381/100677", limit=100, cursor=0)
        self.client.model_records(generation_roots=["24381/1", "24381/2"], limit=50)

        recent = RecordingHandler.requests[-10:]
        self.assertEqual(recent[0]["method"], "POST")
        self.assertEqual(recent[0]["path"], "/api/v1/model/generate")
        self.assertEqual(
            recent[0]["body"],
            {
                "project": "AMS",
                "mdb": "/ALL",
                "namespace": "ams",
                "refno": "24381/100677",
                "force": True,
            },
        )
        self.assertEqual(recent[1]["method"], "POST")
        self.assertEqual(recent[1]["path"], "/api/v1/model/generate")
        self.assertEqual(
            recent[1]["body"],
            {
                "project": "AMS",
                "mdb": "/ALL",
                "namespace": "ams",
                "refno": "24381/100677",
                "force": False,
            },
        )
        self.assertEqual(recent[2]["method"], "POST")
        self.assertEqual(recent[2]["path"], "/api/v1/dbnums/7997/model/ensure")
        self.assertEqual(
            recent[2]["body"],
            {"project": "AMS", "mdb": "/ALL", "namespace": "ams"},
        )
        self.assertEqual(recent[3]["method"], "POST")
        self.assertEqual(recent[3]["path"], "/api/v1/dbnums/7997/model/rebuild")
        self.assertEqual(recent[4]["method"], "GET")
        self.assertIn("/api/v1/dbnums/7997/model/roots?", str(recent[4]["path"]))
        self.assertIn("task_id=t-1", str(recent[4]["path"]))
        self.assertIn("ready=true", str(recent[4]["path"]))
        self.assertEqual(recent[5]["method"], "DELETE")
        self.assertIn("/api/v1/dbnums/7997/model?", str(recent[5]["path"]))
        self.assertIn("confirm=7997", str(recent[5]["path"]))
        self.assertIn("purge_meshes=true", str(recent[5]["path"]))
        self.assertEqual(recent[6]["method"], "DELETE")
        self.assertIn("/api/v1/model/subtree?", str(recent[6]["path"]))
        self.assertIn("refno=24381%2F100677", str(recent[6]["path"]))
        self.assertIn("purge_meshes=true", str(recent[6]["path"]))
        self.assertEqual(recent[7]["method"], "GET")
        self.assertIn("/api/v1/node/model-status?", str(recent[7]["path"]))
        self.assertIn("refno=24381%2F535", str(recent[7]["path"]))
        self.assertEqual(recent[8]["path"], "/api/v1/model/records")
        self.assertEqual(
            recent[8]["body"],
            {
                "project": "AMS",
                "mdb": "/ALL",
                "namespace": "ams",
                "generation_root": "24381/100677",
                "limit": 100,
                "cursor": 0,
            },
        )
        self.assertEqual(recent[9]["path"], "/api/v1/model/records")
        self.assertEqual(
            recent[9]["body"],
            {
                "project": "AMS",
                "mdb": "/ALL",
                "namespace": "ams",
                "generation_roots": ["24381/1", "24381/2"],
                "limit": 50,
            },
        )

        with self.assertRaises(ValueError):
            self.client.model_records()
        with self.assertRaises(ValueError):
            self.client.model_records("24381/1", generation_roots=["24381/2"])

    def test_fast_delete_confirmation_is_a_query_parameter(self) -> None:
        self.client.fast_delete_dbnum(8000)
        request = RecordingHandler.requests[-1]
        self.assertEqual(request["method"], "DELETE")
        self.assertIn("/api/v1/dbnums/8000/data?", str(request["path"]))
        self.assertIn("confirm=8000", str(request["path"]))
        self.assertIsNone(request["body"])

    def test_dbnum_and_task_wait_helpers(self) -> None:
        row = self.client.wait_for_watermark(8000, 26, timeout=1)
        self.assertEqual(row["applied_sesno"], 26)
        task = self.client.wait_for_task("task with space", timeout=1)
        self.assertEqual(task["state"], "succeeded")
        self.assertIn("task%20with%20space", str(RecordingHandler.requests[-1]["path"]))

    def test_wait_for_task_treats_partial_as_terminal_immediately(self) -> None:
        before_count = len(RecordingHandler.requests)
        task = self.client.wait_for_task("partial-task", timeout=0.3, interval=0.5)
        after_count = len(RecordingHandler.requests)
        self.assertEqual(task["state"], "partial")
        self.assertEqual(after_count - before_count, 1)
        self.assertEqual(RecordingHandler.requests[-1]["path"], "/api/v1/tasks/partial-task")

    def test_http_errors_are_structured(self) -> None:
        with self.assertRaises(ApiError) as caught:
            self.client._request("GET", "/api/v1/fail")
        self.assertEqual(caught.exception.status, 409)
        self.assertEqual(caught.exception.body, {"error": "fixture conflict"})


class MacroTests(unittest.TestCase):
    def test_normalize_redirects_log_and_removes_terminal_commands(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            log = Path(temp) / "evidence.log"
            actual = normalize_macro(
                'ALPHA LOG "old.log" OVER\n/TEST\nFINISH\nquit\n', alpha_log=log
            )
        self.assertIn(log.resolve().as_posix(), actual)
        self.assertIn("/TEST", actual)
        self.assertNotIn("FINISH", actual.upper())
        self.assertNotIn("QUIT", actual.upper())

    def test_runner_uses_log_name_expected_by_l3_suite(self) -> None:
        class FakeTools:
            def run_l3_driver(self, macro: Path, **_kwargs: object) -> ToolResult:
                self.macro = macro
                return ToolResult(("l3_suite",), 0, "ok", "", 0.0)

        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / "source.mac"
            source.write_text('ALPHA LOG "old.log" OVER\nQ CE\nFINISH\n', encoding="utf-8")
            tools = FakeTools()
            from gen_model_testing import E3dTtyRunner

            E3dTtyRunner(tools, root, root, root).run(source, label="apply")
            generated = tools.macro.read_text(encoding="utf-8")
        self.assertIn((root / "apply.log").resolve().as_posix(), generated)
        self.assertNotIn("apply.alpha.log", generated)


class RustToolsTests(unittest.TestCase):
    def test_l3_driver_exports_launcher_path_not_boolean_flag(self) -> None:
        class CapturingTools(RustTools):
            def run(self, name: str, args: object, **kwargs: object) -> ToolResult:
                self.captured = (name, args, kwargs)
                return ToolResult((name,), 0, "ok", "", 0.0)

        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            tools = CapturingTools(root, bin_dir=root)
            tools.run_l3_driver(root / "case.mac", project_dir=root, e3d_install=root)
            env = tools.captured[2]["env"]
        self.assertTrue(env["L3_E3D_DRIVER"].endswith("run_ams_c_entrymacro.bat"))
        self.assertNotEqual(env["L3_E3D_DRIVER"], "1")

    def test_run_captures_output_and_exit_status(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            if os.name == "nt":
                executable = root / "echo_tool.exe"
                executable.write_bytes(Path(sys.executable).read_bytes())
                result = RustTools(root, bin_dir=root).run(
                    "echo_tool", ["-c", "print('seen:value', end='')"]
                )
            else:
                executable = root / "echo_tool"
                executable.write_text("#!/bin/sh\nprintf 'seen:%s' \"$1\"\n", encoding="utf-8")
                executable.chmod(0o755)
                result = RustTools(root, bin_dir=root).run("echo_tool", ["value"])
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "seen:value")

    def test_missing_executable_reports_checked_locations(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            with self.assertRaises(FileNotFoundError) as caught:
                RustTools(Path(temp), bin_dir=Path(temp)).executable("missing")
        self.assertIn("missing", str(caught.exception))


if __name__ == "__main__":
    unittest.main()
