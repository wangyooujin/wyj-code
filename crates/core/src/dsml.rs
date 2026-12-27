//! DeepSeek DSML（DeepSeek Markup Language）泄漏工具调用解析与流式缓冲。
//!
//! 某些 DeepSeek 系模型或兼容代理（如 vLLM/SGLang、本地转发代理）在工具调用
//! 标记略有漂移时（例如 `<｜DSML｜ calls>` 多了一个空格，或使用 `calls` 而非
//! `function_calls`），上游 parser 无法拦截，会把原生工具调用标记原样吐进
//! `delta.content` / `text_delta`。
//!
//! 本模块提供两件最小且安全的能力：
//! 1. [`DsmlStreamFilter`]：流式阶段只在检测到可能的 `<｜DSML` / `<|DSML`
//!    前缀时才暂存后续文本，非 DSML 输出零延迟透传。
//! 2. [`parse_dsml_text`]：回合结束且模型未返回结构化 `tool_calls` 时，从文本中
//!    提取完整的 DSML 工具调用，交回 `ToolArgumentPipeline` 做严格 schema 校验
//!    与权限检查。markdown 代码块（```` ``` ````）内的引用示例不会被解析执行。

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DsmlCall {
    pub name: String,
    pub arguments_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DsmlTextSegment {
    Text(String),
    Call(DsmlCall),
}

// 兼容全角竖线 `｜` (U+FF5C) 与半角 `|`，以及标签内多余空白。
static WRAPPER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?s)<\s*[｜|]\s*DSML\s*[｜|]\s*(function_calls|tool_calls|calls)\s*>(.*?)<\s*/\s*[｜|]\s*DSML\s*[｜|]\s*(function_calls|tool_calls|calls)\s*>",
    )
    .expect("valid DSML wrapper regex")
});

static INVOKE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)<\s*[｜|]\s*DSML\s*[｜|]\s*invoke\s+([^>]*?)>(.*?)<\s*/\s*[｜|]\s*DSML\s*[｜|]\s*invoke\s*>"#,
    )
    .expect("valid DSML invoke regex")
});

static PARAM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)<\s*[｜|]\s*DSML\s*[｜|]\s*parameter\s+([^>]*?)>(.*?)<\s*/\s*[｜|]\s*DSML\s*[｜|]\s*parameter\s*>"#,
    )
    .expect("valid DSML parameter regex")
});

static ATTR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([A-Za-z_][A-Za-z0-9_-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
        .expect("valid DSML attribute regex")
});

static START_MARKER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"<\s*[｜|]\s*DSML(?:\s*[｜|])?").expect("valid DSML start marker regex")
});

/// 判断文本中是否含有完整的 DSML 起始标记。
pub fn has_dsml_marker(text: &str) -> bool {
    text.contains("DSML") && START_MARKER_RE.is_match(text)
}

