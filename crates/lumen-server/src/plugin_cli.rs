//! `lumen plugin` 子命令：发现、校验、安装、启停、卸载插件。
//!
//! 这些操作直接读写数据目录里的插件表与插件目录，不启动 HTTP 服务；
//! 服务在跑时也能用（SQLite 走 IMMEDIATE 事务），但装完要在界面里点
//! 「重载插件」或重启才会生效。

use std::collections::HashSet;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Subcommand;
use lumen_core::config::AppConfig;
use lumen_core::models::PluginSettings;
use lumen_plugins::registry::{describe_permission, verify_entry, RegistryIndex};
use lumen_plugins::{HookPoint, PluginHost, PluginManifest};

/// `lumen plugin ...` 的动作。
#[derive(Debug, Subcommand)]
pub enum PluginAction {
    /// 列出已安装插件
    List {
        /// 输出 JSON（便于脚本处理）
        #[arg(long)]
        json: bool,
    },
    /// 查看插件详情
    Info { id: String },
    /// 查看插件的能力授权：声明 / 已授权 / 待授权
    Grants {
        /// 插件 id
        id: String,
        /// 输出 JSON（字段与 `GET /api/plugins/{id}/grants` 一致）
        #[arg(long)]
        json: bool,
    },
    /// 授予一项能力（写库并重载该插件；服务在跑时还需在界面点一次重载）
    Grant {
        /// 插件 id
        id: String,
        /// 能力：kv / time / http / log（必须是清单里声明过的）
        capability: String,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 撤销一项能力（写库并重载该插件）
    Revoke {
        /// 插件 id
        id: String,
        /// 能力：kv / time / http / log
        capability: String,
        /// 输出 JSON
        #[arg(long)]
        json: bool,
    },
    /// 安装插件（本地目录，或 --repo 指定的仓库里的 id）
    Install {
        /// 插件 id 或本地目录路径
        target: String,
        /// 仓库目录（含 index.json）或 http(s) 索引地址；给出时 target 解释为插件 id
        #[arg(long, value_name = "REPO")]
        repo: Option<String>,
        /// 跳过确认
        #[arg(long)]
        yes: bool,
        /// 允许版本降级 / 覆盖已安装版本
        #[arg(long)]
        force: bool,
        /// 允许 wasm 摘要与索引不一致（确认来源可信再用）
        #[arg(long)]
        allow_hash_mismatch: bool,
        /// 连同仓库里缺的依赖一起装（按「被依赖的在前」逐个装，需配合 --repo）
        #[arg(long)]
        with_deps: bool,
        /// 只打印安装计划，不落地（需配合 --repo）
        #[arg(long)]
        dry_run: bool,
    },
    /// 卸载插件
    Remove {
        id: String,
        /// 跳过确认
        #[arg(long)]
        yes: bool,
    },
    /// 启用插件（下次启动 / 重载后生效）
    Enable { id: String },
    /// 停用插件
    Disable { id: String },
    /// 体检一个插件目录：清单、wasm、页面、配置说明（只读，不安装、不建库）
    Validate {
        /// 插件目录（含 plugin.toml）
        dir: PathBuf,
        /// 输出 JSON（机器可读，字段与 `POST /api/plugins/validate` 一致）
        #[arg(long)]
        json: bool,
    },
    /// 只校验不安装：插件目录（清单、wasm、权限、工具）或仓库索引
    /// `index.json`（签名 + 每条 sha256）
    Verify {
        /// 插件目录，或 `index.json`
        path: PathBuf,
        /// 验签用的公钥文件（`signing.pub`）；不给时只做签名结构自检
        #[arg(long = "pub", value_name = "KEY_FILE")]
        pub_key: Option<PathBuf>,
        /// 已退役密钥文件（可重复）；`--pub` 验不过时逐个退到这些钥匙，
        /// 命中只打印「旧密钥签名」警告，不当作失败
        #[arg(long = "retired", value_name = "KEY_FILE")]
        retired: Vec<PathBuf>,
    },
    /// 打印插件的依赖树（只读，不建库；遇到环标 ↻ 并停止展开）
    #[command(name = "deps")]
    Deps {
        /// 插件 id
        id: String,
    },
    /// 打印整个 plugins 目录的依赖图：节点 / 边 / 拓扑序 / 环 / 缺依赖
    /// （只读，不建库；有环时退出码 1）
    #[command(name = "graph")]
    Graph {
        /// 输出 JSON（字段与 `GET /api/plugins/graph` 一致）
        #[arg(long)]
        json: bool,
    },
    /// 插件自带的页面：列出声明、把 html 导出到文件
    #[command(name = "page")]
    Page {
        #[command(subcommand)]
        action: PageAction,
    },
    /// 插件钩子：列出声明、用默认 payload 试跑一次（只读，不建库）
    #[command(name = "hooks")]
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
    /// 斜杠指令：列出所有插件注册的 `/name` 指令（只读，不建库）
    #[command(name = "commands", visible_alias = "cmds")]
    Commands {
        /// 输出 JSON（字段与 `GET /api/commands` 一致）
        #[arg(long)]
        json: bool,
    },
    /// 读取插件的配置项声明与当前值
    #[command(name = "config-get", visible_alias = "config")]
    ConfigGet { id: String },
    /// 保存插件配置（`key=value`，可多个；未知键与类型不符会被拒）
    #[command(name = "config-set")]
    ConfigSet {
        id: String,
        /// 例如 `mode=thorough api_key=sk-xxx`
        values: Vec<String>,
    },
    /// 插件配置的历史版本：列出留档的版本，或看某一版改了什么（只读，不建库）
    #[command(name = "config-history")]
    ConfigHistory {
        /// 插件 id
        id: String,
        /// 只看这一版与对照方的差异（文件名取自 `config-history <id>` 的输出）
        #[arg(long, value_name = "FILE")]
        diff: Option<String>,
        /// 对照方：另一份快照的文件名，或 `current`（本机当前配置，缺省）
        #[arg(long, value_name = "TARGET", requires = "diff")]
        against: Option<String>,
    },
    /// 查看插件的运行日志（`host_call("log")` 落库的那些，新的在前）
    #[command(name = "logs")]
    Logs {
        /// 插件 id
        id: String,
        /// 最多显示多少条（1–500，默认 50）
        #[arg(long, default_value_t = 50, value_name = "N")]
        limit: i64,
        /// 清空这个插件的日志（打印删掉的条数）
        #[arg(long)]
        clear: bool,
        /// 输出 JSON（字段与 `GET /api/plugins/{id}/logs` 一致）
        #[arg(long)]
        json: bool,
        /// 只看这一轮会话写的日志（会话 id，按宿主记录原样匹配）
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        /// 只看这个时间之后的日志（RFC3339，例如 `2026-11-30T00:00:00.000Z`）
        #[arg(long, value_name = "RFC3339")]
        since: Option<String>,
        /// 只看这个时间之前的日志（RFC3339）；和 `--since` 一起用就是闭区间
        #[arg(long, value_name = "RFC3339")]
        until: Option<String>,
        /// 等级阈值：只显示 ≥ 该级别的日志（`debug` / `info` / `warn` / `error`）
        #[arg(long, value_name = "LEVEL")]
        level: Option<String>,
        /// 游标：只显示比这一条更早的日志（上一页最后一条的 id，`--json` 输出里能拿到）
        #[arg(long = "before-id", value_name = "ID")]
        before_id: Option<String>,
        /// 只显示消息里包含这段文字的日志（大小写不敏感；`%` / `_` 按字面匹配，
        /// 不是通配符；超过 200 字符会截断并在输出里提示）
        #[arg(long, value_name = "TEXT")]
        grep: Option<String>,
    },
    /// 跨插件导出运行日志（CSV / JSON），与 `GET /api/plugins/logs/export` 同口径
    ///
    /// 和 `logs <id>` 平级、而不是它的子命令：这条命令的语义是「按当前筛选导出一份
    /// 跨插件的留档」，挂到某个插件下面会让人以为只导那一个。筛选（`--level`
    /// `--since`/`--until` `--plugin` `--search` `--limit`）与 HTTP 端点的 query
    /// 逐字同义，缺省导出的是「当前筛选下最新的一批」，不接游标、不续传。
    ///
    /// 要「一次导出完整历史」就加 `--all`：它把同一个筛选下的全部历史按窗往前推，
    /// 一窗一份文件（`<主干>-part01.csv`、`-part02.csv` …，每份都是能单独打开的完整
    /// CSV），窗与窗之间按 `(at, id)` 去重。两个安全阀 `--max-pages` / `--max-rows`
    /// 在「筛选写错、历史几十万行」时把这一次导出刹住，并用 stderr 告诉你下一段
    /// 该用哪个 `--until` 接着导。
    ///
    /// 退出码：`0` 成功（含「被截断但文件已写全」）／`2` 参数写错／`1` 运行出错；
    /// 被截断时 stdout 的字节不受影响，只在 **stderr** 多一行提示。
    #[command(name = "logs-export")]
    LogsExport {
        /// 输出格式：`csv`（缺省，Excel 友好）或 `json`（带 filters，便于核对口径）
        #[arg(
            long,
            value_name = "FORMAT",
            default_value = "csv",
            value_parser = parse_export_format
        )]
        format: LogsExportFormat,
        /// 输出文件；`-`（缺省）表示写标准输出，且不额外补换行（字节干净，可直接重定向）
        #[arg(long, value_name = "PATH", default_value = "-")]
        out: String,
        /// 等级阈值：只导出 ≥ 该级别的日志；`all`（或不给）等于不筛，其余只认
        /// `debug` / `info` / `warn` / `error`
        #[arg(long, value_name = "LEVEL")]
        level: Option<String>,
        /// 只导出这个时间之后的日志（严格 RFC3339，如 `2026-11-30T00:00:00.000Z`）
        #[arg(long, value_name = "RFC3339")]
        since: Option<String>,
        /// 只导出这个时间之前的日志（严格 RFC3339）；和 `--since` 一起就是闭区间
        #[arg(long, value_name = "RFC3339")]
        until: Option<String>,
        /// 只导出这些插件的日志：`--plugin a,b` 或 `--plugin a --plugin b` 都行
        /// （两种写法可以混用，重复项去重；最多 64 个，超了截断并在 stderr 提示）
        #[arg(long = "plugin", value_name = "A,B", value_delimiter = ',')]
        plugin: Vec<String>,
        /// 只导出消息里包含这段文字的日志（大小写不敏感；`%` / `_` 按字面匹配；
        /// 超过 200 字符截断并在 stderr 提示）
        #[arg(long, value_name = "TEXT")]
        search: Option<String>,
        /// 只导出这个会话写的日志（空白等于不筛；会话不存在不报错，只是没有行）
        ///
        /// 配 `--all` 时每一窗都带着它，不是只筛第一窗。
        #[arg(long, value_name = "SESSION_ID")]
        session: Option<String>,
        /// 最多导出多少行（1–5000，缺省 5000；越界按边界处理）
        ///
        /// 配 `--all` 时它是「**每一份**最多多少行」：一窗一份文件。
        #[arg(long, value_name = "N")]
        limit: Option<i64>,
        /// 一次导出当前筛选下的**全部历史**（别名 `--full`），而不是只导最新一批
        ///
        /// 按 `until` 一窗一窗往前推，窗与窗之间按 `(at, id)` 去重（同一毫秒可能有
        /// 多条日志，只看 `at` 会重或漏）。`--out` 是文件且真的分出多份时，命名成
        /// `<主干>-part01.csv`、`-part02.csv` …，每份都是含表头的完整 CSV；
        /// 配 `--meta` 时每份再配一份同名的 `.meta.json`。
        #[arg(long, alias = "full")]
        all: bool,
        /// `--all` 最多导多少份（缺省 40）；每份最多 `--limit` 行，所以缺省上限是
        /// 40 × 5000 = 20 万行，正好等于 `--max-rows` 的缺省值
        #[arg(long, value_name = "N")]
        max_pages: Option<i64>,
        /// `--all` 累计导到多少行就停（缺省 200000；`0` 表示不限）
        #[arg(long, value_name = "N")]
        max_rows: Option<i64>,
        /// 顺手落一份「这份文件是什么」的旁挂元数据（只对 `csv`；`--format json`
        /// 时正文自带 filters，给 `--meta` 是参数错误 2）
        ///
        /// 不带值写 `<out 去掉扩展名>.meta.json`；`--meta <path>` 写那儿（指向一个
        /// 已存在的目录时，按 `<out 主干名>.meta.json` 落进目录）。`--out -`（stdout）
        /// 不带值时是参数错误 2：stdout 旁边没有「旁边」，要就显式给路径。
        #[arg(long, value_name = "PATH", num_args = 0..=1, default_missing_value = "")]
        meta: Option<String>,
    },
    /// 插件运行时台账：调用 / 失败 / 钩子 / 超时 / 耗时 / 最近错误
    ///
    /// 台账活在**服务进程**的内存里，命令行这里是新起的一个进程，一次调用都没跑过，
    /// 所以落在终端上的永远是空表——这条命令的作用是把「为什么没有数字」讲清楚。
    /// 要真数字请看 `GET /api/plugins/stats` 或界面的运行时台账表。
    #[command(name = "stats")]
    Stats {
        /// 只看这一个插件（省略则逐个列出插件目录里的插件）
        id: Option<String>,
        /// 输出 JSON（字段与 `GET /api/plugins/stats` 一致）
        #[arg(long)]
        json: bool,
    },
    /// 导出插件状态（启用与否 + 配置）到 bundle 文件；`-` 表示打印到标准输出
    Export {
        /// 输出文件；`-` 打印到标准输出
        path: String,
        /// 连密钥类配置一起导出（默认抹掉，导入时保留本机原值）
        #[arg(long)]
        secrets: bool,
    },
    /// 从 bundle 文件导入插件状态（只对齐已安装插件）
    Import {
        /// 输入文件；`-` 从标准输入读
        path: String,
        /// 只报告会改什么，不落盘
        #[arg(long)]
        dry_run: bool,
    },
    /// 插件状态的设备同步包：导出 / 导入（与协作页的同步同一套封装）
    #[command(name = "sync")]
    Sync {
        #[command(subcommand)]
        action: SyncAction,
    },
    /// 扫描目录生成仓库索引 index.json
    Index {
        /// 仓库目录（每个含 plugin.toml 的子目录算一个插件）
        dir: PathBuf,
        /// 输出路径，默认 <dir>/index.json
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// 仓库名，默认取目录名
        #[arg(long)]
        name: Option<String>,
        /// 用这把私钥签名（`signing.key`，由 `lumen plugin keygen` 生成）
        #[arg(long, value_name = "KEY_FILE")]
        sign: Option<PathBuf>,
    },
    /// 插件市场仓库收藏：列出 / 添加 / 移除
    #[command(name = "market")]
    Market {
        #[command(subcommand)]
        action: MarketAction,
    },
    /// 生成一对 ed25519 密钥：`signing.key`（保密）+ `signing.pub`（交给用户信任）
    Keygen {
        /// 输出目录，默认当前目录
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// 已存在时覆盖（旧私钥一覆盖，之前的签名就再也验不过）
        #[arg(long)]
        force: bool,
    },
}

/// `lumen plugin market ...` 的动作。
#[derive(Debug, Subcommand)]
pub enum MarketAction {
    /// 列出收藏的仓库与可达性
    Repos,
    /// 巡检全部收藏源：可达性、签名档位、索引新鲜度、装不动的条目数
    #[command(name = "health")]
    Health {
        /// 输出与 `GET /api/plugins/market/health` 同形的 JSON
        #[arg(long)]
        json: bool,
    },
    /// 收藏一个仓库（http(s) 地址或绝对路径）
    Add { url: String },
    /// 从收藏里移除一个仓库（只改收藏，不动已装插件）
    Remove { url: String },
    /// 一键升级：把这个仓库里版本更高的已装插件逐个升级
    #[command(name = "upgrade")]
    Upgrade {
        /// 仓库地址（http(s):// 或本地目录），相对路径按当前目录解析
        repo: String,
        /// 只算不装：列出「会升到哪个版本」
        #[arg(long)]
        dry_run: bool,
        /// 输出与 `POST /api/plugins/market/upgrade-all` 同形的 JSON
        #[arg(long)]
        json: bool,
    },
    /// 按自动升级策略出建议清单：绿=升、灰=跳、橙=挡，一个字节都不装
    #[command(name = "plan")]
    Plan {
        /// 仓库地址（http(s):// 或本地目录），相对路径按当前目录解析；用 `--last` 时可省略
        repo: Option<String>,
        /// 输出与 `GET /api/plugins/market/upgrade-plan` 同形的 JSON
        #[arg(long)]
        json: bool,
        /// 只看上次定期检查的结果（不触发新检查；结果在服务进程内存里，需要服务在跑）
        #[arg(long)]
        last: bool,
    },
    /// 按设置里的策略跑一遍：默认只预览，`--apply` 才真的装
    #[command(name = "auto")]
    Auto {
        /// 仓库地址；不给就用设置里收藏的仓库（逐个跑）
        repo: Option<String>,
        /// 真的装上去（不给就是预览）
        #[arg(long)]
        apply: bool,
        /// 只算不装；和 `--apply` 同时给时以「不装」为准
        #[arg(long)]
        dry_run: bool,
    },
}

/// `lumen plugin sync ...` 的动作。
#[derive(Debug, Subcommand)]
pub enum SyncAction {
    /// 导出插件状态同步包（base64，含设备 id 与包类型）
    Export {
        /// 输出文件；`-` 表示标准输出
        #[arg(long, value_name = "FILE", default_value = "-")]
        out: String,
        /// 连密钥一起导出（默认抹掉 secret 字段）
        #[arg(long)]
        secrets: bool,
        /// 连配置历史一起导出（历史里的密钥始终掩码）
        #[arg(long)]
        history: bool,
    },
    /// 导入插件状态同步包
    Import {
        /// 包文件（base64 文本）；`-` 表示标准输入
        path: String,
        /// 只看会做什么，不落盘
        #[arg(long)]
        dry_run: bool,
        /// 合并包里的配置历史（默认忽略）
        #[arg(long)]
        history: bool,
    },
    /// 查看冲突计数（待裁决 / 已裁决）
    Stats,
    /// 清理历史已裁决冲突（待裁决永不删）
    Prune {
        /// 保留最近多少天；0 表示只清最近 1 小时之前的
        #[arg(long, default_value_t = 30, value_name = "DAYS")]
        days: i64,
        /// 只报告会删多少，不改数据库
        #[arg(long)]
        dry_run: bool,
    },
}

/// `lumen plugin page ...` 的动作。
#[derive(Debug, Subcommand)]
pub enum PageAction {
    /// 列出插件声明页面的名字、标题、入口与文件大小
    List { id: String },
    /// 把页面 html 写到文件；`--out -` 打印到标准输出
    Export {
        id: String,
        /// 清单里 `[[pages]]` 的 name
        name: String,
        /// 输出文件；`-` 表示标准输出
        #[arg(long, value_name = "FILE")]
        out: String,
    },
}

/// `lumen plugin hooks ...` 的动作。
#[derive(Debug, Subcommand)]
pub enum HooksAction {
    /// 列出插件声明的钩子（名字 + 中文说明）
    List { id: String },
    /// 用真实调用（或默认 payload）当样本调一次钩子，打印结果、耗时与载荷
    ///
    /// 载荷来源三选一（互斥）：`--payload` 手填 JSON 优先；`--from-audit`
    /// 从一条 `kind=tool` 的审批记录重建；`--from-session` 从会话消息里取
    /// 最近一次工具调用。都不给就用写死的默认载荷。
    Try {
        id: String,
        /// 钩子点，例如 tool.before / turn.after
        point: String,
        /// 手填 payload 的 JSON（最高优先级）
        #[arg(long, value_name = "JSON")]
        payload: Option<String>,
        /// 从审计记录取样：`lumen audit list` 里的 id（只读该记录）
        #[arg(long, value_name = "ID")]
        from_audit: Option<i64>,
        /// 从会话取样：取该会话里最近一次工具调用
        #[arg(long, value_name = "SESSION_ID")]
        from_session: Option<String>,
        /// 只和 --from-session 一起用：挑哪个工具（缺省取最近一次任意工具调用）
        #[arg(long, value_name = "NAME")]
        tool: Option<String>,
    },
}

/// 执行一个插件子命令，返回进程退出码。
pub fn run(action: PluginAction, data_dir: Option<PathBuf>) -> i32 {
    // `logs-export` 要把失败分成两种退出码（`2` 参数错 / `1` 运行错），而
    // `run_inner` 的 `Result<(), String>` 只有一种失败。所以在这一层先接住它，
    // 别让那句「参数写错了」被压成 1——脚本靠退出码分支是这条命令的用法之一。
    if let PluginAction::LogsExport {
        format,
        out,
        level,
        since,
        until,
        plugin,
        search,
        session,
        limit,
        all,
        max_pages,
        max_rows,
        meta,
    } = action
    {
        return logs_export_from_args(LogsExportArgs {
            format,
            out,
            level,
            since,
            until,
            plugin,
            search,
            session,
            limit,
            all,
            max_pages,
            max_rows,
            meta,
            data_dir,
        });
    }
    match run_inner(action, data_dir) {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("✗ {message}");
            1
        }
    }
}

fn run_inner(action: PluginAction, data_dir: Option<PathBuf>) -> std::result::Result<(), String> {
    // `index` 完全不碰数据库，先处理，避免为了生成索引而去建库。
    if let PluginAction::Index {
        dir,
        out,
        name,
        sign,
    } = action
    {
        return run_index(&dir, out, name, sign.as_deref());
    }

    // `keygen` 只写两个文件，同样不建库。
    if let PluginAction::Keygen { out, force } = action {
        return run_keygen(out, force);
    }

    // `verify index.json` 只看文件：验签 + 每条 sha256，同样不建库。
    if let PluginAction::Verify {
        path,
        pub_key,
        retired,
    } = &action
    {
        if is_index_path(path) {
            return run_verify_index(path, pub_key.as_deref(), retired);
        }
    }

    // `validate` 也只读插件目录：连数据目录都不用建，先处理。
    if let PluginAction::Validate { dir, json } = action {
        return run_validate(&dir, json);
    }

    // `commands` 只读插件目录里的清单：不建库、不建目录。
    if let PluginAction::Commands { json } = action {
        let config = AppConfig::resolve(data_dir, None).map_err(|e| e.to_string())?;
        return run_commands(&config, json);
    }

    // `deps` 同样只读插件目录里的清单，不建库、不建目录。
    if let PluginAction::Deps { id } = action {
        let config = AppConfig::resolve(data_dir, None).map_err(|e| e.to_string())?;
        return run_deps(&config, &id);
    }

    // `graph` 也一样只看清单：不建库、不建目录，有环时还要能干净地退出码 1。
    if let PluginAction::Graph { json } = action {
        let config = AppConfig::resolve(data_dir, None).map_err(|e| e.to_string())?;
        return run_graph(&config, json);
    }

    // `stats` 既不建库也不建目录：台账只活在服务进程内存里（见 `run_stats`）。
    if let PluginAction::Stats { id, json } = &action {
        let config = AppConfig::resolve(data_dir, None).map_err(|e| e.to_string())?;
        return run_stats(&config, id.as_deref(), *json);
    }

    let config = AppConfig::resolve(data_dir, None).map_err(|e| e.to_string())?;
    config.ensure_dirs().map_err(|e| e.to_string())?;
    match action {
        // 页面读取只碰插件目录，也不建库：服务在跑时照样能导。
        PluginAction::Page { action } => run_page(&config, action),
        // 钩子试跑只读清单、临时建一个一次性库来执行 wasm，不碰用户数据目录。
        PluginAction::Hooks { action } => run_hooks(&config, action),
        other => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("创建运行时失败：{e}"))?;
            runtime.block_on(async move { dispatch(other, &config).await })
        }
    }
}

