#!/usr/bin/env bash
# 出 Linux（x86_64）的离线安装包。
#
# 做法是从 Windows 包派生：和平台无关的部分（config、resource、schema、web、www）照 Windows 包原样拷，
# 并且逐个文件对着那个包的清单（release.json）核对校验值——所以前端、plant-ui、后端配置模板（账号口令已清空）
# 和那个 Windows 包完全相同，不用再做一遍。程序换成 Linux 的：数据库、后端、nginx、jq，面板代理有就带上。
# 入口换成本目录下的 stack.sh 和 stack.default.toml。
#
# 只做「核对 + 拷贝 + 清单 + 压缩」：不编译、不起服务、不改来源目录。
# 要在 x86_64 的 Linux 上跑（它会运行各个程序来核对版本）。依赖：bash、coreutils、findutils、grep、sed、tar、gzip。
#
# 用法见 pack-release.sh --help。

set -euo pipefail
export LC_ALL=C.UTF-8

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PORTABLE=(config resource schema web www)

say() { printf '%s\n' "$*"; }
die() { printf '✗ %s\n' "$*" >&2; exit 2; }

usage() {
    cat <<'USAGE'
pack-release.sh —— 出 Linux（x86_64）的离线安装包

用法
  pack-release.sh --from <Windows 包解开的目录> --surreal <文件> --backend <文件> \
                  --nginx <文件> --mime <文件> --jq <文件> [--agent <文件>] [--rs-server <文件> --variant HD|HH] \
                  [--backend-commit <提交号> [--backend-branch <分支名>]] --out <输出目录>

参数
  --from <目录>      Windows 离线包解开的目录：里面要有 release.json 和 config、resource、schema、web、www
  --surreal <文件>   Linux 版数据库程序（自家分支的 surreal）；版本要和 Windows 包里的相同
  --backend <文件>   Linux 版后端程序 aios-database；版本要相同，提交默认核对 Windows 包里的那一个
  --backend-commit <提交号>
                     （可选）Linux 版后端从并入发布线后的新提交编译时，指定期望的提交号前缀（7–40 位十六进制）；
                     版本号仍须与 Windows 包相同，清单如实记录该提交号
  --backend-branch <分支名>
                     （可选）配 --backend-commit 使用，写进清单的后端分支名（缺省沿用 Windows 包的记录）
  --nginx <文件>     nginx 程序
  --mime <文件>      nginx 的 mime.types
  --jq <文件>        jq 的静态程序（入口读写 JSON 用；本脚本也用它）
  --rs-server <文件> （可选）rs-server 的 Linux 版程序；给定时一并从 --from 带入并核对 rs-server/ 资源与网页包
  --variant HD|HH    校验 Windows 清单和 Linux rs-server 的版本、完整提交和项目类型。带类型的来源包自动启用校验。
  --agent <文件>     （可选）面板代理 deploy-dash-agent 的 Linux 版
  --out <目录>       输出目录：里面会多出 <包名>/、<包名>.tar.gz、<包名>.tar.gz.sha256、<包名>.release.json
  --allow-backend-mismatch
                     后端的版本或提交和期望值不一样时照样出包。出来的包名带 TEST，清单里 channel 是 test。
                     只用来试打包流程，不能当正式包发。

退出码：0 出好了；2 有东西不对，没有出包。
USAGE
}

# 按字节读取 build.rs 写入的标记，必须以 NUL 结尾。
binary_marker() {
    LC_ALL=C grep -aoP "$2=\K$3(?=\x00)" -- "$1" | sort -u || true
}

check_backend_variant() {
    local detected
    detected=$(binary_marker "$1" aios-project-variant '[a-z]+')
    [[ "$detected" == "$VARIANT" ]] || die "Linux 后端项目类型应为 $VARIANT，实际为 ${detected:-缺少标记}"
}

