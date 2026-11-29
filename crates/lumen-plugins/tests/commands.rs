//! 插件斜杠指令（`[[commands]]`）的集成测试。
//!
//! 与 `hooks.rs` 一样，夹具插件用 WAT 内联写（wasmi 自带 wat 支持），不需要构建产物。
//! 覆盖：
//!
//! 1. 清单解析：`name` / `description` / `tool` 三个字段落位；
//! 2. 非法 name（大写、数字开头、空格、超长、空串）被拒；
//! 3. `tool` 指向未声明的工具被拒；
//! 4. 插件内重名、超过 `MAX_COMMANDS` 被拒；
//! 5. 宿主全局唯一性：重名按插件 id 字典序先到先得，后者被跳过（不报错）；
//! 6. `run_command` 命中执行工具、未命中返回 `None`、执行失败是 `Some(Err)`；
//! 7. 参数契约：`{"text": 原文, "args": [按空白切分的词]}`。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use lumen_core::config::AppConfig;
use lumen_plugins::manifest::PluginManifest;
use lumen_plugins::{
    CommandOutcome, PluginHost, MAX_COMMANDS, MAX_COMMAND_ARGS, MAX_COMMAND_NAME_LEN,
};
use lumen_store::Store;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

struct TestEnv {
    dir: PathBuf,
    host: Arc<PluginHost>,
}

impl TestEnv {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "lumen-plugin-commands-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let store = Store::open(dir.join("lumen.db")).expect("打开测试数据库");
        let config = AppConfig::resolve(Some(dir.join("data")), None).expect("构造配置");
        let host = PluginHost::new(store, config).expect("构造 PluginHost");
        Self { dir, host }
    }

    /// 写一个带指令的插件并扫描加载。`commands` 是 `(name, description, tool)`。
    fn install(&self, id: &str, tools: &[&str], commands: &[(&str, &str, &str)], wat: &str) {
        let with_args: Vec<(&str, &str, &str, &[&str])> = commands
            .iter()
            .map(|(name, description, tool)| (*name, *description, *tool, &[][..]))
            .collect();
        self.install_with_args(id, tools, &with_args, wat);
    }

    /// 同上，但每条指令可以声明参数模板 `(name, description, tool, args)`。
    fn install_with_args(
        &self,
        id: &str,
        tools: &[&str],
        commands: &[(&str, &str, &str, &[&str])],
        wat: &str,
    ) {
        let dir = self.host.plugins_dir().join(id);
        std::fs::create_dir_all(&dir).expect("创建插件目录");
        std::fs::write(dir.join("plugin.wasm"), wat).expect("写 wasm");
        std::fs::write(
            dir.join("plugin.toml"),
            command_manifest_args(id, tools, commands),
        )
        .expect("写清单");
    }

    async fn scan(&self) {
        self.host.scan().await.expect("扫描插件目录");
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn command_manifest_args(
    id: &str,
    tools: &[&str],
    commands: &[(&str, &str, &str, &[&str])],
) -> String {
    let mut text =
        format!("id = \"{id}\"\nname = \"{id}\"\nversion = \"0.1.0\"\nwasm = \"plugin.wasm\"\n");
    for tool in tools {
        text.push_str(&format!(
            "\n[[tools]]\nname = \"{tool}\"\ndescription = \"{tool} 工具\"\n"
        ));
    }
    for (name, description, tool, args) in commands {
        text.push_str(&format!(
            "\n[[commands]]\nname = \"{name}\"\ndescription = \"{description}\"\ntool = \"{tool}\"\n"
        ));
        if !args.is_empty() {
            let list: Vec<String> = args.iter().map(|arg| format!("\"{arg}\"")).collect();
            text.push_str(&format!("args = [{}]\n", list.join(", ")));
        }
    }
    text
}

/// 「`lumen_invoke` 一律返回该 JSON」的 WAT 插件。
fn reply_wat(reply: &str) -> String {
    let bytes = reply.as_bytes();
    let data: String = bytes.iter().map(|b| format!("\\{b:02x}")).collect();
    format!(
        r#"(module
  (memory (export "memory") 2)
  (data (i32.const 2048) "{data}")
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)
    (i64.or
      (i64.shl (i64.const 2048) (i64.const 32))
      (i64.extend_i32_u (i32.const {})))))"#,
        bytes.len()
    )
}

