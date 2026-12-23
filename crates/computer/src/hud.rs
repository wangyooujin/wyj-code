//! 悬浮 HUD 覆盖层模型、顶部控制胶囊布局、画布标注与截图排除注册表。
//!
//! 参考 DeskDive 的 `overlay::{mod, layout, render}` 设计，复用 `wyj-code`
//! 现有依赖（零新增 GUI/渲染依赖）：
//! - 跨平台：[`OverlayShape`]（圆/框/箭头/标签）、[`PillLayout`]（含刘海屏
//!   `top_offset` 钳制与命中测试）、[`Overlay`] trait 与 [`NoopOverlay`]
//! - macOS/Windows：纯 Rust RGBA 画布标注渲染器（[`render_shapes_rgba`]）
//! - 截图排除：全局 [`register_excluded_window_id`] / [`excluded_window_ids`]
//!   注册表，供截屏路径自动排除 HUD 自身窗口。

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

/// 默认距屏幕顶部的 HUD 胶囊偏移（像素）。
pub const DEFAULT_TOP_OFFSET: u32 = 18;

/// 屏幕像素矩形。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        let right = self.x.saturating_add_unsigned(self.width);
        let bottom = self.y.saturating_add_unsigned(self.height);
        x >= self.x && x < right && y >= self.y && y < bottom
    }
}

/// 归一化坐标 `[0.0, 1.0]`。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NormPoint {
    pub x: f64,
    pub y: f64,
}

impl NormPoint {
    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && (0.0..=1.0).contains(&self.x)
            && (0.0..=1.0).contains(&self.y)
    }

    pub fn to_pixel(&self, bounds: Rect) -> (i32, i32) {
        (
            bounds.x + (self.x * f64::from(bounds.width)).round() as i32,
            bounds.y + (self.y * f64::from(bounds.height)).round() as i32,
        )
    }
}

/// HUD 标注画布上的几何图元。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayShape {
    Circle { center: NormPoint, radius_px: f64 },
    Box { bounds: Rect },
    Arrow { from: NormPoint, to: NormPoint },
    Label { at: NormPoint, text: String },
}

impl OverlayShape {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Circle { center, radius_px } => {
                center.is_valid() && radius_px.is_finite() && *radius_px > 0.0
            }
            Self::Box { bounds } => bounds.width > 0 && bounds.height > 0,
            Self::Arrow { from, to } => from.is_valid() && to.is_valid(),
            Self::Label { at, text } => at.is_valid() && !text.trim().is_empty(),
        }
    }
}

/// 破坏性动作确认提示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewPrompt {
    pub review_id: u64,
    pub summary: String,
    pub remaining_secs: u64,
}

/// 顶部控制胶囊状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PillState {
    Ready,
    Running,
    Paused,
    Reviewing(ReviewPrompt),
    Terminated,
}

impl PillState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::Running => "Running",
            Self::Paused => "Paused",
            Self::Reviewing(_) => "Reviewing",
            Self::Terminated => "Stopped",
        }
    }
}

/// 单帧 HUD 场景描述。
#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    pub revision: u64,
    pub bounds: Rect,
    pub shapes: Vec<OverlayShape>,
    pub pill: PillState,
}

/// HUD 用户点击事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayEvent {
    StopClicked,
    ConfirmClicked(u64),
    CancelClicked(u64),
    ResumeClicked,
}

/// 顶部悬浮胶囊布局与按钮命中区（坐标与渲染共享同一份几何计算）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PillLayout {
    pub bounds: Rect,
    pub orb: Rect,
    pub stop: Option<Rect>,
    pub resume: Option<Rect>,
    pub confirm: Option<Rect>,
    pub cancel: Option<Rect>,
    pub status: Rect,
}

impl PillLayout {
    pub fn new(scene: &Scene, host: Rect) -> Self {
        Self::with_top_offset(scene, host, DEFAULT_TOP_OFFSET)
    }

