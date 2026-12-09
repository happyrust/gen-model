# ADR 目录说明

## `src/data_interface` 的旧路径对照（2026-12-08）

`src/data_interface/` 在 2026-12 拆成了五层，计划与完工记录在 `docs/plans/2026-12-07-dissolve-data-interface-plan.md`。已定稿的 ADR 正文不改。ADR 里写的 `src/data_interface/<名字>` 现在在哪里，查下表。

层从低到高是 `e3d_direct`、`store_ops`、`model_domain`、`fast_model`、`runtime_exec`。下层的生产代码不引用上层，`scripts/check_repo_invariants.py` 会检查这一条。

表由拆分前（`e13a00fe1`）与拆分后两棵树之间的 git 改名记录生成，目录跟着同名的 `.rs` 文件走，不单列。

| 旧路径（`src/data_interface/` 下） | 现在的位置 |
|---|---|
| `batch_failure_log.rs` | `src/runtime_exec/batch_failure_log.rs` |
| `batch_worker.rs` | `src/runtime_exec/batch_worker.rs` |
| `cable_endpoint.rs` | `src/model_domain/cable_endpoint.rs` |
| `candidate_probe.rs` | `src/runtime_exec/candidate_probe.rs` |
| `cata_cascade_window.rs` | `src/e3d_direct/cata_cascade_window.rs` |
| `cata_closure.rs` | `src/model_domain/cata_closure.rs` |
| `cata_closure_cache.rs` | `src/model_domain/cata_closure_cache.rs` |
| `cata_dependency.rs` | `src/model_domain/cata_dependency.rs` |
| `core3d_reference.rs` | `src/runtime_exec/tests/core3d_reference.rs` |
| `cross_db_handoff.rs` | `src/fast_model/cross_db_handoff.rs` |
| `dabacon_tag_summary.rs` | `crates/aios-e3d-record/src/dabacon_tag_summary.rs` |
| `data_face_signature.rs` | `src/store_ops/data_face_signature.rs` |
| `database_writer_lock.rs` | `src/store_ops/database_writer_lock.rs` |
| `datacenter_delete_reader.rs` | `src/fast_model/datacenter_delete_reader.rs` |
| `datacenter_read_set.json` | `src/model_domain/datacenter_read_set.json` |
| `datacenter_read_set.rs` | `src/model_domain/datacenter_read_set.rs` |
| `db_file_registry.rs` | `crates/aios-e3d-record/src/db_file_registry.rs` |
| `db_generation.rs` | `crates/aios-e3d-record/src/db_generation.rs` |
| `db_manager.rs` | 已删除（全仓没有调用） |
| `db_model.rs` | `src/runtime_exec/db_manager_host.rs`（与 `tidb_manager.rs` 合并） |
| `db_tree.rs` | `src/runtime_exec/db_tree.rs` |
| `dbnum_consistency.rs` | `src/runtime_exec/dbnum_consistency.rs` |
| `dbnum_initialize.rs` | `src/runtime_exec/dbnum_initialize.rs` |
| `dbnum_state.rs` | `src/store_ops/dbnum_state.rs` |
| `dchc_change_classes.json` | `src/model_domain/dchc_change_classes.json` |
| `dictionary_change_class_attr_names.json` | `src/model_domain/dictionary_change_class_attr_names.json` |
| `digest.rs` | `src/store_ops/digest.rs` |
| `direct_pipe_catalog.rs` | `src/e3d_direct/direct_pipe_catalog.rs` |
| `direct_spec_catalog.rs` | `src/e3d_direct/direct_spec_catalog.rs` |
| `direct_store.rs` | `src/e3d_direct/direct_store.rs` |
| `direct_tree.rs` | `src/model_domain/direct_tree.rs` |
| `direct_window_replay_parity.rs` | `src/runtime_exec/tests/direct_window_replay_parity.rs` |
| `e3d_collector.rs` | `src/e3d_direct/e3d_collector.rs` |
| `e3d_tty_parity_corpus.txt` | 已删除（全仓没有引用） |
| `ele_ops.rs` | `src/e3d_direct/ele_ops.rs` |
| `element_attributes.rs` | `src/e3d_direct/element_attributes.rs` |
| `element_batch.rs` | `src/store_ops/element_batch.rs` |
| `embedded_surql.rs` | `src/store_ops/embedded_surql.rs` |
| `extract_family.rs` | `src/e3d_direct/extract_family.rs` |
| `fast_delete.rs` | `src/runtime_exec/fast_delete.rs` |
| `generation_flight.rs` | `src/model_domain/generation_flight.rs` |
| `generation_read_set.json` | `src/model_domain/generation_read_set.json` |
| `generation_root.rs` | `src/model_domain/generation_root.rs` |
| `generator_reconcile.rs` | `src/runtime_exec/generator_reconcile.rs` |
| `geom_error.rs` | `src/store_ops/geom_error.rs` |
| `group_exec.rs` | `src/model_domain/group_exec.rs` |
| `group_membership.rs` | `src/model_domain/group_membership.rs` |
| `group_write.rs` | `src/model_domain/group_write.rs` |
| `group_write_task.rs` | `src/model_domain/group_write_task.rs` |
| `helper.rs` | `src/runtime_exec/delete_helper.rs` |
| `increment_host.rs` | `src/runtime_exec/increment_host.rs` |
| `increment_manager.rs` | `src/runtime_exec/increment_manager.rs` |
| `increment_pipeline.rs` | `src/runtime_exec/increment_pipeline.rs` |
| `increment_tail.rs` | `src/model_domain/increment_tail.rs` |
| `ingest_progress.rs` | `src/runtime_exec/ingest_progress.rs` |
| `interface.rs` | 已删除（`PdmsDataInterface` 是没有有效调用的 trait） |
| `issue10_direct_add_node.rs` | `src/runtime_exec/tests/issue10_direct_add_node.rs` |
| `manual_update.rs` | `src/runtime_exec/manual_update.rs` |
| `mdb_closure.rs` | `src/e3d_direct/mdb_closure.rs` |
| `mdb_membership.rs` | `src/e3d_direct/mdb_membership.rs` |
| `mdb_memory_store.rs` | `src/e3d_direct/mdb_memory_store.rs` |
| `mdb_read_store.rs` | `src/e3d_direct/mdb_read_store.rs` |
| `mdb_route_directory.rs` | `src/e3d_direct/mdb_route_directory.rs` |
| `mesh_manager.rs` | 已删除（空壳） |
| `mesh_purge.rs` | `src/runtime_exec/mesh_purge.rs` |
| `mirror_spool.rs` | `src/e3d_direct/mirror_spool.rs` |
| `mod.rs` | `src/runtime_exec/mod.rs` |
| `model_concurrency.rs` | `src/model_domain/model_concurrency.rs` |
| `model_coverage` | `src/fast_model/model_coverage` |
| `model_dbnum_ensure.rs` | `src/runtime_exec/model_dbnum_ensure.rs` |
| `model_impact.rs` | `src/model_domain/model_impact.rs` |
| `model_read_route.rs` | `src/model_domain/model_read_route.rs` |
| `model_rebuild.rs` | `src/runtime_exec/model_rebuild.rs` |
| `model_refresh.rs` | `src/runtime_exec/model_refresh.rs` |
| `model_root_ledger.rs` | `src/model_domain/model_root_ledger.rs` |
| `model_scope_regen.rs` | `src/runtime_exec/model_scope_regen.rs` |
| `model_source.rs` | `src/fast_model/model_source.rs` |
| `model_type_scope.rs` | `src/model_domain/model_type_scope.rs` |
| `model_update_plan.rs` | `src/model_domain/model_update_plan.rs` |
| `name_diff_pure_metadata_snapshot.txt` | `src/model_domain/name_diff_pure_metadata_snapshot.txt` |
| `name_keyed_ledger.rs` | `src/fast_model/name_keyed_ledger.rs` |
| `node_generate_ingest.rs` | `src/runtime_exec/node_generate_ingest.rs` |
| `on_demand_db.rs` | `src/model_domain/on_demand_db.rs` |
| `on_demand_model.rs` | `src/runtime_exec/on_demand_model.rs` |
| `parse_error.rs` | `src/store_ops/parse_error.rs` |
| `pe_batch.rs` | `src/e3d_direct/pe_batch.rs` |
| `pe_hierarchy.rs` | `src/store_ops/pe_hierarchy.rs` |
| `persist_writer.rs` | `src/store_ops/persist_writer.rs` |
| `pipe_model_adapter.rs` | `src/e3d_direct/pipe_model_adapter.rs` |
| `plcf_flags.json` | `src/model_domain/plcf_flags.json` |
| `project_locator.rs` | `crates/aios-e3d-record/src/project_locator.rs` |
| `project_paths.rs` | `src/e3d_direct/project_paths.rs` |
| `projection_removal.rs` | `src/runtime_exec/projection_removal.rs` |
| `projection_removal_contract.rs` | `src/runtime_exec/tests/projection_removal_contract.rs` |
| `read_through.rs` | `src/e3d_direct/read_through.rs` |
| `refno_route.rs` | `crates/aios-e3d-record/src/refno_route.rs` |
| `reverse_reference.rs` | `src/model_domain/reverse_reference.rs` |
| `rigid_motion.rs` | `src/model_domain/rigid_motion.rs` |
| `room_read_through.rs` | `src/fast_model/room_sync/room_read_through.rs` |
| `room_recompute.rs` | `src/fast_model/room_sync/room_recompute.rs` |
| `room_reverse.rs` | `src/fast_model/room_sync/room_reverse.rs` |
| `sesno_range.rs` | `src/store_ops/sesno_range.rs` |
| `startup_reconcile.rs` | `src/runtime_exec/startup_reconcile.rs` |
| `storage_upgrade.rs` | `src/runtime_exec/storage_upgrade.rs` |
| `storage_version_reconcile.rs` | `src/store_ops/storage_version_reconcile.rs` |
| `structs.rs` | `src/store_ops/structs.rs` |
| `structural_connection.rs` | `src/model_domain/structural_connection.rs` |
| `sweep_log.rs` | `src/runtime_exec/sweep_log.rs` |
| `table_parity.rs` | `src/runtime_exec/tests/table_parity.rs` |
| `task_change_list.rs` | `src/fast_model/task_change_list.rs` |
| `task_effects.rs` | `src/runtime_exec/task_effects.rs` |
| `task_end.rs` | `src/runtime_exec/task_end.rs` |
| `task_history_log.rs` | `src/store_ops/task_history_log.rs` |
| `task_registry.rs` | `src/store_ops/task_registry.rs` |
| `tidb_manager.rs` | `src/runtime_exec/db_manager_host.rs`（与 `db_model.rs` 合并，死的 `impl PdmsDataInterface` 已删） |
| `tree_idx.rs` | `src/store_ops/tree_idx.rs` |
| `tx_limits.rs` | `crates/aios-increment/src/tx_limits.rs`，配置读口在 `crate::options::data_tx_limits` |
| `uda_catalog_provider.rs` | `src/e3d_direct/uda_catalog_provider.rs` |
| `uda_keys.rs` | `src/e3d_direct/uda_keys.rs` |
| `unit_geometry_snapshot.rs` | `src/fast_model/unit_geometry_snapshot.rs` |
| `unit_room_snapshot.rs` | `src/model_domain/unit_room_snapshot.rs` |
| `update_scope.rs` | `src/e3d_direct/update_scope.rs` |
| `window_landing` | `src/runtime_exec/window_landing` |
| `window_repair.rs` | `src/runtime_exec/window_repair.rs` |
| `window_root_plan.rs` | `src/fast_model/window_root_plan.rs` |
| `wnoevt_flags.json` | `src/model_domain/wnoevt_flags.json` |
| `write_state.rs` | `src/store_ops/write_state.rs` |
