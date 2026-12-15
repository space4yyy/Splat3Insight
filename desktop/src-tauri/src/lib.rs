use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Local;
use serde::{Deserialize, Serialize};
use splat3_widget_core::{
    history::{HistoryError, HistoryErrorKind, HistorySyncSummary, XSettlementCheck},
    nintendo_auth::{
        begin_login, exchange_session_token_with_proxy, refresh_identity_with_proxy, LoginAttempt,
        NintendoIdentity, NintendoIdentityError,
    },
    overlay::{OverlayMatchCategory, OverlayState},
    splatnet_auth::{exchange_splatnet_tokens, SplatNetAuthConfig, NXAPI_F_GENERATION_URL},
    AccountMetadata, AccountRegistry, AccountSecret, CachedSecretStore, FileSecretStore,
    SecretStore,
};
#[cfg(not(target_os = "macos"))]
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, Monitor, PhysicalPosition, RunEvent, State,
    WebviewWindow,
};
use tauri_plugin_autostart::ManagerExt as AutostartManagerExt;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::watch;

mod app_update;
mod auth_notifications;
pub(crate) mod dashboard_store;
pub(crate) mod history_store;
pub(crate) mod image_cache;
pub(crate) mod overlay_server;
mod sync_orchestrator;
mod sync_schedule;

type Registry = AccountRegistry<CachedSecretStore<FileSecretStore>>;

const AUTOSTART_APP_NAME: &str = "Splat3Insight";

struct AppState {
    registry: Arc<Mutex<Registry>>,
    login_attempt: Mutex<Option<PendingLogin>>,
    auth_log_path: PathBuf,
    history_dir: PathBuf,
    preferences_path: PathBuf,
    window_mode: Mutex<String>,
    network_proxy: Arc<RwLock<NetworkProxySettings>>,
    sync_runtime: Arc<SyncRuntime>,
    sync_trigger: Arc<sync_schedule::SyncTrigger>,
    overlay_service: overlay_server::OverlayServiceController,
    /// OBS 击倒数量卡片显示的鲑鱼，和 OBS 服务共用同一份。
    obs_defeat_selection: overlay_server::DefeatSelection,
}

/// 已经打开登录页、等待粘贴“选择此人”链接的 Nintendo 登录。
struct PendingLogin {
    attempt: LoginAttempt,
    /// 重新登录的账号；添加账号时为 None。
    relogin_account_id: Option<String>,
}

/// 窗口位置、数据导出位置等应用设置。旧版本存过的其他字段（如已去掉的“保留程序坞图标”）读取时忽略。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct AppPreferences {
    window_placement: Option<SavedWindowPlacement>,
    simple_window_placement: Option<SavedWindowPlacement>,
    /// 界面模式（`"standard"` 或 `"simple"`）；未选择过时为 None。
    app_mode: Option<String>,
    /// 用户选的数据导出文件夹；没选过时导出到系统的下载文件夹。
    export_directory: Option<PathBuf>,
    network_proxy: NetworkProxySettings,
    /// OBS 击倒数量卡片显示哪些鲑鱼（`enemies:4`、`bosses:23` 这样的键）；没选过时为 None，全部显示。
    obs_defeat_counts_show: Option<Vec<String>>,
}

/// 自定义网络代理。代理 URL 不允许包含用户名或密码，因此可以安全地保存在偏好设置文件里。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct NetworkProxySettings {
    enabled: bool,
    address: String,
}

impl NetworkProxySettings {
    fn effective_address(&self) -> Option<&str> {
        self.enabled.then_some(self.address.as_str())
    }
}

fn normalize_network_proxy_settings(
    mut settings: NetworkProxySettings,
) -> Result<NetworkProxySettings, String> {
    if settings.enabled || !settings.address.trim().is_empty() {
        settings.address = splat3_widget_core::network::validate_proxy_address(&settings.address)?;
    } else {
        settings.address.clear();
    }
    Ok(settings)
}

fn current_proxy_address(
    settings: &RwLock<NetworkProxySettings>,
) -> Result<Option<String>, String> {
    let settings = settings
        .read()
        .map_err(|_| "network proxy settings are locked")?;
    Ok(settings.effective_address().map(ToOwned::to_owned))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct SavedDisplay {
    name: Option<String>,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct SavedWindowPlacement {
    display: Option<SavedDisplay>,
    offset_x: f64,
    offset_y: f64,
    width: f64,
    height: f64,
    #[serde(default)]
    maximized: bool,
}

fn load_app_preferences(path: &Path) -> Result<AppPreferences, String> {
    match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|error| format!("读取应用设置失败：{error}"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(AppPreferences::default()),
        Err(error) => Err(format!("读取应用设置失败：{error}")),
    }
}

fn store_app_preferences(path: &Path, preferences: &AppPreferences) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| "应用设置路径无效".to_owned())?;
    fs::create_dir_all(parent).map_err(|error| format!("创建应用设置目录失败：{error}"))?;

    let temporary_path = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let bytes = serde_json::to_vec_pretty(preferences)
        .map_err(|error| format!("序列化应用设置失败：{error}"))?;
    fs::write(&temporary_path, bytes).map_err(|error| format!("写入应用设置失败：{error}"))?;
    if let Err(error) = fs::rename(&temporary_path, path) {
        let _ = fs::remove_file(&temporary_path);
        return Err(format!("保存应用设置失败：{error}"));
    }

    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn should_show_main_window_on_reopen(has_visible_windows: bool) -> bool {
    !has_visible_windows
}

const DEFAULT_WINDOW_WIDTH: f64 = 1240.0;
const DEFAULT_WINDOW_HEIGHT: f64 = 800.0;
const MIN_WINDOW_WIDTH: f64 = 520.0;
const MIN_WINDOW_HEIGHT: f64 = 560.0;

const SIMPLE_WINDOW_WIDTH: f64 = 660.0;
const SIMPLE_WINDOW_HEIGHT: f64 = 500.0;
const SIMPLE_MIN_WINDOW_WIDTH: f64 = 600.0;
const SIMPLE_MIN_WINDOW_HEIGHT: f64 = 480.0;

fn normalize_app_mode(mode: &str) -> &'static str {
    if mode == "simple" {
        "simple"
    } else {
        "standard"
    }
}

/// Logical window size to restore. Sizes saved by the old compact window are
/// smaller than the dashboard minimum, so they fall back to the default.
fn restored_window_size(saved: Option<(f64, f64)>, work_area: (f64, f64)) -> (f64, f64) {
    let (width, height) = saved
        .filter(|(width, height)| *width >= MIN_WINDOW_WIDTH && *height >= MIN_WINDOW_HEIGHT)
        .unwrap_or((DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT));
    (width.min(work_area.0), height.min(work_area.1))
}

fn restored_simple_window_size(saved: Option<(f64, f64)>, work_area: (f64, f64)) -> (f64, f64) {
    let (width, height) = saved
        .filter(|(width, height)| {
            *width >= SIMPLE_MIN_WINDOW_WIDTH && *height >= SIMPLE_MIN_WINDOW_HEIGHT
        })
        .unwrap_or((SIMPLE_WINDOW_WIDTH, SIMPLE_WINDOW_HEIGHT));
    (width.min(work_area.0), height.min(work_area.1))
}

fn saved_display_from_monitor(monitor: &Monitor) -> SavedDisplay {
    SavedDisplay {
        name: monitor.name().cloned(),
        x: monitor.position().x,
        y: monitor.position().y,
        width: monitor.size().width,
        height: monitor.size().height,
    }
}

fn display_match_score(saved: &SavedDisplay, candidate: &SavedDisplay) -> Option<(i64, u64)> {
    if saved.name.is_some() && saved.name != candidate.name {
        return None;
    }

    let position_distance = (i64::from(saved.x) - i64::from(candidate.x)).abs()
        + (i64::from(saved.y) - i64::from(candidate.y)).abs();
    let resolution_distance = u64::from(saved.width.abs_diff(candidate.width))
        + u64::from(saved.height.abs_diff(candidate.height));
    Some((position_distance, resolution_distance))
}

fn choose_saved_display(saved: &SavedDisplay, candidates: &[SavedDisplay]) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .filter_map(|(index, candidate)| {
            display_match_score(saved, candidate).map(|score| (index, score))
        })
        .min_by_key(|(_, score)| *score)
        .map(|(index, _)| index)
}

fn capture_window_placement(window: &WebviewWindow) -> Result<SavedWindowPlacement, String> {
    let position = window
        .outer_position()
        .map_err(|error| format!("读取窗口位置失败：{error}"))?;
    let size = window
        .inner_size()
        .map_err(|error| format!("读取窗口尺寸失败：{error}"))?;
    let monitor = window
        .current_monitor()
        .map_err(|error| format!("读取当前显示器失败：{error}"))?;
    let scale_factor = monitor
        .as_ref()
        .map(Monitor::scale_factor)
        .unwrap_or_else(|| window.scale_factor().unwrap_or(1.0))
        .max(0.1);
    let (origin_x, origin_y, display) = monitor
        .as_ref()
        .map(|monitor| {
            (
                monitor.position().x,
                monitor.position().y,
                Some(saved_display_from_monitor(monitor)),
            )
        })
        .unwrap_or((0, 0, None));

    let maximized = window.is_maximized().unwrap_or(false);

    Ok(SavedWindowPlacement {
        display,
        offset_x: f64::from(position.x - origin_x) / scale_factor,
        offset_y: f64::from(position.y - origin_y) / scale_factor,
        width: f64::from(size.width) / scale_factor,
        height: f64::from(size.height) / scale_factor,
        maximized,
    })
}

fn persist_window_placement_for_mode(
    window: &WebviewWindow,
    path: &Path,
    mode: &str,
) -> Result<(), String> {
    let placement = capture_window_placement(window)?;
    let mut preferences = load_app_preferences(path)?;
    if normalize_app_mode(mode) == "simple" {
        preferences.simple_window_placement = Some(placement);
    } else {
        preferences.window_placement = Some(placement);
    }
    store_app_preferences(path, &preferences)
}

fn restore_saved_window_placement(
    window: &WebviewWindow,
    placement: &SavedWindowPlacement,
    simple: bool,
) -> Result<(), String> {
    let monitors = window
        .available_monitors()
        .map_err(|error| format!("读取显示器列表失败：{error}"))?;
    if monitors.is_empty() {
        return Ok(());
    }

    let target_monitor = placement
        .display
        .as_ref()
        .and_then(|saved| {
            let candidates: Vec<_> = monitors.iter().map(saved_display_from_monitor).collect();
            choose_saved_display(saved, &candidates).map(|index| monitors[index].clone())
        })
        .or(window
            .primary_monitor()
            .map_err(|error| format!("读取主显示器失败：{error}"))?)
        .or_else(|| monitors.first().cloned());
    let Some(monitor) = target_monitor else {
        return Ok(());
    };

    let scale_factor = monitor.scale_factor().max(0.1);
    let work_area = monitor.work_area();
    let work_width = f64::from(work_area.size.width) / scale_factor;
    let work_height = f64::from(work_area.size.height) / scale_factor;
    let (width, height) = if simple {
        restored_simple_window_size(
            Some((placement.width, placement.height)),
            (work_width, work_height),
        )
    } else {
        restored_window_size(
            Some((placement.width, placement.height)),
            (work_width, work_height),
        )
    };

    let old_scale_factor = window.scale_factor().unwrap_or(scale_factor).max(0.1);
    let old_inner_size = window
        .inner_size()
        .map_err(|error| format!("读取窗口尺寸失败：{error}"))?;
    let old_outer_size = window
        .outer_size()
        .map_err(|error| format!("读取窗口边框尺寸失败：{error}"))?;
    let frame_width =
        f64::from(old_outer_size.width.saturating_sub(old_inner_size.width)) / old_scale_factor;
    let frame_height =
        f64::from(old_outer_size.height.saturating_sub(old_inner_size.height)) / old_scale_factor;
    let outer_width = (width + frame_width) * scale_factor;
    let outer_height = (height + frame_height) * scale_factor;

    window
        .set_size(LogicalSize::new(width, height))
        .map_err(|error| format!("恢复窗口尺寸失败：{error}"))?;

    let monitor_position = monitor.position();
    let area_position = work_area.position;
    let x = clamp_window_axis(
        f64::from(monitor_position.x) + placement.offset_x * scale_factor,
        f64::from(area_position.x),
        f64::from(work_area.size.width),
        outer_width,
    );
    let y = clamp_window_axis(
        f64::from(monitor_position.y) + placement.offset_y * scale_factor,
        f64::from(area_position.y),
        f64::from(work_area.size.height),
        outer_height,
    );
    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|error| format!("恢复窗口位置失败：{error}"))?;
    if placement.maximized {
        window
            .maximize()
            .map_err(|error| format!("最大化窗口失败：{error}"))?;
    }
    Ok(())
}

fn fit_simple_default_window(window: &WebviewWindow) -> Result<(), String> {
    let monitor = window
        .current_monitor()
        .map_err(|error| format!("读取当前显示器失败：{error}"))?
        .or(window
            .primary_monitor()
            .map_err(|error| format!("读取主显示器失败：{error}"))?);
    if let Some(monitor) = monitor {
        let scale_factor = monitor.scale_factor().max(0.1);
        let work_area = monitor.work_area();
        let work_width = f64::from(work_area.size.width) / scale_factor;
        let work_height = f64::from(work_area.size.height) / scale_factor;
        let (width, height) = restored_simple_window_size(None, (work_width, work_height));
        window
            .set_size(LogicalSize::new(width, height))
            .map_err(|error| format!("设置简单模式窗口尺寸失败：{error}"))?;
        let x = f64::from(work_area.position.x)
            + ((f64::from(work_area.size.width) - width * scale_factor) / 2.0).max(0.0);
        let y = f64::from(work_area.position.y)
            + ((f64::from(work_area.size.height) - height * scale_factor) / 2.0).max(0.0);
        window
            .set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32))
            .map_err(|error| format!("设置简单模式窗口位置失败：{error}"))?;
    } else {
        window
            .set_size(LogicalSize::new(SIMPLE_WINDOW_WIDTH, SIMPLE_WINDOW_HEIGHT))
            .map_err(|error| format!("设置简单模式窗口尺寸失败：{error}"))?;
    }
    Ok(())
}

