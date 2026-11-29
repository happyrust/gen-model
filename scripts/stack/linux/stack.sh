#!/usr/bin/env bash
# stack（Linux 版）—— 读一份配置，把数据库、后端、前端按顺序起起来，起一个查一个。
#
# 和 Windows 的 stack.ps1 读同一种 stack.toml，命令、参数、退出码、run/state.json 和 status -Json 的形状与它对齐，
# 这样面板代理在两个系统上用同一套调用方式。用法见 `stack.sh help`。
#
# 几条写死的纪律（和 stack.ps1 一样，改之前先想清楚）：
#   * 停进程只按进程号，而且先核对「进程号 + 启动时间 + 程序路径」；从不按进程名停。
#   * 状态文件里没有记的进程当别人的，不动。占着受保护端口的进程一律不动。
#   * 停的时候先请进程自己退：数据库发 SIGINT，nginx 用它自己的 -s quit；等不到才直接结束。
#     后端没有自己退出的入口，所以它正在忙、或者问不到它忙不忙的时候，down 什么都不停，要 -Force 才停。
#   * 数据库账号口令只在真正起数据库的那一小段里从后端配置读出来、经环境变量递下去；不打印、不上命令行、不进状态文件和日志。
#   * 每个服务的环境变量由这里明确给出，不继承调用方的环境。
#   * 缺省不初始化任何库、不生成模型。
#
# 第一版没有的（stack.ps1 有）：init、rooms-rebuild、watch、prepare、认领游离进程、rs-server、开发档的前端、
# 库版本的细查、房间。依赖：bash 4+、coreutils、curl、awk、ss（iproute2）、setsid 和 flock（util-linux）、jq（包里 bin/jq）。

set -u
STACK_VERSION='0.5.1'
SERVICES=(database backend frontend)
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
    [database]='enabled exe host port user password data_dir'
    [backend]='exe port work_dir config_template resource_dir schema_root plant_ui_web_root rvm_check_dir watch_dbnums'
    [rs_server]='enabled exe port template_dir work_dir wait_storage_version public_url plant_ui_config plant_ui_web_root cors_origins plat_url plat_ukey puhua_database_ip puhua_database_user puhua_database_password mysql_ip mysql_port mysql_user mysql_password'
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
    for key in project.e3d_root project.name project.code project.e3d_version backend.exe backend.port backend.config_template backend.resource_dir backend.schema_root database.port; do
        cfg_has "$key" || die 2 "配置里缺 [${key%%.*}] ${key#*.}"
    done
    for key in project.code database.port backend.port frontend.port; do
        if cfg_has "$key" && [[ "${CFG_TYPE[$key]}" != int ]]; then die 2 "配置$(cfg_at "$key")[${key%%.*}] ${key#*.} 要写成整数，现在是「${CFG[$key]}」"; fi
    done

    NAME=$(cfg stack.name stack)
    ROOT=$(resolve_path "$(cfg stack.root .)" "$config_dir")
    PRIVATE_TEMP=$(cfg stack.private_temp true)
    RUN_DIR="$ROOT/run"; LOGS_DIR="$ROOT/logs"; TMP_DIR="$ROOT/tmp"; STATE_FILE="$RUN_DIR/state.json"

    E3D_ROOT=$(resolve_path "$(cfg project.e3d_root)" "$ROOT")
    PROJECT_NAME=$(cfg project.name)
    PROJECT_FOLDER=$(cfg project.dir "$PROJECT_NAME")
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
    [[ "$RS_ENABLED" == true ]] && die 2 'Linux 版入口的第一版还没有接 rs-server。请在 [rs_server] 里写 enabled = false（三维校审用不到它）'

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

    INIT_AUTO_NEW=$(cfg init.auto_new false)
    INIT_ON_NODE=$(cfg init.on_node_generate false)
    PROTECT_PORTS=$(cfg guard.protect_ports)
    REQUIRE_UNDER_ROOT=$(cfg guard.require_exe_under_root true)
    MIN_DISK_FREE_GB=$(cfg guard.min_disk_free_gb 2)
    MIN_FREE_GB=$(cfg guard.min_commit_free_gb 0)
    T_DATABASE=$(cfg timeouts.database_sec 30); T_BACKEND=$(cfg timeouts.backend_sec 180)
    T_FRONTEND=$(cfg timeouts.frontend_sec 90); T_STOP=$(cfg timeouts.stop_sec 30); T_ESSENTIAL=$(cfg timeouts.essential_sec 300)

    JQ="$ROOT/bin/jq"; [[ -x "$JQ" ]] || JQ=$(command -v jq 2>/dev/null || true)
}

