"""Offline regressions for the repository's Rust layer and legacy-production gates."""

import importlib.util
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("repo_invariants", ROOT / "scripts/check_repo_invariants.py")
invariants = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(invariants)


class LayerDirectionTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.src = self.root / "src"
        (self.src / "store_ops").mkdir(parents=True)
        (self.src / "lib.rs").write_text(
            "mod bootstrap;\nmod bench_probe;\nmod store_ops;\nmod runtime_exec;\n"
            "pub use bootstrap::{run_cli, api::{self as upper_api, start as start_alias}};\n"
            "pub use bench_probe::fmt_elapsed;\n",
            encoding="utf-8",
        )
        (self.src / "bootstrap.rs").write_text("use crate::runtime_exec::Worker;\n", encoding="utf-8")

    def check(self, source):
        (self.src / "store_ops/probe.rs").write_text(source, encoding="utf-8")
        with patch.object(invariants, "REPO_ROOT", self.root), patch.object(invariants, "PROBLEMS", []):
            invariants.check_layer_direction()
            return list(invariants.PROBLEMS)

    def test_same_reexport_is_reported_once_in_plain_and_grouped_imports(self):
        # run_cli is the real crate-root re-export from bootstrap.
        for spelling in ("crate::run_cli", "crate::{run_cli}", "crate::{run_cli as run}"):
            with self.subTest(spelling=spelling):
                messages = self.check("use " + spelling + ";\n")
                self.assertEqual(len(messages), 1, messages)
                self.assertIn("src/store_ops/probe.rs:1", messages[0])
                self.assertIn("crate::run_cli` (from `bootstrap`)", messages[0])

    def test_nested_groups_aliases_and_self_use_their_source_module(self):
        # The module name is imported once even when the group binds both self and a child.
        for spelling, target in (
            ("crate::{bootstrap::{self as upstream, run_cli}}", "bootstrap"),
            ("crate::{{start_alias as go}}", "start_alias"),
            ("crate::{upper_api as service}", "upper_api"),
        ):
            with self.subTest(spelling=spelling):
                messages = self.check("use " + spelling + ";\n")
                self.assertEqual(len(messages), 1, messages)
                self.assertIn(f"crate::{target}` (from `bootstrap`)", messages[0])

    def test_lower_imports_and_alias_names_do_not_create_false_edges(self):
        for spelling in (
            "crate::fmt_elapsed",
            "crate::{fmt_elapsed as run_cli}",
            "crate::{bench_probe::{self as bootstrap, fmt_elapsed}}",
            "crate::{self as here, fmt_elapsed}",
        ):
            with self.subTest(spelling=spelling):
                self.assertEqual(self.check("use " + spelling + ";\n"), [])

    def test_direct_layer_edges_still_follow_the_existing_rank_order(self):
        for spelling in ("crate::runtime_exec::Worker", "aios_database::{runtime_exec::{self, Worker}}"):
            with self.subTest(spelling=spelling):
                messages = self.check("use " + spelling + ";\n")
                self.assertEqual(len(messages), 1, messages)
                self.assertIn("higher layer `runtime_exec`", messages[0])
        self.assertEqual(self.check("use crate::{store_ops::{self, probe}};\n"), [])

    def test_production_after_test_item_is_still_checked_at_its_line(self):
        messages = self.check(
            "#[cfg(test)]\nmod tests { use crate::run_cli; }\n"
            "use crate::{\n    fmt_elapsed,\n    run_cli,\n};\n"
        )
        self.assertEqual(len(messages), 1, messages)
        self.assertIn("src/store_ops/probe.rs:5", messages[0])

    def test_domain_layers_share_one_rank(self):
        (self.src / "room").mkdir()
        probe = self.src / "room/probe.rs"
        probe.write_text("use crate::room::model;" + chr(10) + "use crate::spatial::query;" + chr(10), encoding="utf-8")
        self.assertEqual(self.check(""), [])
        probe.write_text("use crate::runtime_exec::Worker;" + chr(10), encoding="utf-8")
        messages = self.check("")
        self.assertEqual(len(messages), 1, messages)
        self.assertIn("src/room/probe.rs:1", messages[0])
        self.assertIn("higher layer `runtime_exec`", messages[0])
        probe.write_text("", encoding="utf-8")
        messages = self.check("use crate::room::probe;" + chr(10))
        self.assertEqual(len(messages), 1, messages)
        self.assertIn("higher layer `room`", messages[0])


PS_GATE = ROOT / "scripts/check-production-no-legacy.ps1"
RECORD_PATH = Path("crates/aios-e3d-record/src")
MIGRATED = ("db_file_registry.rs", "db_generation.rs", "project_locator.rs", "refno_route.rs", "dabacon_tag_summary.rs")
POWERSHELL = shutil.which("pwsh") or shutil.which("powershell")


def configured_production_paths():
    block = PS_GATE.read_text(encoding="utf-8").split("$production = @(", 1)[1].split(")", 1)[0]
    return [Path(path) for path in re.findall(r"'([^']+)'", block)]


class ProductionLegacyGateTests(unittest.TestCase):
    def test_gate_decodes_on_windows_powershell_51(self):
        # Without a BOM, PowerShell 5.1 uses the machine code page.
        raw = PS_GATE.read_bytes()
        if raw.startswith(b"\xef\xbb\xbf"):
            raw.decode("utf-8-sig")
        else:
            raw.decode("ascii")

    def test_all_five_migrated_sources_are_in_the_scan_scope(self):
        scope = configured_production_paths()
        for name in MIGRATED:
            path = RECORD_PATH / name
            with self.subTest(path=path):
                self.assertTrue((ROOT / path).is_file(), path)
                self.assertTrue(any(root == path or root in path.parents for root in scope), path)

    @unittest.skipUnless(POWERSHELL, "native PowerShell is not installed")
    def test_real_gate_accepts_clean_sources_and_names_each_legacy_hit(self):
        with tempfile.TemporaryDirectory() as folder:
            temp = Path(folder)
            for root in configured_production_paths():
                target = temp / root
                if target.suffix == ".rs":
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.touch()
                else:
                    target.mkdir(parents=True, exist_ok=True)
            record = temp / RECORD_PATH
            record.mkdir(parents=True, exist_ok=True)
            for name in MIGRATED:
                (record / name).write_text("fn current_model() {}\n", encoding="utf-8")

            def run_gate():
                return subprocess.run(
                    [POWERSHELL, "-NoProfile", "-NonInteractive", "-File", str(PS_GATE)],
                    cwd=temp, capture_output=True, timeout=30,
                )

            clean = run_gate()
            self.assertEqual(clean.returncode, 0, clean.stderr)
            self.assertIn(b"PRODUCTION_LEGACY_SCAN_OK", clean.stdout)
            for name in MIGRATED:
                (record / name).write_text("fn retired() { process_meshes_by_dbnos(); }\n", encoding="utf-8")
            rejected = run_gate()
            self.assertNotEqual(rejected.returncode, 0)
            for name in MIGRATED:
                self.assertIn((name + ":1:").encode(), rejected.stdout)


if __name__ == "__main__":
    unittest.main()