fn restore_window_placement_for_mode(
    window: &WebviewWindow,
    mode: &str,
    preferences: &AppPreferences,
) -> Result<(), String> {
    let simple = normalize_app_mode(mode) == "simple";
    let (min_width, min_height) = if simple {
        (SIMPLE_MIN_WINDOW_WIDTH, SIMPLE_MIN_WINDOW_HEIGHT)
    } else {
        (MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT)
    };
    window
        .set_min_size(Some(LogicalSize::new(min_width, min_height)))
        .map_err(|error| format!("设置最小窗口尺寸失败：{error}"))?;
    if window.is_maximized().unwrap_or(false) {
        let _ = window.unmaximize();
    }
    if simple {
        match preferences.simple_window_placement.as_ref() {
            Some(placement) => restore_saved_window_placement(window, placement, true),
            None => fit_simple_default_window(window),
        }
    } else {
        match preferences.window_placement.as_ref() {
            Some(placement) => restore_saved_window_placement(window, placement, false),
            None => fit_default_window(window),
        }
    }
}

/// First launch: fill the main display work area and maximize by default.
fn fit_default_window(window: &WebviewWindow) -> Result<(), String> {
    if let Some(monitor) = window
        .primary_monitor()
        .map_err(|error| format!("读取主显示器失败：{error}"))?
    {
        let scale_factor = monitor.scale_factor().max(0.1);
        let work_area = monitor.work_area();
        let work_width = f64::from(work_area.size.width) / scale_factor;
        let work_height = f64::from(work_area.size.height) / scale_factor;
        window
            .set_size(LogicalSize::new(work_width, work_height))
            .map_err(|error| format!("设置窗口尺寸失败：{error}"))?;
        window
            .set_position(PhysicalPosition::new(
                work_area.position.x,
                work_area.position.y,
            ))
            .map_err(|error| format!("设置窗口位置失败：{error}"))?;
    }
    window
        .maximize()
        .map_err(|error| format!("最大化窗口失败：{error}"))
}

fn clamp_window_axis(position: f64, area_start: f64, area_size: f64, window_size: f64) -> i32 {
    let max_position = (area_start + area_size - window_size).max(area_start);
    position.clamp(area_start, max_position).round() as i32
}

#[derive(Debug, Clone, Serialize)]
struct SyncStatus {
    state: String,
    account_id: Option<String>,
    message: String,
    phase: String,
    progress_completed: usize,
    progress_total: usize,
    retry_attempt: usize,
    initial: bool,
    added_battle_count: usize,
    added_coop_count: usize,
    /// 已有记录被更新过（X 赛结算分数、补上的打工期、鲑鱼跑记录）。
    records_updated: bool,
    battle_count: usize,
    coop_count: usize,
    started_at_ms: Option<i64>,
    completed_at_ms: Option<i64>,
    error: Option<String>,
}

pub(crate) struct SyncRuntime {
    statuses: Mutex<HashMap<String, SyncStatus>>,
    tasks: Mutex<HashMap<String, watch::Sender<Option<SyncResult>>>>,
    /// SplatNet 网页版本号，所有账号共用。查到后一直沿用，同步失败时清掉，下次重新查。
    web_view_version: Mutex<Option<String>>,
    /// 每个账号下次同步要不要查 X 比赛记录。
    x_settlement_checks: Mutex<HashMap<String, XSettlementCheck>>,
    /// 这次启动后已经查过鲑鱼跑记录的账号。之后只在同步到新的打工记录时再查。
    coop_record_checked: Mutex<HashSet<String>>,
}

type SyncResult = Result<HistorySyncSummary, String>;

#[derive(Debug, Clone)]
enum SyncError {
    TokenExpired(String),
    Other(String),
}

impl SyncError {
    fn from_history(kind: HistoryErrorKind, message: String) -> Self {
        match kind {
            HistoryErrorKind::TokenExpired => Self::TokenExpired(message),
            HistoryErrorKind::Other => Self::Other(message),
        }
    }

    fn is_token_expired(&self) -> bool {
        matches!(self, Self::TokenExpired(_))
    }
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TokenExpired(message) | Self::Other(message) => formatter.write_str(message),
        }
    }
}

impl From<String> for SyncError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<&str> for SyncError {
    fn from(message: &str) -> Self {
        Self::Other(message.to_owned())
    }
}

impl From<HistoryError> for SyncError {
    fn from(error: HistoryError) -> Self {
        Self::from_history(error.kind(), error.to_string())
    }
}

enum SyncClaim {
    Owner(watch::Sender<Option<SyncResult>>),
    Join(watch::Receiver<Option<SyncResult>>),
}

impl SyncRuntime {
    fn new() -> Self {
        Self {
            statuses: Mutex::new(HashMap::new()),
            tasks: Mutex::new(HashMap::new()),
            web_view_version: Mutex::new(None),
            x_settlement_checks: Mutex::new(HashMap::new()),
            coop_record_checked: Mutex::new(HashSet::new()),
        }
    }

    fn web_view_version(&self) -> Option<String> {
        self.web_view_version
            .lock()
            .ok()
            .and_then(|version| version.clone())
    }

    /// 记下或清掉网页版本号。
    fn set_web_view_version(&self, version: Option<&str>) {
        if let Ok(mut current) = self.web_view_version.lock() {
            *current = version.map(str::to_owned);
        }
    }

    fn x_settlement_check(&self, account_id: &str) -> XSettlementCheck {
        self.x_settlement_checks
            .lock()
            .ok()
            .and_then(|checks| checks.get(account_id).cloned())
            .unwrap_or_default()
    }

    fn set_x_settlement_check(&self, account_id: &str, check: XSettlementCheck) {
        if let Ok(mut checks) = self.x_settlement_checks.lock() {
            checks.insert(account_id.to_owned(), check);
        }
    }

    fn coop_record_checked(&self, account_id: &str) -> bool {
        self.coop_record_checked
            .lock()
            .is_ok_and(|checked| checked.contains(account_id))
    }

    /// 查到鲑鱼跑记录后记下；查询失败时清掉，下次同步再查。
    fn set_coop_record_checked(&self, account_id: &str, checked: bool) {
        if let Ok(mut accounts) = self.coop_record_checked.lock() {
            if checked {
                accounts.insert(account_id.to_owned());
            } else {
                accounts.remove(account_id);
            }
        }
    }

    fn claim_or_join(&self, account_id: &str) -> Result<SyncClaim, String> {
        let mut tasks = self.tasks.lock().map_err(|_| "sync state is locked")?;
        if let Some(sender) = tasks.get(account_id) {
            return Ok(SyncClaim::Join(sender.subscribe()));
        }

        let (sender, _receiver) = watch::channel(None);
        tasks.insert(account_id.to_owned(), sender.clone());
        Ok(SyncClaim::Owner(sender))
    }

    fn complete(
        &self,
        account_id: &str,
        sender: &watch::Sender<Option<SyncResult>>,
        result: SyncResult,
    ) {
        sender.send_replace(Some(result));
        let mut tasks = self
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        tasks.remove(account_id);
    }

    fn is_in_progress(&self, account_id: &str) -> Result<bool, String> {
        Ok(self
            .tasks
            .lock()
            .map_err(|_| "sync state is locked")?
            .contains_key(account_id))
    }

    fn update(&self, account_id: &str, update: impl FnOnce(&mut SyncStatus)) {
        if let Ok(mut statuses) = self.statuses.lock() {
            let status = statuses
                .entry(account_id.to_owned())
                .or_insert_with(SyncStatus::default);
            status.account_id = Some(account_id.to_owned());
            update(status);
        }
    }

    fn get(&self, account_id: Option<&str>) -> SyncStatus {
        let Some(account_id) = account_id else {
            return SyncStatus {
                message: "等待登录账号".to_owned(),
                ..SyncStatus::default()
            };
        };
        self.statuses
            .lock()
            .ok()
            .and_then(|statuses| statuses.get(account_id).cloned())
            .unwrap_or_else(|| SyncStatus {
                account_id: Some(account_id.to_owned()),
                message: "等待同步".to_owned(),
                ..SyncStatus::default()
            })
    }
}

struct SyncOwnerGuard {
    runtime: Arc<SyncRuntime>,
    account_id: String,
    sender: Option<watch::Sender<Option<SyncResult>>>,
}

impl SyncOwnerGuard {
    fn complete(mut self, result: SyncResult) {
        if let Some(sender) = self.sender.take() {
            self.runtime.complete(&self.account_id, &sender, result);
        }
    }
}

impl Drop for SyncOwnerGuard {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let message = "同步任务提前结束，请重试".to_owned();
            self.runtime.update(&self.account_id, |status| {
                status.state = "error".to_owned();
                status.phase = "error".to_owned();
                status.message = "同步任务提前结束".to_owned();
                status.error = Some(message.clone());
                status.completed_at_ms = Some(now_ms());
            });
            self.runtime
                .complete(&self.account_id, &sender, Err(message));
        }
    }
}

impl Default for SyncStatus {
    fn default() -> Self {
        Self {
            state: "idle".to_owned(),
            account_id: None,
            message: "等待同步".to_owned(),
            phase: "idle".to_owned(),
            progress_completed: 0,
            progress_total: 0,
            retry_attempt: 0,
            initial: false,
            added_battle_count: 0,
            added_coop_count: 0,
            records_updated: false,
            battle_count: 0,
            coop_count: 0,
            started_at_ms: None,
            completed_at_ms: None,
            error: None,
        }
    }
}

const HISTORY_WINDOW_SIZE: usize = 50;
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const LOG_BACKUP_COUNT: usize = 3;

#[derive(Serialize)]
struct AccountView {
    account_id: String,
    display_name: String,
    language: Option<String>,
    country: Option<String>,
    active: bool,
    splatnet_ready: Option<bool>,
    login_expired: bool,
    history_battle_count: usize,
    history_coop_count: usize,
    history_fetched_at_ms: Option<i64>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is before Unix epoch")
        .as_millis() as i64
}

pub(crate) fn local_log_timestamp() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S%.3f %:z").to_string()
}

fn write_auth_log(path: &Path, stage: &str, message: &str) {
    let safe_message = message.replace(['\n', '\r'], " ");
    append_timestamped_log(path, stage, &safe_message);
    log_console(&format!("splat3-auth:{stage}"), &safe_message);
}

fn write_account_log(
    path: &Path,
    stage: &str,
    display_name: &str,
    account_id: &str,
    message: &str,
) {
    write_auth_log(
        path,
        stage,
        &format!("账号“{display_name}”（ID: {account_id}）：{message}"),
    );
}

fn account_display_name(registry: &Arc<Mutex<Registry>>, account_id: &str) -> String {
    registry
        .lock()
        .ok()
        .and_then(|registry| {
            registry
                .accounts()
                .iter()
                .find(|account| account.account_id == account_id)
                .map(|account| account.display_name.clone())
        })
        .unwrap_or_else(|| "未知账号".to_owned())
}

fn account_auth_error(
    path: &Path,
    stage: &str,
    display_name: &str,
    account_id: &str,
    error: String,
) -> String {
    write_account_log(path, stage, display_name, account_id, &error);
    error
}

pub(crate) fn append_timestamped_log(path: &Path, scope: &str, message: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    rotate_log_if_needed(path);
    let safe_message = message.replace(['\n', '\r'], " ");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(
            file,
            "{} [{}] {}",
            local_log_timestamp(),
            scope,
            safe_message
        );
    }
}

fn rotate_log_if_needed(path: &Path) {
    let Ok(metadata) = fs::metadata(path) else {
        return;
    };
    if metadata.len() < MAX_LOG_BYTES {
        return;
    }
    let oldest = PathBuf::from(format!("{}.{}", path.display(), LOG_BACKUP_COUNT));
    let _ = fs::remove_file(oldest);
    for index in (1..LOG_BACKUP_COUNT).rev() {
        let source = PathBuf::from(format!("{}.{}", path.display(), index));
        let target = PathBuf::from(format!("{}.{}", path.display(), index + 1));
        let _ = fs::rename(source, target);
    }
    let first_backup = PathBuf::from(format!("{}.1", path.display()));
    let _ = fs::rename(path, first_backup);
}

pub(crate) fn log_console(scope: &str, message: &str) {
    let safe_message = message.replace(['\n', '\r'], " ");
    println!("{} [{}] {}", local_log_timestamp(), scope, safe_message);
}

pub(crate) fn log_console_error(scope: &str, message: &str) {
    let safe_message = message.replace(['\n', '\r'], " ");
    eprintln!("{} [{}] {}", local_log_timestamp(), scope, safe_message);
}

fn auth_error(path: &Path, stage: &str, error: String) -> String {
    write_auth_log(path, stage, &error);
    error
}

fn load_history_summary(
    history_dir: &Path,
    account_id: &str,
) -> Result<Option<HistorySyncSummary>, String> {
    history_store::load_summary(history_dir, account_id)
}

fn empty_overlay_state() -> OverlayState {
    OverlayState {
        selected: None,
        salmon_run: None,
        recent_summary: splat3_widget_core::overlay::RecentSummary {
            sample_size: 0,
            win: 0,
            lose: 0,
            win_rate: 0.0,
        },
    }
}

fn update_sync_status(
    runtime: &SyncRuntime,
    account_id: &str,
    update: impl FnOnce(&mut SyncStatus),
) {
    runtime.update(account_id, update);
}

/// 账号还没有 SplatNet 权限：后台同步停在这里，等用户点「等待授权」或「获取权限」。
fn set_waiting_for_permission(runtime: &SyncRuntime, account_id: &str) {
    update_sync_status(runtime, account_id, |status| {
        status.state = "idle".to_owned();
        status.account_id = Some(account_id.to_owned());
        status.message = "等待获取 SplatNet 权限".to_owned();
        status.phase = "idle".to_owned();
        status.progress_completed = 0;
        status.progress_total = 0;
        status.retry_attempt = 0;
        status.error = None;
    });
}

