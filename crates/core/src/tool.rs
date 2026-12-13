//! Tool trait — 所有工具的统一抽象

use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
use wyj_api::types::ToolDefinition;

/// 工具执行结果。`content` 恒为展示/降级用文本（TUI 与不支持多模态的
/// Provider 使用）；`parts` 存在时为发给模型的结构化内容（如图片块）。
#[derive(Debug, Clone)]
pub struct ToolResult {
    pub content: String,
    pub is_error: bool,
    pub parts: Option<Vec<wyj_api::types::ToolResultPart>>,
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            parts: None,
        }
    }
    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            parts: None,
        }
    }
    /// 结构化多块结果：content 为展示文本，parts 为发给模型的真实内容
    pub fn with_parts(
        content: impl Into<String>,
        parts: Vec<wyj_api::types::ToolResultPart>,
    ) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            parts: Some(parts),
        }
    }
}

/// 工具执行过程中的**实时输出快照**（可选能力，默认不启用）。
///
/// 语义刻意是「快照」而非「增量」：每次推送都携带当前累计输出的尾部若干字节，
/// 接收端拿到任意一帧都是自洽的最新视图。因此上游用 `try_send` 在通道满时
/// 直接丢弃是安全的——被丢掉的快照会被下一次推送覆盖，不会留下内容缺口。
/// 反过来若传增量，丢弃就等于永久丢数据。
#[derive(Debug, Clone)]
pub struct ToolOutputChunk {
    /// 对应 [`ToolCallMeta::tool_use_id`]，接收端据此把输出挂到正确的调用上。
    pub tool_use_id: String,
    /// 当前累计输出的尾部（不超过调用方设定的字节上限）。
    pub tail: String,
}

/// AskQuestion 工具的单个选项
#[derive(Debug, Clone)]
pub struct AskQuestionOption {
    pub label: String,
    pub description: Option<String>,
}

/// AskQuestion 工具的单个问题
#[derive(Debug, Clone)]
pub struct AskQuestionSpec {
    pub question: String,
    pub header: Option<String>,
    pub multi_select: bool,
    pub options: Vec<AskQuestionOption>,
}

/// 单题的用户作答结果
#[derive(Debug, Clone)]
pub enum QuestionAnswer {
    /// 选中了若干个预设选项下标（单选时长度恒为 1）
    Selected(Vec<usize>),
    /// 选择了"其他"并输入了自由文本
    FreeText(String),
    /// 多选场景下：勾选了部分预设选项，同时也追加了"其他"自由文本
    SelectedWithFreeText(Vec<usize>, String),
}

