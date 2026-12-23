use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::Duration;

use super::StandaloneError;
use super::control::{Action, RuntimeStatus};
use super::handoff::{self, Destination};
use super::ports::Ports;
use super::settings::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayHealth {
    Running,
    Busy,
    Attention,
    Error,
}

impl TrayHealth {
    pub fn label(self) -> &'static str {
        match self {
            TrayHealth::Running => "Running",
            TrayHealth::Busy => "Busy",
            TrayHealth::Attention => "Attention",
            TrayHealth::Error => "Error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItemModel {
    pub action: Option<Action>,
    pub label: String,
    pub checked: bool,
    pub enabled: bool,
    pub separator: bool,
}

/// Pure tray menu model: status text, item order, checked state, and
/// locked gating derived from one authoritative `RuntimeStatus`
/// snapshot. The native loop renders exactly this model and sends the
/// chosen `Action` to the supervisor; all logic here is testable
/// without a display.
#[derive(Clone, Debug)]
pub struct MenuModel {
    status: RuntimeStatus,
}

impl MenuModel {
    pub fn new(status: RuntimeStatus) -> Self {
        Self { status }
    }

    pub fn health(&self) -> TrayHealth {
        if self.status.busy {
            return TrayHealth::Busy;
        }
        if self.status.services.is_empty() || self.status.services.iter().all(|service| !service.running) {
            return TrayHealth::Error;
        }
        if self.status.services.iter().all(|service| service.running) {
            TrayHealth::Running
        } else {
            TrayHealth::Attention
        }
    }

    pub fn status_text(&self) -> String {
        let locked = if self.status.locked { " · Locked" } else { "" };
        format!(
            "{} · 127.0.0.1:{}{locked}",
            self.health().label(),
            self.status.ports.http
        )
    }

    pub fn version_text(&self) -> String {
        format!("Version {}", env!("CARGO_PKG_VERSION"))
    }

    pub fn last_checked_text(&self) -> Option<String> {
        if !self.status.scheduled_scans {
            return None;
        }
        let checked = self.status.last_scan_checked_at?;
        Some(format!("Last checked {}", format_elapsed(unix_now_secs() - checked)))
    }

    pub fn allowed(&self, action: Action) -> bool {
        !self.status.locked || action.allowed_when_locked()
    }

    fn open_available(&self) -> bool {
        !self.status.busy
            && self
                .status
                .services
                .iter()
                .any(|service| service.name == "http" && service.running)
    }

