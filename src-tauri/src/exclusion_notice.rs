//! 科目排除提示的唯一宿主窗口。任何失败都不能改变捕获准入结果。
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{Manager, WebviewWindow, WebviewWindowBuilder, WebviewUrl};
use vault_core::ExcludedCourseNotice;
use crate::services::Services;

const LABEL: &str = "excluded-course-notice";
const DISPLAY_TIME: Duration = Duration::from_secs(5);
const LOAD_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug)]
struct WorkArea { left: i32, top: i32, right: i32, bottom: i32, dpi: u32 }
struct Session {
    notice: ExcludedCourseNotice,
    area: WorkArea,
    created: Instant,
    ready: bool,
    showing: bool,
    shown: Option<Instant>,
    closing: Option<Instant>,
}
impl Session {
    fn remaining(&self, now: Instant) -> Duration {
        match self.shown {
            Some(shown) => DISPLAY_TIME.saturating_sub(now.duration_since(shown)),
            None => LOAD_TIMEOUT.saturating_sub(now.duration_since(self.created)),
        }
    }
    fn can_show(&self, generation: u64, now: Instant) -> bool {
        self.notice.generation == generation && self.ready && self.closing.is_none()
            && self.shown.is_none() && !self.remaining(now).is_zero()
    }
}
#[derive(Default)]
pub struct NoticeHost { session: Mutex<Option<Session>> }

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoticePayload {
    generation: u64,
    subject_name: String,
    theme: String,
    hue: u32,
    scale_percent: u32,
}
fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis().min(u128::from(u64::MAX)) as u64
}
fn guard_window(window: &WebviewWindow) -> Result<u64, String> {
    if window.label() != LABEL { return Err("此命令仅供排除科目提示窗口调用".into()); }
    let url = window.url().map_err(|e| e.to_string())?;
    url.query_pairs().find(|(key, _)| key == "generation")
        .and_then(|(_, value)| value.parse().ok()).ok_or_else(|| "提示窗口缺少有效代次".into())
}
fn current_notice(app: &tauri::AppHandle, generation: u64) -> Result<ExcludedCourseNotice, String> {
    let services = app.state::<Services>();
    if services.stopping.load(std::sync::atomic::Ordering::Acquire) { return Err("应用正在退出".into()); }
    services.engine.excluded_notice_snapshot()?.notice
        .filter(|n| n.generation == generation).ok_or_else(|| "提示已失效".into())
}

#[tauri::command]
pub async fn excluded_notice_init(app: tauri::AppHandle, window: WebviewWindow) -> Result<NoticePayload, String> {
    let generation = guard_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let notice = current_notice(&app, generation)?;
        let host = app.state::<NoticeHost>();
        let session = host.session.lock().map_err(|_| "提示窗口状态锁不可用")?;
        if !session.as_ref().is_some_and(|s| s.notice.generation == generation && s.closing.is_none()) { return Err("提示已关闭".into()); }
        Ok(NoticePayload { generation, subject_name: notice.subject_name, theme: notice.theme, hue: notice.hue, scale_percent: notice.scale_percent })
    }).await.map_err(|e| e.to_string())?
}
#[tauri::command]
pub async fn excluded_notice_ready(app: tauri::AppHandle, window: WebviewWindow, generation: u64) -> Result<(), String> {
    if guard_window(&window)? != generation { return Err("提示代次不匹配".into()); }
    tauri::async_runtime::spawn_blocking(move || {
        current_notice(&app, generation)?;
        let host = app.state::<NoticeHost>();
        let mut state = host.session.lock().map_err(|_| "提示窗口状态锁不可用")?;
        let session = state.as_mut().filter(|s| s.notice.generation == generation && s.closing.is_none()).ok_or("提示已关闭")?;
        session.ready = true;
        drop(state);
        app.state::<Services>().engine.signal_excluded_notice();
        Ok(())
    }).await.map_err(|e| e.to_string())?
}
#[tauri::command]
pub async fn excluded_notice_confirm(app: tauri::AppHandle, window: WebviewWindow, generation: u64) -> Result<(), String> {
    if guard_window(&window)? != generation { return Err("提示代次不匹配".into()); }
    tauri::async_runtime::spawn_blocking(move || {
        // 确认只结束匹配代次；不改变暂停、排除或主窗口状态。
        app.state::<Services>().engine.finish_excluded_notice(generation)
    }).await.map_err(|e| e.to_string())?
}

