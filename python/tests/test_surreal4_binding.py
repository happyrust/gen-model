"""在全新 SurrealKV 上验证 Python 绑定，无需项目副本。"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path


def test_surreal4_binding(isolated_surreal):
    # Rust 全局配置和数据库连接只能初始化一次，独立进程避免影响其余 fixture。
    with isolated_surreal() as server:
        config = server.config(
            Path(__file__).with_name("DbOption-ci.toml"),
            project_name="PythonBindingTest",
            project_path="empty-project",
            included_projects=["PythonBindingTest"],
            catalogue_project_priority=["PythonBindingTest"],
        )
        assert config.samefile(server.directory / "secrets.env")
        subprocess.run(
            [sys.executable, "-c", "from test_surreal4_binding import _verify; _verify()"],
            env={
                **os.environ,
                "PYTHONPATH": os.pathsep.join(
                    [str(Path(__file__).resolve().parent), str(Path(__file__).resolve().parents[1]),
                     os.environ.get("PYTHONPATH", "")]
                ),
                "AIOS_STORE_MODE": "surrealkv",
                "DB_OPTION_FILE": str(config),
                "GEN_MODEL_RUN_DIR": str(server.directory / "runtime"),
            },
            cwd=server.directory,
            check=True,
            timeout=90,
        )


def _verify():
    import aios_db
    from scripts.rvm_aabb_compare import fetch_gen_aabbs
    from testbed.spatial_tree_8000 import _epoch, _inst_rows_of, _pe_deleted, _pointer_rows
    from test_net_window_ab import _dbnum_ref0s, _dump, _wipe_mirroring_reinit
    from test_rollback_reinit import GHOST, SURVIVOR, _cleanup_markers

    aios_db.connect()
    db = aios_db.db
    key = "24123_501"
    record = "pe:" + key
    literal = "pe:`24123_501`"
    values = db.query(
        "RETURN { links: [type::record('pe', $key)], exact: $literal }; "
        "THROW 'bad statement'; RETURN $payload;",
        {"key": key, "literal": literal, "payload": {"name": "探针", "empty": None}},
    )
    assert values[0] == {"links": [record], "exact": literal}
    assert "bad statement" in values[1]["error"]
    assert values[2] == {"name": "探针", "empty": None}
    assert db.query("SELECT VALUE id FROM pe LIMIT 1;") == [[]]
    db.query(
        "CREATE pe:⟨24123_500⟩ SET noun='WORL', name='ROOT', dbnum=100, deleted=false; "
        "CREATE pe:⟨24123_501⟩ SET noun='EQUI', name='PART', owner=pe:⟨24123_500⟩, "
        "dbnum=100, deleted=false; "
        "CREATE pe:⟨24123_502⟩ SET noun='SITE', owner=NULL, deleted=true;"
    )
    for refno in (key, "24123/501", "=24123/501", record, literal, "pe:⟨24123_501⟩"):
        assert db.pe(refno)["id"] == record
    owner = db.pe(record)["owner"]
    assert owner == "pe:24123_500"
    assert [row["refno"] for row in db.owner_chain(record)] == [key, "24123_500"]
    assert len(db.owner_chain("24123_502")) == 1
    assert db.by_name("PART", 100) == db.child_of("ROOT", "EQUI", 100) == [key]
    assert [row["refno"] for row in db.members(owner)] == [key]
    assert db.inst(record) == []
    db.query("RELATE pe:⟨24123_501⟩->inst_relate:⟨24123_501⟩->inst_info:item;")
    assert db.inst(record)[0]["in"] == record
    db.query(
        "UPDATE inst_relate:⟨24123_501⟩ SET anc=$anc;",
        {"anc": [(24123 << 32) | i for i in (500, 501)]},
    )
    assert db.inst(owner)[0]["in"] == record
    box = {"mins": [-1, 0, 1], "maxs": [1, 2, 3]}
    db.query("UPDATE inst_relate:⟨24123_501⟩ SET aabb_d=$box, world_trans_d={};", {"box": box})
    assert fetch_gen_aabbs(db.query, [key, "24123_999"]) == {key: {"refno": key, **box}}
    assert _pointer_rows(aios_db) == [{"refno": key, "hash": key, "box": box}]
    assert _inst_rows_of(aios_db, key) == 1
    assert _pe_deleted(aios_db, key) is False
    assert _pe_deleted(aios_db, "24123_999") is None
    db.query("UPSERT spatial_epoch:current SET `value` = (`value` ?? 0) + 1;")
    assert _epoch(aios_db) == 1
    txn = db.query("BEGIN; DELETE pe:⟨24123_501⟩; THROW 'rollback'; COMMIT;")
    assert len(txn) == 4 and txn[0] is None and "rollback" in txn[2]["error"]
    assert db.pe(record)["id"] == record

    db.query(f"CREATE {SURVIVOR}; CREATE {GHOST};")
    exists = f"RETURN [record::exists({SURVIVOR}), record::exists({GHOST})];"
    assert db.query(exists) == [[True, True]]
    _cleanup_markers(aios_db)
    assert db.query(exists) == [[False, False]]

    # 仅造两条合成记录，复用净窗口的查询和清理逻辑，无需项目目录。
    written = db.query(
        "UPDATE pe:⟨24123_500⟩, pe:⟨24123_501⟩ SET dbnum=8000; "
        "CREATE WORL:⟨24123_500⟩; CREATE EQUI:⟨24123_501⟩; "
        "RELATE pe:⟨24123_501⟩->pe_owner:[pe:⟨24123_500⟩, 1]->pe:⟨24123_500⟩; "
        "RELATE pe:⟨24123_501⟩->ref_rev->pe:⟨24123_500⟩;"
    )
    assert not any(isinstance(item, dict) and "error" in item for item in written), written
    assert _dbnum_ref0s(aios_db) == [24123, 24384]
    state = _dump(aios_db, [24123])
    assert set(state["attrs"]) == {"WORL:24123_500", "EQUI:24123_501"}
    assert {(parent, child) for parent, _, child in state["owner_edges"]} == {(owner, record)}
    assert state["ref_edges"] == {(record, owner)}
    _wipe_mirroring_reinit(aios_db, [24123])
    assert db.pe(key) is None and _epoch(aios_db) == 2
