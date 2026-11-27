#!/usr/bin/env bash
# ---------------------------------------------------------------------------
# Lumen 发布脚本：校验版本号 → 创建**本地** annotated tag → 提示 push
#
# 用法：
#   scripts/release.sh 0.2.0
#
# 注意：本脚本不会执行 git push，推送由你确认后手动完成：
#   git push origin v0.2.0
# 推送后 GitHub Actions（.github/workflows/release.yml）会自动构建并上传产物。
# ---------------------------------------------------------------------------
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

info() { printf '\033[36m[lumen]\033[0m %s\n' "$*"; }
warn() { printf '\033[33m[lumen]\033[0m %s\n' "$*" >&2; }
die() { printf '\033[31m[lumen]\033[0m %s\n' "$*" >&2; exit 1; }

usage() {
  cat <<'EOF'
用法: scripts/release.sh <版本号>

  版本号格式：0.2.0 / 1.0.0-rc.1（可带前导 v，脚本会自动去掉）
  示例：scripts/release.sh 0.2.0

脚本只创建本地 tag vX.Y.Z，不会 push。
EOF
}

VERSION="${1:-}"
[[ -n "$VERSION" ]] || { usage; die "缺少版本号"; }
[[ $# -le 1 ]] || die "参数过多：$*（版本号请用引号包住）"

# 允许写成 v0.2.0，统一去掉前缀
VERSION="${VERSION#v}"

# 语义化版本校验（主版本.次版本.修订号，可带 -rc.1 之类预发布后缀）
if ! [[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$ ]]; then
  die "版本号不合法：$VERSION（期望 0.2.0 或 1.0.0-rc.1 这类形式）"
fi
TAG="v$VERSION"

# ------------------------------- 环境校验 ----------------------------------
command -v git >/dev/null 2>&1 || die "缺少命令：git"
git rev-parse --is-inside-work-tree >/dev/null 2>&1 || die "当前目录不是 git 仓库，无法打 tag"

if git rev-parse -q --verify "refs/tags/$TAG" >/dev/null 2>&1; then
  die "tag 已存在：$TAG（如需重打：git tag -d $TAG）"
fi

# Cargo.toml 里的 workspace 版本应与 tag 保持一致，否则产物版本会误导用户
CARGO_VERSION="$(awk -F'"' '/^\[workspace\.package\]/ { f = 1 } f && /^version = / { print $2; exit }' Cargo.toml)"
if [[ -n "$CARGO_VERSION" && "$CARGO_VERSION" != "$VERSION" ]]; then
  warn "Cargo.toml 的 workspace 版本是 $CARGO_VERSION，与 $VERSION 不一致"
  warn "建议先更新根 Cargo.toml 的 [workspace.package] version 再打 tag"
fi

if [[ -n "$(git status --porcelain)" ]]; then
  warn "工作区有未提交的改动，tag 会指向当前 HEAD，请确认这是你要发布的提交"
fi

# 版本号还要符合 semver，供 tag 注释使用
info "HEAD：$(git rev-parse --short HEAD) $(git log -1 --pretty=%s)"

# ------------------------------- 打 tag ------------------------------------
git tag -a "$TAG" -m "Lumen $TAG"
info "已创建本地 tag：$TAG"

# ------------------------------- 后续步骤 ----------------------------------
cat <<EOF

下一步（脚本不会替你推送）：
  git push origin $TAG

推送后 CI 会：
  1. 构建前端 web/dist
  2. 交叉构建 Linux (gnu) / Windows (msvc) 二进制并内嵌前端
  3. 打包 lumen-$VERSION-x86_64-linux.tar.gz、lumen-$VERSION-x86_64-windows.zip
  4. 上传到 GitHub Release

如需撤销：git tag -d $TAG
EOF