fn active_account_sync_state<S: SecretStore>(
    registry: &Arc<Mutex<AccountRegistry<S>>>,
) -> Result<Option<(String, bool)>, String> {
    let (account_id, known, secret_store) = {
        let registry = registry.lock().map_err(|_| "account registry is locked")?;
        let Some(account) = registry.active_account() else {
            return Ok(None);
        };
        if registry.is_account_deletion_pending(&account.account_id) {
            return Ok(None);
        }
        (
            account.account_id.clone(),
            account.splatnet_ready,
            registry.secret_store(),
        )
    };
    if let Some(ready) = known {
        return Ok(Some((account_id, ready)));
    }

    // A Keychain lookup can wait on a macOS authorization prompt; the registry
    // stays unlocked meanwhile so the rest of the app keeps working.
    let lookup = secret_store.get(&account_id);
    let mut registry = registry.lock().map_err(|_| "account registry is locked")?;
    // The account may have been switched or deleted while the lookup waited.
    if registry.active_account_id() != Some(account_id.as_str())
        || registry.is_account_deletion_pending(&account_id)
    {
        return Ok(None);
    }
    let secret = match lookup {
        Ok(secret) => secret,
        Err(error) => {
            // Don't retry a denied/locked Keychain lookup on every poll. The
            // account can retry explicitly through its permission action.
            registry.set_splatnet_ready(&account_id, false)?;
            return Err(error);
        }
    };
    let ready = secret
        .is_some_and(|secret| secret.game_web_token.is_some() && secret.bullet_token.is_some());
    registry.set_splatnet_ready(&account_id, ready)?;
    Ok(Some((account_id, ready)))
}

async fn sync_account(
    app: AppHandle,
    account_id: String,
    registry: Arc<Mutex<Registry>>,
    history_dir: PathBuf,
    auth_log_path: PathBuf,
    sync_runtime: Arc<SyncRuntime>,
    network_proxy: Arc<RwLock<NetworkProxySettings>>,
    reason: sync_schedule::SyncReason,
) -> Result<HistorySyncSummary, String> {
    let owner = match sync_runtime.claim_or_join(&account_id)? {
        SyncClaim::Owner(sender) => SyncOwnerGuard {
            runtime: Arc::clone(&sync_runtime),
            account_id: account_id.clone(),
            sender: Some(sender),
        },
        SyncClaim::Join(mut receiver) => loop {
            if let Some(result) = receiver.borrow().clone() {
                return result;
            }
            if receiver.changed().await.is_err() {
                return Err("同步任务提前结束，请重试".to_owned());
            }
        },
    };
    let display_name = account_display_name(&registry, &account_id);
    let proxy_address = current_proxy_address(&network_proxy)?;

    let initial_result = sync_orchestrator::sync_account_inner(
        &account_id,
        &registry,
        &history_dir,
        &auth_log_path,
        &sync_runtime,
        proxy_address.as_deref(),
        reason,
    )
    .await;

    let result = match initial_result {
        Err(error) if error.is_token_expired() => {
            update_sync_status(&sync_runtime, &account_id, |status| {
                status.state = "refreshing".to_owned();
                status.account_id = Some(account_id.clone());
                status.message = "SplatNet token 已失效，正在自动刷新…".to_owned();
                status.phase = "refreshing".to_owned();
                status.progress_completed = 0;
                status.progress_total = 0;
                status.retry_attempt = 0;
                status.error = None;
            });
            write_account_log(
                &auth_log_path,
                "token-refresh",
                &display_name,
                &account_id,
                "检测到 SplatNet token 失效，尝试使用已保存的 Nintendo session token 自动刷新",
            );
            match refresh_splatnet_tokens_for_account(
                &account_id,
                &registry,
                &auth_log_path,
                &sync_runtime,
                proxy_address.as_deref(),
            )
            .await
            {
                Ok(()) => {
                    write_account_log(
                        &auth_log_path,
                        "token-refresh",
                        &display_name,
                        &account_id,
                        "SplatNet token 自动刷新成功，重试历史同步",
                    );
                    sync_orchestrator::sync_account_inner(
                        &account_id,
                        &registry,
                        &history_dir,
                        &auth_log_path,
                        &sync_runtime,
                        proxy_address.as_deref(),
                        reason,
                    )
                    .await
                    .map_err(|error| error.to_string())
                }
                Err(refresh_error) => {
                    // nxapi 不允许自动重试：停下这个账号的后台同步，等用户点「等待授权」再试。
                    if let Ok(mut registry) = registry.lock() {
                        if let Err(error) = registry.set_splatnet_ready(&account_id, false) {
                            log_console_error("token-refresh", &error);
                        }
                    }
                    notify_token_refresh_failure(&app, &refresh_error);
                    Err(format_token_refresh_error(&refresh_error))
                }
            }
        }
        Ok(summary) => Ok(summary),
        Err(error) => Err(error.to_string()),
    };

    match &result {
        Ok(summary) => update_sync_status(&sync_runtime, &account_id, |status| {
            status.state = "completed".to_owned();
            status.phase = "completed".to_owned();
            status.progress_completed = 0;
            status.progress_total = 0;
            status.retry_attempt = 0;
            status.message = format!(
                "同步完成：新增 {} 条对战、{} 条打工",
                summary.added_battle_count, summary.added_coop_count
            );
            status.added_battle_count = summary.added_battle_count;
            status.added_coop_count = summary.added_coop_count;
            status.records_updated = summary.records_updated;
            status.battle_count = summary.battle_count;
            status.coop_count = summary.coop_count;
            status.completed_at_ms = Some(now_ms());
            status.error = None;
        }),
        Err(error) => update_sync_status(&sync_runtime, &account_id, |status| {
            status.state = "error".to_owned();
            status.phase = "error".to_owned();
            status.retry_attempt = 0;
            status.message = "同步失败".to_owned();
            status.error = Some(error.clone());
            status.completed_at_ms = Some(now_ms());
        }),
    }
    owner.complete(result.clone());
    result
}

#[derive(Debug, PartialEq, Eq)]
enum TokenRefreshFailure {
    NintendoSessionExpired(String),
    Failed(String),
}

impl TokenRefreshFailure {
    fn notification_kind(&self) -> auth_notifications::AuthFailure {
        match self {
            Self::NintendoSessionExpired(_) => {
                auth_notifications::AuthFailure::NintendoSessionExpired
            }
            Self::Failed(_) => auth_notifications::AuthFailure::SplatNetAuthorization,
        }
    }
}

fn notify_token_refresh_failure(app: &AppHandle, error: &TokenRefreshFailure) {
    auth_notifications::notify(app, error.notification_kind());
}

impl From<String> for TokenRefreshFailure {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl From<&str> for TokenRefreshFailure {
    fn from(error: &str) -> Self {
        Self::Failed(error.to_owned())
    }
}

fn format_token_refresh_error(error: &TokenRefreshFailure) -> String {
    match error {
        TokenRefreshFailure::NintendoSessionExpired(details) => {
            format!("Nintendo 登录状态已失效，请重新登录。{details}")
        }
        TokenRefreshFailure::Failed(details) => {
            format!("SplatNet token 自动刷新失败，请检查网络或稍后重试：{details}")
        }
    }
}

fn start_background_sync(
    app: AppHandle,
    registry: Arc<Mutex<Registry>>,
    history_dir: PathBuf,
    auth_log_path: PathBuf,
    sync_runtime: Arc<SyncRuntime>,
    sync_trigger: Arc<sync_schedule::SyncTrigger>,
    network_proxy: Arc<RwLock<NetworkProxySettings>>,
    obs_activity: sync_schedule::ObsActivity,
) {
    tauri::async_runtime::spawn(async move {
        // Let the main webview paint before the first Keychain lookup can
        // display a macOS authorization prompt.
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let mut reason = sync_schedule::SyncReason::Startup;
        loop {
            let started = tokio::time::Instant::now();
            match active_account_sync_state(&registry) {
                Ok(Some((account_id, true))) => {
                    let _ = sync_account(
                        app.clone(),
                        account_id,
                        Arc::clone(&registry),
                        history_dir.clone(),
                        auth_log_path.clone(),
                        Arc::clone(&sync_runtime),
                        Arc::clone(&network_proxy),
                        reason,
                    )
                    .await;
                }
                Ok(Some((account_id, false))) => {
                    set_waiting_for_permission(&sync_runtime, &account_id);
                }
                Ok(None) => {}
                Err(error) => {
                    if let Ok(registry) = registry.lock() {
                        if let Some(account_id) = registry.active_account_id() {
                            update_sync_status(&sync_runtime, account_id, |status| {
                                status.state = "error".to_owned();
                                status.message = "读取活动账号失败".to_owned();
                                status.phase = "error".to_owned();
                                status.progress_completed = 0;
                                status.progress_total = 0;
                                status.retry_attempt = 0;
                                status.error = Some(error);
                            });
                        }
                    }
                }
            }
            // Sync often while OBS is open, every few minutes otherwise. OBS can open or close
            // while this waits, so look again every few seconds; a trigger (a card page starting
            // to poll, the window coming back, 立即同步) syncs at once.
            reason = loop {
                let activity = obs_activity.clone();
                let interval =
                    tauri::async_runtime::spawn_blocking(move || activity.sync_interval(now_ms()))
                        .await
                        .unwrap_or(sync_schedule::IDLE_SYNC_INTERVAL);
                let now = tokio::time::Instant::now();
                let due = started + interval;
                if now >= due {
                    break sync_schedule::SyncReason::Schedule;
                }
                let wait = (due - now).min(sync_schedule::OBS_CHECK_INTERVAL);
                if let Some(reason) = sync_trigger.wait(wait).await {
                    break reason;
                }
            };
        }
    });
}

fn build_account_views<S: SecretStore>(
    registry: &mut AccountRegistry<S>,
    history_dir: &Path,
) -> Result<Vec<AccountView>, String> {
    let active_id = registry.active_account_id();
    registry
        .accounts()
        .iter()
        .map(|account| {
            let history = load_history_summary(history_dir, &account.account_id)?;
            Ok(AccountView {
                account_id: account.account_id.clone(),
                display_name: account.display_name.clone(),
                language: account.language.clone(),
                country: account.country.clone(),
                active: active_id == Some(account.account_id.as_str()),
                splatnet_ready: account.splatnet_ready,
                login_expired: account.login_expired,
                history_battle_count: history.as_ref().map_or(0, |value| value.battle_count),
                history_coop_count: history.as_ref().map_or(0, |value| value.coop_count),
                history_fetched_at_ms: history.map(|value| value.fetched_at_ms),
            })
        })
        .collect::<Result<Vec<_>, String>>()
}

#[tauri::command]
fn list_accounts(state: State<'_, AppState>) -> Result<Vec<AccountView>, String> {
    let mut registry = state
        .registry
        .lock()
        .map_err(|_| "account registry is locked")?;
    build_account_views(&mut registry, &state.history_dir)
}

#[tauri::command]
fn get_sync_status(state: State<'_, AppState>) -> Result<SyncStatus, String> {
    let account_id = state
        .registry
        .lock()
        .map_err(|_| "account registry is locked")?
        .active_account_id()
        .map(ToOwned::to_owned);
    Ok(state.sync_runtime.get(account_id.as_deref()))
}

fn resolve_account_id(
    registry: &Arc<Mutex<Registry>>,
    requested_account_id: Option<String>,
) -> Result<String, String> {
    let registry = registry.lock().map_err(|_| "account registry is locked")?;
    let account_id = requested_account_id
        .or_else(|| registry.active_account_id().map(ToOwned::to_owned))
        .ok_or_else(|| "还没有选择活动账号".to_owned())?;
    if !registry
        .accounts()
        .iter()
        .any(|account| account.account_id == account_id)
    {
        return Err(format!("unknown account: {account_id}"));
    }
    if registry.is_account_deletion_pending(&account_id) {
        return Err("该账号正在完成删除，请稍后重试".to_owned());
    }
    Ok(account_id)
}

fn export_directory(app: &AppHandle, preferences_path: &Path) -> Result<PathBuf, String> {
    match load_app_preferences(preferences_path)?.export_directory {
        Some(directory) => Ok(directory),
        None => app
            .path()
            .download_dir()
            .map_err(|error| format!("找不到下载文件夹：{error}")),
    }
}

#[tauri::command]
fn get_export_directory(app: AppHandle, state: State<'_, AppState>) -> Result<String, String> {
    export_directory(&app, &state.preferences_path).map(|path| path.display().to_string())
}

#[tauri::command]
fn get_log_directory(state: State<'_, AppState>) -> Result<String, String> {
    state
        .auth_log_path
        .parent()
        .map(|path| path.display().to_string())
        .ok_or_else(|| "日志目录路径无效".to_owned())
}

#[tauri::command]
fn open_log_directory(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let path = state
        .auth_log_path
        .parent()
        .ok_or_else(|| "日志目录路径无效".to_owned())?;
    app.opener()
        .open_path(path.to_string_lossy(), None::<&str>)
        .map_err(|error| format!("打开日志目录失败：{error}"))
}

#[tauri::command]
fn get_network_proxy_settings(state: State<'_, AppState>) -> Result<NetworkProxySettings, String> {
    state
        .network_proxy
        .read()
        .map(|settings| settings.clone())
        .map_err(|_| "network proxy settings are locked".to_owned())
}

#[tauri::command]
fn save_network_proxy_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: NetworkProxySettings,
) -> Result<NetworkProxySettings, String> {
    let settings = normalize_network_proxy_settings(settings)?;
    let image_client =
        splat3_widget_core::images::ImageClient::with_proxy(settings.effective_address())?;

    let mut runtime_settings = state
        .network_proxy
        .write()
        .map_err(|_| "network proxy settings are locked".to_owned())?;
    let image_cache = app.try_state::<Arc<image_cache::ImageCache>>();
    let mut image_cache_client = image_cache
        .as_ref()
        .map(|cache| cache.client.write())
        .transpose()
        .map_err(|_| "图片网络客户端被占用".to_owned())?;

    let mut preferences = load_app_preferences(&state.preferences_path)?;
    preferences.network_proxy = settings.clone();
    store_app_preferences(&state.preferences_path, &preferences)?;

    let settings_changed = *runtime_settings != settings;
    *runtime_settings = settings.clone();
    if let Some(client) = image_cache_client.as_mut() {
        **client = image_client;
    }
    drop(image_cache_client);
    drop(runtime_settings);
    if settings_changed {
        state
            .sync_trigger
            .request(sync_schedule::SyncReason::ProxyChanged);
    }
    Ok(settings)
}

