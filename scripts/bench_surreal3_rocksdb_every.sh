#!/usr/bin/env bash
set -euo pipefail

BENCH_ROOT="/Users/dongpengcheng/work/plant-code/.surreal-bench"
REPO_21="/Users/dongpengcheng/work/plant-code/gen-model-bench-21"
REPO_335="/Users/dongpengcheng/work/plant-code/gen-model-surreal3"

BIN_SURREAL_21="$BENCH_ROOT/bin/surreal-2.1.4-fork"
BIN_SURREAL_335="$BENCH_ROOT/bin/surreal-3.3.5"

CLI_21="$REPO_21/target/release/surreal_perf_bench"
CLI_335="$REPO_335/target/release/surreal_perf_bench"

if [[ ! -x "$CLI_21" ]]; then
  CLI_21="$(
    cd "$REPO_21"
    cargo build --release --bin surreal_perf_bench --no-default-features --features "ws,gen_model,manifold,project_hd" --message-format=json \
      | python3 -c 'import sys,json; ex=None
for line in sys.stdin:
  try: obj=json.loads(line)
  except Exception: continue
  if obj.get("reason")=="compiler-artifact" and obj.get("target",{}).get("name")=="surreal_perf_bench": ex=obj.get("executable")
assert ex; print(ex)'
  )"
fi

if [[ ! -x "$CLI_335" ]]; then
  CLI_335="$(
    cd "$REPO_335"
    cargo build --release --bin surreal_perf_bench --no-default-features --features "ws,gen_model,manifold,project_hd" --message-format=json \
      | python3 -c 'import sys,json; ex=None
for line in sys.stdin:
  try: obj=json.loads(line)
  except Exception: continue
  if obj.get("reason")=="compiler-artifact" and obj.get("target",{}).get("name")=="surreal_perf_bench": ex=obj.get("executable")
assert ex; print(ex)'
  )"
fi

echo "Using CLI_21=$CLI_21"
echo "Using CLI_335=$CLI_335"

RES_DIR="$BENCH_ROOT/results_rocksdb_every"
DATA_DIR="$BENCH_ROOT/data_rocksdb_every"
LOG_DIR="$BENCH_ROOT/logs_rocksdb_every"
mkdir -p "$RES_DIR" "$DATA_DIR" "$LOG_DIR"

FIXTURE_DIR="$REPO_335/tests/fixtures/issues/issue-019-cross-session-parent-child-delete"

SERVER_PID=""
cleanup() {
  if [[ -n "${SERVER_PID}" ]]; then
    kill "${SERVER_PID}" 2>/dev/null || true
    wait "${SERVER_PID}" 2>/dev/null || true
    SERVER_PID=""
  fi
}
trap cleanup EXIT INT TERM

ensure_port_free() {
  local port="$1"
  if nc -z 127.0.0.1 "$port" >/dev/null 2>&1; then
    echo "ERROR: port $port is already in use before server launch" >&2
    exit 1
  fi
}

wait_port_ready() {
  local port="$1"
  local i=0
  while ! nc -z 127.0.0.1 "$port" >/dev/null 2>&1; do
    i=$((i + 1))
    if [[ "$i" -ge 150 ]]; then
      echo "ERROR: port $port did not become ready in 15s" >&2
      exit 1
    fi
    sleep 0.1
  done
}

wait_port_closed() {
  local port="$1"
  local i=0
  while nc -z 127.0.0.1 "$port" >/dev/null 2>&1; do
    i=$((i + 1))
    if [[ "$i" -ge 100 ]]; then
      echo "ERROR: port $port did not close after server stop" >&2
      exit 1
    fi
    sleep 0.1
  done
}

verify_srv_sync_log() {
  local log_file="$1"
  local pattern="$2"
  local i=0
  while ! grep -qF "$pattern" "$log_file" 2>/dev/null; do
    i=$((i + 1))
    if [[ "$i" -ge 30 ]]; then
      echo "ERROR: expected '$pattern' in $log_file, got:" >&2
      cat "$log_file" >&2 || true
      exit 1
    fi
    sleep 0.05
  done
}

