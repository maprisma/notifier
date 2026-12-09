//! maprisma-notifier-tray: the SNI tray icon for KDE and Hyprland (Maprisma Shell's tray).
//! Bell / bell with a dot (unread) / bell crossed out (do not disturb), "N unread" as tooltip;
//! left click toggles the window, middle click do not disturb, right click the menu. It keeps
//! the recorder running (maprisma-notifier-recorder ends with it).
mod model;
use maprisma_kit_tray::{Event, Kind, Look, MenuItem, Tray, watch::FileStamp, window::AppWindow};
use maprisma_notifier::i18n::{tr, set_language, language_options};
use model::Action;
use std::time::Duration;

const BUS_NAME: &str = "io.github.ubruckhaus.CosmicMaprismaNotifier.Tray";

/// The app's menu (with its actions) as the shared tray shows it.
fn menu_of(item: &model::Item) -> MenuItem {
    let entry = if item.separator { MenuItem::separator(item.id) } else { MenuItem::item(item.id, item.label.clone()) };
    let entry = match item.toggle {
        Some(checked) => entry.kind(Kind::Check(checked)),
        None => entry,
    };
    entry.enabled(item.enabled).children(item.children.iter().map(menu_of).collect())
}

/// Everything the tray shows for this state (with the app's menu behind it); the tooltip
/// shows the icon.
fn look(shown: &model::Shown) -> (Look, model::Item) {
    let menu = model::menu(shown);
    let look = Look {
        id: "maprisma-notifier".into(),
        title: tr("Maprisma Notifier"),
        icon_name: model::icon(shown).into(),
        attention_icon_name: model::ICON_UNREAD.into(),
        tooltip_title: tr("Maprisma Notifier"),
        tooltip_body: model::tooltip(shown),
        menu: menu_of(&menu),
        ..Default::default()
    };
    (look, menu)
}

/// Shows the new state: icon, tooltip, title and the menu (its check mark, Clear all, the
/// language); the tray sends only the signals for what changed. Returns the app's menu now shown.
async fn refresh(tray: &Tray) -> zbus::Result<model::Item> {
    let (new, menu) = look(&model::shown());
    tray.update(|l| {
        l.title = new.title;
        l.icon_name = new.icon_name;
        l.tooltip_title = new.tooltip_title;
        l.tooltip_body = new.tooltip_body;
        l.menu = new.menu;
    })
    .await?;
    Ok(menu)
}
/// What a tray event does: left click toggles the window, middle click do not disturb, a
/// menu entry its action in [menu] (the app's menu as shown).
fn action_of(event: Event, menu: &model::Item) -> Option<Action> {
    match event {
        Event::Activate { .. } => Some(Action::Activate),
        Event::SecondaryActivate { .. } => Some(Action::ToggleDnd),
        Event::Menu(id) => menu.activate(id),
        _ => None,
    }
}
fn open_manager() {
    if let Ok(mut child) = tokio::process::Command::new("maprisma-settings").args(["--page", "notifications"]).stdin(std::process::Stdio::null()).spawn() {
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
    }
}
/// Whether this tick refreshes, and whether the next one must refresh again: i18n caches
/// the language for 1 s, so a refresh right after the settings changed may still show the
/// old one; the next tick (2 s later) shows the new one.
fn plan(settings_changed: bool, history_changed: bool, minute_changed: bool, recheck: bool) -> (bool, bool) {
    (settings_changed || history_changed || minute_changed || recheck, settings_changed)
}
/// Minutes since the epoch: the do-not-disturb schedule changes at most once a minute.
fn current_minute() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 60)
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // One tray per session: a second one ends here.
    let (initial, mut menu) = look(&model::shown());
    let Some((tray, mut events)) = maprisma_kit_tray::start(BUS_NAME, initial).await? else {
        return Ok(());
    };
    let window = AppWindow::sibling(
        "io.github.ubruckhaus.CosmicMaprismaNotifier.Window",
        "/Window",
        "io.github.ubruckhaus.Notifier.Window",
        "maprisma-notifier",
        &["--window"],
    );
    // This tray's recorder (history, do not disturb); it ends with the tray.
    maprisma_notifier::recorder::supervise();
    // Settings and history are read again only when one of the files changed, or once a
    // minute for the do-not-disturb schedule; a stat of both every 2 s otherwise.
    let mut files = [
        FileStamp::new(maprisma_notifier::paths::settings_file()),
        FileStamp::new(maprisma_notifier::paths::history_file()),
    ];
    let mut minute = current_minute();
    let mut recheck = false;
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let settings_changed = files[0].changed();
                let history_changed = files[1].changed();
                let now = current_minute();
                let (now_refresh, next) = plan(settings_changed, history_changed, now != minute, recheck);
                recheck = next;
                if now_refresh {
                    minute = now;
                    menu = refresh(&tray).await?;
                }
            }
            Some(event) = events.recv() => {
                match action_of(event, &menu) {
                    Some(Action::Language(index)) => {
                        if let Some((code, _)) = language_options().get(index) {
                            let _ = set_language(code);
                        }
                        menu = refresh(&tray).await?;
                    }
                    Some(Action::ToggleDnd) => {
                        let on = !maprisma_notifier::settings::load().dnd;
                        let _ = maprisma_notifier::settings::set("dnd", Some(on.into()));
                        menu = refresh(&tray).await?;
                    }
                    Some(Action::ClearAll) => {
                        let _ = maprisma_notifier::history::clear_all();
                        menu = refresh(&tray).await?;
                    }
                    Some(Action::Settings) => open_manager(),
                    Some(Action::Quit) => return Ok(()),
                    // "Open" starts the window; an open one stays as it is.
                    Some(Action::Open) => {
                        if !window.is_open(tray.connection()).await {
                            window.open(tray.connection()).await;
                        }
                    }
                    Some(Action::Activate) => window.toggle(tray.connection()).await,
                    None => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_settings_change_is_shown_again_after_the_language_cache() {
        // i18n keeps the language for 1 s: a changed settings file refreshes now and once
        // more on the next tick (2 s later), when that cache has surely expired.
        assert_eq!(plan(true, false, false, false), (true, true));
        assert_eq!(plan(false, false, false, true), (true, false));
        assert_eq!(plan(false, true, false, false), (true, false));
        assert_eq!(plan(false, false, true, false), (true, false));
        assert_eq!(plan(false, false, false, false), (false, false));
    }
    #[test]
    fn the_shared_menu_mirrors_the_apps() {
        maprisma_notifier::paths::test_roots();
        let shown = model::Shown { any: true, dnd_switch: true, ..Default::default() };
        let ours = model::menu(&shown);
        let menu = menu_of(&ours);
        assert_eq!(menu.children.len(), 7);
        for id in [1, 2, 3, 4, 5, 6, 7, 10] {
            let (a, b) = (menu.find(id).unwrap(), ours.find(id).unwrap());
            assert_eq!((a.label.as_str(), a.enabled, a.children.len()), (b.label.as_str(), b.enabled, b.children.len()), "{id}");
        }
        assert!(menu.find(7).unwrap().enabled);
        assert_eq!(menu.find(7).unwrap().kind, Kind::Normal);
        assert_eq!(menu.find(2).unwrap().kind, Kind::Check(true));
        assert_eq!(menu.find(5).unwrap().kind, Kind::Separator);
        assert_eq!(menu.find(6).unwrap().children.len(), ours.find(6).unwrap().children.len());
        assert_eq!(menu_of(&model::menu(&model::Shown::default())).find(2).unwrap().kind, Kind::Check(false));
        // Nothing to clear: shown disabled.
        assert!(!menu_of(&model::menu(&model::Shown::default())).find(3).unwrap().enabled);
        // Clicks map back to the app's actions.
        assert_eq!(ours.activate(1), Some(Action::Open));
        assert_eq!(ours.activate(2), Some(Action::ToggleDnd));
        assert_eq!(ours.activate(3), Some(Action::ClearAll));
        assert_eq!(ours.activate(4), Some(Action::Settings));
        assert_eq!(ours.activate(7), Some(Action::Quit));
        assert_eq!(ours.activate(10), Some(Action::Language(0)));
        assert_eq!(ours.activate(99), None);
    }
    #[test]
    fn events_map_to_the_old_actions() {
        maprisma_notifier::paths::test_roots();
        let menu = model::menu(&model::Shown { any: true, ..Default::default() });
        assert_eq!(action_of(Event::Activate { x: 1, y: 2 }, &menu), Some(Action::Activate));
        assert_eq!(action_of(Event::SecondaryActivate { x: 1, y: 2 }, &menu), Some(Action::ToggleDnd));
        assert_eq!(action_of(Event::Menu(1), &menu), Some(Action::Open));
        assert_eq!(action_of(Event::Menu(2), &menu), Some(Action::ToggleDnd));
        assert_eq!(action_of(Event::Menu(3), &menu), Some(Action::ClearAll));
        assert_eq!(action_of(Event::Menu(7), &menu), Some(Action::Quit));
        assert_eq!(action_of(Event::Menu(10), &menu), Some(Action::Language(0)));
        assert_eq!(action_of(Event::Menu(99), &menu), None);
        // Clear all disabled in the menu as shown: nothing.
        assert_eq!(action_of(Event::Menu(3), &model::menu(&model::Shown::default())), None);
        assert_eq!(action_of(Event::Scroll { delta: 1, orientation: "vertical".into() }, &menu), None);
        assert_eq!(action_of(Event::MenuOpened(0), &menu), None);
        assert_eq!(action_of(Event::MenuClosed(0), &menu), None);
    }
    #[test]
    fn the_look_follows_the_state() {
        maprisma_notifier::paths::test_roots();
        let (l, _) = look(&model::Shown::default());
        assert_eq!(l.id, "maprisma-notifier");
        // The tooltip shows the icon (no own tooltip icon).
        assert_eq!((l.icon_name.as_str(), l.attention_icon_name.as_str(), l.tooltip_icon.as_str()), (model::ICON, model::ICON_UNREAD, ""));
        assert_eq!(l.tooltip_body, "No unread notifications");
        assert_eq!(l.status, maprisma_kit_tray::Status::Active);
        let (l, _) = look(&model::Shown { unread: 5, dnd: true, ..Default::default() });
        assert_eq!((l.icon_name.as_str(), l.tooltip_body.as_str()), (model::ICON_DND, "5 unread\nDo not disturb"));
    }
}