/// `lumen plugin index <dir>`：扫描目录生成 `index.json`；给了 `--sign` 就顺带签名。
fn run_index(
    dir: &Path,
    out: Option<PathBuf>,
    name: Option<String>,
    sign: Option<&Path>,
) -> std::result::Result<(), String> {
    let mut index = RegistryIndex::build(dir, name).map_err(|e| e.to_string())?;
    let key_id = match sign {
        Some(key_file) => {
            let secret = read_key_file(key_file)?;
            let key_id = index.sign(&secret).map_err(|e| e.to_string())?;
            Some(key_id)
        }
        None => None,
    };
    let out = out.unwrap_or_else(|| dir.join("index.json"));
    index.write(&out).map_err(|e| e.to_string())?;
    println!(
        "✓ 已生成索引 {}（{} 个插件）",
        out.display(),
        index.plugins.len()
    );
    for entry in &index.plugins {
        println!(
            "  · {:<24} {:<8} {} 工具  sha256 {}…",
            entry.id,
            entry.version,
            entry.tools.len(),
            entry.sha256.chars().take(12).collect::<String>()
        );
    }
    match key_id {
        Some(key_id) => {
            println!("✓ 已签名 keyId {key_id}（ed25519，覆盖 signature 置空后的规范字节）");
            println!(
                "· 把 signing.pub 里的公钥交给安装方，加进「设置 → 插件 → 信任的插件仓库公钥」"
            );
        }
        None => println!("· 未签名（没给 --sign）：信任列表非空的宿主会拒绝安装这个仓库"),
    }
    Ok(())
}

/// `lumen plugin keygen`：写 `signing.key`（私钥）与 `signing.pub`（公钥），都是 32 字节 hex。
///
/// 私钥文件权限 600；已存在时默认不覆盖（覆盖后旧签名就验不过了）。
fn run_keygen(out: Option<PathBuf>, force: bool) -> std::result::Result<(), String> {
    let dir = out.unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建 {} 失败：{e}", dir.display()))?;
    let key_path = dir.join("signing.key");
    let pub_path = dir.join("signing.pub");
    if !force {
        for path in [&key_path, &pub_path] {
            if path.exists() {
                return Err(format!(
                    "{} 已存在；确认要换钥匙再加 --force（旧私钥一覆盖，之前签的索引就再也验不过）",
                    path.display()
                ));
            }
        }
    }
    let (secret, public) = lumen_plugins::registry::generate_signing_key();
    let key_id = lumen_plugins::registry::key_id_of(&public);
    write_secret_file(&key_path, &secret)?;
    std::fs::write(&pub_path, format!("{public}\n"))
        .map_err(|e| format!("写入 {} 失败：{e}", pub_path.display()))?;
    println!("✓ 已生成 ed25519 密钥对（keyId {key_id}）");
    println!("  {:<34} 私钥（保密，别进 git）", key_path.display());
    println!("  {:<34} 公钥（交给安装方信任）", pub_path.display());
    println!(
        "· 签名：lumen plugin index <dir> --sign {}",
        key_path.display()
    );
    Ok(())
}

/// 写私钥文件：权限 600（仅本人可读写）。
fn write_secret_file(path: &Path, secret_hex: &str) -> std::result::Result<(), String> {
    std::fs::write(path, format!("{secret_hex}\n"))
        .map_err(|e| format!("写入 {} 失败：{e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("设置 {} 权限失败：{e}", path.display()))?;
    }
    Ok(())
}

/// 读一把 hex 密钥/公钥文件（`signing.key` / `signing.pub`），容忍首尾空白。
fn read_key_file(path: &Path) -> std::result::Result<String, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取密钥文件 {} 失败：{e}", path.display()))?;
    let key = text.trim();
    if key.is_empty() {
        return Err(format!("密钥文件 {} 是空的", path.display()));
    }
    lumen_plugins::registry::hex_decode(key)
        .map_err(|e| format!("{} 不是合法的十六进制密钥：{e}", path.display()))?;
    Ok(key.to_string())
}

/// `verify` 的参数是索引文件还是插件目录？
fn is_index_path(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .map(|ext| ext.eq_ignore_ascii_case("json"))
            .unwrap_or(false)
}

/// `lumen plugin verify <index.json> [--pub signing.pub] [--retired old.pub]`：
/// 先验钥匙，再验内容。
///
/// - 验签：`--pub`（当前密钥）优先做真实验签；验不过再逐个试 `--retired`，
///   命中只打印「旧密钥签名」警告并继续走内容校验；
/// - 都没给时只做签名结构自检；给了却都验不过才报错；
/// - 逐条 sha256：本机有对应插件目录就重算 wasm 摘要；远程条目说明"随下载校验"。
fn run_verify_index(
    path: &Path,
    pub_key: Option<&Path>,
    retired_keys: &[PathBuf],
) -> std::result::Result<(), String> {
    let index = RegistryIndex::load_file(path).map_err(|e| e.to_string())?;
    let count = index.plugins.len();
    let key_id = index.verify_signature().map_err(|e| e.to_string())?;
    let mut active_ok = false;
    let mut active_error: Option<String> = None;
    if let Some(key_file) = pub_key {
        let key = read_key_file(key_file)?;
        match index.verify_with_key(&key) {
            Ok(()) => active_ok = true,
            Err(err) => active_error = Some(err.to_string()),
        }
    }
    let mut retired_ok = false;
    if !active_ok {
        for key_file in retired_keys {
            let key = read_key_file(key_file)?;
            if index.verify_with_key(&key).is_ok() {
                retired_ok = true;
                break;
            }
        }
    }
    match key_id.as_deref() {
        Some(key_id) if active_ok => {
            println!("✓ 签名有效（keyId {key_id}，{count} 个插件）");
        }
        Some(key_id) if retired_ok => {
            println!(
                "⚠ 旧密钥签名（keyId {key_id}，{count} 个插件）：验签通过，建议用新密钥重签后重新索引"
            );
        }
        Some(key_id) => {
            if let Some(err) = active_error {
                return Err(format!("公钥验签失败（keyId {key_id}）：{err}"));
            }
            if !retired_keys.is_empty() {
                return Err(format!("提供的退役公钥都验不过（keyId {key_id}）"));
            }
            println!(
                "· 签名结构正常（keyId {key_id}，{count} 个插件）；没给 --pub，未做密码学校验"
            );
        }
        None => {
            println!("· 未签名：索引没有 signature 字段（宿主默认仍可安装，除非设了信任公钥）")
        }
    }

    let root = path.parent().unwrap_or_else(|| Path::new("."));
    let mut bad = 0;
    for entry in &index.plugins {
        if entry.path.starts_with("http://") || entry.path.starts_with("https://") {
            println!(
                "  · {:<24} {:<8} 远程条目（摘要随下载校验）",
                entry.id, entry.version
            );
            continue;
        }
        let dir = root.join(&entry.path);
        if !dir.join("plugin.toml").is_file() {
            println!(
                "  · {:<24} {:<8} 跳过（本机没有 {}）",
                entry.id,
                entry.version,
                dir.display()
            );
            continue;
        }
        let manifest = match PluginManifest::from_dir(&dir) {
            Ok(manifest) => manifest,
            Err(err) => {
                bad += 1;
                println!("  ✗ {:<24} 清单读不出来：{err}", entry.id);
                continue;
            }
        };
        let wasm = dir.join(&manifest.wasm);
        match lumen_plugins::registry::file_sha256(&wasm) {
            Ok(actual) if actual == entry.sha256 => println!(
                "  ✓ {:<24} {:<8} sha256 {}…",
                entry.id,
                entry.version,
                actual.chars().take(12).collect::<String>()
            ),
            Ok(actual) => {
                bad += 1;
                println!(
                    "  ✗ {:<24} {:<8} 摘要不符：索引 {}… 实际 {}…",
                    entry.id,
                    entry.version,
                    entry.sha256.chars().take(12).collect::<String>(),
                    actual.chars().take(12).collect::<String>()
                );
            }
            Err(err) => {
                bad += 1;
                println!("  ✗ {:<24} wasm 读不出来：{err}", entry.id);
            }
        }
    }
    if bad > 0 {
        return Err(format!("{bad} 条内容校验失败（索引或插件文件被改过）"));
    }
    Ok(())
}

/// `lumen plugin page ...`：只读插件目录里的 html，不建库；服务在跑时也能用。
fn run_page(config: &AppConfig, action: PageAction) -> std::result::Result<(), String> {
    match action {
        PageAction::List { id } => {
            let (manifest, dir) = load_plugin(config, &id)?;
            if manifest.pages.is_empty() {
                println!("· {} 没有声明页面", manifest.name);
                return Ok(());
            }
            println!("{} 的页面（{}）", manifest.name, dir.display());
            println!("{:<20} {:<20} {:<24} 大小", "名字", "标题", "入口");
            for page in &manifest.pages {
                let size = match resolve_page_path(&dir, &page.entry) {
                    Ok(path) => std::fs::metadata(&path)
                        .map(|meta| format!("{} 字节", meta.len()))
                        .unwrap_or_else(|e| format!("不可用（{e}）")),
                    Err(err) => format!("不可用（{err}）"),
                };
                println!(
                    "{:<20} {:<20} {:<24} {size}",
                    page.name, page.title, page.entry
                );
            }
            println!("共 {} 个页面", manifest.pages.len());
            Ok(())
        }
        PageAction::Export { id, name, out } => {
            let (manifest, dir) = load_plugin(config, &id)?;
            // 页面名只是标识；带路径分隔符或 `..` 的一律按越界拒，别让它伪装成「没有这个页面」。
            if name.contains('/') || name.contains('\\') || name.contains("..") {
                return Err(format!("页面路径越界：`{name}`"));
            }
            let page = manifest
                .pages
                .iter()
                .find(|page| page.name == name)
                .ok_or_else(|| missing_page(&manifest, &name))?;
            let path = resolve_page_path(&dir, &page.entry)?;
            let html = std::fs::read(&path).map_err(|e| format!("读取页面失败：{e}"))?;
            if out == "-" {
                let mut stdout = std::io::stdout();
                stdout
                    .write_all(&html)
                    .and_then(|()| stdout.flush())
                    .map_err(|e| format!("写标准输出失败：{e}"))?;
            } else {
                std::fs::write(&out, &html).map_err(|e| format!("写 {out} 失败：{e}"))?;
                println!(
                    "✓ 已导出 {} 的页面 {}（{} 字节）→ {out}",
                    manifest.id,
                    page.name,
                    html.len()
                );
            }
            Ok(())
        }
    }
}

/// `lumen plugin hooks ...`：钩子声明只读清单，试跑在一次性临时库里执行。
fn run_hooks(config: &AppConfig, action: HooksAction) -> std::result::Result<(), String> {
    match action {
        HooksAction::List { id } => run_hooks_list(config, &id),
        HooksAction::Try {
            id,
            point,
            payload,
            from_audit,
            from_session,
            tool,
        } => run_hooks_try(
            config,
            &id,
            &point,
            SampleArgs {
                payload,
                from_audit,
                from_session,
                tool,
            },
        ),
    }
}

/// `lumen plugin commands [--json]`：列出所有插件声明的斜杠指令。
///
/// 只读目录扫描（和 `deps` / `hooks` 一样不建库），所以无法知道插件是否被停用——
/// 列出的是「清单里声明的」指令。全局唯一性按插件 id 字典序先到先得，与宿主一致。
fn run_commands(config: &AppConfig, json: bool) -> std::result::Result<(), String> {
    let mut manifests: Vec<PluginManifest> = Vec::new();
    for (id, manifest) in scan_manifests(config) {
        if manifest.id != id {
            eprintln!(
                "! 目录 `{id}` 里的清单 id 是 `{}`，按目录名加载，已跳过",
                manifest.id
            );
            continue;
        }
        manifests.push(manifest);
    }
    struct Row {
        name: String,
        invocation: String,
        plugin: String,
        description: String,
        tool: String,
        args: Vec<String>,
    }

    let mut seen = std::collections::BTreeSet::new();
    let mut rows: Vec<Row> = Vec::new();
    for manifest in &manifests {
        for command in &manifest.commands {
            if !seen.insert(command.name.clone()) {
                eprintln!(
                    "! 指令 `{}` 在插件 `{}` 里重名，按插件 id 字典序先到先得，已跳过",
                    command.name, manifest.id
                );
                continue;
            }
            rows.push(Row {
                name: command.name.clone(),
                invocation: command.invocation(),
                plugin: manifest.id.clone(),
                description: command.description.clone(),
                tool: command.tool.clone(),
                args: command.args.clone(),
            });
        }
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name));

    if json {
        let items: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                serde_json::json!({
                    "name": row.name,
                    "description": row.description,
                    "plugin": row.plugin,
                    "tool": row.tool,
                    "args": row.args,
                })
            })
            .collect();
        let payload = serde_json::json!({ "items": items, "pluginAvailable": true });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
        return Ok(());
    }

    if rows.is_empty() {
        println!(
            "· 没有插件声明指令（目录：{}）",
            config.plugins_dir.display()
        );
        return Ok(());
    }
    println!("指令（{}）", config.plugins_dir.display());
    // 第一列是调用形状（含参数占位），按最长的对齐；至少 13 格保持旧版观感。
    let width = rows
        .iter()
        .map(|row| row.invocation.chars().count())
        .max()
        .unwrap_or(0)
        .max(13);
    for row in &rows {
        println!(
            "{:<width$} {:<12} {:<16} {}",
            row.invocation,
            row.plugin,
            row.tool,
            if row.description.trim().is_empty() {
                "—"
            } else {
                row.description.trim()
            }
        );
    }
    println!("共 {} 条指令", rows.len());
    Ok(())
}

/// 只读扫描插件目录：按目录名升序返回清单（坏清单跳过并 warn 到 stderr）。
fn scan_manifests(config: &AppConfig) -> Vec<(String, PluginManifest)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&config.plugins_dir) else {
        return out;
    };
    let mut dirs: Vec<(String, std::path::PathBuf)> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().to_string(),
                entry.path(),
            )
        })
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0));
    for (id, dir) in dirs {
        if !dir.join("plugin.toml").is_file() {
            continue;
        }
        match PluginManifest::from_dir(&dir) {
            Ok(manifest) => out.push((id, manifest)),
            Err(err) => eprintln!("! 跳过插件 `{id}`：{err}"),
        }
    }
    out
}

/// 列出清单里声明的钩子：名字 + 中文说明，再跟一行声明面（做什么 / 会不会拦 / 读什么 / 写什么）。
///
/// 0.35.0 起清单里就有 `description` / `kind` / `reads` / `writes`，但 CLI 一直只打
/// 名字与标签——同一份声明在插件页看得到、在终端看不到，排查「它到底声明了什么」时
/// 得回头翻 `plugin.toml`。这里直接读已解析的清单，不走 HTTP，也不额外建库。
fn run_hooks_list(config: &AppConfig, id: &str) -> std::result::Result<(), String> {
    let (manifest, dir) = load_plugin(config, id)?;
    if manifest.hooks.is_empty() {
        println!("· {} 没有声明钩子", manifest.name);
        return Ok(());
    }
    println!("{} 的钩子（{}）", manifest.name, dir.display());
    for decl in &manifest.hooks {
        println!("{:<14} {}", decl.name, hook_label(&decl.name));
        // 声明面按「有才打」输出：空列表比一句「读写：（无）」更难读，也更容易被当成缺失。
        let mut line = String::from("               ");
        let kind = decl.kind.as_deref().unwrap_or("按钩子点默认");
        line.push_str(&format!("类型 {kind}"));
        if !decl.reads.is_empty() {
            line.push_str(&format!(" · 读 {}", decl.reads.join(" ")));
        }
        if !decl.writes.is_empty() {
            line.push_str(&format!(" · 写 {}", decl.writes.join(" ")));
        }
        println!("{line}");
        if let Some(description) = decl.description.as_deref() {
            println!("               {description}");
        }
    }
    println!("共 {} 个钩子", manifest.hooks.len());
    Ok(())
}

/// 试跑一次钩子：`allow` / `deny: 理由` / `error: …`，后面跟耗时毫秒。
///
/// 钩子要真的执行 wasm，而 `PluginHost` 必须有个 store；为了**绝不碰用户数据目录**
/// （不建库、不写配置），这里在系统临时目录里建一个一次性库，插件目录仍只读指向
/// 用户那一份，跑完（含出错路径）由 [`TempDirGuard`] 删掉临时目录。
fn run_hooks_try(
    config: &AppConfig,
    id: &str,
    point: &str,
    sample_args: SampleArgs,
) -> std::result::Result<(), String> {
    let (manifest, _dir) = load_plugin(config, id)?;
    let hook = HookPoint::parse(point)
        .ok_or_else(|| format!("未知钩子点 `{point}`；可用：{}", HookPoint::list()))?;
    if !manifest.hook_subscribed(hook.as_str()) {
        return Err(missing_hook_message(&manifest, hook.as_str()));
    }
    let request = sample_args.into_request()?;
    if request.needs_store() && !config.db_path().exists() {
        return Err(format!(
            "取样要读本机的 Lumen 数据库，但 {} 不存在；先启动一次 Lumen，或改用 --payload",
            config.db_path().display()
        ));
    }

    let temp = std::env::temp_dir().join(format!("lumen-hooks-try-{}", std::process::id()));
    if temp.exists() {
        std::fs::remove_dir_all(&temp).map_err(|e| format!("清理旧临时目录失败：{e}"))?;
    }
    let mut temp_config =
        AppConfig::resolve(Some(temp.clone()), None).map_err(|e| e.to_string())?;
    // 只读复用用户的插件目录：临时库里装载同一份插件，用户数据目录一个字节都不写。
    temp_config.plugins_dir = config.plugins_dir.clone();
    // 先声明 guard：局部变量逆序析构，store / host 都关掉之后才删目录。
    let _guard = TempDirGuard(temp);
    let store = lumen_store::Store::open(temp_config.db_path()).map_err(|e| e.to_string())?;
    // 试跑也过闸门：能力未授权时行为和真实加载一致（blocked → 未加载）。
    let grants = lumen_api::plugin_grants::StoreGrants::new(store.clone());
    let host = PluginHost::with_grants(store, temp_config, grants).map_err(|e| e.to_string())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("创建运行时失败：{e}"))?;

    // 取样只读用户库：只在真要取样时打开（默认载荷不需要碰用户数据目录），
    // 读完立刻关掉——试跑的 wasm 依旧跑在一次性临时库里。
    let user_store = match request.needs_store() {
        true => Some(
            lumen_store::Store::open(config.db_path())
                .map_err(|e| format!("打开数据库失败（{e}）；取样要读会话与审计记录"))?,
        ),
        false => None,
    };
    let sampled = runtime
        .block_on(lumen_agent::hooks::sample(
            user_store.as_ref(),
            hook,
            request,
        ))
        .map_err(|e| format!("取样失败：{e}"))?;
    drop(user_store);

    runtime.block_on(host.scan()).map_err(|e| e.to_string())?;

    println!("{} · {}", manifest.id, hook.as_str());
    println!("  载荷来源：{}（{}）", sampled.source.label(), sampled.note);
    println!("  payload: {}", sampled.preview);
    let args = sampled.payload;
    let started = std::time::Instant::now();
    let outcome = host.call_hook(&manifest.id, hook.as_str(), args);
    let elapsed = started.elapsed().as_millis();
    match outcome {
        Ok(value) => {
            let raw = serde_json::to_string(&value).unwrap_or_default();
            if value.get("action").and_then(serde_json::Value::as_str) == Some("deny") {
                let reason = value
                    .get("reason")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|reason| !reason.is_empty())
                    .unwrap_or("未给出理由");
                println!("  deny: {reason}（{elapsed} ms）");
            } else {
                println!("  allow（{elapsed} ms）");
            }
            println!("  raw: {}", truncate_chars(&raw, 2000));
        }
        Err(err) => println!("  error: {}（{elapsed} ms）", clean_error(err)),
    }
    Ok(())
}

/// 一次性临时目录：离开作用域就删，试跑中途报错也不会留垃圾。
struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 钩子点的中文说明；未登记的点原样显示（`HookPoint::parse` 才是白名单）。
fn hook_label(name: &str) -> &str {
    match name {
        "tool.before" => "工具调用前",
        "tool.after" => "工具调用后",
        "turn.before" => "回合开始前",
        "turn.after" => "回合结束后",
        other => other,
    }
}

/// `plugin hooks try` 的三种取样参数（互斥，由 [`SampleArgs::into_request`] 把关）。
struct SampleArgs {
    payload: Option<String>,
    from_audit: Option<i64>,
    from_session: Option<String>,
    tool: Option<String>,
}

impl SampleArgs {
    /// 收成一个取样请求；两种来源同时给时直接报错「只能选一种取样方式」。
    fn into_request(self) -> std::result::Result<lumen_agent::hooks::SampleRequest, String> {
        let payload = match self.payload {
            Some(raw) => Some(
                serde_json::from_str(&raw).map_err(|e| format!("--payload 不是合法 JSON：{e}"))?,
            ),
            None => None,
        };
        let request = lumen_agent::hooks::SampleRequest {
            payload,
            from_audit: self.from_audit,
            from_session: self.from_session,
            tool: self.tool,
        };
        request.validate()?;
        Ok(request)
    }
}

fn missing_hook_message(manifest: &PluginManifest, hook: &str) -> String {
    let declared = manifest.hook_names();
    let declared = if declared.is_empty() {
        "（无）".to_string()
    } else {
        declared.join(" / ")
    };
    format!(
        "插件 `{}` 没有声明钩子 `{hook}`；已声明：{declared}",
        manifest.id
    )
}

/// 截断到 `max` 个字符（不是字节），超了补省略号。
fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// `lumen plugin validate <dir>`：只读目录做清单体检，不启动服务、不建库。
///
/// 只有 Warning 时退出码 0（体检不阻断发布），出现 Error 级问题才返回 `Err`，
/// 由 [`run`] 转成退出码 1。
fn run_validate(dir: &Path, json: bool) -> std::result::Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("目录不存在：{}", dir.display()));
    }
    let report = lumen_plugins::lint::lint_dir(dir).map_err(clean_error)?;
    if json {
        let text = serde_json::to_string_pretty(&report.to_json())
            .map_err(|e| format!("序列化体检结果失败：{e}"))?;
        println!("{text}");
    } else {
        println!(
            "{} {} {} · {}",
            if report.ok() { "✓" } else { "✗" },
            report.id,
            report.version,
            report.summary()
        );
        for issue in &report.issues {
            println!("{} {}", issue.level.mark(), issue.message);
        }
        if report.issues.is_empty() {
            println!("✓ 清单没问题");
        } else if report.ok() {
            println!("✓ 体检通过（{} 项警告）", report.warning_count());
        }
    }
    if report.ok() {
        return Ok(());
    }
    Err(format!(
        "清单体检未通过：{} 个错误 / {} 项警告",
        report.error_count(),
        report.warning_count()
    ))
}

/// 依赖树最多展开两层（`dep` 的 `dep` 的 `dep` 不再往下画）。
const MAX_DEP_DEPTH: usize = 2;

/// `lumen plugin deps <id>`：打印依赖树，标出谁已装、谁版本不够、谁成环。
///
/// 只读插件目录里的清单：不建库、不发网络请求。缺依赖不影响退出码（这是查看命令），
/// 但会列在末尾，方便照着装。
fn run_deps(config: &AppConfig, id: &str) -> std::result::Result<(), String> {
    let (manifest, dir) = load_plugin(config, id)?;
    println!(
        "{} {} 的依赖（{}）· {}",
        manifest.name,
        manifest.version,
        manifest.dependencies.len(),
        dir.display()
    );
    if manifest.dependencies.is_empty() {
        println!("  · 没有声明 [dependencies]");
        return Ok(());
    }
    let mut path = vec![manifest.id.clone()];
    let mut gaps: Vec<String> = Vec::new();
    print_deps(config, &manifest, 0, &mut path, &mut gaps);
    if gaps.is_empty() {
        println!("✓ 依赖都已就绪");
    } else {
        for gap in &gaps {
            println!("✗ 缺少依赖 {gap}");
        }
        println!(
            "· 先装上面这些依赖，再装 {}；仓库预览可用 POST /api/plugins/install-order",
            manifest.id
        );
    }
    Ok(())
}

