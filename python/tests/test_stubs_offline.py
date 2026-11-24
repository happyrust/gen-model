# -*- coding: utf-8 -*-
"""「两处声明必须一致」的看守档：对不上就红，别等运行时才发现。

- 类型存根 vs 运行时：包里声明了 `py.typed`，IDE 与类型检查器只信 `.pyi`。绑定
  新增一个 pyfunction 而忘了补存根时，运行时能用、静态面却报「没有这个属性」
  ——2026-08-12 的 `aios_db.fixture` 就是这么漏的。
- conftest 的树产物清单 vs Rust 侧的文件名：漏一个就会拿测试产物顶掉真项目的
  空间树快照（V2 迁移时差点发生）。
"""

from __future__ import annotations

import ast
import inspect
import re
from pathlib import Path

import pytest

pytestmark = pytest.mark.offline

REPO_ROOT = Path(__file__).resolve().parents[2]
PKG = Path(__file__).resolve().parents[1] / "pysrc" / "aios_db"
SUBMODULES = ["db", "incr", "model", "parse", "room", "spatial", "sync"]


def _stub_defs(pyi: Path) -> dict[str, ast.FunctionDef]:
    tree = ast.parse(pyi.read_text(encoding="utf-8"))
    return {
        node.name: node for node in tree.body if isinstance(node, ast.FunctionDef)
    }


def _stub_functions(pyi: Path) -> set[str]:
    return set(_stub_defs(pyi))


def _stub_arg_names(node: ast.FunctionDef) -> list[str]:
    args = node.args
    return [arg.arg for arg in (*args.posonlyargs, *args.args, *args.kwonlyargs)]


_EMPTY = inspect.Parameter.empty


def _stub_params(
    node: ast.FunctionDef,
) -> list[tuple[str, inspect._ParameterKind, object]]:
    args = node.args
    pos_args = [*args.posonlyargs, *args.args]
    num_required = len(pos_args) - len(args.defaults)
    pos_defaults = [_EMPTY] * num_required + [
        ast.literal_eval(d) for d in args.defaults
    ]
    params: list[tuple[str, inspect._ParameterKind, object]] = []
    posonly_count = len(args.posonlyargs)
    for idx, (arg, default) in enumerate(zip(pos_args, pos_defaults)):
        kind = (
            inspect.Parameter.POSITIONAL_ONLY
            if idx < posonly_count
            else inspect.Parameter.POSITIONAL_OR_KEYWORD
        )
        params.append((arg.arg, kind, default))
    for arg, default_node in zip(args.kwonlyargs, args.kw_defaults):
        default = _EMPTY if default_node is None else ast.literal_eval(default_node)
        params.append((arg.arg, inspect.Parameter.KEYWORD_ONLY, default))
    return params


def _runtime_params(
    qualified_name: str,
    fn,
) -> list[tuple[str, inspect._ParameterKind, object]]:
    # pyo3 导出函数都带 `__text_signature__`；取不到说明签名丢了，参数比对会被整段跳过，必须报红。
    try:
        sig = inspect.signature(fn)
    except (TypeError, ValueError) as error:
        pytest.fail(
            f"{qualified_name} 取不到运行时签名（pyo3 导出函数应带 __text_signature__）: {error}"
        )
    return [(p.name, p.kind, p.default) for p in sig.parameters.values()]


def _assert_params_match(qualified_name: str, pyi_name: str, fn, node: ast.FunctionDef):
    rt_params = _runtime_params(qualified_name, fn)
    stub_params = _stub_params(node)
    assert [p[0] for p in rt_params] == [p[0] for p in stub_params], (
        f"{qualified_name} 参数名与 {pyi_name} 存根不一致: "
        f"runtime={[p[0] for p in rt_params]} vs stub={[p[0] for p in stub_params]}"
    )
    for (r_name, r_kind, r_def), (s_name, s_kind, s_def) in zip(rt_params, stub_params):
        assert r_kind == s_kind, (
            f"{qualified_name}.{r_name} 参数类型(kind)与 {pyi_name} 不一致: "
            f"runtime={r_kind.name} vs stub={s_kind.name}"
        )
        if r_def is _EMPTY or s_def is _EMPTY:
            assert r_def is s_def, (
                f"{qualified_name}.{r_name} 默认值存在性与 {pyi_name} 不一致: "
                f"runtime={r_def!r} vs stub={s_def!r}"
            )
        else:
            assert type(r_def) is type(s_def) and r_def == s_def, (
                f"{qualified_name}.{r_name} 默认值与 {pyi_name} 不一致: "
                f"runtime={r_def!r} ({type(r_def).__name__}) vs stub={s_def!r} ({type(s_def).__name__})"
            )


