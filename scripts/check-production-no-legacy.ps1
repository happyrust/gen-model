$ErrorActionPreference = 'Stop'

$production = @(
  'crates/aios-server/src',
  'crates/aios-e3d-record/src',
  'src/lib.rs',
  'src/runtime_exec',
  'src/e3d_direct',
  'src/room/read_through.rs',
  'src/room/recompute.rs',
  'src/room/recompute',
  'src/room/reverse.rs',
  'src/model/batch_queue.rs',
  'src/model/cross_db_handoff.rs',
  'src/model/datacenter_delete_reader.rs',
  'src/model/coverage',
  'src/model/source.rs',
  'src/model/name_keyed_ledger.rs',
  'src/model/rigid_republish.rs',
  'src/model/task_change_list.rs',
  'src/model/unit_geometry_snapshot.rs',
  'src/model/window_root_plan.rs',
  'src/model/window_root_plan',
  'src/model_domain',
  'src/store_ops',
  'python/src'
)
$forbidden = 'fast_model::legacy|fast_model::mesh_generate|fast_model::gen_model|use\s+[^;]*gen_all_geos_data|process_meshes_update_db_deep\s*\(|process_meshes_by_dbnos\s*\('

# Use built-in commands on Windows runners without rg. Keep ASCII for PowerShell 5.1.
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
