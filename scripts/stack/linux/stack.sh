#!/usr/bin/env bash
# stack（Linux 版）—— 读一份配置，把数据库、后端、前端按顺序起起来，起一个查一个。
#
# 和 Windows 的 stack.ps1 读同一种 stack.toml，命令、参数、退出码、run/state.json 和 status -Json 的形状与它对齐，
# 这样面板代理在两个系统上用同一套调用方式。用法见 `stack.sh help`。
#
# 几条写死的纪律（和 stack.ps1 一样，改之前先想清楚）：
#   * 停进程只按进程号，而且先核对「进程号 + 启动时间 + 程序路径」；从不按进程名停。
#   * 状态文件里没有记的进程当别人的，不动。占着受保护端口的进程一律不动。
#   * 数据库发 SIGINT，nginx 主进程发 SIGQUIT，其他服务发 SIGTERM。只有显式 -Force 才允许 SIGKILL。
#     后端没有自己退出的入口，所以它正在忙、或者问不到它忙不忙的时候，down 什么都不停，要 -Force 才停。
#   * 数据库账号口令只在真正起数据库的那一小段里从后端配置读出来、经环境变量递下去；不打印、不上命令行、不进状态文件和日志。
#   * 每个服务的环境变量由这里明确给出，不继承调用方的环境。
#   * 缺省不初始化任何库、不生成模型。
#
# 第一版没有的（stack.ps1 有）：init、rooms-rebuild、watch、prepare、认领游离进程、rs-server、开发档的前端、
# 库版本的细查、房间。依赖：bash 4+、coreutils、curl、awk、ss（iproute2）、setsid 和 flock（util-linux）、jq（包里 bin/jq）。

set -u
# Keep service credentials out of helper environments, process arguments and status output.
site_signing_key="${PLANT_SITE_TICKET_SECRET-}"
site_forward_key="${PLANT_FORWARD_PROXY_SECRET-}"
unset PLANT_SITE_TICKET_SECRET PLANT_FORWARD_PROXY_SECRET
export -n site_signing_key site_forward_key
STACK_VERSION='1.0.0'
SERVICES=(database backend rs_server frontend)
export LC_ALL=C.UTF-8 2>/dev/null || true

# ─────────────────────────── 输出 ───────────────────────────