read_rs_identity() {
    local exe=$1 win_variant=$2 win_branch=$3 win_commit=$4 win_version=$5 component_variant=$6
    RS_VERSION=$(binary_marker "$exe" rs-server-version '[0-9]+\.[0-9]+\.[0-9]+')
    RS_COMMIT=$(binary_marker "$exe" rs-server-commit '[0-9a-f]{7,40}(-dirty)?')
    RS_BRANCH=''
    if [[ -z "$VARIANT" && -z "$win_variant" && -z "$component_variant" ]]; then
        [[ -n "$RS_VERSION" ]] || RS_VERSION=$(grep -aoE 'RS_SERVER_VERSION:[0-9]+\.[0-9]+(\.[0-9]+)?' "$exe" | head -n 1 | cut -d: -f2 || true)
        [[ -n "$RS_VERSION" ]] || RS_VERSION=$win_version
        [[ -n "$RS_COMMIT" ]] || RS_COMMIT=$(grep -aoE 'RS_SERVER_COMMIT:[0-9a-f]{7,40}' "$exe" | head -n 1 | cut -d: -f2 || true)
        if [[ -n "$RS_COMMIT" && "$RS_COMMIT" == "$win_commit" ]]; then RS_BRANCH=$win_branch; fi
        return 0
    fi

    [[ -n "$VARIANT" ]] || VARIANT=$win_variant
    case "$VARIANT" in
        hd) RS_BRANCH=develop ;;
        hh) RS_BRANCH=hh-develop ;;
        *) die "无法识别 Windows 包项目类型：$win_variant" ;;
    esac
    [[ "$win_variant" == "$VARIANT" && "$component_variant" == "$VARIANT" && "$win_branch" == "$RS_BRANCH" ]] \
        || die "Windows 包的项目类型或 rs-server 分支不符，要求 $VARIANT / $RS_BRANCH"
    [[ "$win_commit" =~ ^[0-9a-f]{40}$ && "$RS_COMMIT" == "$win_commit" ]] \
        || die "Linux rs-server 提交号缺失或不等于 Windows 包记录的 $RS_BRANCH 完整提交 $win_commit"
    [[ -n "$RS_VERSION" && "$RS_VERSION" == "$win_version" ]] || die "Linux rs-server 版本缺失或与 Windows 包不同"
    local detected=hd
    if LC_ALL=C grep -aqF '/get_gy_bran_data_excel' -- "$exe"; then detected=hh; fi
    [[ "$detected" == "$VARIANT" ]] || die "Linux rs-server 的核化 Excel 路由与 $VARIANT 不符"
}

# 分版清单使用顶层 project_variant 和组件 variant；监控包只标注组件 project_variant。
check_package_identity() {
    local rs=$1 backend=$2 root_kind=$3 rs_kind=$4 monitor_kind=$5 backend_kind=$6
    local branch=$7 commit=$8 version=$9
    local legacy_monitor=false
    if [[ -n "$monitor_kind" ]]; then
        [[ -z "$rs_kind" || "$rs_kind" == "$monitor_kind" ]] || die "rs-server 组件项目类型冲突"
        if [[ -z "$VARIANT" && -z "$root_kind" && -z "$rs_kind" ]]; then legacy_monitor=true; fi
        rs_kind=$monitor_kind
        root_kind=${root_kind:-$monitor_kind}
    fi
    read_rs_identity "$rs" "$root_kind" "$branch" "$commit" "$version" "$rs_kind"
    [[ -z "$backend_kind" || "$backend_kind" == "$VARIANT" ]] || die "Windows 后端与 rs-server 项目类型不符"
    if [[ -n "$VARIANT" ]]; then
        # 老监控包的后端可能没有项目标记。显式分版或已有标记时必须严格匹配。
        if [[ "$legacy_monitor" == false ]] || LC_ALL=C grep -aqF 'aios-project-variant=' -- "$backend"; then
            check_backend_variant "$backend"
        fi
    fi
}

# 单元测试只加载上面的校验函数。
if [[ "${BASH_SOURCE[0]}" != "$0" ]]; then return 0; fi

# ─────────────────────────── 参数 ───────────────────────────

FROM=''; SURREAL=''; BACKEND=''; NGINX=''; MIME=''; JQ_SRC=''; RS_SERVER=''; AGENT=''; OUT=''; VARIANT=''
BACKEND_EXPECT_VERSION=''; BACKEND_EXPECT_COMMIT=''; BACKEND_EXPECT_BRANCH=''
WWW_OVERRIDE=''; PKG_NAME_OVERRIDE=''; PKG_VERSION_OVERRIDE=''; ALLOW_MISMATCH=false
need() { [[ $# -ge 2 && -n "$2" ]] || die "$1 后面要跟一个值"; }
while (( $# > 0 )); do
    case "$1" in
        --from) need "$@"; FROM="$2"; shift 2 ;;
        --surreal) need "$@"; SURREAL="$2"; shift 2 ;;
        --backend) need "$@"; BACKEND="$2"; shift 2 ;;
        --backend-version) need "$@"; BACKEND_EXPECT_VERSION="$2"; shift 2 ;;
        --backend-commit) need "$@"; BACKEND_EXPECT_COMMIT="$2"; shift 2 ;;
        --backend-branch) need "$@"; BACKEND_EXPECT_BRANCH="$2"; shift 2 ;;
        --www-dir) need "$@"; WWW_OVERRIDE="$2"; shift 2 ;;
        --package-name) need "$@"; PKG_NAME_OVERRIDE="$2"; shift 2 ;;
        --package-version) need "$@"; PKG_VERSION_OVERRIDE="$2"; shift 2 ;;
        --nginx) need "$@"; NGINX="$2"; shift 2 ;;
        --mime) need "$@"; MIME="$2"; shift 2 ;;
        --jq) need "$@"; JQ_SRC="$2"; shift 2 ;;
        --rs-server) need "$@"; RS_SERVER="$2"; shift 2 ;;
        --variant) need "$@"; VARIANT="${2,,}"; shift 2 ;;
        --agent) need "$@"; AGENT="$2"; shift 2 ;;
        --out) need "$@"; OUT="$2"; shift 2 ;;
        --allow-backend-mismatch) ALLOW_MISMATCH=true; shift ;;
        -h|--help) usage; exit 0 ;;
        *) die "不认识的参数：$1（用法见 --help）" ;;
    esac
