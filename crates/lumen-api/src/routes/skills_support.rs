//! 技能白名单的共享校验：预设（`presets.rs`）与会话 PATCH（`sessions.rs`）用同一份。
//!
//! 白名单落在会话 `meta.skills`，不是人格字段：技能工具每轮从会话读它做过滤。
//! 两个入口（预设套用、会话 PATCH）必须走同一套名字规则，否则同一条白名单在
//! 两条路径上会出现「预设能存、PATCH 报错」的分裂。

use std::collections::HashSet;

use lumen_core::models::Session;
use lumen_store::{SkillStore, PRESET_SKILLS_MAX};
use serde_json::json;

use crate::error::{ApiError, ApiResult};

/// 技能白名单：逐项 trim、丢空、去重（保序），最多 32 项；名字规则与
/// `lumen_store::SkillStore` 完全一致（`^[a-z0-9][a-z0-9_-]{0,63}$`）。
///
/// 白名单里允许出现**当前不存在**的技能名：它只影响过滤，不影响落库
/// （技能是磁盘上的目录，可能稍后才建出来）。
pub(crate) fn validated_skills(skills: Vec<String>) -> ApiResult<Vec<String>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for skill in skills {
        let skill = skill.trim().to_string();
        if skill.is_empty() || !seen.insert(skill.clone()) {
            continue;
        }
        if !SkillStore::is_valid_name(&skill) {
            return Err(ApiError::bad_request(format!(
                "技能名不合法：{skill}（只允许小写字母、数字、连字符、下划线，最长 64）"
            )));
        }
        out.push(skill);
    }
    if out.len() > PRESET_SKILLS_MAX {
        return Err(ApiError::bad_request(format!(
            "skills 最多 {PRESET_SKILLS_MAX} 项（当前 {} 项）",
            out.len()
        )));
    }
    Ok(out)
}

/// 把已校验的白名单写进 `session.meta.skills`：非空写入，**空数组移除键**。
///
/// 键缺失 = 不限制，所以「不勾任何技能」必须真的把键删掉，而不是写 `[]`：
/// 下游 `lumen-agent` 读到的空数组与键缺失虽然都是「不限」，但前端回读时
/// 只有键不存在才能表达「回退到不限」。
///
/// 新建会话的 `meta` 是 `null`（`Session::new`），先归一成对象——与
/// `presets::apply_preset_to_session` 的处理一致；其它非对象类型属于数据损坏，
/// 返回 500（文案沿用 routing 分支的「会话 meta 不是对象」）。
pub(crate) fn write_session_skills(session: &mut Session, skills: &[String]) -> ApiResult<()> {
    if session.meta.is_null() {
        session.meta = json!({});
    }
    let meta = session
        .meta
        .as_object_mut()
        .ok_or_else(|| ApiError::internal("会话 meta 不是对象"))?;
    if skills.is_empty() {
        meta.remove("skills");
    } else {
        meta.insert("skills".to_string(), json!(skills));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validated_skills_dedupes_keeps_order_and_rejects_bad_names() {
        let ok = validated_skills(vec![
            "beta-two".into(),
            " alpha-one ".into(),
            "beta-two".into(),
            "".into(),
        ])
        .expect("合法白名单");
        assert_eq!(ok, vec!["beta-two", "alpha-one"]);

        let err = validated_skills(vec!["one".into(), "Bad-Name".into()]).expect_err("非法技能名");
        assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(err.code(), "bad_request");
        assert!(
            err.message().contains("技能名不合法：Bad-Name"),
            "{}",
            err.message()
        );
    }

    #[test]
    fn validated_skills_caps_at_32() {
        let names: Vec<String> = (0..33).map(|index| format!("skill-{index}")).collect();
        let err = validated_skills(names).expect_err("超过上限");
        assert!(err.message().contains("最多 32 项"), "{}", err.message());
    }

    #[test]
    fn write_session_skills_writes_then_removes_the_key() {
        let mut session = Session::new("白名单会话");
        // 新建会话 meta 是 null：先归一成对象再写，不能 500。
        write_session_skills(&mut session, &["alpha-one".to_string()]).expect("写入白名单");
        assert_eq!(session.meta["skills"], json!(["alpha-one"]));

        write_session_skills(&mut session, &[]).expect("清空白名单");
        assert!(
            session.meta.get("skills").is_none(),
            "空数组必须移除键：{}",
            session.meta
        );

        // 其它非对象类型是数据损坏，照 routing 的错误语义 500。
        let mut broken = Session::new("坏 meta");
        broken.meta = json!(["not-an-object"]);
        let err =
            write_session_skills(&mut broken, &["alpha-one".to_string()]).expect_err("坏 meta");
        assert_eq!(err.status(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        assert!(
            err.message().contains("会话 meta 不是对象"),
            "{}",
            err.message()
        );
    }
}