/// 工具上下文（由运行时注入）
#[async_trait]
pub trait ToolContext: Send + Sync {
    fn cwd(&self) -> &std::path::Path;
    fn is_allowed(&self, name: &str, input: &Value) -> bool;
    /// 若当前处于工具白名单模式（如 Plan 模式），返回该白名单，供 SubAgent 等
    /// 派生的子 Agent 继承同样的限制；否则返回 None（不受限）。
    fn allowed_tools(&self) -> Option<std::collections::HashSet<String>> {
        None
    }
    /// 发起一次多题访谈并等待用户完成（TUI 模式下弹面板，headless 返回 None）。
    /// 返回 None 表示用户整体取消；Some(answers) 长度与 questions 长度一致，按序对应。
    async fn ask_questions(&self, _questions: &[AskQuestionSpec]) -> Option<Vec<QuestionAnswer>> {
        None
    }
    /// 请求退出 plan 模式并等待用户批准，plan 为完整计划文本（Markdown）。
    /// 无交互表面默认拒绝，调用方应输出计划后结束本次进程。
    async fn exit_plan_mode(&self, _plan: &str) -> bool {
        false
    }
    /// 请求进入 plan 模式并等待用户批准。`reason` 为模型给出的短说明（可空）。
    /// 无交互表面默认拒绝。
    async fn enter_plan_mode(&self, _reason: &str) -> bool {
        false
    }
    /// 逐调用工具权限确认：在执行一个 `needs_permission` 的工具前调用，
    /// 返回 true 表示放行、false 表示用户拒绝。`summary` 为展示给用户的操作摘要
    /// （如 bash 命令、目标文件）。默认拒绝，避免无 UI / 子 Agent fail-open。
    async fn confirm_tool(&self, _name: &str, _summary: &str) -> bool {
        false
    }
    /// 带「自动模式拦截原因」的权限确认（soft deny / Blocked by auto）。
    ///
    /// 默认忽略 `block_reason` 并委托 [`Self::confirm_tool`]，这样既有 mock /
    /// 探针只需覆盖 `confirm_tool`。TUI / ACP 的真实实现应把原因画进确认框。
    async fn confirm_tool_with_reason(
        &self,
        name: &str,
        summary: &str,
        _block_reason: Option<&str>,
    ) -> bool {
        self.confirm_tool(name, summary).await
    }
    /// [`Self::confirm_tool`] 拒绝时，向模型解释「为什么被拒」。
    ///
    /// 返回 `None` 表示「就是用户点的拒绝」——调用方回落到通用措辞。
    /// 返回 `Some(reason)` 表示这次拒绝有更具体的原因（比如本执行面根本没有
    /// 审批通道），调用方原样把它回灌给模型。
    ///
    /// 为什么需要它：子 Agent / headless 的 `confirm_tool` 在无 UI 通道时
    /// fail-closed，回灌的却是「用户拒绝执行该操作」。模型据此以为有人看过并
    /// 否决了，于是换参数重试或反复询问；实际上根本没人可问，它应当直接
    /// 改用不需要审批的路径或如实汇报受阻。
    fn confirm_denial_reason(&self, _name: &str) -> Option<String> {
        None
    }
    /// 本次调用是否会**阻塞等待**用户在 UI 上做出权限决定。
    ///
    /// 用途：`Agent` 决定同一轮 assistant 消息里的多个工具调用怎么分组执行时，
    /// 「会弹框的副作用工具必须串行」（同一时刻至多一个对话框），而**不会弹框的
    /// 同类调用没有理由排队**。返回 `false` 表示 `confirm_tool` 不会 await UI，
    /// 该调用可以并入并发组。
    ///
    /// 默认 `true`（保守 = 会阻塞）—— headless / 子 Agent / mock 一律退回到
    /// 「串行执行」的旧行为，绝不因为漏覆盖而让某个无 UI 通道的调用被静默放行。
    fn needs_dialog(&self, _name: &str) -> bool {
        true
    }
    /// 当前上下文是否有真实人类交互通道。前台 computer-use 接管必须依赖
    /// 这个信号；headless/cron/子 Agent 默认 false，不得把无 UI 当成批准。
    fn supports_interactive_confirmation(&self) -> bool {
        false
    }
    /// 回合级共享注入队列：Agent 忙碌期间用户补充的内容。仅 `SubAgentTool`
    /// 需要它（把注入能力带进前台子 Agent 内部），其余工具默认 None。
    fn steer_queue(&self) -> Option<&Arc<crate::SteerQueue>> {
        None
    }
    /// 实时输出通道：工具执行途中把输出快照推给 UI（当前只有前台 Bash 的
    /// stdout/stderr 尾部用）。默认 `None` —— headless / 子 Agent / 无 UI 表面
    /// 没有接收端，工具据此静默降级为「跑完一次性返回」，行为与本通道引入
    /// 前完全一致。
    ///
    /// 约定：调用方（工具）**不得** await 该通道，用 `try_send`；且必须节流
    /// （快照语义下丢弃是安全的，详见 [`ToolOutputChunk`]）。
    fn tool_output(&self) -> Option<&tokio::sync::mpsc::Sender<ToolOutputChunk>> {
        None
    }
    /// 当前是否为 Plan 权限语义，供派生的子 Agent 继承限制。
    fn is_plan_mode(&self) -> bool {
        false
    }
    /// 当前权限模式，供派生的子 Agent 忠实继承。
    ///
    /// 背景：`allowed_tools()` 只在白名单语义（`Plan`/`Allowlist`）下返回
    /// `Some`，对 `Prompt` 与 `AutoApprove` 一律返回 `None`。子 Agent 过去
    /// 只据 `allowed_tools()` 决定自身模式，于是父级处于 **Bypass
    /// (`AutoApprove`)** 时子 Agent 会落回默认的 `Prompt`；而子 Agent 没有
    /// 审批 UI，`Prompt` + 无 UI 通道 = `confirm_tool`/`evaluate` 一律 fail-closed
    /// —— 结果是 Bypass 下子 Agent 的 Bash/Edit/Write **全部被拒**，比父级更严，
    /// 任何继承语义都不可能要求这样。
    ///
    /// 默认 `None` 表示「不暴露模式」，派生 Agent 退回旧的 `allowed_tools()`
    /// 逻辑（保持对既有 mock / 其它 `ToolContext` 实现的兼容）。
    fn permission_mode(&self) -> Option<crate::permission::PermissionMode> {
        None
    }

