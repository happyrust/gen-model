#!/usr/bin/env python3
"""Unit and live-readonly tests for WP-3/WP-7 portable increment tooling.

Covers:
  - compare_attrs.py: E3D ORI vs Euler matrix equivalence, mm/ref/exact rules, unnamed NAME rule,
    exists=false deletes, M16 room-edge parity, Tier-1 6-item negative-control gate, and live
    read-only GET /api/v1/element/attributes-at check (skipped cleanly if local service absent).
  - verify_tri_party.py: all 4 reconciliation verdicts (ok, macro_invalid, planner_bug, gen_or_ingest_bug).
  - new_auto_restore.py: all 5 ideal Batch 2a prototypes + Tier B/C rejection + idempotency.
"""

from __future__ import annotations

import json
import pathlib
import re
import sys
import unittest
import urllib.error

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
SUITE_DIR = REPO_ROOT / "scripts" / "e3d" / "increment_suite"
sys.path.insert(0, str(SUITE_DIR))

import compare_attrs  # noqa: E402
import new_auto_restore  # noqa: E402
import verify_portable_backend  # noqa: E402
import verify_tri_party  # noqa: E402

sys.path.insert(0, str(SUITE_DIR / "tools"))
import verify_portable_run_semantics  # noqa: E402


class TestCompareAttrs(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.whitelist = json.loads((SUITE_DIR / "attr-whitelist.json").read_text(encoding="utf-8"))

    def test_whitelist_structure_and_risky_isolation(self) -> None:
        nouns = self.whitelist["nouns"]
        self.assertEqual(len(nouns), 17)
        # BRAN has HPOS/TPOS/PSPE/HSTU, not POS/ORI/SPRE
        bran_attrs = nouns["BRAN"]["attributes"]
        self.assertIn("HPOS", bran_attrs)
        self.assertIn("PSPE", bran_attrs)
        self.assertNotIn("POS", bran_attrs)
        self.assertNotIn("SPRE", bran_attrs)
        # Risky 8 isolated out of default attributes
        self.assertIn("POS", nouns["SITE"]["risky_isolated"])
        self.assertNotIn("POS", nouns["SITE"]["attributes"])
        self.assertIn("DESC", nouns["BRAN"]["risky_isolated"])
        self.assertIn("PURP", nouns["PIPE"]["risky_isolated"])

    def test_ori_matrix_equivalence(self) -> None:
        # Identity: Y is N and Z is U == [0, 0, 0]
        m_id_e3d = compare_attrs.e3d_ori_to_matrix("Y IS N AND Z IS U")
        m_id_be = compare_attrs.euler_deg_to_matrix(0.0, 0.0, 0.0)
        self.assertAlmostEqual(compare_attrs.rotation_angle_diff_deg(m_id_e3d, m_id_be), 0.0, places=6)

        # Rotate +90 deg around Z: X->N, Y->W, Z->U -> "Y IS W AND Z IS U" == [0, 0, 90]
        m_rot_e3d = compare_attrs.e3d_ori_to_matrix("Y IS W AND Z IS U")
        m_rot_be = compare_attrs.euler_deg_to_matrix(0.0, 0.0, 90.0)
        self.assertAlmostEqual(compare_attrs.rotation_angle_diff_deg(m_rot_e3d, m_rot_be), 0.0, places=6)

        # Mismatch 90 deg must fail
        ok, _ = compare_attrs.compare_single_attr("ori_matrix", "Y IS W AND Z IS U", [0.0, 0.0, 0.0], {"ori_deg_tol": 0.05})
        self.assertFalse(ok)

    def test_pos_ref_unnamed_and_delete(self) -> None:
        self.assertEqual(compare_attrs.parse_e3d_pos("E 1000mm N -500mm U 250mm"), [1000.0, -500.0, 250.0])
        self.assertEqual(compare_attrs.parse_e3d_pos("W 400 S 200 D 50"), [-400.0, -200.0, -50.0])
        self.assertEqual(compare_attrs.normalize_refno("=24384/26549"), "24384/26549")
        self.assertEqual(compare_attrs.normalize_refno("pe:24384_26549"), "24384/26549")

        # Unnamed element + deleted element parity
        e3d = {
            "elements": {
                "unnamed-box": {"exists": True, "noun": "BOX", "attrs": {"NAME": "", "XLEN": 1000.0}},
                "/AIOS-PT-DEL": {"exists": False, "noun": "BOX", "attrs": {}},
            }
        }
        be_ok = {
            "elements": {
                "unnamed-box": {"exists": True, "noun": "BOX", "attrs": {"XLEN": 1000.0}},
                "/AIOS-PT-DEL": {"exists": False, "noun": "BOX", "attrs": {}},
            }
        }
        res_ok = compare_attrs.compare_attribute_snapshots(e3d, be_ok, self.whitelist)
        self.assertEqual(res_ok["verdict"], "pass")

        be_ghost = {
            "elements": {
                "unnamed-box": {"exists": True, "noun": "BOX", "attrs": {"XLEN": 1000.0}},
                "/AIOS-PT-DEL": {"exists": True, "noun": "BOX", "attrs": {"XLEN": 1000.0}},
            }
        }
        res_ghost = compare_attrs.compare_attribute_snapshots(e3d, be_ghost, self.whitelist)
        self.assertEqual(res_ghost["verdict"], "fail")
        self.assertEqual(res_ghost["mismatches"][0]["field"], "__exists__")

    def test_m16_room_edge_companion_check(self) -> None:
        ok = compare_attrs.compare_room_edges([("R101", "EQ1")], [("R101", "EQ1")])
        self.assertEqual(ok["verdict"], "pass")
        killed = compare_attrs.compare_room_edges([("R101", "EQ1"), ("R102", "EQ1")], [("R101", "EQ1")])
        self.assertEqual(killed["verdict"], "fail")
        self.assertEqual(killed["room_edges_diff_count"], 1)

    def test_tier1_negative_control_gate_100_percent(self) -> None:
        gate = compare_attrs.run_tier1_negative_control_gate(self.whitelist)
        self.assertEqual(gate["verdict"], "pass", json.dumps(gate, indent=2))
        self.assertFalse(gate["false_red"])
        self.assertEqual(gate["killed"], 6)
        self.assertEqual(gate["total"], 6)

    def test_live_readonly_attributes_at_if_available(self) -> None:
        try:
            rec = compare_attrs.fetch_backend_attributes_at("http://127.0.0.1:8482", 8000, "24384/26549", 725)
        except (urllib.error.URLError, TimeoutError, OSError):
            self.skipTest("local aios-database on 127.0.0.1:8482 not reachable")
        self.assertIn("exists", rec)
        self.assertEqual(rec["refno"], "24384/26549")


class TestTriPartyReconciliation(unittest.TestCase):
    def test_all_verdicts(self) -> None:
        ok = verify_tri_party.reconcile_window(
            sesno_before=100, sesno_after=102,
            pml_intent_refnos=["=24384/10"], db_actual_refnos=["24384/10"],
            backend_planned_refnos=["24384/10"], oracle_passed=True,
        )
        self.assertEqual(ok["verdict"], "ok")
        self.assertEqual(ok["sesno_delta"], 2)

        macro_bad = verify_tri_party.reconcile_window(
            sesno_before=100, sesno_after=100,
            pml_intent_refnos=["24384/10"], db_actual_refnos=[],
            backend_planned_refnos=[], oracle_passed=True,
        )
        self.assertEqual(macro_bad["verdict"], "macro_invalid")

        planner_bad = verify_tri_party.reconcile_window(
            sesno_before=100, sesno_after=101,
            pml_intent_refnos=["24384/10"], db_actual_refnos=["24384/10"],
            backend_planned_refnos=[], oracle_passed=False,
        )
        self.assertEqual(planner_bad["verdict"], "planner_bug")

        gen_bad = verify_tri_party.reconcile_window(
            sesno_before=100, sesno_after=101,
            pml_intent_refnos=["24384/10"], db_actual_refnos=["24384/10"],
            backend_planned_refnos=["24384/10"], oracle_passed=False,
        )
        self.assertEqual(gen_bad["verdict"], "gen_or_ingest_bug")


class TestTierAAutoRestore(unittest.TestCase):
    def test_five_ideal_prototypes(self) -> None:
        cases = [
            (
                "C01-move",
                {"{{RUN_PREFIX}}-EQ-A": {"POS": "E 40000 N 5000 U 0", "ORI": "Y IS N AND Z IS U"}},
                {"{{RUN_PREFIX}}-EQ-A": {"POS": "E 40500 N 5000 U 0", "ORI": "Y IS N AND Z IS U"}},
                ["POS E 40000 N 5000 U 0"],
                ["ORI"],
            ),
            (
                "C01-rot-u",
                {"{{RUN_PREFIX}}-EQ-A": {"POS": "E 40000 N 5000 U 0", "ORI": "Y IS N AND Z IS U"}},
                {"{{RUN_PREFIX}}-EQ-A": {"POS": "E 40000 N 5000 U 0", "ORI": "Y IS W AND Z IS U"}},
                ["ORI Y IS N AND Z IS U"],
                ["POS "],
            ),
            (
                "C01-compound",
                {"{{RUN_PREFIX}}-EQ-A": {"POS": "E 40000 N 5000 U 0", "ORI": "Y IS N AND Z IS U"}},
                {"{{RUN_PREFIX}}-EQ-A": {"POS": "E 40000 N 5300 U 0", "ORI": "Y IS W AND Z IS U"}},
                ["POS E 40000 N 5000 U 0", "ORI Y IS N AND Z IS U"],
                [],
            ),
            (
                "B01-resize",
                {"{{RUN_PREFIX}}-BOX-A1": {"XLEN": 2000, "YLEN": 1000, "ZLEN": 500}},
                {"{{RUN_PREFIX}}-BOX-A1": {"XLEN": 1600, "YLEN": 1200, "ZLEN": 800}},
                ["XLEN 2000", "YLEN 1000", "ZLEN 500"],
                [],
            ),
            (
                "A02-box-pos",
                {"{{RUN_PREFIX}}-BOX-PRIM": {"POS": [0.0, 0.0, 0.0]}},
                {"{{RUN_PREFIX}}-BOX-PRIM": {"POS": [400.0, 0.0, 0.0]}},
                ["POS E 0 N 0 U 0"],
                [],
            ),
        ]
        for cid, b_map, a_map, must_have, must_not in cases:
            b = {"elements": {k: {"exists": True, "attrs": v} for k, v in b_map.items()}}
            a = {"elements": {k: {"exists": True, "attrs": v} for k, v in a_map.items()}}
            macro, summary = new_auto_restore.generate_tier_a_restore_macro(b, a, case_id=cid)
            self.assertIn('ALPHA LOG "{{LOG_PATH}}" OVER', macro)
            self.assertIn("SAVEWORK", macro)
            self.assertIn("-DONE", macro)
            for s in must_have:
                self.assertIn(s, macro, f"{cid} missing {s}")
            for s in must_not:
                self.assertNotIn(s, macro, f"{cid} wrote unchanged attr {s}")
            self.assertTrue(len(summary) >= 1)

    def test_rejects_tier_bc_mutations(self) -> None:
        # Tier B: NAME rename
        b = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"NAME": "/OLD"}}}}
        a = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"NAME": "/NEW"}}}}
        with self.assertRaises(ValueError):
            new_auto_restore.generate_tier_a_restore_macro(b, a, case_id="rename")

        # Tier C: delete/create
        b2 = {"elements": {"{{RUN_PREFIX}}-BOX-1": {"exists": True, "attrs": {"XLEN": 100}}}}
        a2 = {"elements": {"{{RUN_PREFIX}}-BOX-1": {"exists": False, "attrs": {}}}}
        with self.assertRaises(ValueError):
            new_auto_restore.generate_tier_a_restore_macro(b2, a2, case_id="delete")

    def test_m10_large_coords_nulref_ori_and_newline_guards(self) -> None:
        # Large coordinate > 1e6 mm must not lose precision or emit scientific notation
        b = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"POS": [1234567.5, -2000000.25, 0.0], "HREF": None}}}}
        a = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"POS": [1234568.5, -2000000.25, 0.0], "HREF": "{{CATA_NOZZ}}"}}}}
        macro, _ = new_auto_restore.generate_tier_a_restore_macro(b, a, case_id="large-coord")
        self.assertIn("POS E 1234567.5 N -2000000.25 U 0", macro)
        self.assertNotIn("e+", macro.lower())
        self.assertIn("HREF =0/0", macro)

        # Non-string ORI rejected
        b_ori = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"ORI": [0.0, 0.0, 90.0]}}}}
        a_ori = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"ORI": [0.0, 0.0, 0.0]}}}}
        with self.assertRaises(ValueError):
            new_auto_restore.generate_tier_a_restore_macro(b_ori, a_ori, case_id="bad-ori")

        # Hardcoded non-zero refno rejected
        b_ref = {"elements": {"{{RUN_PREFIX}}-BRAN": {"exists": True, "attrs": {"HREF": "=13244/108852"}}}}
        a_ref = {"elements": {"{{RUN_PREFIX}}-BRAN": {"exists": True, "attrs": {"HREF": "=0/0"}}}}
        with self.assertRaises(ValueError):
            new_auto_restore.generate_tier_a_restore_macro(b_ref, a_ref, case_id="bad-ref")

        # Newline PML injection rejected
        b_inj = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"DESC": "ok\nDELETE SITE"}}}}
        a_inj = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"DESC": "other"}}}}
        with self.assertRaises(ValueError):
            new_auto_restore.generate_tier_a_restore_macro(b_inj, a_inj, case_id="inj")

        # E3D WORD attributes (PURP, GTYP) emitted unquoted; STRING (DESC, FUNC) quoted
        b_word = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"PURP": "test", "GTYP": "", "DESC": "a'b", "FUNC": "pump"}}}}
        a_word = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"PURP": "UNSET", "GTYP": "PIPE", "DESC": "x", "FUNC": "y"}}}}
        macro_w, _ = new_auto_restore.generate_tier_a_restore_macro(b_word, a_word, case_id="word-attrs")
        self.assertIn("PURP TEST\n", macro_w)
        self.assertNotIn("PURP 'TEST'", macro_w)
        self.assertIn("GTYP UNSET\n", macro_w)
        self.assertIn("DESC 'a''b'\n", macro_w)
        self.assertIn("FUNC 'pump'\n", macro_w)

        # Invalid E3D WORD (>4 chars or injection) rejected
        b_badw = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"PURP": "TOOLONG"}}}}
        a_badw = {"elements": {"{{RUN_PREFIX}}-EQ-A": {"exists": True, "attrs": {"PURP": "TEST"}}}}
        with self.assertRaises(ValueError):
            new_auto_restore.generate_tier_a_restore_macro(b_badw, a_badw, case_id="bad-word")

    def test_parse_local_attr_probe_log_and_roundtrip(self) -> None:
        base_log = """
PORTABLE-PROBE-LOCAL-ATTRS-ALIVE
PORTABLE-ATTR-ELEM /AIOS-PT-T1-EQ-A EQUI
Position E 40000mm N 5000mm U 0mm wrt /S500
Orientation Y is N and Z is U
Description AIOS baseline
Purpose TEST
PORTABLE-ATTR-END
PORTABLE-ATTR-ELEM /AIOS-PT-T1-BOX-A1 BOX
Position E 0mm N 0mm U 0mm
Orientation Y is N and Z is U
Xlength 2000mm
Ylength 1000mm
Zlength 500mm
PORTABLE-ATTR-END
PORTABLE-PROBE-LOCAL-ATTRS-DONE
"""
        after_log = """
PORTABLE-PROBE-LOCAL-ATTRS-ALIVE
PORTABLE-ATTR-ELEM /AIOS-PT-T1-EQ-A EQUI
Position E 40500mm N 5300mm U 0mm
Orientation Y is W and Z is U
Description AIOS baseline
Purpose TEST
PORTABLE-ATTR-END
PORTABLE-ATTR-ELEM /AIOS-PT-T1-BOX-A1 BOX
Position E 0mm N 0mm U 0mm
Orientation Y is N and Z is U
Xlength 1.6e+03mm
Ylength 1200mm
Zlength 800mm
PORTABLE-ATTR-END
PORTABLE-PROBE-LOCAL-ATTRS-DONE
"""
        b = new_auto_restore.parse_local_attr_probe_log(base_log, concrete_prefix="/AIOS-PT-T1")
        a = new_auto_restore.parse_local_attr_probe_log(after_log, concrete_prefix="/AIOS-PT-T1")
        # Verify WRT /S500 did not corrupt N=5000 -> -500, and scientific notation parsed cleanly
        self.assertEqual(b["elements"]["{{RUN_PREFIX}}-EQ-A"]["attrs"]["POS"], [40000.0, 5000.0, 0.0])
        self.assertEqual(b["elements"]["{{RUN_PREFIX}}-EQ-A"]["attrs"]["DESC"], "AIOS baseline")
        self.assertEqual(a["elements"]["{{RUN_PREFIX}}-BOX-A1"]["attrs"]["XLEN"], 1600.0)
        macro, summary = new_auto_restore.generate_tier_a_restore_macro(b, a, case_id="live-log-rt")
        self.assertIn("{{RUN_PREFIX}}-EQ-A\n", macro)
        self.assertIn("POS E 40000 N 5000 U 0\n", macro)
        self.assertIn("ORI Y IS N AND Z IS U\n", macro)
        self.assertIn("{{RUN_PREFIX}}-BOX-A1\n", macro)
        self.assertIn("XLEN 2000\n", macro)
        self.assertNotIn("DESC ", macro)
        self.assertNotIn("PURP ", macro)
        self.assertEqual(set(summary.keys()), {"{{RUN_PREFIX}}-EQ-A", "{{RUN_PREFIX}}-BOX-A1"})

    def test_round5_fail_closed_probe_and_pml_injection_guards(self) -> None:
        # Missing DONE sentinel must fail closed
        with self.assertRaises(ValueError):
            new_auto_restore.parse_local_attr_probe_log("PORTABLE-ATTR-ELEM /AIOS-PT-X-EQ EQUI\nPORTABLE-ATTR-END\n")
        # E3D error line must fail closed
        with self.assertRaises(ValueError):
            new_auto_restore.parse_local_attr_probe_log("(2,109) Undefined name /X\nPORTABLE-PROBE-LOCAL-ATTRS-DONE\n")
        # Unclosed block before DONE must fail closed
        with self.assertRaises(ValueError):
            new_auto_restore.parse_local_attr_probe_log("PORTABLE-ATTR-ELEM /AIOS-PT-X-EQ EQUI\nPORTABLE-PROBE-LOCAL-ATTRS-DONE\n")
        # Duplicate element block must fail closed
        dup = (
            "PORTABLE-ATTR-ELEM /AIOS-PT-X-EQ EQUI\nPORTABLE-ATTR-END\n"
            "PORTABLE-ATTR-ELEM /AIOS-PT-X-EQ EQUI\nPORTABLE-ATTR-END\n"
            "PORTABLE-PROBE-LOCAL-ATTRS-DONE\n"
        )
        with self.assertRaises(ValueError):
            new_auto_restore.parse_local_attr_probe_log(dup)
        # Literal single-quoted E3D description preserved verbatim (not stripped)
        qlog = (
            "PORTABLE-ATTR-ELEM /AIOS-PT-X-EQ EQUI\n"
            "Description 'quoted'\n"
            "PORTABLE-ATTR-END\n"
            "PORTABLE-PROBE-LOCAL-ATTRS-DONE\n"
        )
        parsed_q = new_auto_restore.parse_local_attr_probe_log(qlog, concrete_prefix="/AIOS-PT-X")
        self.assertEqual(parsed_q["elements"]["{{RUN_PREFIX}}-EQ"]["attrs"]["DESC"], "'quoted'")
        # Scientific notation scalar parsing
        self.assertEqual(new_auto_restore._parse_mm_scalar("1.5e+06mm"), 1500000.0)
        # Strict PML injection guards on ORI, HREF, elem_name, and '$' escaping in DESC
        with self.assertRaises(ValueError):
            new_auto_restore._format_pml_assignment("ORI", "Y IS N AND Z IS U $M evil")
        with self.assertRaises(ValueError):
            new_auto_restore._format_pml_assignment("HREF", "/OK $M evil")
        with self.assertRaises(ValueError):
            new_auto_restore._format_pml_assignment("POS", "E 0 N 0 U 0 $M evil")
        self.assertEqual(new_auto_restore._format_pml_assignment("DESC", "cost $10 'ok'"), "DESC 'cost $$10 ''ok'''")
        with self.assertRaises(ValueError):
            new_auto_restore.generate_tier_a_restore_macro(
                {"elements": {"{{RUN_PREFIX}}-EQ $M evil": {"exists": True, "attrs": {"XLEN": 100}}}},
                {"elements": {"{{RUN_PREFIX}}-EQ $M evil": {"exists": True, "attrs": {"XLEN": 200}}}},
                case_id="bad-elem",
            )

    def test_batch2_migration_lever_check_mode(self) -> None:
        import subprocess
        lever = SUITE_DIR / "tools" / "migrate_portable_batch2.py"
        cp = subprocess.run([sys.executable, str(lever), "--check"], capture_output=True, text=True)
        self.assertEqual(cp.returncode, 0, cp.stderr + cp.stdout)
        payload = json.loads(cp.stdout)
        self.assertEqual(payload["status"], "ok")
        self.assertEqual(payload["summary"]["batch_2a"], 31)
        self.assertEqual(payload["summary"]["batch_2b"], 7)
        self.assertEqual(payload["summary"]["batch_3a_nk"], 8)
        self.assertEqual(payload["summary"]["batch_w1_t3_core"], 23)
        self.assertEqual(payload["summary"]["batch_w1_t3_uda"], 3)
        self.assertEqual(payload["summary"]["batch_w1_t4_t5"], 15)
        self.assertEqual(payload["summary"]["batch_w1_t5_core"], 9)
        self.assertEqual(payload["summary"]["batch_w2_pipe_core"], 10)
        self.assertEqual(payload["summary"]["batch_w2_t3_pipe"], 14)
        self.assertEqual(payload["summary"]["batch_w2_t3_uda"], 2)
        self.assertEqual(payload["summary"]["batch_w2_pipeconn"], 3)
        self.assertEqual(payload["summary"]["batch_w3_cable"], 2)
        self.assertEqual(payload["summary"]["batch_w3_support"], 16)
        self.assertEqual(payload["summary"]["batch_w3_pjoi"], 9)
        self.assertEqual(payload["summary"]["batch_w3_t5_stru"], 4)
        self.assertEqual(payload["summary"]["batch_w3_t5_cmpf"], 4)
        self.assertEqual(payload["summary"]["batch_w3_joint2"], 16)
        self.assertEqual(payload["summary"]["batch_w4_dual_db"], 7)
        self.assertEqual(payload["summary"]["batch_4a_proto"], 2)
        self.assertEqual(payload["summary"]["total_cases"], 185)

        manifest = json.loads((SUITE_DIR / "portable" / "portable-manifest.json").read_text(encoding="utf-8"))
        noop_ids = {c["id"] for c in manifest["cases"] if c.get("allow_noop_savework") is True}
        self.assertEqual(noop_ids, {"W3-claim-unclaim-save", "W3-claim-kept", "W3-save-nochange", "A11-same-value", "A09-spre-same", "W1-create-delete-unit"})
        for c in manifest["cases"]:
            if c["id"] not in noop_ids:
                self.assertNotIn("allow_noop_savework", c)

        w2_cases = [c for c in manifest["cases"] if str(c.get("batch", "")).startswith("w2-")]
        self.assertEqual(len(w2_cases), 29)
        for c in w2_cases:
            self.assertIn("pipe_spec", c["requires"])
            if c["id"] in ("E04-spre-swap", "S4-unit-recreate-changed"):
                self.assertEqual(c["requires"], ["pipe_spec", "pipe_elbo_swap"])
            elif c["id"] == "A10-uda-member":
                self.assertEqual(c["requires"], ["pipe_spec", "pipe_elbo", "uda_bend_text"])
            elif c["id"] == "A10-uda-zone-reset":
                self.assertEqual(c["requires"], ["pipe_spec", "pipe_elbo", "uda_zone_text_2"])
            elif c.get("batch") == "w2-pipeconn":
                self.assertEqual(c["requires"], ["pipe_spec", "pipe_nozz_conn"])
            else:
                self.assertEqual(c["requires"], ["pipe_spec", "pipe_elbo"])
            setups = c["setup"] if isinstance(c["setup"], list) else [c["setup"]]
            for rel in [*setups, *c["legs"]]:
                code = "\n".join(
                    ln for ln in (SUITE_DIR / rel).read_text(encoding="utf-8").splitlines()
                    if not ln.lstrip().startswith("--")
                )
                for forbidden in ("C-OR-1R345-C", "=13244/", "=13245/", "=13246/", "/ACP1000-Trough", ":MDSComment", ":G_ICS", ":FABTARGET"):
                    self.assertNotIn(forbidden, code)

        w3_s1_cases = [c for c in manifest["cases"] if c.get("batch") in ("w3-cable", "w3-support")]
        self.assertEqual(len(w3_s1_cases), 18)
        for c in w3_s1_cases:
            if c["batch"] == "w3-cable":
                self.assertEqual(c["requires"], ["cable_spec"])
            else:
                self.assertEqual(c["requires"], ["pipe_spec", "pipe_hstu_swap", "pipe_tee", "supp_spec", "stru_spec"])
            code = "\n".join(
                ln for rel in [c["setup"], *c["legs"]]
                for ln in (SUITE_DIR / rel).read_text(encoding="utf-8").splitlines()
                if not ln.lstrip().startswith("--")
            )
            for forbidden in ("/CBLP-LTG", "/CWAY-AREA01", "/PS-01-00", "/300-A-42", "/100-D-20", "/100-A-18", "/SITE-PIPING-AREA01", "/ZONE-PIPING-AREA01", "/A3B/PA", "T1-BULK", "T1-S7"):
                self.assertNotIn(forbidden, code)
        for origin_file in ("support_compre_bulk_apply.mac", "support_compre_bulk_copy_only_apply.mac", "support_compre_target_own_setup.mac"):
            txt = (SUITE_DIR / "portable" / "cases" / origin_file).read_text(encoding="utf-8")
            self.assertIn("POS {{SITE_ORIGIN}}", txt)
        for ballast_file in ("support_compre_bulk_apply.mac", "support_compre_bulk_copy_only_apply.mac"):
            self.assertIn("DO !i FROM 1 TO 400", (SUITE_DIR / "portable" / "cases" / ballast_file).read_text(encoding="utf-8"))

        w3_s2_cases = [c for c in manifest["cases"] if c.get("batch") in ("w3-pjoi", "w3-t5-stru", "w3-t5-cmpf")]
        self.assertEqual(len(w3_s2_cases), 17)
        for c in w3_s2_cases:
            if c["id"] == "D5-pjoi-spre":
                self.assertEqual(c["requires"], ["stru_spec", "stru_pjoi", "stru_pjoi_swap"])
            elif c["id"] == "D5-pjoi-desp-aps":
                self.assertEqual(c["requires"], ["stru_spec", "stru_pjoi", "stru_pjoi_cut"])
            elif c["id"] == "D5-ctl-pjoi-free":
                self.assertEqual(c["requires"], ["stru_spec", "stru_pjoi", "stru_pjoi_free"])
            elif c["batch"] == "w3-pjoi":
                self.assertEqual(c["requires"], ["stru_spec", "stru_pjoi"])
            elif c["id"] == "D5-stru-move-cross-frmw":
                self.assertEqual(c["requires"], ["stru_spec", "stru_joint_cut"])
            elif c["batch"] == "w3-t5-stru":
                self.assertEqual(c["requires"], ["stru_spec", "stru_joint", "stru_fixing"])
            else:
                self.assertEqual(c["requires"], ["stru_sbfi"])
            setups = c["setup"] if isinstance(c["setup"], list) else [c["setup"]]
            code = "\n".join(
                ln for rel in [*setups, *c["legs"]]
                for ln in (SUITE_DIR / rel).read_text(encoding="utf-8").splitlines()
                if not ln.lstrip().startswith("--")
            )
            for forbidden in ("=21438/", "=23550/", "/SB3/", "/MDS/", "/SUPPORT/FRAMES/", "/1RS-WF03", "/1RX02-", "/1RB06-"):
                self.assertNotIn(forbidden, code)

        multi_save_map = {c["id"]: c["multi_save_legs"] for c in manifest["cases"] if "multi_save_legs" in c}
        self.assertEqual(
            multi_save_map,
            {"W1-two-saves-one-session": ["portable/cases/window_two_saves_apply.mac"]},
        )

        uda_cases = [c for c in manifest["cases"] if c.get("batch") == "w1-t3-uda"]
        self.assertEqual({c["id"] for c in uda_cases}, {"A10-uda-text", "A10-uda-unset", "A11-same-value"})
        for c in uda_cases:
            self.assertEqual(c["requires"], ["uda_text"])
            self.assertEqual(
                c["setup"],
                [
                    "portable/cases/ident_setup_t3_core.mac",
                    "portable/cases/ident_setup_t3_uda.mac",
                ],
            )
            for rel in c["legs"]:
                text = (SUITE_DIR / rel).read_text(encoding="utf-8")
                self.assertIn("{{UDA_EQUI_NAME}}", text)
                self.assertNotIn(":EQNA", "\n".join(ln for ln in text.splitlines() if not ln.lstrip().startswith("--")))
                self.assertNotIn(":WEIGHT", "\n".join(ln for ln in text.splitlines() if not ln.lstrip().startswith("--")))

        t3_core_setup = (SUITE_DIR / "portable" / "cases" / "ident_setup_t3_core.mac").read_text(encoding="utf-8")
        self.assertIn("POS {{SITE_ORIGIN}}\nBY N 2000", t3_core_setup)
        self.assertIn("{{RUN_PREFIX}}-T3-EQ-CP\nNEW EQUIPMENT {{RUN_PREFIX}}-T3-EQ-NZ", t3_core_setup)
        t3_core_code = "\n".join(ln for ln in t3_core_setup.splitlines() if not ln.lstrip().startswith("--"))
        for forbidden in (":EQNA", ":WEIGHT", "C-OR-1R345-C", "T3-PIPE", "BRAN-R"):
            self.assertNotIn(forbidden, t3_core_code)

    def test_oracle_rules_schema_and_no_blanket_ignore(self) -> None:
        rules_path = SUITE_DIR / "portable" / "oracle-rules.json"
        self.assertTrue(rules_path.is_file(), f"missing {rules_path}")
        data = json.loads(rules_path.read_text(encoding="utf-8"))
        self.assertEqual(data["version"], 1)
        for key in ("empty_equi", "nbox"):
            rule = data["rules"][key]
            self.assertFalse(rule["writes_inst_relate"])
            self.assertFalse(rule["allow_blanket_ignore"])
            self.assertTrue(len(rule["mandatory_checks"]) >= 3)
        self.assertIn("surreal_pe_row", data["rules"]["empty_equi"]["mandatory_checks"])
        self.assertIn("owner_host_inst_relate_booled", data["rules"]["nbox"]["mandatory_checks"])


