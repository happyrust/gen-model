#!/usr/bin/env bash
# stack.sh 的函数级测试：不起任何服务，只查纯逻辑——配置的读法和报错、参数和退出码、改后端配置模板、
# 必备数据的归类、认进程用的启动时刻。起停服务的部分要在有程序的机器上实跑，不在这里。
#
# 用法：tests/run.sh        jq 用环境变量 JQ 指的那个；没指就用 PATH 里的。要在 Linux 上跑（读 /proc）。
# 退出码：0 全过；1 有没过的。

set -u
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
STACK="$HERE/../stack.sh"
JQ_FOR_TEST="${JQ:-$(command -v jq || true)}"
[[ -n "$JQ_FOR_TEST" && -x "$JQ_FOR_TEST" ]] || { echo '要有 jq：设环境变量 JQ，或者装到 PATH 里' >&2; exit 1; }

# 只把函数装进来，不执行命令。
source "$STACK" __lib
JQ="$JQ_FOR_TEST"

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

passed=0; failed=0
check() {    # 名字 期望 实际：要完全相等
    if [[ "$2" == "$3" ]]; then passed=$(( passed + 1 )); else failed=$(( failed + 1 )); printf '✗ %s\n    要：%s\n    得：%s\n' "$1" "$2" "$3"; fi
}
contains() { # 名字 片段 实际：实际里要有这个片段
    if [[ "$3" == *"$2"* ]]; then passed=$(( passed + 1 )); else failed=$(( failed + 1 )); printf '✗ %s\n    要有：%s\n    得：%s\n' "$1" "$2" "$3"; fi
}
# 当命令跑一次入口，输出（含报错）在 OUT，退出码在 CODE。
run_stack() { OUT=$(bash "$STACK" "$@" 2>&1); CODE=$?; }

# ─────────────────────────── 配置的读法 ───────────────────────────

cat >"$WORK/ok.toml" <<'TOML'
# 注释
[project]
e3d_root = "/data/e3d"   # 行尾注释
name = 'A B'
code = 1516
[guard]
protect_ports = [8009, 8022]
flag = true
path = "C:\\x\\y"
hash = "a#b"
TOML
want=$'SEC\t2\tproject\nKV\t3\tproject\te3d_root\tstring\t/data/e3d\nKV\t4\tproject\tname\tstring\tA B\nKV\t5\tproject\tcode\tint\t1516\nSEC\t6\tguard\nKV\t7\tguard\tprotect_ports\tarray\t8009 8022\nKV\t8\tguard\tflag\tbool\ttrue\nKV\t9\tguard\tpath\tstring\tC:\\x\\y\nKV\t10\tguard\thash\tstring\ta#b'
check '读配置：节、字符串、整数、布尔、数组、转义、引号里的井号' "$want" "$(parse_toml "$WORK/ok.toml")"

printf 'foo\n' >"$WORK/e1.toml";                 contains '既不是节也不是键值：报第 1 行' $'ERR\t1\t' "$(parse_toml "$WORK/e1.toml")"
printf '# x\na = 1\n' >"$WORK/e2.toml";          contains '键写在所有节前面：报第 2 行' $'ERR\t2\t' "$(parse_toml "$WORK/e2.toml")"
printf '[s]\nk = abc\n' >"$WORK/e3.toml";        contains '字符串没加引号：报第 2 行' $'ERR\t2\t' "$(parse_toml "$WORK/e3.toml")"
printf '[s]\n\nk = """x\n' >"$WORK/e4.toml";    contains '多行字符串：报第 3 行' $'ERR\t3\t' "$(parse_toml "$WORK/e4.toml")"
printf '[s]\nk =\n' >"$WORK/e5.toml";            contains '等号后面没有值：报第 2 行' $'ERR\t2\t' "$(parse_toml "$WORK/e5.toml")"

# ─────────────────────────── 参数和退出码（整条命令跑） ───────────────────────────

run_stack help;                 check 'help 退出码 0' 0 "$CODE"; contains 'help 里有单个服务的命令' 'start <服务>' "$OUT"
run_stack;                      check '不带命令就是 help' 0 "$CODE"
run_stack bogus;                check '不认识的命令：退出码 2' 2 "$CODE"; contains '不认识的命令：说出来' '不认识的命令「bogus」' "$OUT"
run_stack init;                 check 'init 不带库号：退出码 2' 2 "$CODE"; contains 'init 不带库号：提示用法' '要初始化哪几个库' "$OUT"
run_stack init abc;             check 'init 非正整数库号：退出码 2' 2 "$CODE"; contains 'init 非正整数库号：报不认识参数' '不认识的参数：abc' "$OUT"
run_stack watch;                check 'watch 还没有：退出码 2' 2 "$CODE"; contains 'watch 还没有：说出来' '还没有「watch」' "$OUT"
run_stack start;                check 'start 不带服务名：退出码 2' 2 "$CODE"; contains 'start 不带服务名：说出来' '后面要跟一个服务名' "$OUT"
run_stack stop nope;            check '不认识的服务名：退出码 2' 2 "$CODE"; contains '不认识的服务名：说出来' '不认识的服务名「nope」' "$OUT"
run_stack restart rs-server -Config "$WORK/missing.toml"; check 'rs-server 服务名被接受（缺配置报退出码 2）' 2 "$CODE"; contains 'rs-server 缺配置提示' '找不到配置文件' "$OUT"
run_stack up backend;           check 'up 后面多了东西：退出码 2' 2 "$CODE"; contains 'up 后面多了东西：说出来' '不认识的参数：backend' "$OUT"
run_stack status -Bogus;        check '不认识的参数：退出码 2' 2 "$CODE"
run_stack doctor -Config "$WORK/missing.toml"; check '配置文件不在：退出码 2' 2 "$CODE"; contains '配置文件不在：说出来' '找不到配置文件' "$OUT"

