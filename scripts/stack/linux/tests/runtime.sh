# 由 run.sh 加载。只使用临时目录里的配置和文件，不接真实服务。
for args in 'down --wait-seconds' 'down --wait-seconds 0' 'down --wait-seconds -1' \
    'down --wait-seconds 0.5' 'down --wait-seconds 999999999999' 'down --wait-seconds 1 -Force' \
    'down --wait-seconds 1 --wait-seconds 2' 'up --wait-seconds 1'; do
    run_stack $args -Config "$WORK/base.toml"
    check "等待参数无效 $args" 2 "$CODE"
    contains "提示等待参数 $args" '--wait-seconds' "$OUT"
done

# 只在子 shell 内替换进程、端口和 HTTP 边界。入口真实解析参数、计算时限和读取响应。
runtime_down() (
    local scenario="$1" reads=0
    shift
    enabled_services() { printf 'database\nbackend\n'; }
    state_has() { return 0; }
    record_is_ours() { return 0; }
    state_get() { case "$2" in pid) echo 42 ;; port) service_port "$1" ;; esac; }
    port_owners() { if [[ "$scenario" == foreign ]]; then echo 999; else echo 42; fi; }
    proc_exe() { echo "$BACKEND_EXE"; }
    service_exe() { echo "$BACKEND_EXE"; }
    protected_port_of() { return 1; }
    stop_service() { echo "SIGNAL-$1"; [[ "$scenario" != stuck ]]; }
    http_get() {
        HTTP_STATUS=200; HTTP_ERROR=''
        case "$1" in
            */health)
                reads=$((reads + 1))
                HTTP_BODY='{"status":"ok","model_cache":{"write_behind":{"pending_unique_roots":0,"in_flight_roots":0,"retrying_roots":0}}}'
                if [[ "$scenario" == writing ]]; then HTTP_BODY=${HTTP_BODY/in_flight_roots\":0/in_flight_roots\":2}; fi
                if [[ "$scenario" == unknown ]]; then HTTP_BODY='{}'; fi
                if [[ "$scenario" == setup ]]; then HTTP_BODY='{"mode":"setup"}'; fi
                if [[ "$scenario" == timed ]]; then
                    echo "timeout=$2"
                    sleep "$2"
                    HTTP_STATUS=0; HTTP_ERROR='请求超时'; HTTP_BODY='secret-field'; return 1
                fi ;;
            */queue)
                HTTP_BODY='{"rows":[]}'
                if [[ "$scenario" == busy || ( "$scenario" == drains && "$reads" == 1 ) ]]; then
                    HTTP_BODY='{"rows":[{"dbnum":7997,"state":"running","phase":"design","intent":"secret-field"},{"dbnum":8000,"state":"queued","phase":"design"}]}'
                elif [[ "$scenario" == malformed ]]; then HTTP_BODY='{"rows":null}'; fi ;;
            */tasks*) HTTP_BODY='{"tasks":[]}'
                [[ "$scenario" != jobs ]] || HTTP_BODY='{"tasks":[{"dbnum":8000,"kind":"secret-field"}]}' ;;
        esac
        return 0
    }
    main down -Config "$WORK/base.toml" "$@"
)
for scenario in busy writing unknown malformed jobs setup; do
    OUT=$(runtime_down "$scenario" 2>&1); CODE=$?
    check "$scenario 忙或无法判断" 6 "$CODE"
    check "$scenario 未发信号和未泄漏" yes "$([[ "$OUT" != *SIGNAL-* && "$OUT" != *secret-field* ]] && echo yes)"
    case "$scenario" in
        busy) contains '库号和阶段' '正在运行：库 7997（design）' "$OUT"; contains '排队库' '排队：库 8000' "$OUT" ;;
        writing) contains '后台写入' '写入中 2' "$OUT" ;;
        unknown) contains '写入状态缺失' 'write_behind' "$OUT" ;;
        malformed) contains '队列格式错误' 'queue.rows' "$OUT" ;;
        jobs) contains '非队列任务' '运行中任务（库 8000）' "$OUT" ;;
    esac