fn diagnose(app: &tauri::AppHandle, generation: u64, error: &str) {
    // 无文件上下文，不以主窗/系统通知兜底，不因高频 I/O 重试本课次。
    eprintln!("排除课次提示未完成（代次 {generation}）：{error}");
    let _ = app.state::<Services>().engine.finish_excluded_notice(generation);
}
fn begin_close(app: &tauri::AppHandle, generation: u64) {
    let host = app.state::<NoticeHost>();
    let Ok(mut state) = host.session.lock() else { return; };
    let Some(session) = state.as_mut().filter(|s| s.notice.generation == generation) else { return; };
    session.closing = Some(Instant::now());
    drop(state);
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        let host = handle.state::<NoticeHost>();
        let matches = host.session.lock().map(|s| s.as_ref().is_some_and(|s| s.notice.generation == generation && s.closing.is_some())).unwrap_or(false);
        if matches && let Some(window) = handle.get_webview_window(LABEL) {
            let _ = window.hide();
            if let Err(error) = window.destroy() { eprintln!("销毁排除提示失败：{error}"); }
        }
        handle.state::<Services>().engine.signal_excluded_notice();
    }) { eprintln!("派发排除提示关闭失败：{error}"); }
}
fn create_window(app: &tauri::AppHandle, notice: ExcludedCourseNotice) -> Result<(), String> {
    let area = operation_work_area(notice.pointer_position)?;
    let generation = notice.generation;
    {
        let host = app.state::<NoticeHost>();
        let mut state = host.session.lock().map_err(|_| "提示窗口状态锁不可用")?;
        *state = Some(Session { notice, area, created: Instant::now(), ready: false, showing: false, shown: None, closing: None });
    }
    // 此函数仅从专用后台线程调用。Tauri 会派发窗口创建；不要在同步命令/主线程事件中 build Webview。
    let builder = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(format!("index.html?window={LABEL}&generation={generation}").into()))
        .title("CelesVault · 科目排除提示")
        .inner_size(420.0, 220.0)
        .visible(false).focused(false).focusable(true).decorations(false)
        .resizable(false).maximizable(false).minimizable(false)
        .always_on_top(true).skip_taskbar(true).shadow(true)
        .disable_drag_drop_handler().zoom_hotkeys_enabled(false);
    #[cfg(windows)]
    let builder = builder.drag_and_drop(false);
    let window = builder.build().map_err(|e| e.to_string())?;
    // rcWork 是物理坐标；先在隐藏状态切到目标屏，再按该屏 DPI 定位。
    window.set_position(tauri::PhysicalPosition::new(area.left, area.top)).map_err(|e| e.to_string())?;
    let handle = app.clone();
    let event_window = window.clone();
    window.on_window_event(move |event| match event {
        tauri::WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            // 系统快捷键与确定同样只消费这一次提示。
            let _ = event_window.hide();
            let _ = handle.state::<Services>().engine.finish_excluded_notice(generation);
        },
        tauri::WindowEvent::Destroyed => {
            let host = handle.state::<NoticeHost>();
            if let Ok(mut state) = host.session.lock() {
                if state.as_ref().is_some_and(|s| s.notice.generation == generation) { *state = None; }
            }
            let _ = handle.state::<Services>().engine.finish_excluded_notice(generation);
            handle.state::<Services>().engine.signal_excluded_notice();
        },
        _ => {},
    });
    Ok(())
}
fn show_ready(app: &tauri::AppHandle, generation: u64) {
    {
        let host = app.state::<NoticeHost>();
        let Ok(mut state) = host.session.lock() else { return; };
        let Some(session) = state.as_mut().filter(|s| s.notice.generation == generation && s.closing.is_none() && !s.showing && s.shown.is_none()) else { return; };
        session.showing = true;
    }
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        let result = (|| {
            let host = handle.state::<NoticeHost>();
            let (area, percent) = {
                let state = host.session.lock().map_err(|_| "提示窗口状态锁不可用")?;
                let session = state.as_ref().filter(|s| s.can_show(generation, Instant::now())).ok_or("提示已失效")?;
                (session.area, session.notice.scale_percent)
            };
            let window = handle.get_webview_window(LABEL).ok_or("提示窗口已销毁")?;
            window.set_zoom(f64::from(percent) / 100.0).map_err(|e| e.to_string())?;
            // 主线程队列和缩放均可能延迟，显示前重验；不持锁调用窗口 API。
            let notice = current_notice(&handle, generation)?;
            {
                let state = host.session.lock().map_err(|_| "提示窗口状态锁不可用")?;
                if !state.as_ref().is_some_and(|s| s.can_show(generation, Instant::now()) && s.notice == notice) {
                    return Err("提示已失效".into());
                }
            }
            show_without_activation(&window, area, percent)?;
            let shown = Instant::now();
            let mut state = host.session.lock().map_err(|_| "提示窗口状态锁不可用")?;
            if let Some(session) = state.as_mut().filter(|s| s.can_show(generation, shown)) {
                session.shown = Some(shown);
            } else {
                drop(state);
                let _ = window.hide();
                return Err("显示时提示已失效".into());
            }
            Ok::<_, String>(())
        })();
        if let Err(error) = result { diagnose(&handle, generation, &error); }
        handle.state::<Services>().engine.signal_excluded_notice();
    }) { diagnose(app, generation, &error.to_string()); }
}

