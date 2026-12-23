//! 控制状态机与安全门控（参考 DeskDive `control::gate` / `control::mod` 设计）。
//!
//! 本模块为纯 Rust 实现、零额外依赖、跨平台编译，用于给 `computer` /
//! `app_computer` 及后续 MCP/HUD 层提供统一的：
//! - [`Envelope`] 版本围栏（防止过期观察或跨代请求误执行）
//! - [`SessionState`] 会话状态机（`Ready`/`Running`/`Paused`/`Reviewing`/`Terminated`）
//! - [`RepeatGuard`] 连续重复动作熔断（默认连续 4 次相同/近邻动作即拦截）
//! - 破坏性动作分类（[`classify_action`]：删除键、修饰键+回车、危险 shell、高危 UI 文案）
//! - [`DoubleEscapeTracker`] 物理双击 Esc 急停检测（忽略自动连发与合成事件）
//! - [`check_frame_drift`] 像素漂移复检（确认期间画面变化超过阈值即取消）

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// 连续重复相同/近邻桌面动作的拦截上限（与 DeskDive 保持一致）。
pub const REPEAT_ACTION_LIMIT: usize = 4;

/// 归一化点坐标判定为“近邻重复点击”的容差。
pub const REPEAT_NORM_TOLERANCE: f64 = 0.008 + 1e-9;

/// 截图/屏幕像素坐标判定为“近邻重复点击”的容差（像素）。
pub const REPEAT_PX_TOLERANCE: i32 = 8;

/// 默认鼠标接管死区（像素），物理位移超过该值视为用户接管。
pub const DEFAULT_DEADBAND_PX: f64 = 6.0;

/// 默认双击 Esc 急停时间窗。
pub const DEFAULT_DOUBLE_ESCAPE_WINDOW: Duration = Duration::from_millis(400);

/// 确认期间像素通道最大允许漂移（过滤微小渲染/截图噪声）。
pub const DEFAULT_MAX_CHANNEL_DRIFT: u8 = 8;

/// 异步请求版本围栏：跨观察、跨场景修订与跨代传递，防止过期指令误执行。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub session_id: String,
    pub generation_id: u64,
    pub seq: u64,
    pub command_id: String,
    pub observation_id: Option<u64>,
    pub scene_revision: u64,
}

/// 会话控制状态机。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Ready,
    Running,
    Paused,
    Reviewing,
    Terminated,
}

impl SessionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Reviewing => "reviewing",
            Self::Terminated => "terminated",
        }
    }
}

/// 这些状态下必须阻止新的变更类桌面动作（只允许显式恢复或停止）。
pub fn is_blocked_state(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Paused | SessionState::Reviewing | SessionState::Terminated
    )
}

/// 待门控评估的桌面动作抽象。
#[derive(Clone, Debug, PartialEq)]
pub enum GateAction {
    MovePoint {
        x: i32,
        y: i32,
    },
    ClickPoint {
        x: i32,
        y: i32,
        button: String,
        count: u8,
    },
    ClickNorm {
        x: f64,
        y: f64,
        button: String,
        count: u8,
    },
    ClickLabel {
        label: String,
        button: String,
        count: u8,
    },
    Drag {
        from: (i32, i32),
        to: (i32, i32),
    },
    DragToLabel {
        label: String,
    },
    Scroll {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
    },
    KeyChord {
        chord: Vec<String>,
    },
    TypeText(String),
    SemanticAction {
        intent: String,
        target: String,
        expected_effect: String,
    },
    ReadOnly,
}

impl GateAction {
    /// 是否会真实作用于桌面（与只读观察/等待/标注区分）。
    pub fn acts_on_desktop(&self) -> bool {
        !matches!(self, Self::ReadOnly)
    }