done
mkdir -p "$WORK/run"
printf '%s\n' '{"config":"other-site","services":{}}' >"$WORK/run/state.json"
OUT=$(runtime_down idle 2>&1); CODE=$?
check '状态文件属于其他站点时拒绝停机' 4 "$CODE"
check '保留其他站点记录且不发信号' yes "$([[ "$OUT" != *SIGNAL-* && -f "$WORK/run/state.json" ]] && echo yes)"
rm -f "$WORK/run/state.json"
OUT=$(runtime_down foreign 2>&1); CODE=$?
check '其他进程占用端口' 4 "$CODE"
check '外部进程未收到信号' yes "$([[ "$OUT" != *SIGNAL-* ]] && echo yes)"
OUT=$(runtime_down stuck 2>&1); CODE=$?
check '子进程未安全退出' 4 "$CODE"
check '前置服务没停不动数据库' yes "$([[ "$OUT" != *SIGNAL-database* ]] && echo yes)"
OUT=$(runtime_down drains --wait-seconds 4 2>&1); CODE=$?
check '等待到空闲后正常停机' 0 "$CODE"
contains '后端先停，数据库后停' $'SIGNAL-backend\nSIGNAL-database' "$OUT"
monotonic_cs; test_start=$NOW_CS
OUT=$(runtime_down timed --wait-seconds 1 2>&1); CODE=$?
monotonic_cs
check '健康请求超时' 6 "$CODE"
check '单个请求受整次时限约束' 1 "$(( (NOW_CS - test_start) < 180 && (NOW_CS - test_start) >= 90 ))"
contains '超时阶段' 'health 请求超时' "$OUT"
check '超时未停服务且无私有字段' yes "$([[ "$OUT" != *SIGNAL-* && "$OUT" != *secret-field* ]] && echo yes)"

# 真实账户文件系统探针，root 走 setpriv。只在本轮创建的目录上切换访问位。
fixture="$WORK/permissions"
mkdir -p "$fixture/www/assets" "$fixture/run/gui" "$fixture/data/surreal" "$fixture/bin/nginx/conf"
printf '%s\n' '<div id="app"></div><script src="/assets/a.js"></script>' >"$fixture/www/index.html"
touch "$fixture/www/assets/a.js" "$fixture/run/gui/agent.token" "$fixture/bin/nginx/conf/mime.types"
sed 's|/nonexistent/e3d|e3d|' "$WORK/base.toml" >"$fixture/stack.toml"
printf '%s\n' '#!/bin/sh' 'echo "configure arguments: --user=www-data --group=www-data" >&2' >"$fixture/bin/nginx/nginx"
chmod 755 "$fixture/bin/nginx/nginx" "$fixture" "$fixture/www" "$fixture/www/assets"
chmod 644 "$fixture/www/index.html" "$fixture/www/assets/a.js"
chmod 600 "$fixture/stack.toml" "$fixture/run/gui/agent.token"
chmod 700 "$fixture/data/surreal"
check_access() (
    load_config "$fixture/stack.toml"
    PROBLEMS=0
    check_frontend_inputs
    (( PROBLEMS == 0 ))
)
if (( EUID == 0 )); then
    OUT=$(check_access 2>&1); CODE=$?
    check '私有父目录禁止降权访问' 1 "$CODE"
    contains '指出不可遍历的父目录' '不能遍历' "$OUT"
    # 远程隔离目录也可能是 0700。只在祖先允许遍历时验证正例。
    chmod 711 "$WORK"
    if setpriv --reuid=www-data --regid=www-data --init-groups -- test -x "$WORK"; then
        OUT=$(check_access 2>&1); CODE=$?
        check '降权账户仅读静态文件' 0 "$CODE"
        chmod 600 "$fixture/www/assets/a.js"
        OUT=$(check_access 2>&1); CODE=$?
        check '脚本不可读' 1 "$CODE"; contains '脚本路径' '/assets/a.js' "$OUT"
        chmod 644 "$fixture/www/assets/a.js" "$fixture/run/gui/agent.token"
        OUT=$(check_access 2>&1); CODE=$?
        check '令牌可读时阻断启动' 1 "$CODE"; contains '令牌路径' 'run/gui/agent.token' "$OUT"
        chmod 600 "$fixture/run/gui/agent.token"
        chmod 755 "$fixture/data/surreal"
        OUT=$(check_access 2>&1); CODE=$?
        check '数据库对工作账户开放时阻断启动' 1 "$CODE"; contains '数据库路径' '/data/surreal' "$OUT"
        chmod 700 "$fixture/data/surreal"
        chmod 644 "$fixture/stack.toml"
        OUT=$(check_access 2>&1); CODE=$?
        check '配置对工作账户开放时阻断启动' 1 "$CODE"; contains '配置路径' '/stack.toml' "$OUT"
        chmod 600 "$fixture/stack.toml"
    else
        echo '未测降权读取正例，TMPDIR 的祖先目录不允许 www-data 遍历'
    fi
    chmod 700 "$WORK"
