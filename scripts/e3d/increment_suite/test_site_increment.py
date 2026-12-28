"""Synthetic counterexamples for matching SITE receipts to immutable model results."""
from copy import deepcopy
import hashlib
import json
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
import struct
import tempfile
import unittest

from site_evidence import length, position, tree, verify_rvm
from site_increment import (business_session, check_interleaved, check_scope, find_report,
                            index_digest, require_login_gap, same_instance,
                            sealed, service_state, validate_batch, verify_batch_edges)
from site_inventory import Rejected
from test_site_console import B, CLONE, E, X, Y, Z, box, scene


def evidence(op="move"):
    before, after = scene(), scene(500 if op == "move" else 0)
    if op == "add":
        after[Z] = box(0, (700, 800, 900))
    if op == "remove":
        before[Z] = box(0, (700, 800, 900))
    if op == "resize":
        after[X] = box(0, (150, 100, 100))
    member = {"move": E, "add": E, "remove": Z, "resize": X}[op]
    case = dict(member=member, op=op, db=42, created=Z if op == "add" else None, current="150mm")
    ev = dict(changes=[case["created"] or member], roots=[E], unreadable_roots=[], gaps=[], elements={},
              delete_witnesses={}, instances=[], root_of={}, mesh_sha256={"mesh": "a"*64}, stored={})
    truth = dict(deletions=[], objects={}, gaps={}, rvm={E: "a"*64})
    for rid, node in after.items():
        if rid == B:
            continue
        ev["root_of"][rid] = E
        ev["elements"][rid] = dict(noun=node["kind"], owner=node["parent"], deleted=False)
        truth["objects"][rid] = dict(missing=False, noun=node["kind"])
        row = dict(TYPE=node["kind"])
        if node["geo"]:
            dims = node["geo"][0]["detail"]["lengths"]
            row.update(dict(zip(("XLEN", "YLEN", "ZLEN"), dims)))
            ev["instances"].append(dict(root=E, refno=rid, tube=None, bounds=node["bbox"],
                                        translation=node["pos"], rotation=[0, 0, 0, 1],
                                        meshes=[["mesh", [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, *node["pos"], 1]]]))
        ev["stored"][rid] = dict(pe=dict(dbnum=42, noun=node["kind"], deleted=False), row=row,
                                 owners=[node["parent"]], children=[], residual=[], udas={})
    if op == "remove":
        ev["delete_witnesses"][Z] = E
        ev["elements"][Z] = dict(deleted=True)
        ev["stored"][Z] = dict(pe=dict(deleted=True), row=None, owners=[], children=[], residual=[], udas={})
        truth["deletions"].append(Z)
    counts = dict(checked=5*len(ev["instances"]), different=0, unavailable=0)
    report = dict(geometry=counts, attributes=dict(counts), storage=dict(counts), findings=[])
    rebuilt = deepcopy({k: ev[k] for k in ("roots", "instances", "mesh_sha256", "gaps", "unreadable_roots")})
    rebuilt.update(geometry=dict(counts), verdict="passed", attributes=dict(counts),
                   objects=len(ev["elements"]), verified_objects=len(ev["elements"]),
                   not_applicable={}, reserved_slots={})
    return [case, before, after, ev, truth, report, rebuilt, dict(position_mm=1, angle_deg=.05, number=.01)]


