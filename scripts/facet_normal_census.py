"""查一份 dump 里各 group 的面片法向分布：正交（±X/±Y/±Z）几张、非正交几张。

用法：
  py -3 scripts/facet_normal_census.py <dump.json>

用途：判「这块板在拐角处到底斜不斜接」。基准里非正交面为 0 说明 E3D 没斜接；
有 45° / 15° 一类面说明斜接了。GitHub #65 ams7048 的 KICKPL 就是这么定性的。
"""

import json
import sys
from collections import Counter


def normal(poly):
    """Newell 法（含面积权重）。"""
    nx = ny = nz = 0.0
    for i, p in enumerate(poly):
        q = poly[(i + 1) % len(poly)]
        nx += (p[1] - q[1]) * (p[2] + q[2])
        ny += (p[2] - q[2]) * (p[0] + q[0])
        nz += (p[0] - q[0]) * (p[1] + q[1])
    return (nx / 2.0, ny / 2.0, nz / 2.0)


def is_orthogonal(unit, tol=0.01):
    """单位法向是不是六个正交方向之一（每个分量要么 ≈0 要么 ≈±1）。"""
    return all(abs(v) < tol or abs(abs(v) - 1.0) < tol for v in unit)


def main():
    if len(sys.argv) != 2:
        print(__doc__)
        return 2
    with open(sys.argv[1], encoding="utf-8") as handle:
        groups = json.load(handle)
    for group in groups:
        polys = []
        for geom in group.get("geometries", []):
            for entry in geom.get("polygons_world_mm", []):
                for poly in entry:  # 恒长 1 的外壳
                    if poly and isinstance(poly[0], (list, tuple)):
                        polys.append(poly)
        units = Counter()
        for poly in polys:
            n = normal(poly)
            length = (n[0] ** 2 + n[1] ** 2 + n[2] ** 2) ** 0.5
            if length < 1e-9:
                continue
            units[(round(n[0] / length, 3), round(n[1] / length, 3), round(n[2] / length, 3))] += 1
        orth = sum(count for unit, count in units.items() if is_orthogonal(unit))
        tilted = {unit: count for unit, count in units.items() if not is_orthogonal(unit)}
        name = group.get("name", "?")
        print(f"{name}: {len(polys)} 片，正交 {orth}，非正交 {len(polys) - orth}")
        if tilted:
            for unit, count in sorted(tilted.items(), key=lambda kv: -kv[1]):
                print(f"    非正交法向 {unit} × {count}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