class TestSurrealIngestParityGuards(unittest.TestCase):
    def test_h4_surreal_injection_and_stale_sesno_value_detection(self) -> None:
        from unittest.mock import patch

        # Reject SurrealQL injection in refno or noun
        with self.assertRaises(ValueError):
            compare_attrs.verify_surreal_ingest_parity(
                "http://127.0.0.1:8469", "1516", "db", "u", "p",
                "1_1; DELETE pe;", "BOX", {}, 10, True,
            )
        with self.assertRaises(ValueError):
            compare_attrs.verify_surreal_ingest_parity(
                "http://127.0.0.1:8469", "1516", "db", "u", "p",
                "24384/10", "BOX; DELETE pe", {}, 10, True,
            )

        # Detect SurrealDB ERR status cleanly without AttributeError
        with patch.object(compare_attrs, "_http_json", return_value=[{"status": "ERR", "result": "parse error"}, {"status": "OK", "result": []}]):
            r_err = compare_attrs.verify_surreal_ingest_parity(
                "http://127.0.0.1:8469", "1516", "db", "u", "p",
                "24384/10", "BOX", {"XLEN": 2000.0}, 50, True,
            )
            self.assertEqual(r_err["verdict"], "fail")

        # Detect stale sesno and stale persisted value
        mock_stale = [
            {"status": "OK", "result": [{"id": "pe:24384_10", "sesno": 49, "deleted": False}]},
            {"status": "OK", "result": [{"id": "BOX:24384_10", "XLEN": 1000.0}]},
        ]
        with patch.object(compare_attrs, "_http_json", return_value=mock_stale):
            r_stale = compare_attrs.verify_surreal_ingest_parity(
                "http://127.0.0.1:8469", "1516", "db", "u", "p",
                "24384/10", "BOX", {"XLEN": 2000.0}, 50, True,
            )
            self.assertEqual(r_stale["verdict"], "fail")
            joined = "\n".join(r_stale["issues"])
            self.assertIn("stale sesno", joined)
            self.assertIn("value mismatch", joined)

        # Pass when sesno and values match
        mock_ok = [
            {"status": "OK", "result": [{"id": "pe:24384_10", "sesno": 50, "deleted": False}]},
            {"status": "OK", "result": [{"id": "BOX:24384_10", "XLEN": 2000.0}]},
        ]
        with patch.object(compare_attrs, "_http_json", return_value=mock_ok):
            r_ok = compare_attrs.verify_surreal_ingest_parity(
                "http://127.0.0.1:8469", "1516", "db", "u", "p",
                "24384/10", "BOX", {"XLEN": 2000.0}, 50, True,
            )
            self.assertEqual(r_ok["verdict"], "pass")