    /// 将胶囊停靠在目标显示器顶部 `top_offset` 像素处（自动钳制在显示器内部，
    /// 避免在多屏非对称布局或刘海屏上落到死区或被摄像头遮挡）。
    pub fn with_top_offset(scene: &Scene, host: Rect, top_offset: u32) -> Self {
        let paused = scene.pill == PillState::Paused;
        let review = matches!(scene.pill, PillState::Reviewing(_));
        let stopped = scene.pill == PillState::Terminated;
        let width = match &scene.pill {
            PillState::Reviewing(_) => 656,
            PillState::Paused => 420,
            PillState::Terminated => 148,
            _ => 320,
        }
        .min(host.width);
        let stacked = !stopped && (width < 300 || ((review || paused) && width < 520));
        let height = match (review, stacked) {
            (true, true) => 120,
            (true, false) => 76,
            (false, true) => 98,
            (false, false) => 56,
        };
        let bounds = Rect {
            x: host.x.saturating_add_unsigned((host.width - width) / 2),
            y: host
                .y
                .saturating_add_unsigned(top_offset.min(host.height.saturating_sub(height))),
            width,
            height,
        };

        let mut edge = width as i32 - 10;
        let mut control = |w: i32| {
            edge -= w;
            let rect = Rect {
                x: edge,
                y: if stacked {
                    height as i32 - 46
                } else {
                    (height as i32 - 36) / 2
                },
                width: w as u32,
                height: 36,
            };
            edge -= 8;
            rect
        };
        let stop = (!stopped).then(|| control(76));
        let cancel = review.then(|| control(74));
        let confirm = review.then(|| control(88));
        let resume = paused.then(|| control(84));
        let orb = Rect {
            x: 8,
            y: if stacked {
                if review {
                    19
                } else {
                    8
                }
            } else {
                (height as i32 - 36) / 2
            },
            width: 32,
            height: 36,
        };
        let status = Rect {
            x: 44,
            y: 0,
            width: if stacked {
                width.saturating_sub(54)
            } else {
                (edge - 44).max(0) as u32
            },
            height: if stacked { 52 } else { height },
        };
        Self {
            bounds,
            orb,
            stop,
            resume,
            confirm,
            cancel,
            status,
        }
    }

    /// 局部坐标（相对于胶囊左上角）的点击命中测试。
    pub fn hit_test(&self, state: &PillState, x: i32, y: i32) -> Option<OverlayEvent> {
        if x < 0 || y < 0 || x as u32 >= self.bounds.width || y as u32 >= self.bounds.height {
            return None;
        }
        let hit = |r: Option<Rect>| r.is_some_and(|rect| rect.contains(x, y));
        if hit(self.stop) {
            return Some(OverlayEvent::StopClicked);
        }
        if let PillState::Reviewing(prompt) = state {
            if hit(self.cancel) {
                return Some(OverlayEvent::CancelClicked(prompt.review_id));
            }
            if hit(self.confirm) {
                return Some(OverlayEvent::ConfirmClicked(prompt.review_id));
            }
            return None;
        }
        if hit(self.resume) || (self.orb.contains(x, y) && *state == PillState::Paused) {
            return Some(OverlayEvent::ResumeClicked);
        }
        None
    }
}

/// HUD 抽象接口：允许在 headless / 测试 / 原生窗口后端之间无缝切换。
pub trait Overlay: Send + Sync {
    fn present(&self, scene: Scene) -> Result<(), String>;
    fn set_visible(&self, visible: bool) -> Result<(), String>;
}

/// 空实现：用于 headless / 未启用原生窗口的会话。
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopOverlay;

impl Overlay for NoopOverlay {
    fn present(&self, _scene: Scene) -> Result<(), String> {
        Ok(())
    }

    fn set_visible(&self, _visible: bool) -> Result<(), String> {
        Ok(())
    }
}

/// 记录型实现：供单元测试与诊断面板读取最近一帧 HUD 场景。
#[derive(Debug, Default)]
pub struct RecordingOverlay {
    state: Mutex<(bool, Option<Scene>)>,
}

impl RecordingOverlay {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_scene(&self) -> Option<Scene> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .1
            .clone()
    }

    pub fn is_visible(&self) -> bool {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).0
    }
}