/// 递归打印一层依赖：`↻` 表示绕回了自己这条链，停止展开。
fn print_deps(
    config: &AppConfig,
    manifest: &PluginManifest,
    depth: usize,
    path: &mut Vec<String>,
    gaps: &mut Vec<String>,
) {
    let indent = "  ".repeat(depth + 1);
    for (key, constraint) in &manifest.dependencies {
        let label = lumen_plugins::registry::requirement_label(key, constraint);
        if path.iter().any(|seen| seen == key) {
            println!("{indent}↻ {label}（成环，停止展开）");
            continue;
        }
        let found = load_installed_manifest(config, key);
        let status = match &found {
            Some((dep, _)) if lumen_plugins::registry::satisfies(&dep.version, constraint) => {
                format!("✓ {}", dep.version)
            }
            Some((dep, _)) => {
                gaps.push(format!("{label}（当前 {}）", dep.version));
                format!("✗ 需要 {constraint}，当前是 {}", dep.version)
            }
            None => {
                gaps.push(format!("{label}（当前未安装）"));
                "✗ 未安装".to_string()
            }
        };
        println!("{indent}{label} {status}");
        let Some((dep, _)) = found else { continue };
        if dep.dependencies.is_empty() {
            continue;
        }
        if depth + 1 >= MAX_DEP_DEPTH {
            println!(
                "{indent}  …（还有 {} 个依赖，用 deps {} 继续看）",
                dep.dependencies.len(),
                dep.id
            );
            continue;
        }
        path.push(dep.id.clone());
        print_deps(config, &dep, depth + 1, path, gaps);
        path.pop();
    }
}

/// `lumen plugin graph [--json]`：把整个 plugins 目录的依赖关系画成一张图。
///
/// 与 `GET /api/plugins/graph` 走同一个 [`lumen_plugins::registry::dependency_graph_nodes`]，
/// 所以命令行的拓扑序、环、缺依赖跟界面上看到的一模一样。只读清单：不建库、不建目录。
///
/// 有环就是排不出安装顺序，属于失败，退出码 1；缺依赖只是提示（查看命令，不拦着）。
fn run_graph(config: &AppConfig, json: bool) -> std::result::Result<(), String> {
    let nodes: Vec<lumen_plugins::DependencyNode> = scan_manifests(config)
        .into_iter()
        .map(|(_, manifest)| {
            (
                manifest.id,
                manifest.version.trim().to_string(),
                manifest.dependencies,
            )
        })
        .collect();
    let graph = lumen_plugins::registry::dependency_graph_nodes(&nodes);

    if json {
        let payload = serde_json::to_string_pretty(&graph).map_err(|e| e.to_string())?;
        println!("{payload}");
    } else {
        println!(
            "依赖图：{} 个插件、{} 条边（{}）",
            graph.nodes.len(),
            graph.edges.len(),
            config.plugins_dir.display()
        );
        println!(
            "  · 节点：{}",
            join_or(&graph.nodes, "、", "没有装任何插件")
        );
        let edges: Vec<String> = graph
            .edges
            .iter()
            .map(|(from, to)| format!("{from} → {to}"))
            .collect();
        println!("  · 边：{}", join_or(&edges, "、", "没有声明依赖"));
        if graph.cycles.is_empty() {
            println!("  · 拓扑序：{}", join_or(&graph.order, " → ", "空"));
        } else {
            // 有环的插件排不进去，`order` 只剩环外的部分，别让人误以为环里的被漏了。
            println!(
                "  · 拓扑序：{}（环上的插件排不进去）",
                join_or(&graph.order, " → ", "一个都排不出来")
            );
        }
        for cycle in &graph.cycles {
            println!("  ✗ {}", lumen_plugins::registry::cycle_message(cycle));
        }
        for (dependent, label) in &graph.missing {
            println!("  ! 缺少依赖：{dependent} → {label}");
        }
        if graph.cycles.is_empty() && graph.missing.is_empty() {
            println!("✓ 依赖关系是有向无环图，依赖也都齐了");
        }
    }

    if graph.cycles.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} 个依赖环，安装顺序排不出来（先解开环再装）",
        graph.cycles.len()
    ))
}

/// `lumen plugin stats [<id>] [--json]`：打印插件的运行时台账。
///
/// 台账（`lumen_plugins::StatsRegistry`）活在**宿主进程的内存**里：谁被调用多少次、
/// 失败几次、钩子跑了几趟、最长一次多久、最近一次错误是什么。命令行不启动服务，
/// 手上这个进程一次 guest 调用都没跑过，所以终端里永远是空表——`plugins` 恒为 `[]`。
///
/// 那这条命令有什么用？把「为什么没有数字」讲清楚，并指出真数字在哪：
/// `GET /api/plugins/stats`，或界面「插件 → 运行时台账」。插件目录只读，不建库、
/// 不建数据目录，服务在跑时照跑不误。
fn run_stats(
    config: &AppConfig,
    only: Option<&str>,
    json: bool,
) -> std::result::Result<(), String> {
    const EMPTY: &str = "没有运行时记录（进程刚起或还没调用过）";
    const WHERE: &str = "真数字看 `GET /api/plugins/stats`（或界面「插件 → 运行时台账」）";

    // 指定了 id 就先确认它真在插件目录里：不然「没有记录」和「没有这个插件」
    // 会挤成同一句话，用户分不清是该去调用一次还是该去装插件。
    let installed: Vec<String> = match only {
        Some(id) => {
            if load_installed_manifest(config, id).is_none() {
                return Err(format!(
                    "插件 `{id}` 不在 {} 里（先 `lumen plugin list` 看装了什么）",
                    config.plugins_dir.display()
                ));
            }
            vec![id.to_string()]
        }
        None => scan_manifests(config)
            .into_iter()
            .map(|(id, _)| id)
            .collect(),
    };

    if json {
        // 字段与 `GET /api/plugins/stats` 同形；这里只可能是空数组（见函数注释）。
        let payload = match only {
            Some(id) => serde_json::json!({ "plugins": [], "id": id, "note": EMPTY }),
            None => serde_json::json!({ "plugins": [], "note": EMPTY }),
        };
        let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
        println!("{text}");
        return Ok(());
    }

    if installed.is_empty() {
        println!("{} 里还没有插件。", config.plugins_dir.display());
        return Ok(());
    }
    println!("运行时台账：进程内数据，重启清零");
    for id in &installed {
        println!("  {id:<24} {EMPTY}");
    }
    println!("  · {WHERE}");
    Ok(())
}

/// 把列表拼成一行；空列表用 `empty` 兜底（免得打出一行只有标题的空话）。
fn join_or(items: &[String], sep: &str, empty: &str) -> String {
    if items.is_empty() {
        empty.to_string()
    } else {
        items.join(sep)
    }
}

/// 已装插件的清单；没装或清单坏了都当「没装」处理。
fn load_installed_manifest(config: &AppConfig, id: &str) -> Option<(PluginManifest, PathBuf)> {
    let dir = config.plugins_dir.join(id);
    PluginManifest::from_dir(&dir).ok().map(|m| (m, dir))
}

/// 页面不存在时的文案：顺手列出可用页面，用户不用再敲一次 `page list`。
fn missing_page(manifest: &PluginManifest, name: &str) -> String {
    let available: Vec<&str> = manifest
        .pages
        .iter()
        .map(|page| page.name.as_str())
        .collect();
    format!(
        "插件 `{}` 没有页面 `{name}`；可用：{}",
        manifest.id,
        if available.is_empty() {
            "（无）".to_string()
        } else {
            available.join(", ")
        }
    )
}

/// 解析页面文件，并做与 HTTP 接口同款的安全检查：必须以 `.html` 结尾、非绝对路径、
/// 不含 `..`，canonicalize 之后仍在插件目录内，且不超过 `MAX_PAGE_BYTES`。
fn resolve_page_path(dir: &Path, entry: &str) -> std::result::Result<PathBuf, String> {
    let relative = Path::new(entry);
    let escapes = relative
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir));
    if !entry.ends_with(".html") || relative.is_absolute() || entry.contains("..") || escapes {
        return Err(format!("页面路径越界：`{entry}`"));
    }
    let root = std::fs::canonicalize(dir).map_err(|e| format!("插件目录不可用：{e}"))?;
    let canonical =
        std::fs::canonicalize(root.join(relative)).map_err(|e| format!("页面文件不可用：{e}"))?;
    if !canonical.starts_with(&root) {
        return Err(format!("页面路径越界：`{entry}`"));
    }
    let meta = std::fs::metadata(&canonical).map_err(|e| format!("页面文件不可用：{e}"))?;
    if meta.len() > lumen_plugins::manifest::MAX_PAGE_BYTES {
        return Err(format!(
            "页面超过 {} KB 上限",
            lumen_plugins::manifest::MAX_PAGE_BYTES / 1024
        ));
    }
    Ok(canonical)
}

/// `plugin logs` 的筛选参数。
///
/// 收成一个结构体而不是继续加形参：`run_logs` 原本就七个参数，再补三个会踩
/// `clippy::too_many_arguments`；而这几项本来就是「一次查询」的一组输入。
struct LogsQuery<'a> {
    /// 每页条数（夹到 1..=500，默认 50）。
    limit: i64,
    /// 只看某个回合写的日志。
    session: Option<&'a str>,
    /// 等级阈值：只显示 ≥ 该级别的日志。
    level: Option<&'a str>,
    /// 时间下界（RFC3339，闭区间）。
    since: Option<&'a str>,
    /// 时间上界（RFC3339，闭区间）。
    until: Option<&'a str>,
    /// 游标：只显示比这一条更早的日志。
    before_id: Option<&'a str>,
    /// 消息内容的子串（大小写不敏感，`%`/`_` 按字面）；空 = 不搜。
    grep: Option<&'a str>,
}

/// CLI 里「空白 = 没传」的统一口径（和 HTTP 的 `non_empty` 一致）。
fn non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|text| !text.is_empty())
}

/// CLI 的时间参数：空白等于没传；非 RFC3339 就报错（文案对齐 HTTP 的 400，只是多了
/// 原始的输入，终端里能直接看出是哪个参数写错了）。
fn log_bound(raw: Option<&str>, name: &str) -> std::result::Result<Option<String>, String> {
    match non_empty(raw) {
        Some(raw) => lumen_store::normalize_log_since(raw)
            .map(Some)
            .ok_or_else(|| format!("{name} 需要 RFC3339 时间：{raw}")),
        None => Ok(None),
    }
}