# 一份能读过的配置，下面每次改坏一处。
cat >"$WORK/base.toml" <<'TOML'
[project]
e3d_root = "/nonexistent/e3d"
name = "P"
code = 1516
e3d_version = "e3d31"
[database]
exe = "bin/surreal"
port = 8009
[backend]
exe = "bin/aios-database"
port = 8022
config_template = "config/DbOption.factory.toml"
resource_dir = "resource"
schema_root = "schema"
[rs_server]
enabled = false
[frontend]
kind = "nginx"
exe = "bin/nginx/nginx"
root = "www"
port = 3100
TOML
bad_config() {   # 名字 sed 改法 输出里要有的片段
    sed -e "$2" "$WORK/base.toml" >"$WORK/bad.toml"
    run_stack doctor -Config "$WORK/bad.toml"
    check "$1：退出码 2" 2 "$CODE"
    contains "$1：说出来" "$3" "$OUT"
}
bad_config '不认识的节' 's/^\[rs_server\]/[nope]/' '配置第 15 行：不认识「nope」这一节'
bad_config '不认识的键' 's/^name = "P"/nmae = "P"/' '配置第 3 行：[project] 里有不认识的键「nmae」'
bad_config '缺必填的键' '/^e3d_root/d' '配置里缺 [project] e3d_root'
bad_config '端口写成了字符串' 's/^port = 8009/port = "8009"/' '[database] port 要写成整数'
bad_config 'E3D 版本不认识' 's/e3d31/e3d99/' 'e3d_version 只能是 e3d31 或 e3d210'
bad_config '开着 rs-server 但缺必填项' 's/^enabled = false/enabled = true/' '配置里缺 [rs_server] exe'
bad_config '前端不是 nginx' 's/^kind = "nginx"/kind = "vite-dev"/' '只支持 [frontend] kind = "nginx"'
bad_config '值没加引号' 's/^name = "P"/name = P/' '配置第 3 行：'

# 能读过的配置：doctor 走到预检，程序不在，逐条报，退出码 2。入口先找运行目录里的 bin/jq，这里放一个。
mkdir -p "$WORK/bin"; ln -s "$JQ_FOR_TEST" "$WORK/bin/jq"
run_stack doctor -Config "$WORK/base.toml"
check '程序不在：doctor 退出码 2' 2 "$CODE"
contains '程序不在：点出是哪个' '数据库程序不在' "$OUT"
contains '程序不在：最后有总结' '处要先解决' "$OUT"

# 第一次运行：目录里只有 stack.default.toml。up 照它生成 stack.toml 然后停下；别的命令只提示。
mkdir "$WORK/first"; cp "$WORK/base.toml" "$WORK/first/stack.default.toml"
OUT=$(cd "$WORK/first" && bash "$STACK" status 2>&1); CODE=$?
check '还没有 stack.toml 时 status：退出码 2' 2 "$CODE"; check '还没有 stack.toml 时 status：不生成' no "$([[ -f "$WORK/first/stack.toml" ]] && echo yes || echo no)"
OUT=$(cd "$WORK/first" && bash "$STACK" up 2>&1); CODE=$?
check '第一次 up：退出码 2' 2 "$CODE"; contains '第一次 up：说清楚' '第一次运行' "$OUT"
check '第一次 up：生成的 stack.toml 和缺省配置一样' yes "$(cmp -s "$WORK/first/stack.toml" "$WORK/first/stack.default.toml" && echo yes || echo no)"
check '第一次 up：不建运行目录' no "$([[ -e "$WORK/first/run" || -e "$WORK/first/logs" ]] && echo yes || echo no)"

# ─────────────────────────── 改后端配置模板 ───────────────────────────

cat >"$WORK/opt.toml" <<'TOML'
# 模板
project_path = "old"   # 留着这句
v_port = "8009"
flag = false
[section]
project_path = "inside"
TOML
toml_top_set "$WORK/opt.toml" project_path string '/data/e3d'
toml_top_set "$WORK/opt.toml" v_port int 18009
toml_top_set "$WORK/opt.toml" flag bool true
toml_top_set "$WORK/opt.toml" newkey int 5
toml_top_set "$WORK/opt.toml" watch array '7997 8000'
want=$'# 模板\nproject_path = "/data/e3d"   # 留着这句\nv_port = "18009"\nflag = true\nnewkey = 5\nwatch = [7997, 8000]\n[section]\nproject_path = "inside"'
check '改模板：换值留注释、带引号的数字继续带引号、新键插在第一个节前面、节里的同名键不动' "$want" "$(cat "$WORK/opt.toml")"
check '读模板：取引号里的值' '/data/e3d' "$(toml_top_get "$WORK/opt.toml" project_path)"
check '读模板：带引号的数字' '18009' "$(toml_top_get "$WORK/opt.toml" v_port)"
check '读模板：只看第一个节之前' '' "$(toml_top_get "$WORK/opt.toml" nothere)"

# ─────────────────────────── 必备数据的归类 ───────────────────────────

essential_kind ''
check '必备数据：后端没应答' 'unknown|后端没有应答|null' "$E_KIND|$E_TEXT|$E_JSON"
essential_ok; check '必备数据：问不到不算过' 1 "$?"

essential_kind '{"status":"ok","mode":"setup"}'
check '必备数据：设置模式' 'setup|null' "$E_KIND|$E_JSON"
essential_ok; check '必备数据：设置模式不拦' 0 "$?"

essential_kind '{"status":"ok","sul_db":{"connected":true}}'
check '必备数据：老后端没有这一格' 'absent|null' "$E_KIND|$E_JSON"
essential_ok; check '必备数据：老后端不拦' 0 "$?"
essential_kind '{"essential_data":null}'
check '必备数据：这一格是 null 也算没有' 'absent' "$E_KIND"

