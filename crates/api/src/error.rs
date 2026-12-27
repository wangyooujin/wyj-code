//! 供应商错误的脱敏、可判定表示。

use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderErrorKind {
    Authentication,
    PermissionDenied,
    RateLimited,
    Overloaded,
    ContextLengthExceeded,
    UnsupportedParameter,
    InvalidRequest,
    InvalidToolSchema,
    StreamTruncated,
    Timeout,
    Network,
    SafetyBlocked,
    /// 首次启动 + `~/.wyj-code` 缺失 + 用户尚未填入 API Key 的特殊状态。
    /// 只有 `MissingKeyProvider` 占位实现会返回这个 kind;TUI 通过它拦截
    /// 引导用户填写 Profile,而非抛普通 Authentication 错误。
    MissingApiKey,
    Unknown,
}

#[derive(Debug, Clone, Error)]
#[error("{}", self.format_display())]
pub struct ProviderError {
    pub kind: ProviderErrorKind,
    pub provider_status: Option<u16>,
    pub retry_after: Option<Duration>,
    pub retryable: bool,
    pub parameter: Option<String>,
    pub request_id: Option<String>,
    /// 只允许保存有界、已脱敏的信息；不得放入认证 header 或完整响应正文。
    pub redacted_message: String,
}

impl ProviderError {
    fn format_display(&self) -> String {
        let mut meta = Vec::new();
        if let Some(status) = self.provider_status {
            meta.push(format!("HTTP {status}"));
        }
        if let Some(param) = self.parameter.as_deref().filter(|s| !s.is_empty()) {
            meta.push(format!("param={param}"));
        }
        if let Some(request_id) = self.request_id.as_deref().filter(|s| !s.is_empty()) {
            meta.push(format!("request_id={request_id}"));
        }
        if meta.is_empty() {
            format!("{:?}: {}", self.kind, self.redacted_message)
        } else {
            format!(
                "{:?} ({}): {}",
                self.kind,
                meta.join(", "),
                self.redacted_message
            )
        }
    }

    pub fn new(kind: ProviderErrorKind, message: impl Into<String>) -> Self {
        let mut message = message.into();
        const MAX_MESSAGE_CHARS: usize = 2_000;
        if message.chars().count() > MAX_MESSAGE_CHARS {
            message = message.chars().take(MAX_MESSAGE_CHARS).collect();
            message.push_str("...[truncated]");
        }
        Self {
            kind,
            provider_status: None,
            retry_after: None,
            retryable: matches!(
                kind,
                ProviderErrorKind::RateLimited
                    | ProviderErrorKind::Overloaded
                    | ProviderErrorKind::StreamTruncated
                    | ProviderErrorKind::Timeout
                    | ProviderErrorKind::Network
            ),
            parameter: None,
            request_id: None,
            redacted_message: message,
        }
    }

