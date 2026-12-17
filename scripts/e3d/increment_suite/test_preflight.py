import json
import tempfile
import unittest
from pathlib import Path
from preflight import prepare


class Discovery(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        base = Path(temp.name).resolve()
        self.root = base / "isolated copy"
        self.source = base / "source"
        self.source.mkdir()
        self.config = self.project("QA1")

    def project(self, code):
        identity = dict(project_name="Plant " + code, project_code=code)
        (self.root / identity["project_name"]).mkdir(parents=True)
        (self.root / ".private-copy.json").write_text(json.dumps(identity))
        return dict(identity, source_root=str(self.source), private_root=str(self.root),
                    mdb="/TEST", types=["EQUI", "BRAN"])

    def test_portable(self):
        macro = prepare(self.config)
        self.assertEqual(macro, prepare(self.project("ZZ9")))
        self.assertNotIn("SAVEWORK", macro)
        self.assertIn("COLLECT ALL EQUI", macro)

    def test_invalid(self):
        for patch in [dict(project_code="OTHER"), dict(mdb="X\nSAVEWORK"),
                      dict(types=["EQUI\nDELETE"]), dict(source_root=str(self.root))]:
            with self.assertRaises(ValueError):
                prepare(dict(self.config, **patch))

    def test_shared_file(self):
        original = self.source / "db"
        original.write_bytes(b"fixture")
        (self.root / self.config["project_name"] / "db").hardlink_to(original)
        with self.assertRaises(ValueError):
            prepare(self.config)