/// 从 assistant 文本中提取 DSML 工具调用，保留前后的普通文本。
///
/// 仅当至少提取到一个完整且具名的 `invoke` 时返回 `Some(segments)`；
/// 否则返回 `None`，调用方应按普通文本处理。
pub fn parse_dsml_text(input: &str) -> Option<Vec<DsmlTextSegment>> {
    if !has_dsml_marker(input) {
        return None;
    }

    let code_ranges = fenced_code_ranges(input);
    let mut segments: Vec<DsmlTextSegment> = Vec::new();
    let mut found_call = false;
    let mut cursor = 0usize;

    // 优先匹配外层 calls / function_calls / tool_calls 包裹块
    for cap in WRAPPER_RE.captures_iter(input) {
        let Some(m) = cap.get(0) else {
            continue;
        };
        if is_inside_any(m.start(), &code_ranges) {
            continue;
        }
        let open_tag = cap.get(1).map(|g| g.as_str());
        let close_tag = cap.get(3).map(|g| g.as_str());
        if open_tag != close_tag {
            continue;
        }
        let inner = cap.get(2).map(|g| g.as_str()).unwrap_or("");
        let calls = parse_invokes(inner);
        if calls.is_empty() {
            continue;
        }

        push_text_segment(&mut segments, &input[cursor..m.start()]);
        for call in calls {
            segments.push(DsmlTextSegment::Call(call));
        }
        found_call = true;
        cursor = m.end();
    }

    if found_call {
        push_text_segment(&mut segments, &input[cursor..]);
        return Some(segments);
    }

    // 兜底：没有外层 wrapper，只有裸 <｜DSML｜ invoke ...>...</｜DSML｜ invoke>
    cursor = 0;
    for cap in INVOKE_RE.captures_iter(input) {
        let Some(m) = cap.get(0) else {
            continue;
        };
        if is_inside_any(m.start(), &code_ranges) {
            continue;
        }
        let Some(call) = parse_invoke_match(&cap) else {
            continue;
        };
        push_text_segment(&mut segments, &input[cursor..m.start()]);
        segments.push(DsmlTextSegment::Call(call));
        found_call = true;
        cursor = m.end();
    }

    if found_call {
        push_text_segment(&mut segments, &input[cursor..]);
        Some(segments)
    } else {
        None
    }
}

fn push_text_segment(segments: &mut Vec<DsmlTextSegment>, slice: &str) {
    if !slice.trim().is_empty() {
        segments.push(DsmlTextSegment::Text(slice.trim().to_string()));
    }
}

fn parse_invokes(inner: &str) -> Vec<DsmlCall> {
    INVOKE_RE
        .captures_iter(inner)
        .filter_map(|cap| parse_invoke_match(&cap))
        .collect()
}

fn parse_invoke_match(cap: &regex::Captures<'_>) -> Option<DsmlCall> {
    let attrs = cap.get(1)?.as_str();
    let body = cap.get(2).map(|m| m.as_str()).unwrap_or("");
    let name = find_attr(attrs, "name")?.trim().to_string();
    if name.is_empty() {
        return None;
    }

    let mut params = Map::new();
    for pcap in PARAM_RE.captures_iter(body) {
        let pattrs = pcap.get(1).map(|m| m.as_str()).unwrap_or("");
        let Some(pname) = find_attr(pattrs, "name").map(str::trim) else {
            continue;
        };
        if pname.is_empty() {
            continue;
        }
        let raw_val = pcap.get(2).map(|m| m.as_str()).unwrap_or("");
        let string_attr = find_attr(pattrs, "string").map(str::trim);
        let value = match string_attr {
            Some(s) if s.eq_ignore_ascii_case("true") => Value::String(raw_val.to_string()),
            Some(s) if s.eq_ignore_ascii_case("false") => {
                serde_json::from_str::<Value>(raw_val.trim())
                    .unwrap_or_else(|_| Value::String(raw_val.to_string()))
            }
            _ => {
                let trimmed = raw_val.trim();
                if matches!(
                    trimmed,
                    "true" | "false" | "null"
                ) || trimmed.starts_with('{')
                    || trimmed.starts_with('[')
                    || trimmed
                        .bytes()
                        .next()
                        .is_some_and(|b| b.is_ascii_digit() || b == b'-')
                {
                    serde_json::from_str::<Value>(trimmed)
                        .unwrap_or_else(|_| Value::String(raw_val.to_string()))
                } else {
                    Value::String(raw_val.to_string())
                }
            }
        };
        params.insert(pname.to_string(), value);
    }

    let arguments_json = serde_json::to_string(&Value::Object(params)).ok()?;
    Some(DsmlCall {
        name,
        arguments_json,
    })
}

fn find_attr<'a>(attrs: &'a str, target: &str) -> Option<&'a str> {
    for cap in ATTR_RE.captures_iter(attrs) {
        if cap.get(1).map(|m| m.as_str()) == Some(target) {
            return cap.get(2).or_else(|| cap.get(3)).map(|m| m.as_str());
        }
    }
    None
}

