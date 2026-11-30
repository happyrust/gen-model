#!/usr/bin/env bash
# 在 Linux (x86_64) CI 上从各仓构建产物直接组装 Ubuntu 监控部署离线包（支持含 rs-server 的四件套）。
#
# 目录布局与 scripts/stack/linux/pack-release.sh / stack.sh 完全对齐：
#   stack.sh  stack.default.toml  README.md  release.json
#   deploy-dash-agent（Linux 监控面板代理，内嵌 Vue 监控面板）
#   bin/aios-database  bin/surreal  bin/rs-server（可选）  bin/nginx/nginx  bin/nginx/conf/mime.types  bin/jq
#   config/DbOption.factory.toml（已清空账号口令并复核）
#   resource/（surreal/*.surql、专业分类.xlsx、ssc_level.xlsx）
#   schema/（e3d31、e3d210）
#   web/（plant-ui/web/public，剔除静态 config.json / config.example.json / assets/config/*）
#   www/（plant3d-web dist，剔除调试演示页并写入 version.json）
#   rs-server/（传入 --rs-server 时组装：resource/、assets/、web/pkg + web/virtual-hole）

set -euo pipefail
export LC_ALL=C.UTF-8

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

say() { printf '%s\n' "$*"; }
die() { printf '✗ %s\n' "$*" >&2; exit 2; }

SURREAL=''; BACKEND=''; NGINX=''; MIME=''; JQ_SRC=''; AGENT=''
RS_SERVER=''; RS_RESOURCE_DIR=''; RS_ASSETS_DIR=''; RS_BRANCH='develop'; RS_COMMIT_OVERRIDE=''
RS_PLANT_UI='true'; ALLOW_OLD_PLANT_UI=false; SYNC_SURQL=false
DBOPTION_SRC=''; RESOURCE_DIR=''; SCHEMA_DIR=''; WEB_DIR=''; WWW_DIR=''; OUT=''
BACKEND_REPO='happyrust/gen-model'; BACKEND_BRANCH='refactor'; BACKEND_COMMIT=''
WEB_VERSION='0.2.13'; WEB_COMMIT=''; WEB_BRANCH='main'
PLANT_UI_COMMIT=''; PLANT_UI_BRANCH='master'
AGENT_VERSION_FALLBACK='0.1.9'; RELEASE_LABEL=''

need() { [[ $# -ge 2 && -n "$2" ]] || die "$1 后面要跟一个值"; }
while (( $# > 0 )); do
    case "$1" in
        --surreal) need "$@"; SURREAL="$2"; shift 2 ;;
        --backend) need "$@"; BACKEND="$2"; shift 2 ;;
        --nginx) need "$@"; NGINX="$2"; shift 2 ;;
        --mime) need "$@"; MIME="$2"; shift 2 ;;
        --jq) need "$@"; JQ_SRC="$2"; shift 2 ;;
        --rs-server) need "$@"; RS_SERVER="$2"; shift 2 ;;
        --rs-server-resource) need "$@"; RS_RESOURCE_DIR="$2"; shift 2 ;;
        --rs-server-assets) need "$@"; RS_ASSETS_DIR="$2"; shift 2 ;;
        --rs-server-branch) need "$@"; RS_BRANCH="$2"; shift 2 ;;
        --rs-server-commit) need "$@"; RS_COMMIT_OVERRIDE="$2"; shift 2 ;;
        --rs-server-plant-ui) need "$@"; RS_PLANT_UI="$2"; shift 2 ;;
        --allow-plant-ui-without-assets-url) ALLOW_OLD_PLANT_UI=true; shift ;;
        --sync-surql) SYNC_SURQL=true; shift ;;
        --agent) need "$@"; AGENT="$2"; shift 2 ;;
        --dboption) need "$@"; DBOPTION_SRC="$2"; shift 2 ;;
        --resource-dir) need "$@"; RESOURCE_DIR="$2"; shift 2 ;;
        --schema-dir) need "$@"; SCHEMA_DIR="$2"; shift 2 ;;
        --web-dir) need "$@"; WEB_DIR="$2"; shift 2 ;;
        --www-dir) need "$@"; WWW_DIR="$2"; shift 2 ;;
        --out) need "$@"; OUT="$2"; shift 2 ;;
        --backend-branch) need "$@"; BACKEND_BRANCH="$2"; shift 2 ;;
        --backend-commit) need "$@"; BACKEND_COMMIT="$2"; shift 2 ;;
        --web-version) need "$@"; WEB_VERSION="$2"; shift 2 ;;
        --web-commit) need "$@"; WEB_COMMIT="$2"; shift 2 ;;
        --web-branch) need "$@"; WEB_BRANCH="$2"; shift 2 ;;
        --plant-ui-commit) need "$@"; PLANT_UI_COMMIT="$2"; shift 2 ;;
        --plant-ui-branch) need "$@"; PLANT_UI_BRANCH="$2"; shift 2 ;;
        --agent-version) need "$@"; AGENT_VERSION_FALLBACK="$2"; shift 2 ;;
        --label) need "$@"; RELEASE_LABEL="$2"; shift 2 ;;
        *) die "不认识的参数：$1" ;;
    esac