/// 把宿主写进 guest 的 `args` 原样回传：验证参数契约。
const ECHO_WAT: &str = r#"
(module
  (memory (export "memory") 2)
  (func (export "lumen_alloc") (param $len i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke") (param $op_ptr i32) (param $op_len i32)
                                (param $args_ptr i32) (param $args_len i32) (result i64)
    (i64.or
      (i64.shl (i64.extend_i32_u (local.get $args_ptr)) (i64.const 32))
      (i64.extend_i32_u (local.get $args_len)))))
"#;

fn greet_wat() -> String {
    reply_wat(&json!({ "message": "你好，世界" }).to_string())
}

// ---------------------------------------------------------------------------
// 清单
// ---------------------------------------------------------------------------

#[test]
fn manifest_parses_commands() {
    let text = r#"
id = "hello"
name = "Hello"
version = "0.1.0"
wasm = "hello.wasm"

[[tools]]
name = "hello_greet"
description = "打个招呼"

[[commands]]
name = "hello"
description = "打个招呼"
tool = "hello_greet"

[[commands]]
name = "greet-me_2"
tool = "hello_greet"
"#;
    let manifest = PluginManifest::parse(text).expect("清单应当通过校验");
    assert_eq!(manifest.commands.len(), 2);
    let command = manifest.command("hello").expect("hello 指令");
    assert_eq!(command.description, "打个招呼");
    assert_eq!(command.tool, "hello_greet");
    assert_eq!(command.display(), "/hello — 打个招呼");
    // 没有 description 的指令只显示名字。
    assert_eq!(manifest.command_names(), vec!["hello", "greet-me_2"]);
    assert_eq!(
        manifest.command("greet-me_2").map(|c| c.display()),
        Some("/greet-me_2".to_string())
    );
}

#[test]
fn manifest_rejects_illegal_command_name() {
    for bad in ["Hello", "1hello", "he llo", "/hello", "hello!"] {
        let text = format!(
            r#"
id = "hello"
name = "Hello"
version = "0.1.0"
wasm = "hello.wasm"

[[tools]]
name = "hello_greet"

[[commands]]
name = "{bad}"
tool = "hello_greet"
"#
        );
        let err = PluginManifest::parse(&text).expect_err("非法指令名必须被拒");
        assert!(
            err.to_string().contains("指令 name"),
            "错误应指向指令名：{err}"
        );
    }

    // 超过 32 字符。
    let too_long = "a".repeat(MAX_COMMAND_NAME_LEN + 1);
    let text = format!(
        r#"
id = "hello"
name = "Hello"
version = "0.1.0"
wasm = "hello.wasm"

[[tools]]
name = "hello_greet"

[[commands]]
name = "{too_long}"
tool = "hello_greet"
"#
    );
    let err = PluginManifest::parse(&text).expect_err("超长指令名必须被拒");
    assert!(err.to_string().contains("指令 name"), "{err}");
}

#[test]
fn manifest_rejects_undeclared_tool() {
    let text = r#"
id = "hello"
name = "Hello"
version = "0.1.0"
wasm = "hello.wasm"

[[tools]]
name = "hello_greet"

[[commands]]
name = "hello"
tool = "no_such_tool"
"#;
    let err = PluginManifest::parse(text).expect_err("未声明的工具必须被拒");
    let message = err.to_string();
    assert!(message.contains("no_such_tool"), "{message}");
    assert!(
        message.contains("hello_greet"),
        "错误应列出已声明工具：{message}"
    );
}

#[test]
fn manifest_rejects_duplicate_and_too_many_commands() {
    let duplicate = r#"
id = "hello"
name = "Hello"
version = "0.1.0"
wasm = "hello.wasm"

[[tools]]
name = "hello_greet"

[[commands]]
name = "hello"
tool = "hello_greet"

[[commands]]
name = "hello"
tool = "hello_greet"
"#;
    let err = PluginManifest::parse(duplicate).expect_err("插件内重名必须被拒");
    assert!(err.to_string().contains("指令名 `hello` 重复"), "{err}");

    let mut many = String::from(
        "id = \"hello\"\nname = \"Hello\"\nversion = \"0.1.0\"\nwasm = \"hello.wasm\"\n\n[[tools]]\nname = \"hello_greet\"\n",
    );
    for i in 0..=MAX_COMMANDS {
        many.push_str(&format!(
            "\n[[commands]]\nname = \"cmd-{i}\"\ntool = \"hello_greet\"\n"
        ));
    }
    let err = PluginManifest::parse(&many).expect_err("超过 MAX_COMMANDS 必须被拒");
    assert!(err.to_string().contains("超过上限"), "{err}");
}

// ---------------------------------------------------------------------------
// 宿主
// ---------------------------------------------------------------------------

#[tokio::test]
async fn host_lists_commands_sorted_and_first_plugin_wins() {
    let env = TestEnv::new("list");
    env.install(
        "zzz",
        &["wave"],
        &[("hello", "后到", "wave"), ("wave", "挥手", "wave")],
        &greet_wat(),
    );
    env.install(
        "aaa",
        &["greet"],
        &[("ping", "心跳", "greet"), ("hello", "先到", "greet")],
        &greet_wat(),
    );
    env.install(
        "off",
        &["greet"],
        &[("disabled", "禁用插件", "greet")],
        &greet_wat(),
    );
    env.scan().await;
    env.host.set_enabled("off", false).await.expect("禁用插件");

    let commands = env.host.commands();
    let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
    // 按名字升序，禁用插件的指令不出现。
    assert_eq!(names, vec!["hello", "ping", "wave"]);
    // 重名按插件 id 字典序先到先得：`aaa` 赢，`zzz` 的同名指令被跳过（只 warn）。
    let hello = &commands[0];
    assert_eq!(hello.plugin, "aaa");
    assert_eq!(hello.description, "先到");
    assert_eq!(hello.tool, "greet");
    assert_eq!(commands[2].plugin, "zzz");
    assert_eq!(
        hello.to_json(),
        json!({ "name": "hello", "description": "先到", "plugin": "aaa", "tool": "greet", "args": [] })
    );
}

#[tokio::test]
async fn run_command_hits_the_tool_and_misses_return_none() {
    let env = TestEnv::new("run");
    env.install(
        "hello",
        &["hello_greet"],
        &[("hello", "打个招呼", "hello_greet")],
        &greet_wat(),
    );
    env.scan().await;

    let Some(CommandOutcome::Done(output)) = env.host.run_command("hello", "世界").await else {
        panic!("指令已注册且应当执行工具");
    };
    let output = output.expect("工具执行成功");
    assert_eq!(output.display, Some(json!({ "message": "你好，世界" })));
    assert!(output.content.contains("你好，世界"));

    // 没有注册的指令返回 None：调用方按普通消息继续走模型。
    assert!(env.host.run_command("unknown", "世界").await.is_none());
    // 已注册工具名但没注册成指令，也算未命中。
    assert!(env.host.run_command("hello_greet", "").await.is_none());
}

#[tokio::test]
async fn run_command_reports_tool_errors_as_some_err() {
    let env = TestEnv::new("err");
    // 返回非 JSON → ABI 解析失败，必须是 Some(Err) 而不是 None。
    env.install(
        "hello",
        &["hello_greet"],
        &[("hello", "打个招呼", "hello_greet")],
        &reply_wat("not json"),
    );
    env.scan().await;

    let Some(CommandOutcome::Done(result)) = env.host.run_command("hello", "").await else {
        panic!("指令已注册且应当执行工具");
    };
    let err = result.expect_err("非法返回值应当报错");
    assert!(err.to_string().contains("JSON"), "{err}");
}

#[tokio::test]
async fn run_command_passes_text_and_words() {
    let env = TestEnv::new("args");
    env.install(
        "echo",
        &["echo_args"],
        &[("echo", "回显参数", "echo_args")],
        ECHO_WAT,
    );
    env.scan().await;

    let Some(CommandOutcome::Done(Ok(result))) =
        env.host.run_command("echo", "  世界  hello\tnow  ").await
    else {
        panic!("指令已注册且应当执行工具");
    };
    // 原文保留（含前后空白与制表符），词按空白切分。
    assert_eq!(
        result.display,
        Some(json!({ "text": "  世界  hello\tnow  ", "args": ["世界", "hello", "now"] }))
    );

    // 空参数：text 为空串、args 为空数组。
    let Some(CommandOutcome::Done(Ok(empty))) = env.host.run_command("echo", "").await else {
        panic!("指令已注册且应当执行工具");
    };
    assert_eq!(empty.display, Some(json!({ "text": "", "args": [] })));
}

// ---------------------------------------------------------------------------
// 参数模板
// ---------------------------------------------------------------------------

#[test]
fn manifest_parses_command_args() {
    let text = r#"
id = "demo"
name = "Demo"
version = "0.1.0"
wasm = "demo.wasm"

[[tools]]
name = "deploy_run"
description = "按环境部署"

[[commands]]
name = "deploy"
description = "部署到环境"
tool = "deploy_run"
args = ["env", "replicas"]

[[commands]]
name = "hello"
description = "打个招呼"
tool = "deploy_run"
"#;
    let manifest = PluginManifest::parse(text).expect("清单应当通过校验");
    let deploy = manifest.command("deploy").expect("deploy 指令");
    assert_eq!(deploy.args, vec!["env".to_string(), "replicas".to_string()]);
    assert_eq!(deploy.invocation(), "/deploy <env> <replicas>");
    assert_eq!(deploy.display(), "/deploy <env> <replicas> — 部署到环境");

    // 没声明 args 的指令保持旧展示与空数组。
    let hello = manifest.command("hello").expect("hello 指令");
    assert!(hello.args.is_empty());
    assert_eq!(hello.display(), "/hello — 打个招呼");
}

#[test]
fn manifest_rejects_illegal_and_duplicate_command_args() {
    for bad in ["Env", "1env", "env-x", "e nv", "env.x", ""] {
        let text = format!(
            r#"
id = "demo"
name = "Demo"
version = "0.1.0"
wasm = "demo.wasm"

[[tools]]
name = "deploy_run"

[[commands]]
name = "deploy"
tool = "deploy_run"
args = ["{bad}"]
"#
        );
        let err = PluginManifest::parse(&text).expect_err("非法参数名必须被拒");
        assert!(err.to_string().contains("参数名"), "{bad}: {err}");
    }

    let too_long = "a".repeat(25);
    let text = format!(
        r#"
id = "demo"
name = "Demo"
version = "0.1.0"
wasm = "demo.wasm"

[[tools]]
name = "deploy_run"

[[commands]]
name = "deploy"
tool = "deploy_run"
args = ["{too_long}"]
"#
    );
    let err = PluginManifest::parse(&text).expect_err("超长参数名必须被拒");
    assert!(err.to_string().contains("24 个字符"), "{err}");

    let duplicate = r#"
id = "demo"
name = "Demo"
version = "0.1.0"
wasm = "demo.wasm"

[[tools]]
name = "deploy_run"

[[commands]]
name = "deploy"
tool = "deploy_run"
args = ["env", "env"]
"#;
    let err = PluginManifest::parse(duplicate).expect_err("参数名重复必须被拒");
    assert!(err.to_string().contains("参数名 `env` 重复"), "{err}");
}

#[test]
fn manifest_rejects_too_many_command_args() {
    let args: Vec<String> = (0..=MAX_COMMAND_ARGS)
        .map(|index| format!("\"arg{index}\""))
        .collect();
    let text = format!(
        r#"
id = "demo"
name = "Demo"
version = "0.1.0"
wasm = "demo.wasm"

[[tools]]
name = "deploy_run"

[[commands]]
name = "deploy"
tool = "deploy_run"
args = [{}]
"#,
        args.join(", ")
    );
    let err = PluginManifest::parse(&text).expect_err("超过 MAX_COMMAND_ARGS 必须被拒");
    assert!(err.to_string().contains("超过上限 8"), "{err}");
}
