//! macOS 原生 `NSPanel` 悬浮控制胶囊窗口与标注画布（AppKit 主线程泵）。
//!
//! 参考 DeskDive 的 `src/overlay/macos.rs` 与 `src/overlay/macos/appkit.rs`：
//! - 直接通过 Objective-C runtime（`objc_msgSend`）链接系统 `AppKit` / `Foundation`，
//!   零新增 Cargo 依赖，也不扩大 `crates/computer/Cargo.toml` 里精简后的 `objc2-app-kit` features；
//! - 主线程泵 [`run_with_appkit`] 负责初始化 `NSApplication`（`NSApplicationActivationPolicyAccessory`），
//!   在独立工作线程运行业务逻辑，主线程循环处理 AppKit 事件与 HUD 渲染任务；
//! - 悬浮胶囊与透明画布均设置为 `NSWindowSharingNone`（`setSharingType: 0`），
//!   同时把 `windowNumber` 注册到 [`crate::hud::register_excluded_window_id`]，
//!   形成系统级 + 应用级双重截图排除。

use std::ffi::{c_char, c_void, CString};
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::hud::{
    register_excluded_window_id, render_pill_rgba, render_shapes_rgba,
    unregister_excluded_window_id, Overlay, OverlayEvent, PillLayout, PillState, Scene,
};

type Id = *mut c_void;
type Sel = *mut c_void;

#[cfg(target_arch = "aarch64")]
type ObjcBool = bool;
#[cfg(not(target_arch = "aarch64"))]
type ObjcBool = i8;

#[inline]
fn objc_bool(v: bool) -> ObjcBool {
    #[cfg(target_arch = "aarch64")]
    {
        v
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        if v {
            1
        } else {
            0
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ObjcPoint {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ObjcSize {
    pub width: f64,
    pub height: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ObjcRect {
    pub origin: ObjcPoint,
    pub size: ObjcSize,
}

impl ObjcRect {
    fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            origin: ObjcPoint { x, y },
            size: ObjcSize { width, height },
        }
    }
}

// AppKit 常量（保持与 Apple SDK 数值一致，无需引入额外 crate/feature）
const NS_APPLICATION_ACTIVATION_POLICY_ACCESSORY: isize = 1;
const NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL: usize = 1 << 7;
const NS_BACKING_STORE_BUFFERED: usize = 2;
const NS_STATUS_WINDOW_LEVEL: isize = 25;
const NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES: usize = 1;
const NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY: usize = 1 << 8;
const NS_WINDOW_SHARING_NONE: usize = 0;
const NS_IMAGE_SCALE_AXES_INDEPENDENTLY: isize = 1;
const NS_EVENT_TYPE_LEFT_MOUSE_DOWN: usize = 1;
const NS_EVENT_MASK_ANY: u64 = u64::MAX;

const PUMP_INTERVAL_SECS: f64 = 0.004;

#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[link(name = "Foundation", kind = "framework")]
extern "C" {}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    #[cfg(target_arch = "x86_64")]
    fn objc_msgSend_stret();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

extern "C" {
    fn pthread_main_np() -> i32;
}

unsafe fn cls(name: &str) -> Id {
    let c = CString::new(name).expect("class name has no interior NUL");
    objc_getClass(c.as_ptr())
}

unsafe fn sel(name: &str) -> Sel {
    let c = CString::new(name).expect("selector name has no interior NUL");
    sel_registerName(c.as_ptr())
}

// ---------------------------------------------------------------------------
// 精简 objc_msgSend 强类型封装
// ---------------------------------------------------------------------------

unsafe fn msg_id(obj: Id, s: Sel) -> Id {
    let f: unsafe extern "C" fn(Id, Sel) -> Id = mem::transmute(objc_msgSend as *const ());
    f(obj, s)
}

unsafe fn msg_id_usize(obj: Id, s: Sel, a: usize) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, usize) -> Id = mem::transmute(objc_msgSend as *const ());
    f(obj, s, a)
}

unsafe fn msg_id_cstr(obj: Id, s: Sel, a: *const c_char) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, *const c_char) -> Id =
        mem::transmute(objc_msgSend as *const ());
    f(obj, s, a)
}

unsafe fn msg_id_f64(obj: Id, s: Sel, a: f64) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, f64) -> Id = mem::transmute(objc_msgSend as *const ());
    f(obj, s, a)
}

unsafe fn msg_id_size(obj: Id, s: Sel, a: ObjcSize) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, ObjcSize) -> Id =
        mem::transmute(objc_msgSend as *const ());
    f(obj, s, a)
}

