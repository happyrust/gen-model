$ErrorActionPreference = 'Stop'

$production = @(
  'crates/aios-server/src',
  'crates/aios-e3d-record/src',
  'src/lib.rs',
  'src/runtime_exec',
  'src/e3d_direct',
  'src/fast_model/room_read_through.rs',
  'src/fast_model/room_recompute.rs',
  'src/fast_model/room_recompute',
  'src/fast_model/room_reverse.rs',
  'src/fast_model/batch_queue.rs',
  'src/fast_model/cross_db_handoff.rs',
  'src/fast_model/datacenter_delete_reader.rs',
  'src/fast_model/model_coverage',
  'src/fast_model/model_source.rs',
  'src/fast_model/name_keyed_ledger.rs',
  'src/fast_model/rigid_republish.rs',
  'src/fast_model/task_change_list.rs',
  'src/fast_model/unit_geometry_snapshot.rs',
  'src/fast_model/window_root_plan.rs',
  'src/fast_model/window_root_plan',
  'src/model_domain',
  'src/store_ops',
  'python/src'
)
$forbidden = 'fast_model::legacy|fast_model::mesh_generate|fast_model::gen_model|use\s+[^;]*gen_all_geos_data|process_meshes_update_db_deep\s*\(|process_meshes_by_dbnos\s*\('

# 不用 rg：GitHub 的 Windows runner 上没有它，这一步会在生产构建已经通过之后误红。
$files = foreach ($root in $production) {
  if (Test-Path -LiteralPath $root -PathType Leaf) {
    Get-Item -LiteralPath $root
  } elseif (Test-Path -LiteralPath $root -PathType Container) {
    Get-ChildItem -LiteralPath $root -Recurse -Filter *.rs -File
  } else {
    throw "production path missing: $root"
  }
}
$hits = @($files | Select-String -Pattern $forbidden)
if ($hits.Count -gt 0) {
  $hits | ForEach-Object { '{0}:{1}:{2}' -f $_.Path, $_.LineNumber, $_.Line.Trim() }
  throw 'production source references legacy model generation'
}
'PRODUCTION_LEGACY_SCAN_OK'
exit 0
