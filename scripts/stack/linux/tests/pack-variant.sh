#!/usr/bin/env bash
# 只测试打包时的参数和二进制身份检查，不启动服务。
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
pack="$here/../pack-release.sh"
source "$pack"
work=$(mktemp -d)
trap 'rm -f -- "$work"/{hd,hh,old,dirty,short,bad,empty}; rmdir -- "$work"' EXIT
sha=abcdef1234567890abcdef1234567890abcdef12
rejected() {
    local code=0
    ("$@") >/dev/null 2>&1 || code=$?
    [[ $code == 2 ]] || { echo "应拒绝：$*（实际退出码 $code）" >&2; exit 1; }
}
printf 'prefix\0rs-server-version=0.2.3\0rs-server-commit=%s\0' "$sha" >"$work/hd"
cp "$work/hd" "$work/hh"
printf '/get_gy_bran_data_excel\0' >>"$work/hh"
printf 'RS_SERVER_VERSION:0.2.0\nRS_SERVER_COMMIT:1234567\n' >"$work/old"
printf 'rs-server-version=0.2.3\0rs-server-commit=%s-dirty\0' "$sha" >"$work/dirty"
printf 'rs-server-version=0.2.3\0rs-server-commit=abcdef1\0' >"$work/short"
printf 'rs-server-version=0.2.3\0rs-server-commit=%s' "$sha" >"$work/bad"
touch "$work/empty"

VARIANT=hd
read_rs_identity "$work/hd" hd develop "$sha" 0.2.3 hd
[[ "$RS_BRANCH" == develop && "$RS_VERSION" == 0.2.3 && "$RS_COMMIT" == "$sha" ]]
for f in hh dirty short bad empty; do
    rejected read_rs_identity "$work/$f" hd develop "$sha" 0.2.3 hd
done

VARIANT=hh
read_rs_identity "$work/hh" hh hh-develop "$sha" 0.2.3 hh
[[ "$RS_BRANCH" == hh-develop && "$RS_COMMIT" == "$sha" ]]
rejected read_rs_identity "$work/hd" hh hh-develop "$sha" 0.2.3 hh
rejected read_rs_identity "$work/hh" hh develop "$sha" 0.2.3 hh
rejected read_rs_identity "$work/hh" hh hh-develop "${sha/a/1}" 0.2.3 hh
rejected read_rs_identity "$work/hh" hh hh-develop "$sha" 0.2.4 hh
rejected read_rs_identity "$work/hh" hh hh-develop "$sha" 0.2.3 hd
rejected read_rs_identity "$work/hh" hd hh-develop "$sha" 0.2.3 hh
rejected read_rs_identity "$work/old" '' '' '' '' ''
rejected check_backend_variant "$work/empty"
printf 'aios-project-variant=hh\0' >"$work/bad"
check_backend_variant "$work/bad"
printf 'aios-project-variant=hd\0' >>"$work/bad"
rejected check_backend_variant "$work/bad"
printf 'aios-project-variant=hd\0' >"$work/bad"
rejected check_backend_variant "$work/bad"

VARIANT=''
read_rs_identity "$work/old" '' '' '' '' ''
[[ -z "$RS_BRANCH" && "$RS_VERSION" == 0.2.0 && "$RS_COMMIT" == 1234567 ]]
read_rs_identity "$work/hh" hh hh-develop "$sha" 0.2.3 hh
[[ "$VARIANT" == hh && "$RS_BRANCH" == hh-develop ]]
rejected bash "$pack" --variant other
rejected bash "$pack" --variant HH

# 新分版、仅在组件中记录类型的监控包和无类型旧包使用同一个校验入口。
printf 'aios-project-variant=hh\0' >"$work/bad"
VARIANT=''
check_package_identity "$work/hh" "$work/empty" '' '' hh hh hh-develop "$sha" 0.2.3
[[ "$VARIANT" == hh && "$RS_BRANCH" == hh-develop ]]
VARIANT=''
check_package_identity "$work/hh" "$work/bad" hh hh hh hh hh-develop "$sha" 0.2.3
[[ "$VARIANT" == hh ]]
rejected check_package_identity "$work/hh" "$work/empty" '' '' hh hh hh-develop "$sha" 0.2.3
VARIANT=''
rejected check_package_identity "$work/hh" "$work/bad" hh hd hh hh hh-develop "$sha" 0.2.3
rejected check_package_identity "$work/hh" "$work/bad" hd hh '' hh hh-develop "$sha" 0.2.3
rejected check_package_identity "$work/hh" "$work/bad" hh hh '' hd hh-develop "$sha" 0.2.3
rejected check_package_identity "$work/hh" "$work/bad" hh hh '' hd,hh hh-develop "$sha" 0.2.3
rejected check_package_identity "$work/hh" "$work/bad" '' '' hh hh develop "$sha" 0.2.3
rejected check_package_identity "$work/hh" "$work/bad" '' '' hh hh hh-develop "$sha" 0.2.4
rejected check_package_identity "$work/hh" "$work/bad" '' '' hh hh hh-develop abc 0.2.3
rejected check_package_identity "$work/hh" "$work/empty" hh hh '' hh hh-develop "$sha" 0.2.3
printf 'aios-project-variant=hd\0' >"$work/bad"
rejected check_package_identity "$work/hh" "$work/bad" '' '' hh hh hh-develop "$sha" 0.2.3
check_package_identity "$work/hd" "$work/bad" hd hd '' hd develop "$sha" 0.2.3
[[ "$VARIANT" == hd && "$RS_BRANCH" == develop ]]
VARIANT=''
check_package_identity "$work/old" "$work/empty" '' '' '' '' '' '' ''
[[ -z "$VARIANT" && -z "$RS_BRANCH" ]]

echo 'Linux rs-server HD / HH variant checks passed'