    /// Auto 模式的判定闸门（`PermissionMode::Auto` 下由它决定要不要问人）。
    ///
    /// 挂在 `ToolContext` 而不是 `Agent` 上：子 Agent 的 ctx 是从父 ctx 派生的
    /// （`ToolCtx::fork_for_surface`），闸门因此自动向下传递、降级阈值计数也天然
    /// 共享。挂在 Agent 上会留下「模式是 auto、子 Agent 的 Agent 却没装闸门」
    /// 这种 fail-closed 陷阱——那会让子 Agent 的写/执行类工具全量失效。
    ///
    /// 默认 `None` 表示「本上下文不提供 auto 闸门」，此时 auto 模式退化为逐次
    /// 弹窗（见 `Agent::ensure_tool_permission`）。
    fn auto_gate(&self) -> Option<&std::sync::Arc<dyn crate::auto_mode::AutoGate>> {
        None
    }
    /// 再次安全解析真实写入目标。Write/Edit 在落盘前调用，避免只在 Agent 前置
    /// 权限检查中解析一次后被路径或 symlink 竞态绕过。
    fn resolve_write_target(&self, raw: &str) -> std::result::Result<std::path::PathBuf, String> {
        Err(format!("当前工具上下文未授权写入目标：{raw}"))
    }
    /// [`ToolContext::is_allowed`] 返回 false 时的**具体原因**，供 Agent 回灌给模型。
    ///
    /// 没有这一条，模型只会收到「工具 `Bash` 在当前模式下不被允许」——那是一条
    /// 关于**模式**的陈述，模型的合理反应是换个模式或绕开工具重试。而真正的原因
    /// 可能是「命中硬性禁止规则：丢弃未提交改动」（与模式无关、重试无意义）或
    /// 「Plan 模式只能写入 doc/plan」（该换路径）。两种失败需要的后续行为相反，
    /// 措辞必须能区分。
    ///
    /// 纯查询、无副作用；返回 `None` 时调用方退回通用文案。
    fn denial_reason(&self, _name: &str, _input: &Value) -> Option<String> {
        None
    }
    /// 带「工具显式声明只读」的强制策略判定。Plan 下用于放行带
    /// `readOnlyHint` 的 MCP 工具；默认忽略该标志、等同 [`Self::is_allowed`]。
    fn is_allowed_for_tool(&self, name: &str, input: &Value, declared_read_only: bool) -> bool {
        let _ = declared_read_only;
        self.is_allowed(name, input)
    }
    /// 同 [`Self::denial_reason`]，可附带声明只读标志。
    fn denial_reason_for_tool(
        &self,
        name: &str,
        input: &Value,
        declared_read_only: bool,
    ) -> Option<String> {
        let _ = declared_read_only;
        self.denial_reason(name, input)
    }
    /// 子 Agent 用量的共享累加器（见 [`crate::session::SubUsageTotals`]）。
    ///
    /// 子 Agent 在**自己的 `Session`** 上跑，用量天然与主会话的 `total_*`
    /// 隔离——`AgentEvent::Usage` 只由主 Agent 发射，于是 `/cost` 里主会话
    /// 的数字**系统性漏掉整棵子 Agent 子树**（实测最高消耗会话 6 个用户轮次
    /// 跑了 225 次 API 调用，其中大量来自子 Agent）。本方法把累加器交给
    /// `SubAgentTool`：子 Agent 结束时把自己的计数加进去，主 Agent 在每批
    /// 工具执行后 `Session::drain_sub_usage` 抽干入账。
    ///
    /// 默认 `None` 表示"本上下文不承载子 Agent 用量"（headless / 测试 mock /
    /// 子 Agent 自身的 ctx——嵌套子 Agent 记到**根**累加器上，避免同一 token
    /// 被逐层重复计入）。
    fn sub_usage_sink(&self) -> Option<&crate::session::SharedSubUsage> {
        None
    }
}