essential_kind '{"essential_data":{"verdict":"ready","total":6,"reached":6,"failed":0,"behind":0,"libraries":[
  {"dbnum":1,"db_type":"SYST","file":"sys001","target_sesno":12,"file_sesno":12,"applied_sesno":12,"state":"current","attempts":1,"reason":null},
  null,
  {"dbnum":"2","db_type":"DICT","file":"dic002","target_sesno":"7","file_sesno":7,"applied_sesno":7,"state":"current"}]}}'
check '必备数据：全部入库' 'ready|6 个库都入到了文件的最新会话（SYST 1 到会话 12）|' "$E_KIND|$E_TEXT|$E_OPEN"
essential_ok; check '必备数据：全部入库算过' 0 "$?"
check '必备数据：给 status -Json 的那一节' 'ready|true|6|6|2|2|7|' "$(printf '%s' "$E_JSON" | "$JQ" -r '[.verdict, .ok, .total, .reached, (.libraries | length), .libraries[1].dbnum, .libraries[1].target_sesno, .libraries[1].reason] | map(tostring) | join("|")')"

essential_kind '{"essential_data":{"verdict":"ready","total":6,"reached":6,"behind":2,"libraries":[]}}'
contains '必备数据：启动之后又有新会话的不算没入库' '其中 2 个启动之后文件又有新会话' "$E_TEXT"
check '必备数据：没有 SYST 就不带水位那半句' '6 个库都入到了文件的最新会话；其中 2 个启动之后文件又有新会话，还没跟上（增量同步关着就停在这，不算没入库）' "$E_TEXT"

essential_kind '{"essential_data":{"verdict":"loading","total":0}}'
check '必备数据：还没扫完' 'loading|还在入库：后端还没扫完工程目录' "$E_KIND|$E_TEXT"
essential_ok; check '必备数据：还在入库不算过' 1 "$?"
essential_kind '{"essential_data":{"verdict":"loading","total":6,"reached":2,"libraries":[{"dbnum":3,"db_type":"COMM","state":"running","target_sesno":5,"applied_sesno":0},{"dbnum":4,"db_type":"MISC","state":"queued","target_sesno":0}]}}'
check '必备数据：入到一半' '还在入库：6 个库里到了 2 个' "$E_TEXT"
check '必备数据：还没到位的库逐个列' $'COMM 3：正在入库，库里到会话 0，要到 5\nMISC 4：在排队，库里到会话 0，要到哪个会话还不知道（文件没读出来）' "$E_OPEN"

essential_kind '{"essential_data":{"verdict":"failed","reason":"有 1 个库没入成","total":6,"reached":5,"failed":1,"libraries":[
  {"dbnum":1,"db_type":"SYST","state":"current","applied_sesno":12,"target_sesno":12},
  {"dbnum":2,"db_type":"DICT","file":"dic002","state":"failed","applied_sesno":4,"target_sesno":9,"attempts":3,"reason":"磁盘满"},
  {"dbnum":5,"db_type":"GLB","state":"behind","applied_sesno":2,"target_sesno":3}]}}'
check '必备数据：没有全部入库' 'failed|没有全部入库：6 个库里到了 5 个|有 1 个库没入成' "$E_KIND|$E_TEXT|$E_REASON"
check '必备数据：只列没到位的，跟不上的不算' 'DICT 2（dic002）：入库失败，库里到会话 4，要到 9，试过 3 次；磁盘满' "$E_OPEN"
check '必备数据：没入成时 ok 是 false' 'failed|false|1' "$(printf '%s' "$E_JSON" | "$JQ" -r '[.verdict, .ok, .failed] | map(tostring) | join("|")')"
essential_ok; check '必备数据：没入成不算过' 1 "$?"

essential_kind '{"essential_data":{"verdict":"off","reason":"数据直接读库文件"}}'
check '必备数据：这种形态不入库' 'off|这种形态不入库（数据直接读库文件）|true' "$E_KIND|$E_TEXT|$(printf '%s' "$E_JSON" | "$JQ" -r '.ok')"
essential_ok; check '必备数据：不适用不拦' 0 "$?"

essential_kind '{"essential_data":{"verdict":"weird"}}'
check '必备数据：结论不认识' 'unknown|后端报的结论不认识（essential_data.verdict = 「weird」）|null' "$E_KIND|$E_TEXT|$E_JSON"

# 没到位的库超过 12 个时只列 12 个，再说还有几个。
many=$("$JQ" -nc '{essential_data: {verdict: "failed", total: 15, reached: 0, libraries: [range(1; 16) | {dbnum: ., db_type: "X", state: "failed", target_sesno: 1}]}}')
essential_kind "$many"
listed=$(show_essential_open '  ')
check '必备数据：最多列 12 个再加一行总计' 13 "$(printf '%s\n' "$listed" | grep -c '')"
contains '必备数据：说还有几个' '还有 3 个' "$listed"

# ─────────────────────────── 认进程 ───────────────────────────

me=$$
proc_alive "$me"; check '进程：自己活着' 0 "$?"
ticks=$(proc_start_ticks "$me")
check '进程：启动时刻是 .NET ticks（18 位数）' 18 "${#ticks}"
same_start "$ticks" "$me"; check '进程：记下的启动时刻对得上' 0 "$?"
same_start $(( ticks + 15000000 )) "$me"; check '进程：差 1.5 秒以内算同一个' 0 "$?"
same_start $(( ticks - 600000000 )) "$me"; check '进程：差 60 秒就不是同一个（进程号被复用）' 1 "$?"
proc_alive 4194999; check '进程：不存在的进程号不算活着' 1 "$?"
check '进程：程序路径是真实路径' "$(readlink -f "$(command -v bash)")" "$(proc_exe "$me")"

# ─────────────────────────── 零碎 ───────────────────────────