run_one() {
  local group="$1"     # legacy | batch
  local round="$2"     # r1..r5 | prof
  local arm="$3"
  local profile="${4:-0}"

  local port server_bin cli_bin label mode store_uri work_repo w2_mode expected_sync_log
  local -a env_args=()
  local db_path="$DATA_DIR/${group}_${round}_${arm}"
  rm -rf "$db_path"

  case "$arm" in
    21_rocksdb_default)
      port=18021
      server_bin="$BIN_SURREAL_21"
      cli_bin="$CLI_21"
      work_repo="$REPO_21"
      label="surreal-2.1.4-fork"
      mode="rocksdb"
      w2_mode="legacy-upsert"
      expected_sync_log="Wait for disk sync acknowledgement: false"
      store_uri="rocksdb://$db_path"
      ;;
    21_rocksdb_sync)
      port=18021
      server_bin="$BIN_SURREAL_21"
      cli_bin="$CLI_21"
      work_repo="$REPO_21"
      label="surreal-2.1.4-fork"
      mode="rocksdb"
      w2_mode="legacy-upsert"
      env_args=("SURREAL_SYNC_DATA=true")
      expected_sync_log="Wait for disk sync acknowledgement: true"
      store_uri="rocksdb://$db_path"
      ;;
    335_rocksdb_opt_every)
      port=18035
      server_bin="$BIN_SURREAL_335"
      cli_bin="$CLI_335"
      work_repo="$REPO_335"
      label="surreal-3.3.5"
      mode="rocksdb"
      w2_mode="legacy-upsert"
      expected_sync_log="Sync mode: every transaction commit"
      store_uri="rocksdb://$db_path"
      ;;
    21_rocksdb_sync_batch)
      port=18021
      server_bin="$BIN_SURREAL_21"
      cli_bin="$CLI_21"
      work_repo="$REPO_21"
      label="surreal-2.1.4-fork"
      mode="rocksdb"
      w2_mode="batch-insert"
      env_args=("SURREAL_SYNC_DATA=true")
      expected_sync_log="Wait for disk sync acknowledgement: true"
      store_uri="rocksdb://$db_path"
      ;;
    335_rocksdb_opt_every_batch)
      port=18035
      server_bin="$BIN_SURREAL_335"
      cli_bin="$CLI_335"
      work_repo="$REPO_335"
      label="surreal-3.3.5"
      mode="rocksdb"
      w2_mode="batch-insert"
      expected_sync_log="Sync mode: every transaction commit"
      store_uri="rocksdb://$db_path"
      ;;
    *)
      echo "ERROR: unknown arm '$arm'" >&2
      exit 1
      ;;
  esac

  ensure_port_free "$port"
  local out_json="$RES_DIR/${group}_${round}_${arm}.json"
  local srv_log="$LOG_DIR/${group}_${round}_${arm}_server.log"

  echo "--- [${group} ${round} arm=${arm} w2=${w2_mode}] uptime: $(uptime) ---" | tee -a "$LOG_DIR/run.log"
  if [[ ${#env_args[@]} -gt 0 ]]; then
    env -u SURREAL_DATASTORE_SYNC_DATA -u SURREAL_SYNC_DATA "${env_args[@]}" "$server_bin" start --user root --pass root --bind "127.0.0.1:${port}" --allow-all "$store_uri" >"$srv_log" 2>&1 &
  else
    env -u SURREAL_DATASTORE_SYNC_DATA -u SURREAL_SYNC_DATA "$server_bin" start --user root --pass root --bind "127.0.0.1:${port}" --allow-all "$store_uri" >"$srv_log" 2>&1 &
  fi
  SERVER_PID=$!
  wait_port_ready "$port"
  verify_srv_sync_log "$srv_log" "$expected_sync_log"

  if [[ "$profile" == "1" ]]; then
    local prof_csv="$RES_DIR/profile_${arm}.csv"
    echo "ts,role,cpu,rss_kb" > "$prof_csv"
    (
      cd "$work_repo"
      "$cli_bin" \
        --endpoint "ws://127.0.0.1:${port}" \
        --ns bench \
        --db "${group}_${round}_${arm}" \
        --engine-label "$label" \
        --storage-mode "$mode" \
        --w2-mode "$w2_mode" \
        --fixture "$FIXTURE_DIR" \
        --query-iters 120 \
        --warmup-iters 10 \
        --json-out "$RES_DIR/profile_${arm}.json"
    ) &
    local cli_pid=$!
    while kill -0 "$cli_pid" 2>/dev/null; do
      local ts s_stat c_stat
      ts=$(date +%s.%N 2>/dev/null || date +%s)
      s_stat=$(ps -p "$SERVER_PID" -o %cpu=,rss= 2>/dev/null | awk '{print $1","$2}' || true)
      c_stat=$(ps -p "$cli_pid" -o %cpu=,rss= 2>/dev/null | awk '{print $1","$2}' || true)
      [[ -n "$s_stat" ]] && echo "$ts,server,$s_stat" >> "$prof_csv"
      [[ -n "$c_stat" ]] && echo "$ts,client,$c_stat" >> "$prof_csv"
      sleep 0.2
    done
    wait "$cli_pid"
  else
    (
      cd "$work_repo"
      "$cli_bin" \
        --endpoint "ws://127.0.0.1:${port}" \
        --ns bench \
        --db "${group}_${round}_${arm}" \
        --engine-label "$label" \
        --storage-mode "$mode" \
        --w2-mode "$w2_mode" \
        --fixture "$FIXTURE_DIR" \
        --query-iters 120 \
        --warmup-iters 10 \
        --json-out "$out_json"
    )
  fi

  cleanup
  wait_port_closed "$port"
  if [[ "$profile" == "1" ]]; then
    local disk_kb
    disk_kb=$(du -sk "$db_path" | awk '{print $1}')
    echo "${arm},${disk_kb}" >> "$RES_DIR/disk_usage_kb.csv"
  fi
  rm -rf "$db_path"
  sleep 0.4
}

rm -f "$RES_DIR"/legacy_*.json "$RES_DIR"/batch_*.json "$RES_DIR"/profile_* "$RES_DIR"/disk_usage_kb.csv "$RES_DIR"/summary_rocksdb_every.json "$LOG_DIR"/run.log "$LOG_DIR"/*_server.log

# 主对比：5 轮严格循环轮转（legacy-upsert 默认口径，3 臂）
LEGACY_ARMS=("21_rocksdb_default" "21_rocksdb_sync" "335_rocksdb_opt_every")
for idx in 1 2 3 4 5; do
  offset=$(( (idx - 1) % 3 ))
  for pos in 0 1 2; do
    arm="${LEGACY_ARMS[$(( (pos + offset) % 3 ))]}"
    run_one legacy "r${idx}" "$arm" 0
  done
done

# 副对比：5 轮严格循环轮转（batch-insert 同级强持久化双臂对比）
BATCH_ARMS=("21_rocksdb_sync_batch" "335_rocksdb_opt_every_batch")
for idx in 1 2 3 4 5; do
  offset=$(( (idx - 1) % 2 ))
  for pos in 0 1; do
    arm="${BATCH_ARMS[$(( (pos + offset) % 2 ))]}"
    run_one batch "r${idx}" "$arm" 0
  done
done

# 1 轮资源与落盘占用剖析
echo "arm,disk_kb" > "$RES_DIR/disk_usage_kb.csv"
for arm in "21_rocksdb_default" "21_rocksdb_sync" "335_rocksdb_opt_every" "335_rocksdb_opt_every_batch"; do
  kind="legacy"
  [[ "$arm" == *_batch ]] && kind="batch"
  run_one "$kind" "prof" "$arm" 1
done

python3 - <<'PY'
import csv, json, os, statistics
res_dir = "/Users/dongpengcheng/work/plant-code/.surreal-bench/results_rocksdb_every"
disk_map = {}
with open(os.path.join(res_dir, "disk_usage_kb.csv"), encoding="utf-8") as fp:
    for row in csv.DictReader(fp):
        disk_map[row["arm"]] = float(row["disk_kb"]) / 1024.0
prof = {}
for arm in ["21_rocksdb_default", "21_rocksdb_sync", "335_rocksdb_opt_every", "335_rocksdb_opt_every_batch"]:
    csv_path = os.path.join(res_dir, f"profile_{arm}.csv")
    srv_cpu, srv_rss, cli_cpu, cli_rss = [], [], [], []
    with open(csv_path, encoding="utf-8") as fp:
        for row in csv.DictReader(fp):
            cpu = float(row["cpu"])
            rss_mb = float(row["rss_kb"]) / 1024.0
            if row["role"] == "server":
                srv_cpu.append(cpu); srv_rss.append(rss_mb)
            else:
                cli_cpu.append(cpu); cli_rss.append(rss_mb)
    prof[arm] = {
        "samples": len(srv_cpu),
        "server_cpu_peak": max(srv_cpu, default=0.0),
        "server_cpu_med": statistics.median(srv_cpu) if srv_cpu else 0.0,
        "server_rss_peak_mb": max(srv_rss, default=0.0),
        "client_cpu_peak": max(cli_cpu, default=0.0),
        "client_cpu_med": statistics.median(cli_cpu) if cli_cpu else 0.0,
        "client_rss_peak_mb": max(cli_rss, default=0.0),
        "disk_mb": disk_map.get(arm, 0.0),
    }
with open(os.path.join(res_dir, "profile_summary.json"), "w", encoding="utf-8") as fp:
    json.dump(prof, fp, indent=2)
PY

python3 "$REPO_335/scripts/summarize_surreal3_rocksdb_every.py" "$BENCH_ROOT"