/// 单次工具调用的元信息（供需要关联 `tool_use_id` 的工具使用，如 SubAgent
/// 落盘 trace 时把 `Started` 事件与会话消息里的 `ContentBlock::ToolUse.id` 对上）。
#[derive(Debug, Clone)]
pub struct ToolCallMeta {
    pub tool_use_id: String,
}

/// 工具抽象
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn definition(&self) -> ToolDefinition;
    fn needs_permission(&self, _input: &Value) -> bool {
        false
    }
    /// 权限确认对话框正文里展示的操作摘要（如 bash 命令、目标文件路径）。
    /// 默认回工具名；`needs_permission` 为 true 的工具应覆盖以给出更具体的内容。
    fn action_summary(&self, _input: &Value) -> String {
        self.name().to_string()
    }
    /// 同一轮 assistant 消息里的多个此工具调用是否可以并发执行。
    /// 默认 false（顺序执行）；SubAgent 等自身即独立任务的工具返回 true。
    fn parallel_safe(&self) -> bool {
        false
    }
    /// 同名调用彼此是否**完全隔离**（并发的两次调用互不影响结果）。
    ///
    /// 与 [`Tool::parallel_safe`] 的区别：后者只说明「工具自身适合并发」，
    /// 两者都 `false` 时 `Bash` 仍然被排在串行组里——理由见 `agent.rs` 的
    /// `partition` 分组：需要弹权限框的副作用工具为了「同一时刻至多一个对话框」
    /// 必须排队，于是整个回合退化成 N 个 LLM 往返 × N 次串行等待。
    ///
    /// 但 `Bash` 的每次调用是各自独立的子进程（独立 pipe、独立 pgid、独立的
    /// 流式快照槽——`ToolOutputChunk` 按 `tool_use_id` 寻址），只要不阻塞在权限
    /// 弹框上就没有理由排队。返回 true 后是否真的并发，还要由调用方同时满足
    /// 「本工具已授权、不需要弹框」和「模型能力声明允许并发」。
    ///
    /// **只对「多次调用互不覆盖」的工具有效**。Write/Edit 之类的写工具若同一批里
    /// 指向同一个文件，并发会双双读到同一份原文、后写覆盖先写（丢失更新），
    /// 因此它们必须保持默认 `false`，由调用方另行按路径去重。
    fn parallel_safe_with_peer(&self) -> bool {
        false
    }
    async fn run(&self, input: Value, ctx: &dyn ToolContext) -> Result<ToolResult>;
    /// 携带调用元信息（如 `tool_use_id`）的执行入口。默认转发到 `run`，
    /// 绝大多数工具不需要 override；仅 SubAgentTool 需要拿 `tool_use_id`
    /// 关联落盘 trace 文件。
    async fn run_with_meta(
        &self,
        input: Value,
        ctx: &dyn ToolContext,
        _meta: &ToolCallMeta,
    ) -> Result<ToolResult> {
        self.run(input, ctx).await
    }
}