def _runtime_functions(module) -> set[str]:
    return {
        name
        for name in dir(module)
        if not name.startswith("_") and callable(getattr(module, name))
    }


def test_py_typed_marker_present():
    assert (PKG / "py.typed").exists(), "缺 py.typed，存根对外不生效"


@pytest.mark.parametrize("name", SUBMODULES)
def test_submodule_stub_matches_runtime(configured, name):
    pyi = PKG / f"{name}.pyi"
    assert pyi.exists(), f"子模块 {name} 缺存根 {pyi.name}"
    mod = getattr(configured, name)
    runtime = _runtime_functions(mod)
    stub_defs = _stub_defs(pyi)
    stub = set(stub_defs)
    assert stub == runtime, (
        f"{name}.pyi 与运行时不一致——"
        f"存根缺 {sorted(runtime - stub)}，存根多 {sorted(stub - runtime)}"
    )
    for fn_name, node in stub_defs.items():
        _assert_params_match(f"{name}.{fn_name}", pyi.name, getattr(mod, fn_name), node)


def test_updated_stubs_cover_new_and_fixed_contracts():
    model_defs = _stub_defs(PKG / "model.pyi")
    for expected in [
        "generate",
        "ensure_dbnum",
        "dbnum_roots",
        "backfill_lod1",
        "wait_durable",
        "node_status",
        "records",
        "export_glb",
    ]:
        assert expected in model_defs, f"model.pyi 缺少 {expected}"

    assert _stub_arg_names(model_defs["delete_subtree"]) == [
        "refnos",
        "chunk_size",
        "purge_meshes",
    ]
    assert (
        ast.unparse(model_defs["delete_subtree"].returns) == "dict[str, Any]"
    ), "delete_subtree 存根应返回 dict[str, Any]"
    assert "delete_dbnum" in model_defs, "model.pyi 缺少 delete_dbnum"
    assert [
        (name, kind.name, default)
        for name, kind, default in _stub_params(model_defs["delete_dbnum"])
    ] == [
        ("dbnum", "POSITIONAL_OR_KEYWORD", _EMPTY),
        ("purge_meshes", "POSITIONAL_OR_KEYWORD", False),
    ]
    assert (
        ast.unparse(model_defs["delete_dbnum"].returns) == "dict[str, Any]"
    ), "delete_dbnum 存根应返回 dict[str, Any]"
    for retired in ["gen", "gen_dbnum", "apply_window"]:
        assert retired not in model_defs, f"model.{retired} 已退役，存根不应再声明"
    assert [
        (name, kind.name, default)
        for name, kind, default in _stub_params(model_defs["gen_history"])
    ] == [
        ("dbnum", "POSITIONAL_OR_KEYWORD", _EMPTY),
        ("refno", "POSITIONAL_OR_KEYWORD", _EMPTY),
        ("sesno", "KEYWORD_ONLY", None),
        ("time", "KEYWORD_ONLY", None),
    ]
    model_text = (PKG / "model.pyi").read_text(encoding="utf-8")
    assert "64" in model_text
    assert "300" in model_text
    assert "AIOS_MESH_LOD1" in model_text
    assert "暂受主仓" not in model_text
    assert "clear_model_scope" in model_text
    assert "wipe_dbnum_model_face" in model_text
    assert "mesh_files_failed_detail" in model_text
    assert "model_face_generation_busy:" in model_text
    for database in ('"model_face"', '"residue"', '"untouched"'):
        assert database in model_text, f"model.pyi 未说明 delete_dbnum 的 database={database}"
    assert "比 HTTP 严" in ast.get_docstring(model_defs["delete_subtree"])

    sync_defs = _stub_defs(PKG / "sync.pyi")
    assert _stub_arg_names(sync_defs["baseline"]) == ["dbnum", "project", "with_model"]
    sync_text = (PKG / "sync.pyi").read_text(encoding="utf-8")
    assert "TaskModelOutcome" in sync_text
    assert "all_roots_ok" in sync_text
    assert "字符串形式的 dbnum" in sync_text

    parse_text = (PKG / "parse.pyi").read_text(encoding="utf-8")
    assert "latest_ses_pageno" in parse_text
    assert "claim_pageno" in parse_text

    spatial_text = (PKG / "spatial.pyi").read_text(encoding="utf-8")
    assert "16" in spatial_text or "db_watermarks" in spatial_text

    incr_defs = _stub_defs(PKG / "incr.pyi")
    assert "release_source_handles" in incr_defs
    assert _stub_arg_names(incr_defs["release_source_handles"]) == []
    assert (
        ast.unparse(incr_defs["release_source_handles"].returns) == "dict[str, int]"
    )
    incr_text = (PKG / "incr.pyi").read_text(encoding="utf-8")
    assert "read_view" in incr_text and "model_input" in incr_text

    init_text = (PKG / "__init__.pyi").read_text(encoding="utf-8")
    assert "运行目录" in init_text
    assert "房间边重算" in init_text