unsafe fn msg_id_rect(obj: Id, s: Sel, a: ObjcRect) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, ObjcRect) -> Id =
        mem::transmute(objc_msgSend as *const ());
    f(obj, s, a)
}

unsafe fn msg_void(obj: Id, s: Sel) {
    let f: unsafe extern "C" fn(Id, Sel) = mem::transmute(objc_msgSend as *const ());
    f(obj, s);
}

unsafe fn msg_void_id(obj: Id, s: Sel, a: Id) {
    let f: unsafe extern "C" fn(Id, Sel, Id) = mem::transmute(objc_msgSend as *const ());
    f(obj, s, a);
}

unsafe fn msg_void_bool(obj: Id, s: Sel, a: bool) {
    let f: unsafe extern "C" fn(Id, Sel, ObjcBool) = mem::transmute(objc_msgSend as *const ());
    f(obj, s, objc_bool(a));
}

unsafe fn msg_void_usize(obj: Id, s: Sel, a: usize) {
    let f: unsafe extern "C" fn(Id, Sel, usize) = mem::transmute(objc_msgSend as *const ());
    f(obj, s, a);
}

unsafe fn msg_void_isize(obj: Id, s: Sel, a: isize) {
    let f: unsafe extern "C" fn(Id, Sel, isize) = mem::transmute(objc_msgSend as *const ());
    f(obj, s, a);
}

unsafe fn msg_void_rect_bool(obj: Id, s: Sel, a: ObjcRect, b: bool) {
    let f: unsafe extern "C" fn(Id, Sel, ObjcRect, ObjcBool) =
        mem::transmute(objc_msgSend as *const ());
    f(obj, s, a, objc_bool(b));
}

unsafe fn msg_isize(obj: Id, s: Sel) -> isize {
    let f: unsafe extern "C" fn(Id, Sel) -> isize = mem::transmute(objc_msgSend as *const ());
    f(obj, s)
}

unsafe fn msg_usize(obj: Id, s: Sel) -> usize {
    let f: unsafe extern "C" fn(Id, Sel) -> usize = mem::transmute(objc_msgSend as *const ());
    f(obj, s)
}

unsafe fn msg_f64(obj: Id, s: Sel) -> f64 {
    let f: unsafe extern "C" fn(Id, Sel) -> f64 = mem::transmute(objc_msgSend as *const ());
    f(obj, s)
}

unsafe fn msg_ptr_u8(obj: Id, s: Sel) -> *mut u8 {
    let f: unsafe extern "C" fn(Id, Sel) -> *mut u8 = mem::transmute(objc_msgSend as *const ());
    f(obj, s)
}

unsafe fn msg_point(obj: Id, s: Sel) -> ObjcPoint {
    let f: unsafe extern "C" fn(Id, Sel) -> ObjcPoint = mem::transmute(objc_msgSend as *const ());
    f(obj, s)
}

unsafe fn msg_rect(obj: Id, s: Sel) -> ObjcRect {
    #[cfg(target_arch = "aarch64")]
    {
        let f: unsafe extern "C" fn(Id, Sel) -> ObjcRect =
            mem::transmute(objc_msgSend as *const ());
        f(obj, s)
    }
    #[cfg(target_arch = "x86_64")]
    {
        let mut out = ObjcRect::default();
        let f: unsafe extern "C" fn(*mut ObjcRect, Id, Sel) =
            mem::transmute(objc_msgSend_stret as *const ());
        f(&mut out, obj, s);
        out
    }
}

unsafe fn ns_string(text: &str) -> Id {
    let c = CString::new(text).expect("NSString input has no interior NUL");
    msg_id_cstr(cls("NSString"), sel("stringWithUTF8String:"), c.as_ptr())
}

// ---------------------------------------------------------------------------
// 纯 Rust 坐标系换算与像素预处理（便于无 AppKit 环境单元测试）
// ---------------------------------------------------------------------------

/// 将左上角原点的窗口 `top` 坐标转换为 AppKit 左下角原点的 `y` 坐标。
pub fn flip_y(primary_height: f64, top: f64, height: f64) -> f64 {
    primary_height - top - height
}

/// 将 AppKit 窗口内局部点坐标（左下角原点）转换为位图像素坐标（左上角原点）。
pub fn local_pixel(x: f64, y: f64, height: f64, scale: f64) -> (i32, i32) {
    let safe_scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (
        (x * safe_scale).floor() as i32,
        ((height - y) * safe_scale).floor() as i32,
    )
}