check '截短：超长的截掉加省略号' 'abc …' "$(limit_text abcdef 3)"
check '截短：不超长的原样' 'abc' "$(limit_text abc 3)"
check '补空格：汉字占两格' '服务  |' "$(pad 服务 6)|"
check '补空格：超宽时至少留一个空格' '服务 |' "$(pad 服务 2)|"
ROOT=/opt/stack
under_root /opt/stack/bin/x; check '在运行目录下面' 0 "$?"
under_root /opt/stack2/bin/x; check '名字只是开头相同的目录不算' 1 "$?"

# ─────────────────────────── 低内存与无交换区自动配额 ───────────────────────────

LOGS_DIR="$WORK/logs"; TMP_DIR="$WORK/tmp"; PRIVATE_TEMP=false
BACKEND_EXE=/opt/stack/bin/aios-database; BACKEND_WORK=/opt/stack/work/backend
BACKEND_CONFIG=/opt/stack/work/backend/DbOption.toml; BACKEND_SCHEMA=/opt/stack/schema; BACKEND_PLANT_UI=/opt/stack/web

cat >"$WORK/mem-15g-noswap" <<'MEM'
MemTotal:       15810012 kB
MemAvailable:    6291456 kB
SwapTotal:             0 kB
MEM
cat >"$WORK/mem-16g-swap" <<'MEM'
MemTotal:       16777216 kB
MemAvailable:   12582912 kB
SwapTotal:       8388608 kB
MEM
cat >"$WORK/mem-64g-swap" <<'MEM'
MemTotal:       67108864 kB
MemAvailable:   50331648 kB
SwapTotal:      16777216 kB
MEM

CFG=()
STACK_MEMINFO_FILE="$WORK/mem-15g-noswap" service_spec backend
env_blob=$(printf '%s\n' "${SPEC_ENV[@]}")
contains '低内存无 swap：自动注入 RAYON_NUM_THREADS=2' 'RAYON_NUM_THREADS=2' "$env_blob"
contains '低内存无 swap：自动注入 MALLOC_ARENA_MAX=2' 'MALLOC_ARENA_MAX=2' "$env_blob"
contains '低内存无 swap：自动注入 AIOS_MODEL_READ_CONNECTIONS=2' 'AIOS_MODEL_READ_CONNECTIONS=2' "$env_blob"
contains '低内存无 swap：提示含内存与无交换区原因' '物理内存 15.1 GB，无交换区' "$AUTO_MEM_NOTE"

CFG=([backend.env.RAYON_NUM_THREADS]=6)
STACK_MEMINFO_FILE="$WORK/mem-16g-swap" service_spec backend
env_blob=$(printf '%s\n' "${SPEC_ENV[@]}")
check '用户覆盖单个键：RAYON_NUM_THREADS 只出现一次且取用户值' 'RAYON_NUM_THREADS=6' "$(printf '%s\n' "$env_blob" | grep '^RAYON_NUM_THREADS=')"
contains '用户覆盖单个键：未覆盖的键仍自动注入' 'MALLOC_ARENA_MAX=2' "$env_blob"
check '用户覆盖单个键：提示只列自动注入的两个键' '低内存/无交换区保护（物理内存 16.0 GB）：自动设 MALLOC_ARENA_MAX=2 AIOS_MODEL_READ_CONNECTIONS=2（可在 [backend.env] 覆盖）' "$AUTO_MEM_NOTE"

CFG=([backend.env.RAYON_NUM_THREADS]=8 [backend.env.MALLOC_ARENA_MAX]=4 [backend.env.AIOS_MODEL_READ_CONNECTIONS]=6)
STACK_MEMINFO_FILE="$WORK/mem-15g-noswap" service_spec backend
check '用户显式配齐三项：不再输出自动保护提示' '' "$AUTO_MEM_NOTE"

CFG=()
STACK_MEMINFO_FILE="$WORK/mem-64g-swap" service_spec backend
env_blob=$(printf '%s\n' "${SPEC_ENV[@]}")
check '大内存有交换区：不注入自动配额' '' "$(printf '%s\n' "$env_blob" | grep -E '^(RAYON_NUM_THREADS|MALLOC_ARENA_MAX|AIOS_MODEL_READ_CONNECTIONS)=' || true)"
check '大内存有交换区：无自动保护提示' '' "$AUTO_MEM_NOTE"

# ─────────────────────────── 房间模型、库版本、rooms-rebuild 与 init ───────────────────────────

room_kind '{"queue_paused":true,"room_build":{"resident":{"status":"ready","phase":"complete","generation":"g1","rooms":215,"panels_ready":230,"registered_panels":230,"problems":[],"progress":{"phase":"idle","edge_recompute_in_flight":false,"dbnums_done":29,"dbnums_total":29,"panels_done":230,"panels_total":230}},"alignment_debt":{"owed_dbnums":[{"dbnum":7997}]},"reinit":{"state":"succeeded","stage":"done","started_at":"2026-11-30T10:00:00.123456Z","duration_ms":166000,"clear_committed":true,"generate":{"rooms":215,"panels":230,"funnel":{"candidates":63632,"keyword_hits":420,"compliant":215}},"recompute":{"targets":29,"failed":0,"libraries":[]}}}}'
check '房间状态：就绪字段与欠账库解析正确' 'true|ready|215|230/230|7997|true|true' "$R_PRESENT|$R_STATUS|$R_ROOMS|$R_PANELS_READY/$R_PANELS_TOTAL|$R_OWED|$R_QUEUE_PAUSED|$R_REINIT_KNOWN"
check '房间 JSON：12 个字段与 stack.ps1 对齐' 'ready|215|230|230|false|[7997]' "$(printf '%s' "$R_JSON" | "$JQ" -r '[.status, .rooms, .panels_ready, .registered_panels, .edge_recompute_in_flight, (.owed_dbnums | tojson)] | map(tostring) | join("|")')"
check '房间重建结果摘要：千分位与分秒格式对齐' '215 间房、230 块面板、重算 29 个库、用时 2 分 46 秒' "$(format_reinit_result "$R_REINIT_JSON")"