/// `lumen plugin logs <id>`：打印最近的运行日志，`--clear` 清空，`--json` 给脚本用。
///
/// 筛选口径和 `GET /api/plugins/{id}/logs` **完全一致**：同一份
/// [`lumen_store::plugin_logs::PluginLogFilter`]、同一条 SQL，所以终端里 `--level warn`
/// 看到的行和页面上「≥ warn」看到的行是同一批，`--grep` 命中的行也和 `?search=` 同一批
/// （同一份 [`lumen_store::plugin_logs::like_pattern`]）。六个筛选可以任意叠加；参数写错
/// 就在终端报错，而不是静默退回全量——**除了 `--grep`**：搜索词超长只截断（并打印一行
/// 「已截断」），因为搜索框里粘错东西不该让命令失败。
///
/// 日志是插件调 `host_call("log")` 时宿主落库的，不依赖插件此刻还装着——
/// 卸载之后仍然能查到最后一次运行说过什么，所以这里不校验插件是否存在。
async fn run_logs(
    store: &lumen_store::Store,
    id: &str,
    query: LogsQuery<'_>,
    clear: bool,
    json: bool,
) -> std::result::Result<(), String> {
    // 清空不看筛选，而且放在参数校验之前：`--clear --since 昨天` 里那个非法时间串
    // 不该把「清空」这件事一起挡住（`--clear` 的语义本来就是「清掉这个插件的日志」）。
    if clear {
        let removed = store
            .clear_plugin_logs(id)
            .await
            .map_err(|e| e.to_string())?;
        if json {
            let value = serde_json::json!({ "id": id, "removed": removed });
            println!(
                "{}",
                serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
            );
        } else if removed == 0 {
            println!("· {} 没有日志可清", id);
        } else {
            println!("✓ 已清空 {id} 的 {removed} 条日志");
        }
        return Ok(());
    }

    // 空串/空白视为「不筛」，与 HTTP 的 `?sessionId=` / `?level=` 口径一致。
    let session = non_empty(query.session);
    let before_id = non_empty(query.before_id);
    let level = match non_empty(query.level) {
        Some(raw) => Some(
            lumen_store::plugin_logs::LogLevel::parse(raw).ok_or_else(|| {
                format!(
                    "未知的日志级别：{raw}（可选 {}）",
                    lumen_store::plugin_logs::LogLevel::NAMES
                )
            })?,
        ),
        None => None,
    };
    // 时间范围只收 RFC3339，归一成定长 UTC 毫秒串（存储层的字符串比较靠这个前提）。
    let since = log_bound(query.since, "since")?;
    let until = log_bound(query.until, "until")?;
    // 搜索词和 HTTP 走同一个归一：trim、空白等于不搜、超长按字符截断（不报错）。
    let search = lumen_store::plugin_logs::normalize_log_search(query.grep);
    if let (Some(since), Some(until)) = (since.as_deref(), until.as_deref()) {
        if since > until {
            return Err("since 不能晚于 until".to_string());
        }
    }

    let page = query.limit.clamp(1, lumen_store::PLUGIN_LOG_PAGE_MAX);
    let filter = lumen_store::plugin_logs::PluginLogFilter {
        plugin_id: id.to_string(),
        session_id: session.map(str::to_string),
        min_level: level,
        since: since.clone(),
        until: until.clone(),
        search: search.search.clone(),
        // 多取一条：`has_more` 靠「回来的行数 > page」判断。
        limit: page + 1,
        before_id: before_id.map(str::to_string),
    };
    let mut entries = store
        .list_plugin_logs_filtered(&filter)
        .await
        .map_err(|e| e.to_string())?;
    let has_more = entries.len() as i64 > page;
    entries.truncate(page as usize);
    let total = store
        .count_plugin_logs_filtered(&filter)
        .await
        .map_err(|e| e.to_string())?;
    // 四级计数是全量的（不受筛选影响），所以「只看 warn」时也能顺手告诉用户
    // 「一共 1 条 error、3 条 debug」，不必再来一次。
    let levels = store
        .plugin_log_levels(id)
        .await
        .map_err(|e| e.to_string())?;
    // 会话列：标题优先，没有标题/会话已删就回落到 id 前 12 位。未归属回合不进下拉，
    // 这里只看 `sessions`（orphan 在 CLI 里显示为 `-`）。
    let sessions: Vec<lumen_store::PluginLogSession> = store
        .plugin_log_sessions(id, lumen_store::PLUGIN_LOG_SESSION_LIMIT, since.as_deref())
        .await
        .map_err(|e| e.to_string())?
        .sessions
        .into_iter()
        .map(|row| lumen_store::PluginLogSession {
            id: row.session_id,
            title: row.title,
            count: row.total,
        })
        .collect();
    if json {
        let value = serde_json::json!({
            "id": id,
            "items": entries,
            "entries": entries,
            "total": total,
            "levels": levels,
            "since": since,
            "until": until,
            "hasMore": has_more,
            "sessions": sessions,
            "search": search.search,
            "searchTruncated": search.truncated,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if entries.is_empty() {
        let filtered = session.is_some()
            || level.is_some()
            || since.is_some()
            || until.is_some()
            || search.search.is_some()
            || before_id.is_some();
        if filtered {
            println!("· {} 在当前筛选下没有日志", id);
            return Ok(());
        }
        // 空有两种原因：还没打过日志，或者插件已经卸了。分清楚，别让人白等。
        let installed = store.get_plugin(id).await.is_ok();
        println!(
            "· {} 还没有输出日志{}",
            id,
            if installed {
                ""
            } else {
                "（这个插件目前也没安装）"
            }
        );
        return Ok(());
    }
    println!(
        "{} 的日志（显示 {} / 共 {} 条，新 → 旧）",
        id,
        entries.len(),
        total
    );
    if let Some(session) = session {
        let short: String = session.chars().take(12).collect();
        println!("会话筛选：{short}（完整 id：{session}）");
    }
    if let Some(level) = level {
        println!(
            "等级筛选：≥ {}（该插件全量：debug {} / info {} / warn {} / error {}）",
            level.as_str(),
            levels.debug,
            levels.info,
            levels.warn,
            levels.error
        );
    }
    match (since.as_deref(), until.as_deref()) {
        (Some(since), Some(until)) => println!("时间范围：{since} ～ {until}"),
        (Some(since), None) => println!("时间范围：{since} 之后"),
        (None, Some(until)) => println!("时间范围：{until} 之前"),
        (None, None) => {}
    }
    if let Some(pattern) = search.search.as_deref() {
        if search.truncated {
            println!("内容筛选：{pattern}（已截断到 200 字符）");
        } else {
            println!("内容筛选：{pattern}");
        }
    }
    println!(
        "{:<26} {:<12} {:<6} 插件：消息",
        "时间",
        match session {
            Some(session) => format!("会话[{}]", session.chars().take(12).collect::<String>()),
            None => "会话".to_string(),
        },
        "等级"
    );
    for entry in &entries {
        println!(
            "{}  {:<12}  {:<6} {}：{}",
            entry.at,
            session_cell(entry.session_id.as_deref(), &sessions),
            entry.level,
            entry.plugin_id,
            entry.message
        );
    }
    if has_more {
        // 游标就是这一页最后一条的 id：同毫秒的多条靠 `id DESC` 决胜，翻页不会重复。
        if let Some(last) = entries.last() {
            println!(
                "…还有更早的日志（继续翻：lumen plugin logs {id} --before-id {}）",
                last.id
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// `lumen plugin logs-export`：跨插件日志导出的 CLI 对等物
// ---------------------------------------------------------------------------

/// `logs-export --format` 的取值。
///
/// 用自己的一层枚举而不是 clap 的 `ValueEnum`：校验函数 [`parse_export_format`]
/// 要能给出和 HTTP 端点同一句话的文案（「format 只能是 csv 或 json（缺省 csv）」），
/// 而且 `http 400` ↔ `CLI 退出码 2` 的映射得由我们自己说了算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogsExportFormat {
    Csv,
    Json,
}

/// `--format` 的解析器：大小写与首尾空白不敏感，只认 `csv` / `json`。
///
/// 缺省值 `csv` 由 clap 的 `default_value` 给（走的是同一个解析器），所以
/// `--format ""` 这种显式空串也会被这里拒掉——HTTP 端点那边空串按「没传」处理，
/// 那是为了容忍手写 URL 时多一个 `format=`；命令行上手打一个空串就是写错了。
fn parse_export_format(raw: &str) -> std::result::Result<LogsExportFormat, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "csv" => Ok(LogsExportFormat::Csv),
        "json" => Ok(LogsExportFormat::Json),
        _ => Err("format 只能是 csv 或 json（缺省 csv）".to_string()),
    }
}

/// CSV 的一个字段：只有含分隔符/引号/换行时才加引号，引号按 RFC4180 双写。
///
/// **这是 `crates/lumen-api/src/routes/plugins.rs` 里同名函数的一份副本**，为什么
/// 不复用：那份是 `routes/plugins.rs` 的私有 `fn csv_field`（同文件里的
/// `ExportFormat` / `export_csv` 也是私有），CLI 侧拿不到它；而 `lumen-api` 不在这次
/// 改动的允许范围里。于是照抄这 6 行，规则与那份**逐字一致**：口径要改就两处一起改
/// （`routes/plugins.rs:813` 与这里），两边的测试各自钉住。
fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// 导出的 CSV 正文：UTF-8 BOM + 固定表头 + CRLF 行尾。
///
/// 同样是对 `routes/plugins.rs:830` 的 `export_csv` 的副本，理由同上（那份私有）。
/// 约定逐条对齐 HTTP 端点：
/// - **BOM 是刚需**：Excel 见到没有 BOM 的 UTF-8 会按本地代码页读，中文全变乱码；
/// - **CRLF 也是刚需**：RFC4180 的约定，也让 Excel 不会多出一整行空行；
/// - `message` 里的换行**原样保留**（引号内换行是合法 CSV），压成空格会改掉日志原文；
/// - 列固定为 `at,plugin,level,session,message`，没有 `id`（`id` 是宿主内部游标）。
fn export_csv(entries: &[lumen_store::plugin_logs::AggregateLogEntry]) -> String {
    /// 表头，同时钉住列序（HTTP 端点、文档、冒烟都按这个顺序）。
    const COLUMNS: [&str; 5] = ["at", "plugin", "level", "session", "message"];
    let mut body = String::from("\u{feff}");
    body.push_str(&COLUMNS.join(","));
    body.push_str("\r\n");
    for entry in entries {
        let row = [
            csv_field(&entry.at),
            csv_field(&entry.plugin_id),
            csv_field(&entry.level),
            csv_field(entry.session_id.as_deref().unwrap_or("")),
            csv_field(&entry.message),
        ];
        body.push_str(&row.join(","));
        body.push_str("\r\n");
    }
    body
}

/// `logs-export` 解析完、校验完的一次导出计划。
///
/// 与 HTTP 的 `AggregateLogExportPlan` 同构：`rows` 是「真正写进文件的行数上限」，
/// 取数时多要一行判 `hasMore`（探针行不进文件）。
#[derive(Debug)]
struct LogsExportPlan {
    filter: lumen_store::plugin_logs::AggregateLogFilter,
    rows: i64,
}

/// `--plugin` / `--search` / `--limit` / 时间窗 → 过滤器；所有参数校验都在这里。
///
/// 校验口径与 `GET /api/plugins/logs/export` **逐字同义**（同一个
/// `lumen_store::normalize_log_since`、同一个 `LogLevel::parse`、同一个
/// `normalize_log_search`），区别只在**提示的出口**：HTTP 用 400，这里把「参数错」
/// 与「运行错」分成两种错误（→ 退出码 2 / 1）。
///
/// 三处「截断而不是报错」与端点同口径（都只是防呆，不该让命令失败）：
/// 插件集合超 64 个、搜索词超 200 字符、`--limit` 越界。
fn logs_export_plan(
    plugin: &[String],
    level: Option<&str>,
    since: Option<&str>,
    until: Option<&str>,
    search: Option<&str>,
    session: Option<&str>,
    limit: Option<i64>,
) -> std::result::Result<LogsExportPlan, LogsExportError> {
    let rows = limit
        .unwrap_or(lumen_store::plugin_logs::PLUGIN_LOG_EXPORT_MAX)
        .clamp(1, lumen_store::plugin_logs::PLUGIN_LOG_EXPORT_MAX);
    // 等级：`all` 与「没传」同义；其余只认四级（大小写不敏感），别的值直接报错——
    // 静默降级只会让人以为「warn 的日志丢了」。
    let min_level = match non_empty(level) {
        Some(raw) if raw.eq_ignore_ascii_case("all") => None,
        Some(raw) => Some(
            lumen_store::plugin_logs::LogLevel::parse(raw).ok_or_else(|| {
                LogsExportError::usage(format!(
                    "未知的日志级别：{raw}（可选 all / {}）",
                    lumen_store::plugin_logs::LogLevel::NAMES
                ))
            })?,
        ),
        None => None,
    };
    // 时间：严格 RFC3339，归一成定长 UTC 毫秒串（存储层的字符串比较靠这个前提）。
    let since = logs_export_bound(since, "since")?;
    let until = logs_export_bound(until, "until")?;
    if let (Some(since), Some(until)) = (since.as_deref(), until.as_deref()) {
        if since > until {
            return Err(LogsExportError::usage("since 不能晚于 until".to_string()));
        }
    }
    // 插件集合：去空白、丢空项、按首次出现去重、保序，最多 64 个（超了截断 + warn）。
    let (plugins, distinct, dropped) = logs_export_plugins(plugin);
    if dropped > 0 {
        eprintln!(
            "! --plugin 给了 {distinct} 个（去重后），超过上限 {}，只保留前 {} 个（丢掉 {dropped} 个）",
            lumen_store::plugin_logs::AGGREGATE_PLUGIN_MAX,
            lumen_store::plugin_logs::AGGREGATE_PLUGIN_MAX
        );
    }
    // 搜索词：trim、空白等于不搜、超长按字符截断（不报错，但要说一声）。
    let search = lumen_store::plugin_logs::normalize_log_search(search);
    if search.truncated {
        eprintln!(
            "! --search 超过 {} 字符，已截断为前 {} 个字符",
            lumen_store::plugin_logs::PLUGIN_LOG_SEARCH_MAX,
            lumen_store::plugin_logs::PLUGIN_LOG_SEARCH_MAX
        );
    }
    Ok(LogsExportPlan {
        filter: lumen_store::plugin_logs::AggregateLogFilter {
            session_id: logs_export_session(session)?,
            min_level,
            since,
            until,
            plugins,
            search: search.search,
            // 只是让过滤器自身自洽：真正的行数走 `export_aggregate_logs` 的显式参数
            // （那条路不会被 `normalized()` 夹到分页的 501）。
            limit: rows + 1,
            // 导出不接游标：CLI 也没有这个参数，留着 `None` 表明「快照，不续传」。
            before_id: None,
        },
        rows,
    })
}

/// `--plugin` 去重后的集合（`None` = 不筛）、去重后的个数、以及「被丢掉多少个」。
///
/// 截断口径与存储层的 `AggregateLogFilter::plugin_ids` 一致：去首尾空白、丢空串、
/// 按首次出现去重（保序）、最多 [`AGGREGATE_PLUGIN_MAX`] 个。返回丢弃数是为了让
/// 调用方能打一行 warn——「你给了 70 个，我只用了前 64 个」必须说清楚。
fn logs_export_plugins(plugin: &[String]) -> (Option<Vec<String>>, usize, usize) {
    let mut out: Vec<String> = Vec::new();
    for raw in plugin {
        // `value_delimiter = ','` 已经把逗号切开了，但 `--plugin "a, b"` 仍会带空白，
        // 手写时也可能出现 `a,,b` 这种空项。
        let id = raw.trim();
        if id.is_empty() || out.iter().any(|seen| seen == id) {
            continue;
        }
        out.push(id.to_string());
    }
    let distinct = out.len();
    out.truncate(lumen_store::plugin_logs::AGGREGATE_PLUGIN_MAX);
    let dropped = distinct.saturating_sub(out.len());
    let plugins = if out.is_empty() { None } else { Some(out) };
    (plugins, distinct, dropped)
}

/// CLI 的时间参数：直接复用 `logs` 子命令的 [`log_bound`]，只把「失败」升格成
/// **参数错误**（→ 退出码 2）。
///
/// 复用而不是照抄：时间口径（严格 RFC3339 + 归一成定长 UTC 毫秒串）是两条命令共用的
/// 契约，两份实现迟早会漂。
fn logs_export_bound(
    raw: Option<&str>,
    name: &str,
) -> std::result::Result<Option<String>, LogsExportError> {
    log_bound(raw, name).map_err(LogsExportError::usage)
}

/// `--session` 归一：空白等于不筛；超过 [`SESSION_FILTER_MAX`] 是参数错误（退出码 2）。
///
/// 与 HTTP 的 `aggregate_session` 同一条规则，包括**不截断**：截断会静默换成另一个
/// （或不存在的）会话，导出看起来成功、只是少了几行，比一句「参数错了」难查得多。
/// 会话不存在**不是**错误——日志是历史事实，会话删了、归档了，档案仍然要能导出来。
fn logs_export_session(raw: Option<&str>) -> std::result::Result<Option<String>, LogsExportError> {
    match non_empty(raw) {
        None => Ok(None),
        Some(id) if id.chars().count() > lumen_store::plugin_logs::SESSION_FILTER_MAX => {
            Err(LogsExportError::usage(format!(
                "--session 最多 {} 个字符",
                lumen_store::plugin_logs::SESSION_FILTER_MAX
            )))
        }
        Some(id) => Ok(Some(id.to_string())),
    }
}

/// 导出的两种失败：参数写错（退出码 2）与运行出错（退出码 1）。
///
/// 分开是因为脚本要靠退出码分支：`2` 表示「重打一遍参数就好」，`1` 表示「库/磁盘/
/// 环境有问题」。HTTP 端点那边两者都是 400，CLI 这边必须区分。
#[derive(Debug)]
enum LogsExportError {
    /// 命令行用法错了：退出码 [`LOGS_EXPORT_EXIT_USAGE`]。
    Usage(String),
    /// 运行期失败（打开库、查询、写文件）：退出码 1。
    Runtime(String),
}

impl LogsExportError {
    fn usage(message: String) -> Self {
        Self::Usage(message)
    }

    fn runtime(message: String) -> Self {
        Self::Runtime(message)
    }

    /// 这个错误对应的进程退出码。
    fn code(&self) -> i32 {
        match self {
            Self::Usage(_) => LOGS_EXPORT_EXIT_USAGE,
            Self::Runtime(_) => 1,
        }
    }

    /// 给终端看的那句话（两种错误都带 `✗` 前缀打印，只是退出码不同）。
    fn message(&self) -> &str {
        match self {
            Self::Usage(message) | Self::Runtime(message) => message,
        }
    }
}

/// `--meta` 的落点。
#[derive(Debug, Clone, PartialEq, Eq)]
enum MetaTarget {
    /// 没给 `--meta`。
    Off,
    /// `--meta` 不带值：落在导出文件旁边。
    Beside,
    /// `--meta <path>`：显式路径（可能是个目录）。
    Explicit(PathBuf),
}

/// 把 `--meta` 的三种形态翻译成落点，并把不自洽的组合挡在**参数错误**（退出码 2）。
///
/// 之所以在这里就报而不等到写完正文：`--out - --meta` 这种组合「导出能成功、meta
/// 没地方写」，真让它跑下去，用户从管道里拿到一份完整 CSV、却只看到一个退出码 2 的
/// 错误——两件事都是真的，但顺序反了会让人以为文件也废了。参数错就在开跑前说。
fn logs_export_meta_target(
    raw: Option<&str>,
    out: &str,
    format: LogsExportFormat,
) -> std::result::Result<MetaTarget, LogsExportError> {
    let target = match raw {
        None => return Ok(MetaTarget::Off),
        // `--meta ""` 与 `--meta` 同义：clap 的 `default_missing_value` 就是空串。
        Some(value) if value.trim().is_empty() => MetaTarget::Beside,
        Some(value) => MetaTarget::Explicit(PathBuf::from(value)),
    };
    if format == LogsExportFormat::Json {
        return Err(LogsExportError::usage(
            "--meta 只对 csv 生效：json 导出本身已经带 exportedAt/filters/count/hasMore"
                .to_string(),
        ));
    }
    if target == MetaTarget::Beside && out == "-" {
        return Err(LogsExportError::usage(
            "--meta 不带值时得知道写在哪个文件旁边：--out - 是标准输出（改成 --meta <path>）"
                .to_string(),
        ));
    }
    Ok(target)
}

/// 一次交付的结果：写 meta 要用它对齐时间戳，`--out -` 时还要用它给摘要。
///
/// 落文件时 `sha256`/`bytes` 不会被直接采信——[`write_meta_sidecar`] 会回读磁盘再算
/// 一遍，这里留一份是为了「正文只进了管道、没有文件可回读」的那条路。
struct ExportWritten {
    exported_at: String,
    sha256: String,
    bytes: usize,
}

/// 参数错误的退出码：和 clap 自己的参数解析失败一致（`2`）。
const LOGS_EXPORT_EXIT_USAGE: i32 = 2;

/// `logs-export` 的一组入参（clap 那边拆不开，这里收成一个结构体）。
///
/// 收成结构体而不是继续加形参：`clippy::too_many_arguments` 只是表面理由，真正的
/// 理由是这八项本来就是「一次导出」的一组输入，摆在一起读得出来源。
struct LogsExportArgs {
    format: LogsExportFormat,
    out: String,
    level: Option<String>,
    since: Option<String>,
    until: Option<String>,
    plugin: Vec<String>,
    search: Option<String>,
    /// 只导出这个会话写的日志；空白 = 不筛（`Option<String>` 是给 clap 的，
    /// 校验在 [`logs_export_session`]）。
    session: Option<String>,
    limit: Option<i64>,
    /// `--all`：一次导出当前筛选下的全部历史（分窗 + 分份），不是只导最新一批。
    all: bool,
    /// `--all` 的份数上限（`None` = 缺省 40）。
    max_pages: Option<i64>,
    /// `--all` 的行数上限（`None` = 缺省 200000；`Some(0)` = 不限）。
    max_rows: Option<i64>,
    /// `None` = 不要旁挂；`Some("")` = `--meta` 不带值（自己算路径）；
    /// `Some(path)` = 用户指定（可能是目录）。
    meta: Option<String>,
    data_dir: Option<PathBuf>,
}

/// `--all` 分窗导出的两个安全阀（`--max-pages` / `--max-rows`）。
///
/// 不开 `--all` 时它就是个「关着的」占位：`enabled == false`，导出走原来那条
/// 「取一窗、写一份」的路，行为一字不差。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ExportAll {
    enabled: bool,
    /// 最多写几份（每份最多 `plan.rows` 行）。
    max_pages: i64,
    /// 累计导到多少行就停；`0` = 不设上限。
    max_rows: i64,
}

/// `--max-pages` 的缺省值：40 × 5000 行 = 20 万，正好等于 `--max-rows` 的缺省值。
///
/// 两个缺省值互相兜底，是为了让「忘了加筛选条件」的那次导出不会在终端里跑上几分钟：
/// 谁先到都算「这一批够多了，要更多就给我一个更窄的筛选」。
const LOGS_EXPORT_ALL_MAX_PAGES: i64 = 40;

/// `--max-rows` 的缺省值（`0` 在命令行上表示「不限」）。
const LOGS_EXPORT_ALL_MAX_ROWS: i64 = 200_000;

/// 校验 `--all` 那一组参数。
///
/// 三个都是**参数错误**（退出码 2），不是运行错误：它们和 `--format xml` 一样属于
/// 「改命令行再来」，而且要在碰任何文件之前就报出来。特别是不开 `--all` 却给了
/// `--max-pages` / `--max-rows`：一次导出只有一个「批」，没有「页」可数，静默忽略
/// 会让用户以为自己设的上限生效了。
fn logs_export_all_options(
    all: bool,
    max_pages: Option<i64>,
    max_rows: Option<i64>,
) -> std::result::Result<ExportAll, LogsExportError> {
    if !all {
        let stray = match (max_pages.is_some(), max_rows.is_some()) {
            (true, true) => Some("--max-pages` / `--max-rows"),
            (true, false) => Some("--max-pages"),
            (false, true) => Some("--max-rows"),
            (false, false) => None,
        };
        if let Some(stray) = stray {
            return Err(LogsExportError::usage(format!(
                "`{stray}` 只和 `--all` 一起用：不开 `--all` 只导最新一批，没有「页」可数"
            )));
        }
        return Ok(ExportAll {
            enabled: false,
            max_pages: LOGS_EXPORT_ALL_MAX_PAGES,
            max_rows: LOGS_EXPORT_ALL_MAX_ROWS,
        });
    }
    let max_pages = max_pages.unwrap_or(LOGS_EXPORT_ALL_MAX_PAGES);
    if max_pages < 1 {
        return Err(LogsExportError::usage(
            "`--max-pages` 至少是 1（一次导出至少一份；要一份都别导就别跑这条命令）".to_string(),
        ));
    }
    let max_rows = max_rows.unwrap_or(LOGS_EXPORT_ALL_MAX_ROWS);
    if max_rows < 0 {
        return Err(LogsExportError::usage(
            "`--max-rows` 不能是负数（0 表示不限）".to_string(),
        ));
    }
    Ok(ExportAll {
        enabled: true,
        max_pages,
        max_rows,
    })
}

/// `logs-export` 的入口：参数错误 → 退出码 2，运行错误 → 退出码 1。
///
/// 两条失败路径的 `✗` 前缀一致（和 `plugin` 其它子命令一样），区别只在退出码——
/// 脚本要能分开「改参数再来」和「环境有问题」。
fn logs_export_from_args(args: LogsExportArgs) -> i32 {
    match logs_export_inner(args) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("✗ {}", error.message());
            error.code()
        }
    }
}

/// `logs-export` 的本体：先校验参数（不碰磁盘），再打开库、查、写。
///
/// 顺序是有意的：参数错了不该先去建数据目录——`--format csv --since 昨天` 里的
/// 非法时间应该在动任何文件之前就被挡住。
fn logs_export_inner(args: LogsExportArgs) -> std::result::Result<(), LogsExportError> {
    let plan = logs_export_plan(
        &args.plugin,
        args.level.as_deref(),
        args.since.as_deref(),
        args.until.as_deref(),
        args.search.as_deref(),
        args.session.as_deref(),
        args.limit,
    )?;
    // `--meta` 的落点先算明白：`--format json` 与 `--out -` 不带值都是**参数错误**，
    // 得在碰任何文件之前就退出码 2（见 [`logs_export_meta_target`] 的注释）。
    let meta = logs_export_meta_target(args.meta.as_deref(), &args.out, args.format)?;
    // `--all` 那一组同样是纯参数校验（不碰磁盘），排在开库之前。
    let all = logs_export_all_options(args.all, args.max_pages, args.max_rows)?;
    // 多份文件没法共用一个显式路径：`--meta <path>` 只对「一份」有意义，所以
    // `--all` 只接受「不带值」（每份 CSV 旁边落一份同名 .meta.json）。这是**参数
    // 组合**的错误，不能等第一份写完、要写第二份时才发现没地方落。
    if all.enabled {
        if let MetaTarget::Explicit(path) = &meta {
            return Err(LogsExportError::usage(format!(
                "`--all` 时 `--meta` 只能不带值：一份文件配一份同名 .meta.json，而 {} 只能装一份（多份没法共用一个路径）",
                path.display()
            )));
        }
    }

    // 数据目录解析与 `logs` 一样走 `AppConfig::resolve`；`ensure_dirs` **不调用**：
    // 导出只读一份已有的库，不需要 `sessions/`、`files/`、`plugins/` 这几个目录。
    let config = AppConfig::resolve(args.data_dir, None)
        .map_err(|e| LogsExportError::runtime(e.to_string()))?;
    let db_path = config.db_path();
    if !db_path.exists() {
        // 没有库 = 这个宿主从来没写过日志。不去 `Store::open`（那会建库 + 跑迁移），
        // 直接给一份空档案，形状仍然合法：下游脚本不用为「空库」写第二个分支。
        let empty: Vec<lumen_store::plugin_logs::AggregateLogEntry> = Vec::new();
        let written = write_export_body(&args.out, args.format, &plan, &empty, false)?;
        return write_meta_sidecar(
            &meta,
            &args.out,
            args.format,
            &plan,
            &empty,
            false,
            &written,
        );
    }
    let store =
        lumen_store::Store::open(&db_path).map_err(|e| LogsExportError::runtime(e.to_string()))?;
    run_logs_export(&store, args.format, &args.out, plan, &meta, &all)
}

/// 把已经取到的行渲染成 CSV / JSON 并交付（stdout 或文件）。
///
/// 单独抽出来是为了「空库」那条路：它没有 `Store`，但输出形状必须和正常路径一样。
///
/// 返回值把 `exportedAt` 一起交出去：`--meta` 要写的时间和这份正文里的时间是同一
/// 时刻（两处各取一次 `now_iso` 会差几毫秒，事后对账就成了「文件说 10:00:00.001、
/// meta 说 10:00:00.004」这种没法解释的差）。
fn write_export_body(
    out: &str,
    format: LogsExportFormat,
    plan: &LogsExportPlan,
    entries: &[lumen_store::plugin_logs::AggregateLogEntry],
    has_more: bool,
) -> std::result::Result<ExportWritten, LogsExportError> {
    let exported_at = lumen_core::time::now_iso();
    let body = render_export_body(format, plan, entries, has_more, &exported_at);
    let written = ExportWritten {
        sha256: lumen_plugins::registry::sha256_hex(body.as_bytes()),
        bytes: body.len(),
        exported_at,
    };

    if out == "-" {
        // 不用 `println!`：`--out -` 的约定是「字节就是正文」，多一个换行就破坏了
        // 「和 HTTP 下载的附件逐字节可比」这件事。
        let mut stdout = std::io::stdout().lock();
        stdout
            .write_all(body.as_bytes())
            .and_then(|()| stdout.flush())
            .map_err(|e| LogsExportError::runtime(format!("写标准输出失败：{e}")))?;
    } else {
        std::fs::write(out, body.as_bytes())
            .map_err(|e| LogsExportError::runtime(format!("写入 {out} 失败：{e}")))?;
        // 落到文件时给一行人话（stdout 是干净的，这句话不会污染任何管道）。
        eprintln!(
            "✓ 已导出 {} 行到 {out}（{}）",
            entries.len(),
            format_name(format)
        );
    }
    if has_more {
        // 截断提示统一走 stderr：`--out -` 时 stdout 要给下游解析，混一行中文就废了。
        eprintln!(
            "… 还有更多日志（已导出前 {} 行；收窄 since/until 或降低 limit 继续）",
            plan.rows
        );
    }
    Ok(written)
}

/// 正文渲染成字符串（CSV 带 BOM + 表头，JSON 带 `exportedAt`/`filters`）。
///
/// 抽出来是因为一条正文要落三种地方：stdout、单个文件、`--all` 的每一份文件。
/// 三种地方的字节必须一模一样（「附件和 stdout 逐字节可比」是这条命令的承诺），
/// 所以**只有渲染这一个入口**，谁调用都一样。
fn render_export_body(
    format: LogsExportFormat,
    plan: &LogsExportPlan,
    entries: &[lumen_store::plugin_logs::AggregateLogEntry],
    has_more: bool,
    exported_at: &str,
) -> String {
    match format {
        LogsExportFormat::Csv => export_csv(entries),
        LogsExportFormat::Json => serde_json::json!({
            "exportedAt": exported_at,
            // 回显**归一后**的条件（`level` 的大小写、`since` 的毫秒串、搜索词的
            // trim + 截断都在这一层生效），字段名与 HTTP 端点完全一致。
            "filters": {
                "session": plan.filter.session_id,
                "level": plan.filter.min_level.map(|level| level.as_str()),
                "since": plan.filter.since,
                "until": plan.filter.until,
                "plugin": plan.filter.plugins,
                "search": plan.filter.search,
            },
            "count": entries.len(),
            "hasMore": has_more,
            "items": entries,
        })
        // `Value` 的 Display 就是紧凑 JSON，不会失败，所以这里是纯字符串拼装。
        .to_string(),
    }
}

/// 正文里的人话里要写格式名：`（csv）` / `（json）`。
fn format_name(format: LogsExportFormat) -> &'static str {
    match format {
        LogsExportFormat::Csv => "csv",
        LogsExportFormat::Json => "json",
    }
}

/// 写旁挂 meta 文件：`{kind, version, exportedAt, format, filters, count, hasMore, file}`。
///
/// **顺序是有讲究的**：调用点保证「导出文件已经落盘」之后才进来，这里再回读它算
/// sha256，最后才写 meta。反过来（先算 hash 再写正文）会得到一份摘要和文件对不上的
/// meta——而这份 meta 的全部意义就是让事后核对能对上。
///
/// 失败语义：正文已经写成功、只有 meta 写失败时，**不删导出文件**（用户要的是它），
/// 把「导出文件已写成功，meta 写入失败」讲清楚并返回运行错误（退出码 1）。
fn write_meta_sidecar(
    target: &MetaTarget,
    out: &str,
    format: LogsExportFormat,
    plan: &LogsExportPlan,
    entries: &[lumen_store::plugin_logs::AggregateLogEntry],
    has_more: bool,
    written: &ExportWritten,
) -> std::result::Result<(), LogsExportError> {
    if *target == MetaTarget::Off {
        return Ok(());
    }

    // 落文件时**回读磁盘**再算一遍：`fs::write` 只承诺把字节交给内核，回读这一步
    // 顺带确认「用户真能拿到这么多字节」（也是 smoke 里 `sha256sum` 对得上的前提）。
    let (file_name, bytes, sha256) = if out == "-" {
        // `--out -` 只认显式路径（见 [`logs_export_meta_target`]）：正文已经进了管道，
        // 没有文件可回读，能对账的只有「我们发出去的那串字节」。
        ("-".to_string(), written.bytes, written.sha256.clone())
    } else {
        let path = PathBuf::from(out);
        let raw = std::fs::read(&path).map_err(|e| {
            LogsExportError::runtime(format!(
                "导出文件已写成功（{out}），但算 sha256 前读回失败：{e}"
            ))
        })?;
        (
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| out.to_string()),
            raw.len(),
            lumen_plugins::registry::sha256_hex(&raw),
        )
    };

    let meta_path = meta_sidecar_path(target, &PathBuf::from(out));
    let body = serde_json::json!({
        "kind": "lumen.plugin-logs.export",
        "version": 1,
        "exportedAt": written.exported_at,
        "format": match format {
            LogsExportFormat::Csv => "csv",
            LogsExportFormat::Json => "json",
        },
        "filters": {
            // 字段名与 JSON 导出 / HTTP 端点一致；只有 `limit` 是 meta 独有——
            // 导出文件本身看不出「当时最多要了几行」，而它正是「我是不是漏了」的关键。
            "session": plan.filter.session_id,
            "level": plan.filter.min_level.map(|level| level.as_str()),
            "since": plan.filter.since,
            "until": plan.filter.until,
            "plugin": plan.filter.plugins,
            "search": plan.filter.search,
            // 实际生效的行数上限（夹取之后），不是命令行原样传进来的那个数。
            "limit": plan.rows,
        },
        "count": entries.len(),
        "hasMore": has_more,
        "file": {
            "name": file_name,
            "bytes": bytes,
            "sha256": sha256,
        },
    });
    // 美化过再落盘：这份文件是给人 `cat` 的（字段少、层级浅，紧凑省下的那几十字节
    // 不值得让人眯着眼睛读一行）。
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&body).unwrap_or_else(|_| body.to_string())
    );
    std::fs::write(&meta_path, text.as_bytes()).map_err(|e| {
        LogsExportError::runtime(format!(
            "导出文件已写成功（{out}），meta 写入失败：{}：{e}（导出文件保留，没删）",
            meta_path.display()
        ))
    })?;
    eprintln!(
        "✓ 已写旁挂元数据 {}（sha256 {}）",
        meta_path.display(),
        sha256
    );
    Ok(())
}

/// 旁挂文件最终落在哪。
///
/// 两种形态共用一套命名：导出文件的**主干名** + `.meta.json`（`logs.csv` →
/// `logs.meta.json`）。显式路径指向一个已存在的目录时也用同一套名字——这样
/// 「`--meta`」和「`--meta <那个目录>`」落出来的文件名一样，脚本里可以互换。
fn meta_sidecar_path(target: &MetaTarget, export_path: &std::path::Path) -> PathBuf {
    match target {
        // `Off` 在调用点提前返回；这里给个和 `Beside` 一样的答案，免得写 `panic!`。
        MetaTarget::Off | MetaTarget::Beside => {
            export_path.with_file_name(sidecar_name(export_path))
        }
        MetaTarget::Explicit(path) if path.is_dir() => path.join(sidecar_name(export_path)),
        MetaTarget::Explicit(path) => path.clone(),
    }
}

/// `logs.csv` → `logs.meta.json`；没有扩展名（`logs`）时也是 `logs.meta.json`。
///
/// `--out -` 落进目录（`--meta <目录>`）时主干名是个 `-`，写出来会是 `-.meta.json`——
/// 那是给人看的文件名里最没用的一种，所以这里回落到默认主干名。
fn sidecar_name(export_path: &std::path::Path) -> String {
    let stem = export_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty() && stem != "-")
        .unwrap_or_else(|| "lumen-plugin-logs".to_string());
    format!("{stem}.meta.json")
}

/// `--all` 的分窗游标：**本窗最后一行的 `(at, id)`**。
///
/// 为什么不能只看 `at`（这是整个分窗逻辑里唯一的非显然处）：
///
/// - SQL 的排序键是 `at DESC, id DESC`，所以「翻到哪了」本来就是一个二元组；
/// - `--until` 是**闭区间**（`AGGREGATE_WHERE` 里是 `at <= ?2`）。同一毫秒里有多条
///   日志时，第 N 窗只可能带走其中 id 较大的那几条，下一窗若用 `until = 这一毫秒`
///   必然把它们**再取一遍**——闭区间表达不了「同一毫秒里 id 更小的那些」；
/// - 那用「`at` 减 1 毫秒」当严格小于行不行？不行：`until` 归一化之后是定长毫秒串
///   （`normalize_log_since` → `.123Z`），写不进 `.1229` 这种更细的刻度，于是同一
///   毫秒里**没被上一窗带走的行会被永久漏掉**——重了还能去重，漏了就补不回来。
///
/// 所以窗与窗之间按 `(at, id)` 去重：`at` 与游标不同的行一律是新行；`at` 与游标
/// 相同、但 `id` 不在 [`ExportCursor::ids`] 里的行才是新行。得到的既不重也不漏，
/// 而且游标永远指向「真实存在过的一行」，用户拿它当 `--until` 也说得通。
struct ExportCursor {
    /// 本窗最后一行的 `at`：也是下一窗的 `until`（闭区间，靠 id 去重兜住重叠）。
    at: String,
    /// 这一毫秒上**已经导出过**的 id。可能跨好几窗累积——同一毫秒的行比一窗还多时，
    /// 每窗都只推得动一点点（见 [`run_logs_export_all`] 的病态数据说明）。
    ids: HashSet<String>,
}