done
if [[ -n "$VARIANT" ]]; then
    [[ "$VARIANT" == hd || "$VARIANT" == hh ]] || die "--variant 只接受 HD 或 HH"
    [[ -n "$RS_SERVER" ]] || die "--variant 需要同时提供 --rs-server"
fi
if [[ -n "$BACKEND_EXPECT_COMMIT" && ! "$BACKEND_EXPECT_COMMIT" =~ ^[0-9a-f]{7,40}$ ]]; then
    die "--backend-commit 要是 7–40 位小写十六进制提交号，收到：$BACKEND_EXPECT_COMMIT"
fi
if [[ -n "$BACKEND_EXPECT_BRANCH" && -z "$BACKEND_EXPECT_COMMIT" ]]; then
    die "--backend-branch 只能配合 --backend-commit 使用"
fi
if [[ -z "$FROM" || -z "$SURREAL" || -z "$BACKEND" || -z "$NGINX" || -z "$MIME" || -z "$JQ_SRC" || -z "$OUT" ]]; then
    die '参数不全：--from、--surreal、--backend、--nginx、--mime、--jq、--out 都要给（用法见 --help）'
fi

# ─────────────────────────── 先看来料齐不齐 ───────────────────────────

[[ "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]] || die "这个脚本要在 x86_64 的 Linux 上跑（现在是 $(uname -s) $(uname -m)）：它要运行各个程序来核对版本"
for tool in sha256sum stat install comm od find xargs paste tar gzip timeout realpath; do
    command -v "$tool" >/dev/null 2>&1 || die "这台机器上没有 $tool"
done

# x86_64 的 ELF：开头四个字节是 7f 45 4c 46，第 18、19 字节（机器类型）是 3e 00。
is_elf_x64() { [[ "$(od -An -tx1 -N4 -- "$1" | tr -d ' \n')" == 7f454c46 && "$(od -An -tx1 -j18 -N2 -- "$1" | tr -d ' \n')" == 3e00 ]]; }
check_program() {
    [[ -f "$2" ]] || die "$1不在：$2"
    is_elf_x64 "$2" || die "$1不是 x86_64 Linux 的可执行程序：$2"
}

[[ -d "$FROM" ]] || die "--from 指的目录不在：$FROM"
FROM=$(realpath -- "$FROM")
WIN_MANIFEST="$FROM/release.json"
[[ -f "$WIN_MANIFEST" ]] || die "--from 的目录里没有 release.json（要的是 Windows 离线包解开的目录）：$FROM"
[[ -n "$RS_SERVER" ]] && PORTABLE+=(rs-server)
for dir in "${PORTABLE[@]}"; do [[ -d "$FROM/$dir" ]] || die "--from 的目录里没有 $dir/：$FROM"; done
check_program '数据库程序' "$SURREAL"
check_program '后端程序' "$BACKEND"
check_program 'nginx 程序' "$NGINX"
check_program 'jq 程序' "$JQ_SRC"
[[ -z "$RS_SERVER" ]] || check_program 'rs-server 程序' "$RS_SERVER"
[[ -z "$AGENT" ]] || check_program '面板代理程序' "$AGENT"
[[ -f "$MIME" ]] || die "nginx 的 mime.types 不在：$MIME"
for file in stack.sh stack.default.toml README.md; do
    [[ -f "$SELF_DIR/$file" ]] || die "本脚本旁边缺 $file：$SELF_DIR"
    # 带回车符的脚本在 Linux 上跑不起来（在 Windows 上被改过行尾时会这样）
    if grep -q $'\r' -- "$SELF_DIR/$file"; then die "$SELF_DIR/$file 里有回车符（CRLF 行尾）。要的是 LF 行尾的那一份"; fi
done

mkdir -p -- "$OUT"
OUT=$(realpath -- "$OUT")
TMP=$(mktemp -d)
STAGE="$OUT/.staging-$$"
cleanup() { rm -rf -- "$TMP"; [[ -d "$STAGE" ]] && rm -rf -- "$STAGE"; return 0; }
trap cleanup EXIT

install -m 755 -- "$JQ_SRC" "$TMP/jq"
JQ="$TMP/jq"
"$JQ" --version >/dev/null 2>&1 || die "给的 jq 在这台机器上跑不起来：$JQ_SRC"
"$JQ" -e 'type == "object" and (.files | type == "array") and (.components | type == "array")' "$WIN_MANIFEST" >/dev/null 2>&1 \
    || die "$WIN_MANIFEST 不是离线包的清单（里面要有 files 和 components）"
win() { "$JQ" -r "$1 // empty" "$WIN_MANIFEST"; }
WIN_NAME=$(win '.name'); WIN_VERSION=$(win '.version')
[[ -n "$WIN_NAME" && -n "$WIN_VERSION" ]] || die "$WIN_MANIFEST 里没有 name 或 version"
say "来源：Windows 包 $WIN_NAME（$WIN_VERSION）"

# ─────────────────────────── 摆包 ───────────────────────────

mkdir -- "$STAGE"
say '拷平台无关的部分，并对着 Windows 包的清单逐个文件核对'
for dir in "${PORTABLE[@]}"; do cp -rL --preserve=timestamps -- "$FROM/$dir" "$STAGE/$dir"; done

portable_regex='^(config|resource|schema|web|www)/'
[[ -n "$RS_SERVER" ]] && portable_regex='^(config|resource|schema|web|www|rs-server)/'
portable_filter="select(.path | test(\"$portable_regex\"))"
"$JQ" -r ".files[] | $portable_filter | \"\(.sha256)  \(.path)\"" "$WIN_MANIFEST" >"$TMP/portable.sha256"
[[ -s "$TMP/portable.sha256" ]] || die "$WIN_MANIFEST 的 files 里没有 config、resource、schema、web、www 下面的文件"
if ! ( cd "$STAGE" && sha256sum --check --quiet "$TMP/portable.sha256" ) >"$TMP/portable.check" 2>&1; then
    head -n 10 "$TMP/portable.check" >&2
    die "--from 的内容和它自己的清单对不上（文件缺了或被改过，见上面）。要的是原样解开的 Windows 包"
fi
"$JQ" -r ".files[] | $portable_filter | .path" "$WIN_MANIFEST" | LC_ALL=C sort >"$TMP/portable.want"
( cd "$STAGE" && find "${PORTABLE[@]}" -type f | LC_ALL=C sort ) >"$TMP/portable.have"
extra=$(comm -13 "$TMP/portable.want" "$TMP/portable.have")
if [[ -n "$extra" ]]; then
    printf '%s\n' "$extra" | head -n 10 >&2
    die "--from 的 config、resource、schema、web、www 里有清单之外的文件（见上面）。要的是原样解开的 Windows 包"
fi
say "  $(wc -l <"$TMP/portable.want") 个文件，和 Windows 包的清单一致"

WWW_VER_OVERRIDE=''; WWW_COMMIT_OVERRIDE=''; WWW_BUILT_OVERRIDE=''
if [[ -n "$WWW_OVERRIDE" ]]; then
    [[ -d "$WWW_OVERRIDE" && -f "$WWW_OVERRIDE/index.html" && -f "$WWW_OVERRIDE/version.json" ]] \
        || die "--www-dir 下要有 index.html 和 version.json：$WWW_OVERRIDE"
    WWW_VER_OVERRIDE=$("$JQ" -r '.version // empty' "$WWW_OVERRIDE/version.json")
    WWW_COMMIT_OVERRIDE=$("$JQ" -r '.commit // empty' "$WWW_OVERRIDE/version.json")
    WWW_BUILT_OVERRIDE=$("$JQ" -r '.buildDate // empty' "$WWW_OVERRIDE/version.json")
    [[ -n "$WWW_VER_OVERRIDE" && -n "$WWW_COMMIT_OVERRIDE" ]] || die "--www-dir/version.json 里缺 version 或 commit"
    rm -rf -- "$STAGE/www"
    cp -rL --preserve=timestamps -- "$WWW_OVERRIDE" "$STAGE/www"
    say "  已用 --www-dir 替换 www/（plant3d-web $WWW_VER_OVERRIDE @ $WWW_COMMIT_OVERRIDE）"
fi

say '放进 Linux 的程序和入口'
install -D -p -m 755 -- "$SURREAL" "$STAGE/bin/surreal"
install -D -p -m 755 -- "$BACKEND" "$STAGE/bin/aios-database"
if [[ -n "${AIOS_HISTORY_RUNTIME_INPUT:-}" ]]; then
    python3 "$SELF_DIR/../../history_archive/stage_runtime.py" --platform linux-x64 \
        --source "$AIOS_HISTORY_RUNTIME_INPUT" --package-bin "$STAGE/bin"
    chmod 755 "$STAGE/bin/duckdb"
    chmod 644 "$STAGE/bin/duckdb/libduckdb.so" "$STAGE/bin/duckdb/ducklake.duckdb_extension"
fi
install -D -p -m 755 -- "$NGINX" "$STAGE/bin/nginx/nginx"
install -D -p -m 644 -- "$MIME" "$STAGE/bin/nginx/conf/mime.types"
install -D -p -m 755 -- "$JQ_SRC" "$STAGE/bin/jq"
[[ -z "$RS_SERVER" ]] || install -D -p -m 755 -- "$RS_SERVER" "$STAGE/bin/rs-server"
[[ -z "$AGENT" ]] || install -p -m 755 -- "$AGENT" "$STAGE/deploy-dash-agent"
install -m 755 -- "$SELF_DIR/stack.sh" "$STAGE/stack.sh"
install -m 644 -- "$SELF_DIR/stack.default.toml" "$STAGE/stack.default.toml"
if [[ -n "$RS_SERVER" ]]; then
    sed -i '/^\[rs_server\]$/,/^$/c\[rs_server]\nexe = "bin/rs-server"\nport = 9098\ntemplate_dir = "rs-server"\n# enabled = false\n' "$STAGE/stack.default.toml"
fi
install -m 644 -- "$SELF_DIR/README.md" "$STAGE/README.md"

# 权限位：目录 755，文件 644，程序和入口 755。来源是从 Windows 拷过来的，权限位不可信。
find "$STAGE" -type d -exec chmod 755 {} +
find "$STAGE" -type f -exec chmod 644 {} +
chmod 755 "$STAGE/stack.sh" "$STAGE/bin/surreal" "$STAGE/bin/aios-database" "$STAGE/bin/nginx/nginx" "$STAGE/bin/jq"
[[ -z "$RS_SERVER" ]] || chmod 755 "$STAGE/bin/rs-server"
[[ -z "$AGENT" ]] || chmod 755 "$STAGE/deploy-dash-agent"

# ─────────────────────────── 核对程序的版本 ───────────────────────────

# 跑一个程序，取它输出的第一行。在临时目录里跑，免得它往包里写东西。
first_line() { ( cd "$TMP" && timeout 60 "$@" 2>&1 | head -n 1 | tr -d '\r' ) || true; }

say '核对程序的版本'
want_db=$(win '.components[] | select(.id == "database") | .version')
[[ -n "$want_db" ]] || die "$WIN_MANIFEST 的 components 里没有 database 的版本"
SURREAL_LINE=$(first_line "$STAGE/bin/surreal" version)
[[ "$SURREAL_LINE" == *"$want_db"* ]] || die "数据库程序的版本不对：Windows 包里是 $want_db，给的这一个报的是「${SURREAL_LINE:-没有输出}」"
say "  数据库  $SURREAL_LINE"

win_backend=$(win '.components[] | select(.id == "backend") | .version')
win_commit=$(win '.components[] | select(.id == "backend") | .commit')
win_branch=$(win '.components[] | select(.id == "backend") | .branch')
[[ -n "$win_backend" && -n "$win_commit" ]] || die "$WIN_MANIFEST 的 components 里没有 backend 的版本或提交"
want_backend="${BACKEND_EXPECT_VERSION:-$win_backend}"
want_commit="${BACKEND_EXPECT_COMMIT:-$win_commit}"
want_branch="${BACKEND_EXPECT_BRANCH:-$win_branch}"
BACKEND_LINE=$(first_line "$STAGE/bin/aios-database" version)
if [[ "$BACKEND_LINE" =~ ([0-9]+\.[0-9]+\.[0-9]+)\+g([0-9a-f]{7,40})(\.[0-9]+)? ]]; then
    BACKEND_VERSION="${BASH_REMATCH[1]}"; BACKEND_COMMIT="${BASH_REMATCH[2]}"; BACKEND_BUILD="${BASH_REMATCH[0]}"
else
    die "读不出后端程序的版本：aios-database version 报的是「${BACKEND_LINE:-没有输出}」"
fi
say "  后端    $BACKEND_LINE"
MISMATCH=false
if [[ "$BACKEND_VERSION" != "$want_backend" || ( "$BACKEND_COMMIT" != "$want_commit"* && "$want_commit" != "$BACKEND_COMMIT"* ) ]]; then
    MISMATCH=true
    mismatch_text="期望后端是 $want_backend @ $want_commit，给的这一个是 $BACKEND_VERSION @ $BACKEND_COMMIT"
    [[ "$ALLOW_MISMATCH" == true ]] || die "后端程序和期望的不是同一版：$mismatch_text。没有出包（只是试打包流程的话，加 --allow-backend-mismatch）"
    say "  注意：$mismatch_text。按 --allow-backend-mismatch 照样出，包名带 TEST"
fi

NGINX_LINE=$(first_line "$STAGE/bin/nginx/nginx" -v)
[[ "$NGINX_LINE" =~ nginx/([0-9]+\.[0-9]+\.[0-9]+) ]] || die "读不出 nginx 的版本：nginx -v 报的是「${NGINX_LINE:-没有输出}」"
NGINX_VERSION="${BASH_REMATCH[1]}"
say "  nginx   $NGINX_LINE"
JQ_LINE=$(first_line "$STAGE/bin/jq" --version)
[[ "$JQ_LINE" =~ ([0-9]+\.[0-9]+(\.[0-9]+)?) ]] || die "读不出 jq 的版本：jq --version 报的是「${JQ_LINE:-没有输出}」"
JQ_VERSION="${BASH_REMATCH[1]}"
say "  jq      $JQ_LINE"

RS_VERSION=''; RS_COMMIT=''; RS_BRANCH=''
if [[ -n "$RS_SERVER" ]]; then
    rs_filter='.components[] | select(.id == "rs-server")'
    check_package_identity "$STAGE/bin/rs-server" "$STAGE/bin/aios-database" "$(win '.project_variant')" \
        "$(win "$rs_filter | .variant")" "$(win "$rs_filter | .project_variant")" \
        "$(win '.components[] | select(.id == "backend") | [.project_variant, .variant] | map(select(. != null and . != "")) | unique | join(",")')" \
        "$(win "$rs_filter | .branch")" "$(win "$rs_filter | .commit")" "$(win "$rs_filter | .version")"
    say "  rs-server $VARIANT $RS_VERSION $RS_BRANCH $RS_COMMIT"
fi

AGENT_LINE=''; AGENT_VERSION=''
if [[ -n "$AGENT" ]]; then
    AGENT_LINE=$(first_line "$STAGE/deploy-dash-agent" --version)
    [[ "$AGENT_LINE" =~ ([0-9]+\.[0-9]+\.[0-9]+) ]] || die "读不出面板代理的版本：deploy-dash-agent --version 报的是「${AGENT_LINE:-没有输出}」"
    AGENT_VERSION="${BASH_REMATCH[1]}"
    say "  面板代理 $AGENT_LINE"
fi

STACK_VERSION=$(sed -n "s/^STACK_VERSION='\(.*\)'\$/\1/p" "$STAGE/stack.sh")
[[ -n "$STACK_VERSION" ]] || die "读不出 stack.sh 的版本（没找到 STACK_VERSION='…' 那一行）"

# 包里的程序要的最低 glibc 版本：程序里记着它用到的符号版本（GLIBC_2.xx），取最大的那个。静态程序里没有。
programs=("$STAGE/bin/surreal" "$STAGE/bin/aios-database" "$STAGE/bin/nginx/nginx" "$STAGE/bin/jq")
[[ -z "$RS_SERVER" ]] || programs+=("$STAGE/bin/rs-server")
[[ -z "$AGENT" ]] || programs+=("$STAGE/deploy-dash-agent")
GLIBC=$( { grep -aoEh 'GLIBC_2\.[0-9]+(\.[0-9]+)?' -- "${programs[@]}" || true; } | sed 's/^GLIBC_//' | sort -uV | tail -n 1)

BASE_NAME="${PKG_NAME_OVERRIDE:-$WIN_NAME}"
FINAL_VERSION="${PKG_VERSION_OVERRIDE:-$WIN_VERSION}"
if [[ "$MISMATCH" == true ]]; then
    NAME="$BASE_NAME-linux-x86_64-TEST-backend-$BACKEND_VERSION"
elif [[ "$BASE_NAME" == *-linux-x86_64 ]]; then
    NAME="$BASE_NAME"
else
    NAME="$BASE_NAME-linux-x86_64"
fi
for path in "$OUT/$NAME" "$OUT/$NAME.tar.gz"; do
    [[ ! -e "$path" ]] || die "已经有了：$path。删掉它，或者换一个 --out"
done

# ─────────────────────────── 清单 ───────────────────────────

say '写清单 release.json'
( cd "$STAGE" && find . -type f -printf '%P\n' | LC_ALL=C sort ) >"$TMP/paths"
( cd "$STAGE" && xargs -d '\n' -a "$TMP/paths" sha256sum | cut -c1-64 ) >"$TMP/sums"
( cd "$STAGE" && xargs -d '\n' -a "$TMP/paths" stat -c '%s' ) >"$TMP/sizes"
[[ "$(wc -l <"$TMP/paths")" == "$(wc -l <"$TMP/sums")" && "$(wc -l <"$TMP/paths")" == "$(wc -l <"$TMP/sizes")" ]] || die '算校验值时文件个数对不上（文件名里有换行？）'
# 文件名里有反斜杠时 sha256sum 会换一种输出写法，这里不认。
if grep -qvE '^[0-9a-f]{64}$' "$TMP/sums"; then die '算出来的校验值里有不是 64 位十六进制的行（文件名里有反斜杠？）'; fi
paste "$TMP/paths" "$TMP/sizes" "$TMP/sums" >"$TMP/files.tsv"
"$JQ" -R -n '[inputs | select(length > 0) | split("\t") | {path: .[0], bytes: (.[1] | tonumber), sha256: .[2]}]' "$TMP/files.tsv" >"$TMP/files.json"

has_rs=false; [[ -z "$RS_SERVER" ]] || has_rs=true
has_agent=false; [[ -z "$AGENT" ]] || has_agent=true
"$JQ" -n \
    --slurpfile win "$WIN_MANIFEST" --slurpfile files "$TMP/files.json" \
    --arg name "$NAME" --arg pkg_version "$FINAL_VERSION" --arg created "$(date '+%Y-%m-%dT%H:%M:%S%:z')" --arg win_sha "$(sha256sum "$WIN_MANIFEST" | cut -c1-64)" \
    --arg stack_version "$STACK_VERSION" --arg glibc "$GLIBC" \
    --arg surreal_line "$SURREAL_LINE" --arg backend_line "$BACKEND_LINE" --arg backend_version "$BACKEND_VERSION" --arg backend_build "$BACKEND_BUILD" \
    --arg backend_commit "$BACKEND_COMMIT" --arg backend_branch "$want_branch" --arg explicit_commit "$BACKEND_EXPECT_COMMIT" \
    --arg www_ver "$WWW_VER_OVERRIDE" --arg www_commit "$WWW_COMMIT_OVERRIDE" --arg www_built "$WWW_BUILT_OVERRIDE" \
    --arg nginx_line "$NGINX_LINE" --arg nginx_version "$NGINX_VERSION" --arg jq_version "$JQ_VERSION" \
    --arg rs_version "$RS_VERSION" --arg rs_commit "$RS_COMMIT" --arg has_rs "$has_rs" \
    --arg rs_branch "$RS_BRANCH" --arg variant "$VARIANT" \
    --arg agent_line "$AGENT_LINE" --arg agent_version "$AGENT_VERSION" \
    --arg mismatch "$MISMATCH" --arg mismatch_text "${mismatch_text-}" --arg has_agent "$has_agent" '
    def w: $win[0];
    def f: $files[0];
    def info($p): (f[] | select(.path == $p)) | {bytes, sha256};
    def wcomp($id): w.components[] | select(.id == $id);
    {
        schema: 1,
        name: $name,
        version: $pkg_version,
        platform: "linux-x86_64",
        channel: (if $mismatch == "true" then "test" else w.channel end),
        created_at: $created,
        derived_from: {
            name: w.name, version: w.version, release_json_sha256: $win_sha,
            note: (if $www_ver != "" then "config、resource、schema、web 照这个 Windows 包原样拷并核对校验值；www 替换为新版构建产物"
                   else "config、resource、schema、web、www 照这个 Windows 包原样拷，并逐个文件对着它的清单核对过校验值" end)
        },
        entry: {
            script: "stack.sh", version: $stack_version, config: "stack.toml", default_config: "stack.default.toml",
            config_note: "包里只带 stack.default.toml；stack.toml 在第一次运行 ./stack.sh up 时照它生成，是用户自己的，不在包里"
        },
        default_ports: (if $has_rs == "true" then w.default_ports else (w.default_ports | del(.rs_server)) end),
        requires: {
            os: "linux", arch: "x86_64", glibc: $glibc,
            commands: ["bash", "curl", "awk", "ss", "setsid", "flock", "realpath"]
        },
        components: ([
            {id: "database", title: (wcomp("database") | .title), version: (wcomp("database") | .version), path: "bin/surreal", reports: $surreal_line},
            ({id: "backend", title: (wcomp("backend") | .title), version: $backend_version, path: "bin/aios-database", build_id: $backend_build, reports: $backend_line}
                + (if $variant != "" then {project_variant: $variant, variant: $variant}
                   else (wcomp("backend") | {project_variant}) end)
                + (if $mismatch == "true" then {mismatch: $mismatch_text}
                   elif $explicit_commit != "" then {repo: (wcomp("backend") | .repo), branch: $backend_branch, commit: $backend_commit}
                   else (wcomp("backend") | {repo, branch, commit}) end)),
            (if $www_ver != "" then
                {id: "plant3d-web", title: "plant3d-web", version: $www_ver, path: "www/index.html", built_at: $www_built, repo: "plant3d-web", branch: "main", commit: $www_commit, source: ("plant3d-web main @ " + $www_commit + " 生产构建（v" + $www_ver + "）")}
             else
                (wcomp("plant3d-web") | {id, title, version, path, built_at, repo, branch, commit, source})
             end),
            (wcomp("plant-ui") | {id, title, version, path, repo, branch, commit, source}),
            {id: "stack", title: "一键部署入口 stack（Linux 版）", version: $stack_version, path: "stack.sh"},
            {id: "nginx", title: "nginx", version: $nginx_version, path: "bin/nginx/nginx", reports: $nginx_line},
            {id: "jq", title: "jq", version: $jq_version, path: "bin/jq"}
        ] + (if $has_rs == "true" then [{id: "rs-server", title: "rs-server", version: $rs_version, path: "bin/rs-server", repo: "rs-server", branch: $rs_branch, commit: $rs_commit}
            + (if $variant != "" then {project_variant: $variant, variant: $variant} else {} end)] else [] end)
          + (if $has_agent == "true" then [{id: "deploy-agent", title: "部署面板代理 deploy-dash-agent（Linux 版）", version: $agent_version, path: "deploy-dash-agent", reports: $agent_line}] else [] end)
            | map(. + info(.path))),
        not_included: ([
            "桌面版部署面板 deploy-dash（只有 Windows 版；Linux 版用内嵌 Web 面板）"
        ] + (if $has_rs == "true" then [] else ["rs-server（这个包没有带）"] end)
          + (if $has_agent == "true" then [] else ["部署面板代理 deploy-dash-agent（这个包没有带）"] end)),
        backend_config_template: w.backend_config_template,
        excluded: w.excluded,
        release_note: "Linux x86_64 离线包。解压后配置项目并运行 ./stack.sh doctor 和 ./stack.sh up。",
        known_issues: w.known_issues,
        totals: {files: ((f | length) + 1), bytes_without_manifest: (f | map(.bytes) | add)},
        files: f
    } + (if $variant != "" then {project_variant: $variant} else {} end)' >"$STAGE/release.json"
chmod 644 "$STAGE/release.json"

# ─────────────────────────── 压缩 ───────────────────────────

mv -- "$STAGE" "$OUT/$NAME"
say "压成 $NAME.tar.gz"
# 属主一律记成 root，按名字排序：包的内容不随打包的账户和目录顺序变。
tar -C "$OUT" --owner=0 --group=0 --numeric-owner --sort=name -czf "$OUT/$NAME.tar.gz" -- "$NAME"
( cd "$OUT" && sha256sum -- "$NAME.tar.gz" >"$NAME.tar.gz.sha256" )
cp -- "$OUT/$NAME/release.json" "$OUT/$NAME.release.json"

# 出完再查一遍：压缩包里入口和程序带着执行权限，文件个数和清单一致。
tar -tvzf "$OUT/$NAME.tar.gz" >"$TMP/listing"
exec_paths=(stack.sh bin/surreal bin/aios-database bin/nginx/nginx bin/jq)
[[ -z "$RS_SERVER" ]] || exec_paths+=(bin/rs-server)
[[ -z "$AGENT" ]] || exec_paths+=(deploy-dash-agent)
for path in "${exec_paths[@]}"; do
    grep -qE "^-rwxr-xr-x .* $NAME/$path\$" "$TMP/listing" || die "压缩包里 $path 没有带上执行权限（或者不在）"
done
in_tar=$(grep -c '^-' "$TMP/listing"); in_manifest=$("$JQ" '.totals.files' "$OUT/$NAME.release.json")
[[ "$in_tar" == "$in_manifest" ]] || die "压缩包里有 $in_tar 个文件，清单里记的是 $in_manifest 个"

say ''
say "出好了：$OUT/$NAME.tar.gz"
say "  大小    $(stat -c %s "$OUT/$NAME.tar.gz") 字节，$in_tar 个文件"
say "  校验值  $(cut -c1-64 "$OUT/$NAME.tar.gz.sha256")（$NAME.tar.gz.sha256）"
say "  清单    $OUT/$NAME.release.json"
say "  摆包目录 $OUT/$NAME/"
say "  要求    x86_64 Linux，glibc ${GLIBC:-（读不出）} 以上"
[[ -n "$AGENT" ]] || say '  没有带面板代理（没给 --agent）'
if [[ "$MISMATCH" == true ]]; then say '  这是试打包流程用的包（后端和 Windows 包不是同一版），不能当正式包发。'; fi
