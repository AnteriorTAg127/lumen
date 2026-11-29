//! `lumen plugin` 子命令：发现、校验、安装、启停、卸载插件。
//!
//! 这些操作直接读写数据目录里的插件表与插件目录，不启动 HTTP 服务；
//! 服务在跑时也能用（SQLite 走 IMMEDIATE 事务），但装完要在界面里点
//! 「重载插件」或重启才会生效。

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use clap::Subcommand;
use lumen_core::config::AppConfig;
use lumen_plugins::registry::{describe_permission, verify_entry, RegistryIndex};
use lumen_plugins::{PluginHost, PluginManifest};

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
    /// 只校验不安装：清单、wasm、权限、工具
    Verify { path: PathBuf },
    /// 插件自带的页面：列出声明、把 html 导出到文件
    #[command(name = "page")]
    Page {
        #[command(subcommand)]
        action: PageAction,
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
    },
    /// 导入插件状态同步包
    Import {
        /// 包文件（base64 文本）；`-` 表示标准输入
        path: String,
        /// 只看会做什么，不落盘
        #[arg(long)]
        dry_run: bool,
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

/// 执行一个插件子命令，返回进程退出码。
pub fn run(action: PluginAction, data_dir: Option<PathBuf>) -> i32 {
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
    if let PluginAction::Index { dir, out, name } = action {
        let index = RegistryIndex::build(&dir, name).map_err(|e| e.to_string())?;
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
        return Ok(());
    }

    // `validate` 也只读插件目录：连数据目录都不用建，先处理。
    if let PluginAction::Validate { dir, json } = action {
        return run_validate(&dir, json);
    }

    let config = AppConfig::resolve(data_dir, None).map_err(|e| e.to_string())?;
    config.ensure_dirs().map_err(|e| e.to_string())?;
    match action {
        // 页面读取只碰插件目录，也不建库：服务在跑时照样能导。
        PluginAction::Page { action } => run_page(&config, action),
        other => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("创建运行时失败：{e}"))?;
            runtime.block_on(async move { dispatch(other, &config).await })
        }
    }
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

async fn dispatch(action: PluginAction, config: &AppConfig) -> std::result::Result<(), String> {
    let store = lumen_store::Store::open(config.db_path()).map_err(|e| e.to_string())?;
    let sync = lumen_agent::sync::SyncService::new(
        std::sync::Arc::new(store.clone()),
        std::sync::Arc::new(config.clone()),
    );
    let conflict_store = store.clone();
    let host = PluginHost::new(store, config.clone()).map_err(|e| e.to_string())?;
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
        } => {
            let mut remote_dir: Option<PathBuf> = None;
            let dir = match repo {
                Some(repo) if lumen_api::market_remote::is_remote(&repo) => {
                    let (base, index) = lumen_api::market_remote::fetch_index(&repo)
                        .await
                        .map_err(|e| e.payload().error)?;
                    let entry = index.entry(&target).map_err(|e| e.to_string())?;
                    if let Some(min) = entry.min_lumen.as_deref() {
                        if !lumen_plugins::registry::meets_min_lumen(env!("CARGO_PKG_VERSION"), min)
                        {
                            return Err(format!(
                                "插件 `{}` 需要 Lumen ≥ {min}，当前是 {}",
                                entry.id,
                                env!("CARGO_PKG_VERSION")
                            ));
                        }
                    }
                    let dir =
                        lumen_api::market_remote::materialize(&base, entry, allow_hash_mismatch)
                            .await
                            .map_err(|e| e.payload().error)?;
                    println!(
                        "远程仓库 {} · {} {}（sha256 ✓）",
                        index.name, entry.name, entry.version
                    );
                    remote_dir = Some(dir.clone());
                    dir
                }
                Some(repo) => {
                    let repo = PathBuf::from(repo);
                    let index = RegistryIndex::load(&repo).map_err(|e| e.to_string())?;
                    let entry = index.entry(&target).map_err(|e| e.to_string())?;
                    let (manifest, dir) =
                        verify_entry(&repo, entry, env!("CARGO_PKG_VERSION"), allow_hash_mismatch)
                            .map_err(|e| e.to_string())?;
                    println!(
                        "仓库 {} · {} {}（sha256 ✓）",
                        index.name, manifest.name, manifest.version
                    );
                    dir
                }
                None => {
                    let dir = PathBuf::from(&target);
                    let manifest = PluginManifest::from_dir(&dir).map_err(|e| e.to_string())?;
                    println!("本地目录 · {} {}", manifest.name, manifest.version);
                    dir
                }
            };
            let manifest = PluginManifest::from_dir(&dir).map_err(|e| e.to_string())?;
            print_permissions(&manifest);
            check_version_policy(&host, &manifest, force).await?;
            confirm(yes, "继续安装？")?;

            let info = host.install(&dir).await.map_err(|e| e.to_string())?;
            if let Some(dir) = remote_dir {
                lumen_api::market_remote::cleanup(&dir);
            }
            println!(
                "✓ 已安装 {} {}（{} 个工具）",
                info.name,
                info.version,
                info.tools.len()
            );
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
        PluginAction::Verify { path } => {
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
        PluginAction::Page { .. } => unreachable!("page 已在 run_inner 里提前处理"),
        PluginAction::Validate { .. } => unreachable!("validate 已在 run_inner 里提前处理"),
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
                SyncAction::Export { out, secrets } => {
                    let exported = sync
                        .export_plugin_state(&host, None, secrets)
                        .await
                        .map_err(|e| e.to_string())?;
                    let text = seal(&exported.sealed);
                    if out == "-" {
                        println!("{text}");
                    } else {
                        std::fs::write(&out, format!("{text}\n")).map_err(|e| e.to_string())?;
                        println!(
                            "✓ 已导出 {} 个插件的状态同步包到 {out}（{} 字节，抹掉 {} 个密钥字段）",
                            exported.plugins,
                            exported.sealed.len(),
                            exported.redacted.len()
                        );
                    }
                    Ok(())
                }
                SyncAction::Import { path, dry_run } => {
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
                        .import_plugin_state(&host, &sealed, dry_run)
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
        PluginAction::Index { .. } => unreachable!("index 已在 run_inner 里提前处理"),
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