/// 由显示器 `frame` 顶边与 `visibleFrame` 顶边估算刘海/菜单栏高度。
pub fn top_inset_from_frames(frame_top: f64, visible_top: f64) -> u32 {
    (frame_top - visible_top).max(0.0).ceil() as u32
}

/// 将直通 RGBA 像素原地转换为预乘 Alpha（`NSBitmapImageRep` 默认格式）。
pub fn premultiply_rgba(raw: &mut [u8]) {
    for px in raw.chunks_exact_mut(4) {
        let a = u16::from(px[3]);
        px[0] = ((u16::from(px[0]) * a + 127) / 255) as u8;
        px[1] = ((u16::from(px[1]) * a + 127) / 255) as u8;
        px[2] = ((u16::from(px[2]) * a + 127) / 255) as u8;
    }
}

// ---------------------------------------------------------------------------
// NSPanel 悬浮窗口封装
// ---------------------------------------------------------------------------

struct Panel {
    window: Id,
    image_view: Id,
    window_id: u32,
    frame: ObjcRect,
}

impl Panel {
    unsafe fn new(interactive: bool, initial_frame: ObjcRect) -> Result<Self, String> {
        let panel_alloc = msg_id(cls("NSPanel"), sel("alloc"));
        if panel_alloc.is_null() {
            return Err("failed to allocate NSPanel".into());
        }
        let init_sel = sel("initWithContentRect:styleMask:backing:defer:");
        let init_fn: unsafe extern "C" fn(Id, Sel, ObjcRect, usize, usize, ObjcBool) -> Id =
            mem::transmute(objc_msgSend as *const ());
        let window = init_fn(
            panel_alloc,
            init_sel,
            initial_frame,
            NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL,
            NS_BACKING_STORE_BUFFERED,
            objc_bool(false),
        );
        if window.is_null() {
            return Err("NSPanel init returned nil".into());
        }

        msg_void_bool(window, sel("setReleasedWhenClosed:"), false);
        msg_void_bool(window, sel("setOpaque:"), false);
        let clear = msg_id(cls("NSColor"), sel("clearColor"));
        msg_void_id(window, sel("setBackgroundColor:"), clear);
        msg_void_bool(window, sel("setHasShadow:"), false);
        msg_void_bool(window, sel("setHidesOnDeactivate:"), false);
        msg_void_isize(window, sel("setLevel:"), NS_STATUS_WINDOW_LEVEL);
        msg_void_usize(
            window,
            sel("setCollectionBehavior:"),
            NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
                | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY,
        );
        // 关键：系统级截图排除（ScreenCaptureKit / Quartz 均忽略该窗口）
        msg_void_usize(window, sel("setSharingType:"), NS_WINDOW_SHARING_NONE);
        msg_void_bool(window, sel("setBecomesKeyOnlyIfNeeded:"), true);
        msg_void_bool(window, sel("setIgnoresMouseEvents:"), !interactive);

        let view_alloc = msg_id(cls("NSImageView"), sel("alloc"));
        let image_view = msg_id_rect(
            view_alloc,
            sel("initWithFrame:"),
            ObjcRect::new(
                0.0,
                0.0,
                initial_frame.size.width,
                initial_frame.size.height,
            ),
        );
        msg_void_isize(
            image_view,
            sel("setImageScaling:"),
            NS_IMAGE_SCALE_AXES_INDEPENDENTLY,
        );
        msg_void_id(window, sel("setContentView:"), image_view);
        msg_void(image_view, sel("release"));

        let num = msg_isize(window, sel("windowNumber"));
        let window_id = u32::try_from(num).unwrap_or(0);
        register_excluded_window_id(window_id);

        Ok(Self {
            window,
            image_view,
            window_id,
            frame: initial_frame,
        })
    }

    unsafe fn set_frame(&mut self, frame: ObjcRect) {
        self.frame = frame;
        msg_void_rect_bool(self.window, sel("setFrame:display:"), frame, false);
        msg_void_rect_bool(
            self.image_view,
            sel("setFrame:"),
            ObjcRect::new(0.0, 0.0, frame.size.width, frame.size.height),
            false,
        );
    }

