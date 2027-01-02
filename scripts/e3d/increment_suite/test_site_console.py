"""Offline tests for the SITE selector. No Design or database process required."""
from copy import deepcopy
from dataclasses import replace
from http.client import HTTPConnection
import json
from pathlib import Path
import tempfile
from threading import Thread
import unittest
from unittest.mock import patch

from site_console import Console, local_server
from site_evidence import fingerprint
from site_inventory import Inventory, Rejected, Site, World, db_of, read_inventory, ref, verify_copy
from site_runner import members, validate_target
from site_session import SiteSession, match_members

A = "42/1"
B = "42/2"
E = "42/3"
X = "42/4"
Y = "42/5"
Z = "42/6"
WORLD = World("42/100", 42, True)
SOURCE = Site(A, "/SRC", 42, WORLD.ref, (1, 2, 0, 0, 0, 1))
CLONE = replace(SOURCE, ref=B, name="/AIOS-PT-SC-1234567890ABCDEF")
SCAN = """ISC-SCAN-ALIVE
ISC-PROJECT P01
ISC-MDB /ALL
ISC-WORLD
Ref =42/100
Dbnumber 42
ISC-WRITE TRUE
ISC-COUNT 1
ISC-SITE
Ref =42/1
Name /SRC
Dbnumber 42
ISC-OWNER =42/100
ISC-TYPES 1 2 0 0 0 1
ISC-SCAN-DONE"""


def inventory(*sites):
    return Inventory("P01", "/ALL", {42: WORLD}, {s.ref: s for s in sites})


def member(rid, kind="BOX", value="100mm"):
    return dict(ref=rid, parent=B if kind == "EQUI" else E, kind=kind,
                writable=True, value=value, name=CLONE.name + ("-NEW" if rid == Z else "-" + rid))


def items():
    return {E: member(E, "EQUI", "E 0mm N 0mm U 0mm"), X: member(X), Y: member(Y)}


def box(z=0, lengths=(100, 100, 100)):
    x, y, h = lengths
    bb = [-x/2, -y/2, z-h/2, x/2, y/2, z+h/2]
    return dict(kind="BOX", parent=E, pos=[0, 0, z], bbox=bb, geo=[dict(
        kind="Box", geo_type="Primitive", detail={"lengths": list(lengths)}, extra=None,
        bbox_world_mm=bb, transform=dict(matrix3=[1, 0, 0, 0, 1, 0, 0, 0, 1], translation_mm=[0, 0, z]))])


def scene(z=0):
    return {B: dict(kind="SITE", parent=None, pos=[0]*3, bbox=None, geo=[]),
            E: dict(kind="EQUI", parent=B, pos=[0, 0, z], bbox=None, geo=[]), X: box(z), Y: box(z)}


class FakeDesign:
    def __init__(self, path):
        self.t = dict(project_code="P01", project_name="Example", mdb="/ALL", dbs={"42": "file"})
        self.artifacts = path
        self.target = "test"
        self.last = None
        self.writes = []
        self.inv = inventory(SOURCE)
        self.objects = items()
        self.data = scene()
        self.fail_after_save = False

    def scan(self):
        return self.inv

    def guard(self):
        pass

    def export(self, site):
        if site.ref == A:
            return {}, {f"43/{i}": dict(v, parent={B: "43/0", E: "43/1"}.get(v["parent"]))
                        for i, v in enumerate(scene().values())}
        return {}, deepcopy(self.data)

    def invoke(self, macro, **args):
        self.last = macro
        if macro == "probe_site_members":
            if self.fail_after_save and self.writes:
                self.fail_after_save = False
                raise Rejected("操作已保存，回读失败")
            return deepcopy(self.objects), {}
        self.writes.append(macro)
        if macro == "site_clone":
            assert args["variables"]["SOURCE"] == A
            self.inv = inventory(SOURCE, replace(CLONE, name=args["name"]))
            return "ISC-NEW-SITE\nRef ="+B+"\nName "+args["name"], dict(refs={args["name"]: B})
        assert args["variables"]["COPY"] == B
        rid = args["variables"]["MEMBER"]
        result = dict(sesno_before={"42": 1}, sesno_after={"42": 2}, refs={})
        text = "ISC-BEFORE\nRef =" + rid + "\n"
        if macro == "site_move":
            self.data = scene(500)
            self.objects[E]["value"] = "E 0mm N 0mm U 500mm"
        elif macro == "site_resize":
            self.data[X] = box(self.data[X]["pos"][2], (150, 100, 100))
            self.objects[X]["value"] = "150mm"
        elif macro == "site_add":
            name = args["name"] + "-NEW"
            self.objects[Z] = dict(member(Z, value="700mm"), name=name)
            self.data[Z] = box(self.data[X]["pos"][2], (700, 800, 900))
            result["refs"][name] = Z
            text += "ISC-ADDED\nRef =" + Z + "\nName " + name
        elif macro == "site_remove":
            assert rid == Z
            del self.data[Z], self.objects[Z]
        else:
            raise AssertionError(macro)
        self.inv = inventory(SOURCE, replace(self.inv.sites[B], counts=(1, len(self.objects)-1, 0, 0, 0, 1)))
        return text, result


