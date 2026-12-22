## AMS 大型历史树与跨库复测

两个测试均从隔离的 AvevaMarineSample、MDB /ALL 读取。运行前指定 `DB_OPTION_FILE`、`AIOS_E3D_SCHEMA_ROOT`、`AIOS_DIRECT_INDEX_DIR`、`PLANT_ASSET_ROOT` 和 `GEN_MODEL_RUN_DIR`，使用 RocksDB 配置。临时目录、缓存、工程副本和输出都置于已核实的非系统盘。证据不提交到仓库。

### 大型历史树

把 `REPLAY_EVIDENCE` 指向空的绝对路径目录，运行以下命令。

```sh
cargo test --locked -p aios-database --test ams_large_history -- --ignored --nocapture
```

样本固定为库 7333、7997、1112 的三个 SITE，末次保存中的节点数分别为 99,546、75,969、30,938。换工程副本应先独立核对节点数量和归属。测试从原始索引重建父子关系，再验证完整树、两种页长、分支展开、变更列表、单元归属与过期版本。输出 `site-audit.json`、`tree-*.json` 和 `manifest-*.json`。首个分页请求计时包含生成后端快照和 JSON 序列化，后续请求复用该快照。

### 两库复制、删除和倒放

使用隔离工程的真实持久保存。测试只读取已建立的保存链。不得对共享工程执行写操作。把 `REPLAY_EVIDENCE` 指向含有 `migration.json` 的独立目录。两侧 SITE 和 ZONE 先存在，随后在源侧新增一个 EQUI 及其唯一 BOX。复制到目标侧时另分配参考号，在同一保存时刻删除源侧 EQUI。最后在目标侧删除复制件。BOX 尺寸为 1700 × 900 × 410 毫米。两侧可有不同会话号。

```json
{
  "source": {
    "db": 8000,
    "root": "24384_26720",
    "zone": "24384_26721",
    "unit": "24384_26722",
    "leaf": "24384_26723",
    "empty": 1156,
    "added": 1157,
    "removed": 1158
  },
  "destination": {
    "db": 7998,
    "root": "24382_1883",
    "zone": "24382_1884",
    "unit": "24382_1885",
    "leaf": "24382_1886",
    "empty": 646,
    "added": 647,
    "removed": 648
  },
  "copied_from": "24384_26723",
  "dimensions_mm": [
    "1700",
    "900",
    "410"
  ]
}
```

上例仅适用于本次隔离样本。每个范围的 `empty` 为建立空分区的保存，`added` 为设备出现的保存，`removed` 为紧随其后的删除保存。请按实际保存和参考号提供该文件。

```sh
cargo test --locked -p aios-database --test ams_transfer_history -- --ignored --nocapture
cargo test --locked -p aios-database --lib ams_copy_delete_pinned_by_peer_clock -- --ignored --nocapture
```

第一项逐侧独立检查历史树、单元、删除前归属、一条记录一页的分页结果、几何与倒放。第二项从两侧分别按实际时间打开另一库的固定保存，检查成员和存在性，覆盖迁移前、迁移时、删除后和回退。写出过程通过两次独立的库提交完成，测试不保证跨库原子写入，也不根据同名推断迁移。
