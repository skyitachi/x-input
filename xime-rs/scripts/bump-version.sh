#!/bin/sh
# 把 Cargo.toml 里 [package] 的版本号往上抬一位，并把新版本号打到 stdout。
#
#   sh scripts/bump-version.sh             # 0.3.10 -> 0.3.11（patch +1，默认）
#   sh scripts/bump-version.sh --minor     # 0.3.11 -> 0.4.0 （功能更新用它）
#   sh scripts/bump-version.sh --major     # 0.4.0  -> 1.0.0
#   sh scripts/bump-version.sh --dry-run   # 只打印下一个版本号，不动文件
#   sh scripts/bump-version.sh --minor -n  # 组合着用
#
# 只改 [package] 段里那一行 version，注释、依赖、其它表原样保留。
# 版本跟代码提交走：默认构建（build.sh）只读取 Cargo.toml、不自增；
# 只有 ./build.sh --bump 会调用本脚本。改完记得把 Cargo.toml 一并提交。
#
# 抬哪一位看改动性质：
#   patch —— 修 bug、改文案、内部整理，行为不变
#   minor —— 加了用户能感知到的功能 / 改了对外的默认行为（0.3.x -> 0.4.0）
#   major —— 协议或配置格式不兼容
#
# 一个版本号同时决定四处：
#   二进制里的 CARGO_PKG_VERSION（src/main.rs 用 env! 取）
#   deb 文件名        dist/xime_<ver>_amd64.deb
#   Arch 包 pkgver    dist/xime-<ver>-1-x86_64.pkg.tar.zst
#   IBus 组件 <version>（打包时从 Cargo.toml 注入）
set -eu
cd "$(dirname "$0")/.."

dry=0
part=patch
for a in "$@"; do
    case "$a" in
        -n|--dry-run) dry=1 ;;
        --patch) part=patch ;;
        --minor) part=minor ;;
        --major) part=major ;;
        -h|--help)
            sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "用法: $0 [--patch|--minor|--major] [--dry-run]" >&2
            exit 2
            ;;
    esac
done

cur=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n1)
[ -n "$cur" ] || { echo "Cargo.toml 里没找到 version = \"...\"" >&2; exit 1; }

case "$cur" in
    *.*.*) : ;;
    *) echo "版本号不是 MAJOR.MINOR.PATCH 形式：$cur" >&2; exit 1 ;;
esac

major=${cur%%.*}
rest=${cur#*.}
minor=${rest%%.*}
patch=${rest#*.}

case "$major$minor$patch" in
    *[!0-9]*) echo "版本号里有非数字段：$cur" >&2; exit 1 ;;
esac

# 去掉前导零：$((08 + 1)) 在某些 shell 里会按八进制解析
znum() { n=$(printf '%s' "$1" | sed 's/^0*//'); [ -n "$n" ] || n=0; printf '%s' "$n"; }
patch=$(znum "$patch")

case "$part" in
    patch) new="$major.$minor.$((patch + 1))" ;;
    minor) new="$major.$(( $(znum "$minor") + 1 )).0" ;;
    major) new="$(( $(znum "$major") + 1 )).0.0" ;;
    *) echo "内部错误：未知的进位位 $part" >&2; exit 1 ;;
esac

if [ "$dry" = 1 ]; then
    printf '%s\n' "$new"
    exit 0
fi

# 用 awk 状态机只在 [package] 段内替换，避免误改依赖里的 version =
mkdir -p build
tmp="build/.Cargo.toml.$$"
awk -v v="$new" '
    /^\[/ { in_pkg = ($0 == "[package]") }
    !hit && in_pkg && /^version[ \t]*=/ {
        sub(/"[^"]*"/, "\"" v "\"")
        hit = 1
    }
    { print }
' Cargo.toml > "$tmp"

grep -q "^version = \"$new\"$" "$tmp" || {
    echo "改写 Cargo.toml 失败（未找到 version 行）" >&2
    exit 1
}

cat "$tmp" > Cargo.toml
: > "$tmp"

printf '%s\n' "$new"
