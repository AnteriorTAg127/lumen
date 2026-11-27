//! 轻量 token 估算。
//!
//! 真实用量以供应商返回为准；这里用于上下文预算、自动折叠判断与消息列表展示。
//! 经验系数：CJK / emoji 约 1 字 1 token，拉丁文本约 3.6 字符 1 token。

/// 估算文本 token 数。
pub fn estimate_tokens(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let mut cjk = 0u32;
    let mut other = 0u32;
    for ch in text.chars() {
        let cp = ch as u32;
        let is_cjk = (0x2E80..=0x9FFF).contains(&cp)
            || (0xAC00..=0xD7AF).contains(&cp)
            || (0xF900..=0xFAFF).contains(&cp)
            || (0xFF00..=0xFFEF).contains(&cp)
            || (0x1F300..=0x1FAFF).contains(&cp)
            || (0x20000..=0x2FA1F).contains(&cp);
        if is_cjk {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    // 拉丁字符按 3.6 字符/token，向上取整；再补少量结构开销。
    let latin = (other as f64 / 3.6).ceil() as u32;
    1 + cjk + latin
}

/// 估算 JSON 值序列化后的 token。
pub fn estimate_json(value: &serde_json::Value) -> u32 {
    estimate_tokens(&value.to_string())
}

/// 粗略截断到指定 token 预算（按字符比例近似），尽量保留开头与结尾。
pub fn truncate_middle(text: &str, budget: u32, ellipsis: &str) -> String {
    let est = estimate_tokens(text);
    if est <= budget || budget == 0 {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    // 依据估算比例换算成字符数，留 10% 余量。
    let keep = ((chars.len() as f64) * (budget as f64 / est as f64) * 0.9).max(32.0) as usize;
    if keep >= chars.len() {
        return text.to_string();
    }
    let head = keep * 2 / 3;
    let tail = keep - head;
    let mut out = String::new();
    out.extend(&chars[..head]);
    out.push_str(ellipsis);
    out.extend(&chars[chars.len() - tail..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_is_heavier() {
        assert!(estimate_tokens("你好世界") >= 4);
        assert!(estimate_tokens("hello world") < estimate_tokens("你好世界你好世界"));
    }

    #[test]
    fn empty_is_zero() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("a"), 2);
    }
}