    unsafe fn set_image(&self, img: &image::RgbaImage) {
        let width = img.width() as isize;
        let height = img.height() as isize;
        if width <= 0 || height <= 0 {
            return;
        }
        let mut premul = img.as_raw().clone();
        premultiply_rgba(&mut premul);
        let bytes_per_row = (width as usize) * 4;

        let rep_alloc = msg_id(cls("NSBitmapImageRep"), sel("alloc"));
        let init_sel = sel(
            "initWithBitmapDataPlanes:pixelsWide:pixelsHigh:bitsPerSample:samplesPerPixel:hasAlpha:isPlanar:colorSpaceName:bytesPerRow:bitsPerPixel:",
        );
        let init_fn: unsafe extern "C" fn(
            Id,
            Sel,
            *mut *mut u8,
            isize,
            isize,
            isize,
            isize,
            ObjcBool,
            ObjcBool,
            Id,
            isize,
            isize,
        ) -> Id = mem::transmute(objc_msgSend as *const ());
        let color_space = ns_string("NSDeviceRGBColorSpace");
        let rep = init_fn(
            rep_alloc,
            init_sel,
            ptr::null_mut(),
            width,
            height,
            8,
            4,
            objc_bool(true),
            objc_bool(false),
            color_space,
            bytes_per_row as isize,
            32,
        );
        if rep.is_null() {
            return;
        }
        let dst = msg_ptr_u8(rep, sel("bitmapData"));
        if !dst.is_null() {
            ptr::copy_nonoverlapping(premul.as_ptr(), dst, premul.len());
        }

        let ns_img_alloc = msg_id(cls("NSImage"), sel("alloc"));
        let ns_img = msg_id_size(
            ns_img_alloc,
            sel("initWithSize:"),
            ObjcSize {
                width: self.frame.size.width.max(1.0),
                height: self.frame.size.height.max(1.0),
            },
        );
        msg_void_id(ns_img, sel("addRepresentation:"), rep);
        msg_void_id(self.image_view, sel("setImage:"), ns_img);
        msg_void(rep, sel("release"));
        msg_void(ns_img, sel("release"));
    }

    unsafe fn show(&self) {
        register_excluded_window_id(self.window_id);
        msg_void(self.window, sel("orderFrontRegardless"));
    }