done

for req in SURREAL BACKEND NGINX MIME JQ_SRC DBOPTION_SRC RESOURCE_DIR SCHEMA_DIR WEB_DIR WWW_DIR OUT; do
    [[ -n "${!req}" ]] || die "缺少必填参数：$req"
done
if [[ -n "$RS_SERVER" && -z "$RS_RESOURCE_DIR" ]]; then
    die "指定 --rs-server 时必须同时提供 --rs-server-resource <目录>"
fi
if [[ -n "$RS_COMMIT_OVERRIDE" && ! "$RS_COMMIT_OVERRIDE" =~ ^[0-9a-f]{7,40}(-dirty)?$ ]]; then
    die "--rs-server-commit 须为 7-40 位小写十六进制提交号，收到：$RS_COMMIT_OVERRIDE"
fi

[[ "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]] || die "必须在 x86_64 Linux 上运行"
is_elf_x64() { [[ "$(od -An -tx1 -N4 -- "$1" | tr -d ' \n')" == 7f454c46 && "$(od -An -tx1 -j18 -N2 -- "$1" | tr -d ' \n')" == 3e00 ]]; }
check_program() {
    [[ -f "$2" ]] || die "$1不在：$2"
    is_elf_x64 "$2" || die "$1不是 x86_64 Linux ELF：$2"
}

check_program '数据库程序' "$SURREAL"
check_program '后端程序' "$BACKEND"
check_program 'nginx 程序' "$NGINX"
check_program 'jq 程序' "$JQ_SRC"
[[ -z "$RS_SERVER" ]] || check_program 'rs-server 程序' "$RS_SERVER"
[[ -z "$AGENT" ]] || check_program '面板代理程序' "$AGENT"
[[ -f "$MIME" ]] || die "nginx mime.types 不在：$MIME"
[[ -f "$DBOPTION_SRC" ]] || die "DbOption 模板不在：$DBOPTION_SRC"
[[ -d "$RESOURCE_DIR/surreal" ]] || die "resource/surreal 不在：$RESOURCE_DIR"
[[ -f "$SCHEMA_DIR/e3d31/manifest.json" ]] || die "schema/e3d31/manifest.json 不在：$SCHEMA_DIR"
[[ -f "$WEB_DIR/index.html" ]] || die "plant-ui web/index.html 不在：$WEB_DIR"
[[ -f "$WWW_DIR/index.html" ]] || die "plant3d-web www/index.html 不在：$WWW_DIR"
if [[ -n "$RS_SERVER" ]]; then
    [[ -d "$RS_RESOURCE_DIR/surreal" ]] || die "rs-server resource/surreal 不在：$RS_RESOURCE_DIR"
    if [[ -n "$RS_ASSETS_DIR" ]]; then
        [[ -d "$RS_ASSETS_DIR" ]] || die "rs-server assets 目录不在：$RS_ASSETS_DIR"
        [[ -f "$RS_ASSETS_DIR/metadata/index.html" ]] || die "rs-server assets/metadata/index.html 不在：$RS_ASSETS_DIR"
    fi
fi

for file in stack.sh stack.default.toml README.md; do
    [[ -f "$SELF_DIR/$file" ]] || die "缺少 $SELF_DIR/$file"
    if grep -q $'\r' -- "$SELF_DIR/$file"; then die "$SELF_DIR/$file 含 CRLF 行尾，必须为 LF"; fi
done

mkdir -p -- "$OUT"
OUT=$(realpath -- "$OUT")
TMP=$(mktemp -d)
STAGE="$OUT/.staging-ci-$$"
cleanup() { rm -rf -- "$TMP"; [[ -d "$STAGE" ]] && rm -rf -- "$STAGE"; return 0; }
trap cleanup EXIT

install -m 755 -- "$JQ_SRC" "$TMP/jq"
JQ="$TMP/jq"

mkdir -p "$STAGE/config" "$STAGE/resource/surreal" "$STAGE/schema" "$STAGE/web" "$STAGE/www"

say '1. 脱敏并拷入后端配置模板 config/DbOption.factory.toml'
python3 - "$DBOPTION_SRC" "$STAGE/config/DbOption.factory.toml" <<'PY'
import re, sys

src, dst = sys.argv[1], sys.argv[2]
blank_keys = {"user", "password", "arangodb_user", "arangodb_password", "puhua_database_user", "puhua_database_password"}
keep_keys = {"v_user", "v_password"}
secret_re = re.compile(r"(?i)(password|passwd|pwd|secret|token|ukey|api[_-]?key|private[_-]?key|credential)")
empty_re = re.compile(r'^(""|' + "''" + r')[ \t]*(#.*)?$')

out_lines = []
leaked = []
in_table = ""
with open(src, "r", encoding="utf-8") as f:
    for lineno, line in enumerate(f, 1):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            out_lines.append(line)
            continue
        tm = re.match(r'^[ \t]*\[[ \t]*([A-Za-z0-9_.\-]+)[ \t]*\]', line)
        if tm:
            in_table = tm.group(1)
            out_lines.append(line)
            continue
        m = re.match(r'^(\s*)([A-Za-z0-9_.\-]+)(\s*=\s*)(.*)$', line)
        if not m:
            out_lines.append(line)
            continue
        indent, key, eq, rhs = m.groups()
        key_lower = key.lower()
        if not in_table and key_lower in blank_keys:
            out_lines.append(f'{indent}{key}{eq}""\n')
            continue
        out_lines.append(line)
        rhs_trim = rhs.strip()
        is_str = rhs_trim.startswith('"') or rhs_trim.startswith("'")
        has_val = is_str and not empty_re.match(rhs_trim)
        if not in_table and key_lower in keep_keys:
            continue
        if has_val and secret_re.search(key_lower):
            shown = f"[{in_table}] {key}" if in_table else key
            leaked.append(f"L{lineno}:{shown}")

if leaked:
    sys.stderr.write(f"ERROR: DbOption.factory.toml still contains non-empty secret-like keys: {', '.join(leaked)}\n")
    sys.exit(2)

with open(dst, "w", encoding="utf-8", newline="\n") as f:
    f.writelines(out_lines)
PY

say '2. 拷入 resource / schema / web / www'
find "$RESOURCE_DIR/surreal" -maxdepth 1 -type f -name '*.surql' -exec cp -L -- {} "$STAGE/resource/surreal/" \;
[[ -n "$(find "$STAGE/resource/surreal" -maxdepth 1 -type f -name '*.surql' -print -quit)" ]] || die "resource/surreal 下没有 .surql 文件：$RESOURCE_DIR/surreal"
for xlsx in "专业分类.xlsx" "ssc_level.xlsx"; do
    [[ -f "$RESOURCE_DIR/$xlsx" ]] && cp -L -- "$RESOURCE_DIR/$xlsx" "$STAGE/resource/$xlsx"
done
for ver in e3d31 e3d210; do
    [[ -d "$SCHEMA_DIR/$ver" ]] && cp -rL -- "$SCHEMA_DIR/$ver" "$STAGE/schema/$ver"
done

cp -rL -- "$WEB_DIR/." "$STAGE/web/"
rm -rf -- "$STAGE/web/config.json" "$STAGE/web/config.example.json" "$STAGE/web/assets/config"

cp -rL -- "$WWW_DIR/." "$STAGE/www/"
rm -rf -- \
    "$STAGE/www/incremental-demo" \
    "$STAGE/www/dimension-kernel-demo.html" \
    "$STAGE/www/dimension-perf.html" \
    "$STAGE/www/pms-review-simulator.html" \
    "$STAGE/www/test-parquet-7997.html"
"$JQ" -n \
    --arg ver "$WEB_VERSION" \
    --arg commit "$WEB_COMMIT" \
    --arg built "$(date -u '+%Y-%m-%dT%H:%M:%S.000Z')" \
    '{version: $ver, commit: $commit, buildDate: $built}' >"$STAGE/www/version.json"

if [[ -n "$RS_SERVER" ]]; then
    say '2b. 组装 rs-server 运行资源与网页包并校验 .surql 同源一致性'
    mkdir -p "$STAGE/rs-server/resource"
    cp -rL -- "$RS_RESOURCE_DIR/." "$STAGE/rs-server/resource/"
    rm -rf -- "$STAGE/rs-server/resource/metadata_archive" "$STAGE/rs-server/resource/threed_blueprint"
    find "$STAGE/rs-server/resource/HOLE_RECORD" -maxdepth 1 -type f -name '*.json' -delete 2>/dev/null || true

    if [[ "$SYNC_SURQL" == true ]]; then
        cp -L -- "$STAGE/resource/surreal/"*.surql "$STAGE/rs-server/resource/surreal/"
    fi
    [[ -n "$(find "$STAGE/rs-server/resource/surreal" -maxdepth 1 -type f -name '*.surql' -print -quit)" ]] \
        || die "rs-server/resource/surreal 下没有 .surql 文件"

    surql_diff=()
    while IFS= read -r fname; do
        [[ -n "$fname" ]] || continue
        pa="$STAGE/resource/surreal/$fname"
        pb="$STAGE/rs-server/resource/surreal/$fname"
        if [[ -f "$pa" && -f "$pb" ]]; then
            if ! cmp -s <(tr -d '\r' <"$pa") <(tr -d '\r' <"$pb"); then
                surql_diff+=("$fname")
            fi
        fi
    done < <( { find "$STAGE/resource/surreal" "$STAGE/rs-server/resource/surreal" -maxdepth 1 -type f -name '*.surql' -printf '%f\n'; } | LC_ALL=C sort -u )
    if (( ${#surql_diff[@]} > 0 )); then
        die "后端与 rs-server 的共享 .surql 函数文件不一致：${surql_diff[*]}（请先对齐两仓或传入 --sync-surql）"
    fi

    if [[ -n "$RS_ASSETS_DIR" ]]; then
        mkdir -p "$STAGE/rs-server/assets"
        cp -rL -- "$RS_ASSETS_DIR/." "$STAGE/rs-server/assets/"
    fi

    if [[ "$RS_PLANT_UI" == true ]]; then
        [[ -f "$WEB_DIR/pkg/rs-plant.js" ]] || die "plant-ui web/pkg/rs-plant.js 不在：$WEB_DIR（无法组装 rs-server/web/pkg）"
        mkdir -p "$STAGE/rs-server/web/pkg"
        cp -rL -- "$WEB_DIR/pkg/." "$STAGE/rs-server/web/pkg/"
        if [[ -d "$WEB_DIR/virtual-hole" ]]; then
            mkdir -p "$STAGE/rs-server/web/virtual-hole"
            cp -rL -- "$WEB_DIR/virtual-hole/." "$STAGE/rs-server/web/virtual-hole/"
        fi
    fi

    if [[ -f "$WEB_DIR/pkg/rs-plant.js" ]]; then
        wasm_file="$WEB_DIR/pkg/rs-plant_bg.wasm"
        if [[ ! -f "$wasm_file" ]] || ! grep -aqF 'assets_url' "$wasm_file"; then
            if [[ "$ALLOW_OLD_PLANT_UI" != true ]]; then
                die "plant-ui 网页包不认 assets_url（缺少 pkg/rs-plant_bg.wasm 或未编入 assets_url 字段），rs-server 提供的三维网格会 404"
            fi
            say '  注意：plant-ui 网页包不认 assets_url，按 --allow-plant-ui-without-assets-url 放行'
        fi
    fi
fi

say '3. 放入 Linux 程序与入口脚本'
install -D -p -m 755 -- "$SURREAL" "$STAGE/bin/surreal"
install -D -p -m 755 -- "$BACKEND" "$STAGE/bin/aios-database"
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

find "$STAGE" -type d -exec chmod 755 {} +
find "$STAGE" -type f -exec chmod 644 {} +
chmod 755 "$STAGE/stack.sh" "$STAGE/bin/surreal" "$STAGE/bin/aios-database" "$STAGE/bin/nginx/nginx" "$STAGE/bin/jq"
[[ -z "$RS_SERVER" ]] || chmod 755 "$STAGE/bin/rs-server"
[[ -z "$AGENT" ]] || chmod 755 "$STAGE/deploy-dash-agent"

first_line() { ( cd "$TMP" && timeout 60 "$@" 2>&1 | head -n 1 | tr -d '\r' ) || true; }

say '4. 核对二进制版本与 glibc 要求'
SURREAL_LINE=$(first_line "$STAGE/bin/surreal" version)
[[ "$SURREAL_LINE" == *"2.1.4"* ]] || die "surreal 版本异常：$SURREAL_LINE"
say "  数据库  $SURREAL_LINE"

BACKEND_LINE=$(first_line "$STAGE/bin/aios-database" version)
if [[ "$BACKEND_LINE" =~ ([0-9]+\.[0-9]+\.[0-9]+)\+g([0-9a-f]{7,40})(\.[0-9]+)? ]]; then
    BACKEND_VERSION="${BASH_REMATCH[1]}"
    BACKEND_COMMIT_PARSED="${BASH_REMATCH[2]}"
    BACKEND_BUILD="${BASH_REMATCH[0]}"
else
    die "读不出后端版本：$BACKEND_LINE"
fi
[[ -n "$BACKEND_COMMIT" ]] || BACKEND_COMMIT="$BACKEND_COMMIT_PARSED"
say "  后端    $BACKEND_LINE"

NGINX_LINE=$(first_line "$STAGE/bin/nginx/nginx" -v)
[[ "$NGINX_LINE" =~ nginx/([0-9]+\.[0-9]+\.[0-9]+) ]] || die "读不出 nginx 版本：$NGINX_LINE"
NGINX_VERSION="${BASH_REMATCH[1]}"
say "  nginx   $NGINX_LINE"

JQ_LINE=$(first_line "$STAGE/bin/jq" --version)
[[ "$JQ_LINE" =~ ([0-9]+\.[0-9]+(\.[0-9]+)?) ]] || die "读不出 jq 版本：$JQ_LINE"
JQ_VERSION="${BASH_REMATCH[1]}"
say "  jq      $JQ_LINE"

RS_VERSION=''; RS_COMMIT=''
if [[ -n "$RS_SERVER" ]]; then
    RS_VERSION=$(grep -aoE 'rs-server-version=[0-9]+\.[0-9]+(\.[0-9]+)?' "$STAGE/bin/rs-server" | head -n 1 | cut -d= -f2 || true)
    [[ -n "$RS_VERSION" ]] || RS_VERSION=$(grep -aoE 'RS_SERVER_VERSION:[0-9]+\.[0-9]+(\.[0-9]+)?' "$STAGE/bin/rs-server" | head -n 1 | cut -d: -f2 || true)
    [[ -n "$RS_VERSION" ]] || RS_VERSION='0.2.0'
    RS_COMMIT="$RS_COMMIT_OVERRIDE"
    [[ -n "$RS_COMMIT" ]] || RS_COMMIT=$(grep -aoE 'rs-server-commit=[0-9a-f]{7,40}(-dirty)?' "$STAGE/bin/rs-server" | head -n 1 | cut -d= -f2 || true)
    [[ -n "$RS_COMMIT" ]] || RS_COMMIT=$(grep -aoE 'RS_SERVER_COMMIT:[0-9a-f]{7,40}(-dirty)?' "$STAGE/bin/rs-server" | head -n 1 | cut -d: -f2 || true)
    say "  rs-server $RS_VERSION${RS_COMMIT:+ @ ${RS_COMMIT:0:8}}"
fi

AGENT_LINE=''; AGENT_VERSION="$AGENT_VERSION_FALLBACK"
if [[ -n "$AGENT" ]]; then
    AGENT_LINE=$(first_line "$STAGE/deploy-dash-agent" --version)
    if [[ "$AGENT_LINE" =~ ([0-9]+\.[0-9]+\.[0-9]+) ]]; then
        AGENT_VERSION="${BASH_REMATCH[1]}"
    fi
    say "  面板代理 ${AGENT_LINE:-$AGENT_VERSION}"
fi

STACK_VERSION=$(sed -n "s/^STACK_VERSION='\(.*\)'\$/\1/p" "$STAGE/stack.sh")
[[ -n "$STACK_VERSION" ]] || die "读不出 stack.sh 的 STACK_VERSION"

programs=("$STAGE/bin/surreal" "$STAGE/bin/aios-database" "$STAGE/bin/nginx/nginx" "$STAGE/bin/jq")
[[ -z "$RS_SERVER" ]] || programs+=("$STAGE/bin/rs-server")
[[ -z "$AGENT" ]] || programs+=("$STAGE/deploy-dash-agent")
GLIBC=$( { grep -aoEh 'GLIBC_2\.[0-9]+(\.[0-9]+)?' -- "${programs[@]}" || true; } | sed 's/^GLIBC_//' | sort -uV | tail -n 1)

DATE_STAMP=$(date -u '+%Y%m%d')
LABEL_PART="${RELEASE_LABEL:-ci-${DATE_STAMP}}"
NAME="plant3d-web-offline-v${WEB_VERSION}-backend-v${BACKEND_VERSION}-${LABEL_PART}-linux-x86_64"
PKG_VERSION="${DATE_STAMP}-${BACKEND_VERSION}-${LABEL_PART}"

say "5. 写清单 release.json（包名：$NAME）"
( cd "$STAGE" && find . -type f -printf '%P\n' | LC_ALL=C sort ) >"$TMP/paths"
( cd "$STAGE" && xargs -d '\n' -a "$TMP/paths" sha256sum | cut -c1-64 ) >"$TMP/sums"
( cd "$STAGE" && xargs -d '\n' -a "$TMP/paths" stat -c '%s' ) >"$TMP/sizes"
[[ "$(wc -l <"$TMP/paths")" == "$(wc -l <"$TMP/sums")" && "$(wc -l <"$TMP/paths")" == "$(wc -l <"$TMP/sizes")" ]] || die '计算文件校验值时行数不一致'
if grep -qvE '^[0-9a-f]{64}$' "$TMP/sums"; then die '校验值中存在非 64 位十六进制行'; fi
paste "$TMP/paths" "$TMP/sizes" "$TMP/sums" >"$TMP/files.tsv"
"$JQ" -R -n '[inputs | select(length > 0) | split("\t") | {path: .[0], bytes: (.[1] | tonumber), sha256: .[2]}]' "$TMP/files.tsv" >"$TMP/files.json"

has_rs=false; [[ -z "$RS_SERVER" ]] || has_rs=true
has_agent=false; [[ -z "$AGENT" ]] || has_agent=true
"$JQ" -n \
    --slurpfile files "$TMP/files.json" \
    --arg name "$NAME" \
    --arg pkg_version "$PKG_VERSION" \
    --arg created "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" \
    --arg stack_version "$STACK_VERSION" \
    --arg glibc "${GLIBC:-unknown}" \
    --arg surreal_line "$SURREAL_LINE" \
    --arg backend_line "$BACKEND_LINE" \
    --arg backend_version "$BACKEND_VERSION" \
    --arg backend_build "$BACKEND_BUILD" \
    --arg backend_repo "$BACKEND_REPO" \
    --arg backend_branch "$BACKEND_BRANCH" \
    --arg backend_commit "$BACKEND_COMMIT" \
    --arg web_version "$WEB_VERSION" \
    --arg web_branch "$WEB_BRANCH" \
    --arg web_commit "$WEB_COMMIT" \
    --arg plant_ui_branch "$PLANT_UI_BRANCH" \
    --arg plant_ui_commit "$PLANT_UI_COMMIT" \
    --arg rs_version "$RS_VERSION" \
    --arg rs_branch "$RS_BRANCH" \
    --arg rs_commit "$RS_COMMIT" \
    --arg has_rs "$has_rs" \
    --arg agent_line "$AGENT_LINE" \
    --arg agent_version "$AGENT_VERSION" \
    --arg nginx_line "$NGINX_LINE" \
    --arg nginx_version "$NGINX_VERSION" \
    --arg jq_version "$JQ_VERSION" \
    --arg has_agent "$has_agent" '
    def f: $files[0];
    def info($p): (f[] | select(.path == $p)) | {bytes, sha256};
    {
        schema: 1,
        name: $name,
        version: $pkg_version,
        platform: "linux-x86_64",
        channel: "ci",
        created_at: $created,
        entry: {
            script: "stack.sh",
            version: $stack_version,
            config: "stack.toml",
            default_config: "stack.default.toml",
            config_note: "包里只带 stack.default.toml；stack.toml 在第一次运行 ./stack.sh up 时照它生成"
        },
        default_ports: (if $has_rs == "true"
            then { database: 8009, backend: 8022, rs_server: 9098, frontend: 3100 }
            else { database: 8009, backend: 8022, frontend: 3100 } end),
        requires: {
            os: "linux",
            arch: "x86_64",
            glibc: $glibc,
            commands: ["bash", "curl", "awk", "ss", "setsid", "flock", "realpath"]
        },
        components: ([
            {id: "database", title: "SurrealDB (fork)", version: "2.1.4+20250317.45013fc9", path: "bin/surreal", reports: $surreal_line},
            {id: "backend", title: "aios-database", version: $backend_version, path: "bin/aios-database", build_id: $backend_build, reports: $backend_line, repo: $backend_repo, branch: $backend_branch, commit: $backend_commit},
            {id: "plant3d-web", title: "plant3d-web", version: $web_version, path: "www/index.html", repo: "happyrust/plant3d-web", branch: $web_branch, commit: $web_commit},
            {id: "plant-ui", title: "plant-ui web", version: $plant_ui_commit, path: "web/index.html", repo: "happyrust/plant-ui", branch: $plant_ui_branch, commit: $plant_ui_commit},
            {id: "stack", title: "一键部署入口 stack（Linux 版）", version: $stack_version, path: "stack.sh"},
            {id: "nginx", title: "nginx", version: $nginx_version, path: "bin/nginx/nginx", reports: $nginx_line},
            {id: "jq", title: "jq", version: $jq_version, path: "bin/jq"}
        ] + (if $has_rs == "true" then [{id: "rs-server", title: "rs-server", version: $rs_version, path: "bin/rs-server", repo: "happyrust/rs-server", branch: $rs_branch, commit: $rs_commit}] else [] end)
          + (if $has_agent == "true" then [{id: "deploy-agent", title: "部署面板代理 deploy-dash-agent（Linux 版）", version: $agent_version, path: "deploy-dash-agent"} + (if $agent_line != "" then {reports: $agent_line} else {} end)] else [] end)
            | map(. + info(.path))),
        not_included: ([
            "桌面版部署面板 deploy-dash（仅 Windows 版；Linux 版使用内嵌 Web 面板）"
        ] + (if $has_rs == "true" then [] else ["rs-server（未提供 --rs-server）"] end)
          + (if $has_agent == "true" then [] else ["部署面板代理 deploy-dash-agent（未提供 --agent）"] end)),
        backend_config_template: {
            path: "config/DbOption.factory.toml",
            blanked: ["user", "password", "arangodb_user", "arangodb_password", "puhua_database_user", "puhua_database_password"],
            kept: ["v_user", "v_password"]
        },
        totals: { files: ((f | length) + 1), bytes_without_manifest: (f | map(.bytes) | add) },
        files: f
    }' >"$STAGE/release.json"
chmod 644 "$STAGE/release.json"

rm -rf -- "$OUT/$NAME" "$OUT/$NAME.tar.gz" "$OUT/$NAME.tar.gz.sha256" "$OUT/$NAME.release.json"
mv -- "$STAGE" "$OUT/$NAME"

say "6. 压缩为 $NAME.tar.gz"
tar -C "$OUT" --owner=0 --group=0 --numeric-owner --sort=name -czf "$OUT/$NAME.tar.gz" -- "$NAME"
( cd "$OUT" && sha256sum -- "$NAME.tar.gz" >"$NAME.tar.gz.sha256" )
cp -- "$OUT/$NAME/release.json" "$OUT/$NAME.release.json"

tar -tvzf "$OUT/$NAME.tar.gz" >"$TMP/listing"
check_execs=(stack.sh bin/surreal bin/aios-database bin/nginx/nginx bin/jq)
[[ -z "$RS_SERVER" ]] || check_execs+=(bin/rs-server)
[[ -z "$AGENT" ]] || check_execs+=(deploy-dash-agent)
for path in "${check_execs[@]}"; do
    grep -qE "^-rwxr-xr-x .* $NAME/$path\$" "$TMP/listing" || die "压缩包里 $path 缺少执行权限或缺失"
done
in_tar=$(grep -c '^-' "$TMP/listing")
in_manifest=$("$JQ" '.totals.files' "$OUT/$NAME.release.json")
[[ "$in_tar" == "$in_manifest" ]] || die "压缩包文件数 $in_tar 与清单 $in_manifest 不一致"

say "✓ 出包完成：$OUT/$NAME.tar.gz（$(stat -c %s "$OUT/$NAME.tar.gz") 字节，$in_tar 个文件，glibc >= ${GLIBC:-unknown}）"
say "  sha256: $(cut -c1-64 "$OUT/$NAME.tar.gz.sha256")"
