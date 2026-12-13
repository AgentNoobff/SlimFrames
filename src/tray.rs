//! System tray icon showing recording/replay state and daemon actions.

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrayCommand {
    SaveReplay,
    ToggleRecording,
    TogglePause,
    ToggleReplay,
    OpenFolder,
    OpenConfig,
    ReloadConfig,
    Exit,
}

const ITEMS: [(&str, TrayCommand); 8] = [
    ("save_replay", TrayCommand::SaveReplay),
    ("record", TrayCommand::ToggleRecording),
    ("pause", TrayCommand::TogglePause),
    ("replay", TrayCommand::ToggleReplay),
    ("open_folder", TrayCommand::OpenFolder),
    ("open_config", TrayCommand::OpenConfig),
    ("reload_config", TrayCommand::ReloadConfig),
    ("exit", TrayCommand::Exit),
];

#[derive(Clone, PartialEq, Eq)]
pub struct TrayState {
    pub recording: bool,
    pub paused: bool,
    pub replay: bool,
    pub status_text: String,
    pub save_hotkey: Option<String>,
    pub record_hotkey: Option<String>,
    pub pause_hotkey: Option<String>,
}

pub struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    save_replay: MenuItem,
    record: MenuItem,
    pause: MenuItem,
    replay: MenuItem,
    idle_icon: Icon,
    recording_icon: Icon,
    replay_icon: Icon,
    shown: Option<TrayState>,
}

impl Tray {
    /// Creates the system tray icon on the message-loop thread, invoking `on_command` on menu clicks.
    pub fn new(
        rgba: &[u8],
        size: u32,
        on_command: impl Fn(TrayCommand) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let item = |id: &str, text: &str, enabled: bool| MenuItem::with_id(id, text, enabled, None);
        let status = item("status", "SlimFrames", false);
        let save_replay = item("save_replay", "Save Replay", false);
        let record = item("record", "Start Recording", true);
        let pause = item("pause", "Pause Recording", false);
        let replay = item("replay", "Start Replay Buffer", true);
        let open_folder = item("open_folder", "Open Output Folder", true);
        let open_config = item("open_config", "Open Settings (settings.json)", true);
        let reload_config = item("reload_config", "Reload Settings", true);
        let exit = item("exit", "Exit", true);

        let menu = Menu::new();
        menu.append_items(&[
            &status,
            &PredefinedMenuItem::separator(),
            &save_replay,
            &record,
            &pause,
            &PredefinedMenuItem::separator(),
            &replay,
            &PredefinedMenuItem::separator(),
            &open_folder,
            &open_config,
            &reload_config,
            &PredefinedMenuItem::separator(),
            &exit,
        ])
        .map_err(|e| e.to_string())?;

        let recording_icon = Icon::from_rgba(rgba.to_vec(), size, size).map_err(|e| e.to_string())?;
        let replay_icon = Icon::from_rgba(translucent(rgba), size, size).map_err(|e| e.to_string())?;
        let idle_icon = Icon::from_rgba(desaturate(rgba), size, size).map_err(|e| e.to_string())?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(true)
            .with_icon(idle_icon.clone())
            .build()
            .map_err(|e| e.to_string())?;

        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
            if let Some((_, command)) = ITEMS.iter().find(|(id, _)| event.id == MenuId::new(id)) {
                on_command(*command);
            }
        })));

        Ok(Self {
            icon,
            status,
            save_replay,
            record,
            pause,
            replay,
            idle_icon,
            recording_icon,
            replay_icon,
            shown: None,
        })
    }

    pub fn update(&mut self, state: TrayState) {
        if self.shown.as_ref() == Some(&state) {
            return;
        }
        self.status.set_text(&state.status_text);

        self.save_replay.set_text(format_hotkey_label("Save Replay", state.save_hotkey.as_deref()));
        self.save_replay.set_enabled(state.replay);

        let rec_base = if state.recording { "Stop Recording" } else { "Start Recording" };
        self.record.set_text(format_hotkey_label(rec_base, state.record_hotkey.as_deref()));

        let pause_base = if state.paused { "Resume Recording" } else { "Pause Recording" };
        self.pause.set_text(format_hotkey_label(pause_base, state.pause_hotkey.as_deref()));
        self.pause.set_enabled(state.recording);

        self.replay.set_text(if state.replay { "Stop Replay Buffer" } else { "Start Replay Buffer" });

        let tooltip = format!("SlimFrames - {}", state.status_text);
        let _ = self.icon.set_tooltip(Some(tooltip));
        let icon = if state.recording {
            &self.recording_icon
        } else if state.replay {
            &self.replay_icon
        } else {
            &self.idle_icon
        };
        let _ = self.icon.set_icon(Some(icon.clone()));
        self.shown = Some(state);
    }
}

fn format_hotkey_label(base: &str, hotkey: Option<&str>) -> String {
    match hotkey {
        Some(hk) => format!("{base} ({hk})"),
        None => base.to_owned(),
    }
}

fn desaturate(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| {
            let l = ((r as u32 * 3 + g as u32 * 6 + b as u32) / 10) as u8;
            [l, l, l, a]
        })
        .collect()
}

fn translucent(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| [r, g, b, a / 2])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_icon_is_grey_with_the_same_alpha() {
        assert_eq!(desaturate(&[255, 0, 0, 200, 10, 10, 10, 0]), [76, 76, 76, 200, 10, 10, 10, 0]);
    }

    #[test]
    fn replay_icon_keeps_color_with_half_alpha() {
        assert_eq!(translucent(&[255, 0, 0, 200, 10, 20, 30, 0]), [255, 0, 0, 100, 10, 20, 30, 0]);
    }
}