service_enabled() {
    case "$1" in
        database) [[ "$DB_MANAGED" == true ]] ;;
        backend) return 0 ;;
        frontend) [[ "$FRONTEND_ENABLED" == true ]] ;;
    esac
}
service_title() { case "$1" in database) printf '数据库' ;; backend) printf '后端' ;; frontend) printf '前端' ;; esac; }
service_port() { case "$1" in database) printf '%s' "$DB_PORT" ;; backend) printf '%s' "$BACKEND_PORT" ;; frontend) printf '%s' "$FRONTEND_PORT" ;; esac; }
service_exe() { case "$1" in database) printf '%s' "$DB_EXE" ;; backend) printf '%s' "$BACKEND_EXE" ;; frontend) printf '%s' "$FRONTEND_EXE" ;; esac; }
service_timeout() { case "$1" in database) printf '%s' "$T_DATABASE" ;; backend) printf '%s' "$T_BACKEND" ;; frontend) printf '%s' "$T_FRONTEND" ;; esac; }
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
    HTTP_STATUS=$(curl -s --noproxy '*' -m "$timeout" -o "$body_file" -w '%{http_code}' "$url" 2>/dev/null) || true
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
    local name="$1" pid="$2" log="$3"
    state_write '.services[$name] = {exe: $exe, marker: "", pid: ($pid | tonumber), startedAt: $started, log: $log, wrapperTicks: "", wrapperPid: 0, startTicks: $ticks, adopted: "", port: ($port | tonumber)}' \
        --arg name "$name" --arg exe "$(proc_exe "$pid")" --arg pid "$pid" --arg started "$(proc_started_at "$pid")" --arg log "$log" --arg ticks "$(proc_start_ticks "$pid")" --arg port "$(service_port "$name")"
}
state_forget() { state_write 'del(.services[$name])' --arg name "$1"; }