    pub fn from_http(
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
        body: &str,
    ) -> Self {
        let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
        let message = parsed
            .as_ref()
            .and_then(|value| {
                value
                    .pointer("/error/message")
                    .or_else(|| value.get("message"))
                    .or_else(|| value.get("error").filter(|value| value.is_string()))
            })
            .and_then(|value| value.as_str())
            .unwrap_or("provider returned an error");
        let parameter = parsed
            .as_ref()
            .and_then(|value| value.pointer("/error/param").or_else(|| value.get("param")))
            .and_then(|value| value.as_str())
            .map(str::to_string);
        // C-H3: 先看结构化字段。`error.code` / `error.type` 是端点给出的机器
        // 可读结论，比正文关键词可靠一个量级；此前只读 message 猜，导致每换
        // 一家网关就要补一次词表（Strata 一例见 d1cf00e）。
        let error_code = parsed
            .as_ref()
            .and_then(|value| value.pointer("/error/code").or_else(|| value.get("code")))
            .and_then(|value| value.as_str())
            .map(|value| value.to_ascii_lowercase());
        let error_type = parsed
            .as_ref()
            .and_then(|value| value.pointer("/error/type").or_else(|| value.get("type")))
            .and_then(|value| value.as_str())
            .map(|value| value.to_ascii_lowercase());
        let structured_overflow = matches!(
            error_code.as_deref(),
            Some(
                "context_length_exceeded"
                    | "max_tokens_exceeded"
                    | "request_too_large"
                    | "string_above_max_length"
                    | "prompt_too_long"
                    | "input_too_long"
            )
        ) || matches!(
            error_type.as_deref(),
            Some("context_length_exceeded" | "request_too_large" | "prompt_too_long")
        );
        let lower = message.to_ascii_lowercase();
        let kind = match status.as_u16() {
            401 => ProviderErrorKind::Authentication,
            403 => ProviderErrorKind::PermissionDenied,
            408 => ProviderErrorKind::Timeout,
            413 => ProviderErrorKind::ContextLengthExceeded,
            429 => ProviderErrorKind::RateLimited,
            529 => ProviderErrorKind::Overloaded,
            500..=599 => ProviderErrorKind::Overloaded,
            _ if structured_overflow => ProviderErrorKind::ContextLengthExceeded,
            // 各家 400 正文差异很大，只 match 前几句会漏掉：
            // - Anthropic 官方 "prompt is too long: N tokens > M maximum"
            // - Strata "request exceeds the context window: the prompt (N tokens)
            //   leaves X of the Y-token context, fewer than the Z an answer needs"
            // 这两句都不含旧表的 "context length" / "maximum context" /
            // "too many tokens"，会掉进 `is_client_error` 被误判成普通
            // InvalidRequest，于是 agent 层既不强制压缩也不提示，只能把 400
            // 抛给用户。
            _ if lower.contains("context length")
                || lower.contains("maximum context")
                || lower.contains("too many tokens")
                || lower.contains("prompt is too long")
                || lower.contains("context_length_exceeded")
                || lower.contains("input is too long")
                || lower.contains("reduce the length")
                || lower.contains("exceeds the context window")
                || lower.contains("exceeds the context")
                || lower.contains("shorten the conversation")
                // 国产网关常见中文文案：要求「上下文」与超限类词共现，避免
                // 把普通提到上下文的 400 误判为超限。
                || lower.contains("上下文长度超")
                || lower.contains("上下文超限")
                || lower.contains("请求内容过长")
                || (lower.contains("上下文") && lower.contains("过长")) =>
            {
                ProviderErrorKind::ContextLengthExceeded
            }
            _ if lower.contains("unsupported") && lower.contains("parameter") => {
                ProviderErrorKind::UnsupportedParameter
            }
            _ if status.is_client_error()
                && (lower.contains("extra inputs are not permitted")
                    || lower.contains("unknown field")
                    || lower.contains("unrecognized request argument")
                    || lower.contains("unexpected field")
                    || lower.contains("invalid parameter")
                    || lower.contains("not supported"))
                && (lower.contains("output_config")
                    || lower.contains("reasoning_effort")
                    || lower.contains("thinking")
                    || lower.contains("effort")) =>
            {
                ProviderErrorKind::UnsupportedParameter
            }
            _ if lower.contains("tool") && lower.contains("schema") => {
                ProviderErrorKind::InvalidToolSchema
            }
            _ if status.is_client_error() => ProviderErrorKind::InvalidRequest,
            _ => ProviderErrorKind::Unknown,
        };
        let parameter = parameter.or_else(|| {
            if kind == ProviderErrorKind::UnsupportedParameter {
                for candidate in [
                    "output_config",
                    "reasoning_effort",
                    "thinking_budget",
                    "thinking",
                    "effort",
                ] {
                    if lower.contains(candidate) {
                        return Some(candidate.to_string());
                    }
                }
            }
            None
        });
        let request_id = ["x-request-id", "request-id", "cf-ray"]
            .iter()
            .find_map(|name| headers.get(*name))
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let mut error = Self::new(kind, redact_message(message));
        error.provider_status = Some(status.as_u16());
        error.retry_after = crate::retry::parse_retry_after(headers);
        error.parameter = parameter;
        error.request_id = request_id;
        error
    }

    /// C-H2: 从报错正文里解析端点**明示**的上下文上限（token 数）。
    ///
    /// 此前 agent 层只能把「被拒请求的总量」当窗口上界记下来——被拒只证明
    /// 真实窗口小于那个值，记原值会系统性偏大、要连撞几次 400 才收敛。
    /// 端点其实常把上限写在正文里：
    /// - Anthropic: `prompt is too long: 250000 tokens > 200000 maximum`
    /// - Strata: `leaves 763 of the 73088-token context`
    /// - OpenAI: `This model's maximum context length is 8192 tokens`
    pub fn context_limit_hint(&self) -> Option<u32> {
        parse_context_limit(&self.redacted_message)
    }

    pub fn from_transport(error: &reqwest::Error) -> Self {
        let kind = if error.is_timeout() {
            ProviderErrorKind::Timeout
        } else {
            ProviderErrorKind::Network
        };
        Self::new(kind, redact_message(&error.to_string()))
    }
}