def export_stub(driver, site):
    return driver.export(site)


class InventoryTests(unittest.TestCase):
    def test_bom_and_same_names_use_ref(self):
        self.assertEqual(read_inventory("\ufeff" + SCAN, "P01", "/ALL"), inventory(SOURCE))
        two = SCAN.replace("ISC-COUNT 1", "ISC-COUNT 2").replace("ISC-SCAN-DONE",
            "ISC-SITE\nRef =42/2\nName /SRC\nDbnumber 42\nISC-OWNER =42/100\nISC-TYPES 1 2 0 0 0 1\nISC-SCAN-DONE")
        inv = read_inventory(two, "P01", "/ALL")
        self.assertEqual(inv.selection([B], 42, {"42": ""})[0][0].ref, B)
        before = read_inventory(SCAN.replace("/SRC", "SITE 1 of WORLD"), "P01", "/ALL")
        after = read_inventory(SCAN.replace("/SRC", "SITE 2 of WORLD"), "P01", "/ALL")
        self.assertEqual(before, after)

    def test_truncated_ambiguous_wrong_scope(self):
        for raw in [SCAN[:-8], SCAN+SCAN, SCAN.replace("/ALL", "/OTHER"),
                    SCAN.replace("42/1\n", "44/1\n"), SCAN.replace("ISC-COUNT 1", "ISC-COUNT 0"),
                    SCAN.replace("ISC-OWNER =42/100", "ISC-OWNER =42/101"),
                    SCAN.replace("ISC-COUNT", "(2, 4) forbidden\nISC-COUNT")]:
            with self.subTest(raw=raw), self.assertRaises(Rejected):
                read_inventory(raw, "P01", "/ALL")
        self.assertEqual(db_of("2013286700/124"), 250156)
        for rid in ["0/1", "42/1\nSAVEWORK", "/NAME", "42/1,DELETE", True]:
            with self.assertRaises(Rejected):
                ref(rid)

    def test_target_and_clone_checks(self):
        inv = inventory(SOURCE, CLONE)
        for ids, db in [([A, A], 42), ([B], 42), ([], 42), ([A], True), ([A], 43)]:
            with self.assertRaises(Rejected):
                inv.selection(ids, db, {"42": "f"})
        self.assertFalse(inv.targets({}))
        inv.worlds[42] = replace(WORLD, writable=False)
        self.assertFalse(inv.targets({"42": "f"}))
        for clone in [replace(CLONE, counts=(0,)*6), replace(CLONE, owner="42/101"),
                      replace(CLONE, name="/OTHER"), replace(CLONE, db=43)]:
            with self.assertRaises(Rejected):
                verify_copy(inventory(SOURCE), inventory(SOURCE, clone), SOURCE, WORLD, CLONE.name, B)

    def test_member_identity_locks_and_owners(self):
        template = f"""ISC-CLONE
Ref ={B}
Name {CLONE.name}
Dbnumber 42
ISC-ITEM BOX ={X} ={E} TRUE TRUE
Name /LOCKED
Xlength 40mm
ISC-MATCH-DONE"""
        clone = replace(CLONE, counts=(0, 1, 0, 0, 0, 0))
        self.assertFalse(members(template, clone)[X]["writable"])
        self.assertFalse(members(template.replace("TRUE TRUE", "FALSE FALSE"), clone)[X]["writable"])
        for raw in [template.replace(E, "43/3"), template.replace(B, A), template[:-5], template + template]:
            with self.assertRaises(Rejected):
                members(raw, clone)

    def test_target_rejects_redirect_and_shared_file(self):
        with tempfile.TemporaryDirectory() as path:
            base = Path(path).resolve()
            if " " in str(base):
                self.skipTest("Design runner requires a spaceless working root")
            root, logs = base / "private", base / "logs"
            project = root / "Example"
            data = project / "P01001"
            data.mkdir(parents=True)
            logs.mkdir()
            lib = data / "p010042_0001"
            lib.write_bytes(b"test")
            target = dict(mode="host", root=str(root), project_name="Example", project_code="P01",
                          mdb="/ALL", dbs={"42": str(lib.relative_to(project))})
            config = dict(targets={"qa": target}, runs_dir=str(logs))
            (root / ".private-copy.json").write_text(json.dumps(target))
            evars = project / "evarsExample.bat"
            bound = f'set "PROJECTS_DIR={root}"\nset "P01001={data}"'
            evars.write_text(bound)
            validate_target(config, "qa")
            for bad in [bound + "\ncall OTHER", bound.replace(str(data), str(logs)), bound + "\n" + bound]:
                evars.write_text(bad)
                with self.assertRaises(ValueError):
                    validate_target(config, "qa")
            evars.write_text(bound)
            (base / "external").hardlink_to(lib)
            with self.assertRaises(ValueError):
                validate_target(config, "qa")


class SessionTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.design = FakeDesign(Path(tmp.name))
        for name, fn in (("members", lambda obj, clone: obj), ("export_evidence", export_stub)):
            p = patch("site_session." + name, fn)
            p.start()
            self.addCleanup(p.stop)
        self.run_session = SiteSession(self.design)
        self.run_session.scan()

    def copy(self):
        s = self.run_session
        s.preview_copy([A], 42)
        s.confirm(s.pending["confirmation"])
        return s

    def test_candidates_are_bound_to_geometry_parent_and_equipment(self):
        data, nodes = items(), scene()
        nodes[E]["kind"] = "EQUIPMENT"
        nodes[E]["pos"][0] = .484
        matches = match_members(data, nodes, None, CLONE)
        self.assertEqual(matches[E]["operations"], ["move", "add"])
        self.assertEqual(matches[X]["root"], E)
        self.assertEqual(matches[X]["operations"], ["resize"])
        self.assertEqual(match_members(data, nodes, Z, CLONE)[E]["operations"], ["move"])
        nodes[E]["pos"][0] = 1.0
        self.assertFalse(match_members(data, nodes, None, CLONE)[E]["operations"])
        nodes[X]["geo"][0]["kind"] = "FacetGroup"
        self.assertEqual(match_members(data, nodes, None, CLONE)[X]["operations"], ["resize"])
        for field, value in (("kind", "FITTING"), ("parent", B), ("geo", []), ("bbox", None)):
            bad = {**nodes, X: dict(nodes[X], **{field: value})}
            self.assertFalse(match_members(data, bad, None, CLONE)[X]["operations"])
        for field, value in (("value", "200mm"), ("writable", False), ("value", "unknown")):
            bad = {**data, Y: dict(data[Y], **{field: value})}
            self.assertFalse(match_members(bad, nodes, None, CLONE)[Y]["operations"])
        nodes[E]["kind"] = "ZONE"
        self.assertFalse(any(v["operations"] for v in match_members(data, nodes, None, CLONE).values()))

    def test_no_geometry_no_preview_and_no_write(self):
        for obj in (X, Y):
            self.design.data[obj]["geo"] = []
        with patch.object(self.design, "export", side_effect=lambda site:
                          ({}, {k: dict(v, geo=[]) for k, v in self.design.data.items()}) if site.ref == B else
                          ({}, {f"43/{i}": dict(v, geo=[], parent={B: "43/0", E: "43/1"}.get(v["parent"]))
                                for i, v in enumerate(scene().values())})):
            s = self.copy()
        for op, rid in [("move", E), ("resize", X), ("add", E)]:
            with self.assertRaises(Rejected):
                s.preview_change(B, rid, op)
        self.assertEqual(self.design.writes, ["site_clone"])

    def test_live_policy_change_requires_new_preview(self):
        s = self.run_session
        s.preview_copy([A], 42)
        with patch("site_session.service_state", return_value=dict(mode="live", dbs=[42], revision=3)), self.assertRaises(Rejected):
            s.confirm(s.pending["confirmation"])
        self.assertFalse(self.design.writes)
        self.assertIsNone(s.pending)

    def test_no_write_until_confirmation_and_no_replay(self):
        s = self.run_session
        s.preview_copy([A], 42)
        token = s.pending["confirmation"]
        s.cancel()
        with self.assertRaises(Rejected):
            s.confirm(token)
        s.preview_copy([A], 42)
        s.pending["expires"] = 1
        with self.assertRaises(Rejected):
            s.confirm(s.pending["confirmation"])
        self.assertEqual(self.design.writes, [])
        s.preview_copy([A], 42)
        token = s.pending["confirmation"]
        s.confirm(token)
        with self.assertRaises(Rejected):
            s.confirm(token)
        self.assertEqual(self.design.writes, ["site_clone"])

    def test_copy_only_and_full_change_chain(self):
        s = self.copy()
        for args in [(A, X, "resize"), (B, A, "move"), (B, X, "remove"), (B, X, "delete"),
                     (B, X, "move"), (B, E, "remove")]:
            with self.assertRaises(Rejected):
                s.preview_change(*args)
        with self.assertRaises(Rejected):
            s.preview_copy([A], 42)
        for op, rid in [("move", E), ("resize", X), ("add", E), ("remove", Z)]:
            s.preview_change(B, rid, op)
            s.confirm(s.pending["confirmation"])
            self.assertEqual(s.events[-1]["stage"], "design_verified")
            self.assertEqual(s.events[-1]["incremental"], "pending")
        self.assertEqual(self.design.writes, ["site_clone", "site_move", "site_resize", "site_add", "site_remove"])
        self.assertIsNone(s.copies[B]["added"])
        self.assertNotIn(Z, s.copies[B]["members"])
        self.assertEqual(s.copies[B]["source_digest"], fingerprint(self.design.export(SOURCE)[1]))

    def test_read_only_recovery_cannot_repeat_saved_write(self):
        self.design.fail_after_save = True
        with self.assertRaises(Rejected):
            self.copy()
        s = self.run_session
        self.assertTrue(s.state()["recoverable"])
        s.recover()
        self.assertFalse(s.blocked)
        with self.assertRaises(Rejected):
            s.recover()
        self.assertEqual(self.design.writes, ["site_clone"])
        s.preview_change(B, E, "move")
        original = self.design.invoke
        def fail_after_move(macro, **args):
            result = original(macro, **args)
            if macro == "site_move":
                self.design.fail_after_save = True
            return result
        with patch.object(self.design, "invoke", fail_after_move), self.assertRaises(Rejected):
            s.confirm(s.pending["confirmation"])
        with self.assertRaises(Rejected):
            s.preview_change(B, E, "move")
        s.recover()
        self.assertEqual(self.design.writes, ["site_clone", "site_move"])
        self.assertEqual(s.events[-1]["current"], "E 0mm N 0mm U 500mm")

    def test_modified_after_preview_blocks_without_write(self):
        s = self.copy()
        s.preview_change(B, X, "resize")
        self.design.objects[X]["value"] = "150mm"
        with self.assertRaises(Rejected):
            s.confirm(s.pending["confirmation"])
        self.assertTrue(s.blocked)
        self.assertFalse(s.state()["recoverable"])
        self.assertEqual(self.design.writes, ["site_clone"])

    def test_no_mutable_alias_in_state_and_closed_action_surface(self):
        c = Console(self.design)
        c.session.events.append({"test": True})
        self.assertFalse(c.state()["events"])
        for body in [dict(action="scan", revision=1), dict(action="confirm", revision=0, path="unsafe"),
                     dict(action="scan", revision=False), dict(action="invoke", revision=0)]:
            with self.assertRaises(Rejected):
                c.submit(body)
        c.session.read_only = True
        with self.assertRaises(Rejected):
            c.submit(dict(action="scan", revision=0))

    def test_http_guards(self):
        with local_server(self.design) as srv:
            thread = Thread(target=srv.serve_forever, daemon=True)
            thread.start()
            try:
                def call(method, path, extra):
                    conn = HTTPConnection(*srv.server_address, timeout=3)
                    headers = {"Origin": srv.origin, "X-Site-Session": srv.console.secret,
                               "Content-Type": "application/json", **extra}
                    conn.request(method, path, '{"action":"cancel","revision":0}', headers)
                    response = conn.getresponse()
                    response.read()
                    conn.close()
                    return response.status
                self.assertEqual(call("GET", "/state", {}), 200)
                self.assertEqual(call("GET", "/state", {"X-Site-Session": "wrong"}), 403)
                self.assertEqual(call("GET", "/state", {"Host": "fake.invalid"}), 403)
                self.assertEqual(call("POST", "/action", {"Origin": "null"}), 403)
                self.assertEqual(call("POST", "/action", {"Content-Type": "text/plain"}), 403)
                self.assertEqual(call("POST", "/action", {}), 200)
                self.assertEqual(call("POST", "/action", {}), 409)
                self.assertEqual(call("GET", "/../local.json", {}), 403)
            finally:
                srv.shutdown()
                thread.join()