else
    OUT=$(check_access 2>&1); CODE=$?
    check '普通账户读取静态资源' 0 "$CODE"
    chmod 000 "$fixture/www/assets/a.js"
    OUT=$(check_access 2>&1); CODE=$?
    check '普通账户静态脚本不可读' 1 "$CODE"; contains '普通账户脚本路径' '/assets/a.js' "$OUT"
    chmod 644 "$fixture/www/assets/a.js"
fi

health='{"status":"ok","project":"P","build_id":"sample","sul_db":{"connected":true},"http":{"bind_addr":"local:8022"},"blocking_conditions":[],"degraded_sections":[],"essential_data":{"verdict":"ready","total":6,"reached":6},"mdb_closure":{"status":"ok","unresolved":[]}}'
degraded=$("$JQ" -c '.status="degraded"|.degraded_sections=["mdb_closure","room"]|.mdb_closure={status:"degraded",unresolved:[{dbnums:[8001,8002]}]}' <<<"$health")
models='{"dbnums":[{"dbnum":7997,"db_type":"DESI","initialized":true,"model_verdict":"not_judged"},{"dbnum":8000,"db_type":"DESI","initialized":false,"model_verdict":"in_sync"}]}'
runtime_diagnostics() (
    load_config "$WORK/base.toml"
    local sample="$1"
    enabled_services() { echo backend; }
    state_has() { return 1; }
    adopt_service() { ADOPTED_PID=$$; return 0; }
    port_owners() { echo "$$"; }
    http_get() {
        HTTP_STATUS=200; HTTP_ERROR=''
        case "$1" in
            */dbnums) HTTP_BODY="$models" ;;
            */health) HTTP_BODY="$sample" ;;
        esac
        return 0
    }
    if [[ "$2" == json ]]; then cmd_status true; else cmd_smoke 1; fi
)
OUT=$(runtime_diagnostics "$degraded" json); CODE=$?
check '服务在线、缺库、尚未判定和未初始化' 'ok|degraded|8001,8002|incomplete|not_judged|uninitialized' "$("$JQ" -r '.diagnostics | [.services,.project,(.missing_dbnums | map(tostring)|join(",")),.model_sync,.design_libraries[].state] | join("|")' <<<"$OUT")"
OUT=$(runtime_diagnostics "$degraded" smoke 2>&1); CODE=$?
check '缺库保持严格失败' 5 "$CODE"; contains '缺库及影响' '缺失库号 8001、8002' "$OUT"
OUT=$(runtime_diagnostics "$health" smoke 2>&1); CODE=$?
check '可选 mode 缺失正常' 0 "$CODE"
OUT=$( ( models='{}'; runtime_diagnostics "$health" smoke ) 2>&1 ); CODE=$?
check '库列表字段缺失拒绝通过' 5 "$CODE"
printf '%s\n' '{"components":[{"id":"backend","build_id":"other-build"}]}' >"$WORK/release.json"
OUT=$(runtime_diagnostics "$health" smoke 2>&1); CODE=$?
check '后端版本与清单不一致拒绝通过' 5 "$CODE"
contains '明确指出构建号错配' 'build_id 与 release.json 不符' "$OUT"
rm -f "$WORK/release.json"
for filter in '.sul_db.connected=false' '.mode="setup"' '.blocking_conditions=["essential_data"]' '.project="Other"' '.storage_version={stored:1,caught_up:false}' 'del(.build_id)'; do
    OUT=$(runtime_diagnostics "$("$JQ" -c "$filter" <<<"$health")" smoke 2>&1); CODE=$?
    check "严格检查 $filter" 5 "$CODE"
    contains "诊断失败 $filter" '服务 failed' "$OUT"
