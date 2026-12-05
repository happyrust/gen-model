#!/usr/bin/env bash
set -euo pipefail

BENCH_ROOT="/Users/dongpengcheng/work/plant-code/.surreal-bench"
REPO_21="/Users/dongpengcheng/work/plant-code/gen-model-bench-21"
REPO_335="/Users/dongpengcheng/work/plant-code/gen-model-surreal3"
REPO_402="/Users/dongpengcheng/work/plant-code/gen-model-surreal4"

BIN_SURREAL_21="$BENCH_ROOT/bin/surreal-2.1.4-fork"
BIN_SURREAL_335="$BENCH_ROOT/bin/surreal-3.3.5"
BIN_SURREAL_402="$BENCH_ROOT/bin/surreal-4.0.2"

RES_DIR="$BENCH_ROOT/results_3way"
DATA_DIR="$BENCH_ROOT/data_3way"
LOG_DIR="$BENCH_ROOT/logs_3way"
mkdir -p "$RES_DIR" "$DATA_DIR" "$LOG_DIR"

FIXTURE_DIR="$REPO_335/tests/fixtures/issues/issue-019-cross-session-parent-child-delete"

resolve_bin() {
  local repo="$1"
  (
    cd "$repo"
    cargo build --release --bin surreal_perf_bench --no-default-features --features "ws,gen_model,manifold,project_hd" --message-format=json \
      | python3 -c 'import sys,json
ex=None
for line in sys.stdin:
  try:
    obj=json.loads(line)
  except Exception:
    continue
  if obj.get("reason")=="compiler-artifact" and obj.get("target",{}).get("name")=="surreal_perf_bench":
    ex=obj.get("executable")
if not ex:
  sys.exit(1)
print(ex)'
  )
}

CLI_21="$(resolve_bin "$REPO_21")"
CLI_335="$(resolve_bin "$REPO_335")"
CLI_402="$(resolve_bin "$REPO_402")"
echo "Resolved CLI_21=$CLI_21"
echo "Resolved CLI_335=$CLI_335"
echo "Resolved CLI_402=$CLI_402"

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