#[tauri::command]
async fn test_network_proxy(settings: NetworkProxySettings) -> Result<String, String> {
    let settings = normalize_network_proxy_settings(settings)?;
    let Some(address) = settings.effective_address() else {
        return Err("请先启用自定义代理".to_owned());
    };
    let port = splat3_widget_core::network::test_proxy_connection(address).await?;
    Ok(format!("代理端口可连接（TCP {port}）"))
}

/// 用系统的文件夹选择窗口换一个导出位置。取消时返回 `None`，设置保持不变。
#[tauri::command]
async fn choose_export_directory(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Option<String>, String> {
    let app = window.app_handle();
    let current = export_directory(app, &state.preferences_path)?;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // 对话框在主线程打开，选择结果从回调送回来。
    app.dialog()
        .file()
        .set_title("选择数据导出位置")
        .set_directory(current)
        .set_parent(&window)
        .pick_folder(move |folder| {
            let _ = sender.send(folder);
        });
    let Some(folder) = receiver.await.map_err(|_| "选择导出位置失败".to_owned())? else {
        return Ok(None);
    };
    let directory = folder
        .into_path()
        .map_err(|error| format!("导出位置无效：{error}"))?;
    // 删除账号时会清理应用数据文件夹里的旧文件，导出文件不能放在这里。
    let config_dir = app
        .path()
        .app_config_dir()
        .map_err(|error| error.to_string())?;
    if directory.starts_with(&config_dir) {
        return Err("不能导出至应用数据目录，请选择其他位置".to_owned());
    }
    let mut preferences = load_app_preferences(&state.preferences_path)?;
    preferences.export_directory = Some(directory.clone());
    store_app_preferences(&state.preferences_path, &preferences)?;
    Ok(Some(directory.display().to_string()))
}

#[tauri::command]
async fn export_history(
    account_id: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let account_id = resolve_account_id(&state.registry, account_id)?;
    let export_dir = export_directory(&app, &state.preferences_path)?;
    let history_dir = state.history_dir.clone();
    let export_account_id = account_id.clone();
    // 记录多时导出要几十秒，放到后台线程，窗口照常可用。
    let path = tauri::async_runtime::spawn_blocking(move || {
        history_store::export(&history_dir, &export_dir, &export_account_id)
    })
    .await
    .map_err(|error| format!("导出历史数据失败：{error}"))??;
    let display_name = account_display_name(&state.registry, &account_id);
    write_account_log(
        &state.auth_log_path,
        "history-export",
        &display_name,
        &account_id,
        &format!("历史数据已导出：{}", path.display()),
    );
    Ok(path.display().to_string())
}

/// 请求头使用 encodeURIComponent，先严格解码，再校验文件名。
fn decode_share_filename(encoded: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    let mut source = encoded.bytes();
    while let Some(byte) = source.next() {
        if byte == b'%' {
            let high = source.next().and_then(|value| (value as char).to_digit(16));
            let low = source.next().and_then(|value| (value as char).to_digit(16));
            match (high, low) {
                (Some(high), Some(low)) => bytes.push((high * 16 + low) as u8),
                _ => return Err("文件名编码无效".to_owned()),
            }
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).map_err(|_| "文件名编码无效".to_owned())
}

fn valid_share_filename(filename: &str) -> bool {
    filename.starts_with("Splat3Insight-")
        && filename.ends_with(".png")
        && !filename.contains("..")
        && !filename.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !filename.chars().any(char::is_control)
}

fn write_share_image(directory: &Path, filename: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    if !valid_share_filename(filename) {
        return Err("分享图片文件名无效".to_owned());
    }
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("分享图片不是 PNG 文件".to_owned());
    }
    let stem = filename.strip_suffix(".png").unwrap();
    for number in 1u64.. {
        let name = if number == 1 {
            filename.to_owned()
        } else {
            format!("{stem} ({number}).png")
        };
        let path = directory.join(name);
        // create_new 同时防止覆盖已有文件和并发保存之间的竞争。
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes) {
                    drop(file);
                    let _ = fs::remove_file(&path);
                    return Err(format!("写入分享图片失败：{error}"));
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("写入分享图片失败：{error}")),
        }
    }
    Err("分享图片重名过多".to_owned())
}

#[tauri::command]
async fn save_share_image(
    app: AppHandle,
    request: tauri::ipc::Request<'_>,
) -> Result<String, String> {
    let filename = request
        .headers()
        .get("file-name")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| "没有读到文件名".to_owned())
        .and_then(decode_share_filename)?;
    let bytes = match request.body() {
        tauri::ipc::InvokeBody::Raw(bytes) => bytes.clone(),
        tauri::ipc::InvokeBody::Json(serde_json::Value::Array(items)) => items
            .iter()
            .map(|item| item.as_u64().and_then(|byte| u8::try_from(byte).ok()))
            .collect::<Option<Vec<u8>>>()
            .ok_or_else(|| "没有读到分享图片".to_owned())?,
        tauri::ipc::InvokeBody::Json(_) => return Err("没有读到分享图片".to_owned()),
    };
    let directory = app
        .path()
        .download_dir()
        .map_err(|error| error.to_string())?;
    tauri::async_runtime::spawn_blocking(move || write_share_image(&directory, &filename, &bytes))
        .await
        .map_err(|error| format!("保存分享图片失败：{error}"))?
        .map(|path| path.display().to_string())
}

/// 导入本应用导出的历史文件。文件内容作为原始字节传入，账号 ID 放在 `Account-Id` 请求头里。
#[tauri::command]
async fn import_history(
    request: tauri::ipc::Request<'_>,
    state: State<'_, AppState>,
) -> Result<history_store::ImportSummary, String> {
    let requested_account_id = request
        .headers()
        .get("account-id")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let account_id = resolve_account_id(&state.registry, requested_account_id)?;
    let archive = match request.body() {
        tauri::ipc::InvokeBody::Raw(bytes) => bytes.clone(),
        // 自定义协议不可用时 Tauri 改走 postMessage，字节会变成数字数组。
        tauri::ipc::InvokeBody::Json(serde_json::Value::Array(items)) => items
            .iter()
            .map(|item| item.as_u64().and_then(|byte| u8::try_from(byte).ok()))
            .collect::<Option<Vec<u8>>>()
            .ok_or_else(|| "没有读到导入文件".to_owned())?,
        tauri::ipc::InvokeBody::Json(_) => return Err("没有读到导入文件".to_owned()),
    };
    let history_dir = state.history_dir.clone();
    let import_account_id = account_id.clone();
    let summary = tauri::async_runtime::spawn_blocking(move || {
        history_store::import(&history_dir, &import_account_id, &archive)
    })
    .await
    .map_err(|error| format!("导入历史数据失败：{error}"))??;
    let display_name = account_display_name(&state.registry, &account_id);
    write_account_log(
        &state.auth_log_path,
        "history-import",
        &display_name,
        &account_id,
        &format!(
            "历史数据已导入：新增 {} 条对战、{} 条打工，{} 条本地已有",
            summary.added_battle_count, summary.added_coop_count, summary.skipped_count
        ),
    );
    Ok(summary)
}

/// 删除账号默认只移除登录信息和账号列表里的这一项，本地历史保留，重新添加同一个账号后继续使用。
/// `delete_local_data` 为真时一并删除本地历史：先记下待删除标记，中途中断时下次启动会补完。
/// 导出文件是用户自己的备份，两种情况都保留。
fn remove_account_entry<S: SecretStore>(
    registry: &mut AccountRegistry<S>,
    history_dir: &Path,
    account_id: &str,
    delete_local_data: bool,
) -> Result<(), String> {
    if delete_local_data {
        registry.mark_account_deletion_pending(account_id)?;
        history_store::delete_account(history_dir, account_id)?;
        registry.remove(account_id)?;
        return registry.clear_account_deletion_pending(account_id);
    }
    registry.remove(account_id)?;
    // 以前没删完的“连同数据删除”以这次的选择为准，下次启动不再删数据。
    if registry.is_account_deletion_pending(account_id) {
        registry.clear_account_deletion_pending(account_id)?;
    }
    Ok(())
}

#[tauri::command]
async fn remove_account(
    account_id: String,
    delete_local_data: Option<bool>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let delete_local_data = delete_local_data.unwrap_or(false);
    let account_id = account_id.trim().to_owned();
    if account_id.is_empty() {
        return Err("账号 ID 不能为空".to_owned());
    }

    let registry = Arc::clone(&state.registry);
    let sync_runtime = Arc::clone(&state.sync_runtime);
    let history_dir = state.history_dir.clone();
    let removed_account_id = account_id.clone();
    // 连同本地历史删除时，记录多的账号要好几秒，放到后台线程，窗口照常可用。
    let display_name = tauri::async_runtime::spawn_blocking(move || {
        let account_id = removed_account_id;
        let mut registry = registry.lock().map_err(|_| "account registry is locked")?;
        if !registry
            .accounts()
            .iter()
            .any(|account| account.account_id == account_id)
        {
            return Err(format!("unknown account: {account_id}"));
        }
        if sync_runtime.is_in_progress(&account_id)? {
            return Err("该账号正在同步，请等待同步完成后再删除".to_owned());
        }

        let display_name = registry
            .accounts()
            .iter()
            .find(|account| account.account_id == account_id)
            .map(|account| account.display_name.clone())
            .unwrap_or_else(|| "未知账号".to_owned());
        remove_account_entry(&mut registry, &history_dir, &account_id, delete_local_data)?;
        Ok(display_name)
    })
    .await
    .map_err(|error| format!("删除账号失败：{error}"))??;
    write_account_log(
        &state.auth_log_path,
        "account-delete",
        &display_name,
        &account_id,
        if delete_local_data {
            "账号及本地历史数据已删除"
        } else {
            "账号已删除，本地历史数据已保留"
        },
    );
    state
        .sync_trigger
        .request(sync_schedule::SyncReason::AccountRemoved);
    Ok(())
}

#[tauri::command]
fn get_overlay_service_status(
    state: State<'_, AppState>,
) -> Result<overlay_server::OverlayServiceStatus, String> {
    state
        .overlay_service
        .status()
        .lock()
        .map(|status| status.clone())
        .map_err(|_| "OBS service status is locked".to_owned())
}

#[tauri::command]
fn start_overlay_service(
    state: State<'_, AppState>,
) -> Result<overlay_server::OverlayServiceStatus, String> {
    state.overlay_service.start()?;
    get_overlay_service_status(state)
}

#[tauri::command]
fn stop_overlay_service(
    state: State<'_, AppState>,
) -> Result<overlay_server::OverlayServiceStatus, String> {
    state.overlay_service.stop()?;
    get_overlay_service_status(state)
}

#[tauri::command]
fn get_obs_defeat_selection(state: State<'_, AppState>) -> Result<Option<Vec<String>>, String> {
    state
        .obs_defeat_selection
        .read()
        .map(|selection| selection.clone())
        .map_err(|_| "击倒数量卡片的显示设置被占用".to_owned())
}

/// 保存击倒数量卡片显示哪些鲑鱼。OBS 里的卡片地址不变，下一次轮询数据时就按新选择显示。
#[tauri::command]
fn save_obs_defeat_selection(
    state: State<'_, AppState>,
    selection: Option<Vec<String>>,
) -> Result<Option<Vec<String>>, String> {
    let selection = overlay_server::normalize_defeat_selection(selection);
    let mut current = state
        .obs_defeat_selection
        .write()
        .map_err(|_| "击倒数量卡片的显示设置被占用".to_owned())?;
    let mut preferences = load_app_preferences(&state.preferences_path)?;
    preferences.obs_defeat_counts_show = selection.clone();
    store_app_preferences(&state.preferences_path, &preferences)?;
    *current = selection.clone();
    Ok(selection)
}

#[tauri::command]
async fn get_overlay_state(
    account_id: Option<String>,
    match_type: Option<String>,
    state: State<'_, AppState>,
) -> Result<OverlayState, String> {
    let account_id = {
        let registry = state
            .registry
            .lock()
            .map_err(|_| "account registry is locked")?;
        let account_id = account_id
            .or_else(|| registry.active_account_id().map(ToOwned::to_owned))
            .ok_or_else(|| "还没有选择活动账号".to_owned())?;
        if !registry
            .accounts()
            .iter()
            .any(|account| account.account_id == account_id)
        {
            return Err(format!("unknown account: {account_id}"));
        }
        if registry.is_account_deletion_pending(&account_id) {
            return Ok(empty_overlay_state());
        }
        account_id
    };

    let category = match match_type.as_deref() {
        Some("xmatch") => Some(OverlayMatchCategory::XMatch),
        Some("bankaramatch") => Some(OverlayMatchCategory::BankaraMatch),
        Some(_) => return Err("不支持的对战卡片类型".to_owned()),
        None => None,
    };
    let history_dir = state.history_dir.clone();
    tauri::async_runtime::spawn_blocking(move || match category {
        Some(category) => history_store::load_overlay_state_for_match_category(
            &history_dir,
            &account_id,
            category,
        ),
        None => history_store::load_overlay_state(&history_dir, &account_id),
    })
    .await
    .map_err(|error| format!("读取卡片数据失败：{error}"))?
}

#[tauri::command]
async fn get_dashboard_facts(
    account_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<dashboard_store::DashboardFacts, String> {
    let account_id = resolve_account_id(&state.registry, account_id)?;
    let history_dir = state.history_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        dashboard_store::load_facts(&history_dir, &account_id)
    })
    .await
    .map_err(|error| format!("读取面板数据失败：{error}"))?
}

/// 对战记录页的详情：读取一条记录归档的原始 JSON（只读）。
#[tauri::command]
async fn get_history_record(
    account_id: Option<String>,
    record_type: String,
    record_id: String,
    state: State<'_, AppState>,
) -> Result<Option<serde_json::Value>, String> {
    let account_id = resolve_account_id(&state.registry, account_id)?;
    let history_dir = state.history_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        history_store::load_record_raw(&history_dir, &account_id, &record_type, &record_id)
    })
    .await
    .map_err(|error| format!("读取记录详情失败：{error}"))?
}