/// 找出 markdown 围栏代码块（```` ``` ````）的字节区间。
fn fenced_code_ranges(input: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut open_start: Option<usize> = None;
    let mut offset = 0usize;
    for line in input.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if let Some(start) = open_start.take() {
                ranges.push((start, offset + line.len()));
            } else {
                open_start = Some(offset);
            }
        }
        offset += line.len();
    }
    if let Some(start) = open_start {
        ranges.push((start, input.len()));
    }
    ranges
}

fn is_inside_any(pos: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.iter().any(|&(start, end)| pos >= start && pos < end)
}

/// 流式 DSML 暂存过滤器。
///
/// 在未见到 `<｜DSML` / `<|DSML` 候选前缀时，所有文本零延迟透传。
/// 一旦检测到完整起始标记，则暂存后续文本，直到回合结束决定是静默转化为
/// `ToolUse` 还是原样 flush。
#[derive(Debug, Default)]
pub struct DsmlStreamFilter {
    pending: String,
    holding: bool,
}

impl DsmlStreamFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, delta: &str) -> String {
        self.pending.push_str(delta);
        if self.holding {
            return String::new();
        }

        if let Some(m) = START_MARKER_RE.find(&self.pending) {
            let emit = self.pending[..m.start()].to_string();
            self.pending.drain(..m.start());
            self.holding = true;
            return emit;
        }

        if let Some(prefix_start) = find_possible_dsml_tail(&self.pending) {
            let emit = self.pending[..prefix_start].to_string();
            self.pending.drain(..prefix_start);
            return emit;
        }

        std::mem::take(&mut self.pending)
    }

    pub fn is_holding(&self) -> bool {
        self.holding
    }

    pub fn finish(self) -> String {
        self.pending
    }
}

/// 若 `text` 末尾是一个未完成的 `<｜DSML` / `<|DSML` 前缀，返回该 `<` 的字节偏移。
fn find_possible_dsml_tail(text: &str) -> Option<usize> {
    let idx = text.rfind('<')?;
    let tail = &text[idx + 1..];
    if tail.len() > 24 {
        return None;
    }
    if is_dsml_start_prefix(tail) {
        Some(idx)
    } else {
        None
    }
}