def test_toplevel_stub_matches_runtime(configured):
    pyi = PKG / "__init__.pyi"
    stub_defs = _stub_defs(pyi)
    stub = set(stub_defs)
    runtime = {
        name for name in configured.__all__ if callable(getattr(configured, name))
    }
    assert stub == runtime, f"缺 {sorted(runtime - stub)}，多 {sorted(stub - runtime)}"
    for fn_name, node in stub_defs.items():
        _assert_params_match(fn_name, pyi.name, getattr(configured, fn_name), node)


def test_stub_reexports_every_submodule(configured):
    """`__init__.pyi` 的 `from . import X as X` 必须盖住 `__all__` 里全部子模块。"""
    tree = ast.parse((PKG / "__init__.pyi").read_text(encoding="utf-8"))
    reexported = {
        alias.asname or alias.name
        for node in tree.body
        if isinstance(node, ast.ImportFrom)
        for alias in node.names
    }
    exported = {
        name for name in configured.__all__ if not callable(getattr(configured, name))
    }
    assert exported == set(SUBMODULES), (
        f"运行时导出的子模块与本文件的清单不符: {sorted(exported)}"
    )
    assert exported <= reexported, f"存根漏了子模块 {sorted(exported - reexported)}"


def test_conftest_shelves_every_tree_artifact_rust_can_write():
    """conftest 的搬挪清单必须盖住 Rust 侧会写出的每一种空间树产物。

    房间档跑在一次性内存库上，但空间树落盘写的是**仓库根**、文件名与真项目
    同款。conftest 会在 session 前后把它们挪开再还原——清单漏一项，那一项就会
    被测试产物顶掉。V2 迁移（`.bin` + `.meta.json` → `.snapshot`）时这张表差点
    没跟上，所以改成从源码反查而不是靠人记。
    """
    source = (REPO_ROOT / "src" / "fast_model" / "aabb_tree.rs").read_text(
        encoding="utf-8"
    )
    written = set(re.findall(r'accel_tree_\{\}(\.[A-Za-z0-9.]+)"', source))
    assert written, "源码里找不到 accel_tree_{} 文件名——正则或文件名约定变了"

    from conftest import TREE_ARTIFACTS

    shelved = {
        # `.meta.json` 是双段后缀，`Path.suffix` 只给 `.json`。
        name[name.index(".") :]
        for name in (path.name for path in TREE_ARTIFACTS)
    }
    assert written <= shelved, (
        f"conftest 的 TREE_ARTIFACTS 漏了 {sorted(written - shelved)}"
        "——不补的话测试会把它写在仓库根、顶掉真项目的同名产物"
    )
