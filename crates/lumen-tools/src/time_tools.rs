//! 时间工具：告诉模型“现在几点”，避免它凭记忆猜日期。

use std::sync::Arc;

use async_trait::async_trait;
use lumen_core::models::{ToolSource, ToolSpec};
use lumen_core::{time, Result};
use serde_json::{json, Value};

use crate::{arg_str, object_schema, string_prop, Tool, ToolContext, ToolOutput, ToolRegistry};

pub fn register(reg: &mut ToolRegistry) {
    reg.register(Arc::new(TimeNow));
}

fn spec(name: &str, description: &str, parameters: Value, read_only: bool) -> ToolSpec {
    ToolSpec {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
        read_only,
        dangerous: false,
        source: ToolSource::Builtin,
    }
}

struct TimeNow;

#[async_trait]
impl Tool for TimeNow {
    fn spec(&self) -> ToolSpec {
        spec(
            "time_now",
            "获取当前精确时间：本地时间、星期、UTC 偏移、时区、Unix 时间戳与 ISO 时间。\n\
             什么时候用：需要知道今天日期、当前时刻、做时区换算，或回答“现在几点 / 今天周几 / 距某天还有多久”时。\n\
             不要凭记忆猜测日期，直接调用本工具。",
            object_schema(
                json!({
                    "timezone": string_prop("IANA 时区名，例如 Asia/Shanghai、America/New_York；缺省使用应用设置里的时区"),
                }),
                &[],
            ),
            true,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let tz_name = match arg_str(&args, &["timezone", "tz"]) {
            Some(tz) => tz,
            None => ctx.store.app_settings().await?.timezone,
        };
        let info = time::time_info(&tz_name);
        let content = format!(
            "当前时间：{}（{}，UTC{}）\n时区：{}\nUnix 时间戳：{}\nISO：{}",
            info.local, info.weekday, info.offset, info.timezone, info.unix, info.iso
        );
        Ok(ToolOutput::ok(content).with_display(serde_json::to_value(&info)?))
    }
}