/// 一次分窗取数的结果。
struct ExportWindow {
    /// 去重之后的新行（新 → 旧），已经截到「一窗最多 `rows` 行」。
    entries: Vec<lumen_store::plugin_logs::AggregateLogEntry>,
    /// SQL 里还有更早的行（多要的那一行回来了）：这一窗不是终点。
    probe: bool,
    /// 这一窗实际用的 `until`（`--out` 那一份的 meta 要回显「这一段盖到哪」）。
    until: Option<String>,
    /// 被 `(at, id)` 去重丢掉的重复行数（汇总里报一次「边界重复被吃掉了多少行」）。
    duplicates: usize,
    /// 这一窗之后**第一行没进本窗**的行的 `at`（`None` = SQL 里没有更早的行了）。
    /// 收尾时用它判断「最后那一毫秒是不是被切开了」——只看「本窗满没满」是判不出来的：
    /// 满窗不代表下一行的 `at` 与最后一行相同。
    next_at: Option<String>,
}

/// 取一窗：`until` 用游标的 `at`（首窗用用户给的 `--until`），多要一行判「还有没有」。
fn fetch_export_window(
    runtime: &tokio::runtime::Runtime,
    store: &lumen_store::Store,
    template: &lumen_store::plugin_logs::AggregateLogFilter,
    rows: i64,
    cursor: Option<&ExportCursor>,
) -> std::result::Result<ExportWindow, LogsExportError> {
    let mut filter = template.clone();
    let until = match cursor {
        Some(cursor) => Some(cursor.at.clone()),
        None => template.until.clone(),
    };
    filter.until = until.clone();
    // 多要几行：`+1` 是「探针」（要回这一行就说明后面还有），再 `+` 上已经被去重
    // 吃掉的那些行（上一窗同一毫秒导出的 id 数），否则同一毫秒的行多到把一窗填满时，
    // 这一窗会全是重复行、游标推不动。存储层把请求夹在 `PLUGIN_LOG_EXPORT_FETCH_MAX`
    // （5001）以内，真撞上「一毫秒 > 5001 行」才需要用户提高 `--limit`。
    //
    // **顺序很重要**：先按 `(at, id)` 去重、再截到 `rows` 行。闭区间的 `until`
    // 会把上一窗最后一毫秒的行再送一遍，那一行不算这一窗的额度（否则每一窗都
    // 少给一行，`--limit 3` 会变成每份 2 行）。
    let overlap = cursor.map_or(0, |cursor| cursor.ids.len() as i64);
    let fetched = runtime
        .block_on(store.export_aggregate_logs(&filter, rows + 1 + overlap))
        .map_err(|e| LogsExportError::runtime(e.to_string()))?;
    // 回来的行数比一窗要的多 = 后面还有行（保守判定，和不开 `--all` 时 `hasMore`
    // 的算法是同一套；请求量被存储层夹小过时这个比较依然成立）。
    let sql_has_more = fetched.len() as i64 > rows;
    let mut duplicates = 0usize;
    let mut fresh: Vec<lumen_store::plugin_logs::AggregateLogEntry> = match cursor {
        // 首窗没有上一窗，没有「已导出的同毫秒行」这回事。
        None => fetched,
        Some(cursor) => fetched
            .into_iter()
            .filter(|row| {
                let duplicated = row.at == cursor.at && cursor.ids.contains(&row.id);
                if duplicated {
                    duplicates += 1;
                }
                !duplicated
            })
            .collect(),
    };
    let probe = sql_has_more || fresh.len() as i64 > rows;
    let next_at = fresh.get(rows as usize).map(|row| row.at.clone());
    fresh.truncate(rows as usize);
    Ok(ExportWindow {
        entries: fresh,
        probe,
        until,
        duplicates,
        next_at,
    })
}

/// `--all` 停下来的原因。三种都意味着「后面可能还有更早的日志」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportStop {
    /// 累计行数到了 `--max-rows`。
    MaxRows,
    /// 份数到了 `--max-pages`。
    MaxPages,
    /// 同一毫秒的行比一窗还多，游标推不动了（病态数据，见 [`run_logs_export_all`]）。
    Stuck,
    /// 库里有一行的 `at` 不是定长毫秒串：拿它当 `--until` 会被归一化成 `None`
    /// （等于不限时间），下一窗又会从最新一页重来——重复且停不下来。
    BadCursor,
}

/// 一份文件的路径：`/tmp/x.csv` → `/tmp/x-part01.csv`；扩展名跟 `--format` 走。
///
/// 主干名取自 `--out` 原路径（不带扩展名那部分），所以同一批导出的每一份都落在
/// 用户点名的那个目录里。目录部分为空（`--out x.csv`）时就是当前目录的相对名。
fn part_path(out: &str, page: i64, format: LogsExportFormat) -> PathBuf {
    let path = Path::new(out);
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty() && stem != "-")
        .unwrap_or_else(|| "lumen-plugin-logs".to_string());
    let name = format!("{stem}-part{page:02}.{}", format_name(format));
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => PathBuf::from(name),
    }
}

/// 把定长 UTC 毫秒串（`2026-12-01T00:00:00.123Z`）往前挪 1 毫秒。
///
/// 为什么要这条：`--until` 是闭区间，而「下一段从哪接着导」需要**严格小于**某个
/// 时刻。`lumen-server` 没有 chrono 依赖（`Cargo.toml` 不在这条改动的范围里），而
/// `until` 归一化之后只认毫秒串，于是「闭区间 + 往前挪 1 毫秒」就是严格小于——
/// 日期进位只能在字符串上算。输入形状本来就只有定长 24 字符这一种（
/// `lumen_store::plugin_logs::normalize_log_since` 的产物），别的形状一律返回 `None`，
/// 让调用点退回闭区间的写法，而不是猜。
fn previous_millisecond(at: &str) -> Option<String> {
    let digits = |range: std::ops::Range<usize>| at.get(range)?.parse::<u32>().ok();
    if at.len() != 24
        || !at.is_char_boundary(24)
        || at.as_bytes()[23] != b'Z'
        || at.as_bytes()[19] != b'.'
        || at.as_bytes()[16] != b':'
        || at.as_bytes()[13] != b':'
        || at.as_bytes()[10] != b'T'
        || at.as_bytes()[7] != b'-'
        || at.as_bytes()[4] != b'-'
    {
        return None;
    }
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    let millis = digits(20..23)?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
        || millis > 999
    {
        return None;
    }
    let stamp = |year: u32, month: u32, day: u32, hour: u32, minute: u32, second: u32, millis| {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
    };
    if millis >= 1 {
        return Some(stamp(year, month, day, hour, minute, second, millis - 1));
    }
    if second >= 1 {
        return Some(stamp(year, month, day, hour, minute, second - 1, 999));
    }
    if minute >= 1 {
        return Some(stamp(year, month, day, hour, minute - 1, 59, 999));
    }
    if hour >= 1 {
        return Some(stamp(year, month, day, hour - 1, 59, 59, 999));
    }
    let (year, month, day) = previous_day(year, month, day)?;
    Some(stamp(year, month, day, 23, 59, 59, 999))
}

/// 前一天（含跨月与跨年；闰年规则与 `lumen_core::time` 一样是公历那套）。
fn previous_day(year: u32, month: u32, day: u32) -> Option<(u32, u32, u32)> {
    if day > 1 {
        return Some((year, month, day - 1));
    }
    if month > 1 {
        return Some((year, month - 1, days_in_month(year, month - 1)));
    }
    Some((year.checked_sub(1)?, 12, 31))
}

/// 这个月的天数（只对 `1..=12` 有意义）。
fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// `--all` 的一窗之后，把「这一份该写几行」收在整毫秒的边界上。
///
/// 为什么非要在毫秒边界上切：续导提示给的是「最后一行的 `at` 的前一毫秒」，这个
/// 写法只在**那一毫秒的行全都进了这一份**时才不重不漏。同一毫秒里 id 更小的行本来
/// 就在更后面（`at DESC, id DESC`），所以只要不把一毫秒切开，剩下的行就都还在
/// 下一段里；切开了，用前一毫秒续导会漏掉被切走的那半毫秒。
///
/// `keep` 是「按行数算的切点」（`--max-rows` 可能就是切在这里）：把同一毫秒的行
/// **一并带进这一份**，宁可多几行也不留半毫秒。切点若一路退到窗口末尾（`keep ==
/// len`），说明这一毫秒可能还延续到窗口之外（`probe`），那种情况由调用点用「闭区间 +
/// 去重」的说法提示用户，这里不猜。
fn keep_whole_millisecond(
    entries: &[lumen_store::plugin_logs::AggregateLogEntry],
    keep: usize,
) -> usize {
    let mut cut = keep.min(entries.len());
    while cut > 0 && cut < entries.len() && entries[cut].at == entries[cut - 1].at {
        cut += 1;
    }
    cut
}

/// `--all` 的本体：一窗一窗往前推，一窗一份文件。
///
/// 顺序是刻意的：
/// 1. 先把第 1 窗取回来——只有一窗时输出就是用户点名的那个文件（行为与不开 `--all`
///    完全一致，`--out -` 也照样能用）；
/// 2. 真的要多份时才检查「stdout 装不下多份 CSV」（那是参数错误 2，见下面）；
/// 3. 每窗写一份完整的 CSV/JSON（自带表头与 BOM）→ 要 `--meta` 就配一份同名旁挂；
/// 4. 最后在 stderr 打一份汇总（总行数、份数、时间范围、下一段的 `--until`）。
///
/// 病态数据：同一毫秒的行比一窗（`--limit`）还多时，游标只推得动 id 那一段，某窗
/// 可能全是已导出的重复行（`entries` 为空）。这时**不往死循环里走**，明确停住并
/// 说明「同一毫秒的行比一窗还多」——那是数据形状的问题，不是命令能解开的。
fn run_logs_export_all(
    runtime: &tokio::runtime::Runtime,
    store: &lumen_store::Store,
    format: LogsExportFormat,
    out: &str,
    plan: LogsExportPlan,
    meta: &MetaTarget,
    all: &ExportAll,
) -> std::result::Result<(), LogsExportError> {
    let mut window = fetch_export_window(runtime, store, &plan.filter, plan.rows, None)?;
    if !window.probe {
        // 一窗到底：一份，就写在 `--out` 说的那个路径上（不叫 `-part01`）。
        let written = write_export_body(out, format, &plan, &window.entries, false)?;
        return write_meta_sidecar(meta, out, format, &plan, &window.entries, false, &written);
    }
    if out == "-" {
        // 多份 CSV 拼到 stdout 上会得到「表头 → 数据 → 又一次表头 → 数据」的东西：
        // 那不是一份 CSV，Excel 会把第二段表头当成一行数据。JSON 更没法拼。所以
        // 这条组合是**参数错误**，而且必须在写出任何字节之前报出来（下游可能已经把
        // 管道接上了）。只有一窗时（上面那条路）`--all --out -` 仍然合法。
        return Err(LogsExportError::usage(
            "`--all` 导出多份时不能写 stdout：多份 CSV 拼在一起，中间会再出现一次表头，那就不是 CSV 了；`--out -` 只在一窗能装下时可用"
                .to_string(),
        ));
    }

    let mut cursor: Option<ExportCursor> = None;
    let mut page: i64 = 0;
    let mut total: i64 = 0;
    let mut parts: Vec<PathBuf> = Vec::new();
    let mut newest: Option<String> = None;
    let mut oldest: Option<String> = None;
    let mut stop: Option<ExportStop> = None;
    // 累计被 `(at, id)` 去重丢掉的重复行（只用于汇总里的一句话）。
    let mut deduped = 0usize;
    // 最后一份的末尾是不是可能被切在同一毫秒中间（续导提示要说清「可能重复」）。
    let mut boundary_split = false;

    loop {
        if window.entries.is_empty() {
            if window.probe {
                // 不是「没有数据」，是「这一毫秒太挤」：同一个 `at` 上的行比一窗还多，
                // 闭区间 `until` 推不动，只能整毫秒重取同一批。别死循环，停在这里。
                eprintln!(
                    "! 同一毫秒内超过 --limit（{}）条日志（at={}），无法用时间窗继续切分，请提高 --limit",
                    plan.rows,
                    cursor.as_ref().map(|c| c.at.as_str()).unwrap_or("-")
                );
                stop = Some(ExportStop::Stuck);
            }
            break;
        }
        page += 1;
        // 这一份写几行：默认整窗；撞上 `--max-rows` 时按剩余额度收，但只收在整毫秒
        // 的边界上（见 [`keep_whole_millisecond`]）。
        let mut keep = window.entries.len();
        let over_rows = all.max_rows > 0 && total + keep as i64 > all.max_rows;
        if over_rows {
            keep = (all.max_rows - total).max(1) as usize;
        }
        let at_page_cap = page >= all.max_pages;
        // 只有「后面确实还有行」时停下才叫截断；最后一窗写满也停，那叫导完了。
        let reason = if !window.probe {
            None
        } else if over_rows {
            Some(ExportStop::MaxRows)
        } else if at_page_cap {
            Some(ExportStop::MaxPages)
        } else {
            None
        };
        if reason.is_some() {
            keep = keep_whole_millisecond(&window.entries, keep);
        }
        // 最后那一毫秒有没有被切开：看「紧接在这份之后的第一行」和这份最后一行的 `at`
        // 一不一样——在窗口里是 `entries[keep]`，切在窗口末尾就是 `next_at`。
        // 只看「这份是不是满窗」会误判：满窗也可能刚好停在整毫秒的边界上，
        // 那样给出的续导提示会白说一句「这一毫秒只导出了一部分」。
        let last_at_kept = window.entries[keep - 1].at.clone();
        let after_part = window
            .entries
            .get(keep)
            .map(|row| row.at.clone())
            .or_else(|| window.next_at.clone());
        boundary_split = after_part.as_deref() == Some(last_at_kept.as_str());
        let kept = &window.entries[..keep];
        // 这一段盖到哪：回显**这一窗**的 `until`（第 1 份就是用户给的 `--until`），
        // 这样一份文件的 filters 说的是自己那一段的区间，而不是整次导出的起点。
        let mut part_filter = plan.filter.clone();
        part_filter.until = window.until.clone();
        let part_plan = LogsExportPlan {
            filter: part_filter,
            rows: plan.rows,
        };
        let path = part_path(out, page, format);
        let out_text = path.display().to_string();
        // `hasMore` = 这一段后面还有没有更早的行；只有最后一份才是 `false`。
        let written = write_export_part(&path, format, &part_plan, kept, window.probe)?;
        write_meta_sidecar(
            meta,
            &out_text,
            format,
            &part_plan,
            kept,
            window.probe,
            &written,
        )?;
        total += kept.len() as i64;
        // 行是「新 → 旧」排的：最新的一行只可能出现在**第一份**的开头，
        // 最早的一行只可能出现在**最后一份**的末尾（分窗只往后走，不回头）。
        if newest.is_none() {
            if let Some(row) = kept.first() {
                newest = Some(row.at.clone());
            }
        }
        if let Some(row) = kept.last() {
            oldest = Some(row.at.clone());
        }
        parts.push(path);
        if let Some(reason) = reason {
            stop = Some(reason);
            break;
        }
        if !window.probe {
            // SQL 已经给不出更早的行了：不必为了「确认」再查一次空窗。
            break;
        }
        // 下一窗的游标：本窗最后一行的 `at`，外加这一毫秒上已经导出过的 id
        // （同一毫秒可能横跨两窗，所以和上一窗的集合取并集）。
        if let Some(last) = kept.last() {
            let at = last.at.clone();
            // 游标必须是存储层认得的定长毫秒串：`AggregateLogFilter::normalized` 会把
            // 认不出的 `until` 归一成 `None`（= 不限时间），下一窗就会从最新一页重来，
            // 既重复又停不下来。库里正常写入的 `at` 都是 `now_iso()` 的产物，走到这里
            // 说明数据被手改过——明说，而不是转 40 圈给出 81 行重复数据。
            if lumen_store::plugin_logs::normalize_log_since(&at).as_deref() != Some(at.as_str()) {
                eprintln!("! 有一行的 at={at} 不是定长毫秒串，没法当 --until 游标");
                stop = Some(ExportStop::BadCursor);
                break;
            }
            let mut ids: HashSet<String> = HashSet::new();
            for row in kept.iter().filter(|row| row.at == at) {
                ids.insert(row.id.clone());
            }
            if let Some(previous) = &cursor {
                if previous.at == at {
                    ids.extend(previous.ids.iter().cloned());
                }
            }
            cursor = Some(ExportCursor { at, ids });
        }
        let next = fetch_export_window(runtime, store, &plan.filter, plan.rows, cursor.as_ref())?;
        // 闭区间 `--until` 会把上一窗最后一毫秒的行再送一遍：不是错，是这套推进
        // 方式的固有代价，汇总里报个总数（「为什么这一份只有 2 行」就解释得通）。
        deduped += next.duplicates;
        window = next;
    }

    // 汇总走 stderr：每份正文里不掺任何汇总行（Excel 的表头假设就是这么被毁的）。
    let head = parts
        .first()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let tail = parts
        .last()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let where_to = if parts.len() <= 1 {
        head.clone()
    } else {
        format!("{head} … {tail}")
    };
    eprintln!("✓ 全量导出：{} 份、{total} 行 → {where_to}", parts.len());
    if let (Some(oldest), Some(newest)) = (&oldest, &newest) {
        eprintln!("  时间范围：{oldest} ~ {newest}（最早 ~ 最新，UTC）");
    }
    if deduped > 0 {
        // 如实说清这套推进方式的口径：`--until` 是**闭区间**，所以每一窗都会把
        // 上一窗最后一毫秒的行再取一遍，靠 `(at, id)` 丢掉——不是重复导出。
        eprintln!(
            "  边界去重：--until 是闭区间，上一窗最后一毫秒的行会被再取一遍，已按 (at, id) 去重 {deduped} 行"
        );
    }
    match stop {
        None => eprintln!("  已是当前筛选下的全部历史（没有更早的行了）"),
        Some(reason) => {
            let last_at = oldest.clone().unwrap_or_default();
            // 两种数据形状的问题：给 `--until` 也没用，别拿一句「下一段请用 …」骗人
            // 去跑同一条命令。
            let data_problem = match reason {
                ExportStop::Stuck => Some("同一毫秒的日志比一窗（--limit）还多，游标推不动了"),
                ExportStop::BadCursor => Some("库里有一行的 at 不是定长毫秒串，没法接着导"),
                ExportStop::MaxRows | ExportStop::MaxPages => None,
            };
            if let Some(why) = data_problem {
                eprintln!("! {why}（已导出 {total} 行就停在 at={last_at}）");
                eprintln!(
                    "  这是数据形状的问题，不是命令能绕过去的：提高 --limit（让一窗装得下这一毫秒），或按 --format json 导出后用 id 自己切"
                );
                return Ok(());
            }
            let why = match reason {
                ExportStop::MaxRows => {
                    format!("达到 --max-rows（{}），仍可能有更早的日志", all.max_rows)
                }
                ExportStop::MaxPages => {
                    format!("达到 --max-pages（{}），仍可能有更早的日志", all.max_pages)
                }
                ExportStop::Stuck | ExportStop::BadCursor => unreachable!("上面已经返回"),
            };
            // 给出去的 `--until` 必须**不会漏行**，重复可以靠 `(at, id)` 收拾：
            // - 停在整毫秒上（`keep_whole_millisecond` 保证）→ 给前一毫秒，严格小于，
            //   既不重也不漏；
            // - 停在一毫秒中间（这一毫秒的行比一窗还多，或窗口正好切在这儿）→
            //   **只能**给这一毫秒本身（闭区间），漏不得，多出来的行按 `(at, id)` 去重。
            let (hint, note) = match (boundary_split, previous_millisecond(&last_at)) {
                (true, _) => (
                    last_at.clone(),
                    Some(format!(
                        "这一毫秒在最后一份里只导出了一部分，--until 是闭区间，所以上面给的是 at={last_at} 本身：这一毫秒里已导出的行会再出现一次，按 (at, id) 去重即可"
                    )),
                ),
                (false, Some(strict)) => (strict, None),
                (false, None) => (
                    last_at.clone(),
                    Some(format!(
                        "没能把 {last_at} 换算成前一毫秒，上面给的是闭区间的写法：这一毫秒里已导出的行会再出现一次"
                    )),
                ),
            };
            eprintln!("! {why}；下一段请用 --until {hint} 接着导");
            if let Some(note) = note {
                eprintln!("  （{note}）");
            }
        }
    }
    Ok(())
}

/// 一份正文写到一个**具体文件**（`--all` 的每一份都走这里）。
///
/// 每份都是完整文件：自带 UTF-8 BOM + 表头（CSV）或 `exportedAt`/`filters`（JSON），
/// 单独用 Excel 打开就能用——这正是「按窗分份」的意义，而不是把一整份大文件砍成
/// 拼起来才能读的碎片。
fn write_export_part(
    path: &Path,
    format: LogsExportFormat,
    plan: &LogsExportPlan,
    entries: &[lumen_store::plugin_logs::AggregateLogEntry],
    has_more: bool,
) -> std::result::Result<ExportWritten, LogsExportError> {
    let exported_at = lumen_core::time::now_iso();
    let body = render_export_body(format, plan, entries, has_more, &exported_at);
    let target = path.display().to_string();
    std::fs::write(path, body.as_bytes())
        .map_err(|e| LogsExportError::runtime(format!("写入 {target} 失败：{e}")))?;
    eprintln!(
        "✓ 已导出 {} 行到 {target}（{}）",
        entries.len(),
        format_name(format)
    );
    Ok(ExportWritten {
        exported_at,
        sha256: lumen_plugins::registry::sha256_hex(body.as_bytes()),
        bytes: body.len(),
    })
}

/// `lumen plugin logs-export`：把**当前筛选下最新的一批**跨插件日志导到文件或 stdout。
///
/// 与 `GET /api/plugins/logs/export` 同一份筛选（同一个
/// [`lumen_store::plugin_logs::AggregateLogFilter`]、同一条 SQL
/// `Store::export_aggregate_logs`），所以「终端导出的行」和「页面上点导出拿到的行」
/// 是同一批。差别只在交付：
/// - `--out -`（缺省）写 stdout，**不补换行**：重定向到文件时字节就是正文本身；
/// - 截断提示走 **stderr**，退出码仍是 0。
///
/// 带 `--all` 时改走 [`run_logs_export_all`]：同样一份筛选，但一窗一窗往前推、
/// 一窗一份文件，直到「当前筛选下的全部历史」或某个安全阀到顶。
fn run_logs_export(
    store: &lumen_store::Store,
    format: LogsExportFormat,
    out: &str,
    plan: LogsExportPlan,
    meta: &MetaTarget,
    all: &ExportAll,
) -> std::result::Result<(), LogsExportError> {
    // 取数要放在 tokio 运行时里：`export_aggregate_logs` 内部走 `spawn_blocking`。
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| LogsExportError::runtime(format!("创建运行时失败：{e}")))?;
    if all.enabled {
        return run_logs_export_all(&runtime, store, format, out, plan, meta, all);
    }
    // 多要一行：回来的行数 > rows 就说明「还有更多」，那一行不进文件。
    let mut entries = runtime
        .block_on(store.export_aggregate_logs(&plan.filter, plan.rows + 1))
        .map_err(|e| LogsExportError::runtime(e.to_string()))?;
    let has_more = entries.len() as i64 > plan.rows;
    entries.truncate(plan.rows as usize);
    let written = write_export_body(out, format, &plan, &entries, has_more)?;
    // 正文已经落盘（或进了管道）才轮到 meta：见 [`write_meta_sidecar`] 的顺序说明。
    write_meta_sidecar(meta, out, format, &plan, &entries, has_more, &written)
}