/// Checks the archive and indexes it for the dashboard in the background:
/// the integrity check reads the whole database, so it must not hold up the window.
fn warm_up_history(history_dir: PathBuf, account_ids: Vec<String>) {
    let spawned = std::thread::Builder::new()
        .name("history-warm-up".to_owned())
        .spawn(move || {
            if let Err(error) = history_store::check_integrity(&history_dir) {
                log_console_error("history", &error);
            }
            for account_id in account_ids {
                if let Err(error) = dashboard_store::ensure_facts(&history_dir, &account_id) {
                    log_console_error("dashboard", &format!("整理面板数据失败：{error}"));
                }
            }
        });
    if let Err(error) = spawned {
        log_console_error("dashboard", &format!("启动面板数据整理失败：{error}"));
    }
}

/// 打开 Nintendo 登录页。`account_id` 是要重新登录的账号：Nintendo 登录状态失效后，
/// 登录同一个 Nintendo 账号就能换上新的登录信息，不用删除账号，本地历史不动。
#[tauri::command]
fn begin_nintendo_login(
    account_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let relogin_name = match &account_id {
        Some(account_id) => Some(
            state
                .registry
                .lock()
                .map_err(|_| "account registry is locked")?
                .accounts()
                .iter()
                .find(|account| &account.account_id == account_id)
                .map(|account| account.display_name.clone())
                .ok_or_else(|| format!("unknown account: {account_id}"))?,
        ),
        None => None,
    };
    let attempt = begin_login()?;
    let authorize_url = attempt.authorize_url.clone();
    match account_id.as_deref().zip(relogin_name.as_deref()) {
        Some((account_id, display_name)) => write_account_log(
            &state.auth_log_path,
            "nintendo-login",
            display_name,
            account_id,
            "开始重新登录 Nintendo Account，已生成授权链接",
        ),
        None => write_auth_log(
            &state.auth_log_path,
            "nintendo-login",
            "开始添加 Nintendo Account，已生成授权链接",
        ),
    }
    *state
        .login_attempt
        .lock()
        .map_err(|_| "login state is locked")? = Some(PendingLogin {
        attempt,
        relogin_account_id: account_id,
    });
    Ok(authorize_url)
}

#[tauri::command]
fn cancel_nintendo_login(state: State<'_, AppState>) -> Result<(), String> {
    let pending = state
        .login_attempt
        .lock()
        .map_err(|_| "login state is locked")?
        .take();
    write_auth_log(
        &state.auth_log_path,
        "nintendo-login",
        if pending.is_some_and(|pending| pending.relogin_account_id.is_some()) {
            "已取消 Nintendo Account 重新登录"
        } else {
            "已取消 Nintendo Account 添加流程"
        },
    );
    Ok(())
}

/// 把 Nintendo 登录的结果存进账号列表，返回是不是重新登录了列表里的账号。
/// 重新登录（`relogin_account_id`）只接受同一个 Nintendo 账号：原地换上新的登录信息，
/// 不切换当前账号。添加的账号设为当前账号。已在列表里的账号沿用原来的添加时间。
fn save_nintendo_login<S: SecretStore>(
    registry: &mut AccountRegistry<S>,
    identity: NintendoIdentity,
    relogin_account_id: Option<&str>,
    timestamp: i64,
) -> Result<bool, String> {
    let find = |registry: &AccountRegistry<S>, account_id: &str| {
        registry
            .accounts()
            .iter()
            .find(|account| account.account_id == account_id)
            .cloned()
    };
    if let Some(expected_id) =
        relogin_account_id.filter(|expected_id| *expected_id != identity.account_id)
    {
        // 浏览器里选了别的 Nintendo 账号：不保存，免得多出一个账号，要重新登录的账号也没好。
        let expected = find(registry, expected_id).map_or_else(
            || "要重新登录的账号".to_owned(),
            |account| format!("“{}”", account.display_name),
        );
        return Err(format!(
            "当前登录的是另一个 Nintendo 账号“{}”，未保存更改。请在浏览器中切换为{expected}后重新登录。",
            identity.display_name
        ));
    }
    let existing = find(registry, &identity.account_id);
    let relogin = relogin_account_id.is_some() && existing.is_some();
    let account_id = identity.account_id.clone();
    registry.upsert(
        AccountMetadata {
            account_id: identity.account_id,
            display_name: identity.display_name,
            language: identity.language,
            country: identity.country,
            splatnet_ready: Some(false),
            login_expired: false,
            created_at_ms: existing
                .as_ref()
                .map_or(timestamp, |account| account.created_at_ms),
            last_used_at_ms: existing
                .as_ref()
                .map_or(timestamp, |account| account.last_used_at_ms),
        },
        AccountSecret {
            session_token: identity.session_token,
            game_web_token: None,
            bullet_token: None,
        },
    )?;
    if !relogin {
        registry.set_active(&account_id, timestamp)?;
    }
    Ok(relogin)
}

#[tauri::command]
async fn complete_nintendo_login(
    callback_url: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    complete_nintendo_login_inner(callback_url, state)
        .await
        .map_err(|error| {
            auth_notifications::notify(&app, auth_notifications::AuthFailure::NintendoLogin);
            error
        })
}

async fn complete_nintendo_login_inner(
    callback_url: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let auth_log_path = state.auth_log_path.clone();
    write_auth_log(&auth_log_path, "start", "开始 Nintendo Account 认证");
    let PendingLogin {
        attempt,
        relogin_account_id,
    } = state
        .login_attempt
        .lock()
        .map_err(|_| "login state is locked")?
        .take()
        .ok_or_else(|| {
            auth_error(
                &auth_log_path,
                "input",
                "no Nintendo login is pending".to_owned(),
            )
        })?;
    let callback = attempt
        .finish(&callback_url)
        .map_err(|error| auth_error(&auth_log_path, "nintendo-link", error))?;
    write_auth_log(&auth_log_path, "nintendo-link", "已解析选择此人链接");
    let proxy_address = current_proxy_address(&state.network_proxy)?;
    let identity = exchange_session_token_with_proxy(callback, proxy_address.as_deref())
        .await
        .map_err(|error| auth_error(&auth_log_path, "nintendo-session", error))?;
    let account_id = identity.account_id.clone();
    let display_name = identity.display_name.clone();
    write_account_log(
        &auth_log_path,
        "nintendo-session",
        &display_name,
        &account_id,
        "Nintendo session token 交换成功",
    );

    let mut registry = state
        .registry
        .lock()
        .map_err(|_| "account registry is locked")?;
    let relogin = save_nintendo_login(
        &mut registry,
        identity,
        relogin_account_id.as_deref(),
        now_ms(),
    )
    .map_err(|error| {
        write_account_log(
            &auth_log_path,
            "nintendo-session",
            &display_name,
            &account_id,
            &error,
        );
        error
    })?;
    drop(registry);
    if relogin {
        write_account_log(
            &auth_log_path,
            "nintendo-session",
            &display_name,
            &account_id,
            "Nintendo Account 已重新登录，应用将继续获取 SplatNet token",
        );
        // 换下登录失效时的同步状态，接着获取 SplatNet 权限。
        set_waiting_for_permission(&state.sync_runtime, &account_id);
        return Ok(account_id);
    }
    write_account_log(
        &auth_log_path,
        "nintendo-session",
        &display_name,
        &account_id,
        "Nintendo Account 已保存，应用将继续获取 SplatNet token",
    );
    write_account_log(
        &auth_log_path,
        "account-switch",
        &display_name,
        &account_id,
        "新账号已设为当前账号",
    );
    state
        .sync_trigger
        .request(sync_schedule::SyncReason::AccountAdded);
    Ok(account_id)
}

/// 保存的 Nintendo 登录信息用不了了，再试也不会成功：记下来，账号列表和侧栏改成「重新登录」。
fn mark_login_expired(registry: &Arc<Mutex<Registry>>, account_id: &str) {
    let marked = registry
        .lock()
        .map_err(|_| "account registry is locked".to_owned())
        .and_then(|mut registry| registry.mark_login_expired(account_id));
    if let Err(error) = marked {
        log_console_error("token-refresh", &error);
    }
}

async fn refresh_splatnet_tokens_for_account(
    account_id: &str,
    registry: &Arc<Mutex<Registry>>,
    auth_log_path: &Path,
    sync_runtime: &SyncRuntime,
    proxy_address: Option<&str>,
) -> Result<(), TokenRefreshFailure> {
    let (metadata, secret_store) = {
        let registry = registry.lock().map_err(|_| "account registry is locked")?;
        let metadata = registry
            .accounts()
            .iter()
            .find(|account| account.account_id == account_id)
            .cloned()
            .ok_or_else(|| format!("unknown account: {account_id}"))?;
        (metadata, registry.secret_store())
    };
    // Read the Keychain outside the registry lock: it may wait on a macOS
    // authorization prompt.
    let Some(secret) = secret_store.get(account_id)? else {
        write_account_log(
            auth_log_path,
            "credentials",
            &metadata.display_name,
            account_id,
            "本地凭据文件中没有这个账号的 Nintendo 登录信息，需要重新登录",
        );
        mark_login_expired(registry, account_id);
        return Err(TokenRefreshFailure::NintendoSessionExpired(
            "本地凭据文件中没有登录信息".to_owned(),
        ));
    };
    let session_token = secret.session_token;

    write_account_log(
        auth_log_path,
        "splatnet-refresh",
        &metadata.display_name,
        account_id,
        "使用已保存的 Nintendo session token 刷新 SplatNet token",
    );
    let identity = match refresh_identity_with_proxy(&session_token, proxy_address).await {
        Ok(identity) => identity,
        Err(error) => {
            let details = account_auth_error(
                auth_log_path,
                "nintendo-session-refresh",
                &metadata.display_name,
                account_id,
                error.to_string(),
            );
            if !matches!(error, NintendoIdentityError::SessionTokenRejected(_)) {
                return Err(TokenRefreshFailure::Failed(details));
            }
            mark_login_expired(registry, account_id);
            return Err(TokenRefreshFailure::NintendoSessionExpired(details));
        }
    };
    let mut auth_config = SplatNetAuthConfig::default();
    auth_config.proxy_address = proxy_address.map(ToOwned::to_owned);
    write_account_log(
        auth_log_path,
        "f-config",
        &metadata.display_name,
        account_id,
        &format!("使用 nxapi f 参数服务：{NXAPI_F_GENERATION_URL}"),
    );
    let splatnet_tokens = exchange_splatnet_tokens(&identity, &auth_config)
        .await
        .map_err(|error| {
            account_auth_error(
                auth_log_path,
                "splatnet-tokens",
                &metadata.display_name,
                account_id,
                error,
            )
        })?;
    // 刷新令牌时顺便查到了网页版本号，同步时直接用，不用再查。
    if let Some(version) = splatnet_tokens.web_view_version.as_deref() {
        sync_runtime.set_web_view_version(Some(version));
    }
    let secret = AccountSecret {
        session_token,
        game_web_token: Some(splatnet_tokens.game_web_token),
        bullet_token: Some(splatnet_tokens.bullet_token),
    };
    let mut metadata = metadata;
    metadata.display_name = identity.display_name;
    metadata.language = identity.language;
    metadata.country = identity.country;
    metadata.splatnet_ready = Some(true);
    metadata.login_expired = false;
    let display_name = metadata.display_name.clone();

    let mut registry = registry.lock().map_err(|_| "account registry is locked")?;
    registry.upsert(metadata, secret)?;
    write_account_log(
        auth_log_path,
        "splatnet-tokens",
        &display_name,
        account_id,
        "game web token 和 bullet token 获取成功",
    );
    Ok(())
}

#[tauri::command]
async fn refresh_splatnet_tokens(
    account_id: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let proxy_address = current_proxy_address(&state.network_proxy)?;
    refresh_splatnet_tokens_for_account(
        &account_id,
        &state.registry,
        &state.auth_log_path,
        &state.sync_runtime,
        proxy_address.as_deref(),
    )
    .await
    .map_err(|error| {
        notify_token_refresh_failure(&app, &error);
        format_token_refresh_error(&error)
    })?;
    state
        .sync_trigger
        .request(sync_schedule::SyncReason::Permission);
    Ok(())
}

/// 立即同步一次：左下角的“立即同步”，以及窗口回到前台时。
#[tauri::command]
fn request_sync(reason: sync_schedule::SyncReason, state: State<'_, AppState>) {
    state.sync_trigger.request(reason);
}

