// Maprisma Notifier: the notification history, the unread count in the bar and do not disturb.
// COSMIC panel applet (popup) and `--window` (KDE, Hyprland: opened by the tray). The desktop's
// own server keeps showing the popups; the recorder (maprisma-notifier-recorder) writes what
// it sees to history.jsonl, which this reads every two seconds.

use cosmic::app::ApplicationExt;
use maprisma_notifier::history::{self, Entry};
use maprisma_notifier::i18n::{language_options, read_pref, set_language, tr, trf, write_pref};
use maprisma_notifier::settings::{self, Settings};
use maprisma_notifier::crash::{self, Crash};
use maprisma_notifier::helpers::{self, Installed};
use maprisma_kit::skin;
use maprisma_kit::{AppInfo, corners, look, shot, update, update_ui, window_size};
mod window_mode;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use cosmic::app::{Core, Task};
use cosmic::applet::cosmic_panel_config::PanelAnchor;
use cosmic::applet::{menu_button, padded_control};
use cosmic::iced::futures::SinkExt;
use cosmic::iced::futures::channel::mpsc;
use cosmic::iced::platform_specific::shell::wayland::commands::popup::destroy_popup;
use cosmic::iced::widget::{container as iced_container, text as iced_text};
use cosmic::iced::{Alignment, Background, Border, Color, Length, Rectangle, Subscription, stream, window};
use cosmic::widget::rectangle_tracker::{RectangleTracker, RectangleUpdate, rectangle_tracker_subscription};
use cosmic::widget::{Id, autosize, button, column, container, divider, icon, mouse_area, row, scrollable, space, text};
use cosmic::{Element, theme};
use serde_json::Value;

const APP_ID: &str = "io.github.ubruckhaus.CosmicMaprismaNotifier";
const UPDATE_APP_TRAY: update::UpdateApp = update::UpdateApp::new(
    "notifier",
    Some("maprisma/notifier"),
    "Maprisma-Notifier",
    env!("CARGO_PKG_VERSION"),
)
.with_catalog_id("notifier")
.with_tray(true);
const UPDATE_APP_WINDOW: update::UpdateApp = update::UpdateApp::new(
    "notifier",
    Some("maprisma/notifier"),
    "Maprisma-Notifier",
    env!("CARGO_PKG_VERSION"),
)
.with_catalog_id("notifier")
.with_tray(false);

const fn update_app_for(window_mode: bool) -> &'static update::UpdateApp {
    if window_mode { &UPDATE_APP_WINDOW } else { &UPDATE_APP_TRAY }
}

struct UpdateState {
    status: update::Status,
    prefs: update::Prefs,
    labels: update_ui::UpdateLabels,
    menu_open: bool,
    busy: bool,
    progress: Option<update::Progress>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
            status: update::Status {
                current: env!("CARGO_PKG_VERSION").into(),
                latest: None,
                skipped: None,
                compat: update::Compat::default(),
                mode: update::InstallMode::Unknown,
                checked_at: None,
                action: update::Action::None,
                error: None,
            },
            prefs: update::Prefs::default(),
            labels: update_ui::UpdateLabels::default(),
            menu_open: false,
            busy: false,
            progress: None,
        }
    }
}
const ICON: &str = "io.github.ubruckhaus.CosmicMaprismaNotifier-symbolic";
const ICON_UNREAD: &str = "io.github.ubruckhaus.CosmicMaprismaNotifier-unread-symbolic";
const ICON_DND: &str = "io.github.ubruckhaus.CosmicMaprismaNotifier-dnd-symbolic";
static AUTOSIZE_ID: LazyLock<Id> = LazyLock::new(|| Id::new("notifier-autosize"));
static NOTE_ID: LazyLock<Id> = LazyLock::new(Id::unique);
// F12 pictures go to ~/Pictures/<this>/ (the app's name, the same in every language).
const SHOT_APP: AppInfo = AppInfo::new(APP_ID, "Maprisma Notifier");

const POPUP_WIDTH: f32 = 400.0;
const POPUP_LIST_HEIGHT: f32 = 460.0;
const DEFAULT_SIZE: (f32, f32) = (420.0, 640.0);
/// Rows drawn per app (the history may hold thousands).
const SHOWN_PER_APP: usize = 50;
const BODY_SHOWN: usize = 300;

