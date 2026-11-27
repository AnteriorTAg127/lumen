#!/usr/bin/env bash
# 构建 plugins/*/ 里的所有示例插件到 wasm，并把产物拷到各插件的 plugin.toml 指定位置。
#
# 用法：
#   scripts/build-plugins.sh              # 构建全部插件
#   scripts/build-plugins.sh hello        # 只构建 plugins/hello
#
# 需要 wasm32-unknown-unknown target；脚本会自动 rustup target add。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_TRIPLE="wasm32-unknown-unknown"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}/plugins-wasm"
ONLY="${1:-}"

if ! command -v cargo >/dev/null 2>&1; then
  echo "!! 找不到 cargo，请先安装 Rust 工具链" >&2
  exit 1
fi

if command -v rustup >/dev/null 2>&1; then
  if ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET_TRIPLE"; then
    echo ">>> 安装 target $TARGET_TRIPLE"
    rustup target add "$TARGET_TRIPLE"
  fi
else
  echo ">>> 没有 rustup，假定 $TARGET_TRIPLE 已安装"
fi

# 从 TOML 里取第一个匹配键的字符串值（够用，不强依赖 toml 解析器）
toml_str() {
  # $1=文件 $2=键名
  # 允许行尾注释：只取引号之间的内容
  sed -n "s/^[[:space:]]*$2[[:space:]]*=[[:space:]]*\"\\([^\"]*\\)\".*$/\\1/p" "$1" | head -n 1
}

built=0
for dir in "$ROOT"/plugins/*/; do
  [ -d "$dir" ] || continue
  dir="${dir%/}"
  name="$(basename "$dir")"
  if [ -n "$ONLY" ] && [ "$name" != "$ONLY" ]; then
    continue
  fi
  manifest="$dir/plugin.toml"
  crate_manifest="$dir/Cargo.toml"
  if [ ! -f "$manifest" ] || [ ! -f "$crate_manifest" ]; then
    echo ">>> 跳过 $name（缺少 plugin.toml 或 Cargo.toml）"
    continue
  fi

  wasm_rel="$(toml_str "$manifest" wasm)"
  if [ -z "$wasm_rel" ]; then
    echo "!! $manifest 没有声明 wasm = \"...\"" >&2
    exit 1
  fi
  crate_name="$(toml_str "$crate_manifest" name | tr '-' '_')"
  if [ -z "$crate_name" ]; then
    echo "!! $crate_manifest 没有 package.name" >&2
    exit 1
  fi

  echo ">>> 构建插件 $name（$crate_name）"
  ( cd "$dir" && cargo build --release --target "$TARGET_TRIPLE" --target-dir "$TARGET_DIR" )

  artifact="$TARGET_DIR/$TARGET_TRIPLE/release/$crate_name.wasm"
  if [ ! -f "$artifact" ]; then
    echo "!! 构建完成但找不到 $artifact" >&2
    exit 1
  fi
  cp "$artifact" "$dir/$wasm_rel"
  size=$(wc -c <"$dir/$wasm_rel" | tr -d ' ')
  echo "    -> plugins/$name/$wasm_rel（$size 字节）"
  built=$((built + 1))
done

if [ "$built" -eq 0 ]; then
  echo "!! 没有构建任何插件（检查 plugins/ 目录或参数 '$ONLY'）" >&2
  exit 1
fi
echo ">>> 完成：$built 个插件"