impl Overlay for RecordingOverlay {
    fn present(&self, scene: Scene) -> Result<(), String> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.0 = true;
        guard.1 = Some(scene);
        Ok(())
    }

    fn set_visible(&self, visible: bool) -> Result<(), String> {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).0 = visible;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 截图排除窗口 ID 注册表（参考 DeskDive `HUD` 全局窗口列表）
// ---------------------------------------------------------------------------

fn excluded_registry() -> &'static Mutex<BTreeSet<u32>> {
    static REGISTRY: OnceLock<Mutex<BTreeSet<u32>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeSet::new()))
}

/// 注册一个应在截图时被自动排除的 HUD 窗口 ID（macOS `CGWindowID`）。
pub fn register_excluded_window_id(window_id: u32) {
    if window_id != 0 {
        excluded_registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(window_id);
    }
}

/// 取消注册一个 HUD 窗口 ID。
pub fn unregister_excluded_window_id(window_id: u32) {
    excluded_registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&window_id);
}

/// 返回当前所有需在截图中排除的 HUD 窗口 ID。
pub fn excluded_window_ids() -> Vec<u32> {
    excluded_registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .copied()
        .collect()
}

/// 检查指定窗口 ID 是否处于截图排除列表中。
pub fn is_excluded_window_id(window_id: u32) -> bool {
    excluded_registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(&window_id)
}