/// CLI 会话列：标题优先；找不到标题时用 id 前 12 个字符；没有会话显示 `-`。
fn session_cell(session_id: Option<&str>, sessions: &[lumen_store::PluginLogSession]) -> String {
    let Some(id) = session_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return "-".to_string();
    };
    sessions
        .iter()
        .find(|session| session.id == id)
        .map(|session| session.title.clone())
        .unwrap_or_else(|| id.chars().take(12).collect())
}

fn load_plugin(
    config: &AppConfig,
    id: &str,
) -> std::result::Result<(lumen_plugins::PluginManifest, PathBuf), String> {
    let dir = config.plugins_dir.join(id);
    if !dir.join("plugin.toml").is_file() {
        return Err(format!("插件 `{id}` 不存在：{}", dir.display()));
    }
    let manifest = lumen_plugins::PluginManifest::from_dir(&dir).map_err(clean_error)?;
    Ok((manifest, dir))
}

fn render_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Number(number) => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() < 9.0e15 => {
                format!("{}", float as i64)
            }
            _ => number.to_string(),
        },
        other => other.to_string(),
    }
}

/// 去掉 `lumen_core::Error` 的中文前缀，命令行只留正文。
fn clean_error(err: lumen_core::Error) -> String {
    let text = err.to_string();
    for prefix in ["请求无效: ", "未找到: ", "配置错误: ", "内部错误: "] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return rest.to_string();
        }
    }
    text
}

/// 打印一份配置差异：`key: 旧值 → 新值`，新增 / 删除各自带标记。
///
/// 取值走 [`render_value`]（字符串原样、整数不带小数点）；密钥在库里就已经是 `••••`。
fn print_config_diff(plugin_id: &str, diff: &lumen_plugins::VersionDiff) {
    if diff.changes.is_empty() {
        println!(
            "{}：{} ↔ {} 没有变化（{} 个键一致）",
            plugin_id,
            diff.file,
            diff.other,
            diff.unchanged.len()
        );
        return;
    }
    println!(
        "{}：{} ↔ {}（{} 个键变化，{} 个未变）",
        plugin_id,
        diff.file,
        diff.other,
        diff.changes.len(),
        diff.unchanged.len()
    );
    for change in &diff.changes {
        let line = match (&change.before, &change.after) {
            (None, Some(after)) => format!("(新增) {}", render_value(after)),
            (Some(before), None) => format!("{} (删除)", render_value(before)),
            (Some(before), Some(after)) => {
                format!("{} → {}", render_value(before), render_value(after))
            }
            (None, None) => "（无值）".to_string(),
        };
        println!("  {}: {}", change.key, line);
    }
    if !diff.unchanged.is_empty() {
        println!("  未变：{}", diff.unchanged.join(", "));
    }
}

/// `2026-01-01T00:01:02.345Z` → `2026-01-01 00:01:02`。
///
/// 纯字符串切：命令行不该为了显示一行时间把 chrono 拖进来。
fn short_time(saved_at: &str) -> String {
    let head = saved_at.trim_end_matches('Z');
    let head = head.split('.').next().unwrap_or(head);
    head.replace('T', " ")
}

fn coerce_value(kind: &str, raw: &str) -> std::result::Result<serde_json::Value, String> {
    match kind {
        "number" => {
            let number: f64 = raw.parse().map_err(|_| format!("`{raw}` 不是数字"))?;
            Ok(serde_json::json!(number))
        }
        "boolean" => match raw {
            "true" | "1" | "yes" => Ok(serde_json::json!(true)),
            "false" | "0" | "no" => Ok(serde_json::json!(false)),
            _ => Err(format!("`{raw}` 不是布尔值（true/false）")),
        },
        _ => Ok(serde_json::json!(raw)),
    }
}

/// 打印一个插件的能力授权表（`lumen plugin grants`）。
fn print_grants(
    host_dir: &Path,
    id: &str,
    plugin: &lumen_core::models::PluginInfo,
    view: &lumen_plugins::GrantView,
) {
    println!("{} {}（{}）", plugin.name, plugin.version, plugin.status);
    println!("  路径 {}", host_dir.display());
    if view.declared.is_empty() {
        println!("  （清单没有声明任何能力，闸门不会拦它）");
    }
    for cap in &view.declared {
        let (flag, note) = if view.granted.iter().any(|c| c == cap) {
            (
                "✓",
                if lumen_plugins::default_granted(cap) {
                    "已授权（默认授予）"
                } else {
                    "已授权"
                },
            )
        } else {
            ("·", "待授权")
        };
        println!(
            "  {flag} {:<6} {:<18} {}",
            cap,
            note,
            describe_permission(cap)
        );
    }
    if !view.pending.is_empty() {
        println!(
            "  待授权 {}：授权后才会加载（`lumen plugin grant {id} {}`）",
            view.pending.join("、"),
            view.pending[0]
        );
    }
    let _ = id;
}

/// `lumen plugin grant|revoke` 的共同实现：写库 → 重载该插件 → 打印新状态。
async fn run_set_grant(
    host: &PluginHost,
    id: &str,
    capability: &str,
    grant: bool,
    json: bool,
) -> std::result::Result<(), String> {
    let (plugin, view) = host
        .set_grant(id, capability, grant, "cli")
        .await
        .map_err(|e| e.to_string())?;
    if json {
        let payload = serde_json::json!({ "plugin": plugin, "grants": view });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    println!(
        "{}能力 `{capability}` → 插件 `{id}`",
        if grant { "已授予" } else { "已撤销" }
    );
    println!("  状态 {}", plugin.status);
    if let Some(err) = plugin.last_error.as_deref() {
        println!("  说明 {err}");
    }
    if !view.pending.is_empty() {
        println!("  仍待授权 {}", view.pending.join("、"));
    }
    println!(
        "  服务在跑时内存里的实例还没更新：到「插件」页点一次重载，或 `curl -X POST http://127.0.0.1:7787/api/plugins/reload`"
    );
    Ok(())
}

/// 市场仓库收藏：列出（含可达性）/ 添加 / 移除。
///
/// 写入前统一走 [`PluginSettings::normalized_market_repos`]，因此 CLI 与
/// `PATCH /api/settings` 的规则完全一致（去空白、去重、最多 12、只收绝对路径或 http(s)）。
async fn run_market(
    store: &lumen_store::Store,
    host: &PluginHost,
    action: MarketAction,
    config: &AppConfig,
) -> std::result::Result<(), String> {
    let mut settings = store.app_settings().await.map_err(|e| e.to_string())?;

    match action {
        MarketAction::Repos => {
            let repos = settings.plugins.normalized_market_repos();
            if repos.is_empty() {
                println!("（还没有收藏仓库）用 `lumen plugin market add <url>` 添加");
                return Ok(());
            }
            println!("收藏 {} 个仓库", repos.len());
            let probes = lumen_api::market_remote::probe_repos(&repos).await;
            for probe in probes {
                let kind = if probe.kind == "remote" {
                    "远程"
                } else {
                    "本地"
                };
                if probe.reachable {
                    println!(
                        "  ✓ {kind}  {}（{} 个插件）  {}",
                        probe.name, probe.plugins, probe.url
                    );
                } else {
                    println!(
                        "  ✗ {kind}  {}  不可达：{}  {}",
                        probe.name,
                        probe.error.as_deref().unwrap_or("未知原因"),
                        probe.url
                    );
                }
            }
            Ok(())
        }
        MarketAction::Health { json } => {
            let repos = settings.plugins.normalized_market_repos();
            if repos.is_empty() {
                println!("（还没有收藏仓库）用 `lumen plugin market add <url>` 添加");
                return Ok(());
            }
            // 与 HTTP 端点同一套探测与汇总：信任公钥从设置读，`--json` 直接复用同一份报告结构。
            let probes = lumen_api::market_remote::probe_repos_with_trust(
                &repos,
                &settings.plugins.normalized_keys(),
                &settings.plugins.normalized_retired_keys(),
            )
            .await;
            let report = lumen_api::market_remote::MarketHealthReport::new(probes);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
                return Ok(());
            }
            for probe in &report.repos {
                // 一行一个源：可达性 · 名字 · 插件数 · 签名档 · 生成时间 [· 过期/版本不满足] [· 错误] · 地址
                let mut facts: Vec<String> = Vec::new();
                if probe.reachable {
                    facts.push(format!("{} 个插件", probe.plugins));
                    facts.push(format!(
                        "签名 {}",
                        probe.trust.as_deref().unwrap_or("未签名")
                    ));
                    if let Some(at) = probe.generated_at.as_deref() {
                        facts.push(format!("生成于 {at}"));
                    }
                    if probe.stale {
                        facts.push("索引已过期".to_string());
                    }
                    if probe.entry_issues > 0 {
                        facts.push(format!("{} 条插件要求更高的 Lumen", probe.entry_issues));
                    }
                }
                if let Some(err) = probe.error.as_deref() {
                    facts.push(err.to_string());
                }
                facts.push(probe.url.clone());
                println!(
                    "  {} · {} · {}",
                    if probe.reachable {
                        "✓ 可达"
                    } else {
                        "✗ 不可达"
                    },
                    probe.name,
                    facts.join(" · ")
                );
            }
            println!(
                "  共 {} 个源：{} 个可达 · {} 个索引过期 · {} 个未签名 · {} 个可信",
                report.summary.total,
                report.summary.reachable,
                report.summary.stale,
                report.summary.unsigned,
                report.summary.trusted
            );
            Ok(())
        }
        MarketAction::Add { url } => {
            let repo = normalized_one(&url)?;
            let mut repos = settings.plugins.normalized_market_repos();
            if repos.iter().any(|item| item == &repo) {
                println!("· 已在收藏里：{repo}");
                return Ok(());
            }
            if repos.len() >= 12 {
                return Err(
                    "最多收藏 12 个仓库，请先 `lumen plugin market remove <url>` 一个".to_string(),
                );
            }
            repos.push(repo.clone());
            settings.plugins.market_repos = repos;
            store
                .save_app_settings(settings)
                .await
                .map_err(|e| e.to_string())?;
            println!("✓ 已收藏仓库：{repo}");
            // 收藏成功不代表索引可达；顺手探一次，坏地址当场提示。
            let probe = lumen_api::market_remote::probe_repo(&repo).await;
            if probe.reachable {
                println!("  {} 个插件 · {}", probe.plugins, probe.name);
            } else {
                println!(
                    "! 索引暂不可达：{}",
                    probe.error.as_deref().unwrap_or("未知原因")
                );
            }
            Ok(())
        }
        MarketAction::Remove { url } => {
            let repo = normalized_one(&url)?;
            let mut repos = settings.plugins.normalized_market_repos();
            let before = repos.len();
            repos.retain(|item| item != &repo);
            if repos.len() == before {
                return Err(format!("仓库不在收藏里：{repo}"));
            }
            settings.plugins.market_repos = repos;
            store
                .save_app_settings(settings)
                .await
                .map_err(|e| e.to_string())?;
            println!("✓ 已移除收藏：{repo}（已装插件不受影响）");
            Ok(())
        }
        MarketAction::Upgrade {
            repo,
            dry_run,
            json,
        } => run_market_upgrade(host, &repo, dry_run, json, &settings).await,
        MarketAction::Plan { repo, json, last } => {
            if last {
                run_market_plan_last(json, config).await
            } else {
                match repo {
                    Some(repo) => run_market_plan(host, &repo, json, &settings).await,
                    None => Err(
                        "`plan` 需要仓库地址：`lumen plugin market plan <repo>`；只想看上次定期检查就用 `--last`"
                            .to_string(),
                    ),
                }
            }
        }
        MarketAction::Auto {
            repo,
            apply,
            dry_run,
        } => run_market_auto(host, repo.as_deref(), apply, dry_run, &settings).await,
    }
}

/// 一键升级的实际动作：解析仓库地址 → 调 API 层同一份引擎 → 打印清单 / JSON。
///
/// 引擎在 `lumen_api::routes::plugins::upgrade_all`，和 HTTP 端点共用一份代码，
/// 因此跳过理由、排序、失败不中断的语义两边完全一致。
async fn run_market_upgrade(
    host: &PluginHost,
    repo: &str,
    dry_run: bool,
    json: bool,
    settings: &lumen_core::models::AppSettings,
) -> std::result::Result<(), String> {
    let resolved = resolve_market_repo(repo)?;
    let report = lumen_api::routes::plugins::upgrade_all(
        host,
        &resolved,
        dry_run,
        false,
        &settings.plugins.normalized_keys(),
        &settings.plugins.normalized_retired_keys(),
    )
    .await
    .map_err(|err| err.message())?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    let summary = &report.summary;
    if dry_run {
        println!(
            "可升级 {} 个插件（dry-run，一个都没装）：",
            summary.candidates
        );
    } else {
        println!(
            "升级完成：成功 {} 个，失败 {} 个，跳过 {} 个（候选 {}）",
            summary.upgraded, summary.failed, summary.skipped, summary.candidates
        );
    }
    for item in &report.upgraded {
        let from = item.from_version.as_deref().unwrap_or("未装");
        if item.ok {
            println!("  ✓ {} {from} → {}", item.id, item.to_version);
        } else {
            println!(
                "  ✗ {} {from} → {}：{}",
                item.id,
                item.to_version,
                item.error.as_deref().unwrap_or("未知错误")
            );
        }
    }
    for item in &report.skipped {
        println!("  · {} 跳过：{}", item.id, item.reason);
    }
    Ok(())
}

/// 仓库地址归一化：远程原样，本地相对路径按当前目录解析成绝对路径。
fn resolve_market_repo(repo: &str) -> std::result::Result<String, String> {
    if lumen_api::market_remote::is_remote(repo) {
        return Ok(repo.to_string());
    }
    let path = PathBuf::from(repo);
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map_err(|e| format!("拿不到当前目录：{e}"))?
            .join(path)
    };
    Ok(path.to_string_lossy().into_owned())
}

/// `market plan`：按策略出建议清单，一个字节都不装。
async fn run_market_plan(
    host: &PluginHost,
    repo: &str,
    json: bool,
    settings: &lumen_core::models::AppSettings,
) -> std::result::Result<(), String> {
    let resolved = resolve_market_repo(repo)?;
    let report = lumen_api::routes::plugins::upgrade_plan(
        host,
        &resolved,
        &settings.plugins.auto_upgrade,
        &settings.plugins.normalized_keys(),
        &settings.plugins.normalized_retired_keys(),
    )
    .await
    .map_err(|err| err.message())?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    print_upgrade_plan(&report);
    Ok(())
}

/// `market plan --last`：打印**上一次**定期检查的结论，绝不触发新检查。
///
/// 快照只在服务进程内存里（不建表、不落库），所以只能问正在跑的服务：CLI 自己这个
/// 进程里那份永远是空的，硬读只会得到一句误导人的「从没检查过」。服务没起来就直说，
/// 别让人以为「开关打开了但什么都没发生」。
async fn run_market_plan_last(json: bool, config: &AppConfig) -> std::result::Result<(), String> {
    let host = match config.host.trim() {
        "" | "0.0.0.0" | "::" | "[::]" => "127.0.0.1".to_string(),
        other => other.to_string(),
    };
    let url = format!(
        "http://{host}:{}/api/plugins/market/upgrade-plan/last",
        config.port
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|err| format!("HTTP 客户端创建失败：{err}"))?;
    let mut request = client.get(&url);
    if let Some(token) = config
        .token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
    {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.map_err(|err| {
        format!("连不上 {url}：{err}。定期检查的结果只在服务进程内存里，先 `lumen serve` 再试")
    })?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("读取上次检查结果失败（HTTP {status}）：{text}"));
    }
    let view: serde_json::Value =
        serde_json::from_str(&text).map_err(|err| format!("服务返回无法解析：{err}"))?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&view).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    print_market_plan_last(&view);
    Ok(())
}

/// 人读格式：开关 / 间隔、上次与下次时间、每个收藏源一行结论。
fn print_market_plan_last(view: &serde_json::Value) {
    let enabled = view["enabled"].as_bool().unwrap_or(false);
    let hours = view["everyHours"].as_u64().unwrap_or(0);
    if enabled {
        println!("定期检查：每 {hours} 小时一次（只算建议，不会安装）");
    } else {
        println!("定期检查：未开启（设置 → 插件 → 定期检查：关闭/每 6 小时/每天/每周）");
    }
    let Some(checked_at) = view["checkedAt"].as_str() else {
        println!("上次检查：（还没有跑过）服务启动后最多 60 秒会补第一轮");
        return;
    };
    println!(
        "上次检查 {checked_at} · 下次 {}",
        view["nextCheckAt"].as_str().unwrap_or("—")
    );
    let sources = view["sources"].as_array().cloned().unwrap_or_default();
    if sources.is_empty() {
        println!("一个收藏源都没有：`lumen plugin market add <repo>` 收藏之后才有建议可出");
        return;
    }
    for item in &sources {
        let repo = item["repo"].as_str().unwrap_or("?");
        if item["ok"].as_bool().unwrap_or(false) {
            println!(
                "  ✓ {repo}：可升 {} · 挡住 {}",
                item["upgradable"].as_u64().unwrap_or(0),
                item["blocked"].as_u64().unwrap_or(0)
            );
        } else {
            println!(
                "  ✗ {repo}：{}",
                item["error"].as_str().unwrap_or("未知错误")
            );
        }
    }
    let summary = &view["summary"];
    println!(
        "  合计 {} 个源：可升 {} · 挡住 {}",
        summary["sources"].as_u64().unwrap_or(0),
        summary["upgradable"].as_u64().unwrap_or(0),
        summary["blocked"].as_u64().unwrap_or(0)
    );
}

/// 计划清单的表格形态：`↑` 升、`·` 跳、`✗` 挡，右边跟一句人话理由。
fn print_upgrade_plan(report: &lumen_api::routes::plugins::UpgradePlanReport) {
    println!(
        "计划：{}（通道 {} · 策略{}）",
        report.repo,
        report.channel,
        if report.enabled {
            "已启用"
        } else {
            "未启用，只出建议"
        }
    );
    if report.items.is_empty() {
        println!("  本机没装这个仓库里的插件，没什么可计划的");
        return;
    }
    for item in &report.items {
        let mark = match item.action.as_str() {
            "upgrade" => "↑",
            "blocked" => "✗",
            _ => "·",
        };
        println!(
            "  {mark} {:<16} {} → {}  {}",
            item.id, item.installed_version, item.available_version, item.reason
        );
    }
    let skipped = report
        .items
        .len()
        .saturating_sub(report.upgradable + report.blocked);
    println!(
        "  共 {} 项：可升 {} · 挡住 {} · 跳过 {}",
        report.items.len(),
        report.upgradable,
        report.blocked,
        skipped
    );
}

/// `market auto`：读设置里的策略与收藏仓库，预览（默认）或 `--apply` 落地。
async fn run_market_auto(
    host: &PluginHost,
    repo: Option<&str>,
    apply: bool,
    dry_run: bool,
    settings: &lumen_core::models::AppSettings,
) -> std::result::Result<(), String> {
    let policy = &settings.plugins.auto_upgrade;
    let targets: Vec<String> = match repo {
        Some(raw) => vec![resolve_market_repo(raw)?],
        None => {
            let saved = settings.plugins.normalized_market_repos();
            if saved.is_empty() {
                return Err(
                    "收藏里还没有插件仓库：先用 `lumen plugin market add <url>` 加一个，\
                     或者直接 `lumen plugin market auto <repo>`"
                        .to_string(),
                );
            }
            saved
                .iter()
                .map(|item| resolve_market_repo(item))
                .collect::<std::result::Result<Vec<_>, _>>()?
        }
    };
    if !policy.enabled {
        println!("· 策略是关着的（设置里 plugins.autoUpgrade.enabled=false），这次只出建议");
    }
    if apply && dry_run {
        println!("· 同时给了 --apply 和 --dry-run：按 dry-run 处理，一个都不装");
    }
    // 显式的 `--apply` 是人在点头，所以策略关着也照装；只是先把话说清楚
    let really_apply = apply && !dry_run;
    for target in &targets {
        let trusted = settings.plugins.normalized_keys();
        let retired = settings.plugins.normalized_retired_keys();
        if really_apply {
            let report = lumen_api::routes::plugins::apply_upgrade_plan(
                host, target, policy, &trusted, &retired, false,
            )
            .await
            .map_err(|err| err.message())?;
            println!("升级完成：{target}");
            for item in &report.applied {
                println!("  ✓ {} {} → {}", item.id, item.from, item.to);
            }
            for item in &report.failed {
                println!("  ✗ {} 没装上：{}", item.id, item.error);
            }
            println!(
                "  共 {} 项：装上 {} · 失败 {} · 没动 {}",
                report.applied.len() + report.failed.len() + report.skipped,
                report.applied.len(),
                report.failed.len(),
                report.skipped
            );
            continue;
        }
        let plan =
            lumen_api::routes::plugins::upgrade_plan(host, target, policy, &trusted, &retired)
                .await
                .map_err(|err| err.message())?;
        print_upgrade_plan(&plan);
        if plan.upgradable > 0 {
            println!(
                "  确认无误就 `lumen plugin market auto {} --apply`（{} 项会装）",
                target, plan.upgradable
            );
        }
    }
    Ok(())
}

/// 单个地址的规范化：复用 `PluginSettings` 的规则，非法时给出可操作的提示。
fn normalized_one(url: &str) -> std::result::Result<String, String> {
    let candidate = PluginSettings {
        market_repos: vec![url.to_string()],
        ..Default::default()
    };
    candidate
        .normalized_market_repos()
        .into_iter()
        .next()
        .ok_or_else(|| {
            format!("仓库地址不合法：{url}（需要 http(s):// 地址或以 / 开头的绝对路径）")
        })
}

