import copy
import unittest
from rvm_compare_snapshots import compare


class SnapshotTest(unittest.TestCase):
    def setUp(self):
        self.a = dict(role="full", complete=True, project="sample", db="1", session="379",
                      source="s", config="c", dictionary="d", frame="world", count=2,
                      objects=[dict(ref=str(i), instance="main", position_mm=[0,0,0],
                                    bbox_mm=[0,0,0,1,1,1], quaternion=[0,0,0,1],
                                    owner="parent", attributes={}, connections=[]) for i in range(2)])
        self.b = copy.deepcopy(self.a)
        self.b["role"] = "incremental"

    def test_union(self):
        self.b["objects"][0]["ref"] = "3"
        self.assertEqual([x["differences"]["presence"] for x in compare(self.a,self.b)["changes"]],
                         ["missing","extra"])

    def test_offset(self):
        row = self.b["objects"][1]
        row["position_mm"][2] = 500
        self.assertEqual(compare(self.a,self.b)["changes"][0]["differences"], {"position_mm":500})
        row["position_mm"][2] = 1
        row["quaternion"][-1] = -1
        self.assertFalse(compare(self.a,self.b)["changes"])

    def test_reject(self):
        for field, value in (("session","380"),("complete",False),("count",3)):
            with self.assertRaises(ValueError):
                compare(self.a,dict(self.b, **{field:value}))
        self.b["objects"][1]["ref"] = "0"
        with self.assertRaises(ValueError):
            compare(self.a,self.b)

    def test_fields(self):
        self.b["objects"][0].update(owner="other", connections=["port"], attributes={"x":2},
                                     bbox_mm=[0,0,0,1,1,5], quaternion=[0,1,0,0])
        self.assertEqual(set(compare(self.a,self.b)["changes"][0]["differences"]),
                         {"owner","connections","attributes","bbox_mm","angle_deg"})