    /// 构造简洁的人类可读动作摘要，供确认提示或 HUD 展示。
    pub fn summary(&self) -> String {
        let raw = match self {
            Self::MovePoint { x, y } => format!("Move to ({x}, {y})"),
            Self::ClickPoint {
                x,
                y,
                button,
                count,
            } => format!("{button}_click x{count} at ({x}, {y})"),
            Self::ClickNorm {
                x,
                y,
                button,
                count,
            } => format!("{button}_click x{count} at ({x:.3}, {y:.3})"),
            Self::ClickLabel { label, .. } => format!("Click {label}"),
            Self::Drag { from, to } => {
                format!("Drag ({}, {}) -> ({}, {})", from.0, from.1, to.0, to.1)
            }
            Self::DragToLabel { label } => format!("Drag to {label}"),
            Self::Scroll { x, y, dx, dy } => format!("Scroll ({dx}, {dy}) at ({x}, {y})"),
            Self::KeyChord { chord } => chord.join("+"),
            Self::TypeText(text) => format!("Type {text}"),
            Self::SemanticAction {
                expected_effect, ..
            } if is_destructive_label(expected_effect) => expected_effect.clone(),
            Self::SemanticAction { intent, target, .. } => format!("{intent} {target}"),
            Self::ReadOnly => "Observe".to_string(),
        };
        raw.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// 门控分类结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateDecision {
    Allow,
    Review {
        review_id: u64,
        summary: String,
        reason: String,
    },
    Block(String),
}

/// 连续重复动作熔断器：阻止模型在无效点击/操作上陷入死循环。
#[derive(Clone, Debug, Default)]
pub struct RepeatGuard {
    last: Option<GateAction>,
    streak: usize,
    limit: Option<usize>,
}

impl RepeatGuard {
    pub fn new(limit: usize) -> Self {
        Self {
            last: None,
            streak: 0,
            limit: Some(limit.max(1)),
        }
    }

    fn effective_limit(&self) -> usize {
        self.limit.unwrap_or(REPEAT_ACTION_LIMIT)
    }

    /// 记录一次动作并返回是否触发熔断。
    pub fn blocks(&mut self, action: &GateAction) -> bool {
        if !action.acts_on_desktop() {
            return false;
        }
        if self
            .last
            .as_ref()
            .is_some_and(|prev| actions_similar(prev, action))
        {
            self.streak = self.streak.saturating_add(1);
        } else {
            self.streak = 1;
        }
        self.last = Some(action.clone());
        self.streak >= self.effective_limit()
    }

    pub fn streak(&self) -> usize {
        self.streak
    }

    pub fn reset(&mut self) {
        self.last = None;
        self.streak = 0;
    }
}

fn actions_similar(a: &GateAction, b: &GateAction) -> bool {
    match (a, b) {
        (
            GateAction::ClickPoint {
                x: ax,
                y: ay,
                button: ab,
                count: ac,
            },
            GateAction::ClickPoint {
                x: bx,
                y: by,
                button: bb,
                count: bc,
            },
        ) => {
            ab == bb
                && ac == bc
                && (*ax - *bx).abs() <= REPEAT_PX_TOLERANCE
                && (*ay - *by).abs() <= REPEAT_PX_TOLERANCE
        }
        (
            GateAction::ClickNorm {
                x: ax,
                y: ay,
                button: ab,
                count: ac,
            },
            GateAction::ClickNorm {
                x: bx,
                y: by,
                button: bb,
                count: bc,
            },
        ) => {
            ab == bb
                && ac == bc
                && (*ax - *bx).abs() <= REPEAT_NORM_TOLERANCE
                && (*ay - *by).abs() <= REPEAT_NORM_TOLERANCE
        }
        _ => a == b,
    }
}

/// 检测输入文本中是否包含破坏性 shell 命令词。
pub fn is_destructive_shell(text: &str) -> bool {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|word| {
            matches!(
                word,
                "rm" | "rmdir"
                    | "del"
                    | "erase"
                    | "shred"
                    | "unlink"
                    | "mkfs"
                    | "dd"
                    | "wipefs"
                    | "truncate"
                    | "chmod"
                    | "chown"
                    | "chgrp"
                    | "setfacl"
                    | "remove-item"
                    | "diskpart"
                    | "icacls"
                    | "revoke"
                    | "grant"
            )
        })
}