async fn dispatch(action: PluginAction, config: &AppConfig) -> std::result::Result<(), String> {
    let store = lumen_store::Store::open(config.db_path()).map_err(|e| e.to_string())?;
    let sync = lumen_agent::sync::SyncService::new(
        std::sync::Arc::new(store.clone()),
        std::sync::Arc::new(config.clone()),
    );
    let conflict_store = store.clone();
    // 日志查询不经过 host（插件可能已卸载，日志还在），先留一个句柄。
    let log_store = store.clone();
    // 市场收藏也只需要设置库，不必经过 host。
    let market_store = store.clone();
    // 能力闸门读 `plugin_grants`：CLI 与服务共用一个实现（lumen_api::plugin_grants）。
    let grants = lumen_api::plugin_grants::StoreGrants::new(store.clone());
    let host = PluginHost::with_grants(store, config.clone(), grants).map_err(|e| e.to_string())?;
    // 先扫描一次，让「已装但库里没有」的目录也能被 list/info 看到。
    let _ = host.scan().await;

    match action {
        PluginAction::List { json } => {
            let mut plugins = host.list().await.map_err(|e| e.to_string())?;
            plugins.sort_by(|a, b| a.id.cmp(&b.id));
            if json {
                let value = serde_json::to_string_pretty(&plugins).map_err(|e| e.to_string())?;
                println!("{value}");
                return Ok(());
            }
            if plugins.is_empty() {
                println!(
                    "（还没有插件）把插件目录放到 {}，或 `lumen plugin install <目录>`",
                    host.plugins_dir().display()
                );
                return Ok(());
            }
            println!(
                "{:<24} {:<10} {:<8} {:<6} {:<5} 权限",
                "ID", "版本", "状态", "启用", "工具"
            );
            for plugin in plugins {
                let perms = permission_list(&plugin.permissions);
                println!(
                    "{:<24} {:<10} {:<8} {:<6} {:<5} {}",
                    plugin.id,
                    plugin.version,
                    plugin.status,
                    if plugin.enabled { "是" } else { "否" },
                    plugin.tools.len(),
                    perms
                );
            }
            Ok(())
        }
        PluginAction::Grants { id, json } => {
            let plugin = host.get(&id).await.map_err(|e| e.to_string())?;
            let view = host.grant_view(&plugin).await;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&view).map_err(|e| e.to_string())?
                );
                return Ok(());
            }
            print_grants(host.plugins_dir(), &id, &plugin, &view);
            Ok(())
        }
        PluginAction::Grant {
            id,
            capability,
            json,
        } => run_set_grant(&host, &id, &capability, true, json).await,
        PluginAction::Revoke {
            id,
            capability,
            json,
        } => run_set_grant(&host, &id, &capability, false, json).await,
        PluginAction::Info { id } => {
            let plugin = host.get(&id).await.map_err(|e| e.to_string())?;
            println!("{} {}", plugin.name, plugin.version);
            println!("  id          {}", plugin.id);
            if let Some(author) = plugin.author.as_deref() {
                println!("  作者        {author}");
            }
            if let Some(desc) = plugin.description.as_deref() {
                println!("  描述        {desc}");
            }
            println!("  路径        {}", plugin.path);
            println!(
                "  状态        {}（{}）",
                plugin.status,
                if plugin.enabled {
                    "已启用"
                } else {
                    "已停用"
                }
            );
            println!("  权限        {}", permission_list(&plugin.permissions));
            if let Some(err) = plugin.last_error.as_deref() {
                println!("  上次错误    {err}");
            }
            println!("  工具（{}）", plugin.tools.len());
            for tool in &plugin.tools {
                println!(
                    "    · {:<24} {}",
                    tool.name,
                    tool.description.lines().next().unwrap_or("")
                );
            }
            println!("  安装于      {}", plugin.installed_at);
            Ok(())
        }
        PluginAction::Install {
            target,
            repo,
            yes,
            force,
            allow_hash_mismatch,
            with_deps,
            dry_run,
        } => {
            let repo_arg = repo
                .as_deref()
                .map(str::trim)
                .unwrap_or_default()
                .to_string();
            if repo_arg.is_empty() {
                if with_deps || dry_run {
                    return Err(
                        "`--with-deps` / `--dry-run` 要用 `--repo` 指一个仓库（本地目录没有索引，算不出依赖闭包）"
                            .into(),
                    );
                }
                // 老路径：直接装本地目录，依赖由宿主自己的检查兜着
                let dir = PathBuf::from(&target);
                let manifest = PluginManifest::from_dir(&dir).map_err(|e| e.to_string())?;
                println!("本地目录 · {} {}", manifest.name, manifest.version);
                print_permissions(&manifest);
                check_version_policy(&host, &manifest, force).await?;
                confirm(yes, "继续安装？")?;
                let info = host.install(&dir).await.map_err(|e| e.to_string())?;
                println!(
                    "✓ 已安装 {} {}（{} 个工具）",
                    info.name,
                    info.version,
                    info.tools.len()
                );
                println!("  重启服务或点「重载插件」后生效");
                return Ok(());
            }

            // 仓库：远程先取 index.json，本地直接读
            let (index, remote_base) = if lumen_api::market_remote::is_remote(&repo_arg) {
                let (base, index) = lumen_api::market_remote::fetch_index(&repo_arg)
                    .await
                    .map_err(|e| e.payload().error)?;
                (index, Some(base))
            } else {
                let index =
                    RegistryIndex::load(&PathBuf::from(&repo_arg)).map_err(|e| e.to_string())?;
                (index, None)
            };
            let label = if remote_base.is_some() {
                format!("远程仓库 {}", index.name)
            } else {
                format!("仓库 {}", index.name)
            };

            // 计划：装谁、谁已满足、谁挡住（缺依赖 / 版本不满足都在这里判）
            let installed = installed_versions(&host).await;
            let plan = if with_deps || dry_run {
                let plan =
                    lumen_plugins::registry::plan_install_report(&index, &installed, &target)
                        .map_err(|e| e.to_string())?;
                if let Some(reason) = plan.blocked_reason(&installed) {
                    println!("装不上：{reason}");
                    return Err(reason);
                }
                Some(plan)
            } else {
                None
            };
            if dry_run {
                if let Some(plan) = plan.as_ref() {
                    print_plan(&index, plan);
                }
                return Ok(());
            }

            // 要装的清单：`--with-deps` 时按依赖顺序，否则只有目标自己
            let order: Vec<String> = match (&plan, with_deps) {
                (Some(plan), true) => plan.order.clone(),
                _ => vec![target.clone()],
            };
            let total = order.len();
            let mut done: Vec<String> = Vec::new();
            for (position, id) in order.iter().enumerate() {
                let entry = index.entry(id).map_err(|e| e.to_string())?;
                // 依赖也要过最低版本闸门：装进去跑不起来等于白装
                if let Some(min) = entry.min_lumen.as_deref() {
                    if !lumen_plugins::registry::meets_min_lumen(env!("CARGO_PKG_VERSION"), min) {
                        return Err(format!(
                            "插件 `{}` 需要 Lumen ≥ {min}，当前是 {}",
                            entry.id,
                            env!("CARGO_PKG_VERSION")
                        ));
                    }
                }
                let mut remote_dir: Option<PathBuf> = None;
                let dir = match &remote_base {
                    Some(base) => {
                        let dir =
                            lumen_api::market_remote::materialize(base, entry, allow_hash_mismatch)
                                .await
                                .map_err(|e| e.payload().error)?;
                        println!("{label} · {} {}（sha256 ✓）", entry.name, entry.version);
                        remote_dir = Some(dir.clone());
                        dir
                    }
                    None => {
                        let (manifest, dir) = verify_entry(
                            &PathBuf::from(&repo_arg),
                            entry,
                            env!("CARGO_PKG_VERSION"),
                            allow_hash_mismatch,
                        )
                        .map_err(|e| e.to_string())?;
                        println!(
                            "{label} · {} {}（sha256 ✓）",
                            manifest.name, manifest.version
                        );
                        dir
                    }
                };
                let manifest = PluginManifest::from_dir(&dir).map_err(|e| e.to_string())?;
                print_permissions(&manifest);
                check_version_policy(&host, &manifest, force).await?;
                if total > 1 {
                    confirm(
                        yes,
                        &format!("安装 `{}`（第 {}/{total} 个）？", manifest.id, position + 1),
                    )?;
                } else {
                    confirm(yes, "继续安装？")?;
                }
                let result = host.install(&dir).await;
                if let Some(dir) = remote_dir {
                    lumen_api::market_remote::cleanup(&dir);
                }
                match result {
                    Ok(info) => {
                        done.push(info.id.clone());
                        println!(
                            "✓ 已安装 {} {}（{} 个工具）",
                            info.name,
                            info.version,
                            info.tools.len()
                        );
                    }
                    Err(err) => {
                        let done_text = if done.is_empty() {
                            "一个都没装成".to_string()
                        } else {
                            format!("已经装好：{}", done.join("、"))
                        };
                        return Err(format!(
                            "按依赖安装失败：第 {}/{total} 个 `{id}` 没装上（{err}）；{done_text}（不回滚，需要的话手动卸载）",
                            position + 1
                        ));
                    }
                }
            }
            if let Some(plan) = plan.as_ref() {
                if !plan.already.is_empty() {
                    println!("  已满足：{}", plan.already.join("、"));
                }
            }
            println!("  重启服务或点「重载插件」后生效");
            Ok(())
        }
        PluginAction::ConfigGet { id } => {
            let (manifest, dir) = load_plugin(config, &id)?;
            let values = lumen_plugins::manifest::load_values(&config.data_dir, &manifest.id)
                .map_err(clean_error)?;
            if manifest.config.is_empty() {
                println!("· {} 没有声明配置项", manifest.name);
                return Ok(());
            }
            println!("{} 的配置项（{}）", manifest.name, dir.display());
            for field in &manifest.config {
                let current = values
                    .get(&field.key)
                    .cloned()
                    .unwrap_or_else(|| field.default.clone());
                let shown = if field.secret {
                    if current.as_str().map(|v| !v.is_empty()).unwrap_or(false) {
                        "••••".to_string()
                    } else {
                        "(空)".to_string()
                    }
                } else {
                    render_value(&current)
                };
                println!(
                    "  {:<16} {:<8} {}{}",
                    field.key,
                    field.kind,
                    shown,
                    field
                        .description
                        .as_deref()
                        .map(|d| format!("  · {d}"))
                        .unwrap_or_default()
                );
            }
            Ok(())
        }
        PluginAction::ConfigSet { id, values } => {
            let (manifest, _) = load_plugin(config, &id)?;
            if manifest.config.is_empty() {
                return Err(format!("插件 `{}` 没有声明配置项", manifest.id));
            }
            let mut patch = serde_json::Map::new();
            for pair in values {
                let (key, raw) = pair
                    .split_once('=')
                    .ok_or_else(|| format!("`{pair}` 不是 key=value"))?;
                let field = manifest
                    .config
                    .iter()
                    .find(|field| field.key == key)
                    .ok_or_else(|| {
                        format!(
                            "插件 `{}` 没有配置项 `{key}`；可选：{}",
                            manifest.id,
                            manifest
                                .config
                                .iter()
                                .map(|f| f.key.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    })?;
                patch.insert(key.to_string(), coerce_value(&field.kind, raw)?);
            }
            let current = lumen_plugins::manifest::load_values(&config.data_dir, &manifest.id)
                .unwrap_or_else(|_| serde_json::json!({}));
            let mut merged = match current {
                serde_json::Value::Object(map) => map,
                _ => serde_json::Map::new(),
            };
            for (key, value) in patch {
                merged.insert(key, value);
            }
            let merged = serde_json::Value::Object(merged);
            let saved = lumen_plugins::manifest::save_values(&config.data_dir, &manifest, &merged)
                .map_err(clean_error)?;
            println!(
                "✓ {} 的配置已保存：{}",
                manifest.id,
                serde_json::to_string(&saved).unwrap_or_default()
            );
            println!("  已加载的插件下次调用即生效；停用的插件下次启用时读取");
            Ok(())
        }
        PluginAction::ConfigHistory { id, diff, against } => {
            let (manifest, _) = load_plugin(config, &id)?;
            let data_dir = &config.data_dir;
            let versions = lumen_plugins::config_history::list_versions(data_dir, &manifest.id)
                .map_err(clean_error)?;
            let Some(diff) = diff else {
                // 不带 --diff：只列版本（时间、文件、变更键数）。
                if versions.is_empty() {
                    println!("· {} 还没有配置历史（改一次配置就会自动留档）", manifest.id);
                    return Ok(());
                }
                println!(
                    "{} 的配置历史（{} 版，新 → 旧）",
                    manifest.id,
                    versions.len()
                );
                for version in &versions {
                    let changed = if version.changed.is_empty() {
                        "无变化".to_string()
                    } else {
                        format!("变更 {} 个键", version.changed.len())
                    };
                    println!(
                        "  {} · {} · {}",
                        short_time(&version.saved_at),
                        version.file,
                        changed
                    );
                }
                println!("  看某一版改了什么：--diff <文件> [--against current|文件]");
                return Ok(());
            };

            let against = against.unwrap_or_else(|| lumen_plugins::CURRENT_LABEL.to_string());
            let against = against.trim();
            let secret_keys: Vec<String> = manifest
                .config
                .iter()
                .filter(|field| field.secret)
                .map(|field| field.key.clone())
                .collect();
            let diff = if against == lumen_plugins::CURRENT_LABEL {
                let current = lumen_plugins::manifest::load_values(data_dir, &manifest.id)
                    .map_err(clean_error)?;
                lumen_plugins::diff_against_current_with_secrets(
                    data_dir,
                    &manifest.id,
                    &diff,
                    &current,
                    &secret_keys,
                )
                .map_err(clean_error)?
            } else {
                // 两版快照之间：谁新谁旧按列表顺序（新 → 旧）判，标签跟着请求走。
                let index = |file: &str| versions.iter().position(|version| version.file == file);
                let (Some(left), Some(right)) = (index(&diff), index(against)) else {
                    let missing = if index(&diff).is_none() {
                        diff.as_str()
                    } else {
                        against
                    };
                    return Err(format!(
                        "插件 `{}` 没有历史版本 `{missing}`（跑 `config-history {}` 看现有版本）",
                        manifest.id, manifest.id
                    ));
                };
                let (older, newer) = if left < right {
                    (against, diff.as_str())
                } else {
                    (diff.as_str(), against)
                };
                lumen_plugins::diff_versions_with_secrets(
                    data_dir,
                    &manifest.id,
                    older,
                    newer,
                    &secret_keys,
                )
                .map_err(clean_error)?
            };
            print_config_diff(&manifest.id, &diff);
            Ok(())
        }
        PluginAction::Remove { id, yes } => {
            let plugin = host.get(&id).await.map_err(|e| e.to_string())?;
            confirm(
                yes,
                &format!("卸载 {} {} 并删除它的 KV？", plugin.name, plugin.version),
            )?;
            host.remove(&id).await.map_err(|e| e.to_string())?;
            println!("✓ 已卸载 {id}");
            Ok(())
        }
        PluginAction::Enable { id } => {
            let info = host
                .set_enabled(&id, true)
                .await
                .map_err(|e| e.to_string())?;
            println!("✓ {} 已启用（{}）", info.id, info.status);
            Ok(())
        }
        PluginAction::Disable { id } => {
            let info = host
                .set_enabled(&id, false)
                .await
                .map_err(|e| e.to_string())?;
            println!("✓ {} 已停用", info.id);
            Ok(())
        }
        PluginAction::Verify { path, .. } => {
            let manifest = PluginManifest::from_dir(&path).map_err(|e| e.to_string())?;
            let wasm = path.join(&manifest.wasm);
            let sha256 = lumen_plugins::registry::file_sha256(&wasm).map_err(|e| e.to_string())?;
            let bytes = std::fs::metadata(&wasm)
                .map(|meta| meta.len())
                .unwrap_or_default();
            println!(
                "清单 ✓  {} {}（id {}）",
                manifest.name, manifest.version, manifest.id
            );
            println!("wasm  ✓  {}（{} 字节）", wasm.display(), bytes);
            println!("摘要     {sha256}");
            print_permissions(&manifest);
            println!("工具（{}）", manifest.tools.len());
            for tool in &manifest.tools {
                println!(
                    "  · {:<24} {}",
                    tool.name,
                    tool.description.lines().next().unwrap_or("")
                );
            }
            println!("提示：真正的实例化检查发生在安装/重载时（宿主会用 wasmi 校验导入导出）");
            Ok(())
        }
        PluginAction::Market { action } => run_market(&market_store, &host, action, config).await,
        PluginAction::Logs {
            id,
            limit,
            clear,
            json,
            session,
            since,
            until,
            level,
            before_id,
            grep,
        } => {
            run_logs(
                &log_store,
                &id,
                LogsQuery {
                    limit,
                    session: session.as_deref(),
                    level: level.as_deref(),
                    since: since.as_deref(),
                    until: until.as_deref(),
                    before_id: before_id.as_deref(),
                    grep: grep.as_deref(),
                },
                clear,
                json,
            )
            .await
        }
        PluginAction::Export { path, secrets } => {
            let plugins = host.list().await.map_err(|e| e.to_string())?;
            let bundle = lumen_plugins::bundle::export(&host, &plugins, secrets)
                .map_err(|e| e.to_string())?;
            let text = serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())?;
            if path == "-" {
                println!("{text}");
            } else {
                std::fs::write(&path, format!("{text}\n")).map_err(|e| e.to_string())?;
                println!(
                    "✓ 已导出 {} 个插件的状态到 {path}",
                    bundle["plugins"].as_array().map(Vec::len).unwrap_or(0)
                );
            }
            Ok(())
        }
        PluginAction::Import { path, dry_run } => {
            let text = if path == "-" {
                let mut buffer = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
                    .map_err(|e| e.to_string())?;
                buffer
            } else {
                std::fs::read_to_string(&path).map_err(|e| e.to_string())?
            };
            let bundle: serde_json::Value =
                serde_json::from_str(&text).map_err(|e| format!("bundle 不是合法 JSON：{e}"))?;
            let report = lumen_plugins::bundle::import(&host, &bundle, dry_run)
                .await
                .map_err(|e| e.to_string())?;
            if report.applied.is_empty() && report.skipped.is_empty() {
                println!("（bundle 里没有可对齐的插件）");
            }
            for item in &report.applied {
                let mut parts = Vec::new();
                if let Some(enabled) = item.enabled {
                    parts.push(if enabled {
                        "启用".to_string()
                    } else {
                        "停用".to_string()
                    });
                }
                if !item.config_keys.is_empty() {
                    parts.push(format!("配置 {}", item.config_keys.join(", ")));
                }
                println!(
                    "{}  {:<24} {}",
                    if dry_run { "·" } else { "✓" },
                    item.id,
                    parts.join(" · ")
                );
            }
            for (id, reason) in &report.skipped {
                println!(
                    "!  {:<24} {}",
                    if id.is_empty() { "(无 id)" } else { id },
                    reason
                );
            }
            if dry_run {
                println!("（--dry-run：没有写入任何东西）");
            }
            Ok(())
        }
        // `logs-export` 需要区分两种退出码，已经在 `run` 里提前接住；走到这里说明
        // 有人新加了一条调用路径却忘了走那个入口。
        PluginAction::LogsExport { .. } => unreachable!("logs-export 已在 run 里提前处理"),
        PluginAction::Page { .. } => unreachable!("page 已在 run_inner 里提前处理"),
        PluginAction::Validate { .. } => unreachable!("validate 已在 run_inner 里提前处理"),
        PluginAction::Deps { .. } => unreachable!("deps 已在 run_inner 里提前处理"),
        PluginAction::Graph { .. } => unreachable!("graph 已在 run_inner 里提前处理"),
        PluginAction::Sync { action } => {
            use base64::Engine as _;
            let seal = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
            let unseal = |text: &str| -> std::result::Result<Vec<u8>, String> {
                let raw = text.trim();
                let raw = raw
                    .split_once("base64,")
                    .map(|(_, tail)| tail)
                    .unwrap_or(raw);
                base64::engine::general_purpose::STANDARD
                    .decode(raw.as_bytes())
                    .map_err(|err| format!("同步包不是合法的 base64：{err}"))
            };
            match action {
                SyncAction::Export {
                    out,
                    secrets,
                    history,
                } => {
                    let exported = sync
                        .export_plugin_state(&host, None, secrets, history)
                        .await
                        .map_err(|e| e.to_string())?;
                    let text = seal(&exported.sealed);
                    if out == "-" {
                        println!("{text}");
                    } else {
                        std::fs::write(&out, format!("{text}\n")).map_err(|e| e.to_string())?;
                        let history_note = if history {
                            format!("，带 {} 条配置历史", exported.history)
                        } else {
                            String::new()
                        };
                        println!(
                            "✓ 已导出 {} 个插件的状态同步包到 {out}（{} 字节，抹掉 {} 个密钥字段{history_note}）",
                            exported.plugins,
                            exported.sealed.len(),
                            exported.redacted.len()
                        );
                    }
                    Ok(())
                }
                SyncAction::Import {
                    path,
                    dry_run,
                    history,
                } => {
                    let text = if path == "-" {
                        let mut buffer = String::new();
                        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
                            .map_err(|e| e.to_string())?;
                        buffer
                    } else {
                        std::fs::read_to_string(&path).map_err(|e| e.to_string())?
                    };
                    let sealed = unseal(&text)?;
                    let report = sync
                        .import_plugin_state(&host, &sealed, dry_run, history)
                        .await
                        .map_err(|e| e.to_string())?;
                    if report.applied.is_empty() && report.skipped.is_empty() {
                        println!("（同步包里没有可对齐的插件）");
                    }
                    for item in &report.applied {
                        let mut parts = Vec::new();
                        if let Some(enabled) = item.enabled {
                            parts.push(if enabled { "启用" } else { "停用" }.to_string());
                        }
                        if !item.config_keys.is_empty() {
                            parts.push(format!("配置 {}", item.config_keys.join(", ")));
                        }
                        println!(
                            "{}  {:<24} {}",
                            if dry_run { "·" } else { "✓" },
                            item.id,
                            parts.join(" · ")
                        );
                    }
                    for item in &report.skipped {
                        println!("!  {:<24} {}", item.id, item.reason);
                    }
                    if report.history_entries > 0 {
                        println!("✓ 合并 {} 条配置历史", report.history_entries);
                    }
                    Ok(())
                }
                SyncAction::Stats => {
                    let (pending, resolved) = conflict_store
                        .sync_conflict_stats()
                        .await
                        .map_err(|e| e.to_string())?;
                    println!("{pending} 条待裁决 / {resolved} 条已裁决");
                    Ok(())
                }
                SyncAction::Prune { days, dry_run } => {
                    let removed = if dry_run {
                        conflict_store
                            .count_prunable_sync_conflicts(days)
                            .await
                            .map_err(|e| e.to_string())?
                    } else {
                        conflict_store
                            .prune_sync_conflicts(days, true)
                            .await
                            .map_err(|e| e.to_string())?
                    };
                    let (pending, resolved) = conflict_store
                        .sync_conflict_stats()
                        .await
                        .map_err(|e| e.to_string())?;
                    if dry_run {
                        println!(
                            "（--dry-run）会清理 {removed} 条，剩 {pending} 条待裁决 / {resolved} 条已裁决"
                        );
                    } else {
                        println!("清理 {removed} 条，剩 {pending} 条待裁决 / {resolved} 条已裁决");
                    }
                    Ok(())
                }
            }
        }
        PluginAction::Hooks { .. } => unreachable!("hooks 已在 run_inner 里提前处理"),
        PluginAction::Commands { .. } => unreachable!("commands 已在 run_inner 里提前处理"),
        PluginAction::Stats { .. } => unreachable!("stats 已在 run_inner 里提前处理"),
        PluginAction::Index { .. } => unreachable!("index 已在 run_inner 里提前处理"),
        PluginAction::Keygen { .. } => unreachable!("keygen 已在 run_inner 里提前处理"),
    }
}

fn permission_list(raw: &serde_json::Value) -> String {
    let caps: Vec<String> = match raw {
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    };
    if caps.is_empty() {
        "（无）".into()
    } else {
        caps.join(", ")
    }
}

/// 本机已装插件版本表（安装计划据此区分「已满足」和「版本不满足」）。
async fn installed_versions(host: &PluginHost) -> std::collections::BTreeMap<String, String> {
    host.list()
        .await
        .map(|items| {
            items
                .into_iter()
                .map(|item| (item.id, item.version))
                .collect()
        })
        .unwrap_or_default()
}

/// `--dry-run` 的计划输出：`将安装：base 0.2.0 → kit 0.3.0（已满足：core）`。
fn print_plan(index: &RegistryIndex, plan: &lumen_plugins::registry::InstallPlan) {
    let steps: Vec<String> = plan
        .order
        .iter()
        .map(|id| match index.entry(id) {
            Ok(entry) => format!("{} {}", entry.id, entry.version),
            Err(_) => id.clone(),
        })
        .collect();
    let mut line = format!("将安装：{}", steps.join(" → "));
    if !plan.already.is_empty() {
        line.push_str(&format!("（已满足：{}）", plan.already.join("、")));
    }
    println!("{line}");
}

fn print_permissions(manifest: &PluginManifest) {
    if manifest.permissions.is_empty() {
        println!("权限：无（只能做纯计算）");
        return;
    }
    println!("权限（{} 项）：", manifest.permissions.len());
    for cap in &manifest.permissions {
        println!("  · {cap:<6} {}", describe_permission(cap));
    }
}

/// 已装同 id 时：新版本必须更高，除非 `--force`。
async fn check_version_policy(
    host: &PluginHost,
    manifest: &PluginManifest,
    force: bool,
) -> std::result::Result<(), String> {
    let existing = match host.get(&manifest.id).await {
        Ok(info) => info,
        Err(_) => return Ok(()),
    };
    if force {
        println!(
            "已安装 {} {}，按 --force 覆盖为 {}",
            existing.id, existing.version, manifest.version
        );
        return Ok(());
    }
    let old = semver::Version::parse(existing.version.trim())
        .map_err(|e| format!("已安装版本不是合法 semver：{e}"))?;
    let new = semver::Version::parse(manifest.version.trim())
        .map_err(|e| format!("插件版本不是合法 semver：{e}"))?;
    if new <= old {
        return Err(format!(
            "已安装 {} {}，新版本 {} 不更高；确认要覆盖/降级请加 --force",
            existing.id, existing.version, manifest.version
        ));
    }
    println!(
        "升级：{} {} → {}",
        existing.id, existing.version, manifest.version
    );
    Ok(())
}

