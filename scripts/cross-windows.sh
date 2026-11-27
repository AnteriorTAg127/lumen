#!/usr/bin/env bash
# 在 Linux 上交叉编译 Windows（x86_64-pc-windows-gnu）可执行文件。
#
# 与官方发布矩阵的区别：release.yml 在 windows-latest 上用 MSVC 产出正式包；
# 这个脚本让你在 Linux 一台机器上也能得到一个能跑的 lumen.exe，便于快速验证。
#
# 依赖：
#   sudo apt install mingw-w64            # 或 dnf install mingw64-gcc
#   rustup target add x86_64-pc-windows-gnu
#
# 用法：
#   scripts/cross-windows.sh              # release 构建
#   scripts/cross-windows.sh debug        # debug 构建
set -euo pipefail

cd "$(dirname "$0")/.."

PROFILE="${1:-release}"
CC_BIN="${CC_BIN:-x86_64-w64-mingw32-gcc}"

if ! command -v "$CC_BIN" >/dev/null 2>&1; then
  echo "缺少 Windows 交叉工具链：找不到 $CC_BIN" >&2
  echo "Ubuntu/Debian: sudo apt install mingw-w64" >&2
  echo "Fedora:        sudo dnf install mingw64-gcc" >&2
  echo "也可以用 CC_BIN=/path/to/x86_64-w64-mingw32-gcc 指定自备工具链。" >&2
  exit 1
fi
if ! rustup target list --installed | grep -qx x86_64-pc-windows-gnu; then
  echo "==> 安装 Rust 标准库 x86_64-pc-windows-gnu"
  rustup target add x86_64-pc-windows-gnu
fi

# 前端必须先构建：lumen-webui 在编译期通过 rust-embed 读取 web/dist。
if [ ! -f web/dist/index.html ]; then
  echo "==> 构建前端（web/dist）"
  if [ -f web/pnpm-lock.yaml ]; then
    pnpm --dir web install --frozen-lockfile
  else
    pnpm --dir web install
  fi
  pnpm --dir web build
fi

export CC_x86_64_pc_windows_gnu="$CC_BIN"
export AR_x86_64_pc_windows_gnu="$(command -v x86_64-w64-mingw32-ar || echo x86_64-w64-mingw32-ar)"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$CC_BIN"

if [ "$PROFILE" = "release" ]; then
  cargo build --release -p lumen-server --target x86_64-pc-windows-gnu
  OUT="target/x86_64-pc-windows-gnu/release/lumen.exe"
else
  cargo build -p lumen-server --target x86_64-pc-windows-gnu
  OUT="target/x86_64-pc-windows-gnu/debug/lumen.exe"
fi

echo
echo "==> 产物：$OUT"
ls -lh "$OUT"
file "$OUT" 2>/dev/null || true
echo
echo "把 lumen.exe 拷到 Windows 上直接运行即可；数据目录默认 %USERPROFILE%\\.lumen。"
