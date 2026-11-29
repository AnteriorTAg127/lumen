#!/usr/bin/env bash
# 构建目录体积守卫：默认只报告，`--enforce` 才按「省事度」从便宜到昂贵回收。
#
# 为什么需要它：target/debug 曾两次涨到 40 G 以上把机器拖垮。根因不是编译产物本身，
# 而是两个会重复堆积的目录：
#   1) target/debug/incremental —— 增量编译的中间态，删了只影响下一次增量编译速度；
#   2) target/debug/build/<pkg>/<unit-hash>/out/ —— cargo 1.100 起把**集成测试的可执行
#      文件**放在这里，每次 unit hash 变化就多一份（单个 455 MB），是最肥的一堆。
# 所以回收顺序固定为：测试二进制副本 → incremental → 无人引用的大 out 目录 → 按 crate
# `cargo clean -p`；**永远不删 target/release**（发布产物要留着给用户跑）。
#
# 用法：
#   scripts/target-budget.sh                 # 报告占用与超预算情况
#   scripts/target-budget.sh --enforce       # 超预算时按上面的顺序回收
#   BUDGET_GIB=24 scripts/target-budget.sh   # 临时改预算
set -u

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUDGET_GIB="${BUDGET_GIB:-32}"
ENFORCE=0
[ "${1:-}" = "--enforce" ] && ENFORCE=1

# GNU du 支持 --bytes 更好算，但那不是 POSIX；这里用 -sk（KB）再换算。
size_kib() { du -sk "$1" 2>/dev/null | awk '{print $1}'; }
to_gib() { awk -v k="$1" 'BEGIN { printf "%.1f", k / 1048576 }'; }

TARGET="$ROOT/target"
if [ ! -d "$TARGET" ]; then
  echo "没有 target 目录（还没编译过）：$TARGET"
  exit 0
fi

total_kib="$(size_kib "$TARGET")"
budget_kib=$((BUDGET_GIB * 1048576))

echo "target 体积：$(to_gib "$total_kib") GiB（预算 ${BUDGET_GIB} GiB）"
echo "--- 分项 ---"
for sub in debug release; do
  [ -d "$TARGET/$sub" ] || continue
  printf '  %-8s %8s GiB\n' "$sub" "$(to_gib "$(size_kib "$TARGET/$sub")")"
done
[ -d "$TARGET/debug/incremental" ] && printf '  %-8s %8s GiB\n' "incremental" "$(to_gib "$(size_kib "$TARGET/debug/incremental")")"
if [ -d "$TARGET/debug/build" ]; then
  printf '  %-8s %8s GiB\n' "build" "$(to_gib "$(size_kib "$TARGET/debug/build")")"
  echo "--- build/out 最大的 5 个 ---"
  find "$TARGET/debug/build" -maxdepth 5 -path "*/out/*" -type f -size +10M -printf '%s %p\n' 2>/dev/null \
    | sort -rn | head -5 \
    | awk '{ printf "  %6.0f MB  %s\n", $1/1048576, $2 }'
fi

if [ "$total_kib" -le "$budget_kib" ]; then
  echo "在预算内，无需处理。"
  exit 0
fi

over_gib="$(to_gib $((total_kib - budget_kib)))"
echo "超出预算 ${over_gib} GiB。"
if [ "$ENFORCE" -ne 1 ]; then
  echo "（只报告。要回收请加 --enforce）"
  exit 1
fi

# 第一刀：测试可执行文件副本（最肥、且随时能重建）
find "$TARGET/debug/build" -maxdepth 5 -path "*/lumen-*/out/*" -type f -size +10M -delete 2>/dev/null
echo "已删 build/out 里的测试二进制副本 → $(to_gib "$(size_kib "$TARGET")") GiB"

# 第二刀：增量编译中间态
if [ "$(size_kib "$TARGET")" -gt "$budget_kib" ] && [ -d "$TARGET/debug/incremental" ]; then
  rm -rf "$TARGET/debug/incremental"
  echo "已删 incremental → $(to_gib "$(size_kib "$TARGET")") GiB"
fi

# 第三刀：按 crate 清 debug 产物（release 不动）
if [ "$(size_kib "$TARGET")" -gt "$budget_kib" ]; then
  ( cd "$ROOT" && cargo clean --profile dev >/dev/null 2>&1 )
  echo "已 cargo clean --profile dev → $(to_gib "$(size_kib "$TARGET")") GiB"
fi

final_kib="$(size_kib "$TARGET")"
if [ "$final_kib" -gt "$budget_kib" ]; then
  echo "仍在预算外（$(to_gib "$final_kib") GiB）：target/release 是发布产物，按约定不动；必要时手动缩小它。"
  exit 2
fi
echo "已回到预算内：$(to_gib "$final_kib") GiB。"