/// 从一段文本里按已知文案形态提取数字（`parse_context_limit` 的小工具）。
fn number_after(text: &str, marker: &str) -> Option<u32> {
    let start = text.find(marker)? + marker.len();
    let digits: String = text[start..]
        .chars()
        .skip_while(|c| !(c.is_ascii_digit()))
        .take_while(|c| c.is_ascii_digit() || *c == ',')
        .collect();
    digits.replace(',', "").parse().ok()
}

fn number_before(text: &str, marker: &str) -> Option<u32> {
    let end = text.find(marker)?;
    let digits: String = text[..end]
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit() || *c == ',')
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    digits.replace(',', "").parse().ok()
}

/// 见 [`ProviderError::context_limit_hint`]。解析不到返回 None，调用方
/// 应回退到「被拒总量打折」的估计，不要把 None 当 0。
pub fn parse_context_limit(message: &str) -> Option<u32> {
    let lower = message.to_ascii_lowercase();
    // Anthropic: "N tokens > M maximum" → M
    if lower.contains("tokens >") {
        if let Some(limit) = number_after(&lower, "tokens >") {
            return Some(limit);
        }
    }
    // Strata: "the Y-token context" → Y
    if let Some(limit) = number_before(&lower, "-token context") {
        return Some(limit);
    }
    // OpenAI: "maximum context length is N tokens" → N
    if let Some(limit) = number_after(&lower, "maximum context length is") {
        return Some(limit);
    }
    // 通用: "context window of N" / "context limit of N"
    if let Some(limit) = number_after(&lower, "context window of") {
        return Some(limit);
    }
    number_after(&lower, "context limit of")
}