/// 获取 SplatNet 权限后马上同步：「获取权限」和添加账号时调用。
#[tauri::command]
async fn sync_history(
    account_id: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<HistorySyncSummary, String> {
    sync_account(
        app,
        account_id,
        Arc::clone(&state.registry),
        state.history_dir.clone(),
        state.auth_log_path.clone(),
        Arc::clone(&state.sync_runtime),
        Arc::clone(&state.network_proxy),
        sync_schedule::SyncReason::Permission,
    )
    .await
}

#[tauri::command]
fn set_active_account(account_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let mut registry = state
        .registry
        .lock()
        .map_err(|_| "account registry is locked")?;
    let target = registry
        .accounts()
        .iter()
        .find(|account| account.account_id == account_id)
        .cloned()
        .ok_or_else(|| format!("unknown account: {account_id}"))?;
    let previous = registry.active_account().cloned();
    registry.set_active(&account_id, now_ms())?;
    drop(registry);
    let previous_label = previous
        .as_ref()
        .map(|account| {
            format!(
                "账号“{}”（ID: {}）",
                account.display_name, account.account_id
            )
        })
        .unwrap_or_else(|| "无".to_owned());
    write_auth_log(
        &state.auth_log_path,
        "account-switch",
        &format!(
            "切换当前账号：{previous_label} -> 账号“{}”（ID: {}）",
            target.display_name, target.account_id
        ),
    );
    state
        .sync_trigger
        .request(sync_schedule::SyncReason::AccountSwitched);
    Ok(())
}

#[tauri::command]
fn hide_main_window(window: WebviewWindow) -> Result<(), String> {
    save_main_window_placement(window.app_handle());
    window.hide().map_err(|error| error.to_string())
}

#[tauri::command]
fn exit_app(app: AppHandle) {
    save_main_window_placement(&app);
    app.exit(0);
}

#[tauri::command]
fn set_window_mode(app: AppHandle, state: State<'_, AppState>, mode: String) -> Result<(), String> {
    let next = normalize_app_mode(&mode);
    let previous = {
        let guard = state
            .window_mode
            .lock()
            .map_err(|_| "window mode state is locked".to_owned())?;
        guard.clone()
    };
    let changed = previous != next;
    if changed {
        if let Some(window) = app.get_webview_window("main") {
            let _ = persist_window_placement_for_mode(&window, &state.preferences_path, &previous);
        }
    }
    let mut preferences = load_app_preferences(&state.preferences_path)?;
    if preferences.app_mode.as_deref() != Some(next) {
        preferences.app_mode = Some(next.to_owned());
        store_app_preferences(&state.preferences_path, &preferences)?;
    }
    {
        let mut guard = state
            .window_mode
            .lock()
            .map_err(|_| "window mode state is locked".to_owned())?;
        *guard = next.to_owned();
    }
    if changed {
        if let Some(window) = app.get_webview_window("main") {
            restore_window_placement_for_mode(&window, next, &preferences)?;
        }
    }
    Ok(())
}

fn save_main_window_placement(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let state = app.state::<AppState>();
    let path = state.preferences_path.clone();
    let mode = state
        .window_mode
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_else(|_| "standard".to_owned());
    if let Err(error) = persist_window_placement_for_mode(&window, &path, &mode) {
        log_console_error("app-window", &error);
    }
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[cfg(target_os = "macos")]
fn associate_autostart_agent_with_app(app: &AppHandle) -> Result<(), String> {
    let executable_path = std::env::current_exe().map_err(|error| error.to_string())?;
    let agent_path = app
        .path()
        .home_dir()
        .map_err(|error| error.to_string())?
        .join("Library/LaunchAgents")
        .join(format!("{AUTOSTART_APP_NAME}.plist"));
    associate_launch_agent_with_bundle(&agent_path, &app.config().identifier, &executable_path)
}

#[cfg(target_os = "macos")]
fn associate_launch_agent_with_bundle(
    agent_path: &Path,
    bundle_identifier: &str,
    executable_path: &Path,
) -> Result<(), String> {
    if !agent_path.exists() {
        return Ok(());
    }

    let mut launch_agent = plist::Value::from_file(&agent_path)
        .map_err(|error| format!("读取 macOS 登录项配置失败：{error}"))?;
    let dictionary = launch_agent
        .as_dictionary_mut()
        .ok_or_else(|| "macOS 登录项配置格式无效".to_owned())?;
    let arguments = dictionary
        .get_mut("ProgramArguments")
        .and_then(plist::Value::as_array_mut)
        .ok_or_else(|| "macOS 登录项缺少启动命令".to_owned())?;
    match arguments.first_mut() {
        Some(plist::Value::String(executable)) => {
            *executable = executable_path.display().to_string();
        }
        _ => return Err("macOS 登录项启动命令格式无效".to_owned()),
    }
    dictionary.insert(
        "AssociatedBundleIdentifiers".to_owned(),
        plist::Value::Array(vec![plist::Value::String(bundle_identifier.to_owned())]),
    );

    let mut serialized = Vec::new();
    plist::to_writer_xml(&mut serialized, &launch_agent)
        .map_err(|error| format!("更新 macOS 登录项配置失败：{error}"))?;
    let temporary_path = agent_path.with_extension(format!("plist.{}.tmp", std::process::id()));
    fs::write(&temporary_path, serialized)
        .map_err(|error| format!("写入 macOS 登录项配置失败：{error}"))?;
    if let Err(error) = fs::rename(&temporary_path, &agent_path) {
        let _ = fs::remove_file(&temporary_path);
        return Err(format!("保存 macOS 登录项配置失败：{error}"));
    }

    Ok(())
}

fn set_autostart_enabled(app: &AppHandle, enabled: bool) -> Result<(), String> {
    let manager = app.autolaunch();
    let result = if enabled {
        manager.enable().and_then(|()| {
            #[cfg(target_os = "macos")]
            if let Err(error) = associate_autostart_agent_with_app(app) {
                let _ = manager.disable();
                return Err(tauri_plugin_autostart::Error::Anyhow(error));
            }
            Ok(())
        })
    } else {
        manager.disable()
    };
    result.map_err(|error| format!("设置开机启动失败：{error}"))?;
    log_console(
        "app-lifecycle",
        if enabled {
            "已开启开机启动"
        } else {
            "已关闭开机启动"
        },
    );
    Ok(())
}

/// 设置页：开机启动是否打开。
#[tauri::command]
fn get_autostart(app: AppHandle) -> Result<bool, String> {
    app.autolaunch()
        .is_enabled()
        .map_err(|error| format!("读取开机启动状态失败：{error}"))
}

/// 设置页：打开或关闭开机启动，返回设置后的状态。
#[tauri::command]
fn set_autostart(app: AppHandle, enabled: bool) -> Result<bool, String> {
    set_autostart_enabled(&app, enabled)?;
    get_autostart(app)
}

#[cfg(not(target_os = "macos"))]
fn build_tray(app: &mut tauri::App) -> tauri::Result<()> {
    let open_item = MenuItem::with_id(app, "open-main", "打开主界面", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let exit_item = MenuItem::with_id(app, "exit-app", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open_item, &separator, &exit_item])?;

    TrayIconBuilder::with_id("main-tray")
        .icon(tauri::include_image!("./icons/44x44.png"))
        .icon_as_template(false)
        .tooltip("Splat3 Insight")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "open-main" => show_main_window(app),
            "exit-app" => app.exit(0),
            _ => {}
        })
        .build(app)?;

    Ok(())
}

