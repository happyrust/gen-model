"""Guard for GitHub #537: UDET definitions are not a geometry input.

The cascade inventory records "DICT UDET definition changes -> DESI roots" as not done
(docs/2026-09-04_model-cascade-update-inventory.md, row 18). That decision holds only
while e3d-model reads the UDET catalogue for RVM export names and nowhere else. This
test fails when another module starts reading it, so the decision gets revisited.
"""

import re
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
MODEL_SRC = REPO.parent / "vendor" / "e3d-model" / "src"
ALLOWED_FILES = {"udet.rs", "project_session.rs", "db_discovery.rs"}
ALLOWED_DIRS = {"rvm_export"}
UDET_USE = re.compile(r'UdetCatalog|\budets\b|display_noun|"UDTYPE"|"UKEY"')


class UdetIsNotAGeometryInput(unittest.TestCase):
    @unittest.skipUnless(MODEL_SRC.is_dir(), "e3d-model checkout not found next to this repo")
    def test_only_export_and_session_code_reads_the_udet_catalogue(self):
        offenders = []
        for path in sorted(MODEL_SRC.rglob("*.rs")):
            rel = path.relative_to(MODEL_SRC)
            if len(rel.parts) == 1 and rel.name in ALLOWED_FILES:
                continue
            if rel.parts[0] in ALLOWED_DIRS:
                continue
            if UDET_USE.search(path.read_text(encoding="utf-8", errors="replace")):
                offenders.append(rel.as_posix())
        self.assertEqual(
            offenders,
            [],
            "e3d-model now reads the UDET catalogue outside RVM export: revisit cascade row 18 (GitHub #537)",
        )


if __name__ == "__main__":
    unittest.main()