def _make_synth_rvm(groups: list[tuple[str, bytes]]) -> bytes:
    """Build a minimal valid AVEVA RVM binary file from (group_name, prim_payload) pairs."""
    import struct

    def _tag(t: bytes) -> bytes:
        return b"".join(b"\x00\x00\x00" + bytes([c]) for c in t)

    chunks: list[bytes] = []
    pos = 0
    for kind, body in [(b"HEAD", b"\x00" * 8), (b"MODL", b"\x00" * 8)]:
        raw = _tag(kind) + struct.pack(">II", pos + 32, 1) + body
        chunks.append(raw)
        pos += len(raw)

    for name, prim_payload in groups:
        nm_b = name.encode("latin1")
        pad_len = ((len(nm_b) + 3) // 4) * 4
        nm_padded = nm_b.ljust(pad_len, b"\x00")
        nwords = pad_len // 4
        cntb_len = 32 + pad_len
        chunks.append(_tag(b"CNTB") + struct.pack(">IIII", pos + cntb_len, 1, 0, nwords) + nm_padded)
        pos += cntb_len

        prim_body = struct.pack(">I", 1) + prim_payload
        prim_len = 24 + len(prim_body)
        chunks.append(_tag(b"PRIM") + struct.pack(">II", pos + prim_len, 1) + prim_body)
        pos += prim_len

        cnte_len = 24
        chunks.append(_tag(b"CNTE") + struct.pack(">II", pos + cnte_len, 1))
        pos += cnte_len

    chunks.append(_tag(b"END:") + struct.pack(">II", 0, 1))
    return b"".join(chunks)


class TestPR16SemanticAndContractGuards(unittest.TestCase):
    def test_w3_comment_desensitization_and_structural_fixes(self) -> None:
        import re

        cases_dir = SUITE_DIR / "portable" / "cases"
        legacy_pat = re.compile(
            r"ams7999|aps7166|/1RX02|/1RB06|/1RS-|/SB3/|/MDS/|/SUPPORT/FRAMES|"
            r"/GW-HOLE|/Endplates|/ACP1000|/SITE-PIPING|=(?!0/0\b)\d+/\d+",
            re.IGNORECASE,
        )
        for mac in sorted(cases_dir.glob("*.mac")):
            txt = mac.read_text(encoding="utf-8")
            m = legacy_pat.search(txt)
            self.assertIsNone(m, f"{mac.name}: leaked legacy token {m.group(0) if m else ''!r}")

        t5_setup = (cases_dir / "ida_gaps_setup_w3_p1.mac").read_text(encoding="utf-8")
        self.assertEqual(t5_setup.count("YDIR N"), 2, "vertical GENSEC spines need YDIR N")
        self.assertIn("DESP 100 100 20 100 100 20", t5_setup)
        self.assertIn("POSS E 0 N 40 U 1000", t5_setup)

        cmpf_setup = (cases_dir / "ida_gaps_setup_w3_p2.mac").read_text(encoding="utf-8")
        self.assertIn("ORI Y IS N AND Z IS U", cmpf_setup)
        self.assertIn("HEIG 3600", cmpf_setup)

        manifest = json.loads((SUITE_DIR / "portable" / "portable-manifest.json").read_text(encoding="utf-8"))
        by_id = {c["id"]: c for c in manifest["cases"]}
        self.assertIn("stru_pjoi_cut", by_id["D5-pjoi-desp-aps"]["requires"])
        self.assertIn("stru_pjoi_free", by_id["D5-ctl-pjoi-free"]["requires"])
        self.assertIn("stru_joint_cut", by_id["D5-stru-move-cross-frmw"]["requires"])

    def test_verify_portable_run_semantics_catches_zero_diff_and_catalogue_error(self) -> None:
        import tempfile

        manifest_data = {
            "version": 1,
            "cases": [
                {"id": "MOD-1", "expected_net": "modified", "oracle": "rvm_and_attr", "apply": "portable/cases/mod_apply.mac", "restore": "portable/cases/mod_restore.mac"},
                {"id": "NOOP-1", "expected_net": "unchanged", "oracle": "rvm_and_attr", "apply": "portable/cases/noop_apply.mac", "restore": "portable/cases/noop_restore.mac"},
                {"id": "D7-gensec-spine-move", "expected_net": "modified", "oracle": "rvm_and_attr", "apply": "portable/cases/g_apply.mac", "restore": "portable/cases/g_restore.mac"},
            ],
        }
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            manifest_path = root / "manifest.json"
            manifest_path.write_text(json.dumps(manifest_data), encoding="utf-8")

            rvm_base = root / "base.rvm"
            rvm_mod = root / "mod.rvm"
            rvm_base.write_bytes(_make_synth_rvm([("/P/GENSEC-FR1-GE2", b"AAAA"), ("/P/B1", b"BBBB")]))
            rvm_mod.write_bytes(_make_synth_rvm([("/P/GENSEC-FR1-GE2", b"AAAA"), ("/P/B1", b"CCCC")]))

            ok_log = root / "ok.log"
            ok_log.write_text("Cutlength 2000mm\nCutlength 2300mm\n", encoding="utf-8")
            jfre_log = root / "jfre.log"
            jfre_log.write_text("Delposition E 0mm N 0mm U 0mm\nJfree true\nDelposition W 40mm N 0mm U 0mm\n", encoding="utf-8")
            noop_log = root / "noop.log"
            noop_log.write_text("POS E 0 N 0 U 300\n", encoding="utf-8")

            steps_ok = [
                {"index": 1, "phase": "baseline", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm_base), "log": str(ok_log)},
                {"index": 2, "phase": "apply", "kind": "write", "spec": "portable/cases/mod_apply.mac", "log": str(ok_log)},
                {"index": 3, "phase": "apply", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm_mod), "log": str(ok_log)},
                {"index": 4, "phase": "restore", "kind": "write", "spec": "portable/cases/mod_restore.mac", "log": str(ok_log)},
                {"index": 5, "phase": "restore", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm_base), "log": str(ok_log)},
                {"index": 6, "phase": "apply", "kind": "write", "spec": "portable/cases/noop_apply.mac", "log": str(noop_log)},
                {"index": 7, "phase": "apply", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm_base), "log": str(noop_log)},
                {"index": 8, "phase": "restore", "kind": "write", "spec": "portable/cases/noop_restore.mac", "log": str(noop_log)},
                {"index": 9, "phase": "restore", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm_base), "log": str(noop_log)},
                {"index": 10, "phase": "apply", "kind": "write", "spec": "portable/cases/g_apply.mac", "log": str(ok_log)},
                {"index": 11, "phase": "apply", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm_mod), "log": str(ok_log)},
                {"index": 12, "phase": "restore", "kind": "write", "spec": "portable/cases/g_restore.mac", "log": str(ok_log)},
                {"index": 13, "phase": "restore", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm_base), "log": str(ok_log)},
                {"index": 14, "phase": "apply", "kind": "write", "spec": "portable/cases/jf_apply.mac", "log": str(jfre_log)},
                {"index": 15, "phase": "apply", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm_mod), "log": str(jfre_log)},
                {"index": 16, "phase": "restore", "kind": "write", "spec": "portable/cases/jf_restore.mac", "log": str(jfre_log)},
                {"index": 17, "phase": "restore", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm_base), "log": str(jfre_log)},
            ]
            manifest_data["cases"].append(
                {"id": "D5-sjoi-jfre-delp", "expected_net": "modified", "oracle": "rvm_and_attr", "apply": "portable/cases/jf_apply.mac", "restore": "portable/cases/jf_restore.mac"}
            )
            manifest_path.write_text(json.dumps(manifest_data), encoding="utf-8")
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": steps_ok}), encoding="utf-8")
            rep = verify_portable_run_semantics.verify_run_directory(root, manifest_path)
            self.assertEqual(rep["status"], "pass", rep)

            # Inject Catalogue error -> fail
            err_log = root / "01-bad.log"
            err_log.write_text("Catalogue error for component /X OPAR 5 out of range\n", encoding="utf-8")
            rep_err = verify_portable_run_semantics.verify_run_directory(root, manifest_path)
            self.assertEqual(rep_err["status"], "fail")
            err_log.unlink()

            # Zero RVM diff on MOD-1 -> fail
            steps_ok[2]["rvm"] = str(rvm_base)
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": steps_ok}), encoding="utf-8")
            rep_z = verify_portable_run_semantics.verify_run_directory(root, manifest_path)
            self.assertEqual(rep_z["status"], "fail")
            self.assertIn("MOD-1", "\n".join(rep_z["failures"]))

    def test_w3_joint2_manifest_setup_and_constraints(self) -> None:
        manifest_path = SUITE_DIR / "portable" / "portable-manifest.json"
        m = json.loads(manifest_path.read_text(encoding="utf-8"))
        j2_cases = [c for c in m["cases"] if c.get("batch") == "w3-joint2"]
        self.assertEqual(len(j2_cases), 16)
        self.assertEqual(m["summary"].get("batch_w3_joint2"), 16)
        setup_path = SUITE_DIR / "portable" / "cases" / "joint_setup_w3_joint2.mac"
        self.assertTrue(setup_path.is_file())
        setup_text = setup_path.read_text(encoding="utf-8")
        # Vertical GENSEC spines in J2-FX / J2-FE must specify YDIR N
        self.assertIn("NEW SPINE {{RUN_PREFIX}}-J2-FX-GE2-SP1\nYDIR N", setup_text)
        self.assertIn("NEW SPINE {{RUN_PREFIX}}-J2-FE-GE2-SP1\nYDIR N", setup_text)
        # SJOI must not emit OPDI; PJOI uses PJOI placeholders
        self.assertNotIn("SJOI {{RUN_PREFIX}}-J2-SJ-SJ1\nSPRE {{CATA_STRU_JOIN_SPRE}}\nOPDI", setup_text)
        loose_setup_text = (SUITE_DIR / "portable" / "cases" / "joint_setup_w3_joint2_loose.mac").read_text(encoding="utf-8")
        self.assertIn("NEW PJOI {{RUN_PREFIX}}-J2-LJ-FR1-PN4-PJ1\nSPRE {{CATA_STRU_PJOI_LOOSE_SPRE}}", loose_setup_text)
        self.assertIn("DESP 200 200", loose_setup_text)
        become_apply_text = (SUITE_DIR / "portable" / "cases" / "joint_loosejoint_become_apply.mac").read_text(encoding="utf-8")
        self.assertIn("SPRE {{CATA_STRU_PJOI_LOOSE_SPRE}}\nDESP 200 200", become_apply_text)
        become_restore_text = (SUITE_DIR / "portable" / "cases" / "joint_loosejoint_become_restore.mac").read_text(encoding="utf-8")
        self.assertIn("CUTB 0\nDESP 20 10 270 280 0 0", become_restore_text)
        for c in j2_cases:
            expected_setup: object = (
                [
                    "portable/cases/joint_setup_w3_joint2.mac",
                    "portable/cases/joint_setup_w3_joint2_loose.mac",
                ]
                if c["id"] in ("D5-loosejoint-desp", "D5-loosejoint-mixed", "D5-loosejoint-pnod")
                else "portable/cases/joint_setup_w3_joint2.mac"
            )
            self.assertEqual(c.get("setup"), expected_setup)
            self.assertEqual(c.get("export_root"), "{{RUN_PREFIX}}-JNT2")
            for rel in c["legs"]:
                rendered = (SUITE_DIR / rel).read_text(encoding="utf-8").replace("{{RUN_PREFIX}}", "/AIOS-PT-20261205123456")
                for nm in re.findall(r"/AIOS-PT-[A-Za-z0-9_./:-]+", rendered):
                    self.assertLessEqual(len(nm), 50, f"{rel}: {nm}")

    def test_verify_portable_run_semantics_disambiguates_3leg_chain_sharing_apply_leg(self) -> None:
        import tempfile

        manifest_data = {
            "version": 1,
            "cases": [
                {
                    "id": "TWO-LEG",
                    "expected_net": "modified",
                    "oracle": "rvm_and_attr",
                    "apply": "portable/cases/leg_a.mac",
                    "restore": "portable/cases/leg_a_rest.mac",
                    "legs": ["portable/cases/leg_a.mac", "portable/cases/leg_a_rest.mac"],
                },
                {
                    "id": "THREE-LEG",
                    "expected_net": "modified",
                    "oracle": "rvm_and_attr",
                    "apply": "portable/cases/leg_b.mac",
                    "restore": "portable/cases/leg_b_rest.mac",
                    "legs": ["portable/cases/leg_a.mac", "portable/cases/leg_b.mac", "portable/cases/leg_b_rest.mac"],
                },
            ],
        }
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            mp = root / "manifest.json"
            mp.write_text(json.dumps(manifest_data), encoding="utf-8")
            rvm0 = root / "r0.rvm"
            rvm1 = root / "r1.rvm"
            rvm2 = root / "r2.rvm"
            rvm0.write_bytes(_make_synth_rvm([("/P/X", b"0000")]))
            rvm1.write_bytes(_make_synth_rvm([("/P/X", b"1111")]))
            rvm2.write_bytes(_make_synth_rvm([("/P/X", b"2222")]))
            log = root / "ok.log"
            log.write_text("ok\n", encoding="utf-8")
            steps = [
                {"index": 1, "phase": "baseline", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm0), "log": str(log)},
                {"index": 2, "phase": "apply", "kind": "write", "spec": "portable/cases/leg_a.mac", "log": str(log)},
                {"index": 3, "phase": "apply", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm1), "log": str(log)},
                {"index": 4, "phase": "restore", "kind": "write", "spec": "portable/cases/leg_a_rest.mac", "log": str(log)},
                {"index": 5, "phase": "restore", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm0), "log": str(log)},
                {"index": 6, "phase": "apply", "kind": "write", "spec": "portable/cases/leg_a.mac", "log": str(log)},
                {"index": 7, "phase": "apply", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm1), "log": str(log)},
                {"index": 8, "phase": "apply", "kind": "write", "spec": "portable/cases/leg_b.mac", "log": str(log)},
                {"index": 9, "phase": "apply", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm2), "log": str(log)},
                {"index": 10, "phase": "restore", "kind": "write", "spec": "portable/cases/leg_b_rest.mac", "log": str(log)},
                {"index": 11, "phase": "restore", "kind": "export", "element": "/P", "spec": "exportnp:/P", "rvm": str(rvm0), "log": str(log)},
            ]
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": steps}), encoding="utf-8")
            rep = verify_portable_run_semantics.verify_run_directory(root, mp)
            self.assertEqual(rep["status"], "pass", rep)
            self.assertEqual([c["id"] for c in rep["cases"]], ["TWO-LEG", "THREE-LEG"])
            self.assertTrue(all(c["restore_clean"] for c in rep["cases"]))

            # Inject a no-op leg 2 on THREE-LEG -> per-leg vs_prev check must fail
            steps_noop_leg2 = list(steps)
            steps_noop_leg2[8] = dict(steps[8], rvm=str(rvm1))
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": steps_noop_leg2}), encoding="utf-8")
            rep_noop = verify_portable_run_semantics.verify_run_directory(root, mp)
            self.assertEqual(rep_noop["status"], "fail")
            self.assertIn("THREE-LEG: apply leg 2 produced ZERO incremental RVM diff", "\n".join(rep_noop["failures"]))

    def test_w4_dual_db_manifest_and_semantics_verification(self) -> None:
        import tempfile

        manifest = json.loads((SUITE_DIR / "portable" / "portable-manifest.json").read_text(encoding="utf-8"))
        w4_cases = [c for c in manifest["cases"] if c.get("batch") == "w4-dual-db"]
        expected_ids = {
            "F03-cross-db-copy",
            "H03-companion-move",
            "D8-room-panel-xdb",
            "D8-room-rename-xdb",
            "W9-two-db-one-save",
            "C3-compre-hstu-xdb",
            "D11-compre-both-libs",
        }
        self.assertEqual({c["id"] for c in w4_cases}, expected_ids)
        for c in w4_cases:
            self.assertIn("dual_db", c.get("requires") or [])
            roots = c.get("export_root")
            self.assertIsInstance(roots, list)
            self.assertEqual(len(roots), 2)
            for leg in c["legs"]:
                self.assertRegex(leg, r"@(?:primary|secondary|both)$")
                rel_file = leg.split("@", 1)[0]
                text = (SUITE_DIR / rel_file).read_text(encoding="utf-8")
                rendered = text.replace("{{RUN_PREFIX}}", "/AIOS-PT-20261205123456").replace("{{RUN_PREFIX_STEM}}", "AIOS-PT-20261205123456")
                for nm in re.findall(r"/AIOS-PT-[A-Za-z0-9_./:-]+", rendered):
                    self.assertLessEqual(len(nm), 50, f"{rel_file}: {nm}")
                code = "\n".join(ln for ln in text.splitlines() if not ln.lstrip().startswith("--"))
                for forbidden in ("/AIOS-SUITE-", "=16190/", "/PS-01-", "/300-A-42", "/A3B/"):
                    self.assertNotIn(forbidden, code)

        # Synthetic dual-DB verification: multi-root export aggregation + C3/D11 session & RVM semantics
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            synth_manifest = {
                "version": 1,
                "cases": [
                    {
                        "id": "C3-compre-hstu-xdb",
                        "expected_net": "modified",
                        "oracle": "rvm_and_attr",
                        "export_root": ["/S1", "/S2"],
                        "apply": "portable/cases/support_compre_hstu_xdb_apply.mac@primary",
                        "restore": "portable/cases/support_compre_hstu_xdb_restore.mac@primary",
                        "legs": [
                            "portable/cases/support_compre_hstu_xdb_apply.mac@primary",
                            "portable/cases/support_compre_hstu_xdb_restore.mac@primary",
                        ],
                    },
                    {
                        "id": "D11-compre-both-libs",
                        "expected_net": "modified",
                        "oracle": "rvm_and_attr",
                        "export_root": ["/S1", "/S2"],
                        "apply": "portable/cases/support_compre_both_libs_apply.mac@both",
                        "restore": "portable/cases/support_compre_both_libs_restore.mac@both",
                        "legs": [
                            "portable/cases/support_compre_both_libs_apply.mac@both",
                            "portable/cases/support_compre_both_libs_restore.mac@both",
                        ],
                    },
                ],
            }
            mp = root / "manifest.json"
            mp.write_text(json.dumps(synth_manifest), encoding="utf-8")
            r_p0, r_s0 = root / "p0.rvm", root / "s0.rvm"
            r_p1, r_s1 = root / "p1.rvm", root / "s1.rvm"
            r_p0.write_bytes(_make_synth_rvm([("/W4-SP-B1", b"pipe300")]))
            r_p1.write_bytes(_make_synth_rvm([("/W4-SP-B1", b"pipe250")]))
            r_s0.write_bytes(_make_synth_rvm([("/W4-SP-S1-A1", b"supp300")]))
            r_s1.write_bytes(_make_synth_rvm([("/W4-SP-S1-A1", b"supp250")]))
            c3_log = root / "c3_ok.log"
            c3_log.write_text("CompReference /AIOS-PT-TEST-W4-SP-B1\n", encoding="utf-8")
            ok_log = root / "ok.log"
            ok_log.write_text("ok\n", encoding="utf-8")

            steps_ok = [
                {"index": 1, "phase": "baseline", "kind": "export", "element": "/S1", "spec": "exportnp:/S1", "rvm": str(r_p0), "log": str(ok_log)},
                {"index": 2, "phase": "baseline", "kind": "export", "element": "/S2", "spec": "exportnp:/S2", "rvm": str(r_s0), "log": str(ok_log)},
                {"index": 3, "phase": "apply", "kind": "write", "dbs": ["6991"], "sesno_before": {"6991": 10, "6992": 10}, "sesno_after": {"6991": 12, "6992": 10}, "spec": "portable/cases/support_compre_hstu_xdb_apply.mac@primary", "log": str(c3_log)},
                {"index": 4, "phase": "apply", "kind": "export", "element": "/S1", "spec": "exportnp:/S1", "rvm": str(r_p1), "log": str(ok_log)},
                {"index": 5, "phase": "apply", "kind": "export", "element": "/S2", "spec": "exportnp:/S2", "rvm": str(r_s1), "log": str(ok_log)},
                {"index": 6, "phase": "restore", "kind": "write", "dbs": ["6991"], "sesno_before": {"6991": 12, "6992": 10}, "sesno_after": {"6991": 14, "6992": 10}, "spec": "portable/cases/support_compre_hstu_xdb_restore.mac@primary", "log": str(ok_log)},
                {"index": 7, "phase": "restore", "kind": "export", "element": "/S1", "spec": "exportnp:/S1", "rvm": str(r_p0), "log": str(ok_log)},
                {"index": 8, "phase": "restore", "kind": "export", "element": "/S2", "spec": "exportnp:/S2", "rvm": str(r_s0), "log": str(ok_log)},
                {"index": 9, "phase": "apply", "kind": "write", "dbs": ["6991", "6992"], "sesno_before": {"6991": 14, "6992": 10}, "sesno_after": {"6991": 15, "6992": 12}, "spec": "portable/cases/support_compre_both_libs_apply.mac@both", "log": str(ok_log)},
                {"index": 10, "phase": "apply", "kind": "export", "element": "/S1", "spec": "exportnp:/S1", "rvm": str(r_p1), "log": str(ok_log)},
                {"index": 11, "phase": "apply", "kind": "export", "element": "/S2", "spec": "exportnp:/S2", "rvm": str(r_s0), "log": str(ok_log)},
                {"index": 12, "phase": "restore", "kind": "write", "dbs": ["6991", "6992"], "sesno_before": {"6991": 15, "6992": 12}, "sesno_after": {"6991": 16, "6992": 14}, "spec": "portable/cases/support_compre_both_libs_restore.mac@both", "log": str(ok_log)},
                {"index": 13, "phase": "restore", "kind": "export", "element": "/S1", "spec": "exportnp:/S1", "rvm": str(r_p0), "log": str(ok_log)},
                {"index": 14, "phase": "restore", "kind": "export", "element": "/S2", "spec": "exportnp:/S2", "rvm": str(r_s0), "log": str(ok_log)},
            ]
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": steps_ok}), encoding="utf-8")
            rep_ok = verify_portable_run_semantics.verify_run_directory(root, mp)
            self.assertEqual(rep_ok["status"], "pass", rep_ok)
            self.assertEqual(rep_ok["cases_verified"], 2)
            self.assertTrue(all(c["restore_clean"] for c in rep_ok["cases"]))

            steps_sec_moved = [dict(s) for s in steps_ok]
            steps_sec_moved[2] = dict(steps_ok[2], sesno_after={"6991": 12, "6992": 11})
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": steps_sec_moved}), encoding="utf-8")
            rep_sec = verify_portable_run_semantics.verify_run_directory(root, mp)
            self.assertEqual(rep_sec["status"], "fail")
            self.assertIn("must NOT advance sessions", "\n".join(rep_sec["failures"]))

            steps_no_pipe_mut = [dict(s) for s in steps_ok]
            steps_no_pipe_mut[3] = dict(steps_ok[3], rvm=str(r_p0))
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": steps_no_pipe_mut}), encoding="utf-8")
            rep_no_pipe = verify_portable_run_semantics.verify_run_directory(root, mp)
            self.assertEqual(rep_no_pipe["status"], "fail")
            self.assertIn("W4-SP-B1 to mutate in RVM", "\n".join(rep_no_pipe["failures"]))

            steps_d11_unadvanced = [dict(s) for s in steps_ok]
            steps_d11_unadvanced[8] = dict(steps_ok[8], sesno_after={"6991": 15, "6992": 10})
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": steps_d11_unadvanced}), encoding="utf-8")
            rep_d11 = verify_portable_run_semantics.verify_run_directory(root, mp)
            self.assertEqual(rep_d11["status"], "fail")
            self.assertIn("dual-DB write must advance both DBs", "\n".join(rep_d11["failures"]))


class TestWaveCHardeningAndBackend(unittest.TestCase):
    def test_compare_attrs_checks_udas_on_whitelisted_nouns_and_common_rules(self) -> None:
        wl = json.loads((SUITE_DIR / "attr-whitelist.json").read_text(encoding="utf-8"))
        e3d = {
            "elements": {
                "8000/1": {
                    "exists": True,
                    "noun": "BOX",
                    "attrs": {":MYUDA": "alpha", "NAME": "/B1"},
                },
                "8000/2": {
                    "exists": True,
                    "noun": "GENSEC",
                    "attrs": {"POS": "E 100.0mm N 0mm U 0mm"},
                },
            }
        }
        be = {
            "elements": {
                "8000/1": {
                    "exists": True,
                    "noun": "BOX",
                    "attrs": {":MYUDA": "beta", "NAME": "/B1"},
                },
                "8000/2": {
                    "exists": True,
                    "noun": "GENSEC",
                    "attrs": {"POS": [100.3, 0.0, 0.0]},
                },
            }
        }
        res = compare_attrs.compare_attribute_snapshots(e3d, be, wl)
        self.assertEqual(res["verdict"], "fail")
        self.assertEqual(res["checked_uda_fields"], 1)
        fields = [m["field"] for m in res["mismatches"]]
        self.assertEqual(fields, [":MYUDA"])

    def test_verify_surreal_ingest_parity_checks_name_owner_type(self) -> None:
        from unittest import mock

        wl = json.loads((SUITE_DIR / "attr-whitelist.json").read_text(encoding="utf-8"))
        fake_resp = [
            {"status": "OK", "result": [{"id": "pe:8000_1", "sesno": 10, "deleted": False, "name": "/WRONG", "owner": "pe:8000_99", "noun": "BOX"}]},
            {"status": "OK", "result": [{"id": "BOX:8000_1", "XLEN": 200.0}]},
        ]
        with mock.patch.object(compare_attrs, "_http_json", return_value=fake_resp):
            res = compare_attrs.verify_surreal_ingest_parity(
                "http://127.0.0.1:8000", "ns", "db", "u", "p",
                "8000/1", "BOX",
                {"NAME": "/OK", "OWNER": "8000/2", "TYPE": "BOX", "XLEN": 200.0},
                expected_sesno=10,
                expected_exists=True,
                whitelist=wl,
            )
        self.assertEqual(res["verdict"], "fail")
        joined = "\n".join(res["issues"])
        self.assertIn(".NAME mismatch", joined)
        self.assertIn(".OWNER mismatch", joined)

    def test_semantic_verifier_rejects_zero_cases_missing_rvm_and_noop_attr_only(self) -> None:
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            ok_log = root / "ok.log"
            ok_log.write_text("ok\n", encoding="utf-8")
            manifest = {
                "version": 1,
                "cases": [
                    {
                        "id": "A-GEO",
                        "expected_net": "modified",
                        "oracle": "rvm_and_attr",
                        "legs": ["portable/cases/a_geo_apply.mac"],
                    },
                    {
                        "id": "B-ATTR",
                        "expected_net": "modified",
                        "oracle": "attr_only",
                        "legs": ["portable/cases/b_attr_apply.mac"],
                    },
                ],
            }
            mp = root / "manifest.json"
            mp.write_text(json.dumps(manifest), encoding="utf-8")

            # 0 cases matched -> fail unless allow_zero_cases=True
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": [{"index": 1, "phase": "init", "kind": "write", "spec": "portable/init.mac", "log": str(ok_log)}]}), encoding="utf-8")
            rep0 = verify_portable_run_semantics.verify_run_directory(root, mp)
            self.assertEqual(rep0["status"], "fail")
            self.assertIn("0 cases verified", "\n".join(rep0["failures"]))
            rep0_allow = verify_portable_run_semantics.verify_run_directory(root, mp, allow_zero_cases=True)
            self.assertEqual(rep0_allow["status"], "pass")

            # Missing RVM for rvm_and_attr + no sesno advance for attr_only
            steps_bad = [
                {"index": 1, "phase": "apply", "kind": "write", "spec": "portable/cases/a_geo_apply.mac", "log": str(ok_log), "sesno_before": {"8000": 1}, "sesno_after": {"8000": 2}},
                {"index": 2, "phase": "apply", "kind": "write", "spec": "portable/cases/b_attr_apply.mac", "log": str(ok_log), "sesno_before": {"8000": 2}, "sesno_after": {"8000": 2}},
            ]
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": steps_bad}), encoding="utf-8")
            rep_bad = verify_portable_run_semantics.verify_run_directory(root, mp)
            self.assertEqual(rep_bad["status"], "fail")
            joined = "\n".join(rep_bad["failures"])
            self.assertIn("requires RVM exports", joined)
            self.assertIn("attr_only apply step leg 1 produced ZERO session advance", joined)

    def test_portable_manifest_classifies_d8_room_cases_as_rvm_attr_room(self) -> None:
        manifest = json.loads((SUITE_DIR / "portable" / "portable-manifest.json").read_text(encoding="utf-8"))
        by_id = {c["id"]: c for c in manifest["cases"]}
        self.assertEqual(by_id["D8-room-panel-xdb"]["oracle"], "rvm_attr_room")
        self.assertEqual(by_id["D8-room-rename-xdb"]["oracle"], "rvm_attr_room")

    def test_verify_portable_backend_happy_planner_bug_room_and_timeout(self) -> None:
        import os
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            mp = root / "manifest.json"
            mp.write_text(json.dumps({
                "version": 1,
                "cases": [
                    {
                        "id": "G01-room-member",
                        "oracle": "rvm_attr_room",
                        "expected_net": "modified",
                        "legs": ["portable/cases/g01_apply.mac"],
                    }
                ],
            }), encoding="utf-8")
            rvm_file = root / "g01.rvm"
            snap_file = root / "g01.snapshot.json"
            rvm_file.write_bytes(b"RVM")
            snap_file.write_text("{}", encoding="utf-8")
            steps = [
                {
                    "index": 1,
                    "phase": "apply",
                    "kind": "write",
                    "spec": "portable/cases/g01_apply.mac@8000",
                    "dbs": ["8000"],
                    "sesno_before": {"8000": 10},
                    "sesno_after": {"8000": 12},
                    "refs": {"/E1-BOX": "8000/2"},
                },
                {
                    "index": 2,
                    "phase": "apply",
                    "kind": "export",
                    "element": "/ROOT",
                    "rvm": str(rvm_file),
                    "snapshot": {"file": str(snap_file)},
                },
            ]
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "project": "TestP", "mdb": "/ALL", "steps": steps}), encoding="utf-8")

            health_polls = {"n": 0}
            def fake_http(url: str, method: str = "GET", **_kwargs: object) -> object:
                if "/api/v1/dbnums" in url:
                    return {"data_face": "ingest", "dbnums": [{"dbnum": 8000, "applied_sesno": 12, "model_sesno": 12, "file_latest_sesno": 12}]}
                if url.endswith("/api/v1/tasks?limit=160"):
                    # Two tasks: SAVEWORK [11, 11] + QUIT [12, 12] (with changes_total omitted on t-12!)
                    return {"tasks": [
                        {"task_id": "t-11", "kind": "data_batch", "state": "succeeded", "dbnum": 8000, "start_sesno": 11, "end_sesno": 11, "changes_total": 1, "result": {"units": [{"root_refno": "8000/1"}]}},
                        {"task_id": "t-12", "kind": "data_batch", "state": "succeeded", "dbnum": 8000, "start_sesno": 12, "end_sesno": 12, "result": {"units": []}},
                    ]}
                if "/api/v1/tasks/t-11/changes" in url:
                    return {"items": [{"refno": "8000/2", "op": "modified", "disposition": "rolled_up", "root_refno": "8000/1"}], "next_cursor": None}
                if "/api/v1/tasks/t-12/changes" in url:
                    raise AssertionError("t-12 has changes_total=None and must NOT query /changes (would 404)")
                if url.endswith("/api/v1/health"):
                    health_polls["n"] += 1
                    state = "running" if health_polls["n"] == 2 else "succeeded"
                    return {"room_build": {"reinit": {"trigger": "rooms_rebuild", "state": state, "stamp": health_polls["n"]}}}
                if url.endswith("/api/v1/rooms/rebuild"):
                    return {"status": "accepted"}
                raise AssertionError(url)

            def fake_attr(_url: str, dbn: int, ref: str, ses: int) -> dict[str, object]:
                return {"exists": True, "noun": "BOX", "refno": ref, "sesno": ses, "attrs": {"POS": [1, 2, 3]}, "value_types": {}, "persisted_attrs": {}, "persisted_udas": {}}

            room_calls = {"n": 0}
            def fake_surreal_sql(*_args: object) -> list[dict[str, object]]:
                room_calls["n"] += 1
                return [{"status": "OK", "result": [{"panel": "pe:8000_9", "member": "pe:8000_2", "room_num": "R1"}]}]

            old_u, old_p = os.environ.get("SURREAL_USER"), os.environ.get("SURREAL_PASS")
            os.environ["SURREAL_USER"] = "root"
            os.environ["SURREAL_PASS"] = "secretpw123"
            try:
                ok_rep = verify_portable_backend.verify_backend_run(
                    root, mp, "http://user:pw@127.0.0.1:9999",
                    surreal_url="http://admin:secretpw123@127.0.0.1:8000", surreal_ns="ns", surreal_db="db",
                    rvm_verify_exe="C:/fake/rvm_verify.exe",
                    http_fn=fake_http,
                    attr_fn=fake_attr,
                    surreal_ingest_fn=lambda *a, **kw: {"verdict": "pass", "issues": []},
                    surreal_sql_fn=fake_surreal_sql,
                    rvm_fn=lambda **_kw: {"exit_code": 0, "report": {"verdict": "pass"}},
                    sleep_fn=lambda _s: None,
                )
                self.assertEqual(ok_rep["status"], "pass", ok_rep)
                self.assertEqual(room_calls["n"], 2)
                self.assertGreaterEqual(health_polls["n"], 3)
                self.assertNotIn("secretpw123", json.dumps(ok_rep))
                self.assertNotIn(":pw@", ok_rep["backend_url"])

                # Room case without SurrealDB must fail closed (no silent skip)
                os.environ.pop("SURREAL_USER", None)
                os.environ.pop("SURREAL_PASS", None)
                no_surr = verify_portable_backend.verify_backend_run(
                    root, mp, "http://127.0.0.1:9999",
                    http_fn=fake_http,
                    attr_fn=fake_attr,
                    sleep_fn=lambda _s: None,
                )
                self.assertEqual(no_surr["status"], "fail")
                self.assertIn("requires SurrealDB", "\n".join(no_surr["failures"]))
                os.environ["SURREAL_USER"] = "root"
                os.environ["SURREAL_PASS"] = "secretpw123"

                # Async rooms/rebuild failed state fails immediately
                health_polls["n"] = 0
                def failed_rebuild_http(url: str, method: str = "GET", **kw: object) -> object:
                    if url.endswith("/api/v1/health"):
                        health_polls["n"] += 1
                        return {"room_build": {"reinit": {"state": "failed" if health_polls["n"] > 1 else "succeeded", "error": "boom"}}}
                    return fake_http(url, method=method, **kw)
                bad_rebuild = verify_portable_backend.verify_backend_run(
                    root, mp, "http://127.0.0.1:9999",
                    surreal_url="http://127.0.0.1:8000", surreal_ns="ns", surreal_db="db",
                    http_fn=failed_rebuild_http,
                    attr_fn=fake_attr,
                    surreal_ingest_fn=lambda *a, **kw: {"verdict": "pass", "issues": []},
                    surreal_sql_fn=fake_surreal_sql,
                    sleep_fn=lambda _s: None,
                )
                self.assertEqual(bad_rebuild["status"], "fail")
                self.assertIn("rooms rebuild failed", "\n".join(bad_rebuild["failures"]))

                # Planner bug + Basic token / secret redaction (plus no_model on geometric case must NOT exempt planner_bug)
                def missing_unit_http(url: str, method: str = "GET", **kw: object) -> object:
                    if url.endswith("/api/v1/tasks?limit=160"):
                        return {"tasks": [{"task_id": "t-11", "kind": "data_batch", "state": "succeeded", "dbnum": 8000, "start_sesno": 11, "end_sesno": 11, "changes_total": 1, "result": {"units": []}}]}
                    if "/api/v1/tasks/t-11/changes" in url:
                        return {"items": [{"refno": "8000/2", "op": "modified", "disposition": "no_model", "root_refno": None}], "next_cursor": None}
                    return fake_http(url, method=method, **kw)
                health_polls["n"] = 0
                bad_plan = verify_portable_backend.verify_backend_run(
                    root, mp, "http://127.0.0.1:9999",
                    surreal_url="http://127.0.0.1:8000", surreal_ns="ns", surreal_db="db",
                    http_fn=missing_unit_http,
                    attr_fn=fake_attr,
                    surreal_ingest_fn=lambda *a, **kw: {"verdict": "fail", "issues": ["Authorization: Basic cm9vdDpzZWNyZXQ= rejected secretpw123"]},
                    surreal_sql_fn=fake_surreal_sql,
                    sleep_fn=lambda _s: None,
                )
                self.assertEqual(bad_plan["status"], "fail")
                joined = "\n".join(bad_plan["failures"])
                self.assertIn("planner_bug", joined)
                self.assertIn("geometric write marked refno(s) as no_model", joined)
                self.assertNotIn("secretpw123", joined)
                self.assertNotIn("cm9vdDpzZWNyZXQ=", joined)
                self.assertIn("Basic <REDACTED>", joined)

                # read_through fast-fail + timeout on dbnums
                rt_rep = verify_portable_backend.verify_backend_run(
                    root, mp, "http://127.0.0.1:9999",
                    http_fn=lambda url, **kw: {"data_face": "read_through", "dbnums": []},
                    sleep_fn=lambda _s: None,
                )
                self.assertEqual(rt_rep["status"], "fail")
                self.assertIn("read_through", "\n".join(rt_rep["failures"]))

                stale_http = lambda url, **kw: {"data_face": "ingest", "dbnums": [{"dbnum": 8000, "applied_sesno": 10, "model_sesno": 10, "file_latest_sesno": 10}]}
                timed_out = verify_portable_backend.verify_backend_run(
                    root, mp, "http://127.0.0.1:9999",
                    timeout_sec=0.05,
                    http_fn=stale_http,
                    sleep_fn=lambda _s: None,
                )
                self.assertEqual(timed_out["status"], "fail")
                self.assertIn("did not sync", "\n".join(timed_out["failures"]))
            finally:
                for k, prev in (("SURREAL_USER", old_u), ("SURREAL_PASS", old_p)):
                    if prev is None:
                        os.environ.pop(k, None)
                    else:
                        os.environ[k] = prev

    def test_wave_c_v2_dual_db_deleted_sesno_uda_and_multileg_contracts(self) -> None:
        import os
        import tempfile
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            mp = root / "manifest.json"
            mp.write_text(json.dumps({
                "version": 1,
                "cases": [
                    {
                        "id": "C3-compre-hstu-xdb",
                        "oracle": "attr_only",
                        "expected_net": "modified",
                        "legs": ["portable/cases/c3_apply.mac"],
                    },
                    {
                        "id": "A01-delete-box",
                        "oracle": "attr_only",
                        "expected_net": "deleted",
                        "legs": ["portable/cases/a01_del.mac", "portable/cases/a01_rest.mac"],
                        "restore": "portable/cases/a01_rest.mac",
                    },
                    {
                        "id": "A10-uda-zone-reset",
                        "oracle": "attr_only",
                        "expected_net": "modified",
                        "legs": [
                            "portable/cases/a10_leg1.mac",
                            "portable/cases/a10_leg2.mac",
                            "portable/cases/a10_leg3.mac",
                            "portable/cases/a10_rest.mac",
                        ],
                        "restore": "portable/cases/a10_rest.mac",
                    },
                ],
            }), encoding="utf-8")

            ok_log = root / "ok.log"
            ok_log.write_text("ok\n", encoding="utf-8")

            # 1. Verify multi-leg semantics catches zero sesno on middle leg 2 of A10-uda-zone-reset
            a10_steps = [
                {"index": 1, "phase": "apply", "kind": "write", "spec": "portable/cases/a10_leg1.mac", "log": str(ok_log), "sesno_before": {"8000": 1}, "sesno_after": {"8000": 2}},
                {"index": 2, "phase": "apply", "kind": "write", "spec": "portable/cases/a10_leg2.mac", "log": str(ok_log), "sesno_before": {"8000": 2}, "sesno_after": {"8000": 2}},
                {"index": 3, "phase": "apply", "kind": "write", "spec": "portable/cases/a10_leg3.mac", "log": str(ok_log), "sesno_before": {"8000": 2}, "sesno_after": {"8000": 3}},
                {"index": 4, "phase": "restore", "kind": "write", "spec": "portable/cases/a10_rest.mac", "log": str(ok_log), "sesno_before": {"8000": 3}, "sesno_after": {"8000": 4}},
            ]
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": a10_steps}), encoding="utf-8")
            sem_a10 = verify_portable_run_semantics.verify_run_directory(root, mp)
            self.assertEqual(sem_a10["status"], "fail")
            self.assertIn("leg 2 produced ZERO session advance", "\n".join(sem_a10["failures"]))

            # 2. Dual-DB single-write C3 (untouched DB2=7997 stays 20==20) + deleted parent+child + pe.sesno=N+1 vs QUIT N+2
            dual_steps = [
                {
                    "index": 1,
                    "phase": "apply",
                    "kind": "write",
                    "spec": "portable/cases/c3_apply.mac@8000",
                    "dbs": ["8000"],
                    "sesno_before": {"8000": 10, "7997": 20},
                    "sesno_after": {"8000": 12, "7997": 20},
                    "refs": {"/C3-SUP": "8000/3", "/REF-7997": "7997/5"},
                },
                {
                    "index": 2,
                    "phase": "apply",
                    "kind": "write",
                    "spec": "portable/cases/a01_del.mac@8000",
                    "dbs": ["8000"],
                    "sesno_before": {"8000": 12},
                    "sesno_after": {"8000": 14},
                    "refs": {"/EQ-A": "8000/10", "/BOX-A1": "8000/11"},
                },
                {
                    "index": 3,
                    "phase": "restore",
                    "kind": "write",
                    "spec": "portable/cases/a01_rest.mac@8000",
                    "dbs": ["8000"],
                    "sesno_before": {"8000": 14},
                    "sesno_after": {"8000": 16},
                    "refs": {"/EQ-A": "8000/10", "/BOX-A1": "8000/11"},
                },
            ]
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": dual_steps}), encoding="utf-8")

            def dual_http(url: str, **_kw: object) -> object:
                if "/api/v1/dbnums" in url:
                    return {"dbnums": [
                        {"dbnum": 8000, "applied_sesno": 16, "model_sesno": 16, "file_latest_sesno": 16},
                        {"dbnum": 7997, "applied_sesno": 20, "model_sesno": 20, "file_latest_sesno": 20},
                    ]}
                if "/api/v1/tasks?limit=160" in url:
                    return {"tasks": [
                        {"task_id": "t11", "kind": "data_batch", "state": "succeeded", "dbnum": 8000, "start_sesno": 11, "end_sesno": 11, "changes_total": 1, "result": {"units": [{"root_refno": "8000/3"}]}},
                        {"task_id": "t13", "kind": "data_batch", "state": "succeeded", "dbnum": 8000, "start_sesno": 13, "end_sesno": 13, "changes_total": 2, "result": {"units": [{"root_refno": "8000/10"}]}},
                        {"task_id": "t15", "kind": "data_batch", "state": "succeeded", "dbnum": 8000, "start_sesno": 15, "end_sesno": 15, "changes_total": 2, "result": {"units": [{"root_refno": "8000/10"}]}},
                    ]}
                if "/tasks/t11/changes" in url:
                    return {"items": [{"refno": "8000/3", "op": "modified", "disposition": "rolled_up", "root_refno": "8000/3"}], "next_cursor": None}
                if "/tasks/t13/changes" in url:
                    return {"items": [
                        {"refno": "8000/10", "op": "modified", "disposition": "rolled_up", "root_refno": "8000/10"},
                        {"refno": "8000/11", "op": "deleted", "disposition": "rolled_up", "root_refno": "8000/10"},
                    ], "next_cursor": None}
                if "/tasks/t15/changes" in url:
                    return {"items": [
                        {"refno": "8000/10", "op": "modified", "disposition": "rolled_up", "root_refno": "8000/10"},
                        {"refno": "8000/11", "op": "added", "disposition": "rolled_up", "root_refno": "8000/10"},
                    ], "next_cursor": None}
                raise AssertionError(url)

            def dual_attr(_url: str, dbn: int, ref: str, ses: int) -> dict[str, object]:
                if ref == "8000/11" and ses == 14:
                    # Realistic GET /element/attributes-at response for deleted element: noun is None
                    return {"exists": False, "noun": None, "refno": ref, "sesno": ses, "attrs": {}, "value_types": {}, "persisted_attrs": {}, "persisted_udas": {}}
                return {"exists": True, "noun": "SUPPO" if ref == "8000/3" else "BOX", "refno": ref, "sesno": ses, "attrs": {"POS": [1, 2, 3]}, "value_types": {}, "persisted_attrs": {}, "persisted_udas": {}}

            # Track min_sesno/max_sesno passed to surreal_ingest_fn (must accept SAVEWORK N+1 even when sesno_after is QUIT N+2)
            seen_bounds: list[tuple[str, int | None, int | None, bool]] = []
            def track_ingest(_u, _n, _d, _usr, _pw, refno, _noun, _persisted, ses_target, expected_exists, _wl, **kw) -> dict[str, object]:
                seen_bounds.append((refno, kw.get("min_sesno"), kw.get("max_sesno"), expected_exists))
                return {"verdict": "pass", "issues": []}

            old_u, old_p = os.environ.get("SURREAL_USER"), os.environ.get("SURREAL_PASS")
            os.environ["SURREAL_USER"] = "root"
            os.environ["SURREAL_PASS"] = "pw"
            try:
                rep_dual = verify_portable_backend.verify_backend_run(
                    root, mp, "http://127.0.0.1:9999",
                    surreal_url="http://127.0.0.1:8000", surreal_ns="ns", surreal_db="db",
                    http_fn=dual_http,
                    attr_fn=dual_attr,
                    surreal_ingest_fn=track_ingest,
                    sleep_fn=lambda _s: None,
                )
            finally:
                for k, prev in (("SURREAL_USER", old_u), ("SURREAL_PASS", old_p)):
                    if prev is None:
                        os.environ.pop(k, None)
                    else:
                        os.environ[k] = prev
            self.assertEqual(rep_dual["status"], "pass", rep_dual)
            # C3 mutated ref 8000/3 -> bounds [11, 12]; read-only context 7997/5 -> [1, 20]; deleted 8000/11@14 -> expected_exists=False
            self.assertIn(("8000/3", 11, 12, True), seen_bounds)
            self.assertIn(("7997/5", 1, 20, True), seen_bounds)
            self.assertIn(("8000/11", 13, 14, False), seen_bounds)
            self.assertIn(("8000/11", 15, 16, True), seen_bounds)

            # 3. Empty refs fail closed on write step
            empty_refs_steps = [dict(dual_steps[0], refs={})]
            (root / "result.json").write_text(json.dumps({"verdict": "pass", "steps": empty_refs_steps}), encoding="utf-8")
            rep_empty = verify_portable_backend.verify_backend_run(
                root, mp, "http://127.0.0.1:9999",
                http_fn=dual_http,
                sleep_fn=lambda _s: None,
            )
            self.assertEqual(rep_empty["status"], "fail")
            self.assertIn("0 logged Q REF", "\n".join(rep_empty["failures"]))

            # 4. fetch_backend_attributes_at restores ':' when is_uda=True and separates origin='uda-stored',
            # and verify_surreal_ingest_parity checks ATT_UDA:{id} + value_type dispatch + pe.sesno=[N+1, N+2]
            wl = json.loads((SUITE_DIR / "attr-whitelist.json").read_text(encoding="utf-8"))
            with mock.patch.object(compare_attrs, "_http_json", return_value={
                "exists": True,
                "noun": "GENSEC",
                "attributes": [
                    {"name": "MYUDA", "is_uda": True, "origin": "uda-stored", "value_type": "text", "value": "uval"},
                    {"name": "ISPE", "is_uda": False, "origin": "stored", "value_type": "ref", "value": "8000/99"},
                    {"name": "DIAM", "is_uda": False, "origin": "stored", "value_type": "real", "value": 50.0},
                ],
            }):
                fetched = compare_attrs.fetch_backend_attributes_at("http://127.0.0.1:9999", 8000, "8000/1", 12)
            self.assertIn(":MYUDA", fetched["attrs"])
            self.assertEqual(fetched["persisted_udas"], {":MYUDA": "uval"})
            self.assertEqual(fetched["value_types"].get("ISPE"), "ref")

            # Verify N+1 passes with [11, 12] and ATT_UDA missing fails
            surreal_resp_ok = [
                {"status": "OK", "result": [{"id": "pe:8000_1", "sesno": 11, "deleted": False}]},
                {"status": "OK", "result": [{"id": "GENSEC:8000_1", "ISPE": "pe:8000_99", "DIAM": 50.002}]},
                {"status": "OK", "result": [{"id": "ATT_UDA:8000_1", "udas": [{"u": "UDA:1/1", "v": "uval"}]}]},
            ]
            with mock.patch.object(compare_attrs, "_http_json", return_value=surreal_resp_ok):
                s_ok = compare_attrs.verify_surreal_ingest_parity(
                    "http://127.0.0.1:8000", "ns", "db", "u", "p",
                    "8000/1", "GENSEC",
                    fetched["persisted_attrs"],
                    12, True, wl,
                    expected_value_types=fetched["value_types"],
                    expected_udas=fetched["persisted_udas"],
                    min_sesno=11, max_sesno=12,
                )
            self.assertEqual(s_ok["verdict"], "pass", s_ok)

            surreal_resp_bad_uda = [
                surreal_resp_ok[0],
                surreal_resp_ok[1],
                {"status": "OK", "result": []},
            ]
            with mock.patch.object(compare_attrs, "_http_json", return_value=surreal_resp_bad_uda):
                s_bad = compare_attrs.verify_surreal_ingest_parity(
                    "http://127.0.0.1:8000", "ns", "db", "u", "p",
                    "8000/1", "GENSEC",
                    fetched["persisted_attrs"],
                    12, True, wl,
                    expected_value_types=fetched["value_types"],
                    expected_udas=fetched["persisted_udas"],
                    min_sesno=11, max_sesno=12,
                )
            self.assertEqual(s_bad["verdict"], "fail")
            self.assertIn("ATT_UDA:8000_1", "\n".join(s_bad["issues"]))

            # 5. Deleted element (noun="") triggers single-statement pe:{id}.deleted check, and ref UDA 'pe:w0_w1' matches 'w0/w1'
            with mock.patch.object(compare_attrs, "_http_json", return_value=[{"status": "OK", "result": [{"id": "pe:8000_11", "deleted": False}]}]):
                s_del_fail = compare_attrs.verify_surreal_ingest_parity(
                    "http://127.0.0.1:8000", "ns", "db", "u", "p",
                    "8000/11", "", {}, 14, False, wl,
                )
            self.assertEqual(s_del_fail["verdict"], "fail")
            self.assertIn("still active in SurrealDB after delete", "\n".join(s_del_fail["issues"]))

            surreal_resp_ref_uda = [
                surreal_resp_ok[0],
                surreal_resp_ok[1],
                {"status": "OK", "result": [{"id": "ATT_UDA:8000_1", "udas": [{"u": "UDA:1/1", "v": "pe:8000_99"}]}]},
            ]
            with mock.patch.object(compare_attrs, "_http_json", return_value=surreal_resp_ref_uda):
                s_ref_uda = compare_attrs.verify_surreal_ingest_parity(
                    "http://127.0.0.1:8000", "ns", "db", "u", "p",
                    "8000/1", "GENSEC",
                    fetched["persisted_attrs"],
                    12, True, wl,
                    expected_value_types=fetched["value_types"],
                    expected_udas={":MYREFUDA": "8000/99"},
                    min_sesno=11, max_sesno=12,
                )
            self.assertEqual(s_ref_uda["verdict"], "pass", s_ref_uda)


if __name__ == "__main__":
    unittest.main()
