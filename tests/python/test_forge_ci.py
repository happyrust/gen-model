"""GenModel's Rust build routes, signed artifact gate and external frontend guard."""
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
from unittest import mock
import importlib.util


ROOT = Path(__file__).resolve().parents[2]
ACTION = ROOT / ".github" / "actions" / "setup-forge"
WORKFLOWS = ROOT / ".github" / "workflows"
# GitHub job count, not count of YAML or of pure metadata checks.
COVERAGE = {"linux-binary": 1, "linux-stack-build": 3, "ubuntu-stack-package": 1,
            "windows-binary": 1, "windows-tests": 3}
COMMAND = re.compile(r"(?im)^[ \t]*(?:run:[ \t]+)?(?:&[ \t]+)?cargo(?:\.exe)?"
                     r"(?:[ \t]+\+[\w.-]+)?[ \t]+"
                     r"(?:build|bench|test|check|clippy|install|rustc|doc|rustdoc|run)\b")


def module(name):
    spec = importlib.util.spec_from_file_location(name, ACTION / (name + ".py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class WorkflowTest(unittest.TestCase):
    def test_no_direct_codegen(self):
        self.assertRegex("          cargo +nightly build", COMMAND)
        self.assertRegex("        run: cargo test --lib", COMMAND)
        for f in WORKFLOWS.glob("*.y*ml"):
            self.assertNotRegex(f.read_text(encoding="utf-8"), COMMAND, f.name)

    def test_setup_reaches_all_compiling_jobs_only(self):
        for name, n in COVERAGE.items():
            s = (WORKFLOWS / (name + ".yml")).read_text(encoding="utf-8")
            self.assertEqual(s.count("uses: ./" + ("" if name == "windows-binary" else "gen-model/")
                                     + ".github/actions/setup-forge"), n, name)
            self.assertNotRegex(s, r"(?m)^\s*(?:key:\s*)?cargo-.+$")
            self.assertNotRegex(s, r"\bnightly-2026-(?:08-02|11-19)\b")
        self.assertTrue((ACTION / "action.yml").is_file())

    def test_preserve_distinct_targets_and_gates(self):
        linux = (WORKFLOWS / "linux-stack-build.yml").read_text(encoding="utf-8")
        self.assertIn("forge +1.100.1 build --release --locked --target x86_64-unknown-linux-musl", linux)
        self.assertRegex(linux, r"(?s)working-directory: rs-server.*?forge \+nightly-2026-11-13 build --release --locked")
        w = (WORKFLOWS / "windows-tests.yml").read_text(encoding="utf-8")
        self.assertIn("forge +nightly-2026-11-13 test --locked -p aios-database --doc", w)
        # v0.2.0 treats even a commented configuration word as a doctest override.
        self.assertNotIn("rustdocflags", (ROOT / ".cargo" / "config.toml").read_text(encoding="utf-8"))
        self.assertIn("forge +1.100.1 check --locked", w)
        self.assertIn("maturin", w)

    def test_only_the_fresh_wheel_is_consumed(self):
        w = (WORKFLOWS / "windows-tests.yml").read_text(encoding="utf-8")
        self.assertNotIn("run: maturin build", w)
        self.assertIn("setup-forge/wheel.py build --locked", w)
        self.assertIn('python -m pip install --force-reinstall "$env:GENMODEL_FRESH_WHEEL"', w)
        self.assertIn("path: " + "$"+"{{ env.GENMODEL_FRESH_WHEEL }}", w)
        self.assertNotIn(r"wheels\*.whl", w)

    def test_linux_binary_has_no_legacy_cached_release_bypass(self):
        x = (WORKFLOWS / "linux-binary.yml").read_text(encoding="utf-8")
        self.assertNotIn("cached_version=", x)
        self.assertIn("forge +nightly-2026-11-13 build --release --locked -p aios-server", x)

    def test_block_floating_toolchain_downgrade(self):
        for n in COVERAGE:
            x = (WORKFLOWS / (n + ".yml")).read_text(encoding="utf-8")
            self.assertNotRegex(x, r"rustup toolchain install (?:stable|nightly)(?:\s|$)")
            self.assertNotRegex(x, r"\bFORGE_ALLOW_UNTRUSTED_BACKEND\s*[:=]")


class ArtifactTest(unittest.TestCase):
    def setUp(self):
        self.setup = module("install")
        self.wheel = module("wheel")

    def test_corrupt_checksum_fails_before_signature_or_extraction(self):
        with tempfile.TemporaryDirectory() as td, mock.patch.object(subprocess, "run") as run:
            p = Path(td)
            a = p / "archive"
            a.write_bytes(b"corrupt")
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                self.setup.verify_extract(a, p / "absent.sig", p / "unused", "0" * 64)
            run.assert_not_called()
            self.assertFalse((p / "unused").exists())

    def test_good_hash_does_not_excuse_an_invalid_signature(self):
        with tempfile.TemporaryDirectory() as td:
            p = Path(td)
            a = p / "archive"
            a.write_bytes(b"untrusted")
            with mock.patch.object(subprocess, "run", side_effect=subprocess.CalledProcessError(255, "ssh-keygen")) as verify:
                with self.assertRaises(subprocess.CalledProcessError):
                    self.setup.verify_extract(a, p / "bad.sig", p / "unused", self.setup.digest(a))
                self.assertEqual(verify.call_args.args[0][:3], ["ssh-keygen", "-Y", "verify"])
                self.assertFalse((p / "unused").exists())

    def test_wheel_refuses_without_strict_gate(self):
        with mock.patch.dict(self.wheel.os.environ, {}, clear=True):
            with self.assertRaisesRegex(SystemExit, "strict Forge"):
                self.wheel.main(["build", "--out", "."])

    def test_only_known_pairs_are_provisioned(self):
        self.assertEqual(set(self.setup.ARCHIVES), {("Linux", "x86_64"), ("Windows", "AMD64")})
        for _, digest in self.setup.ARCHIVES.values():
            self.assertRegex(digest, r"^[0-9a-f]{64}$")


if __name__ == "__main__":
    unittest.main()
