from copy import deepcopy
import unittest
from rvm_increment_verdict import check


def sample():
    row = dict(ref="device", instance="primary", owner="unit", connections=[],
               attributes={}, position_mm=[0,0,0], quaternion=[0,0,0,1],
               bbox_mm=[0,0,0,10,10,10])
    base = dict(project="QA", db="42", config="cfg", dictionary="dict",
                frame="world", complete=True, count=3, session="1", source="old",
                role="baseline", objects=[row,dict(row,ref="child"),dict(row,ref="control")])
    design = dict(base, role="design", source="new", session="2",
                  objects=[dict(x,position_mm=[0,0,500],bbox_mm=[0,0,500,10,10,510])
                           for x in base["objects"][:2]] + [deepcopy(base["objects"][2])])
    return base, design, deepcopy(dict(design, role="incremental")), deepcopy(dict(design, role="full"))


class Verdict(unittest.TestCase):
    def test_clean(self):
        self.assertEqual(check(*sample())["status"], "inventory_match")

    def test_omitted_child(self):
        v,a,b,c = sample()
        b["objects"][1] = v["objects"][1]
        finding, = check(v,a,b,c)["findings"]
        self.assertEqual((finding["ref"],finding["kind"],finding["cause"]),
                         ("child","missed_update","incremental"))
        self.assertEqual(finding["design_actual"]["position_mm"],500)

    def test_protected(self):
        v,a,b,c = sample()
        b["objects"][2]["owner"]="different"
        self.assertEqual(check(v,a,b,c)["findings"][0]["kind"],"unintended_change")

    def test_residual(self):
        v,a,b,c = sample()
        for doc in (a,c):
            doc["objects"].pop(0)
            doc["count"] -= 1
        self.assertEqual(check(v,a,b,c)["findings"][0]["kind"],"residual")

    def test_shared_fault(self):
        v,a,b,c = sample()
        for doc in (b,c):
            doc["objects"][0]["owner"]="wrong"
        self.assertEqual(check(v,a,b,c)["findings"][0]["cause"],"shared_generation_or_mapping")

    def test_wrong_version(self):
        v,a,b,c = sample()
        with self.assertRaises(ValueError):
            check(v,a,b,dict(c,session="3"))