// ---------------------------------------------------------------------------
// 纯 Rust RGBA 画布标注渲染器（复用 `image`，零新增渲染库依赖）
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn render_shapes_rgba(img: &mut image::RgbaImage, bounds: Rect, shapes: &[OverlayShape]) {
    let accent = [0x3b, 0x82, 0xf6, 0xee]; // 亮蓝强调色
    let warn = [0xf5, 0x9e, 0x0b, 0xee]; // 琥珀警告色
    for shape in shapes {
        if !shape.is_valid() {
            continue;
        }
        match shape {
            OverlayShape::Circle { center, radius_px } => {
                let (cx, cy) = center.to_pixel(bounds);
                draw_circle(img, cx - bounds.x, cy - bounds.y, *radius_px, 2.5, accent);
            }
            OverlayShape::Box { bounds: rect } => {
                draw_rect_outline(
                    img,
                    rect.x - bounds.x,
                    rect.y - bounds.y,
                    rect.width as i32,
                    rect.height as i32,
                    3,
                    accent,
                );
            }
            OverlayShape::Arrow { from, to } => {
                let (x0, y0) = from.to_pixel(bounds);
                let (x1, y1) = to.to_pixel(bounds);
                draw_arrow(
                    img,
                    x0 - bounds.x,
                    y0 - bounds.y,
                    x1 - bounds.x,
                    y1 - bounds.y,
                    warn,
                );
            }
            OverlayShape::Label { at, .. } => {
                // 无额外字体依赖时，在标注锚点处绘制高亮圆点指示器
                let (px, py) = at.to_pixel(bounds);
                draw_filled_circle(img, px - bounds.x, py - bounds.y, 5.0, warn);
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn blend_pixel(img: &mut image::RgbaImage, x: i32, y: i32, rgba: [u8; 4]) {
    let (w, h) = (img.width() as i32, img.height() as i32);
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    let dst = img.get_pixel_mut(x as u32, y as u32);
    let sa = f32::from(rgba[3]) / 255.0;
    let da = f32::from(dst[3]) / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= f32::EPSILON {
        *dst = image::Rgba([0, 0, 0, 0]);
        return;
    }
    let inv = 1.0 - sa;
    dst[0] = ((f32::from(rgba[0]) * sa + f32::from(dst[0]) * da * inv) / out_a)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[1] = ((f32::from(rgba[1]) * sa + f32::from(dst[1]) * da * inv) / out_a)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[2] = ((f32::from(rgba[2]) * sa + f32::from(dst[2]) * da * inv) / out_a)
        .round()
        .clamp(0.0, 255.0) as u8;
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// 渲染顶部悬浮控制胶囊为直通 RGBA 位图（背景透明，按钮位置与 [`PillLayout`] 完全对齐）。
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn render_pill_rgba(scene: &Scene, layout: &PillLayout) -> image::RgbaImage {
    let w = layout.bounds.width.max(1);
    let h = layout.bounds.height.max(1);
    let mut img = image::RgbaImage::new(w, h);

    // 胶囊主体：半透明深色底 + 柔白描边
    let radius = (h.min(w) as f64 * 0.5).min(24.0);
    draw_rounded_rect_filled(
        &mut img,
        0,
        0,
        w as i32,
        h as i32,
        radius,
        [0x11, 0x18, 0x27, 0xdc],
    );
    draw_rounded_rect_outline(
        &mut img,
        0,
        0,
        w as i32,
        h as i32,
        radius,
        1.5,
        [0xff, 0xff, 0xff, 0x40],
    );

    // 状态灯珠
    let orb_color = match scene.pill {
        PillState::Ready => [0x22, 0xc5, 0x5e, 0xff],
        PillState::Running => [0x3b, 0x82, 0xf6, 0xff],
        PillState::Paused => [0xf5, 0x9e, 0x0b, 0xff],
        PillState::Reviewing(_) => [0xf9, 0x73, 0x16, 0xff],
        PillState::Terminated => [0xef, 0x44, 0x44, 0xff],
    };
    let orb_cx = layout.orb.x + (layout.orb.width as i32) / 2;
    let orb_cy = layout.orb.y + (layout.orb.height as i32) / 2;
    draw_filled_circle(&mut img, orb_cx, orb_cy, 7.0, orb_color);
    draw_circle(&mut img, orb_cx, orb_cy, 8.5, 1.5, [0xff, 0xff, 0xff, 0x30]);

    // 控制按钮（与 PillLayout::hit_test 命中区严格一致）
    if let Some(r) = layout.stop {
        draw_button(
            &mut img,
            r,
            [0xdc, 0x26, 0x26, 0xe8],
            [0xff, 0xff, 0xff, 0x30],
        );
    }
    if let Some(r) = layout.resume {
        draw_button(
            &mut img,
            r,
            [0x10, 0xb9, 0x81, 0xe8],
            [0xff, 0xff, 0xff, 0x30],
        );
    }
    if let Some(r) = layout.confirm {
        draw_button(
            &mut img,
            r,
            [0x25, 0x63, 0xeb, 0xe8],
            [0xff, 0xff, 0xff, 0x30],
        );
    }
    if let Some(r) = layout.cancel {
        draw_button(
            &mut img,
            r,
            [0x4b, 0x55, 0x63, 0xe8],
            [0xff, 0xff, 0xff, 0x30],
        );
    }

    // 状态文字区域占位指示条（无额外字体库依赖时保持轻量可读）
    let bar_h = 8i32;
    let bar_w = layout.status.width.min(96) as i32;
    if bar_w > 12 {
        let bar_x = layout.status.x + 2;
        let bar_y = layout.status.y + (layout.status.height as i32 - bar_h) / 2;
        draw_rounded_rect_filled(
            &mut img,
            bar_x,
            bar_y,
            bar_w,
            bar_h,
            4.0,
            [0xe5, 0xe7, 0xeb, 0xb0],
        );
    }

    img
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn draw_button(img: &mut image::RgbaImage, r: Rect, fill: [u8; 4], border: [u8; 4]) {
    let rad = 8.0f64;
    draw_rounded_rect_filled(img, r.x, r.y, r.width as i32, r.height as i32, rad, fill);
    draw_rounded_rect_outline(
        img,
        r.x,
        r.y,
        r.width as i32,
        r.height as i32,
        rad,
        1.0,
        border,
    );
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn rounded_rect_sdf(px: f64, py: f64, x: f64, y: f64, w: f64, h: f64, r: f64) -> f64 {
    let hw = w * 0.5;
    let hh = h * 0.5;
    let rad = r.min(hw).min(hh).max(0.0);
    let qx = (px - (x + hw)).abs() - (hw - rad);
    let qy = (py - (y + hh)).abs() - (hh - rad);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    outside + inside - rad
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn draw_rounded_rect_filled(
    img: &mut image::RgbaImage,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    r: f64,
    rgba: [u8; 4],
) {
    for py in y..y + h {
        for px in x..x + w {
            let d = rounded_rect_sdf(
                f64::from(px) + 0.5,
                f64::from(py) + 0.5,
                f64::from(x),
                f64::from(y),
                f64::from(w),
                f64::from(h),
                r,
            );
            if d <= 0.0 {
                blend_pixel(img, px, py, rgba);
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[allow(clippy::too_many_arguments)]
fn draw_rounded_rect_outline(
    img: &mut image::RgbaImage,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    r: f64,
    thickness: f64,
    rgba: [u8; 4],
) {
    for py in y..y + h {
        for px in x..x + w {
            let d = rounded_rect_sdf(
                f64::from(px) + 0.5,
                f64::from(py) + 0.5,
                f64::from(x),
                f64::from(y),
                f64::from(w),
                f64::from(h),
                r,
            );
            if d <= 0.0 && d >= -thickness {
                blend_pixel(img, px, py, rgba);
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn draw_filled_circle(img: &mut image::RgbaImage, cx: i32, cy: i32, radius: f64, rgba: [u8; 4]) {
    let r = radius.ceil() as i32;
    let r2 = radius * radius;
    for dy in -r..=r {
        for dx in -r..=r {
            if f64::from(dx * dx + dy * dy) <= r2 {
                blend_pixel(img, cx + dx, cy + dy, rgba);
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn draw_circle(
    img: &mut image::RgbaImage,
    cx: i32,
    cy: i32,
    radius: f64,
    thickness: f64,
    rgba: [u8; 4],
) {
    let outer = radius + thickness * 0.5;
    let inner = (radius - thickness * 0.5).max(0.0);
    let r = outer.ceil() as i32;
    let outer2 = outer * outer;
    let inner2 = inner * inner;
    for dy in -r..=r {
        for dx in -r..=r {
            let d2 = f64::from(dx * dx + dy * dy);
            if d2 <= outer2 && d2 >= inner2 {
                blend_pixel(img, cx + dx, cy + dy, rgba);
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn draw_rect_outline(
    img: &mut image::RgbaImage,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    thickness: i32,
    rgba: [u8; 4],
) {
    for t in 0..thickness.max(1) {
        for px in x..x + width {
            blend_pixel(img, px, y + t, rgba);
            blend_pixel(img, px, y + height - 1 - t, rgba);
        }
        for py in y..y + height {
            blend_pixel(img, x + t, py, rgba);
            blend_pixel(img, x + width - 1 - t, py, rgba);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn draw_line(img: &mut image::RgbaImage, x0: i32, y0: i32, x1: i32, y1: i32, rgba: [u8; 4]) {
    let dx = (x1 - x0).abs();
    let dy = (y1 - y0).abs();
    let steps = dx.max(dy).max(1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let px = (f64::from(x0) + f64::from(x1 - x0) * t).round() as i32;
        let py = (f64::from(y0) + f64::from(y1 - y0) * t).round() as i32;
        draw_filled_circle(img, px, py, 1.5, rgba);
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn draw_arrow(img: &mut image::RgbaImage, x0: i32, y0: i32, x1: i32, y1: i32, rgba: [u8; 4]) {
    draw_line(img, x0, y0, x1, y1, rgba);
    let angle = f64::from(y1 - y0).atan2(f64::from(x1 - x0));
    let head_len = 14.0;
    for delta in [-0.45f64, 0.45f64] {
        let a = angle + std::f64::consts::PI + delta;
        let hx = (f64::from(x1) + head_len * a.cos()).round() as i32;
        let hy = (f64::from(y1) + head_len * a.sin()).round() as i32;
        draw_line(img, x1, y1, hx, hy, rgba);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_scene(pill: PillState) -> Scene {
        Scene {
            revision: 1,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1512,
                height: 982,
            },
            shapes: vec![],
            pill,
        }
    }

    #[test]
    fn pill_layout_clamps_top_offset_and_stays_on_host_display() {
        let host = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let layout = PillLayout::with_top_offset(&sample_scene(PillState::Ready), host, 72);
        assert_eq!(layout.bounds.y, 72);
        let clamped = PillLayout::with_top_offset(&sample_scene(PillState::Ready), host, 10_000);
        assert_eq!(clamped.bounds.y + clamped.bounds.height as i32, 1080);
    }

    #[test]
    fn pill_hit_test_routes_stop_confirm_cancel_and_resume() {
        let host = Rect {
            x: 0,
            y: 0,
            width: 1440,
            height: 900,
        };
        let review_state = PillState::Reviewing(ReviewPrompt {
            review_id: 7,
            summary: "Delete".into(),
            remaining_secs: 10,
        });
        let layout = PillLayout::new(&sample_scene(review_state.clone()), host);
        let confirm = layout.confirm.unwrap();
        assert_eq!(
            layout.hit_test(&review_state, confirm.x + 2, confirm.y + 2),
            Some(OverlayEvent::ConfirmClicked(7))
        );
        let cancel = layout.cancel.unwrap();
        assert_eq!(
            layout.hit_test(&review_state, cancel.x + 2, cancel.y + 2),
            Some(OverlayEvent::CancelClicked(7))
        );
        let stop = layout.stop.unwrap();
        assert_eq!(
            layout.hit_test(&review_state, stop.x + 2, stop.y + 2),
            Some(OverlayEvent::StopClicked)
        );
    }

    #[test]
    fn excluded_window_registry_tracks_hud_windows() {
        register_excluded_window_id(999_001);
        assert!(is_excluded_window_id(999_001));
        assert!(excluded_window_ids().contains(&999_001));
        unregister_excluded_window_id(999_001);
        assert!(!is_excluded_window_id(999_001));
    }

    #[test]
    fn overlay_shape_validation_rejects_invalid_geometry() {
        assert!(OverlayShape::Circle {
            center: NormPoint { x: 0.5, y: 0.5 },
            radius_px: 12.0,
        }
        .is_valid());
        assert!(!OverlayShape::Circle {
            center: NormPoint { x: 1.5, y: 0.5 },
            radius_px: 12.0,
        }
        .is_valid());
        assert!(!OverlayShape::Label {
            at: NormPoint { x: 0.1, y: 0.1 },
            text: "   ".into(),
        }
        .is_valid());
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn render_shapes_rgba_draws_visible_pixels() {
        let mut img = image::RgbaImage::new(100, 100);
        let bounds = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 100,
        };
        let shapes = vec![
            OverlayShape::Circle {
                center: NormPoint { x: 0.5, y: 0.5 },
                radius_px: 15.0,
            },
            OverlayShape::Box {
                bounds: Rect {
                    x: 10,
                    y: 10,
                    width: 20,
                    height: 20,
                },
            },
            OverlayShape::Arrow {
                from: NormPoint { x: 0.2, y: 0.2 },
                to: NormPoint { x: 0.8, y: 0.8 },
            },
        ];
        render_shapes_rgba(&mut img, bounds, &shapes);
        assert!(img.as_raw().iter().any(|&v| v != 0));
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn render_pill_rgba_keeps_corners_transparent_and_draws_controls() {
        let scene = sample_scene(PillState::Paused);
        let layout = PillLayout::new(&scene, scene.bounds);
        let img = render_pill_rgba(&scene, &layout);
        assert_eq!(img.width(), layout.bounds.width);
        assert_eq!(img.height(), layout.bounds.height);
        // 圆角外侧像素保持全透明
        assert_eq!(img.get_pixel(0, 0)[3], 0);
        // 中心灯珠区域应有不透明像素
        let ox = (layout.orb.x + layout.orb.width as i32 / 2) as u32;
        let oy = (layout.orb.y + layout.orb.height as i32 / 2) as u32;
        assert_eq!(img.get_pixel(ox, oy)[3], 255);
    }
}