room_kind '{"room_build":{"resident":{"status":"loading","phase":"complete","progress":{"phase":"panel-generate","panels_done":80,"panels_total":230,"edge_recompute_in_flight":false}}}}'
check '房间重建阶段：panel-generate 带面板进度' 'panel-generate 面板 80/230' "$(format_room_stage '')"

fail_rec='{"state":"failed","error":"磁盘空间不足","cleared":true,"libraries_failed":2,"failed_libraries":["7997（写入失败）","8000"],"startup_error":""}'
contains '房间重建失败摘要：包含原因、失败库与自动补齐提示' '房间模型重建失败：磁盘空间不足。没算成的库：7997（写入失败）、8000。房间数据已经清掉、没有补齐。' "$(format_reinit_failure "$fail_rec")"

storage_version_kind '{"storage_version":{"caught_up":true,"stored":7,"expected":7},"initialization":{"model_ready":true,"status":"ready"}}'
check '库版本：一致为 ok' 'ok|true|库里的版本记录：7；程序要的：7' "$SV_KIND|$SV_CAUGHT_UP|$SV_TEXT"

storage_version_kind '{"storage_version":{"caught_up":false,"stored":null,"expected":7},"initialization":{"model_ready":false,"status":"ready"},"room_build":{"resident":{"status":"blocked","reason":"缺房间配置"}}}'
check '库版本：房间被挡时改判为 room-blocked' 'room-blocked' "$SV_KIND"
contains '库版本：room-blocked 原因带出' '房间参照模型初始化未通过（缺房间配置）' "$SV_TEXT"

storage_version_kind '{"storage_version":{"caught_up":false,"stored":null,"expected":7},"initialization":{"model_ready":false,"status":"discovering"},"room_build":{"resident":{"status":"loading","phase":"source-snapshot"}}}'
check '库版本：房间加载中改判为 room-loading' 'room-loading' "$SV_KIND"

# 用假 HTTP 验证 cmd_init（暂停队列时自动恢复出队、完成后暂停回去；有缺口未带 -AllowDegradedRooms 拒绝）与 cmd_rooms_rebuild
PROJECT_FOLDER='AvevaMarineSample'; PROTECT_PORTS=''; BACKEND_PORT=28022; BACKEND_URL='http://127.0.0.1:28022'
T_STORAGE_VER=10; T_INIT=10; LOG_FILE=''
POST_CALLS=()
MOCK_MODE=degraded
eval "$(declare -f service_health | sed '1s/^service_health/real_service_health/')"
service_health() { H_OK=1; H_REASON=''; H_JSON='{"status":"ok","mode":"normal"}'; return 0; }
http_get() {
    HTTP_STATUS=200; HTTP_ERROR=''
    case "$1" in
        */api/v1/dbnums)
            if [[ "$MOCK_MODE" == init_ok_done ]]; then
                HTTP_BODY='{"dbnums":[{"dbnum":7997,"initialized":true,"applied_sesno":12,"file_latest_sesno":12,"model_verdict":"ok","model_source":"db"}]}'
            else
                HTTP_BODY='{"dbnums":[{"dbnum":7997,"initialized":false,"applied_sesno":0,"file_latest_sesno":12,"model_verdict":"missing","model_source":"direct"}]}'
            fi ;;
        */api/v1/health)
            if [[ "$MOCK_MODE" == degraded ]]; then
                HTTP_BODY='{"status":"ok","queue_paused":true,"room_build":{"resident":{"status":"degraded","rooms":210,"panels_ready":220,"registered_panels":230,"problems":["库 8001 缺面板"]}}}'
            elif [[ "$MOCK_MODE" == rebuild_lost ]]; then
                HTTP_BODY='{"status":"ok","room_build":{"resident":{"status":"ready","rooms":215,"panels_ready":230,"registered_panels":230},"reinit":null}}'
            else
                HTTP_BODY='{"status":"ok","queue_paused":true,"model_cache":{"write_behind":{"pending_unique_roots":0}},"room_build":{"resident":{"status":"ready","generation":"g2","rooms":215,"panels_ready":230,"registered_panels":230,"problems":[]},"alignment_debt":{"owed_dbnums":[]},"reinit":{"state":"succeeded","stage":"done","started_at":"2026-11-30T11:00:00Z","duration_ms":2000,"clear_committed":true,"generate":{"rooms":215,"panels":230},"recompute":{"targets":2,"failed":0,"libraries":[]}}}}'
            fi ;;
        */api/v1/queue) HTTP_BODY='{"rows":[]}' ;;
        */api/v1/tasks*) HTTP_BODY='{"tasks":[]}' ;;
    esac
    return 0
}
http_post() {
    POST_CALLS+=("$1|$2")
    HTTP_STATUS=200; HTTP_ERROR=''; HTTP_BODY='{"enqueued":[{"dbnum":7997}],"blocked":[],"warnings":[]}'
    [[ "$1" == */api/v1/update/execute ]] && MOCK_MODE=init_ok_done
    return 0
}

OUT=$( ( MOCK_MODE=degraded; cmd_init false 7997 ) 2>&1 ); CODE=$?
check 'cmd_init：房间有缺口未加 -AllowDegradedRooms 时退出码 4' 4 "$CODE"
contains 'cmd_init：提示加 -AllowDegradedRooms' '-AllowDegradedRooms' "$OUT"