# 状态文件里记着的那个进程还是不是原来那一个。是：返回 0。不是：返回 1，原因在 RECORD_WHY。
RECORD_WHY=''
record_is_ours() {
    local name="$1" pid ticks exe actual
    pid=$(state_get "$name" pid); ticks=$(state_get "$name" startTicks); exe=$(state_get "$name" exe)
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
# 在「第一个 [节] 之前」设一个键：有就换值（原来带引号的数字继续带引号，行尾注释留着），没有就插在第一个 [节] 前面。
# kind：string / int / bool / array（array 的值是空格隔开的整数）。
toml_top_set() {
    local file="$1" key="$2" kind="$3" value="$4"
    awk -v key="$key" -v kind="$kind" -v value="$value" '
        function literal(quote_numbers,    v) {
            if (kind == "bool") return value
            if (kind == "int") return quote_numbers ? "\"" value "\"" : value
            if (kind == "array") { v = value; gsub(/ +/, ", ", v); return "[" v "]" }
            v = value; gsub(/\\/, "\\\\", v); gsub(/"/, "\\\"", v); return "\"" v "\""
        }
        !done && /^[ \t]*\[/ { print key " = " literal(0); done = 1 }
        !done && match($0, "^[ \t]*" key "[ \t]*=[ \t]*") {
            head = substr($0, 1, RLENGTH); old = substr($0, RLENGTH + 1); tail = ""
            quoted = (old ~ /^["\047]/)
            if (quoted) { q = substr(old, 1, 1); rest = substr(old, 2); at = index(rest, q); if (at > 0) { after = substr(rest, at + 1); if (after ~ /^[ \t]*#/) tail = after } }
            else if (match(old, /[ \t]*#.*$/)) tail = substr(old, RSTART)
            print head literal(quoted) tail; done = 1; next
        }
        { print }
        END { if (!done) print key " = " literal(0) }' "$file" >"$file.tmp" && mv "$file.tmp" "$file"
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
        local bind="$BIND_HOST:$BACKEND_PORT" changed=13
        sed 's/\r$//' "$BACKEND_TEMPLATE" >"$BACKEND_CONFIG"
        chmod 600 "$BACKEND_CONFIG"
        toml_top_set "$BACKEND_CONFIG" project_path string "$E3D_ROOT"
        toml_top_set "$BACKEND_CONFIG" project_name string "$PROJECT_FOLDER"
        toml_top_set "$BACKEND_CONFIG" project_code int "$PROJECT_CODE"
        toml_top_set "$BACKEND_CONFIG" surreal_ns int "$PROJECT_CODE"
        toml_top_set "$BACKEND_CONFIG" mdb_name string "$PROJECT_MDB"
        toml_top_set "$BACKEND_CONFIG" e3d_version string "$E3D_VERSION"
        toml_top_set "$BACKEND_CONFIG" v_ip string "$DB_HOST"
        toml_top_set "$BACKEND_CONFIG" v_port int "$DB_PORT"
        toml_top_set "$BACKEND_CONFIG" store_mode string rocksdb
        toml_top_set "$BACKEND_CONFIG" http_api_addr string "$bind"
        toml_top_set "$BACKEND_CONFIG" server_release_ip string "$bind"
        toml_top_set "$BACKEND_CONFIG" auto_initialize_new_dbnums bool "$INIT_AUTO_NEW"
        toml_top_set "$BACKEND_CONFIG" node_generate_data_ingest bool "$INIT_ON_NODE"
        if cfg_has backend.watch_dbnums; then toml_top_set "$BACKEND_CONFIG" watch_dbnums array "$(cfg backend.watch_dbnums)"; changed=$(( changed + 1 )); fi
        local key
        for key in "${!CFG[@]}"; do
            [[ "$key" == backend.config_set.* ]] || continue
            [[ "${key,,}" =~ pass|user|secret|token ]] && die 2 "配置 [backend.config_set] 里不要放账号口令类的键（${key#backend.config_set.}）。入口不经手后端配置里的账号口令"
            toml_top_set "$BACKEND_CONFIG" "${key#backend.config_set.}" "${CFG_TYPE[$key]}" "${CFG[$key]}"; changed=$(( changed + 1 ))
        done
        if [[ -n "$DB_USER" ]]; then toml_top_set "$BACKEND_CONFIG" v_user string "$DB_USER"; changed=$(( changed + 1 )); fi
        if [[ -n "$DB_PASSWORD" ]]; then toml_top_set "$BACKEND_CONFIG" v_password string "$DB_PASSWORD"; changed=$(( changed + 1 )); fi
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
        sed -i "1i # 由 stack.sh 从模板生成（$(date '+%Y-%m-%d %H:%M:%S')）。入口改过 $changed 个键，其余照模板。" "$BACKEND_CONFIG"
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
extra_env() { local prefix="$1." key; for key in "${!CFG[@]}"; do [[ "$key" == "$prefix"* ]] && SPEC_ENV+=("${key#"$prefix"}=${CFG[$key]}"); done; }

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
            SPEC_ENV+=("SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE=0"); extra_env database.env
            if [[ "$secrets" == secrets ]]; then
                local user pass
                user=$(toml_top_get "$BACKEND_CONFIG" v_user); pass=$(toml_top_get "$BACKEND_CONFIG" v_password)
                [[ -n "$user" && -n "$pass" ]] || die 4 "后端配置 $BACKEND_CONFIG 里没有数据库账号（v_user / v_password 两个键）"
                SPEC_ENV+=("SURREAL_USER=$user" "SURREAL_PASS=$pass")
            fi ;;
        backend)
            SPEC_EXE="$BACKEND_EXE"; SPEC_CWD="$BACKEND_WORK"; SPEC_ARGS=()
            SPEC_ENV+=("DB_OPTION_FILE=$BACKEND_CONFIG" "AIOS_STORE_MODE=rocksdb" "PLANT_ASSET_ROOT=$BACKEND_WORK/assets" "GEN_MODEL_RUN_DIR=$BACKEND_WORK"
                "AIOS_DIRECT_INDEX_DIR=$BACKEND_WORK/direct-index" "AIOS_E3D_SCHEMA_ROOT=$BACKEND_SCHEMA" "AIOS_OPEN_BROWSER=0" "RUST_MIN_STACK=134217728" "RUST_BACKTRACE=1")
            [[ -n "$BACKEND_PLANT_UI" ]] && SPEC_ENV+=("PLANT_UI_WEB_ROOT=$BACKEND_PLANT_UI")
            backend_auto_mem_env
            extra_env backend.env ;;
        frontend)
            SPEC_EXE="$FRONTEND_EXE"; SPEC_CWD="$FRONTEND_WORK"; SPEC_ARGS=(-p "$FRONTEND_WORK/" -c conf/nginx.conf)
            extra_env frontend.env ;;
    esac
}

# 起一个服务。setsid 让它脱离当前终端会话（关终端、断开 ssh 都不带走它）；sh 把自己的进程号写进 pid 文件、
# 把输入输出接好，然后原地换成服务本身，所以那个进程号就是服务的进程号。
start_service() {
    local name="$1" title; title=$(service_title "$name")
    service_spec "$name" secrets
    [[ -n "$AUTO_MEM_NOTE" ]] && say "  $AUTO_MEM_NOTE"
    mkdir -p "$RUN_DIR" "$(dirname "$SPEC_LOG")" "$SPEC_CWD"; [[ "$PRIVATE_TEMP" == true ]] && mkdir -p "$TMP_DIR"
    local pid_file="$RUN_DIR/$name.spawn.pid"; rm -f "$pid_file"
    # 子 shell 里一路 exec 下去，不留下等着的 bash；输入输出都接到别处，锁文件（9 号）先关掉——
    # 否则服务会一直拿着入口的输出管道和这把锁，调用方读不到结束，下一条 stack 命令也拿不到锁。
    (
        cd "$SPEC_CWD" || exit 1
        exec 9>&-
        exec env -i "${SPEC_ENV[@]}" setsid sh -c 'echo $$ > "$1"; log="$2"; shift 2; exec "$@" </dev/null >>"$log" 2>&1' stack-spawn "$pid_file" "$SPEC_LOG" "$SPEC_EXE" "${SPEC_ARGS[@]}" </dev/null >/dev/null 2>&1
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
            if [[ "$(json_get "$H_JSON" '.mode')" == setup ]]; then H_OK=1; H_DETAIL='设置模式：配置还不完整，等着在向导页里填'; return 0; fi
            local bind; bind=$(json_get "$H_JSON" '.http.bind_addr')
            if [[ -n "$bind" && "$bind" != *":$BACKEND_PORT" ]]; then H_REASON="应答来自另一个后端（它监听 $bind），不是本套的"; return 1; fi
            if [[ "$(printf '%s' "$H_JSON" | "$JQ" -r '.sul_db.connected == true')" != true ]]; then H_REASON='后端有应答，但它还没连上数据库（sul_db.connected 不是 true）'; return 1; fi
            local status; status=$(json_get "$H_JSON" '.status')
            H_OK=1; H_DETAIL="已连数据库；自报 status=$status"
            if [[ "$status" != ok ]]; then
                H_DETAIL+="（降级项：$(json_get "$H_JSON" '(.degraded_sections // []) | join(",")')；阻断项：$(json_get "$H_JSON" '(.blocking_conditions // []) | join(",")')）"
            fi ;;
        frontend)
            local url="http://127.0.0.1:$FRONTEND_PORT"
            H_CHECKED="GET $url/ 要回前端首页，并且经它转发的 /api/v1/health 来自本套的后端"
            http_get "$url/" 8 || { H_REASON="没有应答（$HTTP_ERROR）"; return 1; }
            [[ "$HTTP_BODY" == *'id="app"'* ]] || { H_REASON='应答不是前端首页（里面没有 id="app"）'; return 1; }
            http_get "$url/api/v1/health" 8; if (( HTTP_STATUS == 0 )); then H_REASON="首页有了，但经前端转发的后端健康检查没通（$HTTP_ERROR）"; return 1; fi
            is_json "$HTTP_BODY" || { H_REASON="首页有了，但经前端转发的后端健康检查没有拿到正常应答（HTTP $HTTP_STATUS）。多半是后端没在跑"; return 1; }
            local bind; bind=$(json_get "$HTTP_BODY" '.http.bind_addr')
            if [[ "$(json_get "$HTTP_BODY" '.mode')" != setup && "$bind" != *":$BACKEND_PORT" ]]; then H_REASON="前端把接口请求转给了别的后端（那一个监听「$bind」），不是本套的 $BACKEND_PORT"; return 1; fi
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
check_frontend_inputs() {
    [[ -f "$FRONTEND_ROOT/index.html" ]] || problem "前端产物不在：$FRONTEND_ROOT/index.html" '检查 [frontend] root'
    [[ -f "$(dirname "$FRONTEND_EXE")/conf/mime.types" ]] || problem "nginx 的 mime.types 不在：$(dirname "$FRONTEND_EXE")/conf/mime.types" '把 nginx 自带的 mime.types 放到 nginx 程序旁边的 conf/ 下面'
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
    fi
    if (( ours == 1 )); then note "$title 已经在跑（进程 $(state_get "$name" pid)，端口 $port）"
    else problem "$title 的端口 $port 被别的进程占着：$(proc_brief "$(printf '%s\n' $owners | head -1)")" '那个进程不是本套起的，入口不会动它。停掉它，或把配置里这个服务的 port 换一个'; fi
    return 0
}

preflight() {
    PROBLEMS=0; FIRST_PROBLEM=''
    check_tools
    (( PROBLEMS > 0 )) && return 1
    local name
    for name in $(enabled_services); do check_exe_of "$name"; done
    check_backend_inputs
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
    local name="$1" port owners
    port=$(service_port "$name")
    H_JSON=''; S_STATE=stopped; S_REASON=''; S_PID=0; S_VERSION=''; S_START=''; S_MEM=0; S_LOG=''; S_DETAIL=''; S_CHECKED=''; S_NEXT=''
    owners=$(port_owners "$port")
    if ! state_has "$name"; then
        if [[ -n "$owners" ]]; then
            S_STATE=bad; S_CHECKED="本套有没有起它的记录；端口 $port 上有没有进程在听"
            S_REASON="本套没起它，但端口 $port 被别的进程占着：$(proc_brief "$(printf '%s\n' $owners | head -1)")"
            S_NEXT='那个进程不是本套起的，入口不会动它。停掉它，或把配置里这个服务的 port 换一个，再运行 stack up'
        fi
        return 0
    fi
    S_LOG=$(state_get "$name" log)
    if ! record_is_ours "$name"; then
        S_STATE=bad; S_CHECKED="本套记下的那个进程（进程号 $(state_get "$name" pid)，起于 $(state_get "$name" startedAt)）还在不在、是不是原来那一个"
        S_REASON="$RECORD_WHY。本套上次起它是在 $(state_get "$name" startedAt)"; S_NEXT='运行 stack up：它会把这一个重新起起来，别的服务不动'
        [[ -n "$owners" ]] && { S_REASON+="；端口 $port 现在被 $(proc_brief "$(printf '%s\n' $owners | head -1)") 占着"; S_NEXT="端口 $port 现在被别的进程占着，入口不会动它。先停掉那个进程（或换端口），再运行 stack up"; }
        return 0
    fi
    S_PID=$(state_get "$name" pid); S_START=$(proc_started_at "$S_PID" '%H:%M:%S'); S_MEM=$(proc_mem_gb "$S_PID")
    service_health "$name" || true
    S_VERSION="$H_VERSION"; S_DETAIL="$H_DETAIL"; S_CHECKED="$H_CHECKED"
    if (( H_OK == 1 )); then S_STATE=ok
    else S_STATE=bad; S_REASON="进程在，但检查没通过：$H_REASON"; S_NEXT='如果是刚起来，过一会儿再运行 stack status；如果它依赖的服务（前端依赖后端，后端依赖数据库）不正常，先运行 stack up 把那个补起来；一直不好就 stack down 之后再 stack up'; fi
}

state_word() { case "$1" in ok) printf '正常' ;; bad) printf '不正常' ;; *) printf '没在跑' ;; esac; }

# 打状态表（-Json 时改打一份 JSON，形状和 stack.ps1 的 status -Json 一样；Linux 版还不查房间，那一格是 null）。
# 后端的健康应答原文留在 STATUS_BACKEND_HEALTH 里，调用方拿它说必备数据。
# 返回不正常的服务个数。
show_status() {
    local as_json="$1" name bad=0 rows='[]' notes=()
    STATUS_BACKEND_HEALTH=''
    [[ "$as_json" == true ]] || say "$(pad 服务 11)$(pad 状态 8)$(pad 端口 7)$(pad 进程号 9)$(pad 起于 10)$(pad 内存 9)版本 / 说明"
    for name in $(enabled_services); do
        service_state "$name"
        [[ "$name" == backend ]] && STATUS_BACKEND_HEALTH="$H_JSON"
        [[ "$S_STATE" == bad ]] && bad=$(( bad + 1 ))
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
    if [[ "$as_json" == true ]]; then
        essential_kind "$STATUS_BACKEND_HEALTH"
        "$JQ" -n --arg name "$NAME" --argjson services "$rows" --argjson essential "$E_JSON" '{name: $name, services: $services, rooms: null, essential: $essential}'
    else
        local line; for line in "${notes[@]+"${notes[@]}"}"; do say "$line"; done
    fi
    return "$bad"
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
            say '          每次都等不到：在 stack.toml 里加一节 [timeouts]，写 essential_sec = 900，让入口多等一会儿。' ;;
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

backend_busy() {
    BUSY_KNOWN=false; BUSY_REASONS=''
    http_get "$BACKEND_URL/api/v1/health" 8 || return 0
    is_json "$HTTP_BODY" || return 0
    local health="$HTTP_BODY"
    if [[ "$(json_get "$health" '.mode')" == setup ]]; then BUSY_KNOWN=true; return 0; fi
    http_get "$BACKEND_URL/api/v1/queue" 15 || return 0
    local queue="$HTTP_BODY"
    http_get "$BACKEND_URL/api/v1/tasks?state=running&limit=20" 15 || return 0
    local tasks="$HTTP_BODY"
    local describe='"库 \(.dbnum)" + ([.intent, .phase] | map(select(. != null and . != "")) | if length > 0 then "（" + join("，") + "）" else "" end)'
    local running queued others pending
    running=$(printf '%s' "$queue" | "$JQ" -r "[(.rows // [])[] | select(.state == \"running\") | $describe] | join(\"、\")" 2>/dev/null)
    queued=$(printf '%s' "$queue" | "$JQ" -r "[(.rows // [])[] | select(.state != \"running\" and .state != \"held\") | $describe] | join(\"、\")" 2>/dev/null)
    others=$("$JQ" -rn --argjson q "$queue" --argjson t "$tasks" '[($q.rows // [])[] | select(.state != "held") | .task_id | select(. != null)] as $ids
        | [($t.tasks // [])[] | select((.task_id // "") as $id | ($ids | index($id)) == null) | ((.kind // "") | if . == "" then "任务" else . end) + (if .dbnum != null then "（库 \(.dbnum)）" else "" end)] | join("、")' 2>/dev/null)
    pending=$(printf '%s' "$health" | "$JQ" -r '[.model_cache.write_behind | (.pending_unique_roots, .in_flight_roots, .retrying_roots) // 0] | add' 2>/dev/null)
    BUSY_KNOWN=true
    [[ -n "$running" ]] && BUSY_REASONS+="队列里正在跑：$running"$'\n'
    [[ -n "$queued" ]] && BUSY_REASONS+="队列里排着、还没跑：$queued"$'\n'
    [[ -n "$others" ]] && BUSY_REASONS+="有任务正在跑：$others"$'\n'
    [[ "${pending:-0}" =~ ^[0-9]+$ ]] && (( pending > 0 )) && BUSY_REASONS+="生成好的模型还有 $pending 个根没写进数据库（写后台没清空）"$'\n'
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
    local host=127.0.0.1
    if [[ "$LOOPBACK_ONLY" != true ]]; then host=$(hostname -I 2>/dev/null | awk '{print $1}'); [[ -n "$host" ]] || host=127.0.0.1; fi
    say ''
    [[ "$FRONTEND_ENABLED" == true ]] && say "  plant3d-web      http://$host:$FRONTEND_PORT/"
    [[ -n "$BACKEND_PLANT_UI" ]] && say "  plant-ui 网页版  http://$host:$BACKEND_PORT/        （后端自带）"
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
    say "stack up —— $NAME（配置 $CONFIG_PATH）"
    say '预检'
    preflight || die 2 "预检有 $PROBLEMS 处没过，这一次什么都没有起"
    local names; names=($(enabled_services)); local total=${#names[@]} index=0 name title essential_done=0
    for name in "${names[@]}"; do
        # 后端起好之后、起下一个服务之前：等必备数据（SYST 等）入库出结论。没有全部入库不算起好，但不拦后面的服务。
        if (( essential_done == 0 )) && [[ "$name" != database && "$name" != backend ]]; then wait_essential; show_essential; essential_done=1; fi
        index=$(( index + 1 )); title=$(service_title "$name")
        say "[$index/$total] $title（端口 $(service_port "$name")）"
        if state_has "$name" && record_is_ours "$name"; then say "  已经在跑（进程 $(state_get "$name" pid)），不动它"; continue; fi
        state_has "$name" && state_forget "$name"
        case "$name" in
            database) prepare_backend_files; mkdir -p "$DB_DATA_DIR" ;;
            backend) prepare_backend_files ;;
            frontend) prepare_nginx_files ;;
        esac
        start_service "$name"
        wait_ready "$name"
    done
    # 后端后面没有别的服务（没配前端）时，在这里等必备数据。
    if (( essential_done == 0 )); then wait_essential; show_essential; fi
    local e_kind="$E_KIND" e_text="$E_TEXT"
    say '没有点名要初始化的库：不初始化、不生成模型。要初始化某个库，在界面里做。'
    say ''
    show_status false || true
    show_urls
    E_KIND="$e_kind"
    if ! essential_ok; then
        say "必备数据（SYST 等）没有全部入库：$e_text（是哪个库、原因和下一步见上面「必备数据」那一段）。服务都照常开着。"
        say '（因为必备数据没有全部入库，这次的退出码是 4。）'
        die 4 "必备数据没有全部入库：$e_text"
    fi
    say '全部起好。看状态：stack status；检查：stack smoke；停：stack down。'
}

# 停一个记录在案、核对过的服务。
stop_service() {
    local name="$1" title pid ticks how='' graceful=0 waited=0
    title=$(service_title "$name"); pid=$(state_get "$name" pid); ticks=$(state_get "$name" startTicks)
    local brief; brief="进程 $pid（$(proc_name "$pid")，起于 $(state_get "$name" startedAt)，端口 $(service_port "$name")，程序 $(state_get "$name" exe)）"
    case "$name" in
        database) how='Ctrl+C'; kill -INT "$pid" 2>/dev/null && graceful=1 ;;
        frontend)
            how='nginx -s quit'
            # nginx 按它自己记的进程号（运行目录里的 logs/nginx.pid）找主进程：那里记的必须就是本套记着的这一个。
            if [[ "$(cat "$FRONTEND_WORK/logs/nginx.pid" 2>/dev/null)" == "$pid" ]]; then
                ( cd "$FRONTEND_WORK" && timeout 15 "$(state_get "$name" exe)" -p "$FRONTEND_WORK/" -c conf/nginx.conf -s quit >/dev/null 2>&1 ) && graceful=1
            fi ;;
    esac
    if (( graceful == 1 )); then
        while (( waited < T_STOP * 5 )); do { proc_alive "$pid" && same_start "$ticks" "$pid"; } || break; sleep 0.2; waited=$(( waited + 1 )); done
        if ! proc_alive "$pid" || ! same_start "$ticks" "$pid"; then say "  已停 $title：$brief —— 它自己退出的：$how，$(( waited / 5 )) 秒"; state_forget "$name"; return 0; fi
    fi
    # 动手之前再核对一次：这个进程号上还是不是原来那个进程。
    if proc_alive "$pid" && same_start "$ticks" "$pid"; then
        kill -TERM "$pid" 2>/dev/null; waited=0
        while (( waited < 25 )) && proc_alive "$pid" && same_start "$ticks" "$pid"; do sleep 0.2; waited=$(( waited + 1 )); done
        if proc_alive "$pid" && same_start "$ticks" "$pid"; then kill -KILL "$pid" 2>/dev/null; sleep 0.5; fi
    fi
    if proc_alive "$pid" && same_start "$ticks" "$pid"; then say "  ✗ 没能停掉 $title：$brief"; return 1; fi
    local why='这个程序没有自己退出的入口'; [[ -n "$how" ]] && why="请它自己退出（$how）没有等到"
    say "  已停 $title：$brief —— 直接结束的：$why"
    state_forget "$name"
}

cmd_down() {
    local only_tell="$1" force="$2" name title stopped=0 failed=0
    if [[ "$only_tell" == true ]]; then say "stack down -WhatIf —— 只说不做（$NAME）"; else say "stack down —— $NAME"; fi
    # 后端在忙、或问不到它忙不忙：什么都不停，要 -Force。
    if [[ "$only_tell" != true && "$force" != true ]] && state_has backend && record_is_ours backend; then
        backend_busy
        if [[ "$BUSY_KNOWN" != true ]]; then
            say '✗ 问不到后端此刻忙不忙（它没有应答），这一次什么都没有停。'
            say '为什么不停：后端没有「自己退出」的入口，停它只能直接结束进程；它如果正在初始化或写模型，会停在半截。'
            say '下一步：过一会儿再试；确实要现在停：stack down -Force'
            exit 6
        fi
        if [[ -n "$BUSY_REASONS" ]]; then
            say '✗ 后端正在忙，这一次什么都没有停。它手上的活：'
            local reason; while IFS= read -r reason; do [[ -n "$reason" ]] && say "· $reason"; done <<<"$BUSY_REASONS"
            say '为什么不停：后端没有「自己退出」的入口，停它只能直接结束进程。'
            say '下一步：等它做完再停；确实要现在停：stack down -Force'
            exit 6
        fi
    fi
    local reversed=() i
    for name in $(enabled_services); do reversed=("$name" "${reversed[@]+"${reversed[@]}"}"); done
    for name in "${reversed[@]}"; do
        title=$(service_title "$name")
        if ! state_has "$name"; then say "  $title：本套没有起它的记录，不用停"; continue; fi
        if ! record_is_ours "$name"; then say "  $title：$RECORD_WHY。不动它，只把记录清掉"; [[ "$only_tell" == true ]] || state_forget "$name"; continue; fi
        local pid held; pid=$(state_get "$name" pid)
        if held=$(protected_port_of "$pid"); then say "  $title：进程 $pid 占着受保护的端口 $held，不动它"; continue; fi
        if [[ "$only_tell" == true ]]; then
            local how='直接结束（这个程序没有自己退出的入口）'
            [[ "$name" == database ]] && how="先发 Ctrl+C 请它自己退出，最多等 $T_STOP 秒"
            [[ "$name" == frontend ]] && how="先用 nginx -s quit 请它自己退出，最多等 $T_STOP 秒"
            say "  会停 $title：进程 $pid（$(proc_name "$pid")，起于 $(state_get "$name" startedAt)，端口 $(service_port "$name")，程序 $(state_get "$name" exe)） —— $how"
            continue
        fi
        if stop_service "$name"; then stopped=$(( stopped + 1 )); else failed=$(( failed + 1 )); fi
    done
    [[ "$only_tell" == true ]] && return 0
    say "停了 $stopped 个。"
    (( failed == 0 )) || die 1 "有 $failed 个服务没能停掉"
}

cmd_status() {
    local as_json="$1"
    [[ "$as_json" == true ]] || say "stack status —— $NAME（$(date '+%H:%M:%S')；可用内存 $(mem_available_gb) GB）"
    show_status "$as_json"; local bad=$?
    if [[ "$as_json" != true ]]; then essential_kind "$STATUS_BACKEND_HEALTH"; show_essential_status_line; fi
    (( bad == 0 )) || return 5
}

# 冒烟：第 0 层看各服务在不在、通没通过检查；第 1 层问后端两个只读接口。不初始化、不生成模型。
cmd_smoke() {
    local level="$1" name total=0 failed=0 skipped=0
    say "stack smoke —— $NAME（做到第 $level 层）"
    result() { local mark="$1"; total=$(( total + 1 )); [[ "$mark" == ✗ ]] && failed=$(( failed + 1 )); [[ "$mark" == – ]] && skipped=$(( skipped + 1 )); say "  第 $2 层  $mark $(pad "$3" 34)$4"; }
    for name in $(enabled_services); do
        service_state "$name"
        if [[ "$S_STATE" == ok ]]; then result ✓ 0 "$(service_title "$name")在跑并通过检查" "$S_VERSION${S_DETAIL:+；$S_DETAIL}"
        else result ✗ 0 "$(service_title "$name")在跑并通过检查" "${S_REASON:-没在跑}"; fi
    done
    if http_get "$BACKEND_URL/api/v1/health" 8 && is_json "$HTTP_BODY"; then
        local health="$HTTP_BODY" status; status=$(json_get "$health" '.status')
        if [[ "$status" == ok ]]; then result ✓ 0 '后端自报健康' 'status=ok'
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
    if (( level >= 1 )); then
        if http_get "$BACKEND_URL/api/v1/dbnums" 60 && is_json "$HTTP_BODY"; then
            result ✓ 1 '后端的库列表读得出来' "$(json_get "$HTTP_BODY" '(.dbnums // []) | length') 个库"
        else result ✗ 1 '后端的库列表读得出来' "GET /api/v1/dbnums → ${HTTP_ERROR:-应答不是 JSON}"; fi
        if http_get "$BACKEND_URL/api/review/health" 8; then result ✓ 1 '校审接口有应答' "$(limit_text "${HTTP_BODY//[$'\r\n']/}" 80)"
        else result ✗ 1 '校审接口有应答' "GET /api/review/health → $HTTP_ERROR"; fi
    fi
    say ''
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
    service_enabled "$name" || die 2 "配置里没有启用${title}（[frontend] enabled = false），没有可起的"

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
            frontend) check_frontend_inputs ;;
        esac
        check_port_of "$name"
    fi
    (( PROBLEMS == 0 )) || die 2 "没有起 $title：$FIRST_PROBLEM"

    case "$name" in
        database) prepare_backend_files; mkdir -p "$DB_DATA_DIR" ;;
        backend)
            if [[ "$DB_MANAGED" == true ]]; then
                service_state database
                [[ "$S_STATE" == ok ]] || die 4 '数据库没在正常运行，起不了后端。先起数据库：stack start database'
            else
                service_health database || die 4 "数据库（$DB_HOST:$DB_PORT）连不上，起不了后端：$H_REASON"
            fi
            prepare_backend_files ;;
        frontend) prepare_nginx_files ;;
    esac
    start_service "$name"
    wait_ready_one "$name"
}

# $2 = true：后端在忙、或问不到它忙不忙，也照停。
cmd_stop_one() {
    local name="$1" force="$2" title; title=$(service_title "$name")
    say "停止单个服务：$title"
    if [[ "$name" == database && "$DB_MANAGED" != true ]]; then say "  数据库不归本套起（$DB_HOST:$DB_PORT），也不由本套停"; return 0; fi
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
    stop_service "$name" || die 4 "$title 没有停下来"
}

cmd_help() {
    cat <<HELP
stack.sh $STACK_VERSION —— 读一份配置，把数据库、后端、前端按顺序起起来，起一个查一个（Linux 版）

用法
  ./stack.sh <命令> [-Config <配置文件>]
      不给 -Config 时用当前目录下的 stack.toml。参数也可以写成 --config、--force、--json、--dry-run。

命令
  doctor              只检查，不起任何服务：配置、程序和版本、端口、内存和磁盘
  up                  按数据库、后端、前端的顺序起；已经在跑的不动
  down [-Force]       反序停。后端在忙、或问不到它忙不忙时什么都不停，加 -Force 才停
  down -WhatIf        只说会停哪些，不动手
  start <服务>        只起一个：database、backend 或 frontend。起后端之前数据库要已经在跑
  stop <服务>         只停一个。停后端时它在忙、或问不到它忙不忙就不停，加 -Force 才停
  restart <服务>      停了再起。停的那一步等于 stop -Force：后端在忙也照停
  status [-Json]      各服务此刻的状态；-Json 打一份 JSON（面板代理用）
  smoke [-Level 0|1]  冒烟检查，缺省做到第 1 层；不初始化、不生成模型
  help                这段说明

退出码
  0 成功；2 配置或预检有问题；3 另一个 stack 命令在跑；4 服务没起好、没停下来，或必备数据没有全部入库；5 状态或冒烟有不正常的；6 后端在忙，什么都没停

这一版没有的（Windows 的 stack.ps1 有）
  init、rooms-rebuild、watch、prepare、rs-server、开发档前端。初始化库请在 plant3d-web 的界面里做。
HELP
}

# ─────────────────────────── 主流程 ───────────────────────────

main() {
    local command='help' target='' config='' force=false as_json=false only_tell=false level=1 extra=()
    if (( $# > 0 )) && [[ "$1" != -* ]]; then command="${1,,}"; shift; fi
    while (( $# > 0 )); do
        case "${1,,}" in
            -config|--config) [[ $# -ge 2 ]] || die 2 '-Config 后面要跟配置文件的路径'; config="$2"; shift ;;
            -force|--force) force=true ;;
            -json|--json) as_json=true ;;
            -whatif|-dryrun|--dry-run|--what-if) only_tell=true ;;
            -noinit|--no-init) ;;
            -level|--level) [[ $# -ge 2 ]] || die 2 '-Level 后面要跟一个数'; level="$2"; shift ;;
            -h|--help|-\?|/\?) command=help ;;
            # start / stop / restart 后面跟一个服务名
            *) if [[ "$command" =~ ^(start|stop|restart)$ && -z "$target" && "$1" != -* ]]; then target="${1,,}"; else extra+=("$1"); fi ;;
        esac
        shift
    done
    local commands='up、down、start、stop、restart、status、doctor、smoke、help'
    case "$command" in
        help) cmd_help; exit 0 ;;
        up|down|status|doctor|smoke) ;;
        start|stop|restart)
            case "$target" in
                database|backend|frontend) ;;
                rs_server|rs-server) printf '%s\n' 'Linux 版入口的第一版还没有接 rs-server。' >&2; exit 2 ;;
                '') printf '%s\n' "「$command」后面要跟一个服务名：database、backend 或 frontend。例如：stack.sh $command backend" >&2; exit 2 ;;
                *) printf '%s\n' "不认识的服务名「$target」。认识的有 database、backend、frontend。" >&2; exit 2 ;;
            esac ;;
        init|rooms-rebuild|watch|prepare|config) printf '%s\n' "Linux 版入口的第一版还没有「$command」这个命令。可用的命令：$commands。" >&2; exit 2 ;;
        *) printf '%s\n' "不认识的命令「$command」。可用的命令：$commands。" >&2; exit 2 ;;
    esac
    if (( ${#extra[@]} > 0 )); then printf '%s\n' "不认识的参数：${extra[*]}。认识的有 -Config、-Force、-Json、-WhatIf（-DryRun）、-Level。用法见 stack.sh help。" >&2; exit 2; fi

    [[ -n "$config" ]] || config="$PWD/stack.toml"
    # 安装包里带的是 stack.default.toml；stack.toml 是用户自己的那一份，包里没有。第一次运行时照缺省配置拷一份出来，然后停下。
    if [[ ! -f "$config" && "$(basename "$config")" == stack.toml && -f "$(dirname "$config")/stack.default.toml" ]]; then
        if [[ "$command" == up || "$command" == doctor ]]; then
            cp -- "$(dirname "$config")/stack.default.toml" "$config"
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

    # 会起停进程的命令：同一个运行目录上同一时刻只许一个。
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
        up) cmd_up ;;
        down) cmd_down "$only_tell" "$force" ;;
        start) cmd_start_one "$target" ;;
        stop) cmd_stop_one "$target" "$force" ;;
        restart) cmd_stop_one "$target" true; cmd_start_one "$target" ;;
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