/// Toggles the resizable standalone `--window` instance from the COSMIC panel icon.
fn toggle_window() {
    let exe = std::env::current_exe()
        .ok()
        .filter(|p| p.exists())
        .or_else(|| std::env::args_os().next().map(std::path::PathBuf::from));
    let Some(exe) = exe else { return };
    if let Ok(mut child) = std::process::Command::new(exe)
        .arg("--window")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn main() -> cosmic::iced::Result {
    if std::env::args().any(|arg| arg == "--window") {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("D-Bus runtime");
        let Some(_connection) = runtime.block_on(window_mode::claim()).expect("Window D-Bus connection") else {
            // A second `--window` start toggles (layout rule 5a): the open window closes.
            runtime.block_on(window_mode::close_running());
            return Ok(());
        };
        cosmic::app::run::<Notifier<true>>(
            cosmic::app::Settings::default().default_font(look::default_font())
                .size({
                    let (width, height) = window_start_size();
                    cosmic::iced::Size::new(width, height)
                })
                .resizable(Some(8.0))
                .transparent(false)
                .is_daemon(false),
            (),
        )
    } else {
        // COSMIC: the applet keeps the recorder running (KDE and Hyprland: the tray does).
        maprisma_notifier::recorder::supervise();
        look::keep_fonts();
        cosmic::applet::run::<Notifier<false>>(())
    }
}

// The `--window` size: the one the user left it at (layout rule 5a), else the default.
fn window_start_size() -> window_size::Size {
    window_size::parse(read_pref(window_size::KEY).as_ref()).unwrap_or(DEFAULT_SIZE)
}

// ------------------------------------------------------------------------- formatting

/// "08:12" today, "Yesterday 08:12", else "2026-11-10 08:12" (local time).
fn when(entry: &Entry, today: i64) -> String {
    let Some(unix) = history::parse_utc(&entry.time) else { return String::new() };
    let (day, minutes) = settings::local_day_and_minutes(unix);
    let clock = settings::format_time(minutes);
    if day == today {
        clock
    } else if day == today - 1 {
        trf("Yesterday {0}", &[clock])
    } else {
        let t = settings::local_tm(unix);
        format!("{:04}-{:02}-{:02} {clock}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday)
    }
}

/// The line under the title: unread count and do not disturb.
fn status_line(unread: usize, dnd: bool) -> String {
    let count = match unread {
        0 => tr("No unread notifications"),
        1 => tr("1 unread"),
        n => trf("{0} unread", &[n.to_string()]),
    };
    if dnd { format!("{count} · {}", tr("Do not disturb")) } else { count }
}

// ------------------------------------------------------------------------- widgets

fn dim_text(theme: &cosmic::Theme) -> iced_text::Style {
    let mut color = Color::from(theme.cosmic().on_bg_color());
    color.a = 0.6;
    iced_text::Style { color: Some(color), ..Default::default() }
}

fn accent_text(theme: &cosmic::Theme) -> iced_text::Style {
    iced_text::Style { color: Some(Color::from(theme.cosmic().accent_text_color())), ..Default::default() }
}

fn dim<'a>(content: impl Into<std::borrow::Cow<'a, str>> + 'a) -> Element<'a, Message> {
    text::caption(content).class(theme::Text::Custom(dim_text)).into()
}

fn section<'a>(title: String) -> Element<'a, Message> {
    text::caption_heading(title.to_uppercase()).class(theme::Text::Custom(dim_text)).into()
}

/// The unread mark: an accent dot (red for a critical one); muted or read: none.
fn mark<'a>(entry: &Entry, muted: bool) -> Element<'a, Message> {
    let shown = !entry.read && !muted;
    let critical = entry.urgency >= 2;
    let radius = corners::now().pill;
    let style = theme::Container::custom(move |theme: &cosmic::Theme| {
        let color = if !shown {
            Color::TRANSPARENT
        } else if critical {
            Color::from(theme.cosmic().destructive_color())
        } else {
            Color::from(theme.cosmic().accent_color())
        };
        iced_container::Style { background: Some(Background::Color(color)), border: Border { radius: radius.into(), ..Default::default() }, ..Default::default() }
    });
    container(space::horizontal()).width(Length::Fixed(8.0)).height(Length::Fixed(8.0)).class(style).into()
}

// ------------------------------------------------------------------------- the app

#[derive(Default)]
struct Notifier<const WINDOW_MODE: bool> {
    core: Core,
    window_mode: bool,
    popup: Option<window::Id>,
    rectangle: Rectangle,
    tracker: Option<RectangleTracker<u32>>,
    entries: Vec<Entry>,
    settings: Settings,
    resolved_skin: String,
    history_stamp: FileStamp,
    settings_stamp: FileStamp,
    shared_ai_stamp: FileStamp,
    dnd: bool,
    confirm_clear: bool,
    language_open: bool,
    language_error: bool,
    // F12: the note's state, whether a capture is on its way.
    shot: shot::Phase,
    capturing: bool,
    corners_open: bool,
    skin_open: bool,
    setting_error: bool,
    /// The settings page (Language, F12, Corners, App skin, AI helper) is shown instead of the history.
    settings_open: bool,
    resize: window_size::Debounce,
    // Check with AI: the installed helpers (looked up off the UI thread now and then) and the
    // helper all Maprisma apps use (Maprisma Settings → AI), re-read on every tick.
    helpers: Vec<Installed>,
    shared_helper: String,
    ticks: u32,
    // Details / Check with AI could not open a terminal: why.
    open_error: Option<String>,
    updater: UpdateState,
}

#[derive(Debug, Clone)]
enum Message {
    Tick,
    LookRefreshed(bool),
    SaveSize,
    TogglePopup,
    CloseRequested(window::Id),
    Rectangle(RectangleUpdate<u32>),
    WindowClose,
    SetDnd(bool),
    ToggleDnd,
    MarkRead(String),
    MarkAllRead,
    ClearApp(String),
    AskClearAll,
    CancelClear,
    ClearAll,
    OpenSettings,
    Language(String),
    ToggleLanguage,
    ShotKey(window::Id),
    Escape(window::Id),
    Captured(window::Screenshot),
    ShotSaved(Result<shot::Saved, String>),
    NoteInput(String),
    NoteDone,
    NoteSaved(Result<(), String>),
    SetShotKey(bool),
    ToggleCorners,
    Corners(String),
    ToggleSkin,
    Skin(String),
    ToggleSettings,
    CrashDetails(Crash),
    CrashAi(Crash),
    Opened(Result<(), String>),
    Helpers(Vec<Installed>),
    OpenAiSettings,
    Update(update_ui::UpdateMsg),
}

/// What Esc does (layout rule 5a): the innermost open thing first, then the window or popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscStep {
    /// Skip the screenshot's note (or close its error).
    Note,
    /// Leave "Clear all?" without clearing.
    Confirm,
    /// Close the open Language / Corners list.
    Menus,
    /// Leave the settings page.
    Back,
    /// Close the window (`--window`) or the popup.
    Close,
    Nothing,
}

/// `note`: the screenshot card shows; `confirm`: "Clear all?" asks; `menus`: a list is open;
/// `settings`: the settings page shows; `shown`: Esc came from the window or the open popup
/// (not the panel button).
fn esc_step(note: bool, confirm: bool, menus: bool, settings: bool, shown: bool) -> EscStep {
    if !shown {
        EscStep::Nothing
    } else if note {
        EscStep::Note
    } else if confirm {
        EscStep::Confirm
    } else if menus {
        EscStep::Menus
    } else if settings {
        EscStep::Back
    } else {
        EscStep::Close
    }
}

/// Which bar icon: do not disturb wins, then unread.
fn bar_icon(dnd: bool, unread: usize) -> &'static str {
    if dnd {
        ICON_DND
    } else if unread > 0 {
        ICON_UNREAD
    } else {
        ICON
    }
}

// Runs `work` on its own thread (saving must not hold up the popup) and answers with `done`.
fn off_thread<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static, done: fn(Result<T, String>) -> Message) -> Task<Message> {
    let (sender, receiver) = cosmic::iced::futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    Task::perform(receiver, move |result| cosmic::Action::App(done(result.unwrap_or_else(|_| Err("the file could not be written".into())))))
}

/// The installed AI helpers, off the UI thread (mise may be asked).
fn load_helpers() -> Task<Message> {
    off_thread(|| Ok(helpers::installed()), |result| Message::Helpers(result.unwrap_or_default()))
}

/// What the user reads when a terminal could not be opened.
fn open_error_text(error: crash::OpenError) -> String {
    match error {
        crash::OpenError::NoTerminal => tr("No terminal found."),
        crash::OpenError::NoHelper => tr("No AI helper is installed."),
        crash::OpenError::Failed(reason) => trf("Could not open it: {0}", &[reason]),
    }
}

/// The helper Check with AI opens: the shared choice when it is installed, else Automatic
/// (naming the one it picks).
fn helper_label(installed: &[Installed], choice: &str) -> String {
    match installed.iter().find(|i| i.helper.id == choice) {
        Some(chosen) => chosen.helper.name.clone(),
        None => match helpers::choose("auto", installed) {
            Some(first) => trf("Automatic ({0})", &[first.helper.name.clone()]),
            None => tr("Automatic"),
        },
    }
}

type FileStamp = Option<(u64, u64, u64, SystemTime)>;

fn stamp(path: &std::path::Path) -> FileStamp {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino(), meta.size(), meta.modified().ok()?))
}

// Opens a page of Maprisma Settings (Notifications: the full settings; AI: the helper), without
// waiting for it.
fn open_manager(page: &str) {
    if let Ok(mut child) = std::process::Command::new("maprisma-settings")
        .args(["--page", page])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

impl<const WINDOW_MODE: bool> Notifier<WINDOW_MODE> {
    fn unread(&self) -> usize {
        let visible: Vec<Entry> = self.entries.iter().filter(|e| !self.settings.hidden_apps.contains(&e.app)).cloned().collect();
        history::unread_count(&visible, &self.settings.muted_apps)
    }

    /// Re-reads settings and history when their files changed; the effective do not disturb
    /// (the schedule moves with the clock). Returns whether the look must be set again.
    fn reload(&mut self, force: bool) -> bool {
        let mut restyle = false;
        let mut ai_changed = force;
        let settings_stamp = stamp(&maprisma_notifier::paths::settings_file());
        if force || settings_stamp != self.settings_stamp {
            self.settings_stamp = settings_stamp;
            let fresh = settings::load();
            if fresh.corners != self.settings.corners {
                corners::set_current(&fresh.corners);
                restyle = true;
            }
            let resolved = skin::resolve_app_skin(Some(&fresh.skin)).to_string();
            if fresh.skin != self.settings.skin || resolved != self.resolved_skin {
                self.resolved_skin = resolved;
                restyle = true;
            }
            if fresh.ai_helper != self.settings.ai_helper {
                ai_changed = true;
            }
            self.settings = fresh;
        }
        let history_stamp = stamp(&maprisma_notifier::paths::history_file());
        if force || history_stamp != self.history_stamp {
            self.history_stamp = history_stamp;
            self.entries = history::load();
        }
        if self.window_mode || self.popup.is_some() {
            let shared_stamp = stamp(&maprisma_notifier::shared_ai::file());
            if ai_changed || shared_stamp != self.shared_ai_stamp {
                self.shared_ai_stamp = shared_stamp;
                self.shared_helper = maprisma_notifier::shared_ai::choice(&self.settings.ai_helper);
            }
        }
        self.dnd = settings::effective_dnd(&self.settings, settings::local_minutes());
        restyle
    }

    /// After a change of ours: the files again at once.
    fn changed(&mut self, result: std::io::Result<bool>) {
        self.setting_error = result.is_err();
        self.reload(true);
    }

    fn panel_content(&self) -> Element<'_, Message> {
        let unread = self.unread();
        let icon_size = self.core.applet.suggested_size(true).0;
        let bell = icon::from_name(bar_icon(self.dnd, unread)).size(icon_size).symbolic(true).icon();
        if !self.settings.show_count || unread == 0 || self.dnd {
            return bell.into();
        }
        let label = self.core.applet.text(if unread > 99 { "99+".to_string() } else { unread.to_string() }).class(theme::Text::Custom(accent_text));
        if matches!(self.core.applet.anchor, PanelAnchor::Top | PanelAnchor::Bottom) {
            row![bell, label].spacing(4).align_y(Alignment::Center).into()
        } else {
            column![bell, label].spacing(2).align_x(Alignment::Center).into()
        }
    }

    fn header(&self) -> Element<'_, Message> {
        let unread = self.unread();
        let status: Element<Message> = if skin::style(&self.resolved_skin).is_some() {
            container(dim(status_line(unread, self.dnd)))
                .padding([2, 8])
                .class(skin::pill(&self.resolved_skin))
                .into()
        } else {
            dim(status_line(unread, self.dnd))
        };
        let mut header = row![
            icon::from_name(bar_icon(self.dnd, unread)).size(32).symbolic(true).icon(),
            column![text::title4(tr("Maprisma Notifier")), status].spacing(4),
            space::horizontal().width(Length::Fill),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        if let Some(badge) = update_ui::header_button(
            &self.updater.status,
            self.updater.menu_open,
            &self.updater.labels,
            Message::Update,
        ) {
            header = header.push(badge);
        }
        // Settings at the header's right end, as in Maprisma Launcher.
        header = header.push(cosmic::widget::tooltip(
            button::icon(icon::from_name("emblem-system-symbolic").symbolic(true)).on_press(Message::ToggleSettings),
            text::body(tr("Settings")),
            cosmic::widget::tooltip::Position::Bottom,
        ));
        header.into()
    }

    fn dnd_row(&self) -> Element<'_, Message> {
        let s = &self.settings.schedule;
        let mut words = column![text::body(tr("Do not disturb"))].spacing(2);
        if s.on {
            let mut line = trf("Scheduled {0}–{1}", &[settings::format_time(s.from), settings::format_time(s.to)]);
            if self.dnd && !self.settings.dnd {
                line = format!("{line} · {}", tr("on now"));
            }
            words = words.push(dim(line));
        }
        let content = row![words, space::horizontal().width(Length::Fill), cosmic::widget::toggler(self.settings.dnd).on_toggle(Message::SetDnd)]
            .spacing(12)
            .align_y(Alignment::Center);
        if skin::style(&self.resolved_skin).is_some() {
            container(content)
                .width(Length::Fill)
                .padding([8, 12])
                .class(skin::sub_card(&self.resolved_skin))
                .into()
        } else {
            content.into()
        }
    }

    fn entry_row<'a>(&self, entry: &'a Entry, muted: bool, today: i64) -> Element<'a, Message> {
        let unread = !entry.read && !muted;
        let summary = if entry.summary.is_empty() { tr("(no title)") } else { entry.summary.clone() };
        let summary: Element<Message> = if unread { text::heading(summary).into() } else { text::body(summary).into() };
        let mut words = column![row![container(summary).width(Length::Fill), dim(when(entry, today))].spacing(8).align_y(Alignment::Start)].spacing(2);
        if !entry.body.is_empty() {
            words = words.push(dim(history::cap(&entry.body, BODY_SHOWN)));
        }
        let content = row![container(mark(entry, muted)).padding([6, 0, 0, 0]), words].spacing(8).align_y(Alignment::Start);
        let row_button = menu_button(content).padding([4, 8]);
        let row_button: Element<'a, Message> = if unread { row_button.on_press(Message::MarkRead(entry.id.clone())).into() } else { row_button.into() };
        // A crash report: Details, and Check with AI when a helper is installed.
        let Some(crash) = entry.crash.as_ref().filter(|_| entry.app == crash::APP) else { return row_button };
        let mut buttons = row![button::text(tr("Details")).on_press(Message::CrashDetails(crash.clone()))].spacing(8);
        if !self.helpers.is_empty() {
            buttons = buttons.push(button::text(tr("Check with AI")).on_press(Message::CrashAi(crash.clone())));
        }
        column![row_button, container(buttons).padding([0, 8, 4, 24])].into()
    }

    fn history_view(&self) -> Element<'_, Message> {
        let skinned = skin::style(&self.resolved_skin).is_some();
        let groups = history::by_app(&self.entries, &self.settings.hidden_apps);
        if groups.is_empty() {
            // Empty state: message, a muted line, one action.
            let empty = container(
                column![
                    text::body(tr("No notifications")),
                    dim(tr("Notifications from your apps appear here.")),
                    button::text(tr("Notification settings")).on_press(Message::OpenSettings),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            )
            .width(Length::Fill)
            .padding([24, 16])
            .align_x(Alignment::Center);
            return if skinned {
                container(empty.class(skin::card(&self.resolved_skin)))
                    .width(Length::Fill)
                    .padding([8, 4])
                    .into()
            } else {
                empty.into()
            };
        }
        let today = settings::local_day_and_minutes(settings::now_unix()).0;
        let mut list = column![].spacing(12);
        for (app, entries) in groups {
            let muted = self.settings.muted_apps.contains(&app);
            let name = if app.is_empty() { tr("Other") } else { app.clone() };
            let heading = if muted { format!("{name} · {}", tr("muted")) } else { name };
            let mut group = column![
                row![section(heading), space::horizontal().width(Length::Fill), button::text(tr("Clear")).on_press(Message::ClearApp(app.clone()))]
                    .align_y(Alignment::Center)
                    .padding([0, 0, 0, 8])
            ]
            .spacing(2);
            for entry in entries.iter().take(SHOWN_PER_APP) {
                group = group.push(self.entry_row(entry, muted, today));
            }
            if entries.len() > SHOWN_PER_APP {
                group = group.push(container(dim(trf("{0} older ones", &[(entries.len() - SHOWN_PER_APP).to_string()]))).padding([0, 8]));
            }
            if skinned {
                list = list.push(
                    container(group)
                        .width(Length::Fill)
                        .padding([8, 6])
                        .class(skin::card(&self.resolved_skin)),
                );
            } else {
                list = list.push(group);
            }
        }
        list.into()
    }

    fn actions(&self) -> Element<'_, Message> {
        let mut actions = column![divider::horizontal::default()];
        if self.confirm_clear {
            let confirm = column![
                text::body(tr("Clear all notifications?")),
                row![
                    space::horizontal().width(Length::Fill),
                    button::standard(tr("Cancel")).on_press(Message::CancelClear),
                    button::destructive(tr("Clear all")).on_press(Message::ClearAll),
                ]
                .spacing(8),
            ]
            .spacing(8);
            if skin::style(&self.resolved_skin).is_some() {
                actions = actions.push(padded_control(
                    container(confirm)
                        .width(Length::Fill)
                        .padding([10, 12])
                        .class(skin::sub_card(&self.resolved_skin)),
                ));
            } else {
                actions = actions.push(padded_control(confirm));
            }
        } else {
            actions = actions.push(menu_button(text::body(tr("Mark all read"))).on_press_maybe((self.unread() > 0).then_some(Message::MarkAllRead)));
            actions = actions.push(menu_button(text::body(tr("Clear all"))).on_press_maybe((!self.entries.is_empty()).then_some(Message::AskClearAll)));
        }
        if self.setting_error {
            actions = actions.push(text::body(tr("Could not save the setting.")));
        }
        if let Some(error) = &self.open_error {
            actions = actions.push(padded_control(text::body(error.clone())));
        }
        actions.into()
    }

    /// Settings (as Maprisma Launcher's page): ← Back and the title, then one row per setting,
    /// words at the left and the control at the right; a list opens under its row.
    fn settings_page(&self) -> Element<'_, Message> {
        let header = row![
            button::text(tr("Back")).leading_icon(icon::from_name("go-previous-symbolic").size(16)).on_press(Message::ToggleSettings),
            space::horizontal().width(Length::Fill),
            dim(tr("Settings").to_uppercase()),
        ]
        .align_y(Alignment::Center);
        let choice = |label: String, open: bool, message: Message| -> Element<'_, Message> {
            button::text(label)
                .trailing_icon(icon::from_name(if open { "pan-up-symbolic" } else { "pan-down-symbolic" }).size(16))
                .on_press(message)
                .into()
        };
        let setting = |words: Element<'static, Message>, control: Element<'static, Message>| {
            padded_control(row![container(words).width(Length::Fill), control].spacing(12).align_y(Alignment::Center))
        };
        let options = language_options();
        let current = options.iter().find_map(|(_, l)| l.strip_prefix("✓ ").map(str::to_owned)).unwrap_or_default();
        let mut page = column![padded_control(header), divider::horizontal::default()];
        page = page.push(setting(text::body(tr("Language")).into(), choice(current, self.language_open, Message::ToggleLanguage)));
        if self.language_error {
            page = page.push(padded_control(text::body(tr("Could not save the language setting."))));
        }
        if self.language_open {
            for (code, label) in options {
                page = page.push(menu_button(text::body(label)).on_press(Message::Language(code)));
            }
        }
        page = page.push(setting(
            text::body(tr("F12 saves a screenshot")).into(),
            cosmic::widget::toggler(self.settings.screenshot_key).on_toggle(Message::SetShotKey).into(),
        ));
        let desktop = corners::desktop_radius().round().to_string();
        let corner_choices = [
            ("desktop", trf("Like the desktop ({0} px)", &[desktop])),
            ("slight", trf("Slightly rounded ({0} px)", &["6".into()])),
            ("rounded", trf("Rounded ({0} px)", &["12".into()])),
            ("square", tr("Square")),
        ];
        let current = corner_choices.iter().find(|(c, _)| *c == self.settings.corners).map(|(_, l)| l.clone()).unwrap_or_default();
        page = page.push(setting(text::body(tr("Corners")).into(), choice(current, self.corners_open, Message::ToggleCorners)));
        if self.corners_open {
            for (choice, label) in corner_choices {
                let label = if self.settings.corners == choice { format!("✓ {label}") } else { label };
                page = page.push(menu_button(text::body(label)).on_press(Message::Corners(choice.into())));
            }
        }
        page = page.push(setting(
            column![
                text::body(tr("App skin")),
                dim(tr("Visual accent for cards and borders; Native keeps your desktop theme untouched.")),
            ]
            .spacing(2)
            .into(),
            choice(skin::label(&self.settings.skin, tr), self.skin_open, Message::ToggleSkin),
        ));
        if self.skin_open {
            for skin_id in skin::APP_SKINS {
                let name = skin::label(skin_id, tr);
                let label = if self.settings.skin == skin_id { format!("✓ {name}") } else { name };
                let row_inner: Element<Message> = if let Some(st) = skin::style(skin_id) {
                    row![skin::swatch(st.accent, 10.0, skin::SwatchShape::Pill), text::body(label)]
                        .spacing(8)
                        .align_y(Alignment::Center)
                        .into()
                } else {
                    text::body(label).into()
                };
                page = page.push(menu_button(row_inner).on_press(Message::Skin(skin_id.into())));
            }
        }
        if !self.helpers.is_empty() {
            // Chosen for all Maprisma apps in Maprisma Settings → AI (the button opens that page).
            page = page.push(setting(
                column![text::body(tr("AI helper")), dim(tr("Set in Maprisma Settings → AI"))].spacing(2).into(),
                button::text(helper_label(&self.helpers, &self.shared_helper)).on_press(Message::OpenAiSettings).into(),
            ));
        }
        // Muted apps, the schedule and the rest live in Maprisma Settings → Notifications.
        page = page.push(setting(text::body(tr("Notification settings")).into(), button::text(tr("Open…")).on_press(Message::OpenSettings).into()));
        if self.setting_error {
            page = page.push(padded_control(text::body(tr("Could not save the setting."))));
        }
        page = page.push(divider::horizontal::default());
        page = page.push(padded_control(update_ui::settings_section(
            &self.updater.status,
            &self.updater.prefs,
            self.updater.busy,
            &self.updater.labels,
            Message::Update,
        )));
        if let Some(ref progress) = self.updater.progress {
            page = page.push(padded_control(update_ui::progress_view(
                progress,
                &self.updater.labels,
                Message::Update,
            )));
        }
        let page = page.width(if self.window_mode { Length::Fill } else { Length::Fixed(POPUP_WIDTH) }).padding([0, 0, 8, 0]);
        scrollable(page).height(if self.window_mode { Length::Fill } else { Length::Shrink }).into()
    }

    fn popup_content(&self) -> Element<'_, Message> {
        if let Some(overlay) = self.shot_overlay() {
            return overlay;
        }
        if self.settings_open {
            return self.settings_page();
        }
        let mut top = column![self.header()].spacing(8);
        if self.updater.menu_open {
            top = top.push(update_ui::header_menu(
                &self.updater.status,
                self.updater.busy,
                &self.updater.labels,
                Message::Update,
            ));
        }
        if let Some(ref progress) = self.updater.progress {
            top = top.push(update_ui::progress_view(
                progress,
                &self.updater.labels,
                Message::Update,
            ));
        }
        top = top
            .push(divider::horizontal::default())
            .push(self.dnd_row())
            .push(divider::horizontal::default());
        let top = container(top).padding([12, 16, 4, 16]).width(Length::Fill);
        let list = scrollable(container(self.history_view()).padding([4, 8]).width(Length::Fill));
        let list: Element<Message> = if self.window_mode {
            list.height(Length::Fill).into()
        } else {
            container(list.height(Length::Shrink)).max_height(POPUP_LIST_HEIGHT).into()
        };
        let actions = self.actions();
        column![top, list, actions]
            .width(if self.window_mode { Length::Fill } else { Length::Fixed(POPUP_WIDTH) })
            .padding([0, 0, 8, 0])
            .into()
    }

    // After F12: "Screenshot saved", where, the optional note and Done (or the error and Done).
    fn shot_overlay(&self) -> Option<Element<'_, Message>> {
        let labels = shot::ShotLabels {
            saved_heading: tr("Screenshot saved"),
            saved_as_template: tr("Saved as {0}"),
            note_placeholder: tr("What is wrong? (optional)"),
            done_button: tr("Done"),
            save_error_template: tr("The screenshot could not be saved: {0}"),
            note_error_template: tr("The note could not be saved: {0}"),
        };
        let card_class = if skin::style(&self.resolved_skin).is_some() {
            skin::card(&self.resolved_skin)
        } else {
            theme::Container::Card
        };
        let width = if self.window_mode { Length::Fill } else { Length::Fixed(POPUP_WIDTH) };
        shot::note_overlay(
            &self.shot,
            NOTE_ID.clone(),
            &labels,
            card_class,
            width,
            Message::NoteInput,
            Message::NoteDone,
        )
    }

    // Done, Enter or the popup closing (keep: the note typed so far is saved), Esc (skip).
    fn finish_note(&mut self, keep: bool) -> Task<Message> {
        match std::mem::take(&mut self.shot) {
            shot::Phase::Note { path, text, .. } => {
                if keep && shot::note_text(&text).is_some() {
                    // Busy until the note is written, so a new F12 cannot replace it.
                    self.shot = shot::Phase::Noting;
                    return off_thread(move || shot::save_note_for(&SHOT_APP, &path, &text).map(|_| ()).map_err(|e| e.to_string()), Message::NoteSaved);
                }
            }
            shot::Phase::Error(_) => {}
            other => self.shot = other,
        }
        Task::none()
    }

    // A resize that has settled (or, on `closing`, any waiting one) goes to settings.json; not
    // while maximised, fullscreen or tiled (libcosmic's sharp corners; hyprctl on Hyprland).
    fn save_size(&mut self, closing: bool) {
        let sharp = self.core.window.sharp_corners;
        let ignore = || window_size::not_users_size(sharp);
        let size = if closing { self.resize.flush(ignore) } else { self.resize.due(std::time::Instant::now(), ignore) };
        if let Some(size) = size {
            self.setting_error = write_pref(window_size::KEY, Some(window_size::to_value(size))).is_err();
        }
        // Hyprland: where the user left it, for the next open (a move sends no event, so on close).
        if closing && let Some(position) = window_size::current_position() {
            self.setting_error |= write_pref(window_size::POSITION_KEY, Some(window_size::position_value(position))).is_err();
        }
    }

    // A capture still on its way is dropped with its popup; a typed note is kept (saved).
    fn popup_closed(&mut self) -> Task<Message> {
        self.confirm_clear = false;
        if std::mem::take(&mut self.capturing) && self.shot == shot::Phase::Busy {
            self.shot = shot::Phase::Idle;
        }
        if matches!(self.shot, shot::Phase::Note { .. }) { self.finish_note(true) } else { Task::none() }
    }

    fn close_popup(&mut self) -> Task<Message> {
        match self.popup.take() {
            Some(popup) => Task::batch([self.popup_closed(), destroy_popup(popup)]),
            None => Task::none(),
        }
    }
}

impl<const WINDOW_MODE: bool> cosmic::Application for Notifier<WINDOW_MODE> {
    type Executor = cosmic::SingleThreadExecutor;
    type Flags = ();
    type Message = Message;
    // Wayland associates the window with its launcher entry and icon by this ID.
    const APP_ID: &'static str = if WINDOW_MODE { "io.github.ubruckhaus.CosmicMaprismaNotifier.Window" } else { APP_ID };

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, _flags: ()) -> (Self, Task<Message>) {
        let mut core = core;
        look::solid(&mut core);
        let mut app = Self { core, window_mode: WINDOW_MODE, ..Default::default() };
        // Debug builds only: start on the settings page (for off-screen screenshots).
        app.settings_open = cfg!(debug_assertions) && std::env::var("MAPRISMA_SHOT_PAGE").as_deref() == Ok("settings");
        app.reload(true);
        corners::set_current(&app.settings.corners);
        if app.window_mode {
            app.resize = window_size::Debounce::new(window_start_size());
            // Hyprland: back where the user left it (the tray rule first puts it under the bar).
            window_size::restore_position(window_size::parse_position(read_pref(window_size::POSITION_KEY).as_ref()), window_start_size());
        }
        let uapp = update_app_for(app.window_mode);
        app.updater.status = update::load_status(uapp);
        app.updater.prefs = update::prefs(uapp);
        let update_check = Task::perform(update_ui::check_if_due(uapp, false), |res| match res {
            Some(status) => cosmic::Action::App(Message::Update(update_ui::UpdateMsg::CheckFinished(status))),
            None => cosmic::Action::None,
        });
        let task = if app.window_mode {
            app.set_header_title(tr("Maprisma Notifier"));
            let id = app.core.main_window_id().unwrap();
            // The desktop's or skin's theme for the whole window (title bar too), see look.rs.
            Task::batch([
                app.set_window_title(tr("Maprisma Notifier"), id),
                skin::set_app_theme(&app.resolved_skin, &app.settings.corners),
                load_helpers(),
                update_check,
            ])
        } else {
            update_check
        };
        (app, task)
    }

    /// COSMIC's colours or light/dark mode changed: update the cached system theme and re-apply
    /// the active skin (or corners on the new system colours) in `--window` mode.
    fn system_theme_update(&mut self, _keys: &[&'static str], new_theme: &cosmic::cosmic_theme::Theme) -> Task<Message> {
        let _ = corners::system_theme_update::<Message>(&self.settings.corners, new_theme, false);
        if WINDOW_MODE {
            skin::set_app_theme(&self.resolved_skin, &self.settings.corners)
        } else {
            Task::none()
        }
    }

    fn on_close_requested(&self, id: window::Id) -> Option<Message> {
        Some(Message::CloseRequested(id))
    }

    fn on_window_resize(&mut self, id: window::Id, width: f32, height: f32) {
        if self.window_mode && self.core.main_window_id() == Some(id) {
            self.resize.resized(width, height, std::time::Instant::now());
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions = vec![cosmic::iced::time::every(Duration::from_secs(2)).map(|_| Message::Tick)];
        if self.window_mode {
            subscriptions.push(Subscription::run_with("window-close", |_| {
                stream::channel(1, |mut output: mpsc::Sender<Message>| async move {
                    let mut rx = window_mode::subscribe_close();
                    loop {
                        if *rx.borrow_and_update() {
                            let _ = output.send(Message::WindowClose).await;
                            break;
                        }
                        if rx.changed().await.is_err() {
                            break;
                        }
                    }
                })
            }));
            if self.resize.waiting() {
                subscriptions.push(cosmic::iced::time::every(Duration::from_millis(100)).map(|_| Message::SaveSize));
            }
        } else {
            subscriptions.push(rectangle_tracker_subscription(0).map(|update| Message::Rectangle(update.1)));
        }
        // F12 (no modifiers) in the popup or window; Esc closes the innermost thing (esc_step).
        subscriptions.push(cosmic::iced::event::listen_with(|event, status, id| match event {
            cosmic::iced::Event::Keyboard(cosmic::iced::keyboard::Event::KeyPressed { key, modifiers, .. }) => {
                if shot::is_shot_key(&key, modifiers) {
                    Some(Message::ShotKey(id))
                } else if status == cosmic::iced::event::Status::Ignored
                    && matches!(key, cosmic::iced::keyboard::Key::Named(cosmic::iced::keyboard::key::Named::Escape))
                {
                    // Not one an open drop-down list took to close itself.
                    Some(Message::Escape(id))
                } else {
                    None
                }
            }
            _ => None,
        }));
        Subscription::batch(subscriptions)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => {
                // Reload settings and history only when their file stamps changed (needed for the bar icon).
                let restyle = self.reload(false);
                if !(self.window_mode || self.popup.is_some()) {
                    return Task::none();
                }
                // The helpers once a minute and desktop look off the UI thread, only while open.
                self.ticks = self.ticks.wrapping_add(1);
                let mut tasks = vec![look::refresh_task(Message::LookRefreshed)];
                if self.ticks.is_multiple_of(30) {
                    tasks.push(load_helpers());
                }
                if restyle && self.window_mode {
                    tasks.push(skin::set_app_theme(&self.resolved_skin, &self.settings.corners));
                }
                return Task::batch(tasks);
            }
            Message::LookRefreshed(changed) => {
                let resolved = skin::resolve_app_skin(Some(&self.settings.skin)).to_string();
                let skin_changed = resolved != self.resolved_skin;
                if skin_changed {
                    self.resolved_skin = resolved;
                }
                if (changed || skin_changed) && self.window_mode {
                    return skin::set_app_theme(&self.resolved_skin, &self.settings.corners);
                }
            }
            Message::CrashDetails(found) => {
                return off_thread(move || crash::open_details(&found).map_err(open_error_text), Message::Opened);
            }
            Message::CrashAi(found) => {
                // The helper all Maprisma apps use, read now (the old own setting only without that file).
                let old = self.settings.ai_helper.clone();
                return off_thread(move || crash::open_ai(&found, &maprisma_notifier::shared_ai::choice(&old)).map_err(open_error_text), Message::Opened);
            }
            Message::Opened(result) => self.open_error = result.err(),
            Message::Helpers(found) => {
                self.helpers = found;
                self.shared_helper = maprisma_notifier::shared_ai::choice(&self.settings.ai_helper);
            }
            Message::OpenAiSettings => {
                open_manager("ai");
                return self.close_popup();
            }
            Message::SetDnd(on) => {
                self.setting_error = settings::set("dnd", Some(on.into())).is_err();
                self.reload(true);
            }
            Message::ToggleDnd => {
                let on = !self.settings.dnd;
                return self.update(Message::SetDnd(on));
            }
            Message::MarkRead(id) => self.changed(history::mark_read(&id)),
            Message::MarkAllRead => self.changed(history::mark_all_read()),
            Message::ClearApp(app) => self.changed(history::clear_app(&app)),
            Message::AskClearAll => {
                self.confirm_clear = true;
                self.language_open = false;
                self.corners_open = false;
                self.skin_open = false;
            }
            Message::CancelClear => self.confirm_clear = false,
            Message::ClearAll => {
                self.confirm_clear = false;
                self.changed(history::clear_all());
            }
            Message::OpenSettings => {
                open_manager("notifications");
                return self.close_popup();
            }
            Message::Language(code) => {
                self.language_error = set_language(&code).is_err();
                self.language_open = false;
            }
            Message::ToggleLanguage => {
                self.language_open = !self.language_open;
                self.corners_open = false;
                self.skin_open = false;
            }
            Message::ShotKey(id) => {
                let shown = if self.window_mode { self.core.main_window_id() == Some(id) } else { self.popup == Some(id) };
                if self.settings.screenshot_key && shown && self.shot == shot::Phase::Idle {
                    self.shot = shot::Phase::Busy;
                    self.capturing = true;
                    return window::screenshot(id).map(|picture| cosmic::Action::App(Message::Captured(picture)));
                }
            }
            Message::Captured(picture) => {
                if !std::mem::take(&mut self.capturing) {
                    return Task::none();
                }
                let (width, height) = (picture.size.width, picture.size.height);
                return off_thread(move || shot::save_screenshot_for(&SHOT_APP, &picture.rgba, width, height), Message::ShotSaved);
            }
            Message::ShotSaved(result) => {
                self.shot = match result {
                    Ok(saved) => shot::Phase::Note { path: saved.path, shown: saved.shown, text: String::new() },
                    Err(reason) => shot::Phase::Error(trf("The screenshot could not be saved: {0}", &[reason])),
                };
                if matches!(self.shot, shot::Phase::Note { .. }) {
                    return cosmic::widget::text_input::focus(NOTE_ID.clone());
                }
            }
            Message::NoteInput(value) => {
                if let shot::Phase::Note { text, .. } = &mut self.shot {
                    *text = value.chars().take(shot::NOTE_LIMIT).collect();
                }
            }
            Message::NoteDone => return self.finish_note(true),
            Message::NoteSaved(result) => match result {
                Ok(()) => {
                    if self.shot == shot::Phase::Noting {
                        self.shot = shot::Phase::Idle;
                    }
                }
                Err(reason) => self.shot = shot::Phase::Error(trf("The note could not be saved: {0}", &[reason])),
            },
            Message::Escape(id) => {
                let shown = if self.window_mode { self.core.main_window_id() == Some(id) } else { self.popup == Some(id) };
                match esc_step(
                    self.shot.open(),
                    self.confirm_clear,
                    self.language_open || self.corners_open || self.skin_open || self.updater.menu_open,
                    self.settings_open,
                    shown,
                ) {
                    EscStep::Note => return self.finish_note(false),
                    EscStep::Confirm => self.confirm_clear = false,
                    EscStep::Menus => {
                        self.language_open = false;
                        self.corners_open = false;
                        self.skin_open = false;
                        self.updater.menu_open = false;
                    }
                    EscStep::Back => self.settings_open = false,
                    // Like the window's own close (the tray keeps running); the popup like a click on the icon.
                    EscStep::Close if self.window_mode => {
                        self.save_size(true);
                        return cosmic::iced::exit();
                    }
                    EscStep::Close => return self.close_popup(),
                    EscStep::Nothing => {}
                }
            }
            Message::SetShotKey(on) => {
                self.setting_error = write_pref("screenshot_key", Some(on.into())).is_err();
                self.reload(true);
            }
            Message::ToggleSettings => {
                self.settings_open = !self.settings_open;
                self.language_open = false;
                self.corners_open = false;
                self.skin_open = false;
                self.updater.menu_open = false;
            }
            Message::ToggleCorners => {
                self.corners_open = !self.corners_open;
                self.language_open = false;
                self.skin_open = false;
            }
            Message::Corners(choice) => {
                let choice = corners::normalize(&choice);
                // "Like the desktop" is the default: no key in settings.json.
                let value = (choice != "desktop").then(|| Value::from(choice));
                self.setting_error = write_pref("corners", value).is_err();
                self.reload(true);
                self.settings.corners = choice.to_string();
                corners::set_current(choice);
                self.corners_open = false;
                if self.window_mode {
                    return skin::set_app_theme(&self.resolved_skin, choice);
                }
            }
            Message::ToggleSkin => {
                self.skin_open = !self.skin_open;
                self.language_open = false;
                self.corners_open = false;
            }
            Message::Skin(choice) => {
                let choice = skin::normalize_app(Some(&choice));
                let value = (choice != skin::FOLLOW).then(|| Value::from(choice));
                self.setting_error = write_pref(skin::KEY, value).is_err();
                self.reload(true);
                self.settings.skin = choice.to_string();
                self.resolved_skin = skin::resolve_app_skin(Some(choice)).to_string();
                self.skin_open = false;
                if self.window_mode {
                    return skin::set_app_theme(&self.resolved_skin, &self.settings.corners);
                }
            }
            Message::WindowClose => {
                self.save_size(true);
                return cosmic::iced::exit();
            }
            Message::SaveSize => self.save_size(false),
            Message::Rectangle(update) => match update {
                RectangleUpdate::Rectangle(r) => self.rectangle = r.1,
                RectangleUpdate::Init(tracker) => self.tracker = Some(tracker),
            },
            Message::CloseRequested(id) => {
                if self.window_mode {
                    self.save_size(true);
                }
                if self.popup == Some(id) {
                    self.popup = None;
                    return self.popup_closed();
                }
            }
            Message::TogglePopup => {
                if self.window_mode {
                    return Task::none();
                }
                if self.popup.is_some() {
                    return self.close_popup();
                }
                toggle_window();
            }
            Message::Update(msg) => {
                let uapp = update_app_for(self.window_mode);
                match msg {
                    update_ui::UpdateMsg::ToggleMenu => {
                        self.updater.menu_open = !self.updater.menu_open;
                    }
                    update_ui::UpdateMsg::Check => {
                        if !self.updater.busy {
                            self.updater.busy = true;
                            self.updater.progress = Some(update::Progress::Checking);
                            return Task::perform(update_ui::check_if_due(uapp, true), move |res| {
                                let status = res.unwrap_or_else(|| update::load_status(uapp));
                                cosmic::Action::App(Message::Update(update_ui::UpdateMsg::CheckFinished(status)))
                            });
                        }
                    }
                    update_ui::UpdateMsg::UpdateNow => {
                        if !self.updater.busy {
                            self.updater.busy = true;
                            self.updater.menu_open = false;
                            self.updater.progress = Some(update::Progress::Downloading { got: 0, total: None });
                            return update_ui::run_update_task(uapp, |m| cosmic::Action::App(Message::Update(m)));
                        }
                    }
                    update_ui::UpdateMsg::UpdateViaSettings => {
                        self.updater.menu_open = false;
                        if let Err(err) = update::launch_settings_update(uapp.id) {
                            self.updater.progress = Some(update::Progress::Failed(err.to_string()));
                        }
                    }
                    update_ui::UpdateMsg::OpenReleaseNotes => {
                        self.updater.menu_open = false;
                        let url = self
                            .updater
                            .status
                            .latest
                            .as_ref()
                            .map(|r| r.release_url.clone())
                            .or_else(|| uapp.validated_repo().map(|r| format!("https://github.com/{r}/releases")));
                        if let Some(url) = url
                            && let Err(err) = update::open_url(&url)
                        {
                            self.updater.progress = Some(update::Progress::Failed(err.to_string()));
                        }
                    }
                    update_ui::UpdateMsg::OpenSettings => {
                        self.updater.menu_open = false;
                        self.settings_open = true;
                        self.language_open = false;
                        self.corners_open = false;
                        self.skin_open = false;
                    }
                    update_ui::UpdateMsg::SetSchedule(schedule) => {
                        self.updater.prefs.schedule = schedule;
                        let _ = update::set_prefs(uapp, self.updater.prefs);
                    }
                    update_ui::UpdateMsg::SetCompat(on) => {
                        self.updater.prefs.compat = on;
                        let _ = update::set_prefs(uapp, self.updater.prefs);
                    }
                    update_ui::UpdateMsg::CheckFinished(status) => {
                        self.updater.status = status;
                        self.updater.busy = false;
                        if matches!(self.updater.progress, Some(update::Progress::Checking)) {
                            self.updater.progress = None;
                        }
                    }
                    update_ui::UpdateMsg::Progress(progress) => {
                        self.updater.progress = Some(progress);
                    }
                    update_ui::UpdateMsg::UpdateFinished(res) => {
                        self.updater.busy = false;
                        match res {
                            Ok(restart) => {
                                self.updater.progress = Some(update::Progress::Restarting);
                                if let Err(err) = update::relaunch(&restart) {
                                    self.updater.progress = Some(update::Progress::Failed(err.to_string()));
                                } else {
                                    self.save_size(true);
                                    return cosmic::iced::exit();
                                }
                            }
                            Err(reason) => {
                                self.updater.progress = Some(update::Progress::Failed(reason));
                            }
                        }
                    }
                    update_ui::UpdateMsg::DismissError => {
                        self.updater.progress = None;
                    }
                }
            }
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        look::keep_fonts();
        if self.window_mode {
            return skin::apply_window(&self.resolved_skin, &self.settings.corners, self.popup_content());
        }
        let horizontal = matches!(self.core.applet.anchor, PanelAnchor::Top | PanelAnchor::Bottom);
        let padding = self.core.applet.suggested_padding(true).0;
        let button = button::custom(self.panel_content())
            .padding(if horizontal { [0, padding] } else { [padding, 0] })
            .on_press_down(Message::TogglePopup)
            .class(theme::Button::AppletIcon);
        // Middle click: do not disturb on/off.
        let button = mouse_area(button).on_middle_press(Message::ToggleDnd);
        let content: Element<Message> = match self.tracker.as_ref() {
            Some(tracker) => tracker.container(0, button).ignore_bounds(true).into(),
            None => button.into(),
        };
        autosize::autosize(content, AUTOSIZE_ID.clone()).into()
    }

    fn view_window(&self, _id: window::Id) -> Element<'_, Message> {
        look::keep_fonts();
        if self.window_mode {
            return skin::apply_window(&self.resolved_skin, &self.settings.corners, self.popup_content());
        }
        skin::apply_popup(&self.resolved_skin, &self.settings.corners, &self.core, self.popup_content())
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        if self.window_mode { None } else { Some(cosmic::applet::style()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esc_closes_the_innermost_thing_first() {
        assert_eq!(esc_step(true, true, true, true, true), EscStep::Note);
        assert_eq!(esc_step(false, true, true, true, true), EscStep::Confirm);
        assert_eq!(esc_step(false, false, true, true, true), EscStep::Menus);
        assert_eq!(esc_step(false, false, false, true, true), EscStep::Back);
        assert_eq!(esc_step(false, false, false, false, true), EscStep::Close);
        // Not from the window or the open popup (e.g. the panel button): nothing.
        assert_eq!(esc_step(true, true, true, true, false), EscStep::Nothing);
        assert_eq!(esc_step(false, false, false, false, false), EscStep::Nothing);
    }

    #[test]
    fn icon_per_state() {
        assert_eq!(bar_icon(false, 0), ICON);
        assert_eq!(bar_icon(false, 3), ICON_UNREAD);
        assert_eq!(bar_icon(true, 3), ICON_DND);
    }

    #[test]
    fn helper_label_follows_the_shared_choice() {
        maprisma_notifier::paths::test_roots();
        let catalog = helpers::parse(helpers::SHIPPED.as_bytes()).unwrap();
        let installed: Vec<Installed> = catalog.helpers.iter().map(|h| Installed { helper: h.clone(), program: "/x".into() }).collect();
        assert_eq!(helper_label(&installed, "codex"), "Codex");
        assert_eq!(helper_label(&installed, "auto"), "Automatic (Claude Code)");
        // A helper that is gone, or one the Notifier can't run (a local model): Automatic.
        assert_eq!(helper_label(&installed[..1], "codex"), "Automatic (Claude Code)");
        assert_eq!(helper_label(&installed, "pi:ollama/qwen"), "Automatic (Claude Code)");
        assert_eq!(helper_label(&[], "auto"), "Automatic");
    }

    #[test]
    fn status_texts() {
        maprisma_notifier::paths::test_roots();
        assert_eq!(status_line(0, false), "No unread notifications");
        assert_eq!(status_line(1, false), "1 unread");
        assert_eq!(status_line(4, true), "4 unread · Do not disturb");
    }
}
