"""逐 group 打一份 dump 的面片数、包围盒、体积（GitHub #65 取证用）。

用法：
  py -3 scripts/facet_group_summary.py <dump.json> [...]

用途：一眼看出每个 KICKPL / GENSEC 是闭合回路（bbox 两向都成矩形）还是开口路径，
以及面片数与体积。与 `facet_normal_census.py`（看斜不斜接）配套。
"""

import json
import sys


def polygons_of(group):
    polys = []
    for geom in group.get("geometries", []):
        for entry in geom.get("polygons_world_mm", []):
            for poly in entry:  # 恒长 1 的外壳
                if poly and isinstance(poly[0], (list, tuple)):
                    polys.append(poly)
    return polys


def volume(polys):
    total = 0.0
    for poly in polys:
        if len(poly) < 3:
            continue
        a = poly[0]
        for i in range(1, len(poly) - 1):
            b, c = poly[i], poly[i + 1]
            total += (
                a[0] * (b[1] * c[2] - b[2] * c[1])
                - a[1] * (b[0] * c[2] - b[2] * c[0])
                + a[2] * (b[0] * c[1] - b[1] * c[0])
            )
    return abs(total) / 6.0


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    for path in sys.argv[1:]:
        print(f"== {path} ==")
        with open(path, encoding="utf-8") as handle:
            groups = json.load(handle)
        for group in groups:
            polys = polygons_of(group)
            if not polys:
                print(f"  {group.get('name', '?')}: 无面片")
                continue
            xs = [v[0] for p in polys for v in p]
            ys = [v[1] for p in polys for v in p]
            zs = [v[2] for p in polys for v in p]
            print(f"  {group.get('name', '?')}")
            print(
                f"    片={len(polys)} 体积={volume(polys):.1f} mm³ "
                f"x=[{min(xs):.1f},{max(xs):.1f}] y=[{min(ys):.1f},{max(ys):.1f}] z=[{min(zs):.1f},{max(zs):.1f}]"
            )
    return 0


if __name__ == "__main__":
    sys.exit(main())