LOG_FILE=''
say() {
    printf '%s\n' "$*"
    if [[ -n "$LOG_FILE" ]]; then printf '%s  %s\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$*" >>"$LOG_FILE" 2>/dev/null || true; fi
}
# 带退出码收场。第一个参数是退出码，其余是要说的话（打「✗」开头，面板代理按这个记号找原因）。
die() {
    local code="$1"; shift
    say "✗ $*"
    [[ -n "$LOG_FILE" ]] && printf '%s  退出码 %s\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$code" >>"$LOG_FILE" 2>/dev/null
    exit "$code"
}
limit_text() { local t="$1" max="$2"; if (( ${#t} > max )); then printf '%s …' "${t:0:max}"; else printf '%s' "$t"; fi; }
# 按显示宽度补空格（汉字占两格）。
pad() {
    local text="$1" width="$2" shown
    shown=$(printf '%s' "$text" | wc -L)
    local gap=$(( width - shown )); (( gap < 1 )) && gap=1
    printf '%s%*s' "$text" "$gap" ''
}

# ─────────────────────────── 配置（TOML 的一个子集） ───────────────────────────
# 认：注释、[节] 和 [节.子节]、键 = 值；值可以是 "字符串"、'字符串'、整数、true / false、写在一行里的数组。
# 不认的写法一律报错并指出行号，不悄悄忽略。

declare -A CFG=() CFG_TYPE=() CFG_LINE=()

parse_toml() {
    awk '
    function fail(msg) { printf "ERR\t%d\t%s\n", NR, msg; exit }
    {
        line = $0; sub(/\r$/, "", line)
        out = ""; q = ""; n = length(line)
        for (i = 1; i <= n; i++) {
            c = substr(line, i, 1)
            if (q == "") { if (c == "#") break; if (c == "\"" || c == "\047") q = c }
            else if (q == "\"" && c == "\\") { out = out c; i++; c = substr(line, i, 1) }
            else if (c == q) q = ""
            out = out c
        }
        line = out; gsub(/^[ \t]+|[ \t]+$/, "", line)
        if (line == "") next
        if (line ~ /^\[[A-Za-z0-9_.-]+\]$/) { section = substr(line, 2, length(line) - 2); printf "SEC\t%d\t%s\n", NR, section; next }
        eq = index(line, "=")
        if (eq == 0) fail("这一行既不是 [节] 也不是「键 = 值」")
        key = substr(line, 1, eq - 1); gsub(/[ \t]+$/, "", key)
        val = substr(line, eq + 1); gsub(/^[ \t]+/, "", val)
        if (key !~ /^[A-Za-z0-9_-]+$/) fail("键名「" key "」的写法不认识")
        if (section == "") fail("「" key "」写在了所有 [节] 的前面；配置里的键都要写在某一节下面")
        if (val == "") fail("等号后面没有值")
        if (val ~ /^"""/) fail("不支持多行字符串（三个引号）")
        if (val ~ /^".*"$/) { v = substr(val, 2, length(val) - 2); gsub(/\\\\/, "\001", v); gsub(/\\"/, "\"", v); gsub(/\001/, "\\", v); type = "string" }
        else if (val ~ /^\047.*\047$/) { v = substr(val, 2, length(val) - 2); type = "string" }
        else if (val == "true" || val == "false") { v = val; type = "bool" }
        else if (val ~ /^-?[0-9]+$/) { v = val; type = "int" }
        else if (val ~ /^\[.*\]$/) { v = substr(val, 2, length(val) - 2); gsub(/["\047]/, "", v); gsub(/[ \t]*,[ \t]*/, " ", v); gsub(/^[ \t]+|[ \t]+$/, "", v); type = "array" }
        else fail("值「" val "」的写法不认识（字符串要加引号）")
        printf "KV\t%d\t%s\t%s\t%s\t%s\n", NR, section, key, type, v
    }' "$1"
}

# 每一节认识哪些键（和 stack.ps1 的名单一样）。带 .env / .config_set 的子节里键名随意。
declare -A KNOWN=(
    [stack]='name root private_temp'
    [project]='e3d_root name dir code mdb e3d_version'
    [database]='enabled exe host port user password data_dir memory_limit_mb'
    [backend]='exe port work_dir config_template resource_dir schema_root plant_ui_web_root rvm_check_dir watch_dbnums'
    [rs_server]='enabled exe port template_dir work_dir wait_storage_version public_url plant_ui_config plant_ui_web_root cors_origins plat_url plat_ukey puhua_database_ip puhua_database_port puhua_database_user puhua_database_password mysql_ip mysql_port mysql_user mysql_password'
    [frontend]='enabled kind root node port exe conf_template'
    [listen]='loopback_only'
    [init]='dbnums auto_new on_node_generate'
    [guard]='min_commit_free_gb abort_commit_free_gb max_backend_gb auto_down wait_lock_file wait_lock_timeout_sec protect_ports require_exe_under_root min_disk_free_gb'
    [timeouts]='database_sec backend_sec essential_sec rs_server_sec storage_version_sec frontend_sec init_sec stop_sec'
)
FREE_SECTIONS=' database.env backend.env backend.config_set rs_server.env frontend.env '

cfg() { local key="$1" default="${2-}"; if [[ -n "${CFG[$key]+x}" ]]; then printf '%s' "${CFG[$key]}"; else printf '%s' "$default"; fi; }
cfg_has() { [[ -n "${CFG[$1]+x}" ]]; }
cfg_at() { if [[ -n "${CFG_LINE[$1]+x}" ]]; then printf '第 %s 行：' "${CFG_LINE[$1]}"; fi; }

resolve_path() {
    local value="${1//\\//}" base="$2"
    [[ -z "$value" ]] && return 0
    [[ "$value" != /* ]] && value="$base/$value"
    realpath -m -- "$value"
}

load_config() {
    CFG=(); CFG_TYPE=(); CFG_LINE=()
    CONFIG_PATH=$(realpath -m -- "$1")
    [[ -f "$CONFIG_PATH" ]] || die 2 "找不到配置文件：$CONFIG_PATH"
    local kind lineno a b c d
    while IFS=$'\t' read -r kind lineno a b c d; do
        case "$kind" in
            ERR) die 2 "配置第 $lineno 行：$a" ;;
            SEC)
                if [[ -z "${KNOWN[$a]+x}" && "$FREE_SECTIONS" != *" $a "* ]]; then die 2 "配置第 $lineno 行：不认识「$a」这一节。认识的节有：${!KNOWN[*]}"; fi
                CFG["$a.__present"]=1 ;;
            KV)
                if [[ "$FREE_SECTIONS" != *" $a "* && " ${KNOWN[$a]} " != *" $b "* ]]; then die 2 "配置第 $lineno 行：[$a] 里有不认识的键「$b」。认识的有：${KNOWN[$a]}"; fi
                CFG["$a.$b"]="$d"; CFG_TYPE["$a.$b"]="$c"; CFG_LINE["$a.$b"]="$lineno" ;;
        esac
    done < <(parse_toml "$CONFIG_PATH")

    local config_dir; config_dir=$(dirname "$CONFIG_PATH")
    local key
    for key in project.e3d_root project.code project.e3d_version backend.exe backend.port backend.config_template backend.resource_dir backend.schema_root database.port; do
        cfg_has "$key" || die 2 "配置里缺 [${key%%.*}] ${key#*.}"
    done
    for key in project.code database.port backend.port rs_server.port frontend.port; do
        if cfg_has "$key" && [[ "${CFG_TYPE[$key]}" != int ]]; then die 2 "配置$(cfg_at "$key")[${key%%.*}] ${key#*.} 要写成整数，现在是「${CFG[$key]}」"; fi
    done

    NAME=$(cfg stack.name stack)
    ROOT=$(resolve_path "$(cfg stack.root .)" "$config_dir")
    PRIVATE_TEMP=$(cfg stack.private_temp true)
    RUN_DIR="$ROOT/run"; LOGS_DIR="$ROOT/logs"; TMP_DIR="$ROOT/tmp"; STATE_FILE="$RUN_DIR/state.json"

    E3D_ROOT=$(resolve_path "$(cfg project.e3d_root)" "$ROOT")
    PROJECT_NAME=$(cfg project.name | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
    PROJECT_DIR=$(cfg project.dir | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
    case "$PROJECT_DIR" in .|..|*/*|*\\*|*:*) die 2 '[project] dir 只能是一段文件夹名字' ;; esac
    PROJECT_NAME=${PROJECT_NAME:-$PROJECT_DIR}
    [[ -n "$PROJECT_NAME" ]] || die 2 '配置里缺 [project] name（也没有可回退的 dir）'
    PROJECT_FOLDER=${PROJECT_DIR:-$PROJECT_NAME}
    PROJECT_CODE=$(cfg project.code)
    PROJECT_MDB=$(cfg project.mdb ALL)
    E3D_VERSION=$(cfg project.e3d_version)
    [[ "$E3D_VERSION" == e3d31 || "$E3D_VERSION" == e3d210 ]] || die 2 "配置$(cfg_at project.e3d_version)[project] e3d_version 只能是 e3d31 或 e3d210，现在是「$E3D_VERSION」"

    LOOPBACK_ONLY=$(cfg listen.loopback_only false)
    BIND_HOST='0.0.0.0'; [[ "$LOOPBACK_ONLY" == true ]] && BIND_HOST='127.0.0.1'

    DB_ENABLED=$(cfg database.enabled true)
    DB_HOST=$(cfg database.host 127.0.0.1)
    DB_PORT=$(cfg database.port)
    DB_EXE=$(resolve_path "$(cfg database.exe)" "$ROOT")
    DB_USER=$(cfg database.user); DB_PASSWORD=$(cfg database.password)
    DB_DATA_DIR=$(resolve_path "$(cfg database.data_dir data/surreal)" "$ROOT")
    DB_MEM_LIMIT_MB=$(cfg database.memory_limit_mb 2048)
    [[ "$DB_MEM_LIMIT_MB" =~ ^[0-9]+$ ]] || die 2 "配置$(cfg_at database.memory_limit_mb)[database] memory_limit_mb 要写不小于 0 的整数（MB，0 = 不设上限），现在是「$DB_MEM_LIMIT_MB」"
    DB_PROBE_HOST="$DB_HOST"; case "$DB_HOST" in 0.0.0.0|::|localhost) DB_PROBE_HOST=127.0.0.1 ;; esac
    DB_MANAGED=false
    if [[ "$DB_ENABLED" == true ]]; then case "$DB_HOST" in 127.*|localhost|0.0.0.0|::|::1) DB_MANAGED=true ;; esac; fi
    if [[ "$DB_MANAGED" == true ]] && ! cfg_has database.exe; then die 2 '配置里缺 [database] exe（数据库在本机、由入口来起的时候要写）'; fi

    BACKEND_EXE=$(resolve_path "$(cfg backend.exe)" "$ROOT")
    BACKEND_PORT=$(cfg backend.port)
    BACKEND_WORK=$(resolve_path "$(cfg backend.work_dir work/backend)" "$ROOT")
    BACKEND_CONFIG="$BACKEND_WORK/DbOption.toml"
    BACKEND_TEMPLATE=$(resolve_path "$(cfg backend.config_template)" "$ROOT")
    BACKEND_RESOURCE=$(resolve_path "$(cfg backend.resource_dir)" "$ROOT")
    BACKEND_SCHEMA=$(resolve_path "$(cfg backend.schema_root)" "$ROOT")
    BACKEND_PLANT_UI=$(resolve_path "$(cfg backend.plant_ui_web_root)" "$ROOT")
    BACKEND_RVM_DIR=$(resolve_path "$(cfg backend.rvm_check_dir data/rvm-check)" "$ROOT")
    BACKEND_URL="http://127.0.0.1:$BACKEND_PORT"

    RS_ENABLED=false
    if cfg_has rs_server.__present; then RS_ENABLED=$(cfg rs_server.enabled true); fi
    RS_EXE=$(resolve_path "$(cfg rs_server.exe)" "$ROOT")
    RS_PORT=$(cfg rs_server.port 0)
    RS_TEMPLATE=$(resolve_path "$(cfg rs_server.template_dir)" "$ROOT")
    RS_WORK=$(resolve_path "$(cfg rs_server.work_dir work/rs-server)" "$ROOT")
    RS_CONFIG="$RS_WORK/DbOption.toml"
    RS_WAIT_SV=$(cfg rs_server.wait_storage_version true)
    RS_PUBLIC_URL=$(cfg rs_server.public_url)
    RS_PLANT_UI_CFG=$(cfg rs_server.plant_ui_config true)
    RS_PLANT_UI_SET=false; cfg_has rs_server.plant_ui_web_root && RS_PLANT_UI_SET=true
    RS_PLANT_UI_RAW=$(cfg rs_server.plant_ui_web_root)
    RS_PLANT_UI=''
    [[ -n "$RS_PLANT_UI_RAW" ]] && RS_PLANT_UI=$(resolve_path "$RS_PLANT_UI_RAW" "$ROOT")
    RS_CORS=$(cfg rs_server.cors_origins)
    RS_PLAT_URL=$(cfg rs_server.plat_url); RS_PLAT_UKEY=$(cfg rs_server.plat_ukey)
    RS_PUHUA_IP=$(cfg rs_server.puhua_database_ip); RS_PUHUA_PORT=$(cfg rs_server.puhua_database_port); RS_PUHUA_USER=$(cfg rs_server.puhua_database_user); RS_PUHUA_PASS=$(cfg rs_server.puhua_database_password)
    RS_MYSQL_IP=$(cfg rs_server.mysql_ip); RS_MYSQL_PORT=$(cfg rs_server.mysql_port); RS_MYSQL_USER=$(cfg rs_server.mysql_user); RS_MYSQL_PASS=$(cfg rs_server.mysql_password)
    RS_URL="http://127.0.0.1:$RS_PORT"
    if [[ "$RS_ENABLED" == true ]]; then
        for key in rs_server.exe rs_server.port rs_server.template_dir; do
            cfg_has "$key" || die 2 "配置里缺 [rs_server] ${key#*.}（不想带 rs-server 就写 enabled = false）"
        done
    fi

    FRONTEND_ENABLED=false
    if cfg_has frontend.__present; then FRONTEND_ENABLED=$(cfg frontend.enabled true); fi
    FRONTEND_KIND=$(cfg frontend.kind vite-dev)
    FRONTEND_PORT=$(cfg frontend.port 0)
    FRONTEND_ROOT=$(resolve_path "$(cfg frontend.root)" "$ROOT")
    FRONTEND_EXE=$(resolve_path "$(cfg frontend.exe)" "$ROOT")
    FRONTEND_TEMPLATE=$(resolve_path "$(cfg frontend.conf_template)" "$ROOT")
    FRONTEND_WORK="$ROOT/work/nginx"
    if [[ "$FRONTEND_ENABLED" == true ]]; then
        [[ "$FRONTEND_KIND" == nginx ]] || die 2 "配置$(cfg_at frontend.kind)Linux 版入口只支持 [frontend] kind = \"nginx\"（构建好的前端产物 + nginx），现在是「$FRONTEND_KIND」"
        for key in frontend.root frontend.port frontend.exe; do cfg_has "$key" || die 2 "配置里缺 [frontend] ${key#*.}（不想带前端就写 enabled = false）"; done
    fi

    INIT_DBNUMS=$(cfg init.dbnums)
    INIT_AUTO_NEW=$(cfg init.auto_new false)
    INIT_ON_NODE=$(cfg init.on_node_generate false)
    PROTECT_PORTS=$(cfg guard.protect_ports)
    REQUIRE_UNDER_ROOT=$(cfg guard.require_exe_under_root true)
    MIN_DISK_FREE_GB=$(cfg guard.min_disk_free_gb 2)
    MIN_FREE_GB=$(cfg guard.min_commit_free_gb 0)
    T_DATABASE=$(cfg timeouts.database_sec 30); T_BACKEND=$(cfg timeouts.backend_sec 300); T_RS=$(cfg timeouts.rs_server_sec 180)
    T_FRONTEND=$(cfg timeouts.frontend_sec 90); T_STOP=$(cfg timeouts.stop_sec 30); T_ESSENTIAL=$(cfg timeouts.essential_sec 600)
    T_STORAGE_VER=$(cfg timeouts.storage_version_sec 600); T_INIT=$(cfg timeouts.init_sec 600)

    JQ="$ROOT/bin/jq"; [[ -x "$JQ" ]] || JQ=$(command -v jq 2>/dev/null || true)
}

service_enabled() {
    case "$1" in
        database) [[ "$DB_MANAGED" == true ]] ;;
        backend) return 0 ;;
        rs_server) [[ "$RS_ENABLED" == true ]] ;;
        frontend) [[ "$FRONTEND_ENABLED" == true ]] ;;
    esac
}
service_title() { case "$1" in database) printf '数据库' ;; backend) printf '后端' ;; rs_server) printf 'rs-server' ;; frontend) printf '前端' ;; esac; }
service_port() { case "$1" in database) printf '%s' "$DB_PORT" ;; backend) printf '%s' "$BACKEND_PORT" ;; rs_server) printf '%s' "$RS_PORT" ;; frontend) printf '%s' "$FRONTEND_PORT" ;; esac; }
service_exe() { case "$1" in database) printf '%s' "$DB_EXE" ;; backend) printf '%s' "$BACKEND_EXE" ;; rs_server) printf '%s' "$RS_EXE" ;; frontend) printf '%s' "$FRONTEND_EXE" ;; esac; }
service_timeout() { case "$1" in database) printf '%s' "$T_DATABASE" ;; backend) printf '%s' "$T_BACKEND" ;; rs_server) printf '%s' "$T_RS" ;; frontend) printf '%s' "$T_FRONTEND" ;; esac; }
enabled_services() { local s; for s in "${SERVICES[@]}"; do service_enabled "$s" && printf '%s\n' "$s"; done; }

# ─────────────────────────── 进程、端口、内存 ───────────────────────────

BOOT_TIME=$(awk '/^btime /{print $2}' /proc/stat 2>/dev/null)
# /proc/<pid>/stat 里进程名括号后面的第 N 项（从 1 数：1 状态，2 父进程号，20 启动时刻的时钟滴答数，22 常驻内存页数）。
proc_field() { local stat; stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 1; stat="${stat##*) }"; set -- "$2" $stat; local n="$1"; shift; printf '%s' "${!n}"; }
proc_alive() { local state; state=$(proc_field "$1" 1) || return 1; [[ -n "$state" && "$state" != Z && "$state" != X ]]; }
proc_exe() { local exe; exe=$(readlink "/proc/$1/exe" 2>/dev/null) || return 1; printf '%s' "${exe% (deleted)}"; }
proc_name() { cat "/proc/$1/comm" 2>/dev/null; }
# 启动时刻，写法和 stack.ps1 存进状态文件的一样：.NET 的 ticks（0001-01-01 UTC 起的 100 纳秒数）。
proc_start_ticks() { local jiffies; jiffies=$(proc_field "$1" 20) || return 1; [[ -n "$jiffies" ]] || return 1; printf '%s' $(( (BOOT_TIME * 100 + jiffies) * 100000 + 621355968000000000 )); }
proc_started_at() { local jiffies; jiffies=$(proc_field "$1" 20) || return 1; date -d "@$(( BOOT_TIME + jiffies / 100 ))" "+${2:-%m-%d %H:%M:%S}"; }
proc_mem_gb() { local pages; pages=$(proc_field "$1" 22) || { printf '0'; return; }; awk -v p="${pages:-0}" 'BEGIN { printf "%.2f", p * 4096 / 1073741824 }'; }
same_start() { local recorded="$1" actual; actual=$(proc_start_ticks "$2") || return 1; local diff=$(( recorded - actual )); (( diff < 0 )) && diff=$(( -diff )); (( diff < 20000000 )); }
proc_brief() {
    local pid="$1"
    if ! proc_alive "$pid"; then printf '进程 %s（已经不在）' "$pid"; return; fi
    local exe; exe=$(proc_exe "$pid") || exe='程序路径读不到'
    printf '进程 %s（%s，%s，起于 %s）' "$pid" "$(proc_name "$pid")" "$exe" "$(proc_started_at "$pid")"
}
# 谁在听这个端口：一行一个进程号。看不到是谁（别的账户的进程、自己又不是 root）时回 0：端口照样算被占着。
port_owners() {
    ss -H -ltnp 2>/dev/null | awk -v port="$1" '
        $1 == "LISTEN" { n = split($4, parts, ":"); if (parts[n] != port) next
            found = 0; rest = $0
            while (match(rest, /pid=[0-9]+/)) { print substr(rest, RSTART + 4, RLENGTH - 4); rest = substr(rest, RSTART + RLENGTH); found = 1 }
            if (!found) print 0 }' | sort -un
}
# 这个进程是不是在听某个受保护的端口。是：打出那个端口号，返回 0。
protected_port_of() {
    local pid="$1" port
    for port in $PROTECT_PORTS; do
        if [[ " $(port_owners "$port" | tr '\n' ' ') " == *" $pid "* ]]; then printf '%s' "$port"; return 0; fi
    done
    return 1
}
mem_available_gb() { awk '/^MemAvailable:/ { printf "%.1f", $2 / 1048576 }' "${STACK_MEMINFO_FILE:-/proc/meminfo}"; }
under_root() { [[ "$1/" == "$ROOT/"* ]]; }

# ─────────────────────────── HTTP 和 JSON ───────────────────────────

HTTP_STATUS=0; HTTP_BODY=''; HTTP_ERROR=''
http_get() {
    local url="$1" timeout="${2:-8}" body_file; body_file=$(mktemp "${TMPDIR:-/tmp}/stack-http.XXXXXX")
    local result=0
    HTTP_STATUS=$(curl -q -s --noproxy '*' -m "$timeout" -o "$body_file" -w '%{http_code}' "$url" 2>/dev/null) || result=$?
    HTTP_BODY=$(cat "$body_file" 2>/dev/null); rm -f "$body_file"
    [[ "$HTTP_STATUS" =~ ^[0-9]+$ ]] || HTTP_STATUS=0
    HTTP_ERROR=''
    if (( result != 0 )); then
        HTTP_STATUS=0; HTTP_BODY=''
        if (( result == 28 )); then HTTP_ERROR='请求超时'; else HTTP_ERROR="连接失败（curl $result）"; fi
        return 1
    fi
    if (( HTTP_STATUS >= 400 )); then HTTP_ERROR="HTTP $HTTP_STATUS"; fi
    (( HTTP_STATUS >= 200 && HTTP_STATUS < 400 ))
}
http_post() {
    local url="$1" body='{}' timeout="${3:-30}" body_file; (( $# >= 2 )) && body="$2"; body_file=$(mktemp "${TMPDIR:-/tmp}/stack-http.XXXXXX")
    HTTP_STATUS=$(curl -s --noproxy '*' -m "$timeout" -X POST -H 'Content-Type: application/json' --data-raw "$body" -o "$body_file" -w '%{http_code}' "$url" 2>/dev/null) || true
    HTTP_BODY=$(cat "$body_file" 2>/dev/null); rm -f "$body_file"
    [[ "$HTTP_STATUS" =~ ^[0-9]+$ ]] || HTTP_STATUS=0
    HTTP_ERROR=''
    if (( HTTP_STATUS == 0 )); then HTTP_ERROR='连不上或超时'; elif (( HTTP_STATUS >= 400 )); then HTTP_ERROR="HTTP $HTTP_STATUS"; fi
    (( HTTP_STATUS >= 200 && HTTP_STATUS < 400 ))
}
# 从一段 JSON 里取一个值（jq 的路径写法）。不是 JSON、或没有这个值，回空串。
json_get() { printf '%s' "$1" | "$JQ" -r "$2 // empty" 2>/dev/null; }
is_json() { printf '%s' "$1" | "$JQ" -e 'type == "object"' >/dev/null 2>&1; }

# ─────────────────────────── 状态文件 ───────────────────────────
# 形状和 stack.ps1 写的一样。里面没有账号口令。

state_get() { [[ -f "$STATE_FILE" ]] || return 0; "$JQ" -r --arg s "$1" --arg f "$2" '.services[$s][$f] // empty' "$STATE_FILE" 2>/dev/null; }
state_has() { [[ -n "$(state_get "$1" pid)" ]]; }
state_write() {
    local filter="$1"; shift
    mkdir -p "$RUN_DIR"
    local current='{}'; [[ -f "$STATE_FILE" ]] && current=$(cat "$STATE_FILE")
    printf '%s' "$current" | "$JQ" --arg stack "$NAME" --arg config "$CONFIG_PATH" --arg saved "$(date '+%m-%d %H:%M:%S')" "$@" \
        '.note = "由 stack.sh 维护：记着本套起了哪些进程。里面没有账号口令。" | .stack = $stack | .config = $config | .savedAt = $saved | .services = (.services // {}) | '"$filter" >"$STATE_FILE.tmp" \
        && mv "$STATE_FILE.tmp" "$STATE_FILE"
}
state_record() {
    local name="$1" pid="$2" log="$3" adopted="${4-}"
    state_write '.services[$name] = {exe: $exe, marker: "", pid: ($pid | tonumber), startedAt: $started, log: $log, wrapperTicks: "", wrapperPid: 0, startTicks: $ticks, adopted: $adopted, port: ($port | tonumber)}' \
        --arg name "$name" --arg exe "$(proc_exe "$pid")" --arg pid "$pid" --arg started "$(proc_started_at "$pid")" --arg log "$log" --arg ticks "$(proc_start_ticks "$pid")" --arg adopted "$adopted" --arg port "$(service_port "$name")"
}
state_forget() { state_write 'del(.services[$name])' --arg name "$1"; }

# 认领游离进程：程序路径就是配置里这个服务的程序、且在 [stack] root 下、占着本套的端口、没占受保护端口。
find_adoptable_pid() {
    local name="$1" exe port owner ppid hops pticks cticks
    exe=$(service_exe "$name"); port=$(service_port "$name")
    [[ -n "$exe" ]] && under_root "$exe" || return 1
    for owner in $(port_owners "$port"); do
        [[ "$owner" =~ ^[0-9]+$ ]] && (( owner > 0 )) || continue
        [[ "$(proc_exe "$owner" 2>/dev/null)" == "$exe" ]] || continue
        for (( hops = 0; hops < 4; hops++ )); do
            ppid=$(proc_field "$owner" 2 2>/dev/null || true)
            [[ "$ppid" =~ ^[0-9]+$ ]] && (( ppid > 1 )) && proc_alive "$ppid" || break
            [[ "$(proc_exe "$ppid" 2>/dev/null)" == "$exe" ]] || break
            pticks=$(proc_start_ticks "$ppid" 2>/dev/null || true); cticks=$(proc_start_ticks "$owner" 2>/dev/null || true)
            [[ -n "$pticks" && -n "$cticks" ]] && (( pticks <= cticks )) || break
            owner="$ppid"
        done
        protected_port_of "$owner" >/dev/null && continue
        printf '%s' "$owner"
        return 0
    done
    return 1
}

ADOPTED_PID=0
adopt_service() {
    local name="$1" persist="${2:-false}" pid log=''
    ADOPTED_PID=0
    if state_has "$name" && record_is_ours "$name"; then return 1; fi
    pid=$(find_adoptable_pid "$name") || return 1
    ADOPTED_PID="$pid"
    if [[ "$persist" == true ]]; then
        log=$(ls -1t "$LOGS_DIR/$name/"*.log 2>/dev/null | head -1 || true)
        state_record "$name" "$pid" "$log" "$(date '+%m-%d %H:%M:%S')"
        say "  已认领 $(service_title "$name")：$(proc_brief "$pid")"
    fi
    return 0
}

# 状态文件里记着的那个进程还是不是原来那一个。是：返回 0。不是：返回 1，原因在 RECORD_WHY。
RECORD_WHY=''
record_is_ours() {
    local name="$1" pid ticks exe actual
    pid=$(state_get "$name" pid); ticks=$(state_get "$name" startTicks); exe=$(state_get "$name" exe)
    if [[ ! "$pid" =~ ^[1-9][0-9]*$ || ! "$ticks" =~ ^[0-9]+$ ]]; then RECORD_WHY='进程记录缺少有效进程号或启动时间'; return 1; fi
    if ! proc_alive "$pid"; then RECORD_WHY="进程 $pid 已经不在了"; return 1; fi
    if ! same_start "$ticks" "$pid"; then RECORD_WHY="进程号 $pid 现在是另一个进程（启动时间对不上），不认它是本套的"; return 1; fi
    actual=$(proc_exe "$pid") || { RECORD_WHY="读不到进程 $pid 的程序路径（用起它的那个账户再运行）"; return 1; }
    if [[ "$actual" != "$exe" ]]; then RECORD_WHY="进程 $pid 的程序路径是 $actual，不是本套记录的 $exe，不认它是本套的"; return 1; fi
    return 0
}

# ─────────────────────────── 生成各服务的配置 ───────────────────────────

# TOML 文件里「第一个 [节] 之前」的一个键，去掉引号后的值。没有就回空。
toml_top_get() {
    awk -v key="$2" '/^[ \t]*\[/ { exit }
        { line = $0; sub(/\r$/, "", line); if (match(line, "^[ \t]*" key "[ \t]*=[ \t]*")) { v = substr(line, RLENGTH + 1)
            if (v ~ /^"/) { v = substr(v, 2); sub(/".*$/, "", v) } else if (v ~ /^\047/) { v = substr(v, 2); sub(/\047.*$/, "", v) } else { sub(/[ \t]*#.*$/, "", v); gsub(/[ \t]+$/, "", v) }
            print v; exit } }' "$1"
}
# stack.toml 里布置平台库地址与端口分开写；rs-server 的 DbOption 只认 `puhua_database_ip = host[:port]`，生成时合成。
# 旧 stack.toml 可能把端口写在地址里（`10.0.0.10:3306`），检测到就不再拼一遍。
join_puhua_host_port() {
    local ip="$1" port="$2" tail n
    ip="$(printf '%s' "$ip" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
    port="$(printf '%s' "$port" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
    [[ -z "$ip" ]] && return 0
    [[ -z "$port" ]] && { printf '%s' "$ip"; return 0; }
    tail="${ip##*:}"
    if [[ "$ip" == *:* && "$tail" =~ ^[0-9]+$ ]]; then
        n=$((10#$tail))
        (( n >= 1 && n <= 65535 )) && { printf '%s' "$ip"; return 0; }
    fi
    printf '%s:%s' "$ip" "$port"
}

# 在「第一个 [节] 之前」设一个键：有就换值（原来带引号的数字继续带引号，行尾注释留着）；
# 没有时若给定 after_key 则插在其下一行，否则插在第一个 [节] 前面。
# kind：string / int / bool / array（array 的值是空格隔开的整数）。
toml_top_set() {
    local file="$1" key="$2" kind="$3" value="$4" after_key="${5:-}"
    awk -v key="$key" -v kind="$kind" -v value="$value" -v after_key="$after_key" '
        function literal(quote_numbers,    v) {
            if (kind == "bool") return value
            if (kind == "int") return quote_numbers ? "\"" value "\"" : value
            if (kind == "array") { v = value; gsub(/ +/, ", ", v); return "[" v "]" }
            v = value; gsub(/\\/, "\\\\", v); gsub(/"/, "\\\"", v); return "\"" v "\""
        }
        {
            lines[NR] = $0
            if (first_sec == 0 && $0 ~ /^[ \t]*\[/) first_sec = NR
            if (first_sec == 0) {
                if (key_idx == 0 && match($0, "^[ \t]*" key "[ \t]*=[ \t]*")) {
                    key_idx = NR
                    head = substr($0, 1, RLENGTH); old = substr($0, RLENGTH + 1); tail = ""
                    quoted = (old ~ /^["\047]/)
                    if (quoted) { q = substr(old, 1, 1); rest = substr(old, 2); at = index(rest, q); if (at > 0) { after = substr(rest, at + 1); if (after ~ /^[ \t]*#/) tail = after } }
                    else if (match(old, /[ \t]*#.*$/)) tail = substr(old, RSTART)
                    replaced = head literal(quoted) tail
                }
                if (after_key != "" && after_idx == 0 && $0 ~ ("^[ \t]*" after_key "[ \t]*=")) {
                    after_idx = NR
                }
            }
        }
        END {
            inserted = (key_idx > 0)
            for (i = 1; i <= NR; i++) {
                if (i == key_idx) {
                    print replaced
                    continue
                }
                if (!inserted && after_idx == 0 && first_sec > 0 && i == first_sec) {
                    print key " = " literal(0)
                    inserted = 1
                }
                print lines[i]
                if (!inserted && after_idx > 0 && i == after_idx) {
                    print key " = " literal(0)
                    inserted = 1
                }
            }
            if (!inserted) print key " = " literal(0)
        }' "$file" >"$file.tmp" && mv "$file.tmp" "$file"
}
copy_if_changed() { local from="$1" to="$2"; if [[ ! -f "$to" ]] || ! cmp -s "$from" "$to"; then cp -p -- "$from" "$to"; fi; }

prepare_backend_files() {
    mkdir -p "$BACKEND_WORK/assets" "$BACKEND_WORK/direct-index" "$BACKEND_WORK/resource/surreal"
    local file
    # 数据库函数脚本和配置表：后端按「当前目录/resource」找，缺了起不来。只拷有变化的。
    if [[ "$BACKEND_RESOURCE" != "$BACKEND_WORK/resource" ]]; then
        for file in "$BACKEND_RESOURCE"/surreal/*.surql; do [[ -f "$file" ]] && copy_if_changed "$file" "$BACKEND_WORK/resource/surreal/$(basename "$file")"; done
        for file in "$BACKEND_RESOURCE"/*.xlsx; do [[ -f "$file" ]] && copy_if_changed "$file" "$BACKEND_WORK/resource/$(basename "$file")"; done
    fi
    if [[ ! -f "$BACKEND_CONFIG" ]]; then
        if [[ "$DB_MANAGED" == true && -z "$DB_PASSWORD" && -d "$DB_DATA_DIR" &&
              -z "$(toml_top_get "$BACKEND_TEMPLATE" v_password)" &&
              -n "$(find "$DB_DATA_DIR" -mindepth 1 -maxdepth 1 -print -quit)" ]]; then
            die 2 '数据库已存在，请先恢复原始凭据或后端配置。'
        fi
        local bind="$BIND_HOST:$BACKEND_PORT" changed=14
        sed 's/\r$//' "$BACKEND_TEMPLATE" >"$BACKEND_CONFIG"
        chmod 600 "$BACKEND_CONFIG"
        toml_top_set "$BACKEND_CONFIG" project_path string "$E3D_ROOT"
        toml_top_set "$BACKEND_CONFIG" project_name string "$PROJECT_NAME"
        toml_top_set "$BACKEND_CONFIG" project_folder string "$PROJECT_DIR"
        toml_top_set "$BACKEND_CONFIG" project_code int "$PROJECT_CODE"
        toml_top_set "$BACKEND_CONFIG" surreal_ns int "$PROJECT_CODE"
        toml_top_set "$BACKEND_CONFIG" mdb_name string "$PROJECT_MDB"
        toml_top_set "$BACKEND_CONFIG" e3d_version string "$E3D_VERSION"
        toml_top_set "$BACKEND_CONFIG" v_ip string "$DB_HOST"
        toml_top_set "$BACKEND_CONFIG" v_port int "$DB_PORT"
        toml_top_set "$BACKEND_CONFIG" store_mode string rocksdb model_cache_mode
        toml_top_set "$BACKEND_CONFIG" http_api_addr string "$bind"
        toml_top_set "$BACKEND_CONFIG" server_release_ip string "$bind"
        toml_top_set "$BACKEND_CONFIG" auto_initialize_new_dbnums bool "$INIT_AUTO_NEW" watch_dbnums
        toml_top_set "$BACKEND_CONFIG" node_generate_data_ingest bool "$INIT_ON_NODE" auto_initialize_new_dbnums
        if cfg_has backend.watch_dbnums; then toml_top_set "$BACKEND_CONFIG" watch_dbnums array "$(cfg backend.watch_dbnums)"; changed=$(( changed + 1 )); fi
        local key
        for key in "${!CFG[@]}"; do
            [[ "$key" == backend.config_set.* ]] || continue
            [[ "$key" != backend.config_set.project_name && "$key" != backend.config_set.project_folder ]] || continue
            [[ "${key,,}" =~ pass|user|secret|token ]] && die 2 "配置 [backend.config_set] 里不要放账号口令类的键（${key#backend.config_set.}）。入口不经手后端配置里的账号口令"
            toml_top_set "$BACKEND_CONFIG" "${key#backend.config_set.}" "${CFG_TYPE[$key]}" "${CFG[$key]}"; changed=$(( changed + 1 ))
        done
        if [[ -n "$DB_USER" ]]; then toml_top_set "$BACKEND_CONFIG" v_user string "$DB_USER"; changed=$(( changed + 1 )); fi
        if [[ -n "$DB_PASSWORD" ]]; then
            toml_top_set "$BACKEND_CONFIG" v_password string "$DB_PASSWORD"
            changed=$(( changed + 1 ))
        elif [[ "$DB_MANAGED" == true && -z "$(toml_top_get "$BACKEND_CONFIG" v_password)" ]]; then
            local new_secret
            new_secret=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
            [[ "$new_secret" =~ ^[0-9a-f]{64}$ ]] || die 2 '生成本地数据库凭据失败'
            toml_top_set "$BACKEND_CONFIG" v_password string "$new_secret"
            unset new_secret
            changed=$(( changed + 1 ))
        fi
        if [[ -n "$BACKEND_RVM_DIR" ]]; then
            # 「核对」的产物目录：模板里有 [rvm_check] 就改它的 work_dir，没有就在末尾加上这一节。
            if grep -qE '^[[:space:]]*\[rvm_check\]' "$BACKEND_CONFIG"; then
                awk -v dir="$BACKEND_RVM_DIR" '
                    /^[ \t]*\[/ { if (inside && !done) { print "work_dir = \047" dir "\047"; done = 1 } inside = ($0 ~ /^[ \t]*\[rvm_check\]/) }
                    inside && /^[ \t]*work_dir[ \t]*=/ { print "work_dir = \047" dir "\047"; done = 1; next }
                    { print }
                    END { if (inside && !done) print "work_dir = \047" dir "\047" }' "$BACKEND_CONFIG" >"$BACKEND_CONFIG.tmp" && mv "$BACKEND_CONFIG.tmp" "$BACKEND_CONFIG"
            else
                printf "\n[rvm_check]\nwork_dir = '%s'\n" "$BACKEND_RVM_DIR" >>"$BACKEND_CONFIG"
            fi
            changed=$(( changed + 1 ))
        fi
        sed -i "1i # 由 stack.sh 从模板生成（$(date '+%Y-%m-%d %H:%M:%S')），仅首次生成；建议通过部署面板修改，手改后需重启服务。" "$BACKEND_CONFIG"
        chmod 600 "$BACKEND_CONFIG"
        say "  后端配置已从模板生成：$BACKEND_CONFIG（入口改了 $changed 个键，其余照模板）"
    fi
    [[ -n "$BACKEND_RVM_DIR" ]] && mkdir -p "$BACKEND_RVM_DIR"
    # 不管是刚生成的还是早就在的：要连哪个库、听哪个端口必须和 stack 的配置一致，否则不起。
    local v_port v_ip addr
    v_port=$(toml_top_get "$BACKEND_CONFIG" v_port); v_ip=$(toml_top_get "$BACKEND_CONFIG" v_ip); addr=$(toml_top_get "$BACKEND_CONFIG" http_api_addr)
    if [[ "$v_port" != "$DB_PORT" || "$v_ip" != "$DB_HOST" ]]; then
        die 2 "后端配置 $BACKEND_CONFIG 里要连的数据库是 $v_ip:$v_port，而 stack 配置里是 $DB_HOST:$DB_PORT。两边不一致，不起后端。想按 stack 配置重新生成，就先把那份后端配置挪走"
    fi
    if [[ "$addr" != *":$BACKEND_PORT" ]]; then
        die 2 "后端配置 $BACKEND_CONFIG 里的监听地址是 $addr，而 stack 配置里后端端口是 $BACKEND_PORT。两边不一致，不起后端"
    fi
}

rs_public_url() {
    if [[ -n "$RS_PUBLIC_URL" ]]; then printf '%s' "$RS_PUBLIC_URL"; return 0; fi
    local host=127.0.0.1
    if [[ "$LOOPBACK_ONLY" != true ]]; then
        host=$(hostname -I 2>/dev/null | awk '{print $1}')
        [[ -n "$host" ]] || host=127.0.0.1
    fi
    printf 'http://%s:%s' "$host" "$RS_PORT"
}

# rs-server 网页包来源：off / config:<dir> / template:<dir> / backend:<dir> / none
rs_plant_ui_source() {
    if [[ "$RS_PLANT_UI_SET" == true ]]; then
        [[ -z "$RS_PLANT_UI_RAW" ]] && { printf 'off'; return 0; }
        printf 'config:%s' "$RS_PLANT_UI"; return 0
    fi
    if [[ -f "$RS_TEMPLATE/web/pkg/rs-plant.js" ]]; then printf 'template:%s' "$RS_TEMPLATE/web"; return 0; fi
    if [[ -n "$BACKEND_PLANT_UI" && -f "$BACKEND_PLANT_UI/pkg/rs-plant.js" ]]; then printf 'backend:%s' "$BACKEND_PLANT_UI"; return 0; fi
    printf 'none'
}

rs_serves_plant_ui() {
    local src; src=$(rs_plant_ui_source)
    [[ "$src" == off ]] && return 1
    [[ "$src" == none ]] && { [[ -f "$RS_WORK/web/pkg/rs-plant.js" ]]; return $?; }
    return 0
}

rs_cors_origins() {
    local hosts=(127.0.0.1 localhost) h p origins=() item seen=' '
    if [[ "$LOOPBACK_ONLY" != true ]]; then
        local hn; hn=$(hostname 2>/dev/null | tr '[:upper:]' '[:lower:]' || true)
        [[ -n "$hn" ]] && hosts+=("$hn")
        for h in $(hostname -I 2>/dev/null || true); do [[ "$h" != *:* ]] && hosts+=("$h"); done
    fi
    for h in "${hosts[@]}"; do
        for p in "$BACKEND_PORT" "$FRONTEND_PORT" "$RS_PORT"; do
            (( p > 0 )) || continue
            item="http://$h:$p"
            [[ "$seen" == *" $item "* ]] || { origins+=("$item"); seen+="$item "; }
        done
    done
    for item in $RS_CORS; do
        [[ "$seen" == *" $item "* ]] || { origins+=("$item"); seen+="$item "; }
    done
    local IFS=,; printf '%s' "${origins[*]}"
}

prepare_rs_server_files() {
    mkdir -p "$RS_WORK" "$RS_WORK/target" "$RS_WORK/assets"
    [[ -d "$RS_TEMPLATE/resource" ]] && { mkdir -p "$RS_WORK/resource"; cp -ru -- "$RS_TEMPLATE/resource/." "$RS_WORK/resource/"; }
    if [[ -f "$RS_WORK/resource/surreal/fn_query_room_code.surql" && -f "$BACKEND_EXE" ]] &&
        ! grep -aqF 'aios-project-variant=hh' "$BACKEND_EXE" &&
        grep -aqF -e 'aios-project-variant=hd' -e '重放内置 hd 版 fn::room_code' "$BACKEND_EXE"; then
        cp -f -- "$RS_WORK/resource/surreal/fn_query_room_code.surql" "$RS_WORK/resource/surreal/zz_room_code_active.surql"
    else
        rm -f -- "$RS_WORK/resource/surreal/zz_room_code_active.surql"
    fi
    [[ -d "$RS_TEMPLATE/assets" ]] && cp -ru -- "$RS_TEMPLATE/assets/." "$RS_WORK/assets/"
    local ui_src; ui_src=$(rs_plant_ui_source)
    if [[ "$ui_src" == *:* ]]; then
        local src_dir="${ui_src#*:}" sub
        for sub in pkg virtual-hole; do
            [[ -d "$src_dir/$sub" ]] && { mkdir -p "$RS_WORK/web/$sub"; cp -ru -- "$src_dir/$sub/." "$RS_WORK/web/$sub/"; }
        done
    fi

    [[ -f "$BACKEND_CONFIG" ]] || prepare_backend_files
    local bind="$BIND_HOST:$RS_PORT"
    if [[ ! -f "$RS_CONFIG" ]]; then
        awk '
            NR == 1 && /^# 由 stack\./ { next }
            /^[ \t]*#[ \t]*──.*（仅 aios-database 后端使用）/ { skip_be = 1; next }
            skip_be && (/^[ \t]*#[ \t]*──/ || /^[ \t]*\[/) { skip_be = 0 }
            skip_be { next }
            /^[ \t]*\[[ \t]*rvm_check[ \t]*\]/ { skip = 1; next }
            skip && /^[ \t]*\[/ { skip = 0 }
            !skip {
                is_blank = ($0 ~ /^[ \t]*$/)
                if (is_blank && prev_blank) next
                print
                prev_blank = is_blank
            }
        ' "$BACKEND_CONFIG" >"$RS_CONFIG"
        toml_top_set "$RS_CONFIG" server_release_ip string "$bind"
        toml_top_set "$RS_CONFIG" aios_database_url string "$BACKEND_URL" server_release_ip
        toml_top_set "$RS_CONFIG" ip string "$RS_MYSQL_IP"
        toml_top_set "$RS_CONFIG" user string "$RS_MYSQL_USER"
        toml_top_set "$RS_CONFIG" password string "$RS_MYSQL_PASS"
        if [[ -n "$RS_PUHUA_PORT" ]]; then
            [[ "$RS_PUHUA_PORT" =~ ^[1-9][0-9]{0,4}$ ]] && (( 10#$RS_PUHUA_PORT <= 65535 )) \
                || die 2 "rs_server.puhua_database_port 必须是 1 到 65535 之间的整数（现在是「$RS_PUHUA_PORT」）"
        fi
        RS_PUHUA_CONN=$(join_puhua_host_port "$RS_PUHUA_IP" "$RS_PUHUA_PORT")
        toml_top_set "$RS_CONFIG" puhua_database_ip string "$RS_PUHUA_CONN"
        toml_top_set "$RS_CONFIG" puhua_database_user string "$RS_PUHUA_USER"
        toml_top_set "$RS_CONFIG" puhua_database_password string "$RS_PUHUA_PASS"
        toml_top_set "$RS_CONFIG" plat_url string "$RS_PLAT_URL"
        [[ -n "$RS_MYSQL_PORT" ]] && toml_top_set "$RS_CONFIG" port string "$RS_MYSQL_PORT"
        [[ -n "$RS_PLAT_UKEY" ]] && toml_top_set "$RS_CONFIG" plat_ukey string "$RS_PLAT_UKEY" plat_url
        sed -i "1i # rs-server 配置，由 stack.sh 基于后端配置生成（$(date '+%Y-%m-%d %H:%M:%S')），仅首次生成（已精简仅后端参数）。\n# 修改布置平台 / MySQL / 平台令牌建议走部署面板；手改本文件后需重启服务。" "$RS_CONFIG"
        chmod 600 "$RS_CONFIG"
        say "  rs-server 的配置已生成：$RS_CONFIG（库地址、账号、项目照后端那份）"
    fi
    local k a b
    for k in v_ip v_port v_user surreal_ns project_name; do
        a=$(toml_top_get "$RS_CONFIG" "$k"); b=$(toml_top_get "$BACKEND_CONFIG" "$k")
        [[ "$a" == "$b" ]] || die 2 "rs-server 的配置 $RS_CONFIG 里 $k 是「$a」，后端配置里是「$b」。两边连的不是同一个库，不起 rs-server"
    done
    [[ "$(toml_top_get "$RS_CONFIG" v_password)" == "$(toml_top_get "$BACKEND_CONFIG" v_password)" ]] \
        || die 2 "rs-server 的配置 $RS_CONFIG 里的数据库密码与后端配置不一致，不起 rs-server"
    local rs_addr; rs_addr=$(toml_top_get "$RS_CONFIG" server_release_ip)
    [[ "$rs_addr" == *":$RS_PORT" ]] || die 2 "rs-server 的配置 $RS_CONFIG 里的监听地址是 $rs_addr，而 stack 配置里它的端口是 $RS_PORT"
}

update_plant_ui_web_config() {
    [[ -n "$BACKEND_PLANT_UI" ]] || return 0
    local file="$BACKEND_PLANT_UI/config.json" marker="$RUN_DIR/plant-ui-web-config.generated"
    if [[ "$RS_ENABLED" != true || "$RS_PLANT_UI_CFG" != true ]]; then
        if [[ -f "$file" && -f "$marker" ]]; then
            rm -f -- "$file" "$marker"
            say '  去掉了入口以前生成的 plant-ui 网页版配置（恢复成后端现算的那份）'
        fi
        return 0
    fi
    if [[ -f "$file" && ! -f "$marker" ]]; then
        say "  注意：$file 已经在，而且不是入口生成的，没有动它。"
        return 0
    fi
    rm -f -- "$file"
    if ! http_get "$BACKEND_URL/config.json" 10 || ! is_json "$HTTP_BODY" || [[ "$(printf '%s' "$HTTP_BODY" | "$JQ" -r '.db | type' 2>/dev/null)" != object ]]; then
        say '  注意：没能从后端取到 plant-ui 网页版的配置（后端可能在设置模式），这次没有写数据服务地址。'
        return 0
    fi
    local pub; pub=$(rs_public_url)
    printf '%s' "$HTTP_BODY" | "$JQ" --arg pub "$pub" '{
        db: {host: .db.host, port: .db.port, secure: .db.secure, namespace: .db.namespace, database: .db.database, mdb: .db.mdb, username: "", password: ""},
        model_api_url: "",
        data_api_url: $pub
    }' >"$file"
    mkdir -p "$RUN_DIR"
    printf '由 stack.sh 生成于 %s：%s\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$file" >"$marker"
    say "  plant-ui 网页版的配置已写好：数据服务（rs-server）地址 $pub（$file）"
}

prepare_nginx_files() {
    mkdir -p "$FRONTEND_WORK/conf" "$FRONTEND_WORK/logs" "$FRONTEND_WORK/temp"
    local listen="$FRONTEND_PORT"; [[ "$LOOPBACK_ONLY" == true ]] && listen="127.0.0.1:$FRONTEND_PORT"
    local mime; mime="$(dirname "$FRONTEND_EXE")/conf/mime.types"
    local template="$FRONTEND_TEMPLATE"
    if [[ -z "$template" ]]; then template="$FRONTEND_WORK/conf/nginx.conf.template"; nginx_template >"$template"; fi
    sed -e "s|{{MIME}}|$mime|g" -e "s|{{BACKEND_PORT}}|$BACKEND_PORT|g" -e "s|{{LISTEN}}|$listen|g" -e "s|{{WWW}}|$FRONTEND_ROOT|g" "$template" >"$FRONTEND_WORK/conf/nginx.conf"
}

# 和 stack.ps1 内置的那份 nginx 配置同一套规则。Linux 上多三样：daemon off（入口起出来的那个进程就是主进程）、
# pid 和五个临时目录都收在运行目录里（缺省在系统目录，会和系统自己的 nginx 撑在一起）。
nginx_template() {
    cat <<'NGINX'
# 由 stack.sh 生成，每次 up 都会重写，不要手改。
# 要改端口、目录：改 stack.toml。要改别的：在 stack.toml 的 [frontend] conf_template 里给一份自己的模板。
worker_processes  1;
daemon off;
pid logs/nginx.pid;

error_log  logs/error.log warn;

events {
    worker_connections  1024;
}

http {
    client_body_temp_path temp/client_body;
    proxy_temp_path temp/proxy;
    fastcgi_temp_path temp/fastcgi;
    uwsgi_temp_path temp/uwsgi;
    scgi_temp_path temp/scgi;

    include       "{{MIME}}";
    default_type  application/octet-stream;

    map $http_upgrade $connection_upgrade {
        default upgrade;
        ''      close;
    }

    log_format  main  '$remote_addr - $remote_user [$time_local] "$request" '
                      '$status $body_bytes_sent "$http_referer" "$http_user_agent"';
    access_log  logs/access.log  main;

    sendfile        on;
    keepalive_timeout  65;

    gzip on;
    gzip_vary on;
    gzip_proxied any;
    gzip_comp_level 5;
    gzip_min_length 1000;
    gzip_types text/plain text/css application/json application/javascript text/xml application/xml application/xml+rss text/javascript application/wasm application/octet-stream;

    # 后端（aios-database）：和前端在同一台机器上
    upstream stack_backend {
        server 127.0.0.1:{{BACKEND_PORT}};
        keepalive 32;
    }

    server {
        listen       {{LISTEN}};
        server_name  localhost;

        root   "{{WWW}}";
        index  index.html;
        charset utf-8;

        # 入口页每次都重新取，免得旧的 index.html 继续引用旧的脚本
        location = /index.html {
            try_files /index.html =404;
            add_header Cache-Control "no-store, no-cache, must-revalidate" always;
        }

        location / {
            try_files $uri $uri/ /index.html;
            add_header Cache-Control "no-store, no-cache, must-revalidate" always;
        }

        # 文件名带哈希的静态资源可以长期缓存
        location ~* \.(js|css|png|jpg|jpeg|gif|ico|svg|woff|woff2|ttf|eot|wasm)$ {
            try_files $uri =404;
            expires 1y;
            add_header Cache-Control "public, immutable" always;
        }

        # JSON（配置、清单一类）文件名不带哈希：每次都重新取。找不到就是 404，不落到首页上。
        location ~* \.json$ {
            try_files $uri =404;
            add_header Cache-Control "no-store, no-cache, must-revalidate" always;
        }

        location = /version.json {
            try_files /version.json =404;
            add_header Cache-Control "no-store, no-cache, must-revalidate" always;
        }

        # 接口与校审附件都转给后端。^~ ：地址以 /api 开头就归这一条，不再去比上面按扩展名匹配的规则。
        location ^~ /api {
            proxy_pass http://stack_backend;
            proxy_http_version 1.1;
            proxy_set_header Host $host;
            proxy_set_header X-Real-IP $remote_addr;
            proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
            proxy_set_header X-Forwarded-Proto $scheme;
            proxy_set_header Upgrade $http_upgrade;
            proxy_set_header Connection $connection_upgrade;
            proxy_read_timeout 600s;
            proxy_send_timeout 600s;
            proxy_buffering off;
            client_body_buffer_size 128k;
            client_max_body_size 200m;
        }

        location ^~ /files/ {
            proxy_pass http://stack_backend;
            proxy_http_version 1.1;
            proxy_set_header Host $host;
            proxy_set_header X-Real-IP $remote_addr;
            proxy_read_timeout 600s;
        }
    }
}
NGINX
}

# ─────────────────────────── 每个服务怎么起 ───────────────────────────

# 给服务的环境变量：只从本机照搬这几个名字，别的一概不带。结果写进数组 SPEC_ENV。
base_env() {
    SPEC_ENV=()
    local name
    for name in HOME USER LOGNAME LANG LC_ALL TZ; do [[ -n "${!name-}" ]] && SPEC_ENV+=("$name=${!name}"); done
    SPEC_ENV+=("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
    if [[ "$PRIVATE_TEMP" == true ]]; then SPEC_ENV+=("TMPDIR=$TMP_DIR" "TEMP=$TMP_DIR" "TMP=$TMP_DIR"); fi
}
extra_env() {
    local prefix="$1." key field
    for key in "${!CFG[@]}"; do
        [[ "$key" == "$prefix"* ]] || continue
        field="${key#"$prefix"}"
        case "$field" in
            PLANT_SITE_TICKET_SECRET|PLANT_FORWARD_PROXY_SECRET) die 2 "请从本站的进程环境提供 $field，不要写入部署配置。" ;;
        esac
        SPEC_ENV+=("$field=${CFG[$key]}")
    done
}

# 物理内存 <= 20 GiB 或未启用交换区时，对未在 [backend.env] 显式指定的并发与内存池变量注入温和默认值。
AUTO_MEM_NOTE=''
backend_auto_mem_env() {
    AUTO_MEM_NOTE=''
    local mem_file="${1:-${STACK_MEMINFO_FILE:-/proc/meminfo}}"
    [[ -r "$mem_file" ]] || return 0
    local mem_kb swap_kb
    read -r mem_kb swap_kb < <(awk '/^MemTotal:/ { m = $2 } /^SwapTotal:/ { s = $2 } END { printf "%d %d\n", m + 0, s + 0 }' "$mem_file")
    (( mem_kb > 0 )) || return 0
    if (( mem_kb > 20971520 && swap_kb > 0 )); then return 0; fi
    local applied=() item key val
    for item in RAYON_NUM_THREADS=2 MALLOC_ARENA_MAX=2 AIOS_MODEL_READ_CONNECTIONS=2; do
        key="${item%%=*}"; val="${item#*=}"
        if ! cfg_has "backend.env.$key"; then
            SPEC_ENV+=("$key=$val")
            applied+=("$key=$val")
        fi
    done
    (( ${#applied[@]} > 0 )) || return 0
    local mem_gb why
    mem_gb=$(awk -v k="$mem_kb" 'BEGIN { printf "%.1f", k / 1048576 }')
    if (( swap_kb == 0 )); then why="物理内存 ${mem_gb} GB，无交换区"; else why="物理内存 ${mem_gb} GB"; fi
    AUTO_MEM_NOTE="低内存/无交换区保护（${why}）：自动设 ${applied[*]}（可在 [backend.env] 覆盖）"
}

# 算出一个服务的启动说明：SPEC_EXE、SPEC_ARGS、SPEC_CWD、SPEC_ENV、SPEC_LOG。$2 = secrets 时才带数据库账号。
service_spec() {
    local name="$1" secrets="${2-}"
    SPEC_LOG="$LOGS_DIR/$name/$name-$(date '+%Y%m%d-%H%M%S').log"
    AUTO_MEM_NOTE=''
    base_env
    case "$name" in
        database)
            SPEC_EXE="$DB_EXE"; SPEC_CWD=$(dirname "$DB_DATA_DIR")
            # 数据目录用相对写法（工作目录设成它的上一级），和 Windows 上的起法一样。
            SPEC_ARGS=(start --no-banner --bind "$DB_HOST:$DB_PORT" "rocksdb:$(basename "$DB_DATA_DIR")")
            SPEC_ENV+=("SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE=0")
            local db_item db_key db_val
            # RocksDB Block Cache 1 GiB + 写缓冲 64 MiB × 4，合计约 1.3 GiB，装进 [database] memory_limit_mb
            for db_item in SURREAL_ROCKSDB_BLOCK_CACHE_SIZE=1073741824 SURREAL_ROCKSDB_WRITE_BUFFER_SIZE=67108864 SURREAL_ROCKSDB_MAX_WRITE_BUFFER_NUMBER=4 SURREAL_ROCKSDB_MAX_OPEN_FILES=256 SURREAL_ROCKSDB_BACKGROUND_FLUSH=true; do
                db_key="${db_item%%=*}"; db_val="${db_item#*=}"
                if ! cfg_has "database.env.$db_key"; then SPEC_ENV+=("$db_key=$db_val"); fi
            done
            extra_env database.env
            if [[ "$secrets" == secrets ]]; then
                local user pass
                user=$(toml_top_get "$BACKEND_CONFIG" v_user); pass=$(toml_top_get "$BACKEND_CONFIG" v_password)
                [[ -n "$user" && -n "$pass" ]] || die 4 "后端配置 $BACKEND_CONFIG 里没有数据库账号（v_user / v_password 两个键）"
                SPEC_ENV+=("SURREAL_USER=$user" "SURREAL_PASS=$pass")
            fi ;;
        backend)
            SPEC_EXE="$BACKEND_EXE"; SPEC_CWD="$BACKEND_WORK"; SPEC_ARGS=()
            SPEC_ENV+=("DB_OPTION_FILE=$BACKEND_CONFIG" "AIOS_STORE_MODE=rocksdb" "PLANT_ASSET_ROOT=$BACKEND_WORK/assets" "GEN_MODEL_RUN_DIR=$BACKEND_WORK"
                "AIOS_DIRECT_INDEX_DIR=$BACKEND_WORK/direct-index" "AIOS_E3D_SCHEMA_ROOT=$BACKEND_SCHEMA" "AIOS_OPEN_BROWSER=0" "RUST_MIN_STACK=16777216" "RUST_BACKTRACE=1")
            [[ -n "$BACKEND_PLANT_UI" ]] && SPEC_ENV+=("PLANT_UI_WEB_ROOT=$BACKEND_PLANT_UI")
            # 只绑定本套启动且身份仍匹配的数据库，不探测其他站点。
            if [[ "$secrets" == secrets && "$DB_MANAGED" == true ]] && state_has database && record_is_ours database; then
                if ! cfg_has backend.env.AIOS_SURREAL_PID; then
                    SPEC_ENV+=("AIOS_SURREAL_PID=$(state_get database pid)")
                fi
                if ! cfg_has backend.env.AIOS_SURREAL_HARD_LIMIT_MB; then
                    SPEC_ENV+=("AIOS_SURREAL_HARD_LIMIT_MB=$DB_MEM_LIMIT_MB")
                fi
            fi
            backend_auto_mem_env
            extra_env backend.env ;;
        rs_server)
            SPEC_EXE="$RS_EXE"; SPEC_CWD="$RS_WORK"; SPEC_ARGS=()
            SPEC_ENV+=("AIOS_STORE_MODE=rocksdb" "AIOS_DATABASE_URL=$BACKEND_URL" "AIOS_STORAGE_VERSION_UPGRADE=off"
                "SESSION_COOKIE_SECURE=false" "RUST_BACKTRACE=1" "CORS_ALLOWED_ORIGINS=$(rs_cors_origins)")
            local ui_src; ui_src=$(rs_plant_ui_source)
            [[ "$ui_src" == *:* ]] && SPEC_ENV+=("PLANT_UI_WEB_ROOT=$RS_WORK/web")
            if [[ "$secrets" == secrets && -n "$RS_PLAT_UKEY" ]]; then
                SPEC_ENV+=("RS_SERVER_PLAT_UKEY=$RS_PLAT_UKEY")
            fi
            extra_env rs_server.env ;;
        frontend)
            SPEC_EXE="$FRONTEND_EXE"; SPEC_CWD="$FRONTEND_WORK"; SPEC_ARGS=(-p "$FRONTEND_WORK/" -c conf/nginx.conf)
            extra_env frontend.env ;;
    esac
}

# 数据库的内存硬上限：能用 systemd-run --scope 就套一层 MemoryMax（scope 模式原地 exec，进程号不变），
# 用不了就只提示、照常起。结果放在 MEM_LAUNCH 里，作为启动命令的前缀。
mem_limit_launcher() {
    MEM_LAUNCH=()
    (( DB_MEM_LIMIT_MB > 0 )) || return 0
    local user_flag=''; [[ "$(id -u)" -eq 0 ]] || user_flag='--user'
    if command -v systemd-run >/dev/null 2>&1 && systemd-run $user_flag --scope -q -p MemoryMax=64M true </dev/null >/dev/null 2>&1; then
        MEM_LAUNCH=(systemd-run $user_flag --scope -q -p "MemoryMax=${DB_MEM_LIMIT_MB}M" --)
        say "  数据库内存上限 ${DB_MEM_LIMIT_MB} MB（systemd scope MemoryMax）"
    else
        say "  ⚠ 这台机器用不了 systemd-run --scope，数据库不设内存硬上限（只靠 RocksDB 缓存参数）；不要这句提示就在 [database] 写 memory_limit_mb = 0"
    fi
}

# 起一个服务。setsid 让它脱离当前终端会话（关终端、断开 ssh 都不带走它）；sh 把自己的进程号写进 pid 文件、
# 把输入输出接好，然后原地换成服务本身，所以那个进程号就是服务的进程号。
start_service() {
    local name="$1" title; title=$(service_title "$name")
    service_spec "$name" secrets
    [[ -n "$AUTO_MEM_NOTE" ]] && say "  $AUTO_MEM_NOTE"
    mkdir -p "$RUN_DIR" "$(dirname "$SPEC_LOG")" "$SPEC_CWD"; [[ "$PRIVATE_TEMP" == true ]] && mkdir -p "$TMP_DIR"
    local pid_file="$RUN_DIR/$name.spawn.pid"; rm -f "$pid_file"
    if [[ "$site_signing_key$site_forward_key" == *$'\n'* || "$site_signing_key$site_forward_key" == *$'\r'* ]]; then
        die 2 '站点授权密钥不能包含换行符'
    fi
    MEM_LAUNCH=(); [[ "$name" == database ]] && mem_limit_launcher
    # 子 shell 里一路 exec 下去，不留下等着的 bash；输入输出都接到别处，锁文件（9 号）先关掉——
    # 否则服务会一直拿着入口的输出管道和这把锁，调用方读不到结束，下一条 stack 命令也拿不到锁。
    (
        cd "$SPEC_CWD" || exit 1
        exec 9>&-
        if [[ "$name" == rs_server ]]; then
            exec 3< <(printf '%s\n%s\n' "$site_signing_key" "$site_forward_key")
        elif [[ "$name" == backend ]]; then
            exec 3< <(printf '%s\n' "$site_signing_key")
        fi
        exec ${MEM_LAUNCH[@]+"${MEM_LAUNCH[@]}"} env -i "${SPEC_ENV[@]}" setsid sh -c '
            if [ "$1" = backend ] || [ "$1" = rs_server ]; then
                IFS= read -r PLANT_SITE_TICKET_SECRET <&3 || exit 1
                if [ -n "$PLANT_SITE_TICKET_SECRET" ]; then export PLANT_SITE_TICKET_SECRET; fi
                if [ "$1" = rs_server ]; then
                    IFS= read -r PLANT_FORWARD_PROXY_SECRET <&3 || exit 1
                    if [ -n "$PLANT_FORWARD_PROXY_SECRET" ]; then export PLANT_FORWARD_PROXY_SECRET; fi
                fi
                exec 3<&-
            fi
            shift
            echo $$ > "$1"; log="$2"; shift 2; exec "$@" </dev/null >>"$log" 2>&1' stack-spawn "$name" "$pid_file" "$SPEC_LOG" "$SPEC_EXE" "${SPEC_ARGS[@]}" </dev/null >/dev/null 2>&1
    ) &
    local pid='' waited=0
    while (( waited < 150 )); do pid=$(cat "$pid_file" 2>/dev/null || true); [[ -n "$pid" ]] && break; sleep 0.1; waited=$(( waited + 1 )); done
    [[ -n "$pid" ]] || die 4 "$title 没能起来：15 秒内没有等到启动结果（$pid_file）"
    # 等这个进程号上的程序从 sh 换成服务自己
    waited=0
    while (( waited < 150 )); do
        proc_alive "$pid" || break
        [[ "$(proc_exe "$pid")" == "$SPEC_EXE" ]] && { state_record "$name" "$pid" "$SPEC_LOG"; say "  已起：进程 $pid，输出写到 $SPEC_LOG"; return 0; }
        sleep 0.1; waited=$(( waited + 1 ))
    done
    show_log_tail "$SPEC_LOG"
    die 4 "$title 一起来就退出了"
}

# 服务输出的最后几行。可能带账号信息的行不回显。
show_log_tail() {
    [[ -f "$1" ]] || return 0
    say "  日志 $1 的最后几行："
    tail -n "${2:-15}" "$1" | sed -e 's/\x1b\[[0-9;]*m//g' | while IFS= read -r line; do
        if [[ "${line,,}" =~ root\ user|credential|password|passwd|secret|token ]]; then say '    （这一行可能带账号信息，不回显；要看请直接打开日志文件）'; else say "    $(limit_text "$line" 300)"; fi
    done
}

# ─────────────────────────── 检查：这个服务算不算起好了 ───────────────────────────
# 结果写进 H_OK（0 / 1）、H_VERSION、H_DETAIL、H_REASON、H_CHECKED；后端的健康应答原文在 H_JSON。

service_health() {
    local name="$1"
    H_OK=0; H_VERSION=''; H_DETAIL=''; H_REASON=''; H_CHECKED=''; H_JSON=''
    case "$name" in
        database)
            local url="http://$DB_PROBE_HOST:$DB_PORT/version"
            H_CHECKED="GET $url 要回 2.1.x 的版本号"
            http_get "$url" 3 || { H_REASON="没有应答（$HTTP_ERROR）"; return 1; }
            local body="${HTTP_BODY//[$'\r\n']/}"
            if [[ ! "$body" =~ (^|[^0-9])2\.1\.[0-9] ]]; then H_REASON="这个端口上答话的不是 2.1.x 的数据库，而是「$(limit_text "$body" 80)」。本系统只能用自带的 2.1.4；不要按 3.x 的提示去迁移数据"; return 1; fi
            H_OK=1; H_VERSION="$body" ;;
        backend)
            local url="$BACKEND_URL/api/v1/health"
            H_CHECKED="GET $url 要有应答、应答来自本套的后端、并且它已经连上数据库"
            http_get "$url" 8; if (( HTTP_STATUS == 0 )); then H_REASON="没有应答（$HTTP_ERROR）"; return 1; fi
            is_json "$HTTP_BODY" || { H_REASON="应答不是健康检查的格式（HTTP $HTTP_STATUS）"; return 1; }
            H_JSON="$HTTP_BODY"
            H_VERSION=$(json_get "$H_JSON" '.build_id'); [[ -n "$H_VERSION" ]] || H_VERSION=$(json_get "$H_JSON" '.version')
            if [[ "$(json_get "$H_JSON" '.mode')" == setup ]]; then H_REASON='设置模式，先在向导页中完成配置'; return 1; fi
            local bind; bind=$(json_get "$H_JSON" '.http.bind_addr')
            if [[ -n "$bind" && "$bind" != *":$BACKEND_PORT" ]]; then H_REASON="应答来自另一个后端（它监听 $bind），不是本套的"; return 1; fi
            if [[ "$(printf '%s' "$H_JSON" | "$JQ" -r '.sul_db.connected == true')" != true ]]; then H_REASON='后端有应答，但它还没连上数据库（sul_db.connected 不是 true）'; return 1; fi
            if [[ "$HTTP_STATUS" != 200 ]]; then H_REASON="后端健康检查返回 HTTP $HTTP_STATUS"; return 1; fi
            if [[ "$(json_get "$H_JSON" '.project')" != "$PROJECT_NAME" ]]; then H_REASON='后端工程名与本套配置不符'; return 1; fi
            if [[ -f "$ROOT/release.json" ]]; then
                local expected; expected=$("$JQ" -r '.components[] | select(.id == "backend") | .build_id // empty' "$ROOT/release.json" 2>/dev/null)
                if [[ -z "$expected" || "$(json_get "$H_JSON" '.build_id')" != "$expected" ]]; then H_REASON='后端 build_id 与 release.json 不符'; return 1; fi
            fi
            local status; status=$(json_get "$H_JSON" '.status')
            H_OK=1; H_DETAIL="已连数据库；自报 status=$status"
            if [[ "$status" != ok ]]; then
                H_DETAIL+="（降级项：$(json_get "$H_JSON" '(.degraded_sections // []) | join(",")')；阻断项：$(json_get "$H_JSON" '(.blocking_conditions // []) | join(",")')）"
            fi ;;
        rs_server)
            local url="$RS_URL/api/metadata/meta"
            H_CHECKED="GET $url 要有应答，并且它连的是本套的数据库"
            http_get "$url" 8 || { H_REASON="没有应答（$HTTP_ERROR）"; return 1; }
            is_json "$HTTP_BODY" || { H_REASON='应答不是预期的格式'; return 1; }
            H_JSON="$HTTP_BODY"
            H_VERSION="rs-server $(json_get "$H_JSON" '.version')"
            local db_addr; db_addr=$(json_get "$H_JSON" '.database.address'); db_addr="${db_addr%/}"
            if [[ -n "$db_addr" && "$db_addr" != *":$DB_PORT" ]]; then H_REASON="应答来自另一个 rs-server（它连的数据库是 $db_addr），不是本套的"; return 1; fi
            H_OK=1; H_DETAIL="连的是本套的数据库；项目 $(json_get "$H_JSON" '.project.name')" ;;
        frontend)
            local url="http://127.0.0.1:$FRONTEND_PORT"
            H_CHECKED="GET $url/ 要回前端首页，并且经它转发的 /api/v1/health 来自本套的后端"
            http_get "$url/" 8 || { H_REASON="没有应答（$HTTP_ERROR）"; return 1; }
            [[ "$HTTP_BODY" == *'id="app"'* ]] || { H_REASON='应答不是前端首页（里面没有 id="app"）'; return 1; }
            http_get "$url/api/v1/health" 8; if (( HTTP_STATUS == 0 )); then H_REASON="首页有了，但经前端转发的后端健康检查没通（$HTTP_ERROR）"; return 1; fi
            is_json "$HTTP_BODY" || { H_REASON="首页有了，但经前端转发的后端健康检查没有拿到正常应答（HTTP $HTTP_STATUS）。多半是后端没在跑"; return 1; }
            local bind; bind=$(json_get "$HTTP_BODY" '.http.bind_addr')
            if [[ "$(json_get "$HTTP_BODY" '.mode')" == setup || "$bind" != *":$BACKEND_PORT" ]]; then H_REASON="前端把接口请求转给了别的后端（那一个监听「$bind」），不是本套的 $BACKEND_PORT"; return 1; fi
            H_OK=1; H_VERSION="plant3d-web $("$JQ" -r '.version // empty' "$FRONTEND_ROOT/version.json" 2>/dev/null)（nginx）"; H_DETAIL='接口请求转给本套的后端' ;;
    esac
    (( H_OK == 1 ))
}

# 等一个刚起的服务通过检查。进程中途退出、或到点还没通过，都算没起好。
wait_ready() {
    local name="$1" title timeout started pid
    title=$(service_title "$name"); timeout=$(service_timeout "$name"); started=$SECONDS; pid=$(state_get "$name" pid)
    while true; do
        if service_health "$name"; then say "  ✓ $title 起好了（$(( SECONDS - started )) 秒）：$H_VERSION${H_DETAIL:+；$H_DETAIL}"; return 0; fi
        if ! proc_alive "$pid"; then say "  ✗ $title：进程 $pid 退出了"; show_log_tail "$(state_get "$name" log)"; die 4 "$title 起来之后又退出了"; fi
        if (( SECONDS - started >= timeout )); then say "  ✗ $title：等了 $timeout 秒还没通过（$H_REASON）"; show_log_tail "$(state_get "$name" log)"; die 4 "$title 在 $timeout 秒内没有起好"; fi
        sleep 1
    done
}

# ─────────────────────────── 预检 ───────────────────────────

PROBLEMS=0; FIRST_PROBLEM=''
problem() { say "  ✗ $1"; [[ -n "${2-}" ]] && say "      怎么办：$2"; (( PROBLEMS == 0 )) && FIRST_PROBLEM="$1"; PROBLEMS=$(( PROBLEMS + 1 )); }
note() { say "  · $1"; }

# 预检分成几块：up 和 doctor 全做；只起一个服务（start）时只做和那个服务有关的几块。
check_tools() {
    local tool
    for tool in curl awk ss setsid flock realpath; do command -v "$tool" >/dev/null 2>&1 || problem "这台机器上没有 $tool" '装上它（Ubuntu：apt install curl iproute2 util-linux coreutils gawk）'; done
    [[ -n "$JQ" && -x "$JQ" ]] || problem '找不到 jq（读后端的应答、写状态文件都要它）' "把 jq 放到 $ROOT/bin/jq，或者 apt install jq"
    return 0
}
check_exe_of() {
    local name="$1" exe title; exe=$(service_exe "$name"); title=$(service_title "$name")
    if [[ ! -f "$exe" ]]; then problem "${title}程序不在：$exe" "检查配置里这个服务的 exe（相对路径相对运行目录 $ROOT）"; return 0; fi
    [[ -x "$exe" ]] || problem "${title}程序没有执行权限：$exe" "chmod +x $exe"
    [[ -L "$exe" ]] && problem "${title}程序是一个符号链接：$exe" '入口按程序的真实路径认进程，请把程序文件本身放在这里'
    if [[ "$REQUIRE_UNDER_ROOT" == true ]] && ! under_root "$exe"; then problem "${title}程序不在运行目录下面：$exe" "把它放到 $ROOT 下面（入口靠程序路径认进程），或者写 [guard] require_exe_under_root = false"; fi
    return 0
}
check_backend_inputs() {
    [[ -f "$BACKEND_TEMPLATE" ]] || problem "后端配置模板不在：$BACKEND_TEMPLATE" '检查 [backend] config_template'
    compgen -G "$BACKEND_RESOURCE/surreal/*.surql" >/dev/null || problem "数据库函数脚本不在：$BACKEND_RESOURCE/surreal/*.surql" '检查 [backend] resource_dir'
    [[ -f "$BACKEND_SCHEMA/$E3D_VERSION/manifest.json" ]] || problem "E3D 库结构定义不在：$BACKEND_SCHEMA/$E3D_VERSION/manifest.json" '检查 [backend] schema_root 和 [project] e3d_version'
    [[ -d "$E3D_ROOT/$PROJECT_FOLDER" ]] || problem "E3D 工程目录不在：$E3D_ROOT/$PROJECT_FOLDER" '检查 [project] e3d_root 和 name（name 是工程根目录下面那个文件夹的名字）'
    return 0
}
check_rs_inputs() {
    [[ -d "$RS_TEMPLATE" ]] || problem "rs-server 模板目录不在：$RS_TEMPLATE" '检查 [rs_server] template_dir'
    [[ -d "$RS_TEMPLATE/resource" ]] || problem "rs-server 的 resource 目录不在：$RS_TEMPLATE/resource" '检查 [rs_server] template_dir'
    return 0
}
# root 启动时 nginx 按模板的 user 或编译默认值降权。普通账户启动时保留当前身份。
check_nginx_access() {
    local user group build directive path asset='' parent
    local -a identity=() files=("$FRONTEND_ROOT/index.html") dirs=()
    if (( EUID == 0 )); then
        directive=''
        if [[ -n "$FRONTEND_TEMPLATE" ]]; then
            [[ -f "$FRONTEND_TEMPLATE" && -r "$FRONTEND_TEMPLATE" ]] || { problem "无法读取 nginx 模板 $FRONTEND_TEMPLATE" '检查 [frontend] conf_template'; return; }
            directive=$(sed 's/#.*//' "$FRONTEND_TEMPLATE" | awk -v RS=';' '$1=="user" {print $2,$3; exit}')
        fi
        if [[ -n "$directive" ]]; then
            read -r user group <<<"$directive"
            group=${group:-$user}
        else
            build=$("$FRONTEND_EXE" -V 2>&1) || { problem '读不到 nginx 编译时的工作账户' '检查 nginx -V 或配置明确的 user 指令'; return; }
            user=nobody
            [[ "$build" =~ --user=([^[:space:]]+) ]] && user=${BASH_REMATCH[1]}
            group=$user
            if [[ "$build" =~ --group=([^[:space:]]+) ]]; then group=${BASH_REMATCH[1]}
            elif [[ "$user" == nobody ]] && ! getent group nobody >/dev/null; then group=nogroup; fi
        fi
        if ! command -v setpriv >/dev/null || [[ "$(id -u -- "$user" 2>/dev/null)" == 0 ]]; then
            problem "无法安全核对 nginx 工作账户 $user" '安装 util-linux 并使用非 root 工作账户'
            return
        fi
        identity=(setpriv --reuid="$user" --regid="$group" --init-groups --)
        "${identity[@]}" test -x / 2>/dev/null || { problem "无法切换到 nginx 工作账户 $user:$group" '核对用户、组和 setpriv 权限'; return; }
        note "nginx 工作账户 $user:$group"
    else
        user=$(id -un)
        note "nginx 沿用启动账户 $user。与站点共用身份，文件权限无法隔离私密配置和数据"
    fi

    # 优先选择首页实际引用的本地脚本。无外链脚本的页面再查静态文件。
    asset=$(grep -oE '(src|href)="[^"]+\.(m?js|css)([?#][^"]*)?"' "$FRONTEND_ROOT/index.html" |
        cut -d'"' -f2 | grep -vE '(^//|:)' | head -n 1)
    if [[ -n "$asset" ]]; then
        asset=${asset%%[?#]*}
        files+=("$FRONTEND_ROOT/${asset#/}")
    else
        asset=$(find "$FRONTEND_ROOT" -type f \( -name '*.js' -o -name '*.mjs' -o -name '*.css' \) -print -quit)
        [[ -z "$asset" ]] || files+=("$asset")
    fi
    for path in "${files[@]}"; do
        dirs=()
        parent=$(dirname -- "$path")
        while [[ "$parent" != / ]]; do dirs=("$parent" "${dirs[@]}"); parent=$(dirname -- "$parent"); done
        for parent in "${dirs[@]}"; do
            if ! "${identity[@]}" test -x "$parent"; then
                problem "nginx 工作账户 $user 不能遍历 $parent" '换到可遍历的安装目录，或只给工作账户补齐路径的执行权。不要递归开放整站'
                return
            fi
        done
        if [[ ! -f "$path" ]] || ! "${identity[@]}" test -r "$path"; then
            problem "nginx 工作账户 $user 不能读取 $path" '检查文件是否存在，只给工作账户开放首页和静态资源的读取权'
            return
        fi
    done
    (( EUID == 0 )) || return 0
    local -a private=("$CONFIG_PATH" "$BACKEND_CONFIG" "$RS_CONFIG" "$RUN_DIR/gui/agent.token")
    [[ "$DB_MANAGED" == true ]] && private+=("$DB_DATA_DIR")
    for path in "${private[@]}"; do
        [[ -e "$path" ]] || continue
        if "${identity[@]}" test -r "$path" || { [[ -d "$path" ]] && "${identity[@]}" test -x "$path"; }; then
            problem "nginx 工作账户 $user 能访问站点私密路径 $path" '限制该路径的访问权限，保留启动账户的访问权'
        fi
    done
    return 0
}

check_frontend_inputs() {
    [[ -f "$FRONTEND_ROOT/index.html" ]] || problem "前端产物不在：$FRONTEND_ROOT/index.html" '检查 [frontend] root'
    [[ -f "$(dirname "$FRONTEND_EXE")/conf/mime.types" ]] || problem "nginx 的 mime.types 不在：$(dirname "$FRONTEND_EXE")/conf/mime.types" '把 nginx 自带的 mime.types 放到 nginx 程序旁边的 conf/ 下面'
    if [[ -x "$FRONTEND_EXE" && -f "$FRONTEND_ROOT/index.html" ]]; then check_nginx_access; fi
    return 0
}
# 端口：要么空着，要么就是本套记着的那个进程在听；受保护的端口本套不许用。
check_port_of() {
    local name="$1" port title owners owner ours=0
    port=$(service_port "$name"); title=$(service_title "$name")
    if [[ " $PROTECT_PORTS " == *" $port "* ]]; then problem "$title 的端口 $port 在 [guard] protect_ports 里" '给这个服务换一个端口'; return 0; fi
    owners=$(port_owners "$port")
    [[ -z "$owners" ]] && return 0
    if state_has "$name" && record_is_ours "$name"; then
        local recorded; recorded=$(state_get "$name" pid)
        for owner in $owners; do [[ "$owner" == "$recorded" || "$(proc_field "$owner" 2)" == "$recorded" ]] && ours=1; done
        (( ours == 1 )) && { note "$title 已经在跑（进程 $recorded，端口 $port）"; return 0; }
    elif adopt_service "$name" false; then
        note "$title 已经在跑，可认领（进程 $ADOPTED_PID，端口 $port）"
        return 0
    fi
    problem "$title 的端口 $port 被别的进程占着：$(proc_brief "$(printf '%s\n' $owners | head -1)")" '那个进程不是本套起的，入口不会动它。停掉它，或把配置里这个服务的 port 换一个'
    return 0
}

preflight() {
    PROBLEMS=0; FIRST_PROBLEM=''
    check_tools
    (( PROBLEMS > 0 )) && return 1
    local name
    for name in $(enabled_services); do check_exe_of "$name"; done
    check_backend_inputs
    [[ "$RS_ENABLED" == true ]] && check_rs_inputs
    [[ "$FRONTEND_ENABLED" == true ]] && check_frontend_inputs
    for name in $(enabled_services); do check_port_of "$name"; done

    if [[ "$DB_MANAGED" == true && -x "$DB_EXE" ]]; then
        local version; version=$(cd "$ROOT" && timeout 60 "$DB_EXE" version 2>&1 | head -1)
        if [[ "$version" =~ (^|[^0-9])2\.1\.[0-9] ]]; then note "数据库程序：$version"
        else problem "数据库程序的版本不对：$DB_EXE version 的输出是「$(limit_text "$version" 100)」" '换成本系统自带的那一份（自家分支的 2.1.4）。装成 3.x 会要求做不可逆的数据迁移，不要照做'; fi
    fi
    if [[ -x "$BACKEND_EXE" ]]; then
        local version; version=$(cd "$ROOT" && timeout 60 "$BACKEND_EXE" version 2>&1 | head -1)
        if [[ -n "$version" ]]; then note "后端程序：$(limit_text "$version" 150)"; else problem "后端程序跑不起来：$BACKEND_EXE version 没有输出" '确认这是 64 位 Linux 上能运行的那一份后端程序（ldd 看一下缺不缺动态库）'; fi
    fi

    local free; free=$(mem_available_gb)
    if (( MIN_FREE_GB > 0 )) && awk -v f="$free" -v m="$MIN_FREE_GB" 'BEGIN { exit !(f < m) }'; then problem "内存余量不够开工：可用内存只有 $free GB，[guard] min_commit_free_gb 要 $MIN_FREE_GB GB" '等别的程序放出内存再来；或确认这台机器够用后调低这条线'
    else note "可用内存 $free GB"; fi
    local disk_dir="$ROOT"; [[ -d "$disk_dir" ]] || disk_dir=$(dirname "$ROOT")
    local disk_free mount
    read -r disk_free mount < <(df -Pk -- "$disk_dir" 2>/dev/null | awk 'NR == 2 { printf "%.1f %s\n", $4 / 1048576, $6 }')
    if [[ -n "${disk_free:-}" ]]; then
        if awk -v f="$disk_free" -v m="$MIN_DISK_FREE_GB" 'BEGIN { exit !(f < m) }'; then problem "磁盘余量不够：$mount 只剩 $disk_free GB，[guard] min_disk_free_gb 要 $MIN_DISK_FREE_GB GB" '清出空间，或把 [stack] root 挪到别的盘'
        else note "$mount 剩余 $disk_free GB"; fi
    fi
    (( PROBLEMS == 0 ))
}

# ─────────────────────────── 状态 ───────────────────────────
# 一个服务此刻的状态，写进 S_* 变量。S_STATE：stopped / ok / bad。

service_state() {
    local name="$1" port owners pid=0
    port=$(service_port "$name")
    H_JSON=''; S_STATE=stopped; S_REASON=''; S_PID=0; S_VERSION=''; S_START=''; S_MEM=0; S_LOG=''; S_DETAIL=''; S_CHECKED=''; S_NEXT=''
    owners=$(port_owners "$port")
    if state_has "$name" && record_is_ours "$name"; then
        pid=$(state_get "$name" pid); S_LOG=$(state_get "$name" log)
    elif adopt_service "$name" false; then
        pid="$ADOPTED_PID"; S_LOG=$(ls -1t "$LOGS_DIR/$name/"*.log 2>/dev/null | head -1 || true)
    elif ! state_has "$name"; then
        if [[ -n "$owners" ]]; then
            S_STATE=bad; S_CHECKED="本套有没有起它的记录；端口 $port 上有没有进程在听"
            S_REASON="本套没起它，但端口 $port 被别的进程占着：$(proc_brief "$(printf '%s\n' $owners | head -1)")"
            S_NEXT='那个进程不是本套起的，入口不会动它。停掉它，或把配置里这个服务的 port 换一个，再运行 stack up'
        fi
        return 0
    else
        S_LOG=$(state_get "$name" log)
        S_STATE=bad; S_CHECKED="本套记下的那个进程（进程号 $(state_get "$name" pid)，起于 $(state_get "$name" startedAt)）还在不在、是不是原来那一个"
        S_REASON="$RECORD_WHY。本套上次起它是在 $(state_get "$name" startedAt)"; S_NEXT='运行 stack up：它会把这一个重新起起来，别的服务不动'
        [[ -n "$owners" ]] && { S_REASON+="；端口 $port 现在被 $(proc_brief "$(printf '%s\n' $owners | head -1)") 占着"; S_NEXT="端口 $port 现在被别的进程占着，入口不会动它。先停掉那个进程（或换端口），再运行 stack up"; }
        return 0
    fi
    S_PID="$pid"; S_START=$(proc_started_at "$S_PID" '%H:%M:%S'); S_MEM=$(proc_mem_gb "$S_PID")
    service_health "$name" || true
    S_VERSION="$H_VERSION"; S_DETAIL="$H_DETAIL"; S_CHECKED="$H_CHECKED"
    if (( H_OK == 1 )); then S_STATE=ok
    else S_STATE=bad; S_REASON="进程在，但检查没通过：$H_REASON"; S_NEXT='如果是刚起来，过一会儿再运行 stack status；如果它依赖的服务（前端依赖后端，后端依赖数据库）不正常，先运行 stack up 把那个补起来；一直不好就 stack down 之后再 stack up'; fi
}

state_word() { case "$1" in ok) printf '正常' ;; bad) printf '不正常' ;; *) printf '没在跑' ;; esac; }

# status 和 smoke 共用诊断。只返回库号和已知状态，不把原始健康应答写入报告。
diagnostics() {
    local health="${1:-null}" service_ok="$2" dbs="${3:-null}"
    printf '%s\n%s\n' "$health" "$dbs" | "$JQ" -cs --arg ok "$service_ok" '
        .[0] as $h | .[1] as $d
        | ([ $h.mdb_closure.unresolved[]?.dbnums[]? | numbers ] | unique) as $missing
        | ($h.degraded_sections // []) as $sections
        | (if $ok != "true" or $h.mode == "setup" or $h.sul_db.connected != true or
                ($h.blocking_conditions|type) != "array" or ($h.blocking_conditions|length) > 0 or
                ($h.build_id|type) != "string" or $h.build_id == "" or
                ($h.storage_version.caught_up == false and $h.storage_version.stored != null)
           then "failed"
           elif $h.status == "ok" and ($h.degraded_sections|type) == "array" and ($sections|length) == 0 then "ok"
           elif $h.status == "degraded" and ($sections|length) > 0 and ($sections - ["mdb_closure","room"]|length) == 0 then "ok"
           else "failed" end) as $service
        | (if $h == null then "unknown"
           elif ($missing|length)>0 or $h.mdb_closure.status == "degraded" or
               ($sections | index("mdb_closure") != null or index("room") != null) then "degraded"
           elif $h.mdb_closure.status == "ok" and $h.essential_data.verdict == "ready" and
               $h.essential_data.total > 0 and $h.essential_data.total == $h.essential_data.reached then "ok"
           else "unknown" end) as $project
        | [$d.dbnums[]? | select((.db_type // "" | ascii_upcase) == "DESI")
            | {dbnum: .dbnum, state: (
                if .initialized == false then "uninitialized"
                elif .initialized != true or (.dbnum|type) != "number" then "unknown"
                elif .model_verdict == "in_sync" then "in_sync"
                elif .model_verdict == "not_judged" then "not_judged"
                elif .model_verdict == "lagging" or .model_verdict == "missing" then .model_verdict
                else "unknown" end)}] as $models
        | {services: $service, project: $project, missing_dbnums: $missing,
           model_sync: (if ($models|length) == 0 then "unknown" elif all($models[]; .state == "in_sync") then "in_sync" else "incomplete" end),
           design_libraries: $models,
           next: (if $service == "failed" then "先核对服务连接、版本、工程和阻断项，再运行 ./stack.sh smoke"
                  elif $project == "degraded" then "核对 MDB 和工程搜索路径，补齐缺库后复查房间与模型，再运行 ./stack.sh smoke"
                  elif $project == "unknown" then "检查工程和必备库状态，再运行 ./stack.sh smoke"
                  else "在面板核对所需设计库的初始化和模型同步状态" end)}
    ' 2>/dev/null || printf '%s' '{"services":"failed","project":"unknown","missing_dbnums":[],"model_sync":"unknown","design_libraries":[],"next":"核对后端响应格式"}'
}

show_diagnostics() {
    local report="$1"
    say "$("$JQ" -r '
        "  服务 \(.services)，工程完整性 \(.project)，设计库模型同步 \(.model_sync)" +
        (if (.missing_dbnums|length)>0 then "\n  缺失库号 \(.missing_dbnums|map(tostring)|join("、"))，相关模型和房间归属可能不完整" else "" end) +
        (if (.design_libraries|length)>0 then "\n  当前库列表中的设计库 \(.design_libraries|length) 个，已同步 \([.design_libraries[]|select(.state=="in_sync")]|length) 个。" +
            ([.design_libraries[]|select(.state!="in_sync")|"\(.dbnum) \(.state)"][:12] | join("、")) else "" end) +
        "\n  房间和面板统计来自房间参照模型，可预览房间数需按选定设计库另查。" +
        "\n  \(.next)"
    ' <<<"$report")"
}

# 保留原有字段，另用 diagnostics 汇总服务、工程和设计库。
# 后端的健康应答原文留在 STATUS_BACKEND_HEALTH 里，调用方拿它说必备数据。
# 返回不正常的服务个数。
show_status() {
    local as_json="$1" name bad=0 rows='[]' notes=() service_ok=true dbs=null report
    STATUS_BACKEND_HEALTH=''
    [[ "$as_json" == true ]] || say "$(pad 服务 11)$(pad 状态 8)$(pad 端口 7)$(pad 进程号 9)$(pad 起于 10)$(pad 内存 9)版本 / 说明"
    for name in $(enabled_services); do
        service_state "$name"
        [[ "$name" == backend ]] && STATUS_BACKEND_HEALTH="$H_JSON"
        [[ "$S_STATE" == bad ]] && bad=$(( bad + 1 ))
        [[ "$S_STATE" == ok ]] || service_ok=false
        if [[ "$as_json" == true ]]; then
            rows=$(printf '%s' "$rows" | "$JQ" -c --arg name "$name" --arg title "$(service_title "$name")" --arg state "$S_STATE" --arg port "$(service_port "$name")" --arg pid "$S_PID" \
                --arg version "$S_VERSION" --arg detail "$S_DETAIL" --arg reason "$S_REASON" --arg next "$S_NEXT" --arg checked "$S_CHECKED" --arg log "$S_LOG" --arg mem "$S_MEM" \
                '. + [{name: $name, title: $title, state: $state, port: ($port | tonumber), pid: ($pid | tonumber), version: $version, detail: $detail, reason: $reason, next: $next, checked: $checked, log: $log, mem_gb: ($mem | tonumber)}]')
        else
            local pid_text='' mem_text='' tail_text="$S_VERSION${S_DETAIL:+；$S_DETAIL}"
            (( S_PID > 0 )) && { pid_text="$S_PID"; mem_text="$S_MEM GB"; }
            [[ "$S_STATE" == bad ]] && tail_text="$S_REASON"
            say "$(pad "$(service_title "$name")" 11)$(pad "$(state_word "$S_STATE")" 8)$(pad "$(service_port "$name")" 7)$(pad "$pid_text" 9)$(pad "$S_START" 10)$(pad "$mem_text" 9)$tail_text"
            [[ "$S_STATE" == bad && -n "$S_NEXT" ]] && notes+=("  $(service_title "$name")：$S_NEXT")
        fi
    done
    if [[ -n "$STATUS_BACKEND_HEALTH" ]] && http_get "$BACKEND_URL/api/v1/dbnums" 5 && is_json "$HTTP_BODY"; then dbs="$HTTP_BODY"; fi
    report=$(diagnostics "$STATUS_BACKEND_HEALTH" "$service_ok" "$dbs")
    if [[ "$as_json" == true ]]; then
        essential_kind "$STATUS_BACKEND_HEALTH"
        storage_version_kind "$STATUS_BACKEND_HEALTH"
        "$JQ" --arg name "$NAME" --argjson services "$rows" --argjson rooms "$R_JSON" --argjson sv "$SV_JSON" --argjson essential "$E_JSON" \
            '{name: $name, services: $services, rooms: $rooms, storage_version: $sv, essential: $essential, diagnostics: .}' <<<"$report"
    else
        show_diagnostics "$report"
        local line; for line in "${notes[@]+"${notes[@]}"}"; do say "$line"; done
    fi
    return "$bad"
}

# ─────────────────────────── 房间参照模型与库版本 ───────────────────────────

R_PRESENT=false; R_STATUS=unknown; R_PHASE=''; R_PROGRESS_PHASE=''; R_GENERATION=''
R_ROOMS=0; R_PANELS_READY=0; R_PANELS_TOTAL=0; R_PANELS_DONE=0; R_PANELS_TO_GEN=0
R_EDGE_IN_FLIGHT=false; R_REASON=''; R_PROBLEMS=''; R_OWED=''; R_DBNUMS_DONE=0; R_DBNUMS_TOTAL=0
R_EXPLICIT_LOADING=false; R_EXPLICIT_BLOCKED=false; R_QUEUE_PAUSED=false
R_REINIT_KNOWN=false; R_REINIT_JSON=null; R_JSON=null

ROOM_JQ='
def as_int: (tonumber? // 0) | if . < 0 then 0 else floor end;
def opt_int: if . == null or (. | type) == "boolean" then null else (tonumber? | select(. != null and . >= 0) | floor) end;
def text: if . == null then "" else tostring end;
def cut($n): if length > $n then .[0:$n] + " …" else . end;
def comma: tostring | explode | reverse | [range(0; length; 3) as $i | .[$i:$i+3]] | map(reverse | implode) | reverse | join(",");
(.room_build // null) as $rb
| ($rb.resident // null) as $res
| (.initialization // null) as $init
| ($init.room_bootstrap // null) as $boot
| ($res.progress // null) as $prog
| (($res | type) == "object") as $present
| [($res.problems // [])[] | select(. != null and (. | tostring) != "") | tostring] as $problems
| [($rb.alignment_debt.owed_dbnums // [])[] | .dbnum? | tonumber? | select(. != null) | floor] as $owed
| ($prog.edge_recompute_in_flight == true) as $edge
| ($prog.dbnums_done | as_int) as $db_done
| ($prog.dbnums_total | as_int) as $db_total
| ($prog.panels_done | as_int) as $pan_done
| ($prog.panels_total | as_int) as $pan_to_gen
| ($prog.phase | text) as $prog_phase
| ($res.rooms | as_int) as $rooms
| ($res.panels_ready | as_int) as $pan_ready
| ($res.registered_panels | as_int) as $pan_total
| ([($res.phase | text), ($boot.stage | text), $prog_phase] | map(select(. != "")) | first // "") as $phase
| ($res.generation | text) as $gen
| ([($res.last_failure.reason? | text), (($boot.failure_samples // [])[]? | text), ($problems[0]? // ""), ($res.reason | text)] | map(select(. != "")) | first // "") as $reason
| ($res.status | text) as $rstat
| ($boot.status | text) as $bstat
| ($init.startup_rooms_pending == true) as $pending
| ($rstat == "blocked" or $bstat == "blocked") as $exp_blocked
| ($rstat == "loading" or $bstat == "initializing" or $pending) as $exp_loading
| (if (["ready","loading","degraded","blocked","unsupported","disabled"] | index($rstat)) != null then $rstat
   elif $bstat == "blocked" then "blocked"
   elif $bstat == "initializing" then "loading"
   elif $bstat == "partial" then "degraded"
   elif $bstat == "ready" then "ready"
   elif $pending then "loading"
   else "unknown" end) as $status
| (($rb | type) == "object" and ($rb | has("reinit"))) as $reinit_known
| ($rb.reinit // null) as $rr
| (if ($rr | type) == "object" and (($rr.state | text) != "") then
    ($rr.state | text) as $rs
    | ($rr.generate // null) as $rg
    | ($rr.recompute // null) as $rc
    | ($rr.startup // null) as $ru
    | ($rg.funnel // null) as $rf
    | ($rc.targets | opt_int | if . != null and . > 0 then . else null end) as $libs
    | (($rc.failed | opt_int) // 0) as $libs_failed
    | [($rc.libraries // [])[] | select(. != null and .stamped == false) | ("\(.dbnum)" + (if (.detail | text) != "" then "（\(.detail | text | cut(80))）" else "" end))][0:3] as $failed_libs
    | ($ru.action | text) as $su_act
    | ($ru.error | text | cut(600)) as $su_err
    | ($ru.duration_ms | opt_int) as $su_ms
    | {
        state: $rs,
        stage: ($rr.stage | text),
        started_at: ($rr.started_at | text),
        duration_ms: ($rr.duration_ms | opt_int),
        error: ($rr.error | text | cut(600)),
        cleared: ($rr.clear_committed == true or $rr.cleared_before == true),
        rooms: ($rg.rooms | opt_int),
        panels: ($rg.panels | opt_int),
        funnel: (if ($rf | type) == "object" then "候选节点 \((($rf.candidates | opt_int) // 0) | comma) 个 → 名称含关键字 \((($rf.keyword_hits | opt_int) // 0) | comma) 个 → 房间号合规 \((($rf.compliant | opt_int) // 0) | comma) 个" else "" end),
        libraries: $libs,
        libraries_failed: $libs_failed,
        failed_libraries: $failed_libs,
        startup_action: $su_act,
        startup_error: $su_err,
        startup_duration_ms: $su_ms,
        completing: (($rs == "interrupted" or $rs == "failed") and ($su_act != "") and ($su_err == "") and ($su_ms == null))
      }
   else null end) as $reinit
| {
    present: $present, status: $status, phase: $phase, progress_phase: $prog_phase, generation: $gen,
    rooms: $rooms, panels_ready: $pan_ready, panels_total: $pan_total, panels_done: $pan_done, panels_to_gen: $pan_to_gen,
    edge_in_flight: $edge, reason: $reason, problems: $problems, owed: $owed, dbnums_done: $db_done, dbnums_total: $db_total,
    explicit_loading: $exp_loading, explicit_blocked: $exp_blocked, queue_paused: (.queue_paused == true),
    reinit_known: $reinit_known, reinit: $reinit,
    json: (if $present then {
        status: $status, phase: $phase, generation: $gen, rooms: $rooms,
        panels_ready: $pan_ready, registered_panels: $pan_total, edge_recompute_in_flight: $edge,
        reason: $reason, problems: $problems, owed_dbnums: $owed, dbnums_done: $db_done, dbnums_total: $db_total
    } else null end)
}'

room_kind() {
    local health="$1" parsed
    R_PRESENT=false; R_STATUS=unknown; R_PHASE=''; R_PROGRESS_PHASE=''; R_GENERATION=''
    R_ROOMS=0; R_PANELS_READY=0; R_PANELS_TOTAL=0; R_PANELS_DONE=0; R_PANELS_TO_GEN=0
    R_EDGE_IN_FLIGHT=false; R_REASON=''; R_PROBLEMS=''; R_OWED=''; R_DBNUMS_DONE=0; R_DBNUMS_TOTAL=0
    R_EXPLICIT_LOADING=false; R_EXPLICIT_BLOCKED=false; R_QUEUE_PAUSED=false
    R_REINIT_KNOWN=false; R_REINIT_JSON=null; R_JSON=null
    is_json "$health" || return 0
    parsed=$(printf '%s' "$health" | "$JQ" -c "$ROOM_JQ" 2>/dev/null) || return 0
    R_PRESENT=$(json_get "$parsed" '.present | tostring')
    R_STATUS=$(json_get "$parsed" '.status'); R_PHASE=$(json_get "$parsed" '.phase')
    R_PROGRESS_PHASE=$(json_get "$parsed" '.progress_phase'); R_GENERATION=$(json_get "$parsed" '.generation')
    R_ROOMS=$(json_get "$parsed" '.rooms | tostring'); R_PANELS_READY=$(json_get "$parsed" '.panels_ready | tostring')
    R_PANELS_TOTAL=$(json_get "$parsed" '.panels_total | tostring'); R_PANELS_DONE=$(json_get "$parsed" '.panels_done | tostring')
    R_PANELS_TO_GEN=$(json_get "$parsed" '.panels_to_gen | tostring')
    R_EDGE_IN_FLIGHT=$(json_get "$parsed" '.edge_in_flight | tostring')
    R_REASON=$(json_get "$parsed" '.reason')
    R_PROBLEMS=$(printf '%s' "$parsed" | "$JQ" -r '.problems[]' 2>/dev/null)
    R_OWED=$(printf '%s' "$parsed" | "$JQ" -r '.owed | map(tostring) | join(" ")' 2>/dev/null)
    R_DBNUMS_DONE=$(json_get "$parsed" '.dbnums_done | tostring'); R_DBNUMS_TOTAL=$(json_get "$parsed" '.dbnums_total | tostring')
    R_EXPLICIT_LOADING=$(json_get "$parsed" '.explicit_loading | tostring'); R_EXPLICIT_BLOCKED=$(json_get "$parsed" '.explicit_blocked | tostring')
    R_QUEUE_PAUSED=$(json_get "$parsed" '.queue_paused | tostring')
    R_REINIT_KNOWN=$(json_get "$parsed" '.reinit_known | tostring')
    R_REINIT_JSON=$(printf '%s' "$parsed" | "$JQ" -c '.reinit' 2>/dev/null)
    R_JSON=$(printf '%s' "$parsed" | "$JQ" -c '.json' 2>/dev/null)
    return 0
}

SV_KIND=unknown; SV_CAUGHT_UP=false; SV_TEXT='后端没有应答'; SV_JSON=null

STORAGE_VER_JQ='
def text: if . == null then "" else tostring end;
(.mode | text) as $mode
| if $mode == "setup" then {kind: "setup", caught_up: false, text: "后端在设置模式（配置还没填完）", json: {kind: "setup", caught_up: false, stored: null, expected: null, text: "后端在设置模式（配置还没填完）"}}
  elif (.storage_version | type) != "object" then
    {kind: "unknown", caught_up: false, text: "后端还没核对过库版本", json: null}
  else
    .storage_version as $sv
    | ($sv.caught_up == true) as $caught
    | $sv.stored as $stored
    | $sv.expected as $expected
    | (.initialization.model_ready == true) as $model_ready
    | (.initialization.status | text) as $init_status
    | (.initialization.startup_reconcile_pending == true) as $startup_reconcile
    | ("库里的版本记录：" + (if $stored == null then "还没有" else ($stored | tostring) end) + "；程序要的：\($expected)") as $txt
    | (if $caught then "ok"
       elif $stored == null then
         if $model_ready then "no-record"
         elif ($init_status == "" or $init_status == "discovering" or $startup_reconcile) then "starting"
         else "awaiting-model" end
       elif ($stored | tonumber) < ($expected | tonumber) then "old"
       else "newer" end) as $base_kind
    | {kind: $base_kind, caught_up: $caught, text: $txt, json: {kind: $base_kind, caught_up: $caught, stored: $stored, expected: $expected, text: $txt}}
  end'

storage_version_kind() {
    local health="$1" parsed
    SV_KIND=unknown; SV_CAUGHT_UP=false; SV_TEXT='后端没有应答'; SV_JSON=null
    room_kind "$health"
    is_json "$health" || return 0
    parsed=$(printf '%s' "$health" | "$JQ" -c "$STORAGE_VER_JQ" 2>/dev/null) || return 0
    SV_KIND=$(json_get "$parsed" '.kind'); SV_CAUGHT_UP=$(json_get "$parsed" '.caught_up | tostring')
    SV_TEXT=$(json_get "$parsed" '.text'); SV_JSON=$(printf '%s' "$parsed" | "$JQ" -c '.json' 2>/dev/null)
    if [[ "$SV_CAUGHT_UP" != true && "$SV_KIND" != setup ]]; then
        local stored_val
        stored_val=$(printf '%s' "$parsed" | "$JQ" -r '.json.stored // empty')
        if [[ -z "$stored_val" ]]; then
            if [[ "$R_EXPLICIT_BLOCKED" == true ]]; then
                local why="${R_REASON:-没有给出原因}"
                SV_KIND=room-blocked; SV_TEXT="$SV_TEXT；房间参照模型初始化未通过（$why）"
                SV_JSON=$(printf '%s' "$parsed" | "$JQ" -c --arg t "$SV_TEXT" '(.json // {caught_up: false, stored: null, expected: null}) | .kind = "room-blocked" | .text = $t')
            elif [[ "$R_EXPLICIT_LOADING" == true ]]; then
                local pnote=''; [[ -n "$R_PHASE" ]] && pnote="（阶段 $R_PHASE）"
                SV_KIND=room-loading; SV_TEXT="$SV_TEXT；后端正在初始化房间参照模型$pnote"
                SV_JSON=$(printf '%s' "$parsed" | "$JQ" -c --arg t "$SV_TEXT" '(.json // {caught_up: false, stored: null, expected: null}) | .kind = "room-loading" | .text = $t')
            fi
        fi
    fi
    return 0
}

show_room_status_line() {
    [[ "$R_PRESENT" == true ]] || return 0
    local word="$R_STATUS" extra=''
    case "$R_STATUS" in
        ready) word='就绪'; extra="（房间数 $R_ROOMS，面板 $R_PANELS_READY/$R_PANELS_TOTAL${R_GENERATION:+，代号 $R_GENERATION}）" ;;
        loading) word='正在初始化'; extra="${R_PHASE:+（阶段 $R_PHASE）}" ;;
        degraded) word='有缺口'; extra="（房间数 $R_ROOMS，面板 $R_PANELS_READY/$R_PANELS_TOTAL${R_REASON:+；$R_REASON}）" ;;
        blocked) word='未通过'; extra="（${R_REASON:-没有给出原因}）" ;;
        unsupported) word='不支持'; extra="${R_REASON:+（$R_REASON）}" ;;
        disabled) word='已关闭' ;;
    esac
    [[ -n "$R_OWED" ]] && extra+="；待对齐库：${R_OWED// /、}"
    say "  房间参照模型：${word}${extra}"
}

show_storage_version_status_line() {
    [[ "$SV_KIND" != unknown ]] || return 0
    say "  库版本（$SV_KIND）：$SV_TEXT"
}

# ─────────────────────────── 必备数据（SYST 等）入库 ───────────────────────────
# 后端每次启动都要把必备数据库（SYST / DICT / COMM / MISC / GLB / GLOB）入到文件的最新会话，结论写在健康检查的
# essential_data 一格里。没有全部入库，这一套不算起好——服务照常开着，但入口要说出来（up 退出码 4、冒烟多一项）。
# 归类和说法照 stack.ps1 的 Get-EssentialDataKind。
#
# 归类（E_KIND）：
#   ready    全部入库                      loading  还在入库，后端的这一步还没出结论
#   failed   没有全部入库（有库读不动、入库失败，或后端等到上限还没入完）
#   off      这种形态不入库（数据直接读库文件），这一步不适用
#   absent   后端的健康检查里没有这一格（老一版的后端）
#   setup    后端在设置模式                unknown  后端没有应答，或者这一格的写法不认识
# 另外：E_TEXT 一句话的结论；E_REASON 后端说的原因；E_OPEN 还没到位的库（状态不是 current / behind），一行一个；
#       E_JSON 是 status -Json 里 essential 那一节（后端没报这一格时是 null）；E_WAITED 是 wait_essential 等了几秒。

E_KIND=unknown; E_TEXT=''; E_REASON=''; E_OPEN=''; E_JSON=null; E_WAITED=0

ESSENTIAL_JQ='
def as_int: (tonumber? // 0) | floor;
def text: if . == null then "" else tostring end;
def cut($n): if length > $n then .[0:$n] + " …" else . end;
def state_text:
    if . == "current" then "已是最新" elif . == "queued" then "在排队" elif . == "running" then "正在入库"
    elif . == "retrying" then "没入成（入库失败或文件读不出），等自动重试" elif . == "failed" then "入库失败"
    elif . == "unreadable" then "文件读不出" elif . == "behind" then "启动之后文件又有新会话，还没跟上" else . end;
.essential_data as $ed
| [($ed.libraries // [])[] | select(. != null) | {
        dbnum: (.dbnum | as_int), db_type: (.db_type | text), file: (.file | text), state: (.state | text),
        target_sesno: (.target_sesno | as_int), file_sesno: (.file_sesno | as_int), applied_sesno: (.applied_sesno | as_int),
        attempts: (.attempts | as_int), reason: (.reason | text)
    }] as $libs
| ($ed.verdict | text) as $verdict | ($ed.reason | text) as $reason
| ($ed.total | as_int) as $total | ($ed.reached | as_int) as $reached | ($ed.failed | as_int) as $failed | ($ed.behind | as_int) as $behind
| ([$libs[] | select(.db_type == "SYST")] | first) as $syst
| (if $syst then "（SYST \($syst.dbnum) 到会话 \($syst.applied_sesno)）" else "" end) as $syst_text
| (if $verdict == "ready" then
        {kind: "ready", text: ("\($total) 个库都入到了文件的最新会话" + $syst_text
            + (if $behind > 0 then "；其中 \($behind) 个启动之后文件又有新会话，还没跟上（增量同步关着就停在这，不算没入库）" else "" end))}
   elif $verdict == "loading" then
        {kind: "loading", text: (if $total > 0 then "还在入库：\($total) 个库里到了 \($reached) 个" else "还在入库：后端还没扫完工程目录" end)}
   elif $verdict == "failed" then {kind: "failed", text: "没有全部入库：\($total) 个库里到了 \($reached) 个"}
   elif $verdict == "off" then {kind: "off", text: ("这种形态不入库" + (if $reason != "" then "（\($reason)）" else "" end))}
   else {kind: "unknown", text: "后端报的结论不认识（essential_data.verdict = 「\($verdict)」）"} end) as $k
| {
    kind: $k.kind, text: $k.text, reason: $reason,
    open: [$libs[] | select(.state != "current" and .state != "behind")
        | "\(.db_type) \(.dbnum)" + (if .file != "" then "（\(.file)）" else "" end)
          + "：\(.state | state_text)，库里到会话 \(.applied_sesno)"
          + (if .target_sesno > 0 then "，要到 \(.target_sesno)" else "，要到哪个会话还不知道（文件没读出来）" end)
          + (if .attempts > 0 then "，试过 \(.attempts) 次" else "" end)
          + (if .reason != "" then "；\(.reason | cut(200))" else "" end)],
    json: (if $k.kind == "unknown" then null else
        {verdict: $k.kind, ok: ($k.kind == "ready" or $k.kind == "off"), text: $k.text, reason: $reason,
         total: $total, reached: $reached, failed: $failed, behind: $behind, libraries: $libs} end)
}'

# 把后端健康检查的应答（原文，可以是空的）归类，结果写进 E_* 变量。
essential_kind() {
    local health="$1" parsed
    E_KIND=unknown; E_TEXT='后端没有应答'; E_REASON=''; E_OPEN=''; E_JSON=null
    is_json "$health" || return 0
    if [[ "$(json_get "$health" '.mode')" == setup ]]; then E_KIND=setup; E_TEXT='后端在设置模式（配置还没填完）'; return 0; fi
    if [[ "$(printf '%s' "$health" | "$JQ" -r '.essential_data | type' 2>/dev/null)" != object ]]; then
        E_KIND=absent; E_TEXT='后端的健康检查里没有必备数据这一格（老一版的后端）'; return 0
    fi
    if ! parsed=$(printf '%s' "$health" | "$JQ" -c "$ESSENTIAL_JQ" 2>/dev/null); then E_TEXT='后端报的必备数据这一格读不懂'; return 0; fi
    E_KIND=$(json_get "$parsed" '.kind'); E_TEXT=$(json_get "$parsed" '.text'); E_REASON=$(json_get "$parsed" '.reason')
    E_OPEN=$(printf '%s' "$parsed" | "$JQ" -r '.open[]' 2>/dev/null)
    E_JSON=$(printf '%s' "$parsed" | "$JQ" -c '.json' 2>/dev/null)
    return 0
}

# 这一步算不算过。不拦的：全部入库；不适用；老后端没有这一格（没法核对）；设置模式（还没有数据可入）。
# 没过的：没有全部入库；等到点还在入库；问不到。
essential_ok() { [[ "$E_KIND" == ready || "$E_KIND" == off || "$E_KIND" == absent || "$E_KIND" == setup ]]; }

# 问一次后端的健康检查，归类。
essential_state() { http_get "$BACKEND_URL/api/v1/health" 8 || true; essential_kind "$HTTP_BODY"; }

# 等必备数据出结论。只有「还在入库」和「后端一时没应答」才等，最多等 [timeouts] essential_sec 秒；别的马上回。
wait_essential() {
    local started=$SECONDS said=0
    while true; do
        essential_state; E_WAITED=$(( SECONDS - started ))
        [[ "$E_KIND" != loading && "$E_KIND" != unknown ]] && return 0
        (( E_WAITED >= T_ESSENTIAL )) && return 0
        if (( said == 0 )); then say "  等必备数据（SYST 等）入库（现在：$E_TEXT；最多等 $T_ESSENTIAL 秒）…"; said=1; fi
        sleep 1
    done
}

# 还没到位的库，最多列 12 个。$1 是行首的缩进。
show_essential_open() {
    local indent="$1" count=0 total line
    [[ -n "$E_OPEN" ]] || return 0
    total=$(printf '%s\n' "$E_OPEN" | grep -c '')
    while IFS= read -r line; do
        count=$(( count + 1 )); (( count > 12 )) && break
        say "$indent· $line"
    done <<<"$E_OPEN"
    (( total > 12 )) && say "$indent· ……还有 $(( total - 12 )) 个，全部见 stack status -Json 的 essential 一节"
    return 0
}

# 把必备数据的结论说出来（up 用）。过了是一行；没过说清是哪个库、为什么、下一步。
show_essential() {
    case "$E_KIND" in
        ready) local waited=''; (( E_WAITED >= 1 )) && waited="（等了 $E_WAITED 秒）"; say "  ✓ 必备数据已入库${waited}：$E_TEXT"; return 0 ;;
        off) say "  必备数据：$E_TEXT。这一步不适用。"; return 0 ;;
        absent) say "  必备数据：$E_TEXT，入口没法核对，跳过这一步。"; return 0 ;;
        setup) say "  必备数据：$E_TEXT，这时候还没有数据可入。"; return 0 ;;
    esac
    say ''
    case "$E_KIND" in
        failed) say '✗ 必备数据（SYST 等）没有全部入库。' ;;
        loading) say "✗ 必备数据（SYST 等）还在入库，等了 $E_WAITED 秒没有等到结论。" ;;
        *) say '✗ 必备数据（SYST 等）有没有入库，问不到。' ;;
    esac
    say "  查的是：GET $BACKEND_URL/api/v1/health 的 essential_data 一格（后端每次启动都要把这些库入到文件的最新会话）"
    say "  结果：$E_TEXT"
    [[ -n "$E_REASON" ]] && say "  后端说：$(limit_text "$E_REASON" 600)"
    show_essential_open '    '
    case "$E_KIND" in
        failed)
            say '  下一步：照上面的原因修好（库文件被别的程序占着就先放开，文件坏了就换回好的），然后 stack down 再 stack up。'
            say '          其余服务照常开着；要读这些库的功能在入库之前可能不全。' ;;
        loading)
            say '  下一步：它还在入库，没有被打断。过一会儿运行 stack status 或 stack smoke 再看。'
            say '          每次都等不到：在 stack.toml 里加一节 [timeouts]，写 essential_sec = 1200，让入口多等一会儿。' ;;
        *) say '  下一步：运行 stack status 看后端是不是正常；正常之后运行 stack smoke，第 0 层会再核对这一项。' ;;
    esac
    return 0
}

# status 的表下面那一行（后端报了这一格才有）。
show_essential_status_line() {
    case "$E_KIND" in ready|loading|failed|off) ;; *) return 0 ;; esac
    say "  必备数据（SYST 等）：$E_TEXT"
    [[ "$E_KIND" == failed || "$E_KIND" == loading ]] || return 0
    [[ "$E_KIND" == failed && -n "$E_REASON" ]] && say "    后端说：$(limit_text "$E_REASON" 600)"
    show_essential_open '    '
    [[ "$E_KIND" == failed ]] && say '    下一步：修好原因后 stack down 再 stack up。'
    return 0
}

# ─────────────────────────── 后端忙不忙 ───────────────────────────
# 后端没有自己退出的入口，停它只能直接结束。所以 down 之前先问它手上有没有「一打断就停在半截」的活：
# 队列里在跑、在排的批次（held 的是积压，不算）；不走队列的任务；模型的写后台没清空。
# BUSY_KNOWN：true / false（问不到）；BUSY_REASONS：一行一条。

# /proc/uptime 使用单调时钟，单位为百分之一秒。整条 down 命令共用一个截止点。
monotonic_cs() {
    local up rest
    read -r up rest </proc/uptime || die 4 '读不到 /proc/uptime，无法安全限制停机时间'
    NOW_CS=${up/./}
    NOW_CS=$((10#$NOW_CS))
}

# 给单次请求或休眠分配剩余时间，不能把 curl 的超时设为 0（无限等待）。
remaining_time() {
    local cs=$1
    if [[ -n "${DOWN_END:-}" ]]; then
        monotonic_cs
        (( NOW_CS < DOWN_END )) || return 1
        (( cs > DOWN_END - NOW_CS )) && cs=$((DOWN_END - NOW_CS))
    fi
    printf -v TIME_LEFT '%d.%02d' "$((cs / 100))" "$((cs % 100))"
}

down_trace() {
    [[ -n "${DOWN_START:-}" ]] || return 0
    monotonic_cs
    say "  [+$(( (NOW_CS - DOWN_START) * 10 ))ms] $*"
}

busy_get() {
    local stage="$1" path="$2" max="$3" start
    BUSY_STAGE="$stage"
    remaining_time "$((max * 100))" || { BUSY_STAGE+=" 已达等待时限"; return 1; }
    monotonic_cs; start=$NOW_CS
    local ok=false
    if http_get "$BACKEND_URL/api/v1/$path" "$TIME_LEFT" && [[ "$HTTP_STATUS" == 200 ]] && is_json "$HTTP_BODY"; then ok=true; fi
    monotonic_cs
    down_trace "$stage HTTP $HTTP_STATUS 耗时 $(( (NOW_CS - start) * 10 ))ms"
    if [[ "$ok" != true ]]; then
        BUSY_STAGE+=" ${HTTP_ERROR:-响应无效}"
        return 1
    fi
}

backend_busy() {
    local ignore_json="${1:-[]}" health queue tasks writes summary
    BUSY_KNOWN=false; BUSY_REASONS=''; BUSY_STAGE=''
    busy_get health health 8 || return 0
    health="$HTTP_BODY"
    if [[ "$(json_get "$health" '.mode')" == setup ]]; then BUSY_STAGE='health 设置模式，无法确认活动任务'; return 0; fi
    BUSY_STAGE='write_behind 计数缺失或无效'
    writes=$("$JQ" -er '
        .model_cache.write_behind | [.pending_unique_roots,.in_flight_roots,.retrying_roots]
        | select(all(.[]; type == "number" and . >= 0 and . == floor))
        | if any(.[]; . > 0) then "模型写入收尾：待写 \(.[0])，写入中 \(.[1])，重试 \(.[2])" else "" end
    ' <<<"$health" 2>/dev/null) || return 0
    [[ -z "$writes" ]] || BUSY_REASONS+="$writes"$'\n'
    busy_get queue queue 15 || return 0
    queue="$HTTP_BODY"
    BUSY_STAGE='queue.rows 缺失或无效'
    summary=$("$JQ" -er --argjson ig "$ignore_json" '
        def describe: "库 " + (if (.dbnum|type) == "number" then (.dbnum|tostring) else "未知" end)
            + (if (.phase == "design" or .phase == "meta" or .phase == "catalogue") then "（" + .phase + "）" else "" end);
        .rows | select(type == "array" and all(.[]; .state == "queued" or .state == "running" or .state == "held"))
        | [(.[] | select(.state == "running") | "正在运行：" + describe),
           (.[] | select(.state == "queued" and (.dbnum as $db | ($ig | index($db)) == null)) | "排队：" + describe)]
        | join("；")
    ' <<<"$queue" 2>/dev/null) || return 0
    [[ -z "$summary" ]] || BUSY_REASONS+="$summary"$'\n'
    busy_get tasks 'tasks?state=running&limit=20' 15 || return 0
    tasks="$HTTP_BODY"
    BUSY_STAGE='tasks 列表缺失或无效'
    summary=$(printf '%s\n%s\n' "$queue" "$tasks" | "$JQ" -ser '
        (.[0].rows | map(select(.state != "held") | .task_id | select(. != null))) as $ids
        | .[1].tasks | select(type == "array" and all(.[]; type == "object"))
        | [ .[] | select(.task_id as $id | ($ids | index($id)) == null)
            | "运行中任务" + (if (.dbnum|type) == "number" then "（库 \(.dbnum)）" else "" end) ]
        | join("；")
    ' 2>/dev/null) || return 0
    [[ -z "$summary" ]] || BUSY_REASONS+="$summary"$'\n'
    BUSY_STAGE=''; BUSY_KNOWN=true
    return 0
}

# ─────────────────────────── 命令 ───────────────────────────

# 同一个运行目录上，同一时刻只许一个会起停进程的 stack 命令。锁挂在打开的文件上，进程一结束系统就放开。
take_lock() {
    mkdir -p "$RUN_DIR"
    exec 9>>"$RUN_DIR/stack.lock"
    flock -n 9 || die 3 "另一个会起停服务的 stack 命令正在这个运行目录上跑（$RUN_DIR/stack.lock 被占着）。等它结束再来"
}

show_urls() {
    local rs_up="${1:-true}" host=127.0.0.1
    if [[ "$LOOPBACK_ONLY" != true ]]; then host=$(hostname -I 2>/dev/null | awk '{print $1}'); [[ -n "$host" ]] || host=127.0.0.1; fi
    say ''
    [[ "$FRONTEND_ENABLED" == true ]] && say "  plant3d-web      http://$host:$FRONTEND_PORT/"
    if [[ "$RS_ENABLED" == true && "$rs_up" == true ]] && rs_serves_plant_ui; then
        say "  plant-ui 网页版  http://$host:$RS_PORT/        （rs-server 提供；元数据对比 http://$host:$RS_PORT/meta-data，接口说明 http://$host:$RS_PORT/api/docs）"
        [[ -n "$BACKEND_PLANT_UI" ]] && say "  后端界面         http://$host:$BACKEND_PORT/        （后端自带的 plant-ui）"
    else
        [[ -n "$BACKEND_PLANT_UI" ]] && say "  plant-ui 网页版  http://$host:$BACKEND_PORT/        （后端自带）"
        [[ "$RS_ENABLED" == true ]] && say "  rs-server        http://$host:$RS_PORT/metadata   （元数据网页；接口说明 http://$host:$RS_PORT/api/docs）"
    fi
}

SV_WAITED=0
wait_storage_version() {
    local started=$SECONDS said=0 last_report=$SECONDS last_text=''
    while true; do
        http_get "$BACKEND_URL/api/v1/health" 8 || true
        storage_version_kind "$HTTP_BODY"
        SV_WAITED=$(( SECONDS - started ))
        local waitable=false
        case "$SV_KIND" in
            starting|room-loading|unknown) waitable=true ;;
            awaiting-model) backend_busy; [[ "$BUSY_KNOWN" == true && -n "$BUSY_REASONS" ]] && waitable=true ;;
        esac
        [[ "$waitable" != true ]] && return 0
        (( SV_WAITED >= T_STORAGE_VER )) && return 0
        if (( said == 0 )); then
            say "  等后端库版本一致（现在：$SV_TEXT；最多等 $T_STORAGE_VER 秒）…"
            said=1
            last_text="$SV_TEXT"
            last_report=$SECONDS
        elif [[ "$SV_TEXT" != "$last_text" ]] || (( SECONDS - last_report >= 30 )); then
            say "  仍在等后端库版本一致（已等 $SV_WAITED / $T_STORAGE_VER 秒；$SV_TEXT）…"
            last_text="$SV_TEXT"
            last_report=$SECONDS
        fi
        sleep 2
    done
}

cmd_doctor() {
    say "stack doctor —— 只检查，不起任何服务（$NAME）"
    say "  配置：$CONFIG_PATH"
    say "  运行目录：$ROOT"
    say "  stack.sh $STACK_VERSION，bash $BASH_VERSION"
    if preflight; then say ''; say '✓ 可以运行 stack up。'; return 0; fi
    say ''; say "✗ 有 $PROBLEMS 处要先解决，见上面。"
    return 2
}

cmd_up() {
    local no_init="${1:-false}" allow_degraded="${2:-false}" sname
    say "stack up —— $NAME（配置 $CONFIG_PATH）"
    for sname in $(enabled_services); do adopt_service "$sname" true || true; done
    say '预检'
    preflight || die 2 "预检有 $PROBLEMS 处没过，这一次什么都没有起"
    local names; names=($(enabled_services)); local total=${#names[@]} index=0 name title essential_done=0 rs_deferred=false rs_up=true
    for name in "${names[@]}"; do
        # 后端起好之后、起下一个服务之前：等必备数据（SYST 等）入库出结论。没有全部入库不算起好，但不拦后面的服务。
        if (( essential_done == 0 )) && [[ "$name" != database && "$name" != backend ]]; then wait_essential; show_essential; essential_done=1; fi
        index=$(( index + 1 )); title=$(service_title "$name")
        say "[$index/$total] $title（端口 $(service_port "$name")）"
        if state_has "$name" && record_is_ours "$name"; then say "  已经在跑（进程 $(state_get "$name" pid)），不动它"; continue; fi
        if adopt_service "$name" true; then wait_ready "$name"; continue; fi
        state_has "$name" && state_forget "$name"
        case "$name" in
            database) prepare_backend_files; ( umask 077; mkdir -p "$DB_DATA_DIR" ) || die 4 "无法创建数据库目录 $DB_DATA_DIR" ;;
            backend) prepare_backend_files ;;
            rs_server)
                service_state backend
                [[ "$S_STATE" == ok ]] || die 4 "后端不是正常状态（$S_REASON），不起 rs-server"
                if [[ "$RS_WAIT_SV" == true ]]; then
                    wait_storage_version
                    if [[ "$SV_KIND" != ok ]]; then
                        local wnote=''; (( SV_WAITED >= 1 )) && wnote="等了 $SV_WAITED 秒，"
                        say "  先不起 rs-server：${wnote}后端的库版本还没对上（$SV_TEXT）。plant3d-web、后端和 plant-ui 网页版不受影响，照常能用。"
                        say '  下一步：启动仅做数据库版本兼容性检查（统一以 aios_core 为准），不触发升级；请确认 aios-database、rs-server 与数据库版本一致，或备份旧库目录后重起新库。'
                        rs_deferred=true; rs_up=false
                        continue
                    fi
                    say "  后端的库版本一致（$SV_TEXT），可以起"
                fi
                prepare_rs_server_files ;;
            frontend) prepare_nginx_files ;;
        esac
        start_service "$name"
        wait_ready "$name"
    done
    # 后端后面没有别的服务（没配前端和 rs-server）时，在这里等必备数据。
    if (( essential_done == 0 )); then wait_essential; show_essential; fi
    local e_kind="$E_KIND" e_text="$E_TEXT"
    service_state backend
    [[ "$S_STATE" == ok ]] && update_plant_ui_web_config
    local has_init=false
    if [[ "$no_init" == true ]]; then
        [[ -n "$INIT_DBNUMS" ]] && say "按 -NoInit 不初始化（配置里点名的库 ${INIT_DBNUMS// /、} 这次不做）"
    elif [[ -n "$INIT_DBNUMS" ]]; then
        has_init=true
        run_init "$allow_degraded" $INIT_DBNUMS
        if [[ "$rs_deferred" == true ]] && ! state_has rs_server; then
            http_get "$BACKEND_URL/api/v1/health" 8 || true
            storage_version_kind "$HTTP_BODY"
            if [[ "$SV_KIND" == ok && -z "$(port_owners "$RS_PORT")" ]]; then
                say "rs-server（端口 $RS_PORT）：初始化之后库版本一致了（$SV_TEXT），现在把它补起来"
                prepare_rs_server_files
                start_service rs_server
                wait_ready rs_server
                rs_up=true
            fi
        fi
    else
        say '没有点名要初始化的库：不初始化、不生成模型。要初始化某个库，运行 ./stack.sh init <库号> 或在界面里做。'
    fi
    say ''
    show_status false || true
    show_urls "$rs_up"
    if [[ "$rs_deferred" == true && "$rs_up" != true ]]; then
        die 4 '其余服务已启动；已启用的 rs-server 因存储版本不一致仍未启动，不能报全部起好'
    fi
    if [[ "$has_init" == true ]] && (( ${#INIT_ISSUES[@]} > 0 )); then
        local issue_dbs=() item
        for item in "${INIT_ISSUES[@]}"; do issue_dbs+=("${item%%|*}"); done
        local issue_txt="${issue_dbs[*]}"
        if (( ${#INIT_SUCCEEDED[@]} > 0 )); then
            say "服务都起好了。配置里 [init] dbnums 点名的库初始化部分完成（异常库：${issue_txt// /、}）。"
            die 7 "点名的库初始化部分完成：${issue_txt// /、}"
        fi
        say "服务都起好了。但配置里 [init] dbnums 点名的库 ${issue_txt// /、} 没有初始化。"
        die 4 "点名的库没有初始化：${issue_txt// /、}"
    fi
    E_KIND="$e_kind"
    if ! essential_ok; then
        say "必备数据（SYST 等）没有全部入库：$e_text（是哪个库、原因和下一步见上面「必备数据」那一段）。服务都照常开着。"
        say '（因为必备数据没有全部入库，这次的退出码是 4。）'
        die 4 "必备数据没有全部入库：$e_text"
    fi
    say '全部起好。看状态：stack status；检查：stack smoke；停：stack down。'
}

# 只向刚刚核对过身份的进程发信号。超时保留进程记录，下一次 down 可以继续。
stop_service() {
    local name="$1" force="${2:-false}" title pid ticks signal start end held port
    title=$(service_title "$name"); pid=$(state_get "$name" pid); ticks=$(state_get "$name" startTicks)
    port=$(service_port "$name")
    case "$name" in
        database) signal=INT ;;
        frontend) signal=QUIT ;; # 等价于 nginx -s quit，避免按可变的 pid 文件找进程。
        *) signal=TERM ;;
    esac
    if held=$(protected_port_of "$pid"); then say "  ✗ $title 占用受保护端口 $held，不动它"; return 1; fi
    if ! record_is_ours "$name" || [[ "$(proc_exe "$pid")" != "$(service_exe "$name")" || "$(proc_start_ticks "$pid")" != "$ticks" ]]; then
        say "  ✗ $title 进程 $pid 和当前配置或启动记录不符，不动它"
        return 1
    fi
    remaining_time 1 || { say "  ✗ 已到截止时间，未向 $title 发信号"; return 1; }
    monotonic_cs; start=$NOW_CS; end=$((start + T_STOP * 100))
    down_trace "$name pid=$pid port=$port SIG$signal"
    if ! kill "-$signal" "$pid" 2>/dev/null; then say "  ✗ 无法向 $title 进程 $pid 发信号"; return 1; fi
    while proc_alive "$pid" && same_start "$ticks" "$pid"; do
        monotonic_cs
        if (( NOW_CS >= end )) || ! remaining_time 20; then
            if [[ "$force" == true ]] && record_is_ours "$name" && [[ "$(proc_start_ticks "$pid")" == "$ticks" ]] && ! protected_port_of "$pid" >/dev/null; then
                say "  按 -Force 强制结束 $title 进程 $pid"
                kill -KILL "$pid" 2>/dev/null || return 1
                sleep 0.5
                proc_alive "$pid" && same_start "$ticks" "$pid" && return 1
                break
            fi
            down_trace "$name pid=$pid 退出超时，已等 $(( (NOW_CS - start) * 10 ))ms"
            say "  ✗ $title 尚未退出，保留记录，不强制结束"
            return 1
        fi
        sleep "$TIME_LEFT"
    done
    down_trace "$name pid=$pid 已退出，耗时 $(( (NOW_CS - start) * 10 ))ms"
    state_forget "$name" || return 1
    # /proc 状态可能先于监听套接字消失；只等原进程或暂时查不到归属的监听。
    local owners
    while true; do
        owners=$(port_owners "$port") || return 1
        [[ -n "$owners" ]] || break
        monotonic_cs
        if [[ "$owners" != "$pid" && "$owners" != 0 ]] || (( NOW_CS >= end )) || ! remaining_time 10; then
            say "  ✗ $title 进程 $pid 已退出，端口 $port 仍在监听，不动其他进程"
            return 1
        fi
        sleep "$TIME_LEFT"
    done
    say "  已停 $title（进程 $pid，端口 $port）"
}

# 只查归本套记录且实际监听配置端口的后端。默认只查一次。
wait_backend_idle() {
    local pid last='' reason started
    pid=$(state_get backend pid)
    while true; do
        remaining_time 1 || die 6 '停机等待到期，无法确认后端空闲。保留当前现场，稍后再运行 stack down'
        if ! record_is_ours backend || [[ "$(proc_exe "$pid")" != "$BACKEND_EXE" ]]; then
            die 6 "后端进程 $pid 已失联或身份变化，保留记录，先运行 stack status 核对"
        fi
        if [[ " $(port_owners "$BACKEND_PORT" | tr '\n' ' ') " != *" $pid "* ]]; then
            die 6 "后端进程 $pid 没有监听本套端口 $BACKEND_PORT，不能确认空闲"
        fi
        monotonic_cs; started=$NOW_CS
        backend_busy
        monotonic_cs
        down_trace "backend_busy 耗时 $(( (NOW_CS - started) * 10 ))ms，可用内存 $(mem_available_gb) GB"
        if [[ "$BUSY_KNOWN" == true && -z "$BUSY_REASONS" ]]; then
            remaining_time 1 || die 6 '停机等待到期，未向后端发信号'
            return 0
        fi
        reason="${BUSY_REASONS%$'\n'}"
        if [[ "$BUSY_KNOWN" != true ]]; then reason+="${reason:+；}无法确认后端空闲（$BUSY_STAGE）"; fi
        if [[ "$reason" != "$last" ]]; then say "  后端忙或状态未知。$reason"; last="$reason"; fi
        [[ -n "${DOWN_END:-}" ]] || die 6 '本次不再停服务。稍后重试，或用 stack down --wait-seconds 60 限时等待'
        remaining_time 100 || die 6 '停机等待到期，保留当前现场，稍后再运行 stack down'
        sleep "$TIME_LEFT"
    done
}

cmd_down() {
    local only_tell="$1" force="$2" name stopped=0 pid held port owners
    local reversed=() checked=false
    if [[ "$only_tell" == true ]]; then say "stack down -WhatIf —— 只说不做（$NAME）"; else say "stack down —— $NAME"; fi
    if [[ -f "$STATE_FILE" ]] && ! "$JQ" -e --arg config "$CONFIG_PATH" '.config == $config and (.services|type == "object")' "$STATE_FILE" >/dev/null 2>&1; then
        die 4 '状态文件损坏或属于另一份配置，保留现场'
    fi
    for name in $(enabled_services); do
        remaining_time 1 || die 6 '停机等待到期，没有停止服务'
        port=$(service_port "$name")
        owners=$(port_owners "$port")
        if ! state_has "$name"; then
            [[ -z "$owners" ]] || die 4 "$name 端口 $port 仍有监听，缺少本套启动记录，不认领或停止其他进程"
            continue
        fi
        pid=$(state_get "$name" pid)
        if ! record_is_ours "$name"; then
            if ! proc_alive "$pid" && [[ -z "$owners" ]]; then
                say "  $name 进程 $pid 已退出，端口 $port 已释放"
                [[ "$only_tell" == true ]] || state_forget "$name" || die 4 '无法更新状态文件'
                continue
            fi
            die 4 "$name 进程失联或端口 $port 仍有监听。$RECORD_WHY，保留记录"
        fi
        if [[ "$(proc_exe "$pid")" != "$(service_exe "$name")" || "$(state_get "$name" port)" != "$port" ]]; then
            die 4 "$name 进程 $pid 的程序或端口和当前配置不符，不动它"
        fi
        if held=$(protected_port_of "$pid"); then die 4 "$name 进程 $pid 占用受保护端口 $held，不动它"; fi
        if [[ -n "$owners" && " ${owners//$'\n'/ } " != *" $pid "* ]]; then die 4 "$name 端口 $port 由其他进程监听，不动它"; fi
        reversed=("$name" "${reversed[@]}")
        down_trace "停机前 $name pid=$pid port=$port"
        [[ "$only_tell" == true ]] && say "  会停 $(service_title "$name")：进程 $pid，端口 $port"
    done
    [[ "$only_tell" == true ]] && return 0
    if [[ "$force" != true ]] && state_has backend; then wait_backend_idle; checked=true; fi
    for name in "${reversed[@]}"; do
        remaining_time 1 || die 4 "停机等待到期，已停 $stopped 个，保留其余服务"
        # 关闭前端或数据服务时后台可能又接到任务。
        if [[ "$name" == backend && "$checked" == true && "$stopped" -gt 0 ]]; then wait_backend_idle; fi
        stop_service "$name" "$force" || die 4 "$name 未确认安全退出，停止后续操作。先运行 stack status 核对"
        stopped=$(( stopped + 1 ))
    done
    say "停了 $stopped 个。"
}

cmd_status() {
    local as_json="$1"
    [[ "$as_json" == true ]] || say "stack status —— $NAME（$(date '+%H:%M:%S')；可用内存 $(mem_available_gb) GB）"
    show_status "$as_json"; local bad=$?
    if [[ "$as_json" != true ]]; then
        essential_kind "$STATUS_BACKEND_HEALTH"; show_essential_status_line
        storage_version_kind "$STATUS_BACKEND_HEALTH"; show_room_status_line; show_storage_version_status_line
    fi
    (( bad == 0 )) || return 5
}

# 冒烟：第 0 层看各服务在不在、通没通过检查；第 1 层问后端两个只读接口。不初始化、不生成模型。
cmd_smoke() {
    local level="$1" name total=0 failed=0 skipped=0 service_ok=true dbs=null health=null
    say "stack smoke —— $NAME（做到第 $level 层）"
    result() { local mark="$1"; total=$(( total + 1 )); [[ "$mark" == ✗ ]] && failed=$(( failed + 1 )); [[ "$mark" == – ]] && skipped=$(( skipped + 1 )); say "  第 $2 层  $mark $(pad "$3" 34)$4"; }
    for name in $(enabled_services); do
        service_state "$name"
        if [[ "$S_STATE" == ok ]]; then result ✓ 0 "$(service_title "$name")在跑并通过检查" "$S_VERSION${S_DETAIL:+；$S_DETAIL}"
        else service_ok=false; result ✗ 0 "$(service_title "$name")在跑并通过检查" "${S_REASON:-没在跑}"; fi
    done
    if http_get "$BACKEND_URL/api/v1/health" 8 && is_json "$HTTP_BODY"; then
        health="$HTTP_BODY"; local status; status=$(json_get "$health" '.status')
        if [[ "$status" == ok ]] && "$JQ" -e '.mode != "setup" and .blocking_conditions == [] and .degraded_sections == [] and
                .sul_db.connected == true and (.build_id | type == "string" and length > 0) and
                (.storage_version.caught_up != false or .storage_version.stored == null) and
                .mdb_closure.status != "degraded" and ([.mdb_closure.unresolved[]?.dbnums[]?] | length == 0)' <<<"$health" >/dev/null 2>&1; then result ✓ 0 '后端自报健康' 'status=ok'
        else result ✗ 0 '后端自报健康' "status=$status；降级项 [$(json_get "$health" '(.degraded_sections // []) | join(",")')]；阻断项 [$(json_get "$health" '(.blocking_conditions // []) | join(",")')]"; fi
        # 必备数据（SYST 等）：全部入库是 ✓；还在入库是「–」——等得到，不算没过；这种形态不入库、老后端没有这一格也是「–」；
        # 没有全部入库、结论不认识才是 ✗。
        essential_kind "$health"
        case "$E_KIND" in
            ready) result ✓ 0 '必备数据已入库' "$E_TEXT" ;;
            loading) result – 0 '必备数据已入库' "$E_TEXT。后端的这一步还没出结论，过一会儿再冒烟" ;;
            off) result – 0 '必备数据已入库' "$E_TEXT，这一项不适用" ;;
            absent) result – 0 '必备数据已入库' "$E_TEXT，没法核对" ;;
            *) result ✗ 0 '必备数据已入库' "$E_TEXT${E_REASON:+。后端说：$(limit_text "$E_REASON" 300)}" ;;
        esac
    else result ✗ 0 '后端自报健康' "没有应答（$HTTP_ERROR）"; fi
    if [[ -n "$BACKEND_PLANT_UI" ]]; then
        if http_get "$BACKEND_URL/" 8; then result ✓ 0 'plant-ui 网页版首页打得开' "GET $BACKEND_URL/ → HTTP $HTTP_STATUS，${#HTTP_BODY} 字节"
        else result ✗ 0 'plant-ui 网页版首页打得开' "GET $BACKEND_URL/ → $HTTP_ERROR"; fi
    fi
    if [[ "$RS_ENABLED" == true ]] && state_has rs_server && record_is_ours rs_server && rs_serves_plant_ui; then
        if http_get "$RS_URL/config.json" 8 && is_json "$HTTP_BODY" && [[ -n "$(json_get "$HTTP_BODY" '.data_api_url')" ]]; then
            local aurl wasm="$RS_WORK/web/pkg/rs-plant_bg.wasm"; aurl=$(json_get "$HTTP_BODY" '.assets_url')
            if ! http_get "$RS_URL/pkg/rs-plant.js" 8; then
                result ✗ 0 'rs-server 的网页包认 assets_url' "取不到 $RS_URL/pkg/rs-plant.js（$HTTP_ERROR）"
            elif [[ -n "$aurl" && -f "$wasm" ]]; then
                if grep -aqF 'assets_url' "$wasm" 2>/dev/null; then result ✓ 0 'rs-server 的网页包认 assets_url' "assets_url=$aurl"
                else result ✗ 0 'rs-server 的网页包认 assets_url' '网页包是旧版（wasm 里没有 assets_url）'; fi
            else
                result – 0 'rs-server 的网页包认 assets_url' '网页包打得开，assets_url 无需或无法核对'
            fi
        else
            result – 0 'rs-server 的网页包认 assets_url' '这版 rs-server 不提供 plant-ui 启动配置'
        fi
    fi
    if (( level >= 1 )); then
        if http_get "$BACKEND_URL/api/v1/dbnums" 60 && "$JQ" -e '.dbnums | type == "array"' <<<"$HTTP_BODY" >/dev/null 2>&1; then
            dbs="$HTTP_BODY"
            result ✓ 1 '后端的库列表读得出来' "$(json_get "$HTTP_BODY" '(.dbnums // []) | length') 个库"
        else result ✗ 1 '后端的库列表读得出来' "GET /api/v1/dbnums → ${HTTP_ERROR:-缺少有效的 dbnums 数组}"; fi
        if http_get "$BACKEND_URL/api/review/health" 8; then result ✓ 1 '校审接口有应答' "$(limit_text "${HTTP_BODY//[$'\r\n']/}" 80)"
        else result ✗ 1 '校审接口有应答' "GET /api/review/health → $HTTP_ERROR"; fi
    fi
    say ''
    show_diagnostics "$(diagnostics "$health" "$service_ok" "$dbs")"
    if (( failed > 0 )); then say "冒烟没过：$total 项里 $failed 项不通过。下一步：先运行 stack status 看服务是否都正常，再对照上面每一项后面的说明。"; return 5; fi
    if (( skipped > 0 )); then say "冒烟通过：$(( total - skipped )) 项通过，$skipped 项没法核对或不适用（标「–」的）。"; else say "冒烟通过：$total 项。"; fi
}

# ─────────────────────────── 单个服务的起、停 ───────────────────────────
# 面板上每个服务各有一组起停按钮，走的是这几条。规矩和 up / down 一样，只是只动点到的那一个。

# 前端首页打不打得开（不看经它转发的后端）。
frontend_page_ok() { http_get "http://127.0.0.1:$FRONTEND_PORT/" 5 && [[ "$HTTP_BODY" == *'id="app"'* ]]; }

# 等点到的那个服务通过检查。前端单独起、而后端此刻没在跑的时候，只要求首页打得开。
wait_ready_one() {
    local name="$1"
    if [[ "$name" == frontend ]]; then
        service_state backend
        if [[ "$S_STATE" != ok ]]; then
            local title timeout started pid
            title=$(service_title frontend); timeout=$(service_timeout frontend); started=$SECONDS; pid=$(state_get frontend pid)
            while true; do
                if frontend_page_ok; then say "  ✓ $title 起好了（$(( SECONDS - started )) 秒）：首页打得开；后端此刻没在跑，接口请求要等后端起来才通"; return 0; fi
                if ! proc_alive "$pid"; then say "  ✗ $title：进程 $pid 退出了"; show_log_tail "$(state_get frontend log)"; die 4 "$title 起来之后又退出了"; fi
                if (( SECONDS - started >= timeout )); then say "  ✗ $title：等了 $timeout 秒首页还打不开（${HTTP_ERROR:-应答不是前端首页}）"; show_log_tail "$(state_get frontend log)"; die 4 "$title 在 $timeout 秒内没有起好"; fi
                sleep 1
            done
        fi
    fi
    wait_ready "$name"
}

cmd_start_one() {
    local name="$1" title port
    title=$(service_title "$name"); port=$(service_port "$name")
    say "启动单个服务：$title（端口 $port）"
    if [[ "$name" == database && "$DB_MANAGED" != true ]]; then
        if service_health database; then say "  ✓ 数据库不归本套起（$DB_HOST:$DB_PORT）；它连得通（$H_VERSION）"; return 0; fi
        die 4 "数据库不归本套起（$DB_HOST:$DB_PORT）；现在连不上它：$H_REASON"
    fi
    service_enabled "$name" || die 2 "配置里没有启用${title}（[${name}] enabled = false），没有可起的"

    if adopt_service "$name" true; then
        service_state "$name"
        if [[ "$S_STATE" == ok ]]; then say "  $title 已经在跑（进程 $S_PID），不动它"; return 0; fi
        wait_ready_one "$name"
        return 0
    fi
    service_state "$name"
    if [[ "$S_STATE" == ok ]]; then say "  $title 已经在跑（进程 $S_PID），不动它"; return 0; fi
    if state_has "$name" && record_is_ours "$name"; then
        say "  进程 $(state_get "$name" pid) 在，检查还没通过。等它…"
        wait_ready_one "$name"
        return 0
    fi
    state_has "$name" && state_forget "$name"

    PROBLEMS=0; FIRST_PROBLEM=''
    check_tools
    if (( PROBLEMS == 0 )); then
        check_exe_of "$name"
        case "$name" in
            # 数据库的账号从后端配置里读；后端配置还没生成的话要靠模板生成。
            database) [[ -f "$BACKEND_CONFIG" || -f "$BACKEND_TEMPLATE" ]] || problem "后端配置模板不在：$BACKEND_TEMPLATE（数据库的账号从后端配置里读）" '检查 [backend] config_template' ;;
            backend) check_backend_inputs ;;
            rs_server) check_rs_inputs ;;
            frontend) check_frontend_inputs ;;
        esac
        check_port_of "$name"
    fi
    (( PROBLEMS == 0 )) || die 2 "没有起 $title：$FIRST_PROBLEM"

    case "$name" in
        database) prepare_backend_files; ( umask 077; mkdir -p "$DB_DATA_DIR" ) || die 4 "无法创建数据库目录 $DB_DATA_DIR" ;;
        backend)
            if [[ "$DB_MANAGED" == true ]]; then
                service_state database
                [[ "$S_STATE" == ok ]] || die 4 '数据库没在正常运行，起不了后端。先起数据库：stack start database'
            else
                service_health database || die 4 "数据库（$DB_HOST:$DB_PORT）连不上，起不了后端：$H_REASON"
            fi
            prepare_backend_files ;;
        rs_server)
            service_state backend
            [[ "$S_STATE" == ok ]] || die 4 '后端没在正常运行，起不了 rs-server。先起后端：stack start backend'
            if [[ "$RS_WAIT_SV" == true ]]; then
                wait_storage_version
                [[ "$SV_KIND" == ok ]] || die 4 "后端的库版本还没对上（$SV_TEXT），起不了 rs-server"
            fi
            prepare_rs_server_files ;;
        frontend) prepare_nginx_files ;;
    esac
    start_service "$name"
    wait_ready_one "$name"
    [[ "$name" == rs_server ]] && update_plant_ui_web_config
}

# $2 = true：后端在忙、或问不到它忙不忙，也照停。
cmd_stop_one() {
    local name="$1" force="$2" title; title=$(service_title "$name")
    say "停止单个服务：$title"
    if [[ "$name" == database && "$DB_MANAGED" != true ]]; then say "  数据库不归本套起（$DB_HOST:$DB_PORT），也不由本套停"; return 0; fi
    adopt_service "$name" true || true
    if ! state_has "$name"; then say "  $title：本套没有起它的记录，不用停"; return 0; fi
    if ! record_is_ours "$name"; then say "  $title：$RECORD_WHY。不动它，只把记录清掉"; state_forget "$name"; return 0; fi
    local pid held; pid=$(state_get "$name" pid)
    if held=$(protected_port_of "$pid"); then die 4 "$title：进程 $pid 占着受保护的端口 $held，不动它"; fi
    if [[ "$name" == backend ]]; then
        backend_busy
        if [[ "$BUSY_KNOWN" != true ]]; then
            if [[ "$force" == true ]]; then say '  注意：后端的接口没有应答，问不到它忙不忙；按 -Force 直接停'
            else die 6 '后端的进程在，但接口没有应答，问不到它是不是正在写东西。没有停它；确实要现在停，加 -Force'; fi
        elif [[ -n "$BUSY_REASONS" ]]; then
            local reasons="${BUSY_REASONS%$'\n'}"; reasons="${reasons//$'\n'/；}"
            if [[ "$force" == true ]]; then say "  注意：后端正在忙（$reasons）；按 -Force 直接停"
            else die 6 "后端正在忙：$reasons。没有停它；等它做完再停，确实要现在停就加 -Force"; fi
        fi
    fi
    stop_service "$name" "$force" || die 4 "$title 没有停下来"
}

# ─────────────────────────── 房间重建（rooms-rebuild）与库初始化（init） ───────────────────────────

format_room_stage() {
    local rstage="${1-}" stage
    [[ "$rstage" == done ]] && return 0
    stage="$rstage"
    if [[ -z "$stage" ]]; then
        stage="$R_PHASE"
        [[ "$R_STATUS" == loading && -n "$R_PROGRESS_PHASE" ]] && stage="$R_PROGRESS_PHASE"
        [[ "$R_EDGE_IN_FLIGHT" == true ]] && stage='edge-recompute'
    fi
    if [[ "$stage" == edge-recompute ]]; then printf 'edge-recompute %s/%s' "$R_DBNUMS_DONE" "$R_DBNUMS_TOTAL"
    elif [[ "$stage" == panel-generate ]] && (( R_PANELS_TO_GEN > 0 )); then printf 'panel-generate 面板 %s/%s' "$R_PANELS_DONE" "$R_PANELS_TO_GEN"
    else printf '%s' "$stage"; fi
}

REINIT_RESULT_JQ='
def comma: tostring | explode | reverse | [range(0; length; 3) as $i | .[$i:$i+3]] | map(reverse | implode) | reverse | join(",");
def took($p; $ms): (($ms / 1000) | floor) as $s
  | if $s < 1 then "\($p)不到 1 秒"
    elif $s >= 86400 then "\($p) \(($s / 86400) | floor) 天 \((($s % 86400) / 3600) | floor) 小时"
    elif $s >= 3600 then "\($p) \(($s / 3600) | floor) 小时 \((($s % 3600) / 60) | floor) 分"
    elif $s >= 60 then "\($p) \(($s / 60) | floor) 分 \($s % 60) 秒"
    else "\($p) \($s) 秒" end;
[
  (if .rooms != null then "\(.rooms | comma) 间房" else empty end),
  (if .panels != null then "\(.panels | comma) 块面板" else empty end),
  (if .startup_action == "finish-only" then "逐库重算在中断前已做完" elif .libraries != null then "重算 \(.libraries) 个库" else empty end),
  (if .state == "completed_at_startup" and .startup_duration_ms != null then took("重启后补齐用时"; .startup_duration_ms)
   elif .duration_ms != null then took("用时"; .duration_ms) else empty end)
] | join("、")'

format_reinit_result() { printf '%s' "$1" | "$JQ" -r "$REINIT_RESULT_JQ" 2>/dev/null; }

REINIT_FAILURE_JQ='
def join_sent($a; $b): if $b == "" then $a elif ($a == "" or ($a | endswith("。"))) then ($a + $b) else ($a + "。" + $b) end;
. as $r
| ($r.state == "failed" or $r.state == "interrupted") as $unf
| (if $r.state == "failed" then "房间模型重建失败" elif $r.state == "interrupted" then "房间模型重建被中断" else "房间模型重建没有做全：\($r.libraries_failed) 个库的房间关系没算成" end)
| (if $unf and $r.error != "" then . + "：\($r.error)" else . end)
| (if $r.libraries_failed > 0 and ($r.failed_libraries | length) > 0 then
     join_sent(.; "没算成的库：\($r.failed_libraries | join("、"))" + (if $r.libraries_failed > ($r.failed_libraries | length) then " 等 \($r.libraries_failed) 个" else "" end))
   else . end)
| join_sent(.;
    if ($unf | not) then "处理好原因后再运行一次 stack rooms-rebuild。"
    elif $r.startup_error != "" then join_sent("后端重启后的补齐没做成：\($r.startup_error)"; "房间数据还没补齐，请再运行一次 stack rooms-rebuild。")
    elif ($r.cleared | not) then "这一次在清掉旧数据之前就停了，原有的房间数据没有动。"
    elif $r.state == "failed" then "房间数据已经清掉、没有补齐。处理好原因后再运行一次 stack rooms-rebuild；后端重启时也会自动补齐。"
    else "房间数据已经清掉、没有补齐。后端启动时会自动补齐；没有补上就再运行一次 stack rooms-rebuild。" end)'

format_reinit_failure() { printf '%s' "$1" | "$JQ" -r "$REINIT_FAILURE_JQ" 2>/dev/null; }

cmd_rooms_rebuild() {
    service_health backend || die 4 "后端现在不正常（$H_REASON），没法重建房间模型。先运行 stack status / stack up"
    [[ "$(json_get "$H_JSON" '.mode')" == setup ]] && die 4 '后端在设置模式（配置还不完整），先在向导页里填完，再运行 stack rooms-rebuild'
    room_kind "$H_JSON"
    local stale_at='' expect_receipt=false mine_at='' mine_last=null
    [[ "$R_REINIT_JSON" != null ]] && stale_at=$(json_get "$R_REINIT_JSON" '.started_at')
    say '重建房间参照模型'
    http_post "$BACKEND_URL/api/v1/rooms/rebuild" '{}' 60 || true
    if (( HTTP_STATUS == 409 )); then
        local code msg; code=$(json_get "$HTTP_BODY" '.code'); msg=$(json_get "$HTTP_BODY" '.message')
        if [[ "$code" == unsupported ]]; then die 4 "这个后端算不了房间参照模型（${msg:-编译时没带房间特性}）"
        elif [[ "$code" == updating ]]; then
            say "  房间模型正在重建（后端说已经在跑：${msg:-已经有一次重建在跑}），接着看进度。"
            if [[ "$R_REINIT_JSON" != null && -n "$stale_at" ]]; then
                local st cp; st=$(json_get "$R_REINIT_JSON" '.state'); cp=$(json_get "$R_REINIT_JSON" '.completing | tostring')
                if [[ "$st" == running || "$cp" == true ]]; then mine_at="$stale_at"; mine_last="$R_REINIT_JSON"; stale_at=''; fi
            fi
        else die 4 "后端拒绝重建房间模型（HTTP 409 $code）：$(limit_text "$HTTP_BODY" 300)"; fi
    elif (( HTTP_STATUS < 200 || HTTP_STATUS >= 400 )); then
        die 4 "后端没有接受房间重建（$HTTP_ERROR）：$(limit_text "$HTTP_BODY" 300)"
    else
        [[ "$R_REINIT_KNOWN" == true ]] && expect_receipt=true
        local ap; ap=$(json_get "$HTTP_BODY" '.phase')
        if [[ -n "$ap" ]]; then say "  已请求重建房间模型（阶段 $ap）"; else say '  已请求重建房间模型（后端已接受）'; fi
    fi

    local started=$SECONDS last_stage='' stalled=0 lost_looks=0
    while true; do
        http_get "$BACKEND_URL/api/v1/health" 8 || true
        room_kind "$HTTP_BODY"
        local receipt="$R_REINIT_JSON" lost='' at=''
        [[ "$receipt" != null ]] && at=$(json_get "$receipt" '.started_at')
        [[ -z "$mine_at" && -n "$at" && "$at" != "$stale_at" ]] && mine_at="$at"
        if [[ -z "$at" || "$at" != "$mine_at" ]]; then
            receipt=null
            if [[ "$R_PRESENT" == true && ( -n "$mine_at" || "$expect_receipt" == true ) ]]; then
                if [[ -z "$at" ]]; then lost=missing
                elif [[ "$at" == "$stale_at" ]]; then lost=reverted
                else lost=replaced; fi
            fi
        fi
        if [[ "$receipt" != null ]]; then
            mine_last="$receipt"
        elif [[ -n "$lost" && "$mine_last" != null ]]; then
            local mst; mst=$(json_get "$mine_last" '.state')
            if [[ "$mst" == succeeded || "$mst" == completed_at_startup ]]; then receipt="$mine_last"; lost=''; fi
        fi

        local busy=false settled=false
        [[ "$R_STATUS" == loading || "$R_EDGE_IN_FLIGHT" == true ]] && busy=true
        [[ ( "$R_STATUS" == ready || "$R_STATUS" == degraded ) && "$R_EDGE_IN_FLIGHT" != true ]] && settled=true

        local rstage='' stage=''
        if [[ "$receipt" != null ]]; then
            local rst rcp; rst=$(json_get "$receipt" '.state'); rcp=$(json_get "$receipt" '.completing | tostring')
            [[ "$rst" == running || "$rcp" == true ]] && rstage=$(json_get "$receipt" '.stage')
        fi
        if [[ -n "$rstage" ]]; then stage=$(format_room_stage "$rstage")
        elif [[ "$receipt" != null ]]; then [[ "$busy" == true ]] && stage=$(format_room_stage '')
        elif [[ "$settled" != true ]]; then stage=$(format_room_stage ''); fi
        if [[ -n "$stage" && "$stage" != "$last_stage" ]]; then say "  房间重建：$stage"; last_stage="$stage"; fi

        if [[ -n "$lost" && "$settled" == true ]]; then lost_looks=$(( lost_looks + 1 )); else lost_looks=0; fi
        if (( lost_looks >= 3 )); then
            [[ "$lost" == replaced ]] && die 4 '房间模型重建的结局没法确认：后端现在报的是另一趟重建的回执，这一趟的读不到了（后端中途重启过，或者别处又触发了一次）。先运行 stack status 看房间模型现在的状态，要重建就再运行一次 stack rooms-rebuild。'
            if [[ "$mine_last" != null && "$(json_get "$mine_last" '.cleared | tostring')" == true ]]; then
                die 4 '房间模型重建被中断：后端中途重启了。这一趟已经清掉了旧的房间数据、还没有重建完，重启之后后端却报不出它的回执，补没补齐没法确认。请再运行一次 stack rooms-rebuild 把它做完。'
            fi
            [[ "$lost" == reverted ]] && die 4 '房间模型重建被中断：后端中途重启了，这一趟停在清掉旧数据之前（重启之后后端报的还是之前那一趟的回执），库里原有的房间数据没有动。要重建就再运行一次 stack rooms-rebuild。'
            die 4 '房间模型重建被中断：后端中途重启了，重启之后查不到这一趟的回执。回执是和清理旧数据一起写进库的，查不到通常说明清理没有提交、库里原有的房间数据没有动；后端启动时没读出回执也会这样，所以请再运行一次 stack rooms-rebuild 把它做完。'
        fi

        local open=false
        if [[ "$receipt" != null ]]; then
            local rst rcp rcl rsu rlf; rst=$(json_get "$receipt" '.state'); rcp=$(json_get "$receipt" '.completing | tostring')
            rcl=$(json_get "$receipt" '.cleared | tostring'); rsu=$(json_get "$receipt" '.startup_action'); rlf=$(json_get "$receipt" '.libraries_failed | tostring')
            if [[ "$rst" == succeeded || "$rst" == completed_at_startup ]]; then
                if [[ "$busy" != true ]] && (( rlf > 0 )); then die 4 "$(format_reinit_failure "$receipt")"; fi
            elif [[ "$rst" == failed || "$rst" == interrupted ]]; then
                if [[ "$rcp" == true || ( "$rst" == interrupted && "$R_STATUS" == loading ) ]]; then stalled=0; open=true
                elif [[ "$rst" == interrupted && "$rcl" == true && -z "$rsu" ]] && (( stalled < 3 )); then stalled=$(( stalled + 1 )); open=true
                else die 4 "$(format_reinit_failure "$receipt")"; fi
            else open=true; fi
        fi

        if [[ "$open" != true && ( "$R_EXPLICIT_BLOCKED" == true || "$R_STATUS" == blocked ) ]]; then
            local p; while IFS= read -r p; do [[ -n "$p" ]] && say "    · $p"; done <<<"$R_PROBLEMS"
            die 4 "房间模型重建没有通过：${R_REASON:-没有给出原因}"
        fi
        if [[ "$settled" == true && "$open" != true && -z "$lost" ]]; then
            say "  ✓ 房间模型已就绪（房间数 $R_ROOMS，面板 $R_PANELS_READY/$R_PANELS_TOTAL，代号 ${R_GENERATION:-（没有）}）"
            if [[ "$receipt" != null ]]; then
                local res_txt rrm rfn; res_txt=$(format_reinit_result "$receipt"); rrm=$(json_get "$receipt" '.rooms | tostring'); rfn=$(json_get "$receipt" '.funnel')
                if [[ -n "$res_txt" && "$(json_get "$receipt" '.state')" == completed_at_startup ]]; then say "    这一趟中途被中断，后端重启后已补齐：$res_txt"
                elif [[ -n "$res_txt" ]]; then say "    这一趟：$res_txt"; fi
                [[ "$rrm" == 0 ]] && say "  注意：没有符合规则的房间${rfn:+（$rfn）}。"
            fi
            if [[ "$R_STATUS" == degraded ]]; then
                local probs="${R_PROBLEMS//$'\n'/；}"; probs="${probs%；}"
                say "  注意：房间模型有缺口（${probs:-${R_REASON:-后端没有给出具体缺口}}）。用它做初始化要加 -AllowDegradedRooms。"
            fi
            return 0
        fi
        if (( SECONDS - started >= T_INIT )); then
            local snote log_hint=''; snote=$(format_room_stage "$rstage"); [[ -n "$snote" ]] && snote="（阶段 $snote）"
            state_has backend && log_hint=" 日志：$(state_get backend log)。"
            die 4 "等了 $T_INIT 秒，房间模型还没重建完${snote}。$log_hint"
        fi
        sleep 2
    done
}

wait_room_init_ready() {
    local started=$SECONDS said=0
    while true; do
        http_get "$BACKEND_URL/api/v1/health" 8 || true
        room_kind "$HTTP_BODY"
        if [[ "$R_STATUS" != loading && "$R_EXPLICIT_LOADING" != true ]]; then return 0; fi
        if (( SECONDS - started >= T_STORAGE_VER )); then return 0; fi
        if (( said == 0 )); then say "  等房间参照模型初始化完成（阶段 ${R_PHASE:-loading}；最多等 $T_STORAGE_VER 秒）…"; said=1; fi
        sleep 2
    done
}

confirm_room_alignment() {
    local target_dbs=("$@") started=$SECONDS budget=$(( T_STORAGE_VER < 120 ? T_STORAGE_VER : 120 ))
    while true; do
        http_get "$BACKEND_URL/api/v1/health" 8 || return 0
        room_kind "$HTTP_BODY"
        [[ "$R_PRESENT" == true ]] || return 0
        local still=() db
        for db in "${target_dbs[@]}"; do
            [[ " $R_OWED " == *" $db "* ]] && still+=("$db")
        done
        local waiting=false
        [[ "$R_STATUS" == loading || "$R_EXPLICIT_LOADING" == true || "$R_EDGE_IN_FLIGHT" == true ]] && waiting=true
        [[ ( "$R_STATUS" == ready || "$R_STATUS" == degraded ) && ${#still[@]} -gt 0 ]] && waiting=true
        if [[ "$waiting" == true ]]; then
            if (( SECONDS - started >= budget )); then
                if (( ${#still[@]} > 0 )); then local s="${still[*]}"; say "  注意：房间归属还没对齐，这些库仍在欠账里：${s// /、}。"
                else say "  注意：等了 $budget 秒，房间参照模型还在初始化（阶段 $R_PHASE），库本身已经初始化完了。"; fi
                return 0
            fi
            sleep 2; continue
        fi
        if [[ "$R_STATUS" == ready || "$R_STATUS" == degraded ]]; then
            say "  ✓ 房间归属自动计算已对齐（房间数 $R_ROOMS，代号 ${R_GENERATION:-（没有）}）"
            if [[ "$R_STATUS" == degraded ]]; then
                local probs="${R_PROBLEMS//$'\n'/；}"; probs="${probs%；}"
                say "  注意：房间模型仍有缺口（${probs:-${R_REASON:-后端没有给出具体缺口}}）。"
            fi
        elif [[ "$R_STATUS" == blocked || "$R_EXPLICIT_BLOCKED" == true ]]; then
            say "  ✗ 库初始化做完了，但房间参照模型未通过（${R_REASON:-没有给出原因}）。请运行 stack rooms-rebuild 重新初始化房间模型。"
        fi
        return 0
    done
}

INIT_SKIPPED=''
INIT_SUCCEEDED=()
INIT_ISSUES=()

record_init_issue() {
    local db="$1" stage="$2" tid="$3" reason="$4"
    reason=${reason//$'\n'/ }
    reason=${reason//|//}
    INIT_ISSUES+=("${db}|${stage}|${tid}|${reason}")
}

show_init_issue_summary() {
    (( ${#INIT_ISSUES[@]} > 0 )) || return 0
    if (( ${#INIT_SUCCEEDED[@]} > 0 )); then
        local ok_txt="${INIT_SUCCEEDED[*]}"
        say "  ⚠ 初始化部分完成：成功 ${#INIT_SUCCEEDED[@]} 个（${ok_txt// /、}），失败或跳过 ${#INIT_ISSUES[@]} 个。"
    else
        say "  ✗ 本轮初始化全部失败或跳过（共 ${#INIT_ISSUES[@]} 个）。"
    fi
    local item db stage tid rest reason tid_note
    for item in "${INIT_ISSUES[@]}"; do
        db="${item%%|*}"; rest="${item#*|}"
        stage="${rest%%|*}"; rest="${rest#*|}"
        tid="${rest%%|*}"; reason="${rest#*|}"
        tid_note=''; [[ -n "$tid" ]] && tid_note="（任务 ${tid}）"
        say "    · 库 $db [$stage]${tid_note}：$(limit_text "$reason" 240)"
    done
}

# 设计库还要确认模型已追平。非设计库和旧后端可以省略模型进度。
init_dbnum_ready() {
    local doc="$1" db="$2"
    printf '%s' "$doc" | "$JQ" -e --argjson d "$db" '
        any((.dbnums // [])[]; .dbnum == $d and .initialized == true and
            (if ((.db_type // "") | ascii_upcase) == "DESI"
             then .model_verdict == "in_sync"
             else (.model_verdict // "in_sync") as $v | ($v == "in_sync" or $v == "ok")
             end))
    ' >/dev/null 2>&1
}

# 授权失败不能靠轮询恢复。只输出库号和固定指引，不回显响应里的登录信息。
login_required() {
    [[ "$1" == 401 || "${2:-}" =~ site_access\.login|HTTP[[:space:]]*401|[Uu]nauthorized ]]
}

login_hint() {
    say "  ✗ 库 $1 写入未获授权（HTTP 401 / site_access.login）。请重新登录普华，在监控面板配对，确认后仅重试未完成库。已有模型仍可查看，无需填写数据中心推送令牌。"
}

run_init() {
    local allow_degraded="$1"; shift
    local raw_dbs=("$@") dbs=() db
    INIT_SKIPPED=''
    INIT_SUCCEEDED=()
    INIT_ISSUES=()
    for db in "${raw_dbs[@]}"; do
        if [[ " ${dbs[*]} " != *" $db "* ]]; then dbs+=("$db"); fi
    done
    (( ${#dbs[@]} > 0 )) || return 0
    if [[ " $PROTECT_PORTS " == *" $BACKEND_PORT "* ]]; then die 2 '后端端口在受保护名单里，不向它发初始化请求'; fi
    service_health backend || die 4 "后端现在不正常（$H_REASON），没法初始化库。先运行 stack status / stack up"
    local health_before="$H_JSON"
    if [[ "$(json_get "$health_before" '.mode')" == setup ]]; then
        say '后端在设置模式（配置还不完整），先不初始化库。在向导页里填完之后再运行 stack up。'
        return 0
    fi
    local list="${dbs[*]}"; say "初始化库 ${list// /、}（解析数据并生成这些库的模型）"
    if ! http_get "$BACKEND_URL/api/v1/dbnums" 60 || ! is_json "$HTTP_BODY"; then
        login_required "$HTTP_STATUS" "$HTTP_BODY" && login_hint "$list"
        die 4 '后端的库列表（GET /api/v1/dbnums）读不出来，没法初始化。运行 stack status 看后端是否正常'
    fi
    local dbnums_doc="$HTTP_BODY" need=()
    for db in "${dbs[@]}"; do
        if [[ "$(printf '%s' "$dbnums_doc" | "$JQ" -r --argjson d "$db" '[(.dbnums // [])[] | select(.dbnum == $d)] | length')" == 0 ]]; then
            say "  ✗ 库 $db 不在后端的库列表里：当前 MDB 未包含或库文件缺失，已跳过并继续其余库。"
            record_init_issue "$db" 'preflight' '' '不在后端库列表中（当前 MDB 未包含或库文件缺失）'
            continue
        fi
        if ! init_dbnum_ready "$dbnums_doc" "$db"; then
            need+=("$db")
        else
            INIT_SUCCEEDED+=("$db")
        fi
    done

    local requested_epoch=$(( $(date +%s) - 5 ))
    local resumed=false
    restore_queue() { [[ "$resumed" == true ]] && http_post "$BACKEND_URL/api/v1/queue/pause" '{}' 15 >/dev/null 2>&1 || true; }

    if (( ${#need[@]} == 0 )); then
        (( ${#INIT_SUCCEEDED[@]} > 0 )) && say '  都已经初始化过了，不重复做。'
        show_init_issue_summary
        return 0
    fi

    wait_room_init_ready
    if [[ "$R_EXPLICIT_BLOCKED" == true || "$R_STATUS" == blocked ]]; then
        say "  ✗ 房间参照模型初始化未通过（${R_REASON:-没有给出原因}）。"
        local p; while IFS= read -r p; do [[ -n "$p" ]] && say "    · $p"; done <<<"$R_PROBLEMS"
        say '  请先排查问题后运行 stack rooms-rebuild 重新初始化房间模型。'
        die 4 '房间模型初始化未通过，禁止执行库初始化'
    fi
    if [[ "$R_STATUS" == degraded && "$allow_degraded" != true ]]; then
        say '  房间模型存在缺口，未确认前不初始化库。'
        local p; while IFS= read -r p; do [[ -n "$p" ]] && say "    · $p"; done <<<"$R_PROBLEMS"
        [[ -z "$R_PROBLEMS" && -n "$R_REASON" ]] && say "    · $R_REASON"
        say '  运行 stack rooms-rebuild 重新初始化房间模型，或确认缺口无影响后加 -AllowDegradedRooms 继续。'
        die 4 '房间模型存在缺口，未确认前禁止执行库初始化'
    fi
    [[ "$R_STATUS" == unsupported ]] && say "  提示：这个后端算不了房间（${R_REASON:-后端没有说明原因}），本次仅生成模型、不计算房间归属。"

    if [[ "$R_QUEUE_PAUSED" == true ]]; then
        if ! http_post "$BACKEND_URL/api/v1/queue/resume" '{}' 30; then
            if login_required "$HTTP_STATUS" "$HTTP_BODY"; then login_hint "${need[*]}"; die 4 '未恢复出队，未提交初始化请求'; fi
            die 4 "后端的任务队列处于暂停状态（增量同步关着），临时恢复出队失败（$HTTP_ERROR）：$(limit_text "$HTTP_BODY" 200)"
        fi
        resumed=true
        say '  后端的任务队列处于暂停状态（增量同步关着）：先临时恢复出队，初始化完成后再暂停回去。'
    fi

    local csv body; csv=$(IFS=,; printf '%s' "${need[*]}")
    body=$("$JQ" -nc --arg p "$PROJECT_NAME" --argjson dbs "[$csv]" --argjson allow "$allow_degraded" \
        'if $allow then {project: $p, dbnums: $dbs, allow_degraded_rooms: true} else {project: $p, dbnums: $dbs} end')
    if ! http_post "$BACKEND_URL/api/v1/update/execute" "$body" 120; then
        if login_required "$HTTP_STATUS" "$HTTP_BODY"; then
            login_hint "${need[*]}"
            for db in "${need[@]}"; do record_init_issue "$db" 'enqueue' '' '普华登录未授权'; done
            restore_queue
            show_init_issue_summary
            return 0
        fi
        local error="$HTTP_ERROR"
        restore_queue
        die 4 "后端没有接受初始化请求（$error）"
    fi
    local exec_doc="$HTTP_BODY" enqueued w excluded_dbs=' '
    local rejection
    rejection=$("$JQ" -r '[.error,.message,.code,.reason] | map(select(.!=null)|tostring) | join(" ")' <<<"$exec_doc" 2>/dev/null)
    if login_required 0 "$rejection"; then
        login_hint "${need[*]}"
        for db in "${need[@]}"; do record_init_issue "$db" 'enqueue' '' '普华登录未授权'; done
        restore_queue
        show_init_issue_summary
        return 0
    fi
    enqueued=$(printf '%s' "$exec_doc" | "$JQ" -r '(.enqueued // []) | map(select(. != null)) | length' 2>/dev/null || echo 0)
    local need_txt="${need[*]}"; say "  已请求初始化库 ${need_txt// /、}：入队 $enqueued 个批次（系统库和字典库按后端的设计一并处理）"

    local task_map='' m_db m_tid
    while IFS=$'\t' read -r m_db m_tid; do
        [[ -n "$m_db" && -n "$m_tid" ]] && task_map+="${m_db}=${m_tid}"$'\n'
    done < <(printf '%s' "$exec_doc" | "$JQ" -r '((.enqueued // []) + (.merged // []))[] | select(. != null and .dbnum != null and (.task_id // "") != "") | "\(.dbnum)\t\(.task_id)"' 2>/dev/null)

    local b_db b_reason
    while IFS=$'\t' read -r b_db b_reason; do
        [[ -z "$b_db" ]] && continue
        if login_required 0 "$b_reason"; then login_hint "$b_db"; b_reason='普华登录未授权'; fi
        say "  ✗ 库 $b_db 被后端挡下（已跳过，继续其余库）：$(limit_text "$b_reason" 200)"
        if [[ " ${need[*]} " == *" $b_db "* ]]; then
            excluded_dbs+="$b_db "
            record_init_issue "$b_db" 'enqueue' '' "${b_reason:-后端挡下，未说明原因}"
        fi
    done < <(printf '%s' "$exec_doc" | "$JQ" -r '(.blocked // [])[] | select(. != null and .dbnum != null) | "\(.dbnum)\t\((.reason // "") | .[0:240])"' 2>/dev/null)

    while IFS= read -r w; do
        if login_required 0 "$w"; then
            if [[ "$w" =~ dbnum=([0-9]+) ]]; then
                db=${BASH_REMATCH[1]}
                if [[ " ${need[*]} " == *" $db "* && "$excluded_dbs" != *" $db "* ]]; then
                    login_hint "$db"; excluded_dbs+="$db "; record_init_issue "$db" 'enqueue' '' '普华登录未授权'
                fi
            else
                login_hint "${need[*]}"; restore_queue; die 4 '授权失败，请先核对已提交的任务'
            fi
        elif [[ -n "$w" ]]; then say "  后端提示：$(limit_text "$w" 200)"; fi
    done < <(printf '%s' "$exec_doc" | "$JQ" -r '(.warnings // [])[] | select(. != null and . != "")' 2>/dev/null)

    local skipped=() skip_reason
    for db in "${need[@]}"; do
        [[ "$excluded_dbs" == *" $db "* ]] && continue
        skip_reason=$(printf '%s' "$exec_doc" | "$JQ" -r --arg d "$db" '[(.warnings // [])[] | tostring | select(test("^\\s*dbnum=" + $d + "\\s*[:：].*(没有可入队的批次|已拒绝)"))] | .[0] // ""' 2>/dev/null)
        if [[ -n "$skip_reason" ]]; then
            skipped+=("$db")
            excluded_dbs+="$db "
            record_init_issue "$db" 'enqueue' '' "$skip_reason"
        fi
    done
    if (( ${#skipped[@]} > 0 )); then
        INIT_SKIPPED="${skipped[*]}"
        say "  ✗ 库 ${INIT_SKIPPED// /、} 后端没有入队，这一次不会初始化（原因见上面的「后端提示」）。"
    fi

    local active=()
    for db in "${need[@]}"; do
        [[ "$excluded_dbs" == *" $db "* ]] || active+=("$db")
    done
    if (( ${#active[@]} == 0 )); then
        restore_queue
        show_init_issue_summary
        return 0
    fi
    if [[ -n "$INIT_SKIPPED" || "$excluded_dbs" != ' ' ]]; then
        local at="${active[*]}"; say "  其余点名的库（${at// /、}）照常等它们做完。"
    fi

    lookup_init_task_id() {
        local target="$1" line
        while IFS= read -r line; do
            [[ "$line" == "${target}="* ]] && { printf '%s' "${line#*=}"; return 0; }
        done <<<"$task_map"
    }
    local task_miss=''
    get_task_miss() {
        local target="$1" line
        while IFS= read -r line; do
            [[ "$line" == "${target}="* ]] && { printf '%s' "${line#*=}"; return 0; }
        done <<<"$task_miss"
        printf '0'
    }
    set_task_miss() {
        local target="$1" val="$2" line out=''
        while IFS= read -r line; do
            [[ -z "$line" || "$line" == "${target}="* ]] && continue
            out+="${line}"$'\n'
        done <<<"$task_miss"
        [[ "$val" != 0 ]] && out+="${target}=${val}"$'\n'
        task_miss="$out"
    }

    local started=$SECONDS last_note=$SECONDS done_in_run=0 cur_doc=''
    while true; do
        cur_doc=''
        if http_get "$BACKEND_URL/api/v1/dbnums" 30 && is_json "$HTTP_BODY"; then
            cur_doc="$HTTP_BODY"
        elif login_required "$HTTP_STATUS" "$HTTP_BODY"; then
            login_hint "${active[*]}"; restore_queue; die 4 '无法核对同步状态，先检查已有任务，不自动重试'
        fi

        if (( ${#active[@]} > 0 )); then
            local newly_done=' ' newly_failed=' ' no_tid=() tid st msg miss
            for db in "${active[@]}"; do
                tid=$(lookup_init_task_id "$db")
                if [[ -n "$tid" ]]; then
                    local enc_tid
                    enc_tid=$(printf '%s' "$tid" | "$JQ" -sRr '@uri')
                    if http_get "$BACKEND_URL/api/v1/tasks/$enc_tid" 15 && is_json "$HTTP_BODY"; then
                        set_task_miss "$db" 0
                        st=$(printf '%s' "$HTTP_BODY" | "$JQ" -r '.state // ""' 2>/dev/null)
                        if login_required "$HTTP_STATUS" "$HTTP_BODY"; then
                            login_hint "$db"
                            record_init_issue "$db" 'task' '' '普华登录未授权'
                            newly_failed+="$db "
                        elif [[ "$st" == succeeded ]] && init_dbnum_ready "$cur_doc" "$db"; then
                            INIT_SUCCEEDED+=("$db")
                            done_in_run=$(( done_in_run + 1 ))
                            newly_done+="$db "
                            say "  ✓ 库 $db 初始化完成（成功 ${#INIT_SUCCEEDED[@]}/${#dbs[@]}）"
                        elif [[ "$st" == failed || "$st" == cancelled || "$st" == partial || "$st" == yielded ]]; then
                            msg=$(printf '%s' "$HTTP_BODY" | "$JQ" -r '.result.batch.message // .error // .message // ""' 2>/dev/null)
                            [[ -z "$msg" ]] && msg="任务终态为 $st，后端没有给出原因"
                            say "  ✗ 库 $db 初始化失败（任务 $tid），已跳过：$(limit_text "$msg" 240)"
                            record_init_issue "$db" 'task' "$tid" "$msg"
                            newly_failed+="$db "
                        fi
                    else
                        if login_required "$HTTP_STATUS" "$HTTP_BODY"; then
                            login_hint "$db"; record_init_issue "$db" 'task' '' '普华登录未授权'
                            newly_failed+="$db "; continue
                        fi
                        miss=$(get_task_miss "$db")
                        miss=$(( miss + 1 ))
                        set_task_miss "$db" "$miss"
                        if (( miss >= 5 )); then
                            if [[ -n "$cur_doc" ]] && init_dbnum_ready "$cur_doc" "$db"; then
                                INIT_SUCCEEDED+=("$db")
                                done_in_run=$(( done_in_run + 1 ))
                                newly_done+="$db "
                                say "  ✓ 库 $db 初始化完成（成功 ${#INIT_SUCCEEDED[@]}/${#dbs[@]}）"
                            else
                                msg="后端任务状态连续 5 次缺失或不可读（task_id=$tid）"
                                say "  ✗ 库 $db $msg"
                                record_init_issue "$db" 'task' "$tid" "$msg"
                                newly_failed+="$db "
                            fi
                        fi
                    fi
                else
                    no_tid+=("$db")
                fi
            done

            if (( ${#no_tid[@]} > 0 )); then
                if http_get "$BACKEND_URL/api/v1/tasks?state=failed&limit=200" 15 && is_json "$HTTP_BODY"; then
                    local f_db f_tid f_msg
                    while IFS=$'\x1f' read -r f_db f_tid f_msg; do
                        [[ -z "$f_db" ]] && continue
                        [[ "$newly_failed" == *" $f_db "* ]] && continue
                        if login_required 0 "$f_msg"; then login_hint "$f_db"; f_msg='普华登录未授权'; f_tid=''; fi
                        say "  ✗ 库 $f_db 初始化失败${f_tid:+（任务 $f_tid）}，已跳过：$(limit_text "$f_msg" 240)"
                        record_init_issue "$f_db" 'task' "$f_tid" "${f_msg:-后端没有给出原因}"
                        newly_failed+="$f_db "
                    done < <(printf '%s' "$HTTP_BODY" | "$JQ" -r --argjson n "[$(IFS=,; printf '%s' "${no_tid[*]}")]" --argjson since "$requested_epoch" '
                        def rfc3339_epoch:
                            if type != "string" or length < 19 then null
                            else
                                (capture("^(?<dt>\\d{4}-\\d{2}-\\d{2}[Tt ]\\d{2}:\\d{2}:\\d{2})(?:\\.\\d+)?(?<tz>Z|z|[+-]\\d{2}:\\d{2})?$") // null) as $c |
                                if $c == null then null
                                else
                                    (($c.dt | sub(" "; "T") | sub("t"; "T")) + "Z" | try fromdateiso8601 catch null) as $base |
                                    if $base == null then null
                                    elif ($c.tz == null or $c.tz == "" or $c.tz == "Z" or $c.tz == "z") then $base
                                    else
                                        (($c.tz[1:3] | tonumber) * 3600 + ($c.tz[4:6] | tonumber) * 60) as $off |
                                        if ($c.tz[0:1] == "+") then ($base - $off) else ($base + $off) end
                                    end
                                end
                            end;
                        [(.tasks // [])[] | (.dbnum | tonumber?) as $d | select($d != null and ($n | index($d)) != null) | (.finished_at | rfc3339_epoch) as $ts | select($ts != null and $ts >= $since) | "\($d)\u001f\(.task_id // "")\u001f\((.result.batch.message // .error // .message // "失败") | .[0:240])"] | .[]
                    ' 2>/dev/null)
                fi
                if [[ -n "$cur_doc" ]]; then
                    for db in "${no_tid[@]}"; do
                        [[ "$newly_failed" == *" $db "* ]] && continue
                        if init_dbnum_ready "$cur_doc" "$db"; then
                            INIT_SUCCEEDED+=("$db")
                            done_in_run=$(( done_in_run + 1 ))
                            newly_done+="$db "
                            say "  ✓ 库 $db 初始化完成（成功 ${#INIT_SUCCEEDED[@]}/${#dbs[@]}）"
                        fi
                    done
                fi
            fi

            local check_q=()
            for db in "${active[@]}"; do
                [[ "$newly_done" == *" $db "* || "$newly_failed" == *" $db "* ]] && continue
                check_q+=("$db")
            done
            if (( ${#check_q[@]} > 0 )) && http_get "$BACKEND_URL/api/v1/queue" 15 && is_json "$HTTP_BODY"; then
                local q_db q_tid q_msg
                while IFS=$'\x1f' read -r q_db q_tid q_msg; do
                    [[ -z "$q_db" ]] && continue
                    [[ "$newly_failed" == *" $q_db "* ]] && continue
                    if login_required 0 "$q_msg"; then login_hint "$q_db"; q_msg='普华登录未授权'; q_tid=''; fi
                    say "  ✗ 库 $q_db 因前置依赖阻塞已跳过：$(limit_text "$q_msg" 240)"
                    record_init_issue "$q_db" 'prerequisite' "$q_tid" "${q_msg:-前置系统库/依赖任务失败}"
                    newly_failed+="$q_db "
                done < <(printf '%s' "$HTTP_BODY" | "$JQ" -r --argjson n "[$(IFS=,; printf '%s' "${check_q[*]}")]" '
                    def phase_rank: if . == "meta" then 0 elif . == "catalogue" then 1 elif . == "design" then 2 else -1 end;
                    (.blockers // []) as $blks |
                    (.rows // []) as $rows |
                    select(($blks | length) > 0) |
                    $rows[] |
                    (.dbnum | tonumber?) as $d |
                    ((.task_id // "") | tostring) as $rtid |
                    (.blocked_by_phase // "") as $bp |
                    ((.phase // "design") | tostring) as $rp |
                    ($rp | phase_rank) as $rr |
                    select($d != null and ($n | index($d)) != null and $bp != "") |
                    select(([ $rows[] | ((.dbnum | tonumber?) // null) as $od | ((.task_id // "") | tostring) as $otid | select((($rtid != "" and $otid == $rtid) or ($od != null and $od == $d)) | not) | select((.phase // "") == $bp and (.state == "running" or (.state == "queued" and (((.blocked_by_phase // "") | tostring) == "")))) ] | length) == 0) |
                    ((.waiting_on // []) | map(tonumber?)) as $wo |
                    [$blks[] |
                        ((.phase // "") | tostring) as $bph |
                        ($bph | phase_rank) as $br |
                        ((.dbnum | tonumber?) // null) as $bd |
                        select(
                            ($br >= 0 and $rr >= 0 and $br < $rr and ($bd == null or ($wo | index($bd)) != null or (($wo | length) == 0 and $bph == $bp)))
                            or ($bph == $rp and ($bd == null or $bd == $d))
                        )
                    ] as $m |
                    select(($m | length) > 0) |
                    ([$m[] | (if .dbnum != null then "库 \(.dbnum)：" else "" end) + (.message // "前置任务失败")] | join("；")) as $msg |
                    "\($d)\u001f\(.task_id // "")\u001f前置阶段（\($bp)）失败阻塞（\($msg | .[0:180])）"
                ' 2>/dev/null)
            fi

            if [[ "$newly_done" != ' ' || "$newly_failed" != ' ' ]]; then
                local kept_active=()
                for db in "${active[@]}"; do
                    [[ "$newly_done" == *" $db "* || "$newly_failed" == *" $db "* ]] || kept_active+=("$db")
                done
                active=("${kept_active[@]+"${kept_active[@]}"}")
                if [[ "$newly_failed" != ' ' ]] && (( ${#active[@]} > 0 )); then
                    local rem_txt="${active[*]}"; say "  已记录以上失败库并跳过，继续跟踪其余库（${rem_txt// /、}）。"
                fi
            fi
        fi

        if (( ${#active[@]} == 0 )); then
            local ig_dbs=() ig_item ig_json='[]'
            for ig_item in "${INIT_ISSUES[@]}"; do
                local ig_rest="${ig_item#*|}"
                if [[ "${ig_rest%%|*}" == prerequisite ]]; then ig_dbs+=("${ig_item%%|*}"); fi
            done
            if (( ${#ig_dbs[@]} > 0 )); then ig_json="[$(IFS=,; printf '%s' "${ig_dbs[*]}")]"; fi
            if (( done_in_run > 0 )); then backend_busy "$ig_json"; fi
            if (( done_in_run == 0 )) || [[ "$BUSY_KNOWN" == true && -z "$BUSY_REASONS" ]]; then
                restore_queue
                if (( ${#INIT_ISSUES[@]} == 0 )); then
                    say "  ✓ 初始化完成（$(( SECONDS - started )) 秒）"
                elif (( ${#INIT_SUCCEEDED[@]} > 0 )); then
                    say "  ✓ 初始化完成（部分库跳过或失败，$(( SECONDS - started )) 秒）"
                    show_init_issue_summary
                else
                    say "  ✗ 初始化结束（未成功，$(( SECONDS - started )) 秒）"
                    show_init_issue_summary
                fi
                if [[ -n "$cur_doc" ]] && (( done_in_run > 0 )); then
                    for db in "${INIT_SUCCEEDED[@]}"; do
                        local line_info
                        line_info=$(printf '%s' "$cur_doc" | "$JQ" -r --argjson d "$db" '(.dbnums // [])[] | select(.dbnum == $d) | "    库 \($d)：数据到会话 \(.applied_sesno)（库文件最新 \(.file_latest_sesno)）；模型 \(.model_verdict)；现在从 \(.model_source) 取模型"' 2>/dev/null)
                        [[ -n "$line_info" ]] && say "$line_info"
                    done
                    confirm_room_alignment "${INIT_SUCCEEDED[@]}"
                fi
                return 0
            fi
        fi

        if (( SECONDS - last_note >= 15 )); then
            backend_busy
            [[ -n "$BUSY_REASONS" ]] && say "  还在初始化（已用 $(( SECONDS - started )) 秒，剩余 ${#active[@]} 个库）：${BUSY_REASONS//$'\n'/；}"
            last_note=$SECONDS
        fi
        if (( SECONDS - started >= T_INIT )); then
            restore_queue
            die 4 "等了 $T_INIT 秒，初始化还没做完（它仍在后台继续跑；可用 stack status 查看，或调大 [timeouts] init_sec）"
        fi
        sleep 2
    done
}

cmd_init() {
    local allow_degraded="$1"; shift
    run_init "$allow_degraded" "$@"
    if (( ${#INIT_ISSUES[@]} > 0 )); then
        local issue_dbs=() item
        for item in "${INIT_ISSUES[@]}"; do issue_dbs+=("${item%%|*}"); done
        local issue_txt="${issue_dbs[*]}"
        if (( ${#INIT_SUCCEEDED[@]} > 0 )); then
            say "⚠ 初始化部分完成：成功 ${#INIT_SUCCEEDED[@]} 个，跳过或失败 ${#INIT_ISSUES[@]} 个（${issue_txt// /、}）。仅重试失败库：监控面板配对后重试库 $issue_txt"
            return 7
        fi
        die 4 "库 ${issue_txt// /、} 没有初始化成功"
    fi
}

cmd_help() {
    cat <<HELP
stack.sh $STACK_VERSION —— 读一份配置，把数据库、后端、前端按顺序起起来，起一个查一个（Linux 版）

用法
  ./stack.sh <命令> [-Config <配置文件>]
      不给 -Config 时用当前目录下的 stack.toml。参数也可以写成 --config、--force、--json、--dry-run、--no-init、--allow-degraded-rooms。

命令
  doctor                      只检查，不起任何服务：配置、程序和版本、端口、内存和磁盘
  up [-NoInit]                按数据库、后端、前端的顺序起；已经在跑的不动
  down [-Force]               反序停。后端在忙、或问不到它忙不忙时什么都不停，加 -Force 才停
  down --wait-seconds N       等待空闲和各服务退出合计最多 N 秒，超时保留现场，不自动强停
  down -WhatIf                只说会停哪些，不动手
  start <服务>                只起一个：database、backend、rs_server 或 frontend。起后端之前数据库要已经在跑
  stop <服务> [-Force]        只停一个。停后端时它在忙、或问不到它忙不忙就不停，加 -Force 才停
  restart <服务> [-Force]     停了再起。默认忙时不停止后端
  init <库号…> [-AllowDegradedRooms]
                              把点名的库解析进数据库并生成模型；房间模型有缺口时加 -AllowDegradedRooms 才继续
  rooms-rebuild               重新初始化房间参照模型，并跟踪后端回执等到就绪或报出原因
  status [-Json]              各服务、必备数据、房间模型与库版本此刻的状态；-Json 打一份 JSON（面板代理用）
  smoke [-Level 0|1]          冒烟检查，缺省做到第 1 层；不初始化、不生成模型
  help                        这段说明

退出码
  0 成功；2 配置或预检有问题；3 另一个 stack 命令在跑；4 服务没起好、没停下来、必备数据未入全或初始化/房间重建未成；5 状态或冒烟有不正常的；6 后端忙、状态未知或等待空闲超时；7 初始化部分完成（有部分库失败或跳过，其余库已完成）

这一版没有的（Windows 的 stack.ps1 有）
  watch、prepare、config、开发档前端。
HELP
}

# ─────────────────────────── 主流程 ───────────────────────────

main() {
    local DOWN_START='' DOWN_END='' wait_seconds=''
    local invoked
    local command='help' target='' config='' force=false as_json=false only_tell=false no_init=false allow_degraded=false level=1 extra=() init_dbs=()
    if (( $# > 0 )) && [[ "$1" != -* ]]; then command="${1,,}"; shift; fi
    if [[ "$command" == down ]]; then monotonic_cs; invoked=$NOW_CS; fi
    while (( $# > 0 )); do
        case "${1,,}" in
            -config|--config) [[ $# -ge 2 ]] || die 2 '-Config 后面要跟配置文件的路径'; config="$2"; shift ;;
            -force|--force) force=true ;;
            --wait-seconds)
                [[ "$command" == down && -z "$wait_seconds" && ${2:-} =~ ^[1-9][0-9]{0,4}$ ]] && (( $2 <= 86400 )) ||
                    die 2 '仅 down 可用一次 --wait-seconds，后面写 1 到 86400 的整数秒'
                wait_seconds="$2"; shift ;;
            -json|--json) as_json=true ;;
            -whatif|-dryrun|--dry-run|--what-if) only_tell=true ;;
            -noinit|--no-init) no_init=true ;;
            -allowdegradedrooms|--allow-degraded-rooms) allow_degraded=true ;;
            -level|--level) [[ $# -ge 2 ]] || die 2 '-Level 后面要跟一个数'; level="$2"; shift ;;
            -h|--help|-\?|/\?) command=help ;;
            *)
                if [[ "$command" =~ ^(start|stop|restart)$ && -z "$target" && "$1" != -* ]]; then
                    target="${1,,}"
                elif [[ "$command" == init && "$1" =~ ^[0-9]+(,[0-9]+)*$ ]]; then
                    local part; IFS=',' read -r -a parts <<<"$1"
                    for part in "${parts[@]}"; do (( part > 0 )) && init_dbs+=("$part") || extra+=("$1"); done
                else
                    extra+=("$1")
                fi ;;
        esac
        shift
    done
    local commands='up、down、start、stop、restart、init、rooms-rebuild、status、doctor、smoke、help'
    case "$command" in
        help) cmd_help; exit 0 ;;
        up|down|rooms-rebuild|status|doctor|smoke) ;;
        init)
            if (( ${#extra[@]} == 0 && ${#init_dbs[@]} == 0 )); then
                printf '%s\n' '要初始化哪几个库？用法：stack.sh init <库号> [<库号> …]，例如 ./stack.sh init 7997 8000。' >&2
                exit 2
            fi ;;
        start|stop|restart)
            [[ "$target" == rs-server ]] && target=rs_server
            case "$target" in
                database|backend|rs_server|frontend) ;;
                '') printf '%s\n' "「$command」后面要跟一个服务名：database、backend、rs_server 或 frontend。例如：stack.sh $command backend" >&2; exit 2 ;;
                *) printf '%s\n' "不认识的服务名「$target」。认识的有 database、backend、rs_server、frontend。" >&2; exit 2 ;;
            esac ;;
        watch|prepare|config) printf '%s\n' "Linux 版入口的第一版还没有「$command」这个命令。可用的命令：$commands。" >&2; exit 2 ;;
        *) printf '%s\n' "不认识的命令「$command」。可用的命令：$commands。" >&2; exit 2 ;;
    esac
    if (( ${#extra[@]} > 0 )); then printf '%s\n' "不认识的参数：${extra[*]}。认识的有 -Config、-Force、-Json、-WhatIf（-DryRun）、-NoInit、-AllowDegradedRooms、-Level；init 后面跟正整数库号。用法见 stack.sh help。" >&2; exit 2; fi

    if [[ "$command" == down ]]; then
        DOWN_START=$invoked
        if [[ -n "$wait_seconds" ]]; then
            [[ "$force" == false && "$only_tell" == false ]] || die 2 '--wait-seconds 不能与 -Force 或 -WhatIf 同用'
            DOWN_END=$((invoked + wait_seconds * 100))
        fi
    fi
    [[ -n "$config" ]] || config="$PWD/stack.toml"
    # 安装包里带的是 stack.default.toml；stack.toml 是用户自己的那一份，包里没有。第一次运行时照缺省配置拷一份出来，然后停下。
    if [[ ! -f "$config" && "$(basename "$config")" == stack.toml && -f "$(dirname "$config")/stack.default.toml" ]]; then
        if [[ "$command" == up || "$command" == doctor ]]; then
            ( umask 077; cp -- "$(dirname "$config")/stack.default.toml" "$config" ) || die 2 "无法创建 $config"
            printf '%s\n' "第一次运行：这里还没有 stack.toml，已经照 stack.default.toml 生成了一份：$config" \
                '请先打开它，把最上面 [project] 一节改成你的工程（E3D 工程根目录、项目名、项目编码、E3D 版本、MDB），保存；' \
                '然后再运行一次。这一次什么都没有起。' \
                '这份 stack.toml 是你自己的，不在安装包里：以后换新一版，解压不会动它。'
            exit 2
        fi
        printf '%s\n' "这里还没有 stack.toml（$config）。先运行 ./stack.sh up：它会照 stack.default.toml 生成一份，请你改好 [project] 再运行。" >&2
        exit 2
    fi
    load_config "$config"

    # 会起停进程的命令：同一个运行目录上同一时刻只许一个（init 与 rooms-rebuild 只调后端接口，不占这把锁）。
    local changes=false
    case "$command" in up|start|stop|restart) changes=true ;; down) [[ "$only_tell" == true ]] || changes=true ;; esac
    case "$command" in up|start|restart) mkdir -p "$ROOT" "$RUN_DIR" "$LOGS_DIR" ;; esac
    if [[ -d "$LOGS_DIR" && "$as_json" != true ]]; then
        mkdir -p "$LOGS_DIR/stack"; LOG_FILE="$LOGS_DIR/stack/stack-$(date '+%Y%m%d').log"
        printf '%s  ──── stack %s（stack.sh %s，进程 %s）────\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$command${target:+ $target}" "$STACK_VERSION" "$$" >>"$LOG_FILE" 2>/dev/null || LOG_FILE=''
    fi
    if [[ "$command" != doctor ]]; then [[ -n "$JQ" && -x "$JQ" ]] || die 2 "找不到 jq。把 jq 放到 $ROOT/bin/jq，或者 apt install jq"; fi
    if [[ "$changes" == true ]]; then take_lock; fi

    local code=0
    case "$command" in
        up) cmd_up "$no_init" "$allow_degraded" ;;
        down) cmd_down "$only_tell" "$force" ;;
        start) cmd_start_one "$target" ;;
        stop) cmd_stop_one "$target" "$force" ;;
        restart) cmd_stop_one "$target" "$force"; cmd_start_one "$target" ;;
        init) cmd_init "$allow_degraded" "${init_dbs[@]}" || code=$? ;;
        rooms-rebuild) cmd_rooms_rebuild || code=$? ;;
        status) cmd_status "$as_json" || code=$? ;;
        doctor) cmd_doctor || code=$? ;;
        smoke) cmd_smoke "$level" || code=$? ;;
    esac
    [[ -n "$LOG_FILE" ]] && printf '%s  退出码 %s\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$code" >>"$LOG_FILE" 2>/dev/null
    exit "$code"
}

# `source stack.sh __lib`：只把上面的函数装进来，不执行任何命令（测试用，和 stack.ps1 的 __lib 一个意思）。
if [[ "${1-}" == __lib ]]; then return 0 2>/dev/null || exit 0; fi
main "$@"