POST_CALLS=(); MOCK_MODE=init_ok
cmd_init false 7997 >/dev/null
check 'cmd_init：暂停队列先 resume、调 execute、完成后再 pause' $'http://127.0.0.1:28022/api/v1/queue/resume|{}\nhttp://127.0.0.1:28022/api/v1/update/execute|{"project":"AvevaMarineSample","dbnums":[7997]}\nhttp://127.0.0.1:28022/api/v1/queue/pause|{}' "$(printf '%s\n' "${POST_CALLS[@]}")"

MOCK_MODE=init_ok
OUT=$( ( cmd_rooms_rebuild ) 2>&1 ); CODE=$?
check 'cmd_rooms_rebuild：回执成功退出码 0' 0 "$CODE"
contains 'cmd_rooms_rebuild：输出房间就绪与统计' '215 间房、230 块面板、重算 2 个库' "$OUT"

OUT=$( ( sleep() { :; }; service_health() { H_OK=1; H_JSON='{"status":"ok","room_build":{"resident":{"status":"ready"},"reinit":null}}'; return 0; }; MOCK_MODE=rebuild_lost; cmd_rooms_rebuild ) 2>&1 ); CODE=$?
check 'cmd_rooms_rebuild：答应重建后回执丢失满 3 次判中断退出码 4' 4 "$CODE"
contains 'cmd_rooms_rebuild：回执丢失说明中断原因' '查不到这一趟的回执' "$OUT"

OUT=$( (
    http_get() { HTTP_STATUS=200; HTTP_ERROR=''; case "$1" in */api/v1/dbnums) HTTP_BODY='{"dbnums":[{"dbnum":6003,"initialized":false}]}' ;; *) HTTP_BODY='{"status":"ok","queue_paused":false,"room_build":{"resident":{"status":"ready","rooms":215,"panels_ready":230,"registered_panels":230}}}' ;; esac; return 0; }
    http_post() { HTTP_STATUS=200; HTTP_ERROR=''; HTTP_BODY='{"enqueued":[],"blocked":[],"warnings":["dbnum=6003: 在执行范围内，但本次扫描没有找到它的候选文件，没有可入队的批次"]}'; return 0; }
    cmd_init false 6003
) 2>&1 ); CODE=$?
check 'cmd_init：后端报没有可入队的批次时立即退出码 4 不死等' 4 "$CODE"
contains 'cmd_init：报没有入队' '没有入队' "$OUT"
eval "$(declare -f real_service_health | sed '1s/^real_service_health/service_health/')"

# ─────────────────────────── rs-server 配置生成、环境变量与健康检查 ───────────────────────────

RS_TEST_ROOT="$WORK/rs-site"
mkdir -p "$RS_TEST_ROOT/work/backend" "$RS_TEST_ROOT/rs-server/resource/surreal" "$RS_TEST_ROOT/rs-server/assets" "$RS_TEST_ROOT/rs-server/web/pkg"
printf 'SELECT 1;\n' >"$RS_TEST_ROOT/rs-server/resource/surreal/fn_query_room_code.surql"
printf '// plant-ui\n' >"$RS_TEST_ROOT/rs-server/web/pkg/rs-plant.js"
cat >"$RS_TEST_ROOT/work/backend/DbOption.toml" <<'TOML'
# 由 stack.sh 从模板生成
v_ip = "127.0.0.1"
v_port = "28009"
v_user = "root"
v_password = "secret"
surreal_ns = 1516
project_name = "AvevaMarineSample"
server_release_ip = "127.0.0.1:28022"

[rvm_check]
work_dir = '/tmp/rvm'
TOML
cat >"$RS_TEST_ROOT/bin-hd" <<'BIN'
重放内置 hd 版 fn::room_code
BIN

ROOT="$RS_TEST_ROOT"; BIND_HOST='127.0.0.1'; LOOPBACK_ONLY=true
DB_PORT=28009; BACKEND_PORT=28022; BACKEND_URL='http://127.0.0.1:28022'; BACKEND_CONFIG="$RS_TEST_ROOT/work/backend/DbOption.toml"; BACKEND_EXE="$RS_TEST_ROOT/bin-hd"; BACKEND_PLANT_UI=''
RS_ENABLED=true; RS_EXE="$RS_TEST_ROOT/bin/rs-server"; RS_PORT=29098; RS_URL='http://127.0.0.1:29098'; RS_TEMPLATE="$RS_TEST_ROOT/rs-server"; RS_WORK="$RS_TEST_ROOT/work/rs-server"; RS_CONFIG="$RS_WORK/DbOption.toml"
RS_PUBLIC_URL=''; RS_PLANT_UI_CFG=true; RS_PLANT_UI_SET=false; RS_PLANT_UI_RAW=''; RS_PLANT_UI=''; RS_CORS='http://10.0.0.5:3100'
RS_PLAT_URL='http://plat.local'; RS_PLAT_UKEY='ukey-1'; RS_PUHUA_IP='10.1.1.2'; RS_PUHUA_USER='ph'; RS_PUHUA_PASS='ph-pw'; RS_MYSQL_IP='10.1.1.3'; RS_MYSQL_PORT='3307'; RS_MYSQL_USER='my'; RS_MYSQL_PASS='my-pw'
FRONTEND_PORT=23100

prepare_rs_server_files >/dev/null
rs_cfg_txt=$(cat "$RS_CONFIG")
contains 'rs-server 配置：监听端口写入 server_release_ip' 'server_release_ip = "127.0.0.1:29098"' "$rs_cfg_txt"
contains 'rs-server 配置：写入后端地址 aios_database_url' 'aios_database_url = "http://127.0.0.1:28022"' "$rs_cfg_txt"
contains 'rs-server 配置：写入普华与 MySQL 字段' 'puhua_database_ip = "10.1.1.2"' "$rs_cfg_txt"
check 'rs-server 配置：剥离后端专属 [rvm_check] 节' 0 "$(grep -c '^\[rvm_check\]' "$RS_CONFIG" || true)"
check 'rs-server 资源：hd 后端生成 zz_room_code_active.surql' yes "$([[ -f "$RS_WORK/resource/surreal/zz_room_code_active.surql" ]] && echo yes || echo no)"
check 'rs-server 网页包：拷入运行目录 web/pkg/rs-plant.js' yes "$([[ -f "$RS_WORK/web/pkg/rs-plant.js" ]] && echo yes || echo no)"