pub fn run() {
    tauri::Builder::default()
        // 记录详情里的图片：splat3img://localhost/<路径>?src=<原链接>，按图片本身缓存在本地。
        .register_asynchronous_uri_scheme_protocol(
            image_cache::SCHEME,
            |ctx, request, responder| {
                let Some(cache) = ctx
                    .app_handle()
                    .try_state::<Arc<image_cache::ImageCache>>()
                    .map(|state| Arc::clone(&state))
                else {
                    responder.respond(
                        tauri::http::Response::builder()
                            .status(503)
                            .header(tauri::http::header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                            .body(Vec::new())
                            .unwrap_or_default(),
                    );
                    return;
                };
                let path = request.uri().path().to_owned();
                let query = request.uri().query().map(ToOwned::to_owned);
                tauri::async_runtime::spawn(async move {
                    let (status, content_type, body) =
                        image_cache::respond(&cache, &path, query.as_deref()).await;
                    let response = tauri::http::Response::builder()
                        .status(status)
                        .header(tauri::http::header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                        .header(tauri::http::header::CONTENT_TYPE, content_type)
                        .header(
                            tauri::http::header::CACHE_CONTROL,
                            "max-age=31536000, immutable",
                        )
                        .body(body)
                        .unwrap_or_default();
                    responder.respond(response);
                });
            },
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .app_name(AUTOSTART_APP_NAME)
                .args(["--background"])
                .build(),
        )
        .setup(|app| {
            let launch_in_background =
                std::env::args_os().any(|argument| argument == "--background");
            #[cfg(target_os = "macos")]
            if app.autolaunch().is_enabled().unwrap_or(false) {
                if let Err(error) = associate_autostart_agent_with_app(app.handle()) {
                    log_console_error(
                        "app-lifecycle",
                        &format!("修复 macOS 登录项标识失败：{error}"),
                    );
                }
            }
            let config_dir = app.path().app_config_dir()?;
            let preferences_path = config_dir.join("preferences.json");
            let preferences = match load_app_preferences(&preferences_path) {
                Ok(preferences) => preferences,
                Err(error) => {
                    log_console_error("app-lifecycle", &error);
                    AppPreferences::default()
                }
            };
            let saved_network_proxy =
                match normalize_network_proxy_settings(preferences.network_proxy.clone()) {
                    Ok(settings) => settings,
                    Err(error) => {
                        log_console_error(
                            "network-proxy",
                            &format!("已忽略无效的代理设置：{error}"),
                        );
                        NetworkProxySettings::default()
                    }
                };
            let network_proxy = Arc::new(RwLock::new(saved_network_proxy));
            let obs_defeat_selection: overlay_server::DefeatSelection =
                Arc::new(RwLock::new(overlay_server::normalize_defeat_selection(
                    preferences.obs_defeat_counts_show.clone(),
                )));

            let main_window = app
                .get_webview_window("main")
                .ok_or_else(|| std::io::Error::other("主窗口未创建"))?;

            let metadata_path = config_dir.join("accounts.json");
            let history_dir = config_dir.join("history");
            let mut registry = AccountRegistry::load(
                &metadata_path,
                CachedSecretStore::new(FileSecretStore::new(config_dir.join("credentials"))),
            )
            .map_err(std::io::Error::other)?;
            for account_id in registry.pending_account_deletions().to_vec() {
                let display_name = registry
                    .accounts()
                    .iter()
                    .find(|account| account.account_id == account_id)
                    .map(|account| account.display_name.clone())
                    .unwrap_or_else(|| "未知账号".to_owned());
                let cleanup = history_store::delete_account(&history_dir, &account_id)
                    .and_then(|()| registry.remove(&account_id))
                    .and_then(|()| registry.clear_account_deletion_pending(&account_id));
                if let Err(error) = cleanup {
                    log_console_error(
                        "account-delete-recovery",
                        &format!("账号“{display_name}”删除未完成：{error}"),
                    );
                } else {
                    log_console(
                        "account-delete-recovery",
                        &format!("账号“{display_name}”上次未完成的删除已完成"),
                    );
                }
            }
            let fact_account_ids: Vec<String> = registry
                .accounts()
                .iter()
                .map(|account| account.account_id.clone())
                .collect();
            let registry = Arc::new(Mutex::new(registry));
            let sync_runtime = Arc::new(SyncRuntime::new());
            let sync_trigger = Arc::new(sync_schedule::SyncTrigger::default());
            // OBS 开始显示卡片时立即同步一次，之后按较短的间隔同步。
            let obs_activity = {
                let sync_trigger = Arc::clone(&sync_trigger);
                sync_schedule::ObsActivity::new(move || {
                    sync_trigger.request(sync_schedule::SyncReason::CardRequest)
                })
            };
            warm_up_history(history_dir.clone(), fact_account_ids);
            let initial_proxy_address = network_proxy
                .read()
                .ok()
                .and_then(|settings| settings.effective_address().map(ToOwned::to_owned));
            let image_cache = match splat3_widget_core::images::ImageClient::with_proxy(
                initial_proxy_address.as_deref(),
            ) {
                Ok(client) => {
                    let image_cache = Arc::new(image_cache::ImageCache {
                        dir: config_dir.join("image-cache"),
                        client: RwLock::new(client),
                    });
                    tauri::async_runtime::spawn(image_cache::run_warm_up(
                        history_dir.clone(),
                        Arc::clone(&image_cache),
                    ));
                    app.manage(Arc::clone(&image_cache));
                    Some(image_cache)
                }
                Err(error) => {
                    log_console_error("image-cache", &error);
                    None
                }
            };
            let overlay_service = overlay_server::OverlayServiceController::new(
                overlay_server::OverlayServerConfig {
                    accounts_path: metadata_path,
                    history_dir: history_dir.clone(),
                    activity: obs_activity.clone(),
                    sync_runtime: Some(Arc::clone(&sync_runtime)),
                    image_cache,
                    defeat_selection: Arc::clone(&obs_defeat_selection),
                },
            );
            let initial_mode =
                normalize_app_mode(preferences.app_mode.as_deref().unwrap_or("standard"));
            app.manage(AppState {
                registry: Arc::clone(&registry),
                login_attempt: Mutex::new(None),
                auth_log_path: config_dir.join("auth.log"),
                history_dir: history_dir.clone(),
                preferences_path: preferences_path.clone(),
                window_mode: Mutex::new(initial_mode.to_owned()),
                network_proxy: Arc::clone(&network_proxy),
                sync_runtime: Arc::clone(&sync_runtime),
                sync_trigger: Arc::clone(&sync_trigger),
                overlay_service: overlay_service.clone(),
                obs_defeat_selection,
            });
            app.manage(app_update::PendingUpdate::default());
            if let Err(error) =
                restore_window_placement_for_mode(&main_window, initial_mode, &preferences)
            {
                log_console_error("app-window", &error);
            }

            overlay_service.start().map_err(std::io::Error::other)?;

            #[cfg(not(target_os = "macos"))]
            build_tray(app)?;
            if !launch_in_background {
                main_window.show()?;
            }
            start_background_sync(
                app.handle().clone(),
                registry,
                history_dir,
                config_dir.join("auth.log"),
                sync_runtime,
                sync_trigger,
                network_proxy,
                obs_activity,
            );
            app_update::start_background_checks(app.handle().clone());

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                save_main_window_placement(window.app_handle());
                api.prevent_close();
                if let Err(error) = window.emit("main-close-requested", ()) {
                    log_console_error(
                        "app-lifecycle",
                        &format!("通知前端处理窗口关闭失败：{error}"),
                    );
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_accounts,
            get_sync_status,
            get_export_directory,
            get_log_directory,
            open_log_directory,
            get_network_proxy_settings,
            save_network_proxy_settings,
            test_network_proxy,
            choose_export_directory,
            export_history,
            import_history,
            save_share_image,
            get_autostart,
            set_autostart,
            remove_account,
            get_overlay_service_status,
            start_overlay_service,
            stop_overlay_service,
            get_obs_defeat_selection,
            save_obs_defeat_selection,
            get_overlay_state,
            get_dashboard_facts,
            get_history_record,
            begin_nintendo_login,
            cancel_nintendo_login,
            complete_nintendo_login,
            refresh_splatnet_tokens,
            request_sync,
            sync_history,
            set_active_account,
            set_window_mode,
            hide_main_window,
            exit_app,
            app_update::get_app_version,
            app_update::check_for_update,
            app_update::install_update,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Splat3 Insight")
        .run(|app, event| match event {
            #[cfg(target_os = "macos")]
            RunEvent::Reopen {
                has_visible_windows,
                ..
            } if should_show_main_window_on_reopen(has_visible_windows) => {
                show_main_window(app);
            }
            RunEvent::ExitRequested { .. } => save_main_window_placement(app),
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    use super::{
        active_account_sync_state, append_timestamped_log, build_account_views,
        choose_saved_display, format_token_refresh_error, history_store, load_app_preferences,
        local_log_timestamp, normalize_app_mode, remove_account_entry, restored_simple_window_size,
        restored_window_size, save_nintendo_login, should_show_main_window_on_reopen,
        store_app_preferences, AppPreferences, HistoryErrorKind, HistorySyncSummary, SavedDisplay,
        SavedWindowPlacement, SyncClaim, SyncError, SyncRuntime, TokenRefreshFailure,
        DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, LOG_BACKUP_COUNT, MAX_LOG_BYTES,
        SIMPLE_WINDOW_HEIGHT, SIMPLE_WINDOW_WIDTH,
    };
    use splat3_widget_core::{
        nintendo_auth::NintendoIdentity, AccountMetadata, AccountRegistry, AccountSecret,
        CachedSecretStore, MemorySecretStore, SecretStore,
    };
    use std::fs;
    #[cfg(target_os = "macos")]
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tempfile::tempdir;

    #[test]
    fn simple_window_size_uses_compact_defaults_and_clamps_to_work_area() {
        assert_eq!(normalize_app_mode("simple"), "simple");
        assert_eq!(normalize_app_mode("standard"), "standard");
        assert_eq!(normalize_app_mode("other"), "standard");
        assert_eq!(
            restored_simple_window_size(None, (1920.0, 1080.0)),
            (SIMPLE_WINDOW_WIDTH, SIMPLE_WINDOW_HEIGHT)
        );
        assert_eq!(
            restored_simple_window_size(Some((620.0, 520.0)), (1920.0, 1080.0)),
            (620.0, 520.0)
        );
        assert_eq!(
            restored_simple_window_size(Some((300.0, 300.0)), (1920.0, 1080.0)),
            (SIMPLE_WINDOW_WIDTH, SIMPLE_WINDOW_HEIGHT)
        );
        assert_eq!(
            restored_simple_window_size(None, (560.0, 460.0)),
            (560.0, 460.0)
        );
    }

    #[test]
    fn share_image_names_are_decoded_and_validated() {
        assert_eq!(
            super::decode_share_filename(
                "Splat3Insight-%E7%9C%9F%E6%A0%BC-2026%E5%B9%B49%E6%9C%88.png"
            )
            .unwrap(),
            "Splat3Insight-真格-2026年9月.png"
        );
        for name in [
            "Splat3Insight-真格.png",
            "Splat3Insight-打工-2026年12月-2027年2月.png",
        ] {
            assert!(super::valid_share_filename(name));
        }
        for name in [
            "other.png",
            "Splat3Insight-a.jpg",
            "Splat3Insight-../a.png",
            "Splat3Insight-a/b.png",
            "Splat3Insight-a\\b.png",
            "Splat3Insight-a\0.png",
            "Splat3Insight-C:a.png",
        ] {
            assert!(!super::valid_share_filename(name), "{name:?}");
        }
        for encoded in ["%", "%2", "%GG", "%FF"] {
            assert!(super::decode_share_filename(encoded).is_err());
        }
        assert!(!super::valid_share_filename(
            &super::decode_share_filename("Splat3Insight-%2E%2E%2Fa.png").unwrap()
        ));
    }

    #[test]
    fn share_image_saves_without_overwriting_and_rejects_non_png() {
        let directory = tempdir().unwrap();
        let filename = "Splat3Insight-真格-2026年9月.png";
        let png = b"\x89PNG\r\n\x1a\nfirst";
        let first = super::write_share_image(directory.path(), filename, png).unwrap();
        let second =
            super::write_share_image(directory.path(), filename, b"\x89PNG\r\n\x1a\nsecond")
                .unwrap();
        let third = super::write_share_image(directory.path(), filename, png).unwrap();
        assert_eq!(first.file_name().unwrap(), filename);
        assert_eq!(
            second.file_name().unwrap(),
            "Splat3Insight-真格-2026年9月 (2).png"
        );
        assert_eq!(
            third.file_name().unwrap(),
            "Splat3Insight-真格-2026年9月 (3).png"
        );
        assert_eq!(fs::read(first).unwrap(), png);
        assert!(super::write_share_image(directory.path(), filename, b"not PNG").is_err());
        assert!(super::write_share_image(directory.path(), "../bad.png", png).is_err());
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 3);
    }

    #[test]
    fn dock_reopen_shows_hidden_main_window() {
        assert!(should_show_main_window_on_reopen(false));
        assert!(!should_show_main_window_on_reopen(true));
    }

    #[test]
    fn preferences_keep_the_window_placement_and_drop_the_old_dock_setting() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("preferences.json");
        // Earlier versions also stored whether to keep the Dock icon.
        fs::write(&path, r#"{"keep_dock_icon":false,"window_placement":null}"#).unwrap();
        assert!(load_app_preferences(&path)
            .unwrap()
            .window_placement
            .is_none());

        let placement = SavedWindowPlacement {
            display: Some(SavedDisplay {
                name: Some("Display A".to_owned()),
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
            }),
            offset_x: 120.0,
            offset_y: 80.0,
            width: 560.0,
            height: 680.0,
            maximized: false,
        };
        store_app_preferences(
            &path,
            &AppPreferences {
                window_placement: Some(placement.clone()),
                ..AppPreferences::default()
            },
        )
        .unwrap();
        let saved = load_app_preferences(&path).unwrap();
        assert_eq!(saved.window_placement, Some(placement));
        assert!(!fs::read_to_string(&path)
            .unwrap()
            .contains("keep_dock_icon"));

        // 旧版本保存的窗口位置没有 maximized 字段时，默认视为非最大化。
        fs::write(
            &path,
            r#"{"window_placement":{"display":null,"offset_x":10.0,"offset_y":20.0,"width":1000.0,"height":700.0}}"#,
        )
        .unwrap();
        let legacy = load_app_preferences(&path).unwrap();
        assert_eq!(legacy.window_placement.map(|p| p.maximized), Some(false));
    }

    #[test]
    fn preferences_remember_the_chosen_export_directory() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("preferences.json");
        // Preferences saved before the setting existed keep exporting to Downloads.
        fs::write(&path, r#"{"window_placement":null}"#).unwrap();
        assert!(load_app_preferences(&path)
            .unwrap()
            .export_directory
            .is_none());

        let chosen = directory.path().join("Backups");
        store_app_preferences(
            &path,
            &AppPreferences {
                export_directory: Some(chosen.clone()),
                ..AppPreferences::default()
            },
        )
        .unwrap();
        assert_eq!(
            load_app_preferences(&path).unwrap().export_directory,
            Some(chosen)
        );
    }

    #[test]
    fn preferences_remember_which_salmonids_the_obs_defeat_card_shows() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("preferences.json");
        // 以前存的设置里没有这一项：全部显示。
        fs::write(&path, r#"{"window_placement":null}"#).unwrap();
        assert!(load_app_preferences(&path)
            .unwrap()
            .obs_defeat_counts_show
            .is_none());

        let show = vec!["enemies:4".to_owned(), "bosses:23".to_owned()];
        store_app_preferences(
            &path,
            &AppPreferences {
                obs_defeat_counts_show: Some(show.clone()),
                ..AppPreferences::default()
            },
        )
        .unwrap();
        assert_eq!(
            load_app_preferences(&path).unwrap().obs_defeat_counts_show,
            Some(show)
        );
    }

    #[test]
    fn saved_window_restores_to_the_matching_display() {
        let saved = SavedDisplay {
            name: Some("External Display".to_owned()),
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let displays = vec![
            SavedDisplay {
                name: Some("Built-in Display".to_owned()),
                x: 0,
                y: 0,
                width: 3024,
                height: 1964,
            },
            saved.clone(),
            SavedDisplay {
                name: Some("External Display".to_owned()),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
        ];

        assert_eq!(choose_saved_display(&saved, &displays), Some(1));
    }

    #[test]
    fn restored_window_size_keeps_saved_sizes_and_replaces_the_old_compact_window() {
        let screen = (1920.0, 1050.0);
        assert_eq!(
            restored_window_size(Some((1400.0, 900.0)), screen),
            (1400.0, 900.0)
        );
        assert_eq!(
            restored_window_size(Some((480.0, 570.0)), screen),
            (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT)
        );
        assert_eq!(restored_window_size(None, (1280.0, 700.0)), (1240.0, 700.0));
        assert_eq!(restored_window_size(Some((2400.0, 1400.0)), screen), screen);
    }

    #[derive(Clone)]
    struct ReadCountingStore {
        get_count: Arc<AtomicUsize>,
        secret: Option<AccountSecret>,
        error: Option<String>,
    }

    impl SecretStore for ReadCountingStore {
        fn put(&self, _account_id: &str, _secret: &AccountSecret) -> Result<(), String> {
            Ok(())
        }

        fn get(&self, _account_id: &str) -> Result<Option<AccountSecret>, String> {
            self.get_count.fetch_add(1, Ordering::Relaxed);
            match &self.error {
                Some(error) => Err(error.clone()),
                None => Ok(self.secret.clone()),
            }
        }

        fn delete(&self, _account_id: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn listing_accounts_does_not_read_any_credentials() {
        let directory = tempdir().unwrap();
        let read_count = Arc::new(AtomicUsize::new(0));
        let store = CachedSecretStore::new(ReadCountingStore {
            get_count: Arc::clone(&read_count),
            secret: None,
            error: None,
        });
        let mut registry =
            AccountRegistry::load(directory.path().join("accounts.json"), store).unwrap();
        for (id, name) in [("a", "Alice"), ("b", "Bob")] {
            registry
                .upsert(
                    AccountMetadata {
                        account_id: id.to_owned(),
                        display_name: name.to_owned(),
                        language: None,
                        country: None,
                        splatnet_ready: Some(true),
                        login_expired: false,
                        created_at_ms: 1,
                        last_used_at_ms: 1,
                    },
                    AccountSecret {
                        session_token: "test-session".to_owned(),
                        game_web_token: Some("test-web".to_owned()),
                        bullet_token: Some("test-bullet".to_owned()),
                    },
                )
                .unwrap();
        }
        registry.set_active("a", 1).unwrap();

        let views = build_account_views(&mut registry, directory.path()).unwrap();

        assert_eq!(views.len(), 2);
        assert!(views
            .iter()
            .all(|account| account.splatnet_ready == Some(true)));
        assert_eq!(read_count.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn removing_an_account_keeps_local_history_unless_asked() {
        let directory = tempdir().unwrap();
        let history_dir = directory.path().join("history");
        let store = CachedSecretStore::new(ReadCountingStore {
            get_count: Arc::new(AtomicUsize::new(0)),
            secret: None,
            error: None,
        });
        let mut registry =
            AccountRegistry::load(directory.path().join("accounts.json"), store).unwrap();
        for id in ["keep", "drop"] {
            registry
                .upsert(
                    AccountMetadata {
                        account_id: id.to_owned(),
                        display_name: id.to_owned(),
                        language: None,
                        country: None,
                        splatnet_ready: Some(true),
                        login_expired: false,
                        created_at_ms: 1,
                        last_used_at_ms: 1,
                    },
                    AccountSecret {
                        session_token: "test-session".to_owned(),
                        game_web_token: None,
                        bullet_token: None,
                    },
                )
                .unwrap();
        }
        let connection = history_store::open_database(&history_dir).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE extension_test_data (account_id TEXT NOT NULL, value TEXT NOT NULL);
                 INSERT INTO extension_test_data VALUES ('keep', 'k'), ('drop', 'd');",
            )
            .unwrap();
        drop(connection);
        // 上次没删完的“连同数据删除”，这次选择保留数据时以这次为准。
        registry.mark_account_deletion_pending("keep").unwrap();

        remove_account_entry(&mut registry, &history_dir, "keep", false).unwrap();
        remove_account_entry(&mut registry, &history_dir, "drop", true).unwrap();

        assert!(registry.accounts().is_empty());
        assert!(registry.pending_account_deletions().is_empty());
        let connection = history_store::open_database(&history_dir).unwrap();
        let remaining: Vec<String> = connection
            .prepare("SELECT account_id FROM extension_test_data ORDER BY account_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(remaining, ["keep"]);
    }

    #[test]
    fn listing_legacy_accounts_does_not_read_credentials() {
        let directory = tempdir().unwrap();
        let read_count = Arc::new(AtomicUsize::new(0));
        let store = ReadCountingStore {
            get_count: Arc::clone(&read_count),
            secret: Some(AccountSecret {
                session_token: "test-session".to_owned(),
                game_web_token: Some("test-web".to_owned()),
                bullet_token: Some("test-bullet".to_owned()),
            }),
            error: None,
        };
        let metadata_path = directory.path().join("accounts.json");
        fs::write(
            &metadata_path,
            r#"{
                "active_account_id":"a",
                "accounts":[
                    {"account_id":"a","display_name":"Alice","created_at_ms":1,"last_used_at_ms":1},
                    {"account_id":"b","display_name":"Bob","created_at_ms":1,"last_used_at_ms":1}
                ]
            }"#,
        )
        .unwrap();
        let mut registry = AccountRegistry::load(&metadata_path, store).unwrap();

        let views = build_account_views(&mut registry, directory.path()).unwrap();

        assert_eq!(read_count.load(Ordering::Relaxed), 0);
        assert_eq!(views[0].splatnet_ready, None);
        assert_eq!(views[1].splatnet_ready, None);
    }

    #[test]
    fn active_account_migrates_legacy_readiness_once() {
        let directory = tempdir().unwrap();
        let read_count = Arc::new(AtomicUsize::new(0));
        let store = CachedSecretStore::new(ReadCountingStore {
            get_count: Arc::clone(&read_count),
            secret: Some(AccountSecret {
                session_token: "test-session".to_owned(),
                game_web_token: Some("test-web".to_owned()),
                bullet_token: Some("test-bullet".to_owned()),
            }),
            error: None,
        });
        let metadata_path = directory.path().join("accounts.json");
        fs::write(
            &metadata_path,
            r#"{
                "active_account_id":"a",
                "accounts":[{
                    "account_id":"a",
                    "display_name":"Alice",
                    "language":null,
                    "country":null,
                    "created_at_ms":1,
                    "last_used_at_ms":1
                }]
            }"#,
        )
        .unwrap();
        let registry = AccountRegistry::load(&metadata_path, store).unwrap();
        let registry = Arc::new(std::sync::Mutex::new(registry));

        assert_eq!(
            active_account_sync_state(&registry).unwrap(),
            Some(("a".to_owned(), true))
        );
        assert_eq!(
            active_account_sync_state(&registry).unwrap(),
            Some(("a".to_owned(), true))
        );
        assert_eq!(read_count.load(Ordering::Relaxed), 1);
        assert_eq!(
            registry.lock().unwrap().accounts()[0].splatnet_ready,
            Some(true)
        );
    }

    #[test]
    fn denied_legacy_keychain_lookup_is_not_retried_on_each_poll() {
        let directory = tempdir().unwrap();
        let read_count = Arc::new(AtomicUsize::new(0));
        let store = ReadCountingStore {
            get_count: Arc::clone(&read_count),
            secret: None,
            error: Some("keychain access denied".to_owned()),
        };
        let metadata_path = directory.path().join("accounts.json");
        fs::write(
            &metadata_path,
            r#"{
                "active_account_id":"a",
                "accounts":[{"account_id":"a","display_name":"Alice","created_at_ms":1,"last_used_at_ms":1}]
            }"#,
        )
        .unwrap();
        let registry = AccountRegistry::load(&metadata_path, store).unwrap();
        let registry = Arc::new(std::sync::Mutex::new(registry));

        assert_eq!(
            active_account_sync_state(&registry).unwrap_err(),
            "keychain access denied"
        );
        assert_eq!(
            active_account_sync_state(&registry).unwrap(),
            Some(("a".to_owned(), false))
        );
        assert_eq!(read_count.load(Ordering::Relaxed), 1);
    }

    /// A Keychain read that waits until the test releases it, like an
    /// authorization prompt nobody has answered yet.
    struct WaitingStore {
        started: std::sync::Mutex<std::sync::mpsc::Sender<()>>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        secret: AccountSecret,
    }

    impl SecretStore for WaitingStore {
        fn put(&self, _account_id: &str, _secret: &AccountSecret) -> Result<(), String> {
            Ok(())
        }

        fn get(&self, _account_id: &str) -> Result<Option<AccountSecret>, String> {
            self.started.lock().unwrap().send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            Ok(Some(self.secret.clone()))
        }

        fn delete(&self, _account_id: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn a_waiting_keychain_read_leaves_the_account_registry_usable() {
        let directory = tempdir().unwrap();
        let (started_sender, started) = std::sync::mpsc::channel();
        let (release, release_receiver) = std::sync::mpsc::channel();
        let store = WaitingStore {
            started: std::sync::Mutex::new(started_sender),
            release: std::sync::Mutex::new(release_receiver),
            secret: AccountSecret {
                session_token: "test-session".to_owned(),
                game_web_token: Some("test-web".to_owned()),
                bullet_token: Some("test-bullet".to_owned()),
            },
        };
        let metadata_path = directory.path().join("accounts.json");
        fs::write(
            &metadata_path,
            r#"{
                "active_account_id":"a",
                "accounts":[{"account_id":"a","display_name":"Alice","created_at_ms":1,"last_used_at_ms":1}]
            }"#,
        )
        .unwrap();
        let registry = AccountRegistry::load(&metadata_path, store).unwrap();
        let registry = Arc::new(std::sync::Mutex::new(registry));

        let poll = {
            let registry = Arc::clone(&registry);
            std::thread::spawn(move || active_account_sync_state(&registry))
        };
        started
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        // While the Keychain read waits, other code can still use the registry.
        let names: Vec<String> = registry
            .try_lock()
            .expect("the registry stays unlocked during a Keychain read")
            .accounts()
            .iter()
            .map(|account| account.display_name.clone())
            .collect();
        assert_eq!(names, ["Alice"]);

        release.send(()).unwrap();
        assert_eq!(poll.join().unwrap().unwrap(), Some(("a".to_owned(), true)));
        assert_eq!(
            registry.lock().unwrap().accounts()[0].splatnet_ready,
            Some(true)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn associates_login_agent_with_app_bundle_identifier() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("Splat3Insight.plist");
        let mut dictionary = plist::Dictionary::new();
        dictionary.insert(
            "Label".to_owned(),
            plist::Value::String("Splat3Insight".to_owned()),
        );
        dictionary.insert(
            "ProgramArguments".to_owned(),
            plist::Value::Array(vec![
                plist::Value::String("/old/path/LegacyExecutable".to_owned()),
                plist::Value::String("--background".to_owned()),
            ]),
        );
        plist::Value::Dictionary(dictionary)
            .to_file_xml(&path)
            .unwrap();

        let expected_executable =
            Path::new("/Applications/Splat3 Insight.app/Contents/MacOS/Splat3Insight");
        super::associate_launch_agent_with_bundle(
            &path,
            "ink.space4.Splat3Insight",
            expected_executable,
        )
        .unwrap();

        let updated = plist::Value::from_file(path).unwrap();
        let dictionary = updated.as_dictionary().unwrap();
        assert_eq!(
            dictionary.get("AssociatedBundleIdentifiers"),
            Some(&plist::Value::Array(vec![plist::Value::String(
                "ink.space4.Splat3Insight".to_owned()
            )]))
        );
        assert_eq!(
            dictionary
                .get("ProgramArguments")
                .and_then(plist::Value::as_array)
                .and_then(|arguments| arguments.first())
                .and_then(plist::Value::as_string),
            expected_executable.to_str()
        );
        assert_eq!(
            dictionary
                .get("ProgramArguments")
                .and_then(plist::Value::as_array)
                .and_then(|arguments| arguments.get(1))
                .and_then(plist::Value::as_string),
            Some("--background")
        );
    }

    #[test]
    fn refreshes_only_for_typed_splatnet_token_expiration_errors() {
        assert!(SyncError::from_history(
            HistoryErrorKind::TokenExpired,
            "对战列表查询失败：HTTP 401".to_owned()
        )
        .is_token_expired());
        assert!(!SyncError::from_history(
            HistoryErrorKind::Other,
            "SplatNet 数据请求失败（HTTP 401）".to_owned()
        )
        .is_token_expired());
        assert!(!SyncError::from_history(
            HistoryErrorKind::Other,
            "SplatNet 数据请求失败（HTTP 429）".to_owned()
        )
        .is_token_expired());
    }

    #[test]
    fn transient_nintendo_refresh_failures_do_not_request_a_new_login() {
        let message = format_token_refresh_error(&TokenRefreshFailure::Failed(
            "连接 Nintendo 账号服务失败，请检查网络后重试".to_owned(),
        ));
        assert!(message.contains("稍后重试"));
        assert!(!message.contains("请重新登录"));
    }

    #[test]
    fn token_refresh_notifications_distinguish_expired_login_from_other_failures() {
        use super::auth_notifications::AuthFailure;

        assert_eq!(
            TokenRefreshFailure::NintendoSessionExpired("private details".to_owned())
                .notification_kind(),
            AuthFailure::NintendoSessionExpired
        );
        assert_eq!(
            TokenRefreshFailure::Failed("private details".to_owned()).notification_kind(),
            AuthFailure::SplatNetAuthorization
        );
    }

    #[test]
    fn rejected_nintendo_session_token_requests_a_new_login() {
        let message = format_token_refresh_error(&TokenRefreshFailure::NintendoSessionExpired(
            "Nintendo 账号授权失败（HTTP 400）：error=invalid_grant；error_description=Invalid session token".to_owned()
        ));
        assert!(message.contains("invalid_grant"));
        assert!(message.contains("Invalid session token"));
        assert!(message.contains("请重新登录"));
    }

    fn nintendo_identity(account_id: &str, name: &str, session_token: &str) -> NintendoIdentity {
        NintendoIdentity {
            account_id: account_id.to_owned(),
            display_name: name.to_owned(),
            language: None,
            country: None,
            birthday: "2000-01-01".to_owned(),
            id_token: "test-id-token".to_owned(),
            session_token: session_token.to_owned(),
        }
    }

    #[test]
    fn signing_in_again_updates_the_expired_account_in_place() {
        let directory = tempdir().unwrap();
        let mut registry = AccountRegistry::load(
            directory.path().join("accounts.json"),
            MemorySecretStore::default(),
        )
        .unwrap();
        let login = |id, name, token| nintendo_identity(id, name, token);
        assert!(
            !save_nintendo_login(&mut registry, login("a", "Alice", "a-old"), None, 1).unwrap()
        );
        assert!(!save_nintendo_login(&mut registry, login("b", "Bob", "b-old"), None, 2).unwrap());
        assert_eq!(registry.active_account_id(), Some("b"));
        registry.mark_login_expired("a").unwrap();
        let alice = |registry: &AccountRegistry<MemorySecretStore>| {
            registry
                .accounts()
                .iter()
                .find(|account| account.account_id == "a")
                .cloned()
                .unwrap()
        };
        let views = build_account_views(&mut registry, directory.path()).unwrap();
        assert_eq!(
            views
                .iter()
                .map(|account| (account.account_id.as_str(), account.login_expired))
                .collect::<Vec<_>>(),
            [("a", true), ("b", false)]
        );

        // 浏览器里登录的是别的账号：不保存，要重新登录的账号保持原样。
        let error =
            save_nintendo_login(&mut registry, login("c", "Carol", "c"), Some("a"), 3).unwrap_err();
        assert!(error.contains("“Carol”") && error.contains("“Alice”"));
        assert_eq!(registry.accounts().len(), 2);
        assert_eq!(registry.get_secret("c").unwrap(), None);
        assert!(alice(&registry).login_expired);

        // 同一个账号：换上新的登录信息，不切换当前账号，沿用原来的添加时间。
        assert!(
            save_nintendo_login(&mut registry, login("a", "Alice", "a-new"), Some("a"), 4).unwrap()
        );
        assert_eq!(registry.active_account_id(), Some("b"));
        assert!(!alice(&registry).login_expired);
        assert_eq!(alice(&registry).splatnet_ready, Some(false));
        assert_eq!(alice(&registry).created_at_ms, 1);
        assert_eq!(
            registry.get_secret("a").unwrap().unwrap().session_token,
            "a-new"
        );

        // 用「添加账号」登录已在列表里的账号：同样原地更新，并设为当前账号。
        assert!(
            !save_nintendo_login(&mut registry, login("a", "Alice", "a-again"), None, 5).unwrap()
        );
        assert_eq!(registry.active_account_id(), Some("a"));
        assert_eq!(registry.accounts().len(), 2);
        assert_eq!(alice(&registry).created_at_ms, 1);
    }

    #[test]
    fn local_log_timestamp_contains_timezone_offset() {
        let timestamp = local_log_timestamp();
        assert_eq!(timestamp.len(), 30);
        assert!(matches!(timestamp.as_bytes()[24], b'+' | b'-'));
        assert_eq!(timestamp.as_bytes()[27], b':');
    }

    #[test]
    fn sync_runtime_joins_duplicate_account_requests() {
        let runtime = SyncRuntime::new();
        let SyncClaim::Owner(owner) = runtime.claim_or_join("account-a").unwrap() else {
            panic!("first request should own the sync");
        };
        let SyncClaim::Owner(other_account) = runtime.claim_or_join("account-b").unwrap() else {
            panic!("different accounts should sync independently");
        };
        let SyncClaim::Join(joiner) = runtime.claim_or_join("account-a").unwrap() else {
            panic!("duplicate request should join the existing sync");
        };

        let result = HistorySyncSummary {
            battle_count: 4,
            coop_count: 2,
            fetched_at_ms: 123,
            added_battle_count: 1,
            added_coop_count: 0,
            records_updated: false,
        };
        runtime.complete("account-a", &owner, Ok(result.clone()));

        assert_eq!(joiner.borrow().as_ref(), Some(&Ok(result)));
        assert!(matches!(
            runtime.claim_or_join("account-a").unwrap(),
            SyncClaim::Owner(_)
        ));
        runtime.complete("account-b", &other_account, Err("test complete".to_owned()));
        drop(other_account);
    }

    #[test]
    fn sync_runtime_keeps_the_web_view_version_until_cleared() {
        let runtime = SyncRuntime::new();
        assert_eq!(runtime.web_view_version(), None);

        runtime.set_web_view_version(Some("10.0.0-88706e32"));
        assert_eq!(
            runtime.web_view_version().as_deref(),
            Some("10.0.0-88706e32")
        );
        runtime.set_web_view_version(None);
        assert_eq!(runtime.web_view_version(), None);
    }

    #[test]
    fn sync_runtime_checks_the_coop_record_once_per_launch_and_after_failures() {
        let runtime = SyncRuntime::new();
        assert!(!runtime.coop_record_checked("account"));

        runtime.set_coop_record_checked("account", true);
        assert!(runtime.coop_record_checked("account"));
        assert!(!runtime.coop_record_checked("other"));

        runtime.set_coop_record_checked("account", false);
        assert!(!runtime.coop_record_checked("account"));
    }

    #[test]
    fn rotates_logs_into_bounded_backups() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("app.log");
        fs::write(&path, vec![b'x'; MAX_LOG_BYTES as usize]).unwrap();
        for index in 1..=LOG_BACKUP_COUNT {
            fs::write(
                format!("{}.{}", path.display(), index),
                format!("backup-{index}"),
            )
            .unwrap();
        }

        append_timestamped_log(&path, "test", "rotated");

        assert!(path.exists());
        assert_eq!(
            fs::read_to_string(format!("{}.1", path.display()))
                .unwrap()
                .len(),
            MAX_LOG_BYTES as usize
        );
        assert_eq!(
            fs::read_to_string(format!("{}.2", path.display())).unwrap(),
            "backup-1"
        );
        assert_eq!(
            fs::read_to_string(format!("{}.3", path.display())).unwrap(),
            "backup-2"
        );
        assert!(!path.with_extension("log.4").exists());
    }
}
