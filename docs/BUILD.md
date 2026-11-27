# 构建与发布

本文覆盖三件事：**本地怎么把 Lumen 编出来**、**怎么交叉编译出另一个平台的可执行文件**、**发布产物是怎么打包的**。CI 的实际行为见 `.github/workflows/ci.yml` 与 `.github/workflows/release.yml`，两者与本文步骤保持一致。

---

## 1. 前置依赖

| 依赖 | 版本 | 用途 | 安装 |
| --- | --- | --- | --- |
| Rust | **1.85+**（workspace `rust-version`） | 编译全部 crate | `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \| sh` |
| C 编译器 | — | `rusqlite` 的 `bundled` 特性要编译 SQLite 的 C 源码 | Linux：`apt install build-essential`；Windows：见下 |
| Node.js | **20+** | 构建前端 | 官网安装包或 `nvm` |
| pnpm | **9+** | 前端包管理 | `npm i -g pnpm` 或 `corepack enable pnpm` |
| MSVC Build Tools | VS 2022 "使用 C++ 的桌面开发" | Windows 上的默认工具链（`x86_64-pc-windows-msvc`） | Visual Studio Installer |
| Git | 任意较新版本 | 拉代码、打 tag | 系统包管理器 |

可选，仅在本次构建需要时才装：

| 依赖 | 用途 |
| --- | --- |
| `musl-tools`（提供 `musl-gcc`）/ `cross` / `cargo-zigbuild` | 构建 `x86_64-unknown-linux-musl` 静态二进制 |
| `wasm32-unknown-unknown` target | 构建 WASM 插件 |
| Docker | 使用 `cross` 交叉编译（它靠容器提供工具链） |

> **关键前提**：`lumen-webui` 用 `rust-embed` 在**编译期**把 `web/dist` 打进二进制。`web/dist` 被 `.gitignore` 忽略，所以全新 clone 之后**必须先构建前端**，否则 `cargo build` 会直接失败。

---

## 2. 构建顺序：先前端，后 Rust

```
web/ 源码 ──pnpm build──▶ web/dist ──rust-embed（编译期）──▶ lumen 二进制
```

- `web/dist` 缺失 → 编译报错，不是运行时 404
- 改了 `web/` 却只跑 `cargo build` → 二进制里还是旧前端；必须重新 `pnpm --dir web build`（增量构建会因嵌入内容变化重新编译 `lumen-webui`）
- 开发期想要热更新，请另开 `pnpm --dir web dev`（Vite 把 `/api` 代理到 `127.0.0.1:7787`），别依赖 cargo 重建

---

## 3. 本地构建

### Linux / macOS

```bash
# 1) 前端
pnpm --dir web install --frozen-lockfile   # 无 lockfile 时去掉 --frozen-lockfile
pnpm --dir web build

# 2) 后端（release）
cargo build --release -p lumen-server

# 3) 运行
./target/release/lumen --open
```

等价的脚本（会自动处理前端与产物路径打印）：

```bash
scripts/build.sh                  # 构建 + 打印二进制绝对路径与体积
scripts/build.sh --target x86_64-unknown-linux-musl
scripts/dev.sh                    # 开发模式：缺 web/dist 就先构建，然后 cargo run
scripts/dev.sh --no-web           # 跳过前端，直接 cargo run
```

### Windows（PowerShell）

```powershell
pnpm --dir web install --frozen-lockfile
pnpm --dir web build
cargo build --release -p lumen-server
.\target\release\lumen.exe --open
```

脚本版本：`.\scripts\build.ps1`、`.\scripts\dev.ps1`。

### 产物位置

| 场景 | 路径 |
| --- | --- |
| 本机构建 | `target/release/lumen`（Windows：`target\release\lumen.exe`） |
| 指定 `--target` | `target/<三元组>/release/lumen[.exe]` |
| 插件 | `plugins/<name>/target/wasm32-unknown-unknown/release/<crate>.wasm` |

`target/`、`web/dist`、`web/node_modules` 都在 `.gitignore` 里，别提交。

### 关于 `--release`

必须用 release：`wasmi` 是解释器，debug 构建下插件调用和工具循环会慢一个数量级；`rusqlite`、`rustls` 同理。

---

## 4. 体积说明

