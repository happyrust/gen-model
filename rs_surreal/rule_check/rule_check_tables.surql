-- ============================================================================
-- 规则校验持久化域 · 表与索引（首启自动执行）
--
-- 执行方：`src/spatial/rule_check/store.rs::ensure_rule_check_schema`
-- （`include_str!` 冻进二进制，进程内 OnceCell 只跑一次，幂等可重试）。
--
-- 设计约束：
--   1. 一律 SCHEMALESS + 显式 DEFINE TABLE IF NOT EXISTS，字段随版本平滑演进。
--   2. `idx_rule_check_runs_run_id` 为 UNIQUE，防并发/重试写重主记录。
--   3. 针对锁定 SurrealDB 2.1.4 fork：分页读一律外包内层子查询 + `id` 平手键，
--      计数走 `array::len((SELECT VALUE id ...))` 避开未索引 AND + GROUP ALL 陷阱。
-- ============================================================================

DEFINE TABLE IF NOT EXISTS rule_check_runs SCHEMALESS;
DEFINE TABLE IF NOT EXISTS rule_check_findings SCHEMALESS;

DEFINE INDEX IF NOT EXISTS idx_rule_check_runs_run_id ON TABLE rule_check_runs FIELDS run_id UNIQUE;
DEFINE INDEX IF NOT EXISTS idx_rule_check_runs_created_at ON TABLE rule_check_runs FIELDS created_at;
DEFINE INDEX IF NOT EXISTS idx_rule_check_runs_status ON TABLE rule_check_runs FIELDS status;

DEFINE INDEX IF NOT EXISTS idx_rule_check_findings_run_id ON TABLE rule_check_findings FIELDS run_id;
DEFINE INDEX IF NOT EXISTS idx_rule_check_findings_run_seq ON TABLE rule_check_findings FIELDS run_id, seq;
DEFINE INDEX IF NOT EXISTS idx_rule_check_findings_run_rule ON TABLE rule_check_findings FIELDS run_id, rule_id;
DEFINE INDEX IF NOT EXISTS idx_rule_check_findings_run_engine ON TABLE rule_check_findings FIELDS run_id, engine;
DEFINE INDEX IF NOT EXISTS idx_rule_check_findings_fingerprint ON TABLE rule_check_findings FIELDS fingerprint;

DEFINE TABLE IF NOT EXISTS rule_check_waivers SCHEMALESS;
DEFINE INDEX IF NOT EXISTS idx_rule_check_waivers_fingerprint ON TABLE rule_check_waivers FIELDS fingerprint UNIQUE;
DEFINE INDEX IF NOT EXISTS idx_rule_check_waivers_status ON TABLE rule_check_waivers FIELDS status;
DEFINE INDEX IF NOT EXISTS idx_rule_check_waivers_rule_id ON TABLE rule_check_waivers FIELDS rule_id;

DEFINE TABLE IF NOT EXISTS rule_check_waiver_audit SCHEMALESS;
DEFINE INDEX IF NOT EXISTS idx_rule_check_waiver_audit_fp ON TABLE rule_check_waiver_audit FIELDS fingerprint;

DEFINE TABLE IF NOT EXISTS rule_check_packs SCHEMALESS;
DEFINE INDEX IF NOT EXISTS idx_rule_check_packs_project_rev ON TABLE rule_check_packs FIELDS project, revision UNIQUE;
DEFINE INDEX IF NOT EXISTS idx_rule_check_packs_project_active ON TABLE rule_check_packs FIELDS project, active;