fn redact_message(message: &str) -> String {
    let mut words = Vec::new();
    let mut redact_next = false;
    for word in message.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        if redact_next {
            words.push("[redacted]".to_string());
            redact_next = false;
        } else if lower == "bearer" || lower.ends_with("api_key=") || lower.ends_with("api-key:") {
            words.push(word.to_string());
            redact_next = true;
        } else if word.starts_with("sk-") && word.len() > 12 {
            words.push("[redacted-key]".to_string());
        } else {
            words.push(word.to_string());
        }
    }
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_error_is_classified_bounded_and_redacted() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-request-id", "req-1".parse().unwrap());
        let error = ProviderError::from_http(
            reqwest::StatusCode::BAD_REQUEST,
            &headers,
            r#"{"error":{"message":"unsupported parameter reasoning; Bearer sk-secret-value","param":"reasoning"}}"#,
        );
        assert_eq!(error.kind, ProviderErrorKind::UnsupportedParameter);
        assert_eq!(error.parameter.as_deref(), Some("reasoning"));
        assert_eq!(error.request_id.as_deref(), Some("req-1"));
        assert!(!error.redacted_message.contains("sk-secret-value"));
    }

    /// 回归：Anthropic 官方的超限文案 `prompt is too long: N tokens > M maximum`
    /// 一句都不含 "context length" / "maximum context" / "too many tokens"，
    /// 旧匹配表会把它归成普通 `InvalidRequest` —— 于是 agent 层既不触发
    /// 强制压缩也不提示，直接把 400 抛给用户。
    #[test]
    fn anthropic_prompt_too_long_is_classified_as_context_overflow() {
        let headers = reqwest::header::HeaderMap::new();
        let body = r#"{"error":{"type":"invalid_request_error","message":"prompt is too long: 250000 tokens > 200000 maximum"}}"#;
        let error = ProviderError::from_http(reqwest::StatusCode::BAD_REQUEST, &headers, body);
        assert_eq!(error.kind, ProviderErrorKind::ContextLengthExceeded);
    }

    #[test]
    fn openai_maximum_context_length_is_classified_as_context_overflow() {
        let headers = reqwest::header::HeaderMap::new();
        let body = r#"{"error":{"message":"This model's maximum context length is 8192 tokens. However, your messages resulted in 9000 tokens."}}"#;
        let error = ProviderError::from_http(reqwest::StatusCode::BAD_REQUEST, &headers, body);
        assert_eq!(error.kind, ProviderErrorKind::ContextLengthExceeded);
    }

    /// 回归：Strata 的超限文案说的是 "exceeds the context window" / "Shorten
    /// the conversation"，不含旧表任一关键词。漏匹配时 UI 会直接抛
    /// `InvalidRequest:`，强制压缩路径永远进不去。
    #[test]
    fn strata_exceeds_context_window_is_classified_as_context_overflow() {
        let headers = reqwest::header::HeaderMap::new();
        let body = r#"{"error":{"message":"request exceeds the context window: the prompt (72317 tokens) leaves 763 of the 73088-token context, fewer than the 1024 an answer needs; Strata never truncates requests. Shorten the conversation, or send max_tokens 763 or less"}}"#;
        let error = ProviderError::from_http(reqwest::StatusCode::BAD_REQUEST, &headers, body);
        assert_eq!(error.kind, ProviderErrorKind::ContextLengthExceeded);
    }

    /// C-H3: code 字段与 message 措辞无关时也必须命中——网关把结论放在
    /// `error.code`、message 写成别的说法时，旧实现只看 message 会漏判。
    #[test]
    fn structured_code_is_classified_even_with_unrelated_message() {
        let headers = reqwest::header::HeaderMap::new();
        let body = r#"{"error":{"code":"context_length_exceeded","message":"bad request"}}"#;
        let error = ProviderError::from_http(reqwest::StatusCode::BAD_REQUEST, &headers, body);
        assert_eq!(error.kind, ProviderErrorKind::ContextLengthExceeded);
    }

    #[test]
    fn http_413_is_classified_as_context_overflow() {
        let headers = reqwest::header::HeaderMap::new();
        let error = ProviderError::from_http(
            reqwest::StatusCode::PAYLOAD_TOO_LARGE,
            &headers,
            r#"{"error":{"message":"payload too large"}}"#,
        );
        assert_eq!(error.kind, ProviderErrorKind::ContextLengthExceeded);
    }

    #[test]
    fn chinese_overflow_message_is_classified_as_context_overflow() {
        let headers = reqwest::header::HeaderMap::new();
        let body = r#"{"error":{"message":"请求失败：上下文长度超出模型上限"}}"#;
        let error = ProviderError::from_http(reqwest::StatusCode::BAD_REQUEST, &headers, body);
        assert_eq!(error.kind, ProviderErrorKind::ContextLengthExceeded);
    }

    /// C-H2: 三家明示上限文案都要能解析出确切数字。
    #[test]
    fn context_limit_is_parsed_from_provider_messages() {
        assert_eq!(
            parse_context_limit("prompt is too long: 250000 tokens > 200000 maximum"),
            Some(200_000)
        );
        assert_eq!(
            parse_context_limit("the prompt (72317 tokens) leaves 763 of the 73088-token context"),
            Some(73_088)
        );
        assert_eq!(
            parse_context_limit("This model's maximum context length is 8192 tokens."),
            Some(8_192)
        );
        assert_eq!(parse_context_limit("some unrelated error"), None);
    }

    /// 放宽匹配表不能误伤：普通 400 仍是 InvalidRequest。
    #[test]
    fn ordinary_bad_request_stays_invalid_request() {
        let headers = reqwest::header::HeaderMap::new();
        let error = ProviderError::from_http(
            reqwest::StatusCode::BAD_REQUEST,
            &headers,
            r#"{"error":{"message":"messages must alternate user and assistant"}}"#,
        );
        assert_eq!(error.kind, ProviderErrorKind::InvalidRequest);
    }

    #[test]
    fn proxy_rejected_output_config_or_effort_is_classified_as_unsupported_parameter() {
        let headers = reqwest::header::HeaderMap::new();
        let anthropic_err = ProviderError::from_http(
            reqwest::StatusCode::BAD_REQUEST,
            &headers,
            r#"{"error":{"type":"invalid_request_error","message":"output_config: Extra inputs are not permitted"}}"#,
        );
        assert_eq!(anthropic_err.kind, ProviderErrorKind::UnsupportedParameter);
        assert_eq!(anthropic_err.parameter.as_deref(), Some("output_config"));

        let openai_err = ProviderError::from_http(
            reqwest::StatusCode::BAD_REQUEST,
            &headers,
            r#"{"error":{"message":"Unrecognized request argument supplied: reasoning_effort"}}"#,
        );
        assert_eq!(openai_err.kind, ProviderErrorKind::UnsupportedParameter);
        assert_eq!(openai_err.parameter.as_deref(), Some("reasoning_effort"));
    }

    #[test]
    fn display_includes_http_status_param_and_request_id() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-request-id", "req-42".parse().unwrap());
        let error = ProviderError::from_http(
            reqwest::StatusCode::BAD_REQUEST,
            &headers,
            r#"{"error":{"message":"image exceeds 5 MB","param":"messages.0.content"}}"#,
        );
        let rendered = error.to_string();
        assert!(rendered.contains("HTTP 400"), "{rendered}");
        assert!(rendered.contains("param=messages.0.content"), "{rendered}");
        assert!(rendered.contains("request_id=req-42"), "{rendered}");
        assert!(rendered.contains("image exceeds 5 MB"), "{rendered}");
    }
}