    unsafe fn hide(&self) {
        msg_void_id(self.window, sel("orderOut:"), ptr::null_mut());
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unregister_excluded_window_id(self.window_id);
        unsafe {
            if !self.window.is_null() {
                msg_void(self.window, sel("close"));
                msg_void(self.window, sel("release"));
                self.window = ptr::null_mut();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 窗口组状态（仅在主线程访问）
// ---------------------------------------------------------------------------

struct Windows {
    pill: Panel,
    canvas: Panel,
    visible: bool,
    last_layout: Option<PillLayout>,
    last_state: Option<PillState>,
}

impl Windows {
    unsafe fn new() -> Result<Self, String> {
        let pill = Panel::new(true, ObjcRect::new(0.0, 0.0, 320.0, 56.0))?;
        let canvas = Panel::new(false, ObjcRect::new(0.0, 0.0, 1.0, 1.0))?;
        Ok(Self {
            pill,
            canvas,
            visible: false,
            last_layout: None,
            last_state: None,
        })
    }

    unsafe fn primary_display_height(&self) -> f64 {
        let screens = msg_id(cls("NSScreen"), sel("screens"));
        if screens.is_null() || msg_usize(screens, sel("count")) == 0 {
            return 900.0;
        }
        let main = msg_id_usize(screens, sel("objectAtIndex:"), 0);
        if main.is_null() {
            return 900.0;
        }
        msg_rect(main, sel("frame")).size.height
    }

    unsafe fn present(&mut self, scene: &Scene) {
        let primary_h = self.primary_display_height();
        let layout = PillLayout::new(scene, scene.bounds);
        let pill_rect = ObjcRect::new(
            f64::from(layout.bounds.x),
            flip_y(
                primary_h,
                f64::from(layout.bounds.y),
                f64::from(layout.bounds.height),
            ),
            f64::from(layout.bounds.width),
            f64::from(layout.bounds.height),
        );
        self.pill.set_frame(pill_rect);
        let pill_img = render_pill_rgba(scene, &layout);
        self.pill.set_image(&pill_img);
        self.last_layout = Some(layout);
        self.last_state = Some(scene.pill.clone());
        self.pill.show();

        if scene.shapes.is_empty() {
            self.canvas.hide();
        } else {
            let canvas_rect = ObjcRect::new(
                f64::from(scene.bounds.x),
                flip_y(
                    primary_h,
                    f64::from(scene.bounds.y),
                    f64::from(scene.bounds.height),
                ),
                f64::from(scene.bounds.width),
                f64::from(scene.bounds.height),
            );
            self.canvas.set_frame(canvas_rect);
            let mut canvas_img =
                image::RgbaImage::new(scene.bounds.width.max(1), scene.bounds.height.max(1));
            render_shapes_rgba(&mut canvas_img, scene.bounds, &scene.shapes);
            self.canvas.set_image(&canvas_img);
            self.canvas.show();
        }
        self.visible = true;
    }

    unsafe fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        if visible {
            self.pill.show();
            if self.last_state.is_some() {
                // 标注画布按需在下次 present 时显示
            }
        } else {
            self.pill.hide();
            self.canvas.hide();
        }
    }

    unsafe fn handle_left_mouse_down(&self, event: Id) -> Option<OverlayEvent> {
        let win = msg_id(event, sel("window"));
        if win != self.pill.window {
            return None;
        }
        let layout = self.last_layout.as_ref()?;
        let state = self.last_state.as_ref()?;
        let loc = msg_point(event, sel("locationInWindow"));
        let scale = msg_f64(self.pill.window, sel("backingScaleFactor"));
        // PillLayout 与位图是 1:1 逻辑像素坐标
        let _ = scale;
        let (px, py) = local_pixel(loc.x, loc.y, self.pill.frame.size.height, 1.0);
        layout.hit_test(state, px, py)
    }
}

// ---------------------------------------------------------------------------
// 对外 Overlay 句柄与 AppKit 主线程泵
// ---------------------------------------------------------------------------

enum MainTask {
    Present(Scene),
    SetVisible(bool),
}

/// 连接到 AppKit 主线程泵的 macOS 原生悬浮控制胶囊 Overlay 句柄。
///
/// 实现 [`Overlay`] trait，可跨线程安全发送给工具层或控制会话。
#[derive(Clone)]
pub struct MacOverlay {
    tx: Option<Sender<MainTask>>,
    events: Arc<Mutex<Receiver<OverlayEvent>>>,
}

impl MacOverlay {
    /// 创建一个未连接主线程泵的占位句柄（所有操作返回可读错误）。
    pub fn detached() -> Self {
        let (_tx, rx) = mpsc::channel();
        Self {
            tx: None,
            events: Arc::new(Mutex::new(rx)),
        }
    }

    /// 非阻塞读取一条用户点击胶囊按钮产生的 [`OverlayEvent`]。
    pub fn poll_event(&self) -> Option<OverlayEvent> {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .try_recv()
            .ok()
    }

    /// 阻塞等待下一条 [`OverlayEvent`]（主线程泵退出后返回 `None`）。
    pub fn recv_event(&self) -> Option<OverlayEvent> {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .recv()
            .ok()
    }

    fn send(&self, task: MainTask) -> Result<(), String> {
        let Some(tx) = &self.tx else {
            return Err("macOS AppKit main-thread pump is not running".into());
        };
        tx.send(task)
            .map_err(|_| "macOS AppKit main-thread pump has stopped".into())
    }
}

impl Overlay for MacOverlay {
    fn present(&self, scene: Scene) -> Result<(), String> {
        self.send(MainTask::Present(scene))
    }

    fn set_visible(&self, visible: bool) -> Result<(), String> {
        self.send(MainTask::SetVisible(visible))
    }
}

/// 在进程主线程初始化 AppKit 事件泵，并在独立工作线程运行 `run`。
///
/// 必须从 macOS 进程主线程调用（`pthread_main_np() != 0`）。
/// 返回 `run` 的返回值；当 `run` 结束时自动关闭并清理悬浮窗口、注销截图排除 ID。
pub fn run_with_appkit<T, F>(run: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(MacOverlay) -> T + Send + 'static,
{
    unsafe {
        if pthread_main_np() == 0 {
            return Err("run_with_appkit must be called on the macOS main thread".into());
        }

        let setup_pool = objc_autoreleasePoolPush();
        let app = msg_id(cls("NSApplication"), sel("sharedApplication"));
        if app.is_null() {
            objc_autoreleasePoolPop(setup_pool);
            return Err("NSApplication.sharedApplication returned nil".into());
        }
        let set_policy_sel = sel("setActivationPolicy:");
        let set_policy_fn: unsafe extern "C" fn(Id, Sel, isize) -> ObjcBool =
            mem::transmute(objc_msgSend as *const ());
        let _ = set_policy_fn(
            app,
            set_policy_sel,
            NS_APPLICATION_ACTIVATION_POLICY_ACCESSORY,
        );
        msg_void(app, sel("finishLaunching"));

        let mut windows = match Windows::new() {
            Ok(w) => w,
            Err(e) => {
                objc_autoreleasePoolPop(setup_pool);
                return Err(e);
            }
        };
        let default_mode = ns_string("kCFRunLoopDefaultMode");
        objc_autoreleasePoolPop(setup_pool);

        let (task_tx, task_rx) = mpsc::channel::<MainTask>();
        let (event_tx, event_rx) = mpsc::channel::<OverlayEvent>();
        let overlay = MacOverlay {
            tx: Some(task_tx),
            events: Arc::new(Mutex::new(event_rx)),
        };

        let done = Arc::new(AtomicBool::new(false));
        let done_worker = Arc::clone(&done);
        let worker = thread::spawn(move || {
            let result = run(overlay);
            done_worker.store(true, Ordering::Release);
            result
        });

        let next_event_sel = sel("nextEventMatchingMask:untilDate:inMode:dequeue:");
        let next_event_fn: unsafe extern "C" fn(Id, Sel, u64, Id, Id, ObjcBool) -> Id =
            mem::transmute(objc_msgSend as *const ());

        while !done.load(Ordering::Acquire) {
            let pool = objc_autoreleasePoolPush();

            while let Ok(task) = task_rx.try_recv() {
                match task {
                    MainTask::Present(scene) => windows.present(&scene),
                    MainTask::SetVisible(visible) => windows.set_visible(visible),
                }
            }

            let until = msg_id_f64(
                cls("NSDate"),
                sel("dateWithTimeIntervalSinceNow:"),
                PUMP_INTERVAL_SECS,
            );
            let event = next_event_fn(
                app,
                next_event_sel,
                NS_EVENT_MASK_ANY,
                until,
                default_mode,
                objc_bool(true),
            );
            if !event.is_null() {
                let event_type = msg_usize(event, sel("type"));
                if event_type == NS_EVENT_TYPE_LEFT_MOUSE_DOWN {
                    if let Some(overlay_event) = windows.handle_left_mouse_down(event) {
                        let _ = event_tx.send(overlay_event);
                        objc_autoreleasePoolPop(pool);
                        continue;
                    }
                }
                msg_void_id(app, sel("sendEvent:"), event);
            }

            objc_autoreleasePoolPop(pool);
            thread::yield_now();
        }

        // 显式析构窗口以注销 excluded_window_ids
        drop(windows);
        drop(event_tx);
        let result = worker
            .join()
            .map_err(|_| "worker thread panicked during run_with_appkit".to_string())?;
        // 避免空闲等待残余引用
        let _ = Duration::from_millis(0);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud::Rect;

    #[test]
    fn flip_y_converts_top_origin_to_appkit_bottom_origin() {
        assert_eq!(flip_y(982.0, 18.0, 56.0), 908.0);
        assert_eq!(flip_y(1080.0, 0.0, 1080.0), 0.0);
    }

    #[test]
    fn local_pixel_inverts_y_and_applies_scale() {
        assert_eq!(local_pixel(10.0, 10.0, 56.0, 1.0), (10, 46));
        assert_eq!(local_pixel(10.0, 10.0, 56.0, 2.0), (20, 92));
        // 非法 scale 自动回退到 1.0
        assert_eq!(local_pixel(5.0, 6.0, 56.0, 0.0), (5, 50));
    }

    #[test]
    fn top_inset_from_frames_handles_notch_and_no_notch() {
        assert_eq!(top_inset_from_frames(982.0, 944.0), 38);
        assert_eq!(top_inset_from_frames(900.0, 900.0), 0);
        assert_eq!(top_inset_from_frames(900.0, 920.0), 0);
    }

    #[test]
    fn premultiply_rgba_scales_rgb_by_alpha() {
        let mut raw = vec![200, 100, 50, 128, 255, 0, 0, 0, 100, 150, 200, 255];
        premultiply_rgba(&mut raw);
        assert_eq!(&raw[0..4], &[100, 50, 25, 128]);
        assert_eq!(&raw[4..8], &[0, 0, 0, 0]);
        assert_eq!(&raw[8..12], &[100, 150, 200, 255]);
    }

    #[test]
    fn detached_overlay_returns_readable_error() {
        let overlay = MacOverlay::detached();
        let scene = Scene {
            revision: 1,
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1440,
                height: 900,
            },
            shapes: vec![],
            pill: PillState::Ready,
        };
        assert!(overlay.present(scene).is_err());
        assert!(overlay.set_visible(false).is_err());
        assert!(overlay.poll_event().is_none());
    }
}