- 单个二进制大约 **20–50 MB**。实测：`x86_64-unknown-linux-gnu` release 构建 0.4.0 为 **35 MB**（`[profile.release] strip = true`；0.3.0 未 strip 时 32 MB、开启成本与可靠性后未 strip 为 49 MB），主要来自 `wasmi` 解释器、内嵌 SQLite、`reqwest`+`rustls`（含根证书）以及内嵌的前端资源
- 前端 `web/dist` 已打进二进制（本项目当前约 470 KB JS + 30 KB CSS），分发时只需要那一个可执行文件
- 仓库当前**没有**自定义 `[profile.release]`。想更小可以在根 `Cargo.toml` 里加：

  ```toml
  [profile.release]
  lto = "thin"
  codegen-units = 1
  strip = true
  panic = "abort"   # 慎用：会去掉 unwind，影响依赖 panic 捕获的场景
  ```

  这是可选的优化，会明显拉长编译时间，且需要重新验证行为，因此默认没开。

---

## 5. 交叉编译

### 目标与本机要求

| 目标三元组 | 平台 | 从哪台机器构建 | 说明 |
| --- | --- | --- | --- |
| `x86_64-unknown-linux-gnu` | Linux（glibc） | Linux | 最省事；产物的最低 glibc 版本取决于构建机的 glibc |
| `x86_64-unknown-linux-musl` | Linux（静态） | Linux | 需要 musl 工具链；产物可在 Alpine、老发行版上直接跑 |
| `x86_64-pc-windows-msvc` | Windows | Windows | 需要 MSVC 工具链（`link.exe`） |

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --release -p lumen-server --target x86_64-unknown-linux-musl
```

### 为什么 musl 需要 `cross` 或 `cargo-zigbuild`

`rustup target add` 只装 **Rust 标准库**，不装链接器。musl 目标需要一套针对 musl 的 C 工具链来链接最终产物（rustls 与 SQLite 都要过 linker），而大多数发行版默认只有 glibc 的 `cc`。三种解法：

1. **`musl-tools`**（CI 用这个）：`apt install musl-tools`，然后设置

   ```bash
   export CC_x86_64_unknown_linux_musl=musl-gcc
   export AR_x86_64_unknown_linux_musl=ar
   cargo build --release -p lumen-server --target x86_64-unknown-linux-musl
   ```

2. **`cross`**（基于 Docker，工具链最省心）：

   ```bash
   cargo install cross --git https://github.com/cross-rs/cross
   cross build --release -p lumen-server --target x86_64-unknown-linux-musl
   ```

3. **`cargo-zigbuild`**（用 zig 自带的 clang 当 linker，不需要容器）：

   ```bash
   pip install ziglang && cargo install cargo-zigbuild
   cargo zigbuild --release -p lumen-server --target x86_64-unknown-linux-musl
   ```

### 在 Linux 上编出 Windows 可执行文件（已实测）

`x86_64-pc-windows-gnu` 目标 + MinGW-w64 就能在 Linux 上直接产出 `.exe`，不需要 Windows 机器：

```bash
sudo apt install mingw-w64                 # 提供 x86_64-w64-mingw32-gcc / -ar / -dlltool / -windres
rustup target add x86_64-pc-windows-gnu
scripts/cross-windows.sh                   # 内部设置 CC/AR/LINKER，并先构建前端
#   -> target/x86_64-pc-windows-gnu/release/lumen.exe
```

实测结果（Linux x86-64 → `x86_64-pc-windows-gnu`）：

| 项 | 结果 |
| --- | --- |
| debug 产物 | `lumen.exe` 363 MB，`PE32+ executable for MS Windows 5.02 (console), x86-64` |
| release 产物 | **40 MB**，`PE32+ ... (console), x86-64 (stripped to external PDB)` |
| 动态依赖 | 只依赖系统 DLL（`KERNEL32`、`WS2_32`、`bcrypt`、`crypt32`、`ntdll`、`msvcrt`、`combase`、`ADVAPI32`、`USERENV`、`shell32`），**没有** `libgcc_s_seh-1.dll` / `libwinpthread-1.dll`，拷过去就能跑 |
| 内嵌前端 | 产物里能 grep 到 `assets/index-*.js`，说明 rust-embed 在交叉编译时同样打进了 `web/dist` |
| 插件 | `.wasm` 与平台无关，Linux 编的插件 Windows 版可直接加载 |

注意：

- MinGW 产物链接 `msvcrt.dll`，与官方 MSVC 产物行为**不完全一致**（异常、CRT 细节、路径分隔符处理），发布矩阵仍然只发 `msvc` 包
- 交叉构建同样要求 `web/dist` 已存在：rust-embed 在**编译期**读目录，脚本里已处理
- 走 `x86_64-pc-windows-msvc` 反而**不能**在 Linux 上编：链接需要 `link.exe` + Windows SDK；`ring`/`aws-lc-sys`/`libsqlite3-sys` 的构建脚本会在没有 MSVC 工具链时直接失败（`failed to run custom build command for ring v0.17.14`）

### Windows 上不能直接编 Linux

`x86_64-pc-windows-msvc` 的工具链只产出 PE/COFF，不产出 ELF。想让 Windows 机器出 Linux 二进制，只能：

- 用 **WSL2** 里的 Linux 工具链（本质还是在 Linux 上编）
- 用 **Docker / `cross`**
- 交给 **CI**（`ubuntu-latest`）

反方向可以：Linux 上用 `x86_64-pc-windows-gnu` 编出 `.exe`，但它走 MinGW、依赖 mingw 运行时 DLL，和官方 `msvc` 产物行为不完全一致，**不在发布矩阵里**，只适合临时验证。

### 为什么这个项目交叉编译不难

- **rustls**：TLS 是纯 Rust 实现，不需要 OpenSSL/系统 CA 库
- **rusqlite `bundled`**：SQLite 随 crate 编译，不需要目标系统的 `libsqlite3`（但仍需要 C 编译器）
- **wasmi**：纯 Rust 解释器，无 JIT、无平台汇编
- **前端内嵌**：没有运行时静态资源路径问题

### 插件与目标平台无关

`wasm32-unknown-unknown` 产物是平台无关的字节码。在任意一台机器上构建一次，Linux 与 Windows 的 Lumen 都能加载同一份 `.wasm`。

---

## 6. 构建 WASM 插件

```bash
# 官方脚本：内部会检查并 rustup target add，然后把产物按 plugin.toml 拷回插件目录
scripts/build-plugins.sh          # 构建 plugins/* 全部插件
scripts/build-plugins.sh hello    # 只构建 plugins/hello
#   -> plugins/hello/hello.wasm（约 127 KB）
```

手动等价（不经过脚本）：

```bash
rustup target add wasm32-unknown-unknown
cd plugins/hello
cargo build --release --target wasm32-unknown-unknown --target-dir ../../target/plugins-wasm
# 产物：target/plugins-wasm/wasm32-unknown-unknown/release/lumen_plugin_hello.wasm
cp ../../target/plugins-wasm/wasm32-unknown-unknown/release/lumen_plugin_hello.wasm hello.wasm
```

要点：

- `plugins/*` 被根 `Cargo.toml` 的 `exclude` 排除，每个插件是**独立 crate**（自带空 `[workspace]`），`cargo build --workspace` 不会带上它们，插件构建也不影响主 workspace
- 脚本用 `--target-dir target/plugins-wasm`（`CARGO_TARGET_DIR` 存在时以其为准）把中间产物统一收口，避免每个插件各建一份 `target/`；不用脚本、直接 `cargo build` 时产物在 `plugins/<name>/target/wasm32-unknown-unknown/release/`
- 插件包必须 `crate-type = ["cdylib"]`，否则不会导出 `lumen_alloc` / `lumen_invoke`
- 复制出来的文件名要和 `plugin.toml` 里的 `wasm` 字段一致，然后整个目录放到 `<数据目录>/plugins/<id>/`
- `plugins/**/*.wasm` 在 `.gitignore` 里，全新 clone 后要先跑一次构建脚本
- 改了插件只需要重建 wasm 并重启 Lumen，不用重编主程序
- 运行时限制（硬限制，超限报错）：单次返回值 512 KiB、单次入参 1 MiB、wasm 文件 32 MiB、guest 内存 64 MiB、每次调用 2 亿燃料、8 秒软超时 + 8.5 秒硬超时、HTTP 响应体 1 MiB

---

## 7. 发布流程

```bash
scripts/release.sh 0.2.0     # 校验版本号、检查 tag 是否已存在、创建本地 tag v0.2.0
git push origin v0.2.0       # 只提示，脚本不会替你 push
```

推 tag 后 `release.yml` 触发，产物：

| 平台 | 文件 | 内容 |
| --- | --- | --- |
| Linux glibc | `lumen-<版本>-x86_64-linux.tar.gz` | `lumen`、`README.md`、`LICENSE` |
| Linux musl（实验性） | `lumen-<版本>-x86_64-linux-musl.tar.gz` | 同上 |
| Windows | `lumen-<版本>-x86_64-windows.zip` | `lumen.exe`、`README.md`、`LICENSE` |

手动打包（与 CI 等价）：

```bash
VERSION=0.2.0
mkdir -p dist/lumen-$VERSION
cp target/x86_64-unknown-linux-gnu/release/lumen README.md LICENSE dist/lumen-$VERSION/
tar -C dist -czf lumen-$VERSION-x86_64-linux.tar.gz lumen-$VERSION
```

```powershell
$Version = "0.2.0"
New-Item -ItemType Directory -Force dist\lumen-$Version | Out-Null
Copy-Item target\x86_64-pc-windows-msvc\release\lumen.exe, README.md, LICENSE dist\lumen-$Version
Compress-Archive -Path dist\lumen-$Version -DestinationPath "lumen-$Version-x86_64-windows.zip" -Force
```

注意：

- 版本号改动请同时更新根 `Cargo.toml` 的 `[workspace.package] version`，否则 `lumen --version` 与包名会对不上（`release.sh` 只警告，不改文件）
- 发布矩阵只覆盖 Linux 与 Windows。macOS 可以用同一套 bash 脚本本地构建，但不在 CI 覆盖范围内
- musl 与 wasm 相关 job 都设了 `continue-on-error: true`，属于"尽力而为"，失败不阻塞发布

---

## 8. CI 结构速览

`ci.yml`（push / pull_request）：

- `check` job，矩阵 `ubuntu-latest` + `windows-latest`：checkout → Rust stable（`rustfmt`/`clippy` 组件）+ 缓存 → pnpm / Node 22 → 前端 install + build → `cargo fmt --check`（允许失败）→ `cargo clippy -- -D warnings`（允许失败）→ `cargo test --workspace` → `cargo build --release -p lumen-server`
- `wasm` job，`continue-on-error`：`rustup target add wasm32-unknown-unknown` → `scripts/build-plugins.sh hello`（走与本地一致的官方构建路径）
- 前端步骤刻意排在 `cargo` 之前：避开 `rust-embed` 的编译期依赖问题

`release.yml`（`push` tags `v*`）：矩阵构建 gnu / msvc 两个目标 → 打包 → `softprops/action-gh-release` 上传；`musl` job 独立并允许失败。

---

## 9. 排错表

| 症状 | 原因 | 处理 |
| --- | --- | --- |
| `error: couldn't read web/dist/index.html`（或 rust-embed 报目录不存在） | 前端没构建 | `pnpm --dir web install && pnpm --dir web build`；或直接 `scripts/build.sh` |
| `error: linker 'cc' not found` | 没有 C 编译器，`rusqlite` 编不了 | Linux 装 `build-essential`；Windows 装 MSVC Build Tools |
| Windows 上 `link.exe not found` | 没装 MSVC 工具链，或 Rust host 不是 msvc | 装 VS Build Tools 后 `rustup default stable-x86_64-pc-windows-msvc` |
| Windows 上 `error: linking with 'link.exe' failed` 且提示缺 kernel32.lib | 缺 Windows SDK | 在 VS Installer 里勾选 Windows 10/11 SDK |
| musl 目标报 `linker 'musl-gcc' not found` | 只有 Rust 标准库，没有 musl 链接器 | `apt install musl-tools` 并设 `CC_x86_64_unknown_linux_musl=musl-gcc`；或改用 `cross` / `cargo-zigbuild` |
| musl 报 `cannot find -lc` 之类 | 工具链路径混乱（glibc 的 `cc` 被当成 musl linker） | 明确设置 `CC_*` / `CARGO_TARGET_..._LINKER`，或用 `cross` |
| `error[E0658]` / `requires a newer version of Rust` | 工具链版本低于 1.85 | `rustup update stable` |
| 插件 wasm 构建报 `can't find crate for 'std'` | 没装 wasm target | `rustup target add wasm32-unknown-unknown` |
| 插件加载失败，`last_error` 提示清单问题 | `version` 非 semver、`wasm` 路径越界、字段缺失 | 按 README 的字段表逐项核对 |
| 插件工具报“返回值超过 524288 字节” | 单次返回值上限 512 KiB | 把结果拆小或分多次调用返回 |
| 插件工具报“燃料耗尽 / fuel exhausted” | 单次调用 2 亿燃料用尽（死循环或计算过重） | 降低单次计算量，把长任务拆成多次调用 |
| 插件工具报“参数超过 1048576 字节” | 单次入参上限 1 MiB | 大输入先落盘或分段传入 |
| `scripts/build-plugins.sh` 报“没有构建任何插件” | `plugins/` 下没有插件目录，或传了不存在的插件名 | 检查目录是否含 `plugin.toml` + `Cargo.toml`，或去掉参数构建全部 |
| 运行报缺少 `VCRUNTIME140.dll` | MSVC 默认动态链接 CRT | 装 Microsoft VC++ Redistributable，或用 `-C target-feature=+crt-static` 自建 |
| 运行 Lumen 后端口冲突 | 默认 7787 已被占用 | `--port 8088` 或 `LUMEN_PORT=8088` |
| 改了前端但界面没变化 | 二进制里是编译期快照 | 重新 `pnpm --dir web build` 再 `cargo build`；开发期用 `pnpm --dir web dev` |
| 二进制太大 | 默认 release 未 strip / 未 LTO | 见第 4 节的可选 `[profile.release]` |