pub fn start(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        let engine = app.state::<Services>().engine.clone();
        loop {
            let update = match engine.excluded_notice_snapshot() {
                Ok(update) => update,
                Err(error) => {
                    eprintln!("读取排除提示状态失败：{error}");
                    break;
                },
            };
            let stopping = update.shutdown || app.state::<Services>().stopping.load(std::sync::atomic::Ordering::Acquire);
            let desired = if stopping { None } else { update.notice };
            let mut close = None;
            let mut show = None;
            let mut create = None;
            let mut finish = None;
            let mut timeout = Duration::from_secs(3600);
            {
                let host = app.state::<NoticeHost>();
                let Ok(mut state) = host.session.lock() else { break; };
                // 等真正销毁后再复用固定 label，避免新旧页面握手与销毁回调混淆。
                if state.as_ref().is_some_and(|s| s.closing.is_some()) && app.get_webview_window(LABEL).is_none() { *state = None; }
                if let Some(session) = state.as_ref() {
                    let generation = session.notice.generation;
                    let now = Instant::now();
                    if let Some(closing) = session.closing {
                        // 正常销毁由回调唤醒；派发或销毁失败时只重试清理，不重新展示。
                        timeout = Duration::from_secs(1).saturating_sub(now.duration_since(closing));
                        if timeout.is_zero() { close = Some(generation); }
                    } else {
                        timeout = session.remaining(now);
                        if desired.as_ref() != Some(&session.notice) || timeout.is_zero() {
                            close = Some(generation);
                            finish = Some(generation);
                        } else if session.can_show(generation, now) && !session.showing {
                            show = Some(generation);
                        }
                    }
                } else { create = desired.clone(); }
            }
            if let Some(generation) = finish { let _ = engine.finish_excluded_notice(generation); }
            if let Some(generation) = close { begin_close(&app, generation); }
            if stopping { return; }
            if let Some(notice) = create {
                let generation = notice.generation;
                if let Err(error) = create_window(&app, notice) {
                    diagnose(&app, generation, &error);
                    // build 失败时不一定有 Destroyed 回调，清理无窗口的占位。
                    if app.get_webview_window(LABEL).is_none() {
                        if let Ok(mut state) = app.state::<NoticeHost>().session.lock() { *state = None; }
                    } else { begin_close(&app, generation); }
                }
                continue;
            }
            if let Some(generation) = show { show_ready(&app, generation); }
            if let Some(notice) = desired {
                timeout = timeout.min(Duration::from_millis(notice.end_unix_ms.saturating_sub(now_ms())));
            }
            // revision 与条件变量共同防止 ready/策略更新通知丢失；无活动时不轮询数据库。
            if let Err(error) = engine.wait_excluded_notice_change(update.revision, timeout.max(Duration::from_millis(1))) {
                eprintln!("等待排除提示变化失败：{error}");
                break;
            }
        }
        // 协调线程异常退出时，不能留下无人管理的置顶窗或待显示任务。
        let generation = app.state::<NoticeHost>().session.lock().unwrap_or_else(|e| e.into_inner())
            .take().map(|s| s.notice.generation);
        if let Some(window) = app.get_webview_window(LABEL) {
            let _ = window.hide();
            let _ = window.destroy();
        }
        if let Some(generation) = generation { let _ = engine.finish_excluded_notice(generation); }
    });
}

