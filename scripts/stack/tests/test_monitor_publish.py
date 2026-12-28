import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

CI = Path(__file__).resolve().parents[1] / "ci"
sys.path.insert(0, str(CI))
import publish_monitor as pub


class ReleaseGates(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.work = Path(folder.name)
        self.tag = "monitor-0.6.1"
        self.commit = "d" * 40
        self.rs = pub.read(CI / "release-inputs.json")["sources"]["rs-server"]["commit"]

    def test_unexpected_input_and_unsealed_payload(self):
        for invalid in ("..", ".hidden", "nested/file", "release..x", "bad.", "two words"):
            with self.assertRaises(ValueError):
                pub.package_names(invalid, True)
        packages, metadata = pub.package_names("0.6.1", True)
        for file in [packages[0] + ".age", packages[0] + ".sha256", *metadata]:
            (self.work / file).write_bytes(b"unexpected")
        with self.assertRaisesRegex(ValueError, "encrypted"):
            pub.checked_stage(self.work, "0.6.1", True, {})
        (self.work / "debug.log").touch()
        with self.assertRaisesRegex(ValueError, "staged"):
            pub.checked_stage(self.work, "0.6.1", True, {})

    def test_mismatched_smoke_report(self):
        m = {"components": [{"id":"backend","build_id":"build"}, {"id":"rs-server","commit":self.rs}]}
        r = {"package":"x.tar.gz","sha256":"hash","fixture":"PortableBlank","backend":"build",
             "rs_commit":self.rs,"essential_libraries":3,"checks":list(pub.CHECKS)}
        with self.assertRaises(ValueError):
            pub.smoke(r, "x.tar.gz", "hash", m)
        r["checks"].append("strict-smoke")
        pub.smoke(r, "x.tar.gz", "hash", m)
        for k, v in (("rs_commit","other"),("backend","old"),("essential_libraries",0),("sha256","changed")):
            with self.assertRaises(ValueError):
                pub.smoke({**r,k:v}, "x.tar.gz", "hash", m)

    def test_no_promotion_after_failed_verification(self):
        env = dict(DELIVERY="publish", GITHUB_REPOSITORY="owner/project", GITHUB_SHA=self.commit,
                   GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_TYPE="branch", GITHUB_REF_NAME="test",
                   GITHUB_STEP_SUMMARY=str(self.work / "summary"))
        for outcome in ["advanced", "duplicate", "existing tag", "upload failure", "wrong sha", "missing", "ok"]:
            calls = []
            def fake(*args):
                calls.append(args[:2])
                if args[0] == "api":
                    if "--paginate" in args:
                        return self.tag if outcome == "duplicate" else ""
                    return json.dumps([{"ref":"refs/tags/" + self.tag}]) if outcome == "existing tag" else "[]"
                if args[:2] == ("release","create") and outcome == "upload failure":
                    raise RuntimeError("simulated interrupted upload")
                if args[:2] == ("release","view"):
                    return json.dumps({"targetCommitish":"x" if outcome=="wrong sha" else self.commit,
                                       "assets":[] if outcome=="missing" else [{"name":"archive.age","digest":"sha256:abc"}],
                                       "url":"release", "isDraft":("release","edit") not in calls})
                return ""
            with self.subTest(outcome=outcome), patch.dict(os.environ, env), \
                 patch.object(pub, "git", return_value="new" if outcome=="advanced" else self.rs), \
                 patch.object(pub, "collect", return_value=(self.work, {"archive.age":"abc"})), \
                 patch.object(pub, "github", side_effect=fake):
                if outcome == "ok":
                    pub.publish(self.work,"0.6.1",True)
                    self.assertEqual(calls.count(("release","edit")),1)
                else:
                    with self.assertRaises((ValueError,RuntimeError)):
                        pub.publish(self.work,"0.6.1",True)
                    self.assertNotIn(("release","edit"), calls)
                if outcome in ("advanced","duplicate","existing tag"):
                    self.assertNotIn(("release","create"),calls)


if __name__ == "__main__":
    unittest.main()