---

更多使用侧信息（环境变量、鉴权、插件清单）见 [README](../README.md)，接口细节见 [API](API.md)。

## 桌面应用（Tauri）

桌面壳是主 workspace 之外的独立 Tauri 2 工程。用原生 Linux GNU 或 Windows MSVC 主机分别构建：

- 通用：当前 Rust stable、Node.js 和 pnpm，以及 `cargo install tauri-cli --version '^2' --locked`。
- Ubuntu / Debian：安装 `build-essential pkg-config libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev`；AppImage 工具在部分发行版上还需要 FUSE。可用 `pkg-config --exists webkit2gtk-4.1` 检查 WebKitGTK。
- Windows：Visual Studio Build Tools（C++ 桌面开发及 Windows SDK）、WebView2 Runtime；MSI 构建需启用 Windows 的 VBScript 功能。从 MSVC 开发环境使用 Git Bash 执行脚本。

```bash
pnpm --dir web install --frozen-lockfile
scripts/build-desktop.sh                       # 仅构建桌面壳和 sidecar
scripts/build-desktop.sh --bundle              # 加上本机安装包
scripts/build-desktop.sh --skip-web --bundle   # 复用已有 web/dist，仍重新构建 lumen
```

- sidecar 的本机 release 产物在 `target/<三元组>/release/lumen[.exe]`；脚本复制到 `desktop/src-tauri/binaries/lumen-<三元组>[.exe]` 供 Tauri 打包。
- 桌面程序在 `desktop/src-tauri/target/<三元组>/release/lumen-desktop[.exe]`。未打包运行时请保留同目录的 `lumen[.exe]`。
- 安装包位于该 release 目录的 `bundle/{deb,appimage,msi,nsis}/`（每次仅生成当前平台支持的两种）。

桌面壳通过 `bundle.externalBin` 随包分发原有 `lumen`。开发时可回退到仓库根下的 `target/release/lumen[.exe]`。壳启动独立 sidecar：只监听 `127.0.0.1`，优先端口 7787，若被占用则选空闲端口；每次进程启动生成新的访问 token。健康检查通过后，WebView 加载服务内嵌的 `web/dist`。服务退出时壳显示最近 200 行 stderr，并允许重启服务。Tauri 本地资源仅包含启动、故障与桌面偏好页，所以没有重复构建前端的 `beforeBuildCommand`。

托盘、快捷键、通知及 `lumen://session/{id}` 是否可用取决于桌面环境、系统设置和安装方式；例如部分 Linux 桌面缺少托盘或全局快捷键支持，未安装的程序也可能尚未注册深链。窗口未聚焦时，壳轮询回合结束状态并发送系统通知。**浏览器模式始终可用**：无 GUI、缺少桌面系统依赖或遇到壳问题时，单独启动 `lumen --open` 即可。