    pub fn items(&self) -> Vec<MenuItemModel> {
        let item = |action: Action, label: &str| {
            let mut enabled = self.allowed(action);
            if matches!(
                action,
                Action::OpenDashboard | Action::OpenCv | Action::OpenSettings | Action::ShowUpdate
            ) {
                enabled &= self.open_available();
            }
            MenuItemModel {
                action: Some(action),
                label: label.to_string(),
                checked: false,
                enabled,
                separator: false,
            }
        };
        let separator = || MenuItemModel {
            action: None,
            label: String::new(),
            checked: false,
            enabled: false,
            separator: true,
        };
        let mut scheduled = item(Action::ToggleScheduled, "Scheduled Scans");
        scheduled.checked = self.status.scheduled_scans;
        let mut startup = item(Action::ToggleStartup, "Launch at Startup");
        startup.checked = self.status.login_startup;
        let mut retry = item(Action::Retry, "Retry");
        retry.enabled =
            self.allowed(Action::Retry) && matches!(self.health(), TrayHealth::Attention | TrayHealth::Error);
        let mut force_quit = item(Action::ForceQuit, "Force Quit");
        force_quit.enabled = self.status.busy && self.allowed(Action::ForceQuit);

        let mut entries = vec![
            MenuItemModel {
                action: None,
                label: self.status_text(),
                checked: false,
                enabled: false,
                separator: false,
            },
            MenuItemModel {
                action: None,
                label: self.version_text(),
                checked: false,
                enabled: false,
                separator: false,
            },
            separator(),
            item(Action::OpenDashboard, "Dashboard"),
            item(Action::OpenCv, "Open CV"),
            item(Action::OpenBrowser, "Open Automation Browser"),
            scheduled,
        ];
        if let Some(label) = self.last_checked_text() {
            entries.push(MenuItemModel {
                action: None,
                label,
                checked: false,
                enabled: false,
                separator: false,
            });
        }
        entries.extend([
            separator(),
            item(Action::OpenData, "Open Data Folder"),
            item(Action::OpenLogs, "View Logs"),
            startup,
            match &self.status.update_version {
                Some(version) => item(Action::ShowUpdate, &format!("Update {version} available")),
                None => item(Action::ShowUpdate, "Updates"),
            },
            separator(),
            item(Action::OpenSettings, "Settings"),
            retry,
            item(Action::Restart, "Restart"),
            item(Action::Quit, "Quit"),
            force_quit,
        ]);
        entries
    }
}

fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

pub fn format_elapsed(seconds: i64) -> String {
    let seconds = seconds.max(0);
    for (size, unit) in [
        (365 * 86_400, "y"),
        (30 * 86_400, "mo"),
        (86_400, "d"),
        (3_600, "h"),
        (60, "m"),
        (1, "s"),
    ] {
        if seconds >= size {
            return format!("{}{} ago", seconds / size, unit);
        }
    }
    "0s ago".to_string()
}

/// Manual launches open the browser when the preference allows; a
/// login-startup launch never does (it exists to stay quiet).
pub fn should_auto_open(login_startup: bool, settings: &Settings) -> bool {
    !login_startup && settings.open_browser_on_launch
}

/// What a second launch should ask the running owner for: a manual
/// launch reopens the dashboard; a `--login-startup` launch against
/// an already-running instance stays completely quiet.
pub fn second_launch_action(login_startup: bool) -> Option<Action> {
    if login_startup {
        None
    } else {
        Some(Action::OpenDashboard)
    }
}

/// Flip the scheduled-scans preference through the same lock-guarded
/// revision API as the web handler, so tray and browser always read
/// one authoritative revision.
pub fn toggle_scheduled(config: &Path) -> Result<Settings, StandaloneError> {
    Settings::apply_general(config, |settings| settings.scheduled_scans = !settings.scheduled_scans)
        .map_err(StandaloneError::from)
}

/// Lock-relevant database facts read straight from the workspace DB
/// (read-only): whether password protection is on, the current
/// session epoch, and how many **unexpired** owner sessions exist.
/// Expired rows linger until the framework garbage-collects them, so
/// counting raw rows would report "unlocked" for a workspace whose
/// only sessions are already dead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockState {
    pub password_enabled: bool,
    pub session_epoch: i64,
    pub valid_owner_sessions: usize,
}

/// Ambient session lifetime in seconds: `SESSION_LIFETIME` (minutes)
/// when the environment provides it, else the framework default of 120
/// minutes. Server mode pins its canonical lifetime instead.
pub(crate) fn session_lifetime_secs() -> i64 {
    std::env::var("SESSION_LIFETIME")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|minutes| *minutes > 0)
        .map_or(120 * 60, |minutes| minutes * 60)
}

pub fn read_lock_state(database: &Path) -> Option<LockState> {
    read_lock_state_with_lifetime(database, session_lifetime_secs())
}