done

runtime_authorization() (
    load_config "$WORK/base.toml"
    local scenario="$1"
    service_health() { H_JSON="$health"; H_OK=1; }
    wait_room_init_ready() { R_EXPLICIT_BLOCKED=false; R_STATUS=ready; R_QUEUE_PAUSED=false; }
    http_get() {
        HTTP_STATUS=200; HTTP_ERROR=''
        case "$1" in
            */dbnums) HTTP_BODY='{"dbnums":[{"dbnum":7997,"db_type":"DESI","initialized":true,"model_verdict":"in_sync"},{"dbnum":8000,"db_type":"DESI","initialized":true,"model_verdict":"not_judged"}]}' ;;
            */tasks/t-auth)
                if [[ "$scenario" == task ]]; then HTTP_BODY='{"state":"failed","progress":100,"error":"site_access.login secret-field"}'
                else HTTP_STATUS=401; HTTP_BODY='secret-field'; return 1; fi ;;
            *) echo 'unexpected-poll'; exit 1 ;;
        esac
    }
    http_post() {
        echo "WRITE $2"
        if [[ "$scenario" == request ]]; then HTTP_STATUS=401; HTTP_BODY='secret-field'; return 1; fi
        if [[ "$scenario" == envelope ]]; then HTTP_STATUS=200; HTTP_BODY='{"error":{"code":"site_access.login","message":"secret-field"}}'; return 0; fi
        HTTP_STATUS=200; HTTP_BODY='{"enqueued":[{"dbnum":8000,"task_id":"t-auth"}]}'
    }
    cmd_init false 7997 8000
)
for scenario in request task polling envelope; do
    OUT=$(runtime_authorization "$scenario" 2>&1); CODE=$?
    check "授权失败保留已有模型 $scenario" 7 "$CODE"
    contains '普华登录指引' '重新登录普华' "$OUT"
    contains '仅重试未完成库' '监控面板配对后重试库 8000' "$OUT"
    check '无自动重放且不重写已同步库' 'WRITE {"project":"P","dbnums":[8000]}' "$(grep '^WRITE ' <<<"$OUT")"
    check '不泄漏授权响应且立即退出等待' yes "$([[ "$OUT" != *secret-field* && "$OUT" != *unexpected-poll* ]] && echo yes)"
done