fn confirm(yes: bool, prompt: &str) -> std::result::Result<(), String> {
    if yes {
        return Ok(());
    }
    print!("{prompt} [y/N] ");
    std::io::stdout().flush().ok();
    if !std::io::stdin().is_terminal() {
        return Err("非交互环境请加 --yes".into());
    }
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| format!("读取输入失败：{e}"))?;
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => Err("已取消".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::FromArgMatches;
    use lumen_store::plugin_logs::AggregateLogEntry;

    /// 把一串参数当成独立的 `lumen plugin logs-export` 解析（不经过整个 `lumen`）。
    fn parse_export(argv: &[&str]) -> std::result::Result<PluginAction, clap::Error> {
        let command = <PluginAction as clap::Subcommand>::augment_subcommands(
            clap::Command::new("plugin").no_binary_name(true),
        );
        let mut full = vec!["logs-export"];
        full.extend_from_slice(argv);
        let matches = command.try_get_matches_from(full)?;
        PluginAction::from_arg_matches(&matches)
    }

    fn entry(
        at: &str,
        plugin: &str,
        level: &str,
        session: Option<&str>,
        msg: &str,
    ) -> AggregateLogEntry {
        AggregateLogEntry {
            id: format!("id-{at}"),
            plugin_id: plugin.to_string(),
            level: level.to_string(),
            message: msg.to_string(),
            at: at.to_string(),
            session_id: session.map(str::to_string),
        }
    }

    /// 表头 + BOM + CRLF 是给 Excel 的三件套，缺一个中文就会乱码或整表错行。
    #[test]
    fn csv_has_bom_crlf_header() {
        let body = export_csv(&[]);
        assert_eq!(body, "\u{feff}at,plugin,level,session,message\r\n");
    }

    /// 逗号/引号/换行必须按 RFC4180 逃逸，否则一条日志能把整张表撑歪。
    #[test]
    fn csv_escapes_rfc4180() {
        let rows = [entry(
            "2026-12-01T00:00:00.000Z",
            "demo",
            "warn",
            None,
            "a,b \"c\"\nd",
        )];
        let body = export_csv(&rows);
        assert!(
            body.contains("\"a,b \"\"c\"\"\nd\""),
            "逗号/引号/换行要加引号并双写引号，实际：{body}"
        );
        // `session` 为 None 时是空列，不写 `-`（`-` 是 `logs` 列表里给人看占位符）。
        assert!(
            body.contains("2026-12-01T00:00:00.000Z,demo,warn,,\"a,b"),
            "空 session 应该是空列，实际：{body}"
        );
        // 行尾必须是 CRLF，且每条记录只占「一个」逻辑行。
        assert!(body.ends_with("\r\n") && body.matches("\r\n").count() == 2);
    }

    #[test]
    fn csv_field_quotes_only_when_needed() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("中文也原样"), "中文也原样");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_field("line1\nline2"), "\"line1\nline2\"");
        assert_eq!(csv_field("crlf\r\n"), "\"crlf\r\n\"");
    }

    #[test]
    fn format_accepts_only_csv_and_json() {
        assert_eq!(parse_export_format("csv").unwrap(), LogsExportFormat::Csv);
        assert_eq!(
            parse_export_format(" JSON ").unwrap(),
            LogsExportFormat::Json
        );
        let err = parse_export_format("xml").expect_err("xml 不是合法格式");
        assert!(
            err.contains("csv") && err.contains("json"),
            "错误里要点名两种格式：{err}"
        );
    }

    /// 缺省值必须是 `csv` + stdout：`lumen plugin logs-export` 不带参数就该能用。
    #[test]
    fn defaults_are_csv_to_stdout() {
        let action = parse_export(&[]).unwrap();
        match action {
            PluginAction::LogsExport {
                format,
                out,
                plugin,
                ..
            } => {
                assert_eq!(format, LogsExportFormat::Csv);
                assert_eq!(out, "-");
                assert!(plugin.is_empty());
            }
            other => panic!("解析成了别的子命令：{other:?}"),
        }
    }

    /// `--plugin` 的两种写法都要认：逗号分隔 + 重复传。
    #[test]
    fn plugin_accepts_both_spellings() {
        let action = parse_export(&["--plugin", "a,b", "--plugin", "c"]).unwrap();
        match action {
            PluginAction::LogsExport { plugin, .. } => {
                assert_eq!(plugin, vec!["a", "b", "c"], "逗号与重复传要混着能拼起来");
            }
            other => panic!("解析成了别的子命令：{other:?}"),
        }
    }

    /// `--session` 从 clap 到过滤器：trim 在验层做，空白等于没给，超长是参数错误。
    #[test]
    fn session_filter_parses_trims_and_is_capped() {
        let action = parse_export(&["--session", " s1 "]).unwrap();
        match action {
            PluginAction::LogsExport { session, .. } => {
                assert_eq!(session.as_deref(), Some(" s1 "), "clap 原样收下");
            }
            other => panic!("解析成了别的子命令：{other:?}"),
        }

        let plan = logs_export_plan(&[], None, None, None, None, Some(" s1 "), None).unwrap();
        assert_eq!(
            plan.filter.session_id.as_deref(),
            Some("s1"),
            "trim 后进 SQL"
        );

        let blank = logs_export_plan(&[], None, None, None, None, Some("   "), None).unwrap();
        assert!(blank.filter.session_id.is_none(), "空白等于不筛");

        let max = "x".repeat(lumen_store::plugin_logs::SESSION_FILTER_MAX);
        let plan = logs_export_plan(&[], None, None, None, None, Some(&max), None).unwrap();
        assert_eq!(plan.filter.session_id.as_deref(), Some(max.as_str()));

        let err = logs_export_plan(&[], None, None, None, None, Some(&format!("{max}y")), None)
            .unwrap_err();
        assert_eq!(err.code(), 2, "超长是参数错误，不是运行错误");
        assert_eq!(
            err.message(),
            format!(
                "--session 最多 {} 个字符",
                lumen_store::plugin_logs::SESSION_FILTER_MAX
            )
        );
    }

    /// 越界不是错误：`--limit` 夹到 1..=5000，插件集合截到 64，搜索词截到 200 字符。
    #[test]
    fn out_of_range_values_are_clamped() {
        let huge = (0..70).map(|i| format!("p{i}")).collect::<Vec<_>>();
        let plan = logs_export_plan(&huge, None, None, None, None, None, Some(999_999)).unwrap();
        assert_eq!(plan.rows, lumen_store::plugin_logs::PLUGIN_LOG_EXPORT_MAX);
        assert_eq!(
            plan.filter.plugins.as_ref().map(Vec::len),
            Some(lumen_store::plugin_logs::AGGREGATE_PLUGIN_MAX)
        );
        // 过滤器自身也要留出「多要一行」的空间，否则 `hasMore` 永远判不出来。
        assert_eq!(plan.filter.limit, plan.rows + 1);

        let plan = logs_export_plan(&[], None, None, None, None, None, Some(0)).unwrap();
        assert_eq!(plan.rows, 1, "0 行没有意义，夹到 1");

        let long = "字".repeat(300);
        let plan = logs_export_plan(&[], None, None, None, Some(&long), None, None).unwrap();
        assert_eq!(
            plan.filter.search.as_deref().map(|s| s.chars().count()),
            Some(lumen_store::plugin_logs::PLUGIN_LOG_SEARCH_MAX)
        );
    }

    /// 等级与时间的校验口径必须和 HTTP 端点一致——这是「CLI 对等物」的核心承诺。
    #[test]
    fn level_and_time_match_http_semantics() {
        let plan = logs_export_plan(&[], Some("ALL"), None, None, None, None, None).unwrap();
        assert!(plan.filter.min_level.is_none(), "all 等于不筛");

        let plan = logs_export_plan(&[], Some("Warn"), None, None, None, None, None).unwrap();
        assert_eq!(
            plan.filter.min_level,
            Some(lumen_store::plugin_logs::LogLevel::Warn),
            "等级大小写不敏感"
        );

        let err = logs_export_plan(&[], Some("fatal"), None, None, None, None, None).unwrap_err();
        assert_eq!(err.code(), 2, "等级写错是参数错误");
        assert!(err.message().contains("fatal"));

        let plan = logs_export_plan(
            &[],
            None,
            Some("2026-11-30T00:00:00Z"),
            Some("2026-12-01T00:00:00Z"),
            None,
            None,
            None,
        )
        .unwrap();
        // 归一成定长 UTC 毫秒串才能直接做字符串比较（存储层的前提）。
        assert_eq!(
            plan.filter.since.as_deref(),
            Some("2026-11-30T00:00:00.000Z")
        );
        assert_eq!(
            plan.filter.until.as_deref(),
            Some("2026-12-01T00:00:00.000Z")
        );

        let err = logs_export_plan(&[], None, Some("昨天"), None, None, None, None).unwrap_err();
        assert_eq!(err.code(), 2);
        assert_eq!(err.message(), "since 需要 RFC3339 时间：昨天");

        let err = logs_export_plan(
            &[],
            None,
            Some("2026-12-02T00:00:00Z"),
            Some("2026-12-01T00:00:00Z"),
            None,
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err.message(), "since 不能晚于 until");
    }

    /// 空白参数等于没传：`--plugin " "` 不该变成「筛一个叫空串的插件」。
    #[test]
    fn blank_filters_become_none() {
        let plan = logs_export_plan(
            &[" ".to_string(), "".to_string()],
            Some("  "),
            Some("   "),
            Some(""),
            Some("   "),
            Some("   "),
            None,
        )
        .unwrap();
        assert!(plan.filter.plugins.is_none());
        assert!(plan.filter.min_level.is_none());
        assert!(plan.filter.since.is_none());
        assert!(plan.filter.until.is_none());
        assert!(plan.filter.search.is_none());
        assert!(plan.filter.session_id.is_none(), "空白 --session 等于不筛");
    }

    /// JSON 的字段名是给下游脚本用的契约，改一个字母就毁掉兼容性。
    #[test]
    fn json_shape_matches_http_export() {
        let plan = logs_export_plan(&[], Some("warn"), None, None, None, None, Some(5)).unwrap();
        let rows = [entry(
            "2026-12-01T00:00:00.000Z",
            "demo",
            "error",
            Some("s1"),
            "炸了",
        )];
        let tmp =
            std::env::temp_dir().join(format!("lumen-logs-export-{}.json", std::process::id()));
        write_export_body(
            tmp.to_str().unwrap(),
            LogsExportFormat::Json,
            &plan,
            &rows,
            true,
        )
        .expect("写临时文件");
        let text = std::fs::read_to_string(&tmp).expect("读回临时文件");
        std::fs::remove_file(&tmp).ok();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        for key in ["exportedAt", "filters", "count", "hasMore", "items"] {
            assert!(value.get(key).is_some(), "缺字段 {key}：{text}");
        }
        assert_eq!(value["count"], 1);
        assert_eq!(value["hasMore"], true);
        assert_eq!(value["filters"]["level"], "warn");
        // 行对象用 `pluginId`（camelCase），和 HTTP 端点逐字一致。
        assert_eq!(value["items"][0]["pluginId"], "demo");
        assert_eq!(value["items"][0]["sessionId"], "s1");
    }

    /// `--out -` 的字节约定：末尾不能多一个换行，否则重定向出来的文件和附件不一样。
    #[test]
    fn csv_body_ends_with_exactly_one_crlf() {
        let rows = [entry(
            "2026-12-01T00:00:00.000Z",
            "demo",
            "info",
            None,
            "hi",
        )];
        let body = export_csv(&rows);
        assert!(
            body.ends_with("hi\r\n"),
            "最后一行以单个 CRLF 收尾：{body:?}"
        );
        assert!(!body.ends_with("\r\n\r\n"), "不能多出一个空行：{body:?}");
    }

    /// `--meta` 的三种形态：不带值（clap 的 `default_missing_value` 给空串）、显式路径、
    /// 后面紧跟另一个开关时不能把那个开关吞成值；不给就是 `None`。
    #[test]
    fn meta_flag_takes_an_optional_path() {
        match parse_export(&["--meta"]).unwrap() {
            PluginAction::LogsExport { meta, .. } => assert_eq!(meta.as_deref(), Some("")),
            other => panic!("解析成了别的子命令：{other:?}"),
        }
        match parse_export(&["--meta", "/tmp/x.meta.json"]).unwrap() {
            PluginAction::LogsExport { meta, .. } => {
                assert_eq!(meta.as_deref(), Some("/tmp/x.meta.json"));
            }
            other => panic!("解析成了别的子命令：{other:?}"),
        }
        match parse_export(&["--meta", "--out", "/tmp/a.csv"]).unwrap() {
            PluginAction::LogsExport { meta, out, .. } => {
                assert_eq!(meta.as_deref(), Some(""), "不能把后面的 --out 当成路径");
                assert_eq!(out, "/tmp/a.csv");
            }
            other => panic!("解析成了别的子命令：{other:?}"),
        }
        match parse_export(&[]).unwrap() {
            PluginAction::LogsExport { meta, .. } => assert_eq!(meta, None, "缺省不写 meta"),
            other => panic!("解析成了别的子命令：{other:?}"),
        }
    }

    /// `--meta` 与 `--format json` / `--out -` 的组合是**参数错误**（退出码 2），
    /// 不能等正文写完才报运行错误：那时用户已经从管道里拿到一份完整 CSV 了。
    #[test]
    fn meta_rejects_json_and_blind_stdout() {
        let err = logs_export_meta_target(Some(""), "/tmp/a.csv", LogsExportFormat::Json)
            .expect_err("json + meta 是参数错误");
        assert_eq!(err.code(), 2);
        assert!(
            err.message().contains("只对 csv 生效"),
            "要说清为什么：{}",
            err.message()
        );

        let err = logs_export_meta_target(Some(""), "-", LogsExportFormat::Csv)
            .expect_err("stdout 旁边没有「旁边」");
        assert_eq!(err.code(), 2);

        // 显式路径可以配 stdout：正文进管道，摘要算「我们发出去的那串字节」。
        assert_eq!(
            logs_export_meta_target(Some("/tmp/a.meta.json"), "-", LogsExportFormat::Csv).unwrap(),
            MetaTarget::Explicit(PathBuf::from("/tmp/a.meta.json"))
        );
        assert_eq!(
            logs_export_meta_target(None, "-", LogsExportFormat::Csv).unwrap(),
            MetaTarget::Off
        );
    }

    /// 旁挂文件名：`logs.csv` → `logs.meta.json`；显式目录用同一套主干名。
    #[test]
    fn meta_sidecar_naming_strips_the_extension() {
        let export = std::path::Path::new("/tmp/lumen/logs.csv");
        assert_eq!(
            meta_sidecar_path(&MetaTarget::Beside, export),
            PathBuf::from("/tmp/lumen/logs.meta.json")
        );
        let dir = std::env::temp_dir();
        assert_eq!(
            meta_sidecar_path(&MetaTarget::Explicit(dir.clone()), export),
            dir.join("logs.meta.json")
        );
        assert_eq!(
            meta_sidecar_path(&MetaTarget::Explicit(PathBuf::from("/tmp/x.json")), export),
            PathBuf::from("/tmp/x.json")
        );
        assert_eq!(
            sidecar_name(std::path::Path::new("/tmp/logs")),
            "logs.meta.json",
            "没有扩展名时就是 <名字>.meta.json"
        );
    }

    /// 端到端：先落正文、再算摘要、最后写 meta；`count` 是**数据行**（不含表头），
    /// 摘要与磁盘上的字节一致（和 smoke 里 `sha256sum` 那条同一个口径）。
    #[test]
    fn meta_sidecar_matches_the_written_file() {
        let dir = std::env::temp_dir().join(format!("lumen-meta-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("logs.csv");
        let out = out.to_str().unwrap().to_string();
        let rows = [
            entry("2026-12-01T00:00:00.000Z", "demo", "warn", None, "a,b"),
            entry(
                "2026-12-01T00:00:01.000Z",
                "demo",
                "error",
                None,
                "换行\n也行",
            ),
        ];
        let plan = logs_export_plan(
            &["demo".to_string()],
            Some("warn"),
            None,
            None,
            None,
            None,
            Some(10),
        )
        .unwrap();
        let written = write_export_body(&out, LogsExportFormat::Csv, &plan, &rows, false).unwrap();
        write_meta_sidecar(
            &MetaTarget::Beside,
            &out,
            LogsExportFormat::Csv,
            &plan,
            &rows,
            false,
            &written,
        )
        .unwrap();

        let text = std::fs::read_to_string(dir.join("logs.meta.json")).unwrap();
        let meta: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(meta["kind"], "lumen.plugin-logs.export");
        assert_eq!(meta["version"], 1);
        assert_eq!(meta["format"], "csv");
        assert_eq!(meta["count"], 2, "两条日志 = 两行数据（不含表头）");
        assert_eq!(meta["hasMore"], false);
        assert_eq!(meta["filters"]["level"], "warn");
        assert_eq!(meta["filters"]["plugin"], serde_json::json!(["demo"]));
        assert_eq!(meta["filters"]["limit"], 10);
        assert_eq!(meta["file"]["name"], "logs.csv", "只记文件名，不记路径");

        let disk = std::fs::read(&out).unwrap();
        assert_eq!(meta["file"]["bytes"], disk.len());
        assert_eq!(
            meta["file"]["sha256"],
            lumen_plugins::registry::file_sha256(std::path::Path::new(&out)).unwrap()
        );
        // `count` = 2 与「CRLF 出现 3 次（表头 + 两条数据）」并不矛盾：表头不算数据行。
        // 也不能用「数 `\n`」来数行——第二条消息里那个裸 `\n` 是引号内的字段换行，
        // 纪录分隔符只认 CRLF。
        let crlf = disk.windows(2).filter(|pair| *pair == b"\r\n").count();
        assert_eq!(crlf, 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `--all` 与它的别名 `--full` 都要认；不给就是「只导最新一批」。
    #[test]
    fn all_flag_and_its_alias_parse() {
        for argv in [["--all"], ["--full"]] {
            match parse_export(&argv).unwrap() {
                PluginAction::LogsExport {
                    all,
                    max_pages,
                    max_rows,
                    ..
                } => {
                    assert!(all, "{argv:?} 应该打开 --all");
                    assert_eq!(max_pages, None, "缺省不给值，靠 logs_export_all_options 补");
                    assert_eq!(max_rows, None);
                }
                other => panic!("解析成了别的子命令：{other:?}"),
            }
        }
        match parse_export(&[]).unwrap() {
            PluginAction::LogsExport { all, .. } => assert!(!all, "缺省不是 --all"),
            other => panic!("解析成了别的子命令：{other:?}"),
        }
    }

    /// `--max-pages` / `--max-rows` 只在 `--all` 下有意义；两个缺省值是 40 与 20 万。
    #[test]
    fn all_options_validate_and_default() {
        let off = logs_export_all_options(false, None, None).unwrap();
        assert!(!off.enabled);

        let err = logs_export_all_options(false, Some(2), None).unwrap_err();
        assert_eq!(err.code(), 2, "不开 --all 给 --max-pages 是参数错误");
        assert!(err.message().contains("--max-pages"));
        let err = logs_export_all_options(false, None, Some(2)).unwrap_err();
        assert_eq!(err.code(), 2);
        assert!(err.message().contains("--max-rows"));

        let on = logs_export_all_options(true, None, None).unwrap();
        assert_eq!(on.max_pages, LOGS_EXPORT_ALL_MAX_PAGES);
        assert_eq!(on.max_rows, LOGS_EXPORT_ALL_MAX_ROWS);
        // 两个缺省值互相兜底：40 份 × 每份 5000 行 = 20 万行。
        assert_eq!(
            LOGS_EXPORT_ALL_MAX_PAGES * lumen_store::plugin_logs::PLUGIN_LOG_EXPORT_MAX,
            LOGS_EXPORT_ALL_MAX_ROWS
        );

        assert_eq!(
            logs_export_all_options(true, Some(3), Some(0)).unwrap(),
            ExportAll {
                enabled: true,
                max_pages: 3,
                max_rows: 0
            },
            "`--max-rows 0` 是「不限」，不是「一行都别导」"
        );

        let err = logs_export_all_options(true, Some(0), None).unwrap_err();
        assert_eq!(err.code(), 2);
        assert!(err.message().contains("--max-pages"));
        let err = logs_export_all_options(true, None, Some(-1)).unwrap_err();
        assert_eq!(err.code(), 2);
    }

    /// 续导提示用的「前一毫秒」：借位要从毫秒一路数到年（闰年也算）。
    #[test]
    fn previous_millisecond_steps_back_one_ms() {
        let cases = [
            ("2026-12-01T08:01:02.123Z", "2026-12-01T08:01:02.122Z"),
            ("2026-12-01T08:01:02.000Z", "2026-12-01T08:01:01.999Z"),
            ("2026-12-01T08:01:00.000Z", "2026-12-01T08:00:59.999Z"),
            ("2026-12-01T08:00:00.000Z", "2026-12-01T07:59:59.999Z"),
            ("2026-12-01T00:00:00.000Z", "2026-11-30T23:59:59.999Z"),
            ("2026-01-01T00:00:00.000Z", "2025-12-31T23:59:59.999Z"),
            // 闰年二月：2024 是闰年（2026-03-01 的前一天是 02-29）。
            ("2024-03-01T00:00:00.000Z", "2024-02-29T23:59:59.999Z"),
            // 平年：2026 的 03-01 前一天是 02-28。
            ("2026-03-01T00:00:00.000Z", "2026-02-28T23:59:59.999Z"),
            // 整百年不是闰年（1900 与 2000 的差别就在这儿）。
            ("1900-03-01T00:00:00.000Z", "1900-02-28T23:59:59.999Z"),
            ("2000-03-01T00:00:00.000Z", "2000-02-29T23:59:59.999Z"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                previous_millisecond(input).as_deref(),
                Some(expected),
                "{input} 的前一毫秒"
            );
        }
        // 形状不认识就不猜：调用点会退回闭区间的写法。
        for bad in [
            "2026-12-01T08:01:02Z",
            "2026-12-01 08:01:02.123Z",
            "2026-13-01T08:01:02.123Z",
            "2026-12-32T08:01:02.123Z",
            "昨天",
            "",
        ] {
            assert_eq!(previous_millisecond(bad), None, "{bad:?} 不是定长毫秒串");
        }
    }

    /// 分份命名：主干名来自 `--out`（去扩展名），扩展名跟 `--format` 走。
    #[test]
    fn part_path_keeps_directory_and_switches_extension() {
        assert_eq!(
            part_path("/tmp/x.csv", 1, LogsExportFormat::Csv),
            PathBuf::from("/tmp/x-part01.csv")
        );
        assert_eq!(
            part_path("/tmp/x.csv", 12, LogsExportFormat::Csv),
            PathBuf::from("/tmp/x-part12.csv"),
            "两位补零，`ls` 的字典序就是导出顺序"
        );
        assert_eq!(
            part_path("/tmp/dir/logs.csv", 2, LogsExportFormat::Json),
            PathBuf::from("/tmp/dir/logs-part02.json")
        );
        // 相对路径（没有目录部分）就是当前目录里的名字，不能变成 `/x-part01.csv`。
        assert_eq!(
            part_path("x.csv", 1, LogsExportFormat::Csv),
            PathBuf::from("x-part01.csv")
        );
        assert_eq!(
            part_path("logs", 1, LogsExportFormat::Csv),
            PathBuf::from("logs-part01.csv")
        );
    }

    /// 切点落在同一毫秒中间时，把这一毫秒的行一并带进这一份（宁可多几行）。
    #[test]
    fn millisecond_boundary_is_never_split() {
        let rows: Vec<AggregateLogEntry> = [
            ("2026-12-01T00:00:03.000Z", "c"),
            ("2026-12-01T00:00:02.000Z", "b2"),
            ("2026-12-01T00:00:02.000Z", "b1"),
            ("2026-12-01T00:00:01.000Z", "a"),
        ]
        .iter()
        .map(|(at, id)| AggregateLogEntry {
            id: (*id).to_string(),
            plugin_id: "demo".to_string(),
            level: "info".to_string(),
            message: (*id).to_string(),
            at: (*at).to_string(),
            session_id: None,
        })
        .collect();
        // 切在第 2 行（`02.000Z` 的第一条）之前：同一毫秒的另一条一起带进来。
        assert_eq!(keep_whole_millisecond(&rows, 2), 3);
        // 切点本来就在毫秒边界上：不动。
        assert_eq!(keep_whole_millisecond(&rows, 1), 1);
        assert_eq!(keep_whole_millisecond(&rows, 4), 4);
        // 空窗口不能 panic（`cut - 1` 会下溢）。
        assert_eq!(keep_whole_millisecond(&[], 0), 0);
    }
}