CFG=()
service_spec rs_server
rs_env=$(printf '%s\n' "${SPEC_ENV[@]}")
contains 'rs-server 环境变量：关闭自动升级 AIOS_STORAGE_VERSION_UPGRADE=off' 'AIOS_STORAGE_VERSION_UPGRADE=off' "$rs_env"
contains 'rs-server 环境变量：挂载运行目录网页包 PLANT_UI_WEB_ROOT' "PLANT_UI_WEB_ROOT=$RS_WORK/web" "$rs_env"
contains 'rs-server 环境变量：跨域白名单含自定义源' 'http://10.0.0.5:3100' "$rs_env"

http_get() { HTTP_STATUS=200; HTTP_ERROR=''; HTTP_BODY='{"version":"0.2.0","database":{"address":"127.0.0.1:28009"},"project":{"name":"AvevaMarineSample"}}'; return 0; }
service_health rs_server
check 'rs-server 健康检查：端口匹配判 ok' '1|rs-server 0.2.0|连的是本套的数据库；项目 AvevaMarineSample' "$H_OK|$H_VERSION|$H_DETAIL"

http_get() { HTTP_STATUS=200; HTTP_ERROR=''; HTTP_BODY='{"version":"0.2.0","database":{"address":"127.0.0.1:18009"},"project":{"name":"Other"}}'; return 0; }
service_health rs_server
check 'rs-server 健康检查：连错数据库端口判不通过' 0 "$H_OK"

# ─────────────────────────── 出 Linux 包：同一个版本号就是同一套代码 ───────────────────────────
# pack-release.sh 从 Windows 包派生 Linux 包。沿用 Windows 包的版本号时，前端和后端源码都要和它相同；
# 另起版本号时包名、发布说明都要自己给。pack-from-ci.sh 不拿发布编号（rN）当标签。

PACK="$HERE/../pack-release.sh"
PACK_CI="$HERE/../pack-from-ci.sh"
CC_FOR_TEST=$(command -v cc || command -v gcc || true)
if [[ -z "$CC_FOR_TEST" ]]; then
    printf '%s\n' '跳过出包的测试：没有 C 编译器（cc / gcc），做不出给出包脚本核对版本用的小程序'