class IncrementTests(unittest.TestCase):
    def test_happy_path_and_two_way(self):
        for op in ("move", "resize", "add", "remove"):
            args = evidence(op)
            case, before, after = args[:3]
            verify_rvm(before, after, op, {"ref":case["member"]}, case["created"])
            self.assertEqual(check_scope(*args)["status"], "reconciled")
            args[6] = None
            self.assertEqual(check_scope(*args)["status"], "two_way")

    def test_rebuild_requires_attribute_agreement(self):
        for field, val, expected in [
                ("attributes", dict(checked=5, different=0, unavailable=1), "incomplete"),
                ("attributes", dict(checked=5, different=1, unavailable=0), "different"),
                ("attributes", dict(checked=0, different=0, unavailable=0), "incomplete"),
                ("verdict", "incomplete", "incomplete"),
                ("verdict", "different", "different"),
                ("reserved_slots", {X: ["UNUSED"]}, "incomplete"),
                ("not_applicable", {E: [":NOTE"]}, "incomplete")]:
            with self.subTest(field=field, val=val):
                args = evidence()
                args[6][field] = val
                self.assertEqual(check_scope(*args)["status"], expected)
        args = evidence()
        args[6].pop("attributes", None)
        self.assertEqual(check_scope(*args)["status"], "incomplete")
        args = evidence()
        args[5]["attributes"]["checked"] += 1
        self.assertEqual(check_scope(*args)["status"], "incomplete")

    def test_rebuild_rejects_unverified_counts_in_child(self):
        args = evidence()
        n = len(args[3]["elements"])
        args[5].update(objects=n, verified_objects=n)
        args[6]["verified_objects"] = n - 1
        self.assertEqual(check_scope(*args)["status"], "incomplete")
        args[6]["verified_objects"] = n
        args[6]["objects"] = n + 1
        self.assertEqual(check_scope(*args)["status"], "incomplete")
        args[6]["objects"] = n
        args[6]["attributes"]["checked"] = True
        self.assertEqual(check_scope(*args)["status"], "incomplete")

    def test_actual_scope_is_independent_of_the_batch_change_list(self):
        args = evidence()
        self.assertNotIn(Y, args[3]["changes"])
        args[3]["instances"][1]["translation"] = [0, 0, 0]
        result = check_scope(*args)
        self.assertEqual(result["status"], "different")
        self.assertIn("世界坐标不符 " + Y, " ".join(result["errors"]))

    def test_missing_duplicate_and_extra_instances(self):
        for op in ("missing", "duplicate", "extra", "residual"):
            args = evidence("remove" if op == "residual" else "add")
            rows = args[3]["instances"]
            if op == "missing":
                rows.pop()
            else:
                rows.append(dict(rows[0], refno={"extra":"42/9", "duplicate":X, "residual":Z}[op]))
            self.assertEqual(check_scope(*args)["status"], "different")

    def test_unintended_motion_and_wrong_parent(self):
        args = evidence("resize")
        args[3]["instances"][1]["translation"] = [100, 0, 0]
        self.assertIn("误改对照对象", str(check_scope(*args)["errors"]))
        args = evidence("add")
        args[3]["stored"][Z]["owners"] = [Y]
        self.assertEqual(check_scope(*args)["status"], "different")

    def test_scope_checks_design_type_independently_and_accounts_for_gaps(self):
        args = evidence()
        args[2][E]["kind"] = "EQUIPMENT"
        args[4]["objects"][E]["noun"] = "EQUI"
        report = args[5]
        report["attributes"]["unavailable"] = 3
        report["findings"] = [dict(gap=True, category="attributes", refno=rid,
                                  field=":NOTE", reason=why)
                              for rid, why in [(X, "未列出"), (Y, "未列出"), (E, "不可用")]]
        result = check_scope(*args)
        self.assertEqual(result["status"], "incomplete")
        self.assertEqual(result["attribute_gaps"], [
            dict(field=":NOTE", reason="未列出", count=2),
            dict(field=":NOTE", reason="不可用", count=1)])
        report["attributes"]["unavailable"] += 1
        self.assertEqual(check_scope(*args)["status"], "incomplete")
        report["attributes"]["unavailable"] -= 1
        args[4]["objects"][X]["noun"] = "CYLI"
        self.assertEqual(check_scope(*args)["status"], "different")
        args[4]["objects"][X]["noun"] = "BOX"
        args[3]["elements"][X]["noun"] = "CYLI"
        args[3]["stored"][X]["pe"]["noun"] = "CYLI"
        self.assertEqual(check_scope(*args)["status"], "different")

    def test_ordinary_attribute_gaps_block_both_verdicts(self):
        for rebuilt in (True, False):
            args = evidence()
            if not rebuilt:
                args[6] = None
            report = args[5]
            report["attributes"]["unavailable"] = 1
            self.assertEqual(check_scope(*args)["status"], "incomplete")
            report["findings"] = [dict(gap=True, field=":ROOM", refno=E, category="attributes")]
            self.assertEqual(check_scope(*args)["status"], "incomplete")
            report["attributes"]["unavailable"] = 0
            self.assertIn("属性缺证明细与报告计数不一致", check_scope(*args)["gaps"])
            report["findings"][0]["gap"] = False
            self.assertEqual(check_scope(*args)["status"], "different")

    def test_site_cannot_upgrade_the_service_verdict_or_incomplete_coverage(self):
        args = evidence()
        for verdict in ("incomplete", "different"):
            self.assertEqual(check_scope(*args, summary=dict(verdict=verdict))["status"], verdict)
        args[5].update(objects=3, verified_objects=2)
        self.assertEqual(check_scope(*args)["status"], "incomplete")
        for value in (True, -1, 2.5):
            args = evidence()
            args[5]["attributes"]["checked"] = value
            with self.assertRaises(Rejected):
                check_scope(*args)

    def test_non_value_evidence_is_itemized_separately_and_checked_against_summary(self):
        args = evidence()
        ev, truth, report = args[3:6]
        self.assertEqual(check_scope(*args, summary=dict(verdict="passed"))["status"], "reconciled")
        ev["elements"][E]["fields"] = {":NOTE": dict(origin="uda-default")}
        ev["elements"][X]["fields"] = {"UNUSED": dict(origin="stored", kind="ref", value="0/0")}
        ev.update(empty_unused=[X], allp_only={E: {":NOTE": "43/20"}},
                  uda_defs={"43/20": ":NOTE"}, uda_schema={"43/20": [123, "TEXT"]},
                  uda_names={"EQUI": [":NOTE"]})
        truth["objects"][E].update(rejected_udas=[":NOTE"], unavailable={":NOTE": "拒查"},
                                   lists=dict(attlist=["NAME"], udalis=[], exact={}))
        report.update(not_applicable={E: [":NOTE"]}, reserved_slots={X: ["UNUSED"]})
        args[6].update(not_applicable={E: [":NOTE"]}, reserved_slots={X: ["UNUSED"]})
        summary = dict(verdict="passed", not_applicable=1, reserved_slots=1)
        checked = report["attributes"]["checked"]
        result = check_scope(*args, summary=summary)
        self.assertEqual(result["status"], "reconciled")
        self.assertEqual(result["not_applicable"], {E: [":NOTE"]})
        self.assertEqual(result["reserved_slots"], {X: ["UNUSED"]})
        self.assertEqual(result["attributes"]["checked"], checked)
        for bad in (dict(verdict="passed"), dict(summary, not_applicable=0),
                    dict(summary, reserved_slots=True)):
            with self.assertRaises(Rejected):
                check_scope(*args, summary=bad)
        for bad in (dict(not_applicable={E: [":NOTE", ":NOTE"]}),
                    dict(not_applicable={X: [":NOTE"]}), dict(not_applicable={E: ["UNUSED"]}),
                    dict(reserved_slots={X: ["XLEN"]}), dict(reserved_slots={Z: ["UNUSED"]})):
            with self.assertRaises(Rejected):
                check_scope(*args[:5], dict(report, **bad), *args[6:])
        for obj, field, value in ((truth["objects"][E], "values", {":NOTE": "unset"}),
                                  (truth["objects"][E], "rejected_udas", []),
                                  (truth["objects"][E]["lists"], "udalis", [":NOTE"]),
                                  (ev, "allp_only", {}), (ev, "empty_unused", []),
                                  (ev["elements"][X]["fields"]["UNUSED"], "value", "42/9"),
                                  (ev["stored"][E], "udas", {":NOTE": "1"}),
                                  (ev["elements"][E]["fields"][":NOTE"], "origin", "uda-stored")):
            with patch.dict(obj, {field: value}), self.assertRaises(Rejected):
                check_scope(*args, summary=summary)

    def test_no_false_pass_on_incomplete_data(self):
        args = evidence("remove")
        args[4]["deletions"].clear()
        self.assertEqual(check_scope(*args)["status"], "incomplete")
        args[3]["stored"][Z]["residual"] = ["BOX"]
        self.assertEqual(check_scope(*args)["status"], "different")
        args = evidence()
        args[5]["findings"] = [dict(gap=True, field="ORI", refno=X, category="attributes")]
        self.assertEqual(check_scope(*args)["status"], "incomplete")
        args = evidence()
        args[5]["geometry"]["checked"] = 0
        self.assertEqual(check_scope(*args)["status"], "incomplete")
        args = evidence()
        args[3]["changes"].clear()
        with self.assertRaises(Rejected):
            check_scope(*args)

    def test_mesh_substitution_and_tolerance_boundary(self):
        args = evidence()
        args[6]["mesh_sha256"]["mesh"] = "b"*64
        self.assertEqual(check_scope(*args)["status"], "different")
        a = args[3]["instances"][0]
        b = deepcopy(a)
        b["rotation"] = [0, 0, 0, -1]
        b["translation"][0] += 1
        self.assertTrue(same_instance(a, b, 1, .05))
        b["translation"][0] += .01
        self.assertFalse(same_instance(a, b, 1, .05))
        b["translation"][0] = float("nan")
        self.assertFalse(same_instance(a, b, 1, .05))

    def test_split_or_merged_login_sessions_require_a_single_business_save(self):
        case = dict(db=42, from_session=7, to_session=10)
        job = dict(dbnum=42, start_sesno=8, end_sesno=9, status="passed", job_key="a"*64)
        with patch("site_increment.login_only", side_effect=[True, False, True]):
            self.assertEqual(business_session(None, case), 9)
        for history in ([False, True, False], [True, True, True]):
            with patch("site_increment.login_only", side_effect=history), self.assertRaises(Rejected):
                business_session(None, case)
        for end in (9, 10, 11):
            expected = dict(job, end_sesno=end)
            listing = dict(total=2, items=[expected, dict(job, start_sesno=end, end_sesno=end+1)])
            with patch("site_increment.read_local", side_effect=[listing, dict(job=expected)]) as get:
                self.assertEqual(find_report(dict(port=1), case, 9)["job"], expected)
                self.assertIn("sesno=9&", get.call_args_list[0].args[1])
            with tempfile.TemporaryDirectory() as folder:
                (Path(folder)/f"review-42-{end}.json").write_text(json.dumps(dict(job=expected)))
                self.assertEqual(find_report(dict(reports_dir=folder), case, 9)["job"], expected)

    def test_multiple_batches_or_extra_business_changes_are_incomplete(self):
        case = dict(db=42, from_session=8, to_session=9)
        exact = dict(dbnum=42, start_sesno=7, end_sesno=9, status="passed", job_key="a"*64)
        merged = dict(exact, end_sesno=11)
        next_batch = dict(exact, start_sesno=9, end_sesno=12)
        with patch("site_increment.read_local") as read:
            for jobs in ([], [next_batch], [dict(exact, status="running")]):
                read.return_value = dict(total=len(jobs), items=jobs)
                self.assertIsNone(find_report(dict(port=1), case, 9))
            read.return_value = dict(total=2, items=[merged, exact])
            with self.assertRaises(Rejected):
                find_report(dict(port=1), case, 9)
        for proofs in ([True, False], [False, True]):
            with patch("site_increment.login_only", side_effect=proofs), self.assertRaises(Rejected):
                verify_batch_edges(None, case, merged, 9)
        with patch("site_increment.login_only", return_value=True) as check:
            verify_batch_edges(None, case, merged, 9)
            self.assertEqual([c.args[2:] for c in check.call_args_list], [(7,8),(9,11)])
        with tempfile.TemporaryDirectory() as folder:
            for job in (exact, merged):
                file = Path(folder) / f"review-42-{job['end_sesno']}.json"
                file.write_text(json.dumps(dict(job=job)), encoding="utf8")
            with self.assertRaises(Rejected):
                find_report(dict(reports_dir=folder), case, 9)

    def test_resize_requires_stable_primitive_and_rotated_x_extent(self):
        case, before, after = evidence("resize")[:3]
        def verify():
            verify_rvm(before, after, "resize", {"ref": case["member"]})
        for node in (before[X], after[X]):
            geo = node["geo"][0]
            geo["kind"] = "FacetGroup"
            geo["detail"] = dict(polygons=14, contours=16, vertices=72)
            geo["transform"]["matrix3"] = [0, 0, .001, 0, .001, 0, -.001, 0, 0]
        with self.assertRaises(Rejected):
            verify()  # Growth along world X, despite local X pointing to world Z.
        after[X]["bbox"] = after[X]["geo"][0]["bbox_world_mm"] = [-50,-50,-75,50,50,75]
        verify()
        for change in (dict(kind="Cylinder"), dict(kind="Box"), dict(extra={"color":1}),
                       dict(geo_type="Obstruction"), dict(bbox_world_mm=[0]*6)):
            original = after[X]["geo"][0]
            after[X]["geo"][0] = dict(original, **change)
            with self.assertRaises(Rejected):
                verify()
            after[X]["geo"][0] = original
        case, before, after = evidence("add")[:3]
        after[Z]["geo"][0]["kind"] = "Cylinder"
        with self.assertRaises(Rejected):
            verify_rvm(before, after, "add", {"ref": E}, Z)

    def test_wrong_size_and_failed_linkage(self):
        args = evidence("resize")
        args[3]["stored"][X]["row"]["XLEN"] = 100
        self.assertEqual(check_scope(*args)["status"], "different")
        for op in ("add", "resize", "move"):
            c, before, after = evidence(op)[:3]
            if op == "move":
                after[Y] = box()
            else:
                after[c["created"] or X] = box(0, (111, 200, 300))
            with self.assertRaises(Rejected):
                verify_rvm(before, after, op, {"ref": c["member"]}, c["created"])

    def test_refuses_partial_or_cross_library_rvm(self):
        root = dict(stable_id=1, parent_stable_id=None, refno=None, resolved=False, geometries=[],
                    name=CLONE.name, noun="SITE", translation_mm=[0]*3, aabb_world_mm=None)
        child = dict(root, stable_id=2, parent_stable_id=1, refno=E, resolved=True, noun="EQUI")
        data = dict(meta=dict(dbnum=42, root_name="="+B, member_count=2, geometry_count=0), members=[root, child])
        self.assertEqual(set(tree(data, CLONE)), {B, E})
        for patch in [dict(stable_id=1), dict(refno="43/3"), dict(refno=B), dict(parent_stable_id=99)]:
            with self.assertRaises(Rejected):
                tree(dict(data, members=[root, dict(child, **patch)]), CLONE)

    def test_implied_tube_requires_a_resolved_branch_and_an_unambiguous_ordinal(self):
        root = dict(stable_id=1, parent_stable_id=None, refno=B, resolved=True, geometries=[],
                    name=CLONE.name, noun="SITE", translation_mm=[0]*3, aabb_world_mm=None)
        branch = dict(root, stable_id=2, parent_stable_id=1, refno=E, noun="BRAN", name="/B1")
        tube = dict(root, stable_id=3, parent_stable_id=2, refno=None, resolved=False,
                    identity_source="stable_hash", ordinal=1, noun="TUBI", name="TUBE 1 of BRANCH /B1",
                    geometries=[dict(kind="Cylinder")])

        def parse(*members):
            meta = dict(dbnum=42, root_name="="+B, member_count=len(members),
                        geometry_count=sum(len(m["geometries"]) for m in members))
            return tree(dict(meta=meta, members=members), CLONE)

        key = "implicit-" + E.replace("/", "_") + "-1"
        self.assertEqual(parse(root, branch, tube)[key]["parent"], E)
        for changes in [dict(ordinal=0), dict(ordinal=True), dict(ordinal=2), dict(resolved=True),
                        dict(identity_source="att_direct"), dict(refno="43/20"), dict(noun="BOX"),
                        dict(name="TUBE 1 of BRANCH /B2"), dict(geometries=[])]:
            with self.assertRaises(Rejected):
                parse(root, branch, dict(tube, **changes))
        with self.assertRaises(Rejected):
            parse(root, branch, tube, dict(tube, stable_id=4))
        with self.assertRaises(Rejected):
            parse(root, dict(branch, noun="EQUI"), tube)
        with self.assertRaises(Rejected):
            parse(root, branch, tube, dict(branch, refno=X, parent_stable_id=3, stable_id=4))

    def test_baked_facet_move_needs_sealed_vertices_not_just_the_envelope(self):
        # One planar contour with an interior notch. Moving only the notch
        # leaves the same world bounds, so a bounds-only test would miss it.
        def frame(tag, start, body=b""):
            return struct.pack(">6I", *tag, start+24+len(body), 1) + body

        def scene_at(folder, z, notch=2, normal=1, truncate=False):
            matrix = [.001,0,0,0,.001,0,0,0,.001]
            box_bounds = [0,0,z,10,10,z]
            points = [(0,0), (10,0), (10,10), (5,notch), (0,10)]
            geo = dict(kind="FacetGroup", geo_type="Primitive", extra={}, bbox_world_mm=box_bounds,
                       transform=dict(matrix3=matrix, translation_mm=[0]*3),
                       detail=dict(polygons=1, contours=1, vertices=len(points)))
            root = dict(stable_id=1, parent_stable_id=None, refno=B, resolved=True, geometries=[],
                        name=CLONE.name, noun="SITE", translation_mm=[0]*3, aabb_world_mm=None)
            equi = dict(root, stable_id=2, parent_stable_id=1, refno=E, noun="EQUI",
                        translation_mm=[0,0,z], geometries=[geo], aabb_world_mm=box_bounds)
            meta = dict(dbnum=42, root_name="="+B, member_count=2, geometry_count=1)
            payload = struct.pack(">2I18f3I", 1, 11, *matrix, *([0]*9), 1, 1, len(points))
            payload += b"".join(struct.pack(">6f", x, y, z, 0, 0, normal) for x,y in points)
            body = frame(b"HEAD", 0)
            body += frame(b"PRIM", len(body), payload[:-4] if truncate else payload)
            body += frame(b"END:", len(body))
            path = Path(folder) / f"{z}.rvm"
            path.write_bytes(body)
            return tree(dict(meta=meta, members=[root, equi]), CLONE,
                        path, hashlib.sha256(body).hexdigest())

        with tempfile.TemporaryDirectory() as folder:
            a, b = scene_at(folder, 0), scene_at(folder, 500)
            self.assertEqual(verify_rvm(a, b, "move", {"ref": E})["moved_geometry"], 1)
            with self.assertRaises(Rejected):
                verify_rvm(dict(a), dict(b), "move", {"ref": E})
            for changes in [dict(notch=5), dict(normal=-1), dict(truncate=True)]:
                with self.assertRaises(Rejected):
                    verify_rvm(a, scene_at(folder, 500, **changes), "move", {"ref": E})
            with self.assertRaises(Rejected):
                verify_rvm(a, b, "move", {"ref": E})

    def test_history_and_frozen_hashes(self):
        with tempfile.TemporaryDirectory() as temp:
            directory = Path(temp)
            payload = b'{"test":true}'
            digest = hashlib.sha256(payload).hexdigest()
            path = directory / (digest+".json")
            path.write_bytes(payload)
            self.assertTrue(sealed(directory, digest)["test"])
            path.write_bytes(b"{}")
            with self.assertRaises(Rejected):
                sealed(directory, digest)
            with self.assertRaises(Rejected):
                sealed(directory, "../path")
            data = bytearray(2048*5)
            struct.pack_into(">I", data, 40, 4)
            for page, prev, n in [(4, 2, 8),(2, 0, 7)]:
                struct.pack_into(">8I", data, page*2048, 3, prev, 1, n, 0, 4, 1, page-1)
            path.write_bytes(data)
            self.assertEqual(index_digest(path, 7), hashlib.sha256(bytes(2048)).hexdigest())
            with self.assertRaises(Rejected):
                index_digest(path, 6)

    def test_batch_identity_allows_only_proven_login_gap(self):
        meta = dict(project="Project", mdb="/ALL", model_only=False, sessions=[8, 9], base=7,
                    policy=dict(enabled=True, dbnums=[42], revision=1), cross_db={}, rules="rvm-increment-v1",
                    index_root_sha256="a"*64)
        summary = dict(verdict="incomplete")
        attempt = dict(attempt=2, status="incomplete", summary=summary, report_hash="b"*64)
        job = dict(attempt, dbnum=42, revision=1, start_sesno=7, end_sesno=9)
        batch = dict(job=job, attempts=[attempt], manifest=meta, summary=summary, attempt=2)
        case = dict(db=42, from_session=8, to_session=9)
        target = dict(project_name="Project", mdb="/ALL")
        self.assertEqual(validate_batch(batch, case, target, "a"*64, 9), "b"*64)
        for change in [dict(project="Other"), dict(mdb="/X"), dict(index_root_sha256="d"*64),
                       dict(base=6), dict(sessions=[8]), dict(model_only=True), dict(cross_db={"43": [Y]})]:
            with self.assertRaises(Rejected):
                validate_batch(dict(batch, manifest=dict(meta, **change)), case, target, "a"*64, 9)
        with self.assertRaises(Rejected):
            validate_batch(batch, dict(case, to_session=8), target, "a"*64, 9)

    def test_interleaved_site_copy_and_change_require_individual_receipts(self):
        previous = dict(stage="copy_verified", db=42, copy=B, exported={"session":11})
        sibling = dict(db=42, copy="42/91", source="42/90")
        clone = dict(sibling, name=CLONE.name)
        move = dict(sibling, op="move", from_session=16, to_session=17, member="42/92", created=None)
        history = [previous, dict(clone, stage="copy_saved"),
                   dict(clone, stage="copy_verified", exported={"session":15}),
                   dict(sibling, stage="change_start", parent="42/93", receipt="start"),
                   dict(move, stage="change_saved"), dict(move, stage="design_verified",
                   baseline={"receipt":"start"}, exported={"session":18})]
        case = dict(db=42, copy=B, from_session=19)
        receipts = [dict(sesno_before={"42":a}, sesno_after={"42":b}) for a,b in [(12,14), (16,17)]]
        with (patch("site_increment.write_receipt", side_effect=receipts),
              patch("site_increment.require_login_gap") as gap):
            check_interleaved(None, history, previous, len(history), case)
            self.assertEqual([c.args[2:] for c in gap.call_args_list], [(11,12),(14,16),(17,19)])
        for idx in (2, 3, 5):
            with (patch("site_increment.write_receipt", side_effect=receipts),
                  patch("site_increment.require_login_gap"), self.assertRaises(Rejected)):
                partial = history[:idx]+history[idx+1:]
                check_interleaved(None, partial, previous, len(partial), case)

    def test_live_route_requires_exact_file_policy_and_project(self):
        root = Path.cwd()
        design = SimpleNamespace(project=root, t=dict(project_name="Sample", mdb="/DEV",
                                 verification={"port": 1}, dbs={"42": "example"}))
        policy = dict(enabled=True, revision=4, dbnums=[42])
        settings = dict(project="Sample", mdb="/DEV", rvm_increment_verify=policy, rules="rvm-increment-v1",
                        durable=True, rvm_verify=True, data_face="ingest", preflight="")
        row = dict(dbnum=42, file_path=str(root/"example"), initialized=True,
                   excluded=False, not_in_project=False, db_type="DESI")
        with patch("site_increment.read_local", side_effect=[settings, {"dbnums":[row]}]):
            route = service_state(design)
            self.assertEqual(route["dbs"], [42])
            self.assertNotIn(str(root), str(route))
        for values in [dict(file_path=str(root/"another")), dict(initialized=False),
                       dict(not_in_project=True), dict(excluded=True), dict(db_type="CATA")]:
            with patch("site_increment.read_local", side_effect=[settings, {"dbnums":[dict(row, **values)]}]):
                self.assertEqual(service_state(design)["mode"], "unavailable")
        for changes in [dict(mdb="/Other"), dict(durable=False), dict(project="Other"),
                        dict(rvm_increment_verify=dict(policy, enabled=False))]:
            with patch("site_increment.read_local", return_value=dict(settings, **changes)):
                self.assertFalse(service_state(design)["dbs"])
        with patch("site_increment.read_local", side_effect=ConnectionRefusedError):
            self.assertEqual(service_state(design)["mode"], "unavailable")

    def test_login_gap_cannot_hide_an_intermediate_change(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root/"design").write_bytes(b"test")
            d = SimpleNamespace(project=root, t={"dbs":{"42":"design"}}, settings={"fixture_exe":"tool"})
            with patch("site_increment.subprocess.run") as execute:
                require_login_gap(d, 42, 13, 13)
                execute.assert_not_called()
                for start, end, ok in [(13, 15, False), (12, 15, True), (13, 14, True)]:
                    execute.return_value = SimpleNamespace(returncode=0, stdout=json.dumps({
                        "from":start, "to":end, "login_only":ok}))
                    with self.assertRaises(Rejected):
                        require_login_gap(d, 42, 13, 15)
                execute.return_value = SimpleNamespace(returncode=0, stdout='{"from":13,"to":15,"login_only":true}')
                require_login_gap(d, 42, 13, 15)
                with self.assertRaises(Rejected):
                    require_login_gap(d, 42, 15, 13)

    def test_units(self):
        self.assertEqual(position("W 1m N 10cm D 0.5m"), [-1000, 100, -500])
        self.assertAlmostEqual(length("2in"), 50.8)
        for item in ["100", "1e10m", "100mm\nDELETE", "300yards"]:
            with self.assertRaises(Rejected):
                length(item)