#[cfg(windows)]
fn operation_work_area(pointer: Option<(i32, i32)>) -> Result<WorkArea, String> {
    use windows_sys::Win32::{Foundation::POINT, Graphics::Gdi::*, UI::{WindowsAndMessaging::*, HiDpi::*}};
    unsafe {
        let mut point = POINT::default();
        if let Some((x, y)) = pointer { point.x = x; point.y = y; }
        let mut monitor = if pointer.is_some() { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) } else { std::ptr::null_mut() };
        if monitor.is_null() { monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY); }
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 { return Err("无法读取操作屏幕工作区".into()); }
        let mut dpi_x = 96; let mut dpi_y = 96;
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) < 0 { dpi_x = 96; }
        Ok(WorkArea { left: info.rcWork.left, top: info.rcWork.top, right: info.rcWork.right, bottom: info.rcWork.bottom, dpi: dpi_x.max(96) })
    }
}
fn geometry(area: WorkArea, percent: u32) -> (i32, i32, i32, i32) {
    let density = f64::from(area.dpi) / 96.0;
    let scale = density * f64::from(percent) / 100.0;
    let margin = (16.0 * density).round() as i32;
    let available_width = (area.right - area.left).max(1);
    let available_height = (area.bottom - area.top).max(1);
    let width = ((420.0 * scale).ceil() as i32).min((available_width - margin * 2).max(1));
    let height = ((220.0 * scale).ceil() as i32).min((available_height - margin * 2).max(1));
    let x = (area.right - margin - width).max(area.left);
    let y = (area.bottom - margin - height).max(area.top);
    (x, y, width, height)
}
#[cfg(windows)]
fn show_without_activation(window: &WebviewWindow, area: WorkArea, percent: u32) -> Result<(), String> {
    use windows_sys::Win32::{Foundation::{GetLastError, SetLastError}, UI::WindowsAndMessaging::*};
    let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as _;
    let (x, y, width, height) = geometry(area, percent);
    unsafe {
        // NOACTIVATE 防止自动展示取得前台；用户仍可点击 Webview 内的确认按钮。
        SetLastError(0);
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if style == 0 && GetLastError() != 0 { return Err("读取提示窗口样式失败".into()); }
        SetLastError(0);
        let previous = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_NOACTIVATE as isize);
        if previous == 0 && GetLastError() != 0 { return Err("设置提示窗口不激活样式失败".into()); }
        if SetWindowPos(hwnd, HWND_TOPMOST, x, y, width, height, SWP_NOACTIVATE | SWP_FRAMECHANGED) == 0 { return Err("定位提示窗口失败".into()); }
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        if IsWindowVisible(hwnd) == 0 { return Err("提示窗口未显示".into()); }
    }
    Ok(())
}
#[cfg(not(windows))]
fn operation_work_area(pointer: Option<(i32, i32)>) -> Result<WorkArea, String> { Err("独立科目提示仅支持 Windows".into()) }
#[cfg(not(windows))]
fn show_without_activation(_: &WebviewWindow, _: WorkArea, _: u32) -> Result<(), String> { Err("独立科目提示仅支持 Windows".into()) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_current_ready_session_can_show_and_display_time_starts_on_show() {
        let created = Instant::now();
        let mut session = Session {
            notice: ExcludedCourseNotice {
                generation: 2, course_id: "slot".into(), subject_name: "体育".into(),
                end_unix_ms: 0, theme: "customdark".into(), hue: 38, scale_percent: 100,
                pointer_position: None,
            },
            area: WorkArea { left: 0, top: 0, right: 800, bottom: 600, dpi: 96 },
            created, ready: false, showing: false, shown: None, closing: None,
        };
        assert!(!session.can_show(2, created));
        session.ready = true;
        let shown = created + LOAD_TIMEOUT - Duration::from_millis(1);
        assert!(!session.can_show(1, shown));
        assert!(session.can_show(2, shown));
        assert!(!session.can_show(2, created + LOAD_TIMEOUT));
        session.shown = Some(shown);
        assert!(!session.can_show(2, shown));
        assert_eq!(session.remaining(shown), Duration::from_secs(5));
        assert!(session.remaining(shown + DISPLAY_TIME).is_zero());
    }
    #[test]
    fn right_bottom_position_handles_negative_monitor_and_large_scale() {
        let area = WorkArea { left: -1920, top: -100, right: 0, bottom: 940, dpi: 144 };
        let (x, y, width, height) = geometry(area, 200);
        assert!(x >= area.left && y >= area.top);
        assert!(x + width <= area.right && y + height <= area.bottom);
        assert_eq!(area.right - (x + width), 24);
    }
    #[test]
    fn geometry_is_clamped_to_small_work_area() {
        let area = WorkArea { left: 0, top: 0, right: 300, bottom: 200, dpi: 96 };
        let (x, y, width, height) = geometry(area, 200);
        assert!(x >= 0 && y >= 0 && x + width <= 300 && y + height <= 200);
    }
}