/// 检测 UI 标签/目标文案是否具有破坏性或不可逆副作用（覆盖中英文）。
pub fn is_destructive_label(label: &str) -> bool {
    let ascii_hit = label
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| {
            matches!(
                word,
                "delete"
                    | "remove"
                    | "trash"
                    | "erase"
                    | "send"
                    | "submit"
                    | "purchase"
                    | "buy"
                    | "pay"
                    | "checkout"
                    | "publish"
                    | "grant"
                    | "revoke"
                    | "permissions"
                    | "permission"
                    | "approve"
                    | "allow"
            )
        });
    if ascii_hit {
        return true;
    }
    const ZH_KEYWORDS: &[&str] = &[
        "删除",
        "清空",
        "移除",
        "彻底删除",
        "移到废纸篓",
        "发送",
        "提交",
        "购买",
        "支付",
        "付款",
        "结账",
        "发布",
        "授权",
        "撤销",
        "权限",
        "批准",
        "允许",
        "重置",
        "格式化",
    ];
    ZH_KEYWORDS.iter().any(|kw| label.contains(kw))
}

/// 将按键组合字符串（如 `"cmd+return"`、`"Delete"`）拆分为 chord 列表。
pub fn parse_chord_tokens(combo: &str) -> Vec<String> {
    combo
        .split(['+', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// 根据动作语义评估门控结果：直接放行、要求本地 Review 确认、或直接拒绝。
pub fn classify_action(action: &GateAction, review_id: u64) -> GateDecision {
    let review_reason = match action {
        GateAction::KeyChord { chord } => {
            if chord.is_empty() || chord.iter().any(|k| k.trim().is_empty()) {
                return GateDecision::Block("Empty key chord".to_string());
            }
            let joined = chord.join("+").to_ascii_lowercase();
            let has_delete = joined
                .split(['+', ' '])
                .any(|key| matches!(key, "delete" | "del" | "backspace"));
            let has_mod_enter = joined.contains('+')
                && joined
                    .split(['+', ' '])
                    .any(|key| matches!(key, "enter" | "return"));
            if has_delete {
                Some("key chord deletes content")
            } else if has_mod_enter {
                Some("modifier+enter may submit or send content")
            } else {
                None
            }
        }
        GateAction::TypeText(text) if is_destructive_shell(text) => {
            Some("typed text contains a destructive shell command")
        }
        GateAction::ClickLabel { label, .. } | GateAction::DragToLabel { label }
            if is_destructive_label(label) =>
        {
            Some("target UI label indicates a destructive or irreversible action")
        }
        GateAction::SemanticAction {
            intent,
            target,
            expected_effect,
        } if is_destructive_label(intent)
            || is_destructive_shell(target)
            || is_destructive_label(target)
            || is_destructive_label(expected_effect) =>
        {
            Some("semantic action indicates a destructive or irreversible effect")
        }
        _ => None,
    };

    match review_reason {
        Some(reason) => GateDecision::Review {
            review_id,
            summary: action.summary(),
            reason: reason.to_string(),
        },
        None => GateDecision::Allow,
    }
}

/// 判断物理指针位移是否超过接管死区。
pub fn exceeds_deadband(dx: f64, dy: f64, deadband_px: f64) -> bool {
    let threshold = deadband_px.max(0.0);
    dx.hypot(dy) > threshold
}

/// 物理双击 Esc 急停检测器（调用方应先过滤掉自动连发与合成事件）。
#[derive(Clone, Debug)]
pub struct DoubleEscapeTracker {
    window: Duration,
    last_escape: Option<Instant>,
}

impl Default for DoubleEscapeTracker {
    fn default() -> Self {
        Self::new(DEFAULT_DOUBLE_ESCAPE_WINDOW)
    }
}

impl DoubleEscapeTracker {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            last_escape: None,
        }
    }

    /// 记录一次物理 Esc 按下事件；若与上次按下的间隔在时间窗内，返回 `true`（触发终止）。
    pub fn register_escape(&mut self, at: Instant) -> bool {
        let triggered = self
            .last_escape
            .replace(at)
            .and_then(|prev| at.checked_duration_since(prev))
            .is_some_and(|gap| gap <= self.window);
        if triggered {
            self.last_escape = None;
        }
        triggered
    }

    pub fn reset(&mut self) {
        self.last_escape = None;
    }
}

/// 确认后像素漂移复检：尺寸不同或任意通道差超过 `max_channel_drift` 即视为漂移。
pub fn check_frame_drift(
    before_dims: (u32, u32),
    before_rgba: &[u8],
    after_dims: (u32, u32),
    after_rgba: &[u8],
    max_channel_drift: u8,
) -> Result<(), String> {
    if before_dims != after_dims {
        return Err(format!(
            "frame_drift_cancelled: dimensions changed from {}x{} to {}x{}",
            before_dims.0, before_dims.1, after_dims.0, after_dims.1
        ));
    }
    if before_rgba.len() != after_rgba.len() {
        return Err("frame_drift_cancelled: frame buffer length changed".to_string());
    }
    if before_rgba != after_rgba
        && before_rgba
            .iter()
            .zip(after_rgba.iter())
            .any(|(a, b)| a.abs_diff(*b) > max_channel_drift)
    {
        return Err(
            "frame_drift_cancelled: screen content changed before confirmation completed"
                .to_string(),
        );
    }
    Ok(())
}

/// PNG 字节级漂移复检（macOS/Windows 使用现有 `image` crate 解码并逐通道比较）。
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn check_png_drift(
    before_png: &[u8],
    after_png: &[u8],
    max_channel_drift: u8,
) -> Result<(), String> {
    let before = image::load_from_memory(before_png)
        .map_err(|e| format!("frame_drift_cancelled: failed to decode baseline png: {e}"))?
        .to_rgba8();
    let after = image::load_from_memory(after_png)
        .map_err(|e| format!("frame_drift_cancelled: failed to decode current png: {e}"))?
        .to_rgba8();
    check_frame_drift(
        before.dimensions(),
        before.as_raw(),
        after.dimensions(),
        after.as_raw(),
        max_channel_drift,
    )
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn check_png_drift(
    before_png: &[u8],
    after_png: &[u8],
    _max_channel_drift: u8,
) -> Result<(), String> {
    if before_png != after_png {
        return Err(
            "frame_drift_cancelled: screen content changed before confirmation completed"
                .to_string(),
        );
    }
    Ok(())
}

/// 待本地确认的高危动作记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingReview {
    pub review_id: u64,
    pub summary: String,
    pub reason: String,
}

/// 轻量控制会话状态机：供 `ComputerTool` / `AppComputerTool` 及上层控制器复用。
#[derive(Debug)]
pub struct ControlSession {
    pub session_id: String,
    pub state: SessionState,
    pub generation_id: u64,
    pub scene_revision: u64,
    pub observation_id: Option<u64>,
    pub next_seq: u64,
    pub repeats: RepeatGuard,
    pub pending_review: Option<PendingReview>,
    pub escape_tracker: DoubleEscapeTracker,
}

impl Default for ControlSession {
    fn default() -> Self {
        Self::new("default")
    }
}

impl ControlSession {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            state: SessionState::Ready,
            generation_id: 1,
            scene_revision: 0,
            observation_id: None,
            next_seq: 1,
            repeats: RepeatGuard::default(),
            pending_review: None,
            escape_tracker: DoubleEscapeTracker::default(),
        }
    }

    /// 每次新的观察/截图完成时调用：递增观察 ID 并重置重复动作计数。
    pub fn note_observation(&mut self) -> u64 {
        let id = self.observation_id.unwrap_or(0).saturating_add(1);
        self.observation_id = Some(id);
        self.scene_revision = self.scene_revision.saturating_add(1);
        self.repeats.reset();
        id
    }

    /// 铸造当前最新的版本围栏 [`Envelope`]。
    pub fn current_envelope(&mut self, command_id: impl Into<String>) -> Envelope {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        Envelope {
            session_id: self.session_id.clone(),
            generation_id: self.generation_id,
            seq,
            command_id: command_id.into(),
            observation_id: self.observation_id,
            scene_revision: self.scene_revision,
        }
    }

    /// 校验入站 [`Envelope`] 是否过期或状态是否阻塞。
    pub fn validate_envelope(&self, envelope: &Envelope) -> Result<(), String> {
        if envelope.session_id != self.session_id {
            return Err("stale_envelope: session_id mismatch".to_string());
        }
        if envelope.generation_id != self.generation_id {
            return Err(format!(
                "stale_envelope: generation_id {} != current {}",
                envelope.generation_id, self.generation_id
            ));
        }
        if envelope.scene_revision != self.scene_revision {
            return Err(format!(
                "stale_envelope: scene_revision {} != current {}",
                envelope.scene_revision, self.scene_revision
            ));
        }
        if envelope.observation_id.is_some() && envelope.observation_id != self.observation_id {
            return Err("stale_envelope: observation_id is stale".to_string());
        }
        if is_blocked_state(self.state) {
            return Err(format!(
                "session_blocked: session is currently {}",
                self.state.as_str()
            ));
        }
        Ok(())
    }

    /// 在动作执行前做统一门控检查（状态阻塞 -> 重复熔断 -> 高危分类）。
    pub fn evaluate_action(&mut self, action: &GateAction) -> GateDecision {
        if is_blocked_state(self.state) {
            return GateDecision::Block(format!(
                "session_blocked: session is currently {}",
                self.state.as_str()
            ));
        }
        if !action.acts_on_desktop() {
            return GateDecision::Allow;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let decision = classify_action(action, seq);
        if let GateDecision::Block(reason) = decision {
            return GateDecision::Block(reason);
        }
        if self.repeats.blocks(action) {
            return GateDecision::Block(
                "repeated_action_blocked: repeated identical desktop action blocked; take a new screenshot or try a different approach".to_string(),
            );
        }
        decision
    }

    /// 进入本地确认挂起状态。
    pub fn enter_review(&mut self, review_id: u64, summary: String, reason: String) {
        self.state = SessionState::Reviewing;
        self.pending_review = Some(PendingReview {
            review_id,
            summary,
            reason,
        });
    }

    /// 确认挂起的 Review（仅匹配 review_id 时生效）。
    pub fn confirm_review(&mut self, review_id: u64) -> Result<PendingReview, String> {
        match &self.pending_review {
            Some(pending) if pending.review_id == review_id => {
                let confirmed = self.pending_review.take().unwrap();
                self.state = SessionState::Running;
                Ok(confirmed)
            }
            Some(_) => Err("review_mismatch: review_id does not match pending review".to_string()),
            None => Err("review_missing: no review is currently pending".to_string()),
        }
    }

    /// 取消挂起的 Review 并暂停会话。
    pub fn cancel_review(&mut self, review_id: u64) -> Result<(), String> {
        match &self.pending_review {
            Some(pending) if pending.review_id == review_id => {
                self.pending_review = None;
                self.state = SessionState::Paused;
                Ok(())
            }
            Some(_) => Err("review_mismatch: review_id does not match pending review".to_string()),
            None => Ok(()),
        }
    }

    /// 暂停/终止并推进代际号，使旧异步任务自然失效。
    pub fn interrupt(&mut self, target: SessionState) {
        self.generation_id = self.generation_id.saturating_add(1);
        self.scene_revision = self.scene_revision.saturating_add(1);
        self.pending_review = None;
        self.repeats.reset();
        self.escape_tracker.reset();
        self.state = target;
    }

    /// 从暂停或终止恢复到 Ready。
    pub fn resume(&mut self) -> Result<(), String> {
        if self.state == SessionState::Reviewing {
            return Err("session_blocked: cannot resume while reviewing".to_string());
        }
        self.state = SessionState::Ready;
        self.repeats.reset();
        self.escape_tracker.reset();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click_px(x: i32, y: i32) -> GateAction {
        GateAction::ClickPoint {
            x,
            y,
            button: "left".to_string(),
            count: 1,
        }
    }

    #[test]
    fn repeat_guard_blocks_fourth_identical_or_nearby_click() {
        let mut guard = RepeatGuard::default();
        assert!(!guard.blocks(&click_px(100, 200)));
        assert!(!guard.blocks(&click_px(104, 203)));
        assert!(!guard.blocks(&click_px(108, 199)));
        assert!(guard.blocks(&click_px(105, 200)));
    }

    #[test]
    fn repeat_guard_resets_when_action_differs() {
        let mut guard = RepeatGuard::default();
        for _ in 0..3 {
            assert!(!guard.blocks(&click_px(100, 200)));
        }
        assert!(!guard.blocks(&click_px(300, 200)));
        assert_eq!(guard.streak(), 1);
    }

    #[test]
    fn classify_detects_destructive_shell_and_ui_labels_in_en_and_zh() {
        assert!(matches!(
            classify_action(&GateAction::TypeText("rm -rf /tmp/foo".into()), 1),
            GateDecision::Review { .. }
        ));
        assert!(matches!(
            classify_action(
                &GateAction::ClickLabel {
                    label: "Delete account".into(),
                    button: "left".into(),
                    count: 1,
                },
                2
            ),
            GateDecision::Review { .. }
        ));
        assert!(matches!(
            classify_action(
                &GateAction::ClickLabel {
                    label: "清空回收站".into(),
                    button: "left".into(),
                    count: 1,
                },
                3
            ),
            GateDecision::Review { .. }
        ));
        assert!(matches!(
            classify_action(
                &GateAction::KeyChord {
                    chord: vec!["cmd".into(), "return".into()],
                },
                4
            ),
            GateDecision::Review { .. }
        ));
        assert_eq!(
            classify_action(
                &GateAction::KeyChord {
                    chord: vec!["cmd".into(), "c".into()],
                },
                5
            ),
            GateDecision::Allow
        );
    }

    #[test]
    fn double_escape_triggers_only_within_window() {
        let t0 = Instant::now();
        let mut tracker = DoubleEscapeTracker::new(Duration::from_millis(400));
        assert!(!tracker.register_escape(t0));
        assert!(tracker.register_escape(t0 + Duration::from_millis(250)));
        assert!(!tracker.register_escape(t0 + Duration::from_millis(300)));
        assert!(!tracker.register_escape(t0 + Duration::from_millis(900)));
    }

    #[test]
    fn frame_drift_allows_small_noise_and_blocks_large_change() {
        let before = vec![100u8, 100, 100, 255];
        let noisy = vec![106u8, 95, 100, 255];
        let changed = vec![120u8, 100, 100, 255];
        assert!(check_frame_drift((1, 1), &before, (1, 1), &noisy, 8).is_ok());
        assert!(check_frame_drift((1, 1), &before, (1, 1), &changed, 8).is_err());
        assert!(check_frame_drift((1, 1), &before, (2, 1), &noisy, 8).is_err());
    }

    #[test]
    fn envelope_validation_rejects_stale_observation_and_blocked_state() {
        let mut session = ControlSession::new("s1");
        session.note_observation();
        let env = session.current_envelope("cmd-1");
        assert!(session.validate_envelope(&env).is_ok());

        session.note_observation();
        assert!(session.validate_envelope(&env).is_err());

        let env2 = session.current_envelope("cmd-2");
        session.interrupt(SessionState::Paused);
        assert!(session.validate_envelope(&env2).is_err());
        assert!(session.resume().is_ok());
    }

    #[test]
    fn review_gate_requires_matching_id_and_cannot_resume_while_reviewing() {
        let mut session = ControlSession::new("s1");
        session.enter_review(42, "Delete file".into(), "destructive".into());
        assert!(session.resume().is_err());
        assert!(session.confirm_review(99).is_err());
        assert_eq!(session.confirm_review(42).unwrap().summary, "Delete file");
        assert_eq!(session.state, SessionState::Running);
    }

    #[test]
    fn deadband_detects_physical_pointer_takeover() {
        assert!(!exceeds_deadband(3.0, 4.0, DEFAULT_DEADBAND_PX));
        assert!(exceeds_deadband(6.0, 1.0, DEFAULT_DEADBAND_PX));
    }
}