fn is_dsml_start_prefix(after_lt: &str) -> bool {
    let mut rest = after_lt.trim_start();
    if rest.is_empty() {
        return true;
    }
    let Some(first) = rest.chars().next() else {
        return true;
    };
    if first != '｜' && first != '|' {
        return false;
    }
    rest = rest[first.len_utf8()..].trim_start();
    if rest.is_empty() {
        return true;
    }
    let expected = "DSML";
    if expected.starts_with(rest) {
        return true;
    }
    if let Some(after_dsml) = rest.strip_prefix(expected) {
        let after_ws = after_dsml.trim_start();
        return after_ws.is_empty() || after_ws == "｜" || after_ws == "|";
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exact_user_reported_spaced_dsml_bash_call() {
        let raw = r#"  <｜DSML｜ calls> <｜DSML｜ invoke name="Bash"> <｜DSML｜ parameter name="command" string="true">cd /Volumes/WD_APFS/projects/tivinbplus && git status --short && echo
"---DIFFSTAT---" && git diff --stat && echo "---LOG---" && git log --oneline -15</｜DSML｜ parameter> <｜DSML｜ parameter name="description" string="true">查看工作区状态、改动统计与提交风格</｜DSML｜ parameter> </｜DSML｜ invoke> </｜DSML｜ calls>"#;

        let segments = parse_dsml_text(raw).expect("should parse DSML Bash call");
        assert_eq!(segments.len(), 1);
        match &segments[0] {
            DsmlTextSegment::Call(call) => {
                assert_eq!(call.name, "Bash");
                let v: Value = serde_json::from_str(&call.arguments_json).unwrap();
                assert_eq!(
                    v["command"].as_str().unwrap(),
                    "cd /Volumes/WD_APFS/projects/tivinbplus && git status --short && echo\n\"---DIFFSTAT---\" && git diff --stat && echo \"---LOG---\" && git log --oneline -15"
                );
                assert_eq!(v["description"].as_str().unwrap(), "查看工作区状态、改动统计与提交风格");
            }
            _ => panic!("expected Call segment"),
        }
    }

    #[test]
    fn parses_ascii_bar_and_function_calls_and_non_string_params() {
        let raw = r#"我来检查一下。
<|DSML|function_calls>
<|DSML|invoke name="Read">
<|DSML|parameter name="path" string="true">/tmp/a.rs</|DSML|parameter>
<|DSML|parameter name="offset" string="false">10</|DSML|parameter>
<|DSML|parameter name="flag">true</|DSML|parameter>
</|DSML|invoke>
</|DSML|function_calls>
完成。"#;

        let segments = parse_dsml_text(raw).expect("should parse");
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0], DsmlTextSegment::Text("我来检查一下。".into()));
        assert_eq!(segments[2], DsmlTextSegment::Text("完成。".into()));
        match &segments[1] {
            DsmlTextSegment::Call(call) => {
                assert_eq!(call.name, "Read");
                let v: Value = serde_json::from_str(&call.arguments_json).unwrap();
                assert_eq!(v["path"], "/tmp/a.rs");
                assert_eq!(v["offset"], 10);
                assert_eq!(v["flag"], true);
            }
            _ => panic!("expected Call"),
        }
    }

    #[test]
    fn parses_bare_invoke_without_wrapper() {
        let raw = r#"<｜DSML｜invoke name="Glob"><｜DSML｜parameter name="pattern" string="true">*.rs</｜DSML｜parameter></｜DSML｜invoke>"#;
        let segments = parse_dsml_text(raw).expect("should parse bare invoke");
        assert_eq!(segments.len(), 1);
        match &segments[0] {
            DsmlTextSegment::Call(call) => {
                assert_eq!(call.name, "Glob");
                let v: Value = serde_json::from_str(&call.arguments_json).unwrap();
                assert_eq!(v["pattern"], "*.rs");
            }
            _ => panic!("expected Call"),
        }
    }

    #[test]
    fn ignores_dsml_inside_markdown_code_fence() {
        let raw = r#"示例：
```xml
<｜DSML｜ calls> <｜DSML｜ invoke name="Bash"> <｜DSML｜ parameter name="command" string="true">echo hi</｜DSML｜ parameter> </｜DSML｜ invoke> </｜DSML｜ calls>
```
"#;
        assert!(parse_dsml_text(raw).is_none());
    }

    #[test]
    fn ignores_truncated_dsml_without_closing_tags() {
        let raw = r#"<｜DSML｜ calls> <｜DSML｜ invoke name="Bash"> <｜DSML｜ parameter name="command" string="true">git status"#;
        assert!(parse_dsml_text(raw).is_none());
    }

    #[test]
    fn stream_filter_passes_normal_text_and_holds_split_dsml_marker() {
        let mut filter = DsmlStreamFilter::new();
        assert_eq!(filter.push("你好"), "你好");
        assert_eq!(filter.push(" a < b "), " a < b ");
        assert_eq!(filter.push("准备"), "准备");
        assert_eq!(filter.push("<｜"), "");
        assert!(!filter.is_holding());
        assert_eq!(filter.push("DSML｜ calls>"), "");
        assert!(filter.is_holding());
        assert_eq!(filter.push(" <｜DSML｜ invoke name=\"Bash\">"), "");
        let rest = filter.finish();
        assert!(rest.starts_with("<｜DSML｜ calls>"));
    }

    #[test]
    fn stream_filter_releases_false_alarm_less_than_prefix() {
        let mut filter = DsmlStreamFilter::new();
        assert_eq!(filter.push("x <"), "x ");
        assert!(!filter.is_holding());
        assert_eq!(filter.push(" 10"), "< 10");
        assert!(!filter.is_holding());
        assert_eq!(filter.finish(), "");
    }
}
