//! 模型模态与能力绑定：默认值、关键词猜测、JSON 兼容旧数据。

use lumen_core::models::cost::ModelRef;
use lumen_core::models::{AppSettings, CapabilitySettings, ModelModality, ModelSpec};

#[test]
fn modality_defaults_to_chat() {
    let spec = ModelSpec::new("gpt-5.2", "GPT-5.2");
    assert_eq!(spec.modality, ModelModality::Chat);
    assert_eq!(ModelSpec::default().modality, ModelModality::Chat);
}

#[test]
fn legacy_model_spec_without_modality_deserializes() {
    // 0.9.0 及更早写进库里的 spec 没有 modality 字段。
    let json = r#"{"id":"claude-sonnet-4.5","displayName":"Claude","contextWindow":200000,"maxOutput":8192}"#;
    let spec: ModelSpec = serde_json::from_str(json).expect("旧数据仍可反序列化");
    assert_eq!(spec.modality, ModelModality::Chat);
    assert!(spec.supports_tools);
}

#[test]
fn modality_is_snake_case_on_the_wire() {
    let json = serde_json::to_string(&ModelModality::Decision).expect("序列化");
    assert_eq!(json, "\"decision\"");
    assert_eq!(ModelModality::parse("RERANK"), ModelModality::Rerank);
    assert_eq!(ModelModality::parse("unknown-here"), ModelModality::Chat);
}

#[test]
fn guess_classifies_common_model_ids() {
    let cases = [
        ("text-embedding-3-small", ModelModality::Embedding),
        ("bge-m3", ModelModality::Embedding),
        ("suno-v4", ModelModality::Music),
        ("ace-step-v1", ModelModality::Music),
        ("veo-3.1", ModelModality::Video),
        ("sora-2", ModelModality::Video),
        ("kling-v2", ModelModality::Video),
        ("dall-e-3", ModelModality::Image),
        ("flux-1.1-pro", ModelModality::Image),
        ("gpt-image-1", ModelModality::Image),
        ("tts-1-hd", ModelModality::Audio),
        ("whisper-large-v3", ModelModality::Audio),
        ("bge-reranker-v2", ModelModality::Rerank),
        ("typesafe/jev-1.13", ModelModality::Decision),
        ("deepseek-v4.1-flash-1017", ModelModality::Chat),
    ];
    for (id, expected) in cases {
        assert_eq!(ModelModality::guess(id), expected, "模型 {id} 猜错了");
    }
    assert!(ModelModality::Chat.is_chat());
    assert!(!ModelModality::Video.is_chat());
}

#[test]
fn capability_settings_round_trip_and_slots() {
    let mut capabilities = CapabilitySettings::default();
    *capabilities
        .slot_mut(ModelModality::Decision)
        .expect("决策槽") = Some(ModelRef {
        provider_id: "prov_jev".into(),
        model_id: "typesafe/jev-1.13".into(),
    });
    assert_eq!(
        capabilities
            .slot(ModelModality::Decision)
            .map(|item| item.model_id.as_str()),
        Some("typesafe/jev-1.13")
    );
    assert!(capabilities.slot(ModelModality::Music).is_none());
    assert!(
        capabilities.slot(ModelModality::Chat).is_none(),
        "对话不占能力槽"
    );

    let settings = AppSettings {
        capabilities: capabilities.clone(),
        ..Default::default()
    };
    let json = serde_json::to_string(&settings).expect("序列化");
    let back: AppSettings = serde_json::from_str(&json).expect("反序列化");
    assert_eq!(back.capabilities, capabilities);

    // 老配置没有 capabilities 字段时按空绑定处理。
    let mut value: serde_json::Value = serde_json::from_str(&json).expect("转为 JSON 值");
    value.as_object_mut().expect("对象").remove("capabilities");
    let legacy: AppSettings = serde_json::from_value(value).expect("旧设置");
    assert_eq!(legacy.capabilities, CapabilitySettings::default());
}

#[test]
fn guess_places_minimax_h3_family() {
    use lumen_core::models::ModelModality;
    for id in [
        "MiniMax-H3",
        "MiniMax-H3-Lite",
        "MiniMax-H3-Max",
        "MiniMax-H3-Max-Turbo",
        "MiniMax-H3-MG",
        "MiniMax-H3-NC",
        "MiniMax-H3-Highspeed",
    ] {
        assert_eq!(ModelModality::guess(id), ModelModality::Video, "{id}");
    }
    assert_eq!(
        ModelModality::guess("MiniMax-H3-Image"),
        ModelModality::Image
    );
    assert_eq!(
        ModelModality::guess("MiniMax-H3-Image-Highspeed"),
        ModelModality::Image
    );
    assert_eq!(ModelModality::guess("speech-2.8-hd"), ModelModality::Audio);
    assert_eq!(ModelModality::guess("music-3.0"), ModelModality::Music);
    assert_eq!(
        ModelModality::guess("MiniMax-M3.1-Flash"),
        ModelModality::Chat
    );
}
