#!/usr/bin/env bash
# 提交前扫描「高熵字符串 / 常见密钥前缀」。默认扫暂存区新增行，--all 扫整棵工作树。
#
# 用法：
#   bash scripts/check-secrets.sh            # 只扫暂存的新增行（pre-commit 用）
#   bash scripts/check-secrets.sh --all      # 扫工作树里所有被跟踪的文本文件
#
# 命中就打印 file:line 与打码后的片段并以 1 退出；放行写进 ALLOW_LITERALS / ALLOW_FILES。
set -uo pipefail

PY=${PYTHON:-python3}
ALL=0
[ "${1:-}" = "--all" ] && ALL=1

$PY - "$ALL" <<'PY'
import math
import re
import subprocess
import sys

all_mode = sys.argv[1] == "1"

# 明确不是密钥的测试夹具/占位符：出现这些子串的行直接跳过
ALLOW_LITERALS = (
    "sk-demo", "sk-cli", "sk-smoke", "sk-ui-1234", "sk-e2e-secret", "sk-bad-key",
    "sk-live-abcdef123456", "sk-live-secret", "sk-test", "sk-xxx", "sk-ant-xxx", "sk-placeholder", "example", "EXAMPLE",
    "placeholder", "PLACEHOLDER", "xxxxxxxx", "••••", "<your", "YOUR_KEY",
)
ALLOW_FILES = (
    "pnpm-lock.yaml", "Cargo.lock", "package-lock.json", "web/pnpm-lock.yaml",
    "docs/API.md", "scripts/smoke.sh", "scripts/e2e-web.sh", "scripts/e2e-web.mjs",
    "scripts/check-secrets.sh", ".githooks/pre-commit",
)

PATTERNS = [
    ("OpenAI/Anthropic 风格密钥", re.compile(r"\bsk-[A-Za-z0-9][A-Za-z0-9_-]{15,}")),
    ("GitHub token", re.compile(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}")),
    ("GitHub fine-grained token", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}")),
    ("AWS Access Key", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("Slack token", re.compile(r"\bxox[baprs]-[A-Za-z0-9-]{10,}")),
    ("Google API key", re.compile(r"\bAIza[0-9A-Za-z_-]{35}\b")),
    ("私钥块", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")),
    ("Bearer 头里的长令牌", re.compile(r"Bearer\s+[A-Za-z0-9._-]{24,}")),
    ("JWT", re.compile(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}")),
]

TOKEN = re.compile(r"[A-Za-z0-9+/=_-]{24,}")


def entropy(text: str) -> float:
    counts = {}
    for ch in text:
        counts[ch] = counts.get(ch, 0) + 1
    total = len(text)
    return -sum(c / total * math.log2(c / total) for c in counts.values())


def redact(text: str) -> str:
    text = text.strip()
    return text if len(text) <= 12 else f"{text[:6]}…{text[-4:]}"


def staged_lines():
    diff = subprocess.run(
        ["git", "diff", "--cached", "--unified=0", "--no-color", "--diff-filter=ACMR"],
        capture_output=True, text=True, check=False,
    ).stdout
    path = None
    new_line = 0
    for line in diff.splitlines():
        if line.startswith("+++ b/"):
            path = line[6:]
        elif line.startswith("@@ "):
            m = re.search(r"\+(\d+)", line)
            new_line = int(m.group(1)) if m else 0
        elif line.startswith("+") and not line.startswith("+++"):
            yield path or "?", new_line, line[1:]
            new_line += 1


def tracked_text_files():
    out = subprocess.run(["git", "ls-files", "-z"], capture_output=True, check=False).stdout
    for raw in out.split(b"\0"):
        if not raw:
            continue
        path = raw.decode("utf-8", "replace")
        try:
            with open(path, "rb") as fh:
                chunk = fh.read(400_000)
        except OSError:
            continue
        if b"\0" in chunk[:8192]:
            continue
        if any(path.endswith(x) or path == x for x in ALLOW_FILES):
            continue
        for number, line in enumerate(chunk.decode("utf-8", "replace").splitlines(), 1):
            yield path, number, line


hits = []
for path, number, line in (tracked_text_files() if all_mode else staged_lines()):
    if not line.strip() or any(a in line for a in ALLOW_LITERALS):
        continue
    if any(path.endswith(x) for x in ALLOW_FILES):
        continue
    reason = None
    for label, pattern in PATTERNS:
        m = pattern.search(line)
        if m:
            reason = f"{label}：{redact(m.group(0))}"
            break
    if reason is None:
        for token in TOKEN.findall(line):
            # 跳过路径、十六进制哈希、全小写工具链名这类天然「高熵」但无害的串
            if "/" in token or "\\" in token:
                continue
            core = token.replace("-", "").replace("_", "")
            has_upper = any(c.isupper() for c in core)
            has_lower = any(c.islower() for c in core)
            digits = sum(c.isdigit() for c in core)
            if digits < 6 or not (has_upper and has_lower):
                continue
            if re.fullmatch(r"[0-9a-fA-F]+", core):
                continue
            if entropy(token) >= 4.3:
                reason = f"高熵字符串（{entropy(token):.2f} bit/char，长度 {len(token)}）：{redact(token)}"
                break
    if reason:
        hits.append((path, number, reason, line.strip()[:160]))

if not hits:
    print("✓ 没有发现疑似密钥")
    sys.exit(0)

print("✗ 发现疑似密钥/高熵字符串，已阻止本次提交：")
for path, number, reason, line in hits:
    print(f"  {path}:{number}  {reason}")
    print(f"      {line}")
print()
print("确实不是密钥（测试夹具/占位符）→ 把该字面量加进 scripts/check-secrets.sh 的 ALLOW_LITERALS；")
print("确实误报 → 用 `git commit --no-verify` 并在此后补一条 allowlist 提交。")
sys.exit(1)
PY
