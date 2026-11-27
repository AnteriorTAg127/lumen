//! 时间感知：当前时间、时区、相对时间、会话时间上下文。

use chrono::Offset;
use chrono::{DateTime, Datelike, Duration, Local, SecondsFormat, TimeZone, Utc, Weekday};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

/// 当前 UTC 时间（毫秒精度 RFC3339）。
pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub fn parse_iso(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// 解析时区名，失败时回退到系统本地时区。
pub fn resolve_tz(name: &str) -> Tz {
    if let Ok(tz) = name.parse::<Tz>() {
        return tz;
    }
    // 名字不合法时，挑一个与系统当前 UTC 偏移相同的时区（中国用户会命中 Asia/Shanghai）。
    let target = Local::now().offset().fix().local_minus_utc();
    let now = Utc::now().naive_utc();
    for tz in chrono_tz::TZ_VARIANTS.iter() {
        if tz.offset_from_utc_datetime(&now).fix().local_minus_utc() == target {
            return *tz;
        }
    }
    Tz::UTC
}

fn weekday_cn(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "星期一",
        Weekday::Tue => "星期二",
        Weekday::Wed => "星期三",
        Weekday::Thu => "星期四",
        Weekday::Fri => "星期五",
        Weekday::Sat => "星期六",
        Weekday::Sun => "星期日",
    }
}

/// 生成注入系统提示的时间上下文（每轮都会变化，放在稳定前缀之后，避免破坏缓存）。
pub fn time_context(
    tz_name: &str,
    session_created_at: Option<&str>,
    last_message_at: Option<&str>,
) -> String {
    let tz = resolve_tz(tz_name);
    let now = Utc::now().with_timezone(&tz);
    let mut out = String::new();
    out.push_str("## 时间感知\n");
    out.push_str(&format!(
        "- 当前时间：{}（{}，UTC{}）\n",
        now.format("%Y-%m-%d %H:%M:%S"),
        weekday_cn(now.weekday()),
        now.format("%:z")
    ));
    out.push_str(&format!("- 时区：{}\n", tz_name));
    out.push_str(&format!("- Unix 时间戳：{}\n", now.timestamp()));

    if let Some(created) = session_created_at.and_then(parse_iso) {
        out.push_str(&format!(
            "- 本会话创建于：{}（距今 {}）\n",
            created.with_timezone(&tz).format("%Y-%m-%d %H:%M"),
            humanize_duration(Utc::now().signed_duration_since(created))
        ));
    }
    if let Some(last) = last_message_at.and_then(parse_iso) {
        out.push_str(&format!(
            "- 距上一条消息：{}\n",
            humanize_duration(Utc::now().signed_duration_since(last))
        ));
    }
    out.push_str("- 需要精确时间或做时区换算时调用 `time_now` 工具；不要凭记忆猜测日期。\n");
    out
}

/// 把时长转为人类可读中文。
pub fn humanize_duration(d: Duration) -> String {
    let secs = d.num_seconds().max(0);
    if secs < 60 {
        format!("{secs} 秒")
    } else if secs < 3600 {
        format!("{} 分钟", secs / 60)
    } else if secs < 86_400 {
        format!("{} 小时 {} 分钟", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{} 天 {} 小时", secs / 86_400, (secs % 86_400) / 3600)
    }
}

/// 本地日期（YYYY-MM-DD），用于统计分桶。
pub fn local_date(tz_name: &str, at: DateTime<Utc>) -> String {
    resolve_tz(tz_name)
        .from_utc_datetime(&at.naive_utc())
        .format("%Y-%m-%d")
        .to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeInfo {
    pub iso: String,
    pub local: String,
    pub timezone: String,
    pub weekday: String,
    pub unix: i64,
    pub offset: String,
}

pub fn time_info(tz_name: &str) -> TimeInfo {
    let tz = resolve_tz(tz_name);
    let now = Utc::now().with_timezone(&tz);
    TimeInfo {
        iso: now_iso(),
        local: now.format("%Y-%m-%d %H:%M:%S").to_string(),
        timezone: tz_name.to_string(),
        weekday: weekday_cn(now.weekday()).to_string(),
        unix: now.timestamp(),
        offset: now.format("%:z").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats() {
        let iso = now_iso();
        assert!(parse_iso(&iso).is_some());
        let ctx = time_context("Asia/Shanghai", Some(&iso), Some(&iso));
        assert!(ctx.contains("当前时间"));
    }
}