run_one() {
  local kind="$1"      # disk | mem
  local round="$2"     # r1..r5 | prof
  local arm="$3"       # 21_rocksdb | 335_rocksdb | 335_surrealkv | 402_surrealkv | 21_mem | 335_mem | 402_mem
  local profile="${4:-0}"

  local port server_bin cli_bin label mode store_uri work_repo
  local db_path="$DATA_DIR/${kind}_${round}_${arm}"
  rm -rf "$db_path"

  case "$arm" in
    21_rocksdb)
      port=18021
      server_bin="$BIN_SURREAL_21"
      cli_bin="$CLI_21"
      work_repo="$REPO_21"
      label="surreal-2.1.4-fork"
      mode="rocksdb"
      store_uri="rocksdb://$db_path"
      ;;
    335_rocksdb)
      port=18035
      server_bin="$BIN_SURREAL_335"
      cli_bin="$CLI_335"
      work_repo="$REPO_335"
      label="surreal-3.3.5"
      mode="rocksdb"
      store_uri="rocksdb://$db_path"
      ;;
    335_surrealkv)
      port=18035
      server_bin="$BIN_SURREAL_335"
      cli_bin="$CLI_335"
      work_repo="$REPO_335"
      label="surreal-3.3.5"
      mode="surrealkv"
      store_uri="surrealkv://$db_path"
      ;;
    402_surrealkv)
      port=18040
      server_bin="$BIN_SURREAL_402"
      cli_bin="$CLI_402"
      work_repo="$REPO_402"
      label="surreal-4.0.2"
      mode="surrealkv"
      store_uri="surrealkv://$db_path"
      ;;
    21_mem)
      port=18021
      server_bin="$BIN_SURREAL_21"
      cli_bin="$CLI_21"
      work_repo="$REPO_21"
      label="surreal-2.1.4-fork"
      mode="memory"
      store_uri="memory"
      ;;
    335_mem)
      port=18035
      server_bin="$BIN_SURREAL_335"
      cli_bin="$CLI_335"
      work_repo="$REPO_335"
      label="surreal-3.3.5"
      mode="memory"
      store_uri="memory"
      ;;
    402_mem)
      port=18040
      server_bin="$BIN_SURREAL_402"
      cli_bin="$CLI_402"
      work_repo="$REPO_402"
      label="surreal-4.0.2"
      mode="memory"
      store_uri="memory"
      ;;
    *)
      echo "ERROR: unknown arm '$arm'" >&2
      exit 1
      ;;
  esac

  ensure_port_free "$port"
  local out_json="$RES_DIR/${kind}_${round}_${arm}.json"
  local srv_log="$LOG_DIR/${kind}_${round}_${arm}_server.log"

  echo "--- [${kind} ${round} arm=${arm} mode=${mode}] uptime: $(uptime) ---" | tee -a "$LOG_DIR/run.log"
  "$server_bin" start --user root --pass root --bind "127.0.0.1:${port}" --allow-all "$store_uri" >"$srv_log" 2>&1 &
  SERVER_PID=$!
  wait_port_ready "$port"

  if [[ "$profile" == "1" ]]; then
    local prof_csv="$RES_DIR/profile_${arm}.csv"
    echo "ts,role,cpu,rss_kb" > "$prof_csv"
    (
      cd "$work_repo"
      "$cli_bin" \
        --endpoint "ws://127.0.0.1:${port}" \
        --ns bench \
        --db "${kind}_${round}_${arm}" \
        --engine-label "$label" \
        --storage-mode "$mode" \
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
        --db "${kind}_${round}_${arm}" \
        --engine-label "$label" \
        --storage-mode "$mode" \
        --fixture "$FIXTURE_DIR" \
        --query-iters 120 \
        --warmup-iters 10 \
        --json-out "$out_json"
    )
  fi

  cleanup
  wait_port_closed "$port"
  rm -rf "$db_path"
  sleep 0.5
}

rm -f "$RES_DIR"/disk_*.json "$RES_DIR"/mem_*.json "$RES_DIR"/profile_* "$RES_DIR"/summary_3way.json "$LOG_DIR"/run.log "$LOG_DIR"/*_server.log

# 5 轮严格循环轮转落盘对比（4 臂：21_rocksdb, 335_rocksdb, 335_surrealkv, 402_surrealkv）
DISK_ARMS=("21_rocksdb" "335_rocksdb" "335_surrealkv" "402_surrealkv")
for idx in 1 2 3 4 5; do
  offset=$(( (idx - 1) % 4 ))
  for pos in 0 1 2 3; do
    arm="${DISK_ARMS[$(( (pos + offset) % 4 ))]}"
    run_one disk "r${idx}" "$arm" 0
  done
done

# 3 轮循环轮转内存对照（3 臂：21_mem, 335_mem, 402_mem）
MEM_ARMS=("21_mem" "335_mem" "402_mem")
for idx in 1 2 3; do
  offset=$(( (idx - 1) % 3 ))
  for pos in 0 1 2; do
    arm="${MEM_ARMS[$(( (pos + offset) % 3 ))]}"
    run_one mem "r${idx}" "$arm" 0
  done
done

# 1 轮独立限制因子剖析（4 臂落盘模式 ps 0.2s 采样）
for arm in "${DISK_ARMS[@]}"; do
  run_one disk "prof" "$arm" 1
done

python3 - <<'PY'
import csv, json, os, statistics
res_dir = "/Users/dongpengcheng/work/plant-code/.surreal-bench/results_3way"
prof = {}
for arm in ["21_rocksdb", "335_rocksdb", "335_surrealkv", "402_surrealkv"]:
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
    }
with open(os.path.join(res_dir, "profile_summary.json"), "w", encoding="utf-8") as fp:
    json.dump(prof, fp, indent=2)
PY

python3 "$BENCH_ROOT/summarize_3way.py" "$BENCH_ROOT"
