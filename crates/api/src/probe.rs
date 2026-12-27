//! 轻量思考档位与开关探测器。
//!
//! 在用户选择模型后由后台 task 触发（方案 A）：用极小请求（`max_tokens: 1`）
//! 并发试探候选 `effort` 档位与 `thinking.type = "disabled"`，将结果写入
//! `CapabilityCache`（7 天 TTL）。

use std::time::Duration;

use anyhow::{anyhow, Result};
use futures::future::join_all;
use serde_json::{json, Value};
use wyj_config::Provider;

use crate::thinking::ReasoningEffort;

/// 探测候选档位阶梯（从弱到强）。
pub const PROBE_CANDIDATE_LEVELS: &[ReasoningEffort] = &[
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::XHigh,
    ReasoningEffort::Max,
];

/// 单次思考能力探测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThinkingProbeResult {
    pub effort_levels: Vec<ReasoningEffort>,
    pub can_disable_thinking: bool,
}

/// 构造 Anthropic `/v1/messages` 探测请求 URL。
fn anthropic_messages_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    }
}

/// 构造 OpenAI `/chat/completions` 探测请求 URL。
fn openai_chat_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    format!("{base}/chat/completions")
}

/// 发送一次极小探测请求，返回 `Ok(true)` = 端点接受（2xx），`Ok(false)` = 参数被拒（400/422）。
/// 鉴权/网络/404 等非参数错误返回 `Err`，避免把网络故障误判为「不支持」。
async fn send_probe(
    client: &reqwest::Client,
    provider: &Provider,
    url: &str,
    api_key: &str,
    body: Value,
) -> Result<bool> {
    let req = match provider {
        Provider::Anthropic => client
            .post(url)
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&body),
        Provider::OpenAI => client
            .post(url)
            .header("Authorization", format!("Bearer {api_key}"))
            .json(&body),
    };
    let resp = req.timeout(Duration::from_secs(10)).send().await?;
    let status = resp.status();
    if status.is_success() {
        Ok(true)
    } else if status == reqwest::StatusCode::BAD_REQUEST
        || status == reqwest::StatusCode::UNPROCESSABLE_ENTITY
    {
        Ok(false)
    } else {
        Err(anyhow!("probe HTTP {}", status.as_u16()))
    }
}

fn build_probe_body(
    provider: &Provider,
    model: &str,
    effort: Option<ReasoningEffort>,
    disable_thinking: bool,
) -> Value {
    match provider {
        Provider::Anthropic => {
            let mut body = json!({
                "model": model,
                "max_tokens": 1,
                "messages": [{ "role": "user", "content": "hi" }],
            });
            if let Some(level) = effort {
                body["output_config"] = json!({ "effort": level.as_str() });
            }
            if disable_thinking {
                body["thinking"] = json!({ "type": "disabled" });
            }
            body
        }
        Provider::OpenAI => {
            let mut body = json!({
                "model": model,
                "max_tokens": 1,
                "messages": [{ "role": "user", "content": "hi" }],
            });
            if let Some(level) = effort {
                body["reasoning_effort"] = json!(level.as_str());
            }
            if disable_thinking {
                body["thinking"] = json!({ "type": "disabled" });
            }
            body
        }
    }
}

/// 并发探测指定端点与模型支持的思考档位以及是否允许关闭思考。
pub async fn probe_thinking_capabilities(
    provider: &Provider,
    base_url: &str,
    api_key: &str,
    model: &str,
) -> Result<ThinkingProbeResult> {
    let base_url = base_url.trim_end_matches('/');
    if base_url.is_empty() {
        return Err(anyhow!("base_url 为空，跳过探测"));
    }
    let url = match provider {
        Provider::Anthropic => anthropic_messages_url(base_url),
        Provider::OpenAI => openai_chat_url(base_url),
    };
    let client = crate::stream_guard::build_client()?;

    // 先做一次基线无参数探测，确保端点可达、key 有效、model 名正确。
    let baseline = send_probe(
        &client,
        provider,
        &url,
        api_key,
        build_probe_body(provider, model, None, false),
    )
    .await?;
    if !baseline {
        return Err(anyhow!("基线探测被拒绝，跳过思考档位探测"));
    }

    let level_futs = PROBE_CANDIDATE_LEVELS.iter().map(|&level| {
        let client = &client;
        let url = &url;
        async move {
            let supported = send_probe(
                client,
                provider,
                url,
                api_key,
                build_probe_body(provider, model, Some(level), false),
            )
            .await
            .unwrap_or(false);
            (level, supported)
        }
    });
    let disable_fut = send_probe(
        &client,
        provider,
        &url,
        api_key,
        build_probe_body(provider, model, None, true),
    );

    let (level_results, disable_result) = futures::future::join(join_all(level_futs), disable_fut).await;
    let effort_levels = level_results
        .into_iter()
        .filter_map(|(level, ok)| ok.then_some(level))
        .collect();
    let can_disable_thinking = disable_result.unwrap_or(true);

    Ok(ThinkingProbeResult {
        effort_levels,
        can_disable_thinking,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_url_avoids_double_v1() {
        assert_eq!(
            anthropic_messages_url("https://api.minimaxi.com/anthropic"),
            "https://api.minimaxi.com/anthropic/v1/messages"
        );
        assert_eq!(
            anthropic_messages_url("https://api.anthropic.com/v1"),
            "https://api.anthropic.com/v1/messages"
        );
    }

    #[test]
    fn build_probe_body_sets_expected_fields() {
        let a_effort = build_probe_body(&Provider::Anthropic, "DeepSeek-v4.1-flash", Some(ReasoningEffort::High), false);
        assert_eq!(a_effort["output_config"]["effort"], "high");
        assert!(a_effort.get("thinking").is_none());

        let a_off = build_probe_body(&Provider::Anthropic, "DeepSeek-v4.1-flash", None, true);
        assert_eq!(a_off["thinking"]["type"], "disabled");

        let o_effort = build_probe_body(&Provider::OpenAI, "DeepSeek-v4.1-flash", Some(ReasoningEffort::Max), false);
        assert_eq!(o_effort["reasoning_effort"], "max");
    }
}
