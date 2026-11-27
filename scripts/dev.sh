#!/usr/bin/env bash
# ---------------------------------------------------------------------------
# Lumen 开发启动脚本
#
# 用法：
#   scripts/dev.sh                   # web/dist 缺失时先构建前端，再 cargo run
#   scripts/dev.sh --no-web          # 跳过前端构建，直接启动后端
#   scripts/dev.sh --port 8080       # 其余参数原样透传给 lumen-server
#
# 说明：lumen-webui 用 rust-embed 在**编译期**读取 web/dist，前端产物必须先于
#       cargo 编译存在；只改 Rust 代码时用 --no-web 可以省掉一次前端构建。
# ---------------------------------------------------------------------------
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

SKIP_WEB=0
SERVER_ARGS=()

info() { printf '\033[36m[lumen]\033[0m %s\n' "$*"; }
warn() { printf '\033[33m[lumen]\033[0m %s\n' "$*" >&2; }
die() { printf '\033[31m[lumen]\033[0m %s\n' "$*" >&2; exit 1; }

need() {
  command -v "$1" >/dev/null 2>&1 || die "缺少命令：$1（请先安装）"
}

usage() {
  cat <<'EOF'
用法: scripts/dev.sh [--no-web] [lumen-server 参数...]

  --no-web      跳过前端构建，直接启动后端（需要已有 web/dist/index.html）
  -h, --help    显示本帮助

其余参数原样传给 lumen-server，例如：
  scripts/dev.sh --port 8080 --open
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-web) SKIP_WEB=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) SERVER_ARGS+=("$1"); shift ;;
  esac
done

# ------------------------------- 前端 --------------------------------------
if [[ "$SKIP_WEB" -eq 0 ]]; then
  if [[ -f web/dist/index.html ]]; then
    info "web/dist 已存在，跳过前端构建（需要重建请运行 pnpm --dir web build）"
  else
    need pnpm
    info "安装前端依赖…"
    if [[ -f web/pnpm-lock.yaml ]]; then
      pnpm --dir web install --frozen-lockfile
    else
      warn "未找到 web/pnpm-lock.yaml，退回普通安装"
      pnpm --dir web install
    fi
    info "构建前端…"
    pnpm --dir web build
  fi
elif [[ ! -f web/dist/index.html ]]; then
  die "--no-web 需要已有的 web/dist/index.html；请先运行 pnpm --dir web build"
fi

# ------------------------------- 后端 --------------------------------------
need cargo
info "启动 lumen-server（cargo run，Ctrl+C 退出）"
# 空数组在 set -u 下要这样展开，兼容 bash 4.3 及更早版本
exec cargo run -p lumen-server -- ${SERVER_ARGS[@]+"${SERVER_ARGS[@]}"}