#!/usr/bin/env bash
set -euo pipefail

BENCH_ROOT="/Users/dongpengcheng/work/plant-code/.surreal-bench"
REPO_21="/Users/dongpengcheng/work/plant-code/gen-model-bench-21"
REPO_40="/Users/dongpengcheng/work/plant-code/gen-model-surreal4"
BIN_SURREAL_21="$BENCH_ROOT/bin/surreal-2.1.4-fork"
BIN_SURREAL_40="$BENCH_ROOT/bin/surreal-4.0.2"

RES_DIR="$BENCH_ROOT/results"
DATA_DIR="$BENCH_ROOT/data"
LOG_DIR="$BENCH_ROOT/logs"
mkdir -p "$RES_DIR" "$DATA_DIR" "$LOG_DIR"

# 通过 cargo message-format 精确定位 release 二进制，不硬编码 target-dir 哈希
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
CLI_40="$(resolve_bin "$REPO_40")"
echo "Resolved CLI_21=$CLI_21"
echo "Resolved CLI_40=$CLI_40"

SERVER_PID=""
cleanup() {
  if [[ -n "${SERVER_PID}" ]]; then
    kill "${SERVER_PID}" 2>/dev/null || true
    wait "${SERVER_PID}" 2>/dev/null || true
    SERVER_PID=""
  fi
}
trap cleanup EXIT INT TERM

wait_port() {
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

run_one() {
  local kind="$1"      # disk | mem
  local round="$2"     # r1..r5
  local arm="$3"       # 21 | 40
  local profile="${4:-0}"

  local port server_bin store_uri cli_bin label mode srv_log
  local db_path="$DATA_DIR/${kind}_${round}_${arm}"
  rm -rf "$db_path"

  if [[ "$arm" == "21" ]]; then
    port=18021
    server_bin="$BIN_SURREAL_21"
    cli_bin="$CLI_21"
    label="surreal-2.1.4-fork"
    if [[ "$kind" == "disk" ]]; then
      mode="rocksdb"
      store_uri="rocksdb://$db_path"
    else
      mode="memory"
      store_uri="memory"
    fi
  else
    port=18040
    server_bin="$BIN_SURREAL_40"
    cli_bin="$CLI_40"
    label="surreal-4.0.2"
    if [[ "$kind" == "disk" ]]; then
      mode="surrealkv"
      store_uri="surrealkv://$db_path"
    else
      mode="memory"
      store_uri="memory"
    fi
  fi

  local out_json="$RES_DIR/${kind}_${round}_${arm}.json"
  srv_log="$LOG_DIR/${kind}_${round}_${arm}_server.log"

  echo "--- [${kind} ${round} arm=${arm} mode=${mode}] uptime: $(uptime) ---" | tee -a "$LOG_DIR/run.log"
  "$server_bin" start --user root --pass root --bind "127.0.0.1:${port}" --allow-all "$store_uri" >"$srv_log" 2>&1 &
  SERVER_PID=$!
  wait_port "$port"

  if [[ "$profile" == "1" ]]; then
    local prof_csv="$RES_DIR/profile_${arm}.csv"
    echo "ts,role,cpu,rss_kb" > "$prof_csv"
    (
      cd "$REPO_40"
      "$cli_bin" \
        --endpoint "ws://127.0.0.1:${port}" \
        --ns bench \
        --db "${kind}_${round}_${arm}" \
        --engine-label "$label" \
        --storage-mode "$mode" \
        --fixture "$REPO_40/tests/fixtures/issues/issue-019-cross-session-parent-child-delete" \
        --query-iters 120 \
        --warmup-iters 10 \
        --json-out "$RES_DIR/profile_${arm}.json"
    ) &
    local cli_pid=$!
    while kill -0 "$cli_pid" 2>/dev/null; do
      local ts
      ts=$(date +%s.%N 2>/dev/null || date +%s)
      local s_stat c_stat
      s_stat=$(ps -p "$SERVER_PID" -o %cpu=,rss= 2>/dev/null | awk '{print $1","$2}' || true)
      c_stat=$(ps -p "$cli_pid" -o %cpu=,rss= 2>/dev/null | awk '{print $1","$2}' || true)
      [[ -n "$s_stat" ]] && echo "$ts,server,$s_stat" >> "$prof_csv"
      [[ -n "$c_stat" ]] && echo "$ts,client,$c_stat" >> "$prof_csv"
      sleep 0.2
    done
    wait "$cli_pid"
  else
    (
      cd "$REPO_40"
      "$cli_bin" \
        --endpoint "ws://127.0.0.1:${port}" \
        --ns bench \
        --db "${kind}_${round}_${arm}" \
        --engine-label "$label" \
        --storage-mode "$mode" \
        --fixture "$REPO_40/tests/fixtures/issues/issue-019-cross-session-parent-child-delete" \
        --query-iters 120 \
        --warmup-iters 10 \
        --json-out "$out_json"
    )
  fi

  cleanup
  rm -rf "$db_path"
  sleep 0.5
}

rm -f "$RES_DIR"/disk_*.json "$RES_DIR"/mem_*.json "$RES_DIR"/profile_* "$LOG_DIR/run.log"

# 5 轮严格 A/B 交替落盘对比（rocksdb vs surrealkv）
for idx in 1 2 3 4 5; do
  if (( idx % 2 == 1 )); then
    run_one disk "r${idx}" 21 0
    run_one disk "r${idx}" 40 0
  else
    run_one disk "r${idx}" 40 0
    run_one disk "r${idx}" 21 0
  fi
done

# 3 轮 A/B 交替内存引擎对照（memory vs memory，剥离 KV 存储差异）
for idx in 1 2 3; do
  if (( idx % 2 == 1 )); then
    run_one mem "r${idx}" 21 0
    run_one mem "r${idx}" 40 0
  else
    run_one mem "r${idx}" 40 0
    run_one mem "r${idx}" 21 0
  fi
done

# 1 轮独立限制因子剖析（落盘模式 ps 采样）
run_one disk "prof" 21 1
run_one disk "prof" 40 1

python3 - <<'PY'
import csv, glob, json, os, statistics
res_dir = "/Users/dongpengcheng/work/plant-code/.surreal-bench/results"
prof = {}
for arm in ["21", "40"]:
    csv_path = os.path.join(res_dir, f"profile_{arm}.csv")
    srv_cpu, srv_rss, cli_cpu, cli_rss = [], [], [], []
    with open(csv_path) as fp:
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
with open(os.path.join(res_dir, "profile_summary.json"), "w") as fp:
    json.dump(prof, fp, indent=2)
PY

python3 "$BENCH_ROOT/summarize.py" "$BENCH_ROOT"