# Prove the real service launcher keeps credentials out of argv and unrelated processes.
launch_secret_probe() (
    export PLANT_SITE_TICKET_SECRET PLANT_FORWARD_PROXY_SECRET
    PLANT_SITE_TICKET_SECRET=$(od -An -N 24 -tx1 /dev/urandom | tr -d ' \n')
    PLANT_FORWARD_PROXY_SECRET=$(od -An -N 24 -tx1 /dev/urandom | tr -d ' \n')
    source "$STACK" __lib
    [[ -z "${PLANT_SITE_TICKET_SECRET-}${PLANT_FORWARD_PROXY_SECRET-}" ]] || exit 1
    local dir="$WORK/launch-$1" tag="$1"
    RUN_DIR=$dir TMP_DIR=$dir PRIVATE_TEMP=false AUTO_MEM_NOTE=''
    MEM_LAUNCH=()
    mem_limit_launcher() { :; }
    service_spec() {
        SPEC_EXE=$(readlink -f "$(command -v sleep)")
        SPEC_ARGS=(6)
        SPEC_ENV=("PATH=$PATH")
        SPEC_CWD=$dir
        SPEC_LOG="$dir/child.log"
    }
    state_record() { child=$2; }
    child=''
    trap 'if [[ "$child" =~ ^[0-9]+$ && "$(proc_exe "$child" 2>/dev/null)" == "$SPEC_EXE" && "$(readlink "/proc/$child/cwd")" == "$dir" ]]; then kill -TERM "$child" 2>/dev/null || :; fi' EXIT
    start_service "$tag" >/dev/null || exit 1
    [[ "$child" =~ ^[0-9]+$ && -r "/proc/$child/environ" ]] || exit 1
    local arg sign=no proof=no
    while IFS= read -r -d '' arg; do
        [[ "$arg" != *"$site_forward_key"* && "$arg" != *"$site_signing_key"* ]] || exit 1
    done <"/proc/$child/cmdline"
    while IFS= read -r -d '' arg; do
        case "$arg" in
            PLANT_SITE_TICKET_SECRET=*) [[ "$arg" == "PLANT_SITE_TICKET_SECRET=$site_signing_key" ]] || exit 1; sign=yes ;;
            PLANT_FORWARD_PROXY_SECRET=*) [[ "$arg" == "PLANT_FORWARD_PROXY_SECRET=$site_forward_key" ]] || exit 1; proof=yes ;;
        esac
    done <"/proc/$child/environ"
    printf '%s/%s' "$sign" "$proof"
)
check '签发和代理密钥只给数据服务' 'yes/yes' "$(launch_secret_probe rs_server)"
check '模型服务只接收验票密钥' 'yes/no' "$(launch_secret_probe backend)"
check '静态站点不接收身份密钥' 'no/no' "$(launch_secret_probe frontend)"
check '数据库不接收身份密钥' 'no/no' "$(launch_secret_probe database)"

# 真实执行 stop_service 的等待逻辑。信号边界由测试接管，禁止作用于宿主机进程。
runtime_stop() (
    local scenario="$1"
    load_config "$WORK/base.toml"
    state_get() { case "$2" in pid) echo 42 ;; startTicks) echo 100 ;; esac; }
    proc_exe() { echo "$BACKEND_EXE"; }
    proc_start_ticks() { echo 100; }
    record_is_ours() { return 0; }
    protected_port_of() { return 1; }
    proc_alive() { [[ "$scenario" == hung ]]; }
    same_start() { return 0; }
    state_forget() { echo FORGOT; }
    kill() { echo "SIGNAL=$1"; }
    port_owners() {
        case "$scenario" in
            residue) echo 987 ;;
            draining) if [[ ! -f "$WORK/draining" ]]; then touch "$WORK/draining"; echo 0; fi ;;
            stuck_owner) echo 42 ;;
        esac
    }
    monotonic_cs; DOWN_START=$NOW_CS; DOWN_END=$((NOW_CS + 30))
    stop_service backend false
)
OUT=$(runtime_stop hung 2>&1); CODE=$?
check '退出超时返回非零' 1 "$CODE"
contains '有序停止只发 TERM' 'SIGNAL=-TERM' "$OUT"
check '超时无强停，状态保留' yes "$([[ "$OUT" != *KILL* && "$OUT" != *FORGOT* ]] && echo yes)"
OUT=$(runtime_stop residue 2>&1); CODE=$?
check '退出后仍有监听时失败' 1 "$CODE"
contains '明确端口残留' '端口 8022 仍在监听' "$OUT"
OUT=$(runtime_stop draining 2>&1); CODE=$?
check '原进程退出后短暂残留的监听能正常释放' 0 "$CODE"
OUT=$(runtime_stop stuck_owner 2>&1); CODE=$?
check '原监听一直未消失也受停机期限约束' 1 "$CODE"
OUT=$(runtime_stop normal 2>&1); CODE=$?
check '服务退出且端口释放' 0 "$CODE"
contains '服务退出后清理记录' 'FORGOT' "$OUT"
