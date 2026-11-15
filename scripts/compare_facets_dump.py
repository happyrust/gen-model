"""比对 rvm_facets_dump 倒出的两份面片（GitHub #65 ams7048 取证）。

用法：
  py -3 scripts/compare_facets_dump.py <baseline.json> <generated.json>

两份都是 `cargo run --example rvm_facets_dump` 的产物，`polygons_world_mm` 是
`[polygon][vertex][xyz]` 三层。这里只做三件事：

1. 两侧的面片数与顶点总数（多边形可能被拆成三角形，所以还要看**去重后的顶点**）；
2. 逐面法向与所在平面（用面积加权），按「法向 + 平面偏移」归组，看两侧有哪些面是对方没有的；
3. 体积（散度定理）与包围盒，核对与 `volume-ledger.json` 记的数是否一致。

不写任何文件，只打 stdout。
"""

import json
import sys
from collections import defaultdict


def load(path):
    """读一份 dump，摊成 `[[(x,y,z), …], …]`。

    `polygons_world_mm` 的实际形状是 `[poly][1][vertex][xyz]`——中间那一层是 RVM
    FacetGroup 的「每片一组」外壳，恒长 1。这里摊平它，顺便把坐标收到 4 位小数
    （RVM 存米、dump 乘了 1000，第 5 位之后是浮点噪声）。
    """
    with open(path, encoding="utf-8") as handle:
        groups = json.load(handle)
    out = []
    for group in groups:
        for geom in group.get("geometries", []):
            for entry in geom.get("polygons_world_mm", []):
                for poly in entry:  # 那层恒长 1 的外壳
                    if not poly:
                        continue
                    if not isinstance(poly[0], (list, tuple)):
                        poly = [poly]
                    out.append([tuple(round(float(c), 4) for c in v) for v in poly])
    return out


def volume(polys):
    """散度定理：(1/6)·Σ (a · (b × c)) 对每个三角扇形。"""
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


def normal(poly):
    """Newell 法求多边形法向（含面积权重）。"""
    nx = ny = nz = 0.0
    for i, p in enumerate(poly):
        q = poly[(i + 1) % len(poly)]
        nx += (p[1] - q[1]) * (p[2] + q[2])
        ny += (p[2] - q[2]) * (p[0] + q[0])
        nz += (p[0] - q[0]) * (p[1] + q[1])
    return (nx / 2.0, ny / 2.0, nz / 2.0)


def face_key(poly, quantum=0.5):
    """法向单位化 + 平面偏移，量化到 `quantum` mm。同一张平面上的面归一组。"""
    n = normal(poly)
    length = (n[0] ** 2 + n[1] ** 2 + n[2] ** 2) ** 0.5
    if length < 1e-12:
        return None, 0.0
    unit = (n[0] / length, n[1] / length, n[2] / length)
    # 法向定符号：让最大的分量取正，免得同一张面因绕向不同被算成两张。
    big = max(range(3), key=lambda i: abs(unit[i]))
    if unit[big] < 0:
        unit = (-unit[0], -unit[1], -unit[2])
    offset = sum(unit[i] * poly[0][i] for i in range(3))
    key = (
        round(unit[0], 3),
        round(unit[1], 3),
        round(unit[2], 3),
        round(offset / quantum) * quantum,
    )
    return key, length / 2.0


def plane_areas(polys):
    """每张平面上的面积合计（mm²）。"""
    areas = defaultdict(float)
    for poly in polys:
        key, area = face_key(poly)
        if key is not None:
            areas[key] += area
    return areas


def bbox(polys):
    xs = [v[0] for poly in polys for v in poly]
    ys = [v[1] for poly in polys for v in poly]
    zs = [v[2] for poly in polys for v in poly]
    return (min(xs), min(ys), min(zs), max(xs), max(ys), max(zs))


def unique_vertices(polys):
    return {(v[0], v[1], v[2]) for poly in polys for v in poly}


def main():
    if len(sys.argv) != 3:
        print(__doc__)
        return 2
    base = load(sys.argv[1])
    gen = load(sys.argv[2])

    print(f"基准：{len(base)} 片，去重顶点 {len(unique_vertices(base))}，体积 {volume(base):.1f} mm³")
    print(f"生成：{len(gen)} 片，去重顶点 {len(unique_vertices(gen))}，体积 {volume(gen):.1f} mm³")
    print(f"基准 bbox：{tuple(round(v, 3) for v in bbox(base))}")
    print(f"生成 bbox：{tuple(round(v, 3) for v in bbox(gen))}")
    print()

    base_planes = plane_areas(base)
    gen_planes = plane_areas(gen)
    only_base = {k: v for k, v in base_planes.items() if k not in gen_planes}
    only_gen = {k: v for k, v in gen_planes.items() if k not in base_planes}
    print(f"平面数：基准 {len(base_planes)}，生成 {len(gen_planes)}，共有 {len(set(base_planes) & set(gen_planes))}")
    if only_base:
        print(f"\n只有基准有的平面（{len(only_base)} 张）：")
        for key, area in sorted(only_base.items(), key=lambda kv: -kv[1])[:20]:
            print(f"  法向 {key[:3]} 偏移 {key[3]:.1f} mm，面积 {area:.1f} mm²")
    if only_gen:
        print(f"\n只有生成有的平面（{len(only_gen)} 张）：")
        for key, area in sorted(only_gen.items(), key=lambda kv: -kv[1])[:20]:
            print(f"  法向 {key[:3]} 偏移 {key[3]:.1f} mm，面积 {area:.1f} mm²")

    # 共有平面上的面积差：同一张面两侧面积不同，说明面被裁得不一样。
    print("\n共有平面上面积差最大的 10 张：")
    diffs = []
    for key in set(base_planes) & set(gen_planes):
        diffs.append((abs(base_planes[key] - gen_planes[key]), key, base_planes[key], gen_planes[key]))
    for diff, key, a, b in sorted(diffs, reverse=True)[:10]:
        print(f"  法向 {key[:3]} 偏移 {key[3]:.1f} mm：基准 {a:.1f} → 生成 {b:.1f} mm²（差 {diff:+.1f}）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