else
    PK="$WORK/pack"; mkdir -p "$PK/bin"
    # 只打印一行字的小程序：出包脚本要求程序是 x86_64 的 ELF，还会运行它们读版本。
    stub() { # 输出文件 要打印的那一行 [另外嵌进程序里的字符串]
        printf '#include <stdio.h>\n__attribute__((used)) static const char extra[] = "%s";\nint main(void) { puts("%s"); return 0; }\n' "${3:-}" "$2" >"$PK/stub.c"
        "$CC_FOR_TEST" -O0 -o "$1" "$PK/stub.c"
    }
    # 一个小仓库：C1、C2 源码树相同（C2 是又记了一次的提交，像合并提交那样），C3 改了文件。
    G="$PK/repo"; mkdir -p "$G"; git -C "$G" init -q
    gitc() { git -C "$G" -c user.name=t -c user.email=t@t "$@"; }
    printf 'v1\n' >"$G/src.txt"; gitc add src.txt; gitc commit -qm c1
    C1=$(gitc rev-parse HEAD); TREE1=$(gitc rev-parse "$C1^{tree}")
    C2=$(gitc commit-tree "$TREE1" -p "$C1" -m c2)
    printf 'v2\n' >"$G/src.txt"; gitc commit -qam c3; C3=$(gitc rev-parse HEAD)
    for c in C1 C2 C3; do stub "$PK/bin/backend-$c" "aios-database 0.1.57+g${!c:0:12}.1796000000 (release 0.1.57)"; done
    stub "$PK/bin/surreal" '2.1.4+20250317.45013fc9e for linux on x86_64'
    stub "$PK/bin/nginx" 'nginx version: nginx/1.24.0'
    RS_COMMIT_FULL=e3aac120ad87120e803ccf739b0a5c73a8b86fe6
    stub "$PK/bin/rs-server" 'rs-server' "rs-server-commit=$RS_COMMIT_FULL rs-server-version=0.2.0"
    printf 'types {}\n' >"$PK/bin/mime.types"
    # 解开的 Windows 包：清单里的后端提交是 C1。
    W="$PK/win"; mkdir -p "$W/config" "$W/resource" "$W/schema" "$W/web" "$W/www" "$W/rs-server/web"
    printf 'room_enabled = true\n' >"$W/config/DbOption.factory.toml"
    printf 'r\n' >"$W/resource/a.surql"; printf '{}\n' >"$W/schema/s.json"; printf 'plant-ui\n' >"$W/web/index.html"
    printf 'www\n' >"$W/www/index.html"; printf '{"version":"0.2.13","commit":"9419b8a3"}\n' >"$W/www/version.json"
    printf 'pkg\n' >"$W/rs-server/web/pkg.js"
    ( cd "$W" && find config resource schema web www rs-server -type f | LC_ALL=C sort | while read -r p; do
        printf '%s\t%s\t%s\n' "$p" "$(stat -c %s "$p")" "$(sha256sum "$p" | cut -c1-64)"; done ) >"$PK/win-files.tsv"
    "$JQ" -n --arg c1 "${C1:0:9}" --slurpfile files <("$JQ" -R -n '[inputs | split("\t") | {path: .[0], bytes: (.[1] | tonumber), sha256: .[2]}]' "$PK/win-files.tsv") '{
        name: "win-r13", version: "20261130-0.1.57-r13", channel: "release",
        default_ports: {database: 8009, backend: 8022, rs_server: 9098, frontend: 3100},
        components: [
            {id: "database", title: "数据库", version: "2.1.4+20250317.45013fc9"},
            {id: "backend", title: "后端 aios-database", version: "0.1.57", repo: "gen-model", branch: "origin/refactor", commit: $c1},
            {id: "plant3d-web", title: "plant3d-web", version: "0.2.13", path: "www/index.html", built_at: "x", repo: "plant3d-web", branch: "main", commit: "9419b8a3", source: "s"},
            {id: "plant-ui", title: "plant-ui", version: "0.1.19", path: "web/index.html", repo: "plant-ui", branch: "b", commit: "c", source: "s"},
            {id: "rs-server", title: "rs-server", version: "0.2.0", commit: "e3aac12"}],
        backend_config_template: {path: "config/DbOption.factory.toml"}, excluded: {}, release_note: "WIN NOTE", known_issues: [],
        files: $files[0]}' >"$W/release.json"
    mkdir -p "$PK/www2"; printf 'other www\n' >"$PK/www2/index.html"
    printf '{"version":"0.2.13","commit":"42af59c0","buildDate":"x"}\n' >"$PK/www2/version.json"

    packs=0
    pack() { # 其余参数原样交给 pack-release.sh。输出在 OUT，退出码在 CODE，出的清单是 MANIFEST。
        packs=$(( packs + 1 ))
        OUT=$(PACK_GIT_DIR="$G" bash "$PACK" --from "$W" --surreal "$PK/bin/surreal" --nginx "$PK/bin/nginx" \
            --mime "$PK/bin/mime.types" --jq "$JQ_FOR_TEST" --out "$PK/out$packs" "$@" 2>&1); CODE=$?
        MANIFEST=$(find "$PK/out$packs" -maxdepth 1 -name '*.release.json' 2>/dev/null | head -n 1)
    }
    field() { if [[ -n "$MANIFEST" ]]; then "$JQ" -r "$1" "$MANIFEST"; else printf '（没出包）'; fi; }
    backend_field() { field ".components[] | select(.id == \"backend\") | $1"; }

    pack --backend "$PK/bin/backend-C1"
    check '出包：后端就是 Windows 包的那个提交：照常出' 0 "$CODE"
    check '出包：版本号、发布说明沿用 Windows 包，不记源码树' '20261130-0.1.57-r13|WIN NOTE|null' "$(field '.version')|$(field '.release_note')|$(backend_field '.same_tree_as')"

    pack --backend "$PK/bin/backend-C2" --backend-commit "${C2:0:12}"
    check '出包：后端换了提交但源码树相同：照常出' 0 "$CODE"
    check '出包：清单记下它和 Windows 包哪个提交源码树相同' "${C1:0:9}|$TREE1" "$(backend_field '"\(.same_tree_as.commit)|\(.same_tree_as.tree)"')"

    pack --backend "$PK/bin/backend-C3" --backend-commit "${C3:0:12}"
    check '出包：后端源码和 Windows 包不同却沿用它的版本号：不出，退出码 2' 2 "$CODE"
    contains '出包：后端源码不同：说出来' '源码不同' "$OUT"

    pack --backend "$PK/bin/backend-C1" --www-dir "$PK/www2"
    check '出包：换了前端却沿用 Windows 包的版本号：不出，退出码 2' 2 "$CODE"
    contains '出包：换了前端：点名 --www-dir' '--www-dir' "$OUT"

    pack --backend "$PK/bin/backend-C1" --www-dir "$PK/www2" --package-name lin-ci1 --package-version 20261130-0.1.57-ci1
    check '出包：另起版本号却没写发布说明：不出，退出码 2' 2 "$CODE"
    contains '出包：没写发布说明：点名 --release-note' '--release-note' "$OUT"

    pack --backend "$PK/bin/backend-C1" --www-dir "$PK/www2" --package-version 20261130-0.1.57-ci1 --release-note 'LINUX NOTE'
    check '出包：另起版本号却还用 Windows 包的名字：不出，退出码 2' 2 "$CODE"
    contains '出包：包名没另起：点名 --package-name' '--package-name' "$OUT"

    pack --backend "$PK/bin/backend-C1" --www-dir "$PK/www2" --package-name lin-ci1 --package-version 20261130-0.1.57-ci1 --release-note 'LINUX NOTE'
    check '出包：另起版本号、包名并写了发布说明：照常出' 0 "$CODE"
    check '出包：另起版本号时用自己的发布说明，仍记下从哪个 Windows 包派生' '20261130-0.1.57-ci1|LINUX NOTE|20261130-0.1.57-r13' "$(field '.version')|$(field '.release_note')|$(field '.derived_from.version')"

    pack --backend "$PK/bin/backend-C1" --rs-server "$PK/bin/rs-server"
    check '出包：读出 rs-server 程序里记的提交' "0|$RS_COMMIT_FULL" "$CODE|$(field '.components[] | select(.id == "rs-server") | .commit')"

    OUT=$(bash "$PACK_CI" --label r13 2>&1); CODE=$?
    check 'CI 出包：拿发布编号 r13 当标签：退出码 2' 2 "$CODE"
    contains 'CI 出包：发布编号归同版本的 Windows 包，指去 pack-release.sh' 'pack-release.sh' "$OUT"
    OUT=$(bash "$PACK_CI" --label ci-20261130 2>&1); CODE=$?
    contains 'CI 出包：ci- 标签照常往下走（这里是缺参数才停）' '缺少必填参数' "$OUT"
fi

printf '\n%s\n' "测了 $(( passed + failed )) 项：过 $passed，没过 $failed。"
(( failed == 0 ))
