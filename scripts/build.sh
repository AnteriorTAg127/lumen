#!/usr/bin/env bash
# ---------------------------------------------------------------------------
# Lumen 发布构建脚本：前端产物 + 单个 release 二进制
#
# 用法：
#   scripts/build.sh                                # 构建宿主平台
#   scripts/build.sh --no-web                       # 复用已有 web/dist
#   scripts/build.sh --target x86_64-unknown-linux-musl
#
# 产物：target/release/lumen（指定 --target 时为
#       target/<triple>/release/lumen，Windows 上带 .exe 后缀）
# ---------------------------------------------------------------------------
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

SKIP_WEB=0
TARGET=""

info() { printf '\033[36m[lumen]\033[0m %s\n' "$*"; }
warn() { printf '\033[33m[lumen]\033[0m %s\n' "$*" >&2; }
die() { printf '\033[31m[lumen]\033[0m %s\n' "$*" >&2; exit 1; }

need() {
  command -v "$1" >/dev/null 2>&1 || die "缺少命令：$1（请先安装）"
}

usage() {
  cat <<'EOF'
用法: scripts/build.sh [--no-web] [--target <triple>]

  --no-web            跳过前端构建，直接使用现有 web/dist
  --target <triple>   指定目标三元组，如 x86_64-unknown-linux-musl、
                      x86_64-pc-windows-msvc（需已安装对应 target 与链接器）
  -h, --help          显示本帮助
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-web) SKIP_WEB=1; shift ;;
    --target|-t)
      [[ $# -ge 2 ]] || die "$1 需要一个目标三元组"
      TARGET="$2"
      shift 2
      ;;
    -h|--help) usage; exit 0 ;;
    *) die "未知参数：$1（-h 查看帮助）" ;;
  esac
done

# ------------------------------- 前端 --------------------------------------
if [[ "$SKIP_WEB" -eq 0 ]]; then
  need pnpm
  info "安装前端依赖…"
  if [[ -f web/pnpm-lock.yaml ]]; then
    pnpm --dir web install --frozen-lockfile
  else
    warn "未找到 web/pnpm-lock.yaml，退回普通安装"
    pnpm --dir web install
  fi
  info "构建前端（web/dist）…"
  # rust-embed 在编译期读取 web/dist，所以这一步必须早于 cargo build
  pnpm --dir web build
else
  [[ -f web/dist/index.html ]] || die "--no-web 需要已有的 web/dist/index.html"
  info "跳过前端构建，复用现有 web/dist"
fi

# ------------------------------- 后端 --------------------------------------
need cargo
CARGO_ARGS=(build --release -p lumen-server)
BIN_DIR="target"
if [[ -n "$TARGET" ]]; then
  CARGO_ARGS+=(--target "$TARGET")
  BIN_DIR="target/$TARGET"
  info "目标平台：$TARGET"
fi

info "编译 lumen-server（release）…"
cargo "${CARGO_ARGS[@]}"

# ------------------------------- 结果 --------------------------------------
BIN="$BIN_DIR/release/lumen"
if [[ ! -f "$BIN" ]]; then
  BIN="$BIN_DIR/release/lumen.exe"
fi
[[ -f "$BIN" ]] || die "找不到构建产物：$BIN_DIR/release/lumen[.exe]"

BYTES="$(wc -c <"$BIN" | tr -d '[:space:]')"
HUMAN="$(awk -v b="$BYTES" 'BEGIN { printf "%.1f MB", b / 1048576 }')"

info "构建完成"
printf '  产物：%s/%s\n' "$ROOT_DIR" "$BIN"
printf '  体积：%s（%s 字节）\n' "$HUMAN" "$BYTES"
printf '  运行：%s/%s --open\n' "$ROOT_DIR" "$BIN"