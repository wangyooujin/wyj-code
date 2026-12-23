//! Read 工具 — 读取文件内容（含行号、范围读取）

use anyhow::Result;
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as base64_engine;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::Value;
use wyj_api::types::{ToolDefinition, ToolResultPart};
use wyj_core::tool::{Tool, ToolContext, ToolResult};

const MAX_LINES: usize = 2000;
const MAX_BYTES: usize = 200_000;
/// C-M2: 单行渲染上限（字节）。minified JS/JSON 常是单个超长行，只按行数
/// 切片挡不住它整段灌进上下文。
const MAX_LINE_BYTES: usize = 8_000;
/// 图片原始字节上限（Anthropic API 单图 base64 后约 5MB 限制）
const MAX_IMAGE_BYTES: usize = 3_750_000;

/// 按文件头魔数识别图片 MIME 类型（仅放行主流视觉 API 通用支持的格式）。
/// 避免文件扩展名与实际编码不一致（如 JPEG 改名 `.png`）导致服务端报 400。
fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub struct ReadTool {
    tracker: crate::write::ReadTracker,
}

impl ReadTool {
    pub fn new(tracker: crate::write::ReadTracker) -> Self {
        Self { tracker }
    }
}

#[derive(Deserialize)]
struct Input {
    file_path: String,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
}

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &str {
        "Read"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_string(),
            description: crate::descriptions::READ.to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {
                        "type": "string",
                        "description": crate::descriptions::FIELD_FILE_PATH
                    },
                    "offset": {
                        "type": "integer",
                        "description": crate::descriptions::FIELD_READ_OFFSET
                    },
                    "limit": {
                        "type": "integer",
                        "description": crate::descriptions::FIELD_READ_LIMIT
                    }
                },
                "required": ["file_path"]
            }),
            native: None,
        }
    }

    /// Read 是纯只读 I/O 操作，无副作用，可安全并发执行。
    fn parallel_safe(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, ctx: &dyn ToolContext) -> Result<ToolResult> {
        let inp: Input = serde_json::from_value(input)?;
        // 凭据路径在解析阶段就拒绝：它们既不该进模型上下文，也不该随工具结果
        // 落进会话文件（session / checkpoint / trace 三处都会持久化）。
        let path = match wyj_core::check_read_target(ctx.cwd(), &inp.file_path) {
            Ok(path) => path,
            Err(reason) => return Ok(ToolResult::err(format!("安全检查失败：{}", reason.message))),
        };

        if !path.exists() {
            return Ok(ToolResult::err(format!("文件不存在: {}", path.display())));
        }

        // 图片文件：返回 base64
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
        ) {
            if ext == "bmp" {
                return Ok(ToolResult::err(
                    "不支持的图片格式: bmp（主流视觉 API 仅支持 png/jpeg/gif/webp，请先转换格式）",
                ));
            }
            let bytes = tokio::fs::read(&path).await?;
            // API 图片上限 5MB（base64 后再膨胀 4/3），超限直接拒绝
            if bytes.len() > MAX_IMAGE_BYTES {
                return Ok(ToolResult::err(format!(
                    "图片过大（{} 字节，上限 {} 字节）",
                    bytes.len(),
                    MAX_IMAGE_BYTES
                )));
            }
            let Some(mime) = detect_image_mime(&bytes) else {
                return Ok(ToolResult::err(format!(
                    "无法识别的图片内容（{}）：仅支持有效的 png/jpeg/gif/webp 文件",
                    path.display()
                )));
            };
            let b64 = base64_engine.encode(&bytes);
            // 以真正的 image content block 发给模型（旧实现把 base64 当纯文本
            // 内联：模型看不到图，还平白消耗几十万字符的 token）
            let display = format!("[image: {} KB {mime}]", bytes.len() / 1024);
            return Ok(ToolResult::with_parts(
                display,
                vec![ToolResultPart::Image {
                    media_type: mime.to_string(),
                    data: b64,
                }],
            ));
        }

        let content = tokio::fs::read(&path).await?;
        if content.len() > MAX_BYTES && inp.offset.is_none() && inp.limit.is_none() {
            return Ok(ToolResult::err(format!(
                "文件过大（{} 字节），请指定 offset/limit 分段读取",
                content.len()
            )));
        }

        let text = String::from_utf8_lossy(&content);
        let lines: Vec<&str> = text.lines().collect();
        let total = lines.len();

        let start = inp.offset.unwrap_or(0);
        let count = inp.limit.unwrap_or(MAX_LINES).min(MAX_LINES);
        if start > total {
            return Ok(ToolResult::err(format!(
                "读取范围超出文件：offset {start}（从 0 开始），文件共 {total} 行"
            )));
        }
        let end = start.saturating_add(count).min(total);

        // 只有模型实际请求了文件内的有效范围，才允许后续 Edit/Write 通过“已读”检查。
        // 越界请求虽然完成了底层 I/O，但模型没有看到文件内容，不能视为已读。
        self.tracker.mark_read(&path.to_string_lossy());

        // C-M2: 上限作用于**本次返回的切片**，与 offset/limit 无关——此前
        // 字节检查带 `offset.is_none() && limit.is_none()` 条件，模型随便带
        // 一个 limit 就能绕过，单行长文件可全文灌入。这里逐行渲染时同时
        // 卡单行长度与总字节数，超限明确提示分段读，而不是静默全量返回。
        let mut out = String::new();
        let mut slice_truncated = false;
        for (i, line) in lines[start..end].iter().enumerate() {
            let rendered = if line.len() > MAX_LINE_BYTES {
                let boundary = (0..=MAX_LINE_BYTES)
                    .rev()
                    .find(|&b| line.is_char_boundary(b))
                    .unwrap_or(0);
                format!(
                    "{}…[该行过长，已截断 {} 字节]",
                    &line[..boundary],
                    line.len() - boundary
                )
            } else {
                (*line).to_string()
            };
            let row = format!("{}\t{}\n", start + i + 1, rendered);
            if out.len() + row.len() > MAX_BYTES {
                slice_truncated = true;
                break;
            }
            out.push_str(&row);
        }
        if slice_truncated {
            out.push_str(&format!(
                "\n（输出超过 {MAX_BYTES} 字节上限已截断，请用 offset/limit 分段读取）"
            ));
        }

        if end < total {
            out.push_str(&format!("\n（共 {total} 行，已显示 {start}–{end}）"));
        }

        Ok(ToolResult::ok(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    struct TestContext {
        cwd: PathBuf,
    }

    #[async_trait]
    impl ToolContext for TestContext {
        fn cwd(&self) -> &Path {
            &self.cwd
        }

        fn is_allowed(&self, _name: &str, _input: &Value) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn out_of_range_offset_returns_tool_error_instead_of_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("CLAUDE.md");
        let content = (1..=152)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        tokio::fs::write(&path, content).await.unwrap();

        let tracker = crate::write::ReadTracker::default();
        let tool = ReadTool::new(tracker.clone());
        let result = tool
            .run(
                serde_json::json!({
                    "file_path": path,
                    "offset": 160,
                    "limit": 60
                }),
                &TestContext {
                    cwd: dir.path().to_path_buf(),
                },
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.content.contains("offset 160"));
        assert!(result.content.contains("152 行"));
        assert!(
            !tracker.has_read(&path.to_string_lossy()),
            "越界请求没有向模型返回文件内容，不应解锁后续 Edit/Write"
        );
    }

    /// C-M2: 带 limit 也不能绕过字节上限——单行超长文件必须被截断。
    #[tokio::test]
    async fn huge_single_line_is_capped_even_with_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("minified.txt");
        tokio::fs::write(&path, "x".repeat(500_000)).await.unwrap();

        let tool = ReadTool::new(crate::write::ReadTracker::default());
        let result = tool
            .run(
                serde_json::json!({"file_path": path, "limit": 1}),
                &TestContext {
                    cwd: dir.path().to_path_buf(),
                },
            )
            .await
            .unwrap();
        assert!(!result.is_error);
        assert!(
            result.content.len() < 20_000,
            "单行输出必须被单行上限截断，实际 {} 字节",
            result.content.len()
        );
        assert!(result.content.contains("该行过长，已截断"));
    }

    #[tokio::test]
    async fn offset_at_end_of_file_returns_an_empty_success() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        tokio::fs::write(&path, "one\ntwo\n").await.unwrap();

        let tracker = crate::write::ReadTracker::default();
        let tool = ReadTool::new(tracker.clone());
        let result = tool
            .run(
                serde_json::json!({
                    "file_path": path,
                    "offset": 2,
                    "limit": usize::MAX
                }),
                &TestContext {
                    cwd: dir.path().to_path_buf(),
                },
            )
            .await
            .unwrap();

        assert!(!result.is_error);
        assert!(result.content.is_empty());
        // Read 现在记录的是 canonicalize 后的路径（与 `Write`/`Edit` 的
        // `resolve_write_target` 同源），macOS 上 `/var/...` 会变成 `/private/var/...`。
        let canonical = path.canonicalize().unwrap();
        assert!(tracker.has_read(&canonical.to_string_lossy()));
    }

    #[tokio::test]
    async fn detects_image_mime_from_magic_bytes_over_wrong_extension() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("actually_jpeg.png");
        let fake_jpeg = [0xFFu8, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        tokio::fs::write(&path, fake_jpeg).await.unwrap();

        let tool = ReadTool::new(crate::write::ReadTracker::default());
        let result = tool
            .run(
                serde_json::json!({ "file_path": path }),
                &TestContext {
                    cwd: dir.path().to_path_buf(),
                },
            )
            .await
            .unwrap();

        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("image/jpeg"), "{}", result.content);
        let parts = result.parts.expect("should include image part");
        assert!(matches!(
            parts.as_slice(),
            [ToolResultPart::Image { media_type, .. }] if media_type == "image/jpeg"
        ));
    }

    #[tokio::test]
    async fn rejects_bmp_image_with_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.bmp");
        tokio::fs::write(&path, b"BM\x00\x00\x00\x00")
            .await
            .unwrap();

        let tool = ReadTool::new(crate::write::ReadTracker::default());
        let result = tool
            .run(
                serde_json::json!({ "file_path": path }),
                &TestContext {
                    cwd: dir.path().to_path_buf(),
                },
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.content.contains("bmp"), "{}", result.content);
    }

    #[tokio::test]
    async fn rejects_corrupt_image_bytes_with_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.png");
        tokio::fs::write(&path, b"not really a png").await.unwrap();

        let tool = ReadTool::new(crate::write::ReadTracker::default());
        let result = tool
            .run(
                serde_json::json!({ "file_path": path }),
                &TestContext {
                    cwd: dir.path().to_path_buf(),
                },
            )
            .await
            .unwrap();

        assert!(result.is_error);
        assert!(result.content.contains("无法识别的图片内容"));
    }
}