pub fn read_lock_state_with_lifetime(database: &Path, lifetime_secs: i64) -> Option<LockState> {
    let connection =
        rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    connection.busy_timeout(Duration::from_millis(200)).ok()?;
    let (user_id, password_enabled, session_epoch): (i64, i64, i64) = connection
        .query_row(
            "SELECT user_id, password_enabled, session_epoch FROM local_workspaces WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .ok()?;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default();
    let valid_after = now_secs - lifetime_secs;
    // The framework database driver stores the session attributes as
    // a plain JSON map (encryption off by default), including the
    // `local_session_epoch` stamp minted at login. Only sessions
    // stamped at the **current** epoch count as valid: a non-deleted
    // old-epoch row (e.g. rotation kept the current session only, or
    // a lock raced a write) must never read as unlocked. Unparseable
    // or unstamped payloads count as invalid (fail closed).
    let mut statement =
        match connection.prepare("SELECT payload FROM sessions WHERE user_id = ?1 AND last_activity >= ?2") {
            Ok(statement) => statement,
            Err(_) => return None,
        };
    let payloads = statement
        .query_map(rusqlite::params![user_id, valid_after], |row| row.get::<_, String>(0))
        .ok()?;
    let valid_owner_sessions = payloads
        .filter_map(Result::ok)
        .filter(|payload| payload_epoch_matches(payload, session_epoch))
        .count();
    Some(LockState {
        password_enabled: password_enabled != 0,
        session_epoch,
        valid_owner_sessions,
    })
}

/// Unix seconds of the newest fetch across enabled scan sources, if
/// any source has been fetched. Missing tables or databases simply
/// report no timestamp (the tray hides the line).
pub fn read_last_scan_checked_at(database: &Path) -> Option<i64> {
    let connection =
        rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    connection.busy_timeout(Duration::from_millis(200)).ok()?;
    connection
        .query_row(
            "SELECT MAX(CAST(strftime('%s', last_fetched_at) AS INTEGER)) \
             FROM scan_sources WHERE enabled != 0 AND last_fetched_at IS NOT NULL",
            [],
            |row| row.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten()
}

/// The URL an Open action hands to the OS: a one-use ticket URL for
/// the effective origin (current generation ports, supervisor-resolved
/// config root with `Paths.config` semantics), or — while password
/// protection is on — the plain login page, never a ticket.
pub fn open_destination_url(
    config: &Path,
    generation: &str,
    ports: &Ports,
    database: &Path,
    destination: Destination,
) -> Result<url::Url, StandaloneError> {
    let authority = format!("127.0.0.1:{}", ports.http);
    // Fail closed: when the workspace database cannot be read, the
    // password state is unknown and no ticket may be minted for it.
    let state = read_lock_state(database).ok_or(StandaloneError::BootFailed)?;
    if state.password_enabled {
        return url::Url::parse(&format!("http://{authority}/admin/login"))
            .map_err(|_| StandaloneError::InvalidHandoff);
    }
    handoff::issue_at(config, &authority, destination, generation)
}

/// Issue the handoff and dispatch only the local redirect document
/// to the OS. **No bearer URL ever reaches OS dispatch on any
/// platform**: URL-handler command templates (Windows), helper argv
/// (POSIX), and portal URI lists all receive just a private local
/// file path; the ticket fragment lives solely inside that
/// owner-only document, which meta-refreshes to the effective-origin
/// launch URL in the browser. `dispatch` is the platform opener
/// (`open_path` in production; a recorder in tests).
pub fn open_destination_file(
    config: &Path,
    generation: &str,
    ports: &Ports,
    database: &Path,
    destination: Destination,
    dispatch: &dyn Fn(&Path) -> Result<(), StandaloneError>,
) -> Result<PathBuf, StandaloneError> {
    let authority = format!("127.0.0.1:{}", ports.http);
    let state = read_lock_state(database).ok_or(StandaloneError::BootFailed)?;
    let path = if state.password_enabled {
        let mut random = [0u8; 8];
        getrandom::fill(&mut random).map_err(|_| StandaloneError::BootFailed)?;
        let stem = format!(
            "login-{}",
            random.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
        );
        handoff::write_redirect_html(config, generation, &format!("http://{authority}/admin/login"), &stem)?
    } else {
        handoff::issue_html_at(config, &authority, destination, generation)?
    };
    dispatch(&path)?;
    Ok(path)
}

fn payload_epoch_matches(payload: &str, epoch: i64) -> bool {
    serde_json::from_str::<serde_json::Value>(payload)
        .ok()
        .and_then(|value| {
            value
                .get(crate::models::SESSION_EPOCH_KEY)
                .and_then(serde_json::Value::as_i64)
        })
        == Some(epoch)
}

/// Open a supervisor-known folder (or the handoff redirect document)
/// with the OS file manager/browser through native APIs that receive
/// only the local path: `NSWorkspace` on macOS, `ShellExecuteW`
/// in-process on Windows, and the xdg-desktop-portal `OpenFile(fd)`
/// method on other Unix. No helper argv, no URL dispatch.
pub fn open_path(path: &Path) -> Result<(), StandaloneError> {
    if !path.is_absolute() {
        return Err(StandaloneError::BootFailed);
    }
    open_path_native(path)
}

#[cfg(target_os = "macos")]
fn open_path_native(path: &Path) -> Result<(), StandaloneError> {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};

    let text = NSString::from_str(&path.to_string_lossy());
    let ns_url = NSURL::fileURLWithPath(&text);
    if NSWorkspace::sharedWorkspace().openURL(&ns_url) {
        Ok(())
    } else {
        Err(StandaloneError::BootFailed)
    }
}

#[cfg(windows)]
fn open_path_native(path: &Path) -> Result<(), StandaloneError> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, h};

    // Only the local path crosses into the shell call; ticket URLs
    // live exclusively inside the redirect document.
    let file = HSTRING::from(path.to_string_lossy().as_ref());
    let result = unsafe { ShellExecuteW(None, h!("open"), &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if (result.0 as isize) > 32 {
        Ok(())
    } else {
        Err(StandaloneError::BootFailed)
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_path_native(path: &Path) -> Result<(), StandaloneError> {
    // xdg-desktop-portal `OpenURI.OpenFile(parent_window, fd, options)`
    // handles local files and directories alike (official portal docs,
    // interface v5). The parent window identifier is empty (the tray
    // has no toplevel) and the request handle token travels in
    // `options`, not as the parent argument. The FD crosses as
    // zvariant's serializable `Fd` wrapper — raw `std` FDs do not
    // implement the D-Bus body serialization. This body was verified
    // by an isolated `cargo check` against the pinned zbus 4.4.0 /
    // zvariant 4.2.0 (blocking API); see the task report.
    use std::os::fd::AsFd as _;

    let file = std::fs::File::open(path).map_err(|_| StandaloneError::BootFailed)?;
    let fd = zbus::zvariant::Fd::Owned(
        file.as_fd()
            .try_clone_to_owned()
            .map_err(|_| StandaloneError::BootFailed)?,
    );
    let connection = zbus::blocking::Connection::session().map_err(|_| StandaloneError::BootFailed)?;
    let token = format!(
        "cv_open_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    );
    let options: std::collections::HashMap<&str, zbus::zvariant::Value<'_>> =
        std::collections::HashMap::from([("handle_token", zbus::zvariant::Value::new(token.as_str()))]);
    connection
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.OpenURI"),
            "OpenFile",
            &("", fd, &options),
        )
        .map_err(|_| StandaloneError::BootFailed)?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", windows, unix)))]
fn open_path_native(_path: &Path) -> Result<(), StandaloneError> {
    Err(StandaloneError::BootFailed)
}

/// Fixed notification kinds. Copy is static text only: no names,
/// postings, addresses, or tokens can reach a lock-screen surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationKind {
    Attention,
    Locked,
    Started,
    Update,
}

impl NotificationKind {
    pub fn texts(self) -> (&'static str, &'static str) {
        match self {
            NotificationKind::Attention => ("CV", "Attention is needed. Open CV for details."),
            NotificationKind::Locked => ("CV", "The workspace is locked."),
            NotificationKind::Started => ("CV", "CV is ready."),
            NotificationKind::Update => ("CV", "An update is available. Open CV for details."),
        }
    }
}

pub trait Notifier {
    fn notify(&self, kind: NotificationKind) -> Result<(), StandaloneError>;
}

pub struct SystemNotifier;

impl Notifier for SystemNotifier {
    fn notify(&self, kind: NotificationKind) -> Result<(), StandaloneError> {
        let (title, body) = kind.texts();
        let mut notification = notify_rust::Notification::new();
        notification.summary(title).body(body).appname("CV");
        notification.show().map_err(|_| StandaloneError::BootFailed)?;
        Ok(())
    }
}

/// Send a notification only when the preference allows it. OS denial
/// (missing service, permission refused) is silently obeyed.
pub fn notify_with<N: Notifier>(notifier: &N, settings: &Settings, kind: NotificationKind) {
    if settings.notifications {
        let _ = notifier.notify(kind);
    }
}

/// Headless fallback used when no tray can be created: block until
/// the supervisor closes the status channel. Web controls and a
/// second launch keep working without any indicator.
pub fn block_until_closed(status: Receiver<RuntimeStatus>) -> ExitCode {
    while status.recv().is_ok() {}
    ExitCode::SUCCESS
}

fn action_id(action: Action) -> &'static str {
    match action {
        Action::OpenDashboard => "open_dashboard",
        Action::OpenCv => "open_cv",
        Action::OpenSettings => "open_settings",
        Action::ToggleScheduled => "toggle_scheduled",
        Action::OpenBrowser => "open_browser",
        Action::Restart => "restart",
        Action::OpenData => "open_data",
        Action::OpenLogs => "open_logs",
        Action::OpenStorage(_)
        | Action::Relocate(_)
        | Action::ClearCache
        | Action::ExportWorkspace
        | Action::InspectWorkspace
        | Action::ConfirmRestore
        | Action::CheckUpdates
        | Action::DownloadUpdate(_)
        | Action::InstallUpdate(_)
        | Action::DismissUpdate(_) => {
            unreachable!("settings-only actions")
        }
        Action::ToggleStartup => "toggle_startup",
        Action::ShowUpdate => "show_update",
        Action::Retry => "retry",
        Action::Quit => "quit",
        Action::ForceQuit => "force_quit",
    }
}

fn action_from_id(id: &str) -> Option<Action> {
    Some(match id {
        "open_dashboard" => Action::OpenDashboard,
        "open_cv" => Action::OpenCv,
        "open_settings" => Action::OpenSettings,
        "toggle_scheduled" => Action::ToggleScheduled,
        "open_browser" => Action::OpenBrowser,
        "restart" => Action::Restart,
        "open_data" => Action::OpenData,
        "open_logs" => Action::OpenLogs,
        "toggle_startup" => Action::ToggleStartup,
        "show_update" => Action::ShowUpdate,
        "retry" => Action::Retry,
        "quit" => Action::Quit,
        "force_quit" => Action::ForceQuit,
        _ => return None,
    })
}

/// Tray icon. macOS uses a monochrome template glyph (opaque document
/// with transparent person/lines) so the system recolors it for the
/// light or dark menu bar; every other platform keeps the site favicon
/// in full color (`public/favicon.ico`, 32×32 entry). See
/// `resources/icons/README.md` for regeneration.
#[cfg(target_os = "macos")]
const TRAY_ICON_RGBA: &[u8] = include_bytes!("../../resources/icons/tray-mac-64.rgba");
#[cfg(target_os = "macos")]
const TRAY_ICON_SIZE: u32 = 64;
#[cfg(not(target_os = "macos"))]
const TRAY_ICON_RGBA: &[u8] = include_bytes!("../../resources/icons/tray-32.rgba");
#[cfg(not(target_os = "macos"))]
const TRAY_ICON_SIZE: u32 = 32;

enum NativeItem {
    Normal(muda::MenuItem),
    Check(muda::CheckMenuItem),
}

/// User event waking the native loop when a menu item is activated
/// (forwarded through muda's handler into tao's proxy, so the loop
/// can sleep instead of polling).
enum Wake {
    Menu(muda::MenuEvent),
}

/// How often the sleeping loop wakes to drain status snapshots. The
/// supervisor publishes every 200ms; menu events wake it instantly.
const STATUS_POLL: Duration = Duration::from_millis(100);

/// Native tray handles kept alive for the whole event loop. Menu
/// content is built once (Linux indicators cannot swap menus) and
/// mutated in place from each new status snapshot.
struct NativeTray {
    initial: RuntimeStatus,
    event_loop: tao::event_loop::EventLoop<Wake>,
    tray: tray_icon::TrayIcon,
    menu: muda::Menu,
    status_item: muda::MenuItem,
    last_checked_item: Option<muda::MenuItem>,
    last_checked_position: usize,
    items: Vec<(Action, NativeItem)>,
}

impl NativeTray {
    fn build(model: &MenuModel) -> Result<Self, ()> {
        // Created inside the caller's `catch_unwind`: on a headless
        // host with no display server this can panic, and the caller
        // falls back to the trayless loop instead of aborting.
        let mut builder = tao::event_loop::EventLoopBuilder::<Wake>::with_user_event();
        let event_loop = builder.build();
        let proxy = event_loop.create_proxy();
        muda::MenuEvent::set_event_handler(Some(Arc::new(move |event| {
            let _ = proxy.send_event(Wake::Menu(event));
        })));
        let menu = muda::Menu::new();
        let status_item = muda::MenuItem::with_id(muda::MenuId::new("status"), model.status_text(), false, None);
        let version_item = muda::MenuItem::with_id(muda::MenuId::new("version"), model.version_text(), false, None);
        menu.append(&status_item).map_err(|_| ())?;
        menu.append(&version_item).map_err(|_| ())?;
        menu.append(&muda::PredefinedMenuItem::separator()).map_err(|_| ())?;

        let mut items = Vec::new();
        let mut next_position = 3usize;
        let mut last_checked_position = 6usize;
        for entry in model.items().into_iter().skip(3) {
            if entry.separator {
                menu.append(&muda::PredefinedMenuItem::separator()).map_err(|_| ())?;
                next_position += 1;
                continue;
            }
            let Some(action) = entry.action else {
                continue;
            };
            let id = muda::MenuId::new(action_id(action));
            if matches!(action, Action::ToggleScheduled | Action::ToggleStartup) {
                let check = muda::CheckMenuItem::with_id(id, entry.label, entry.enabled, entry.checked, None);
                menu.append(&check).map_err(|_| ())?;
                items.push((action, NativeItem::Check(check)));
            } else {
                let normal = muda::MenuItem::with_id(id, entry.label, entry.enabled, None);
                menu.append(&normal).map_err(|_| ())?;
                items.push((action, NativeItem::Normal(normal)));
            }
            next_position += 1;
            if action == Action::ToggleScheduled {
                last_checked_position = next_position;
            }
        }
        let last_checked_item = match model.last_checked_text() {
            Some(label) => {
                let item = muda::MenuItem::with_id(muda::MenuId::new("last_checked"), label, false, None);
                menu.insert(&item, last_checked_position).map_err(|_| ())?;
                Some(item)
            }
            None => None,
        };

        let icon =
            tray_icon::Icon::from_rgba(TRAY_ICON_RGBA.to_vec(), TRAY_ICON_SIZE, TRAY_ICON_SIZE).map_err(|_| ())?;
        let builder = tray_icon::TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_tooltip(model.status_text());
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(icon);
        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_icon(icon);
        let tray = builder.build().map_err(|_| ())?;

        Ok(Self {
            initial: model.status.clone(),
            event_loop,
            tray,
            menu,
            status_item,
            last_checked_item,
            last_checked_position,
            items,
        })
    }

    fn apply(
        menu: &muda::Menu,
        tray: &tray_icon::TrayIcon,
        status_item: &muda::MenuItem,
        last_checked_item: &mut Option<muda::MenuItem>,
        last_checked_position: usize,
        items: &[(Action, NativeItem)],
        model: &MenuModel,
    ) {
        status_item.set_text(model.status_text());
        let _ = tray.set_tooltip(Some(model.status_text()));
        if let Some(label) = model.last_checked_text() {
            if let Some(item) = last_checked_item.as_ref() {
                item.set_text(label);
            } else {
                let item = muda::MenuItem::with_id(muda::MenuId::new("last_checked"), label, false, None);
                if menu.insert(&item, last_checked_position).is_ok() {
                    *last_checked_item = Some(item);
                }
            }
        } else if let Some(item) = last_checked_item.take() {
            let _ = menu.remove(&item);
        }
        let entries = model.items();
        for (action, item) in items {
            let Some(entry) = entries.iter().find(|entry| entry.action == Some(*action)) else {
                continue;
            };
            match item {
                NativeItem::Normal(normal) => {
                    normal.set_enabled(entry.enabled);
                    normal.set_text(&entry.label);
                }
                NativeItem::Check(check) => {
                    check.set_checked(entry.checked);
                    check.set_enabled(entry.enabled);
                }
            }
        }
    }

    fn run_loop(self, actions: Sender<Action>, status: Receiver<RuntimeStatus>) -> ExitCode {
        use tao::platform::run_return::EventLoopExtRunReturn as _;

        let Self {
            initial,
            mut event_loop,
            tray,
            menu,
            status_item,
            mut last_checked_item,
            last_checked_position,
            items,
        } = self;
        let mut model = MenuModel::new(initial);
        // Tray-only app: no Dock icon or app menu; the status item still works.
        #[cfg(target_os = "macos")]
        {
            use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS as _};
            event_loop.set_activation_policy(ActivationPolicy::Accessory);
        }
        let code = event_loop.run_return(|event, _target, control_flow| {
            // Sleep until the next status poll; menu activations wake
            // the loop immediately through the proxy. No busy poll.
            *control_flow = tao::event_loop::ControlFlow::WaitUntil(std::time::Instant::now() + STATUS_POLL);
            match event {
                tao::event::Event::UserEvent(Wake::Menu(menu_event)) => {
                    if let Some(action) = action_from_id(menu_event.id.as_ref())
                        && model.allowed(action)
                    {
                        let _ = actions.send(action);
                    }
                }
                tao::event::Event::MainEventsCleared => match status.try_recv() {
                    Ok(next) => {
                        model = MenuModel::new(next);
                        Self::apply(
                            &menu,
                            &tray,
                            &status_item,
                            &mut last_checked_item,
                            last_checked_position,
                            &items,
                            &model,
                        );
                    }
                    Err(TryRecvError::Disconnected) => {
                        *control_flow = tao::event_loop::ControlFlow::Exit;
                    }
                    Err(TryRecvError::Empty) => {}
                },
                _ => {}
            }
        });
        ExitCode::from(u8::try_from(code).unwrap_or(1))
    }
}

/// Main-thread native tray event loop. Menu events become `Action`s
/// for the supervisor; status snapshots refresh the menu in place.
/// When no indicator can be created (headless, indicator-disabled
/// Linux, missing platform libraries at runtime), falls back to
/// blocking on the status channel so the supervisor and web controls
/// keep running untouched.
pub fn run(actions: Sender<Action>, status: Receiver<RuntimeStatus>) -> ExitCode {
    let initial = match status.recv() {
        Ok(status) => status,
        Err(_) => return ExitCode::SUCCESS,
    };
    let model = MenuModel::new(initial);
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| NativeTray::build(&model)));
    match built {
        Ok(Ok(native)) => native.run_loop(actions, status),
        _ => {
            eprintln!("system tray unavailable; web controls remain available");
            block_until_closed(status)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_icon_matches_declared_dimensions_and_has_alpha_shape() {
        assert_eq!(TRAY_ICON_RGBA.len(), (TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4) as usize);
        let alphas: Vec<u8> = TRAY_ICON_RGBA.as_chunks::<4>().0.iter().map(|px| px[3]).collect();
        assert!(alphas.contains(&255), "icon needs opaque pixels");
        assert!(alphas.contains(&0), "icon needs transparent cutouts");
    }
}
