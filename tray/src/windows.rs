//! The icon in the Windows taskbar.

use crate::desktop::{Action, Event, View};
use anyhow::Result;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, KillTimer, MSG, SetTimer, TranslateMessage};

const ACTIONS: [(&str, Action); 6] = [
    ("open", Action::Open),
    ("login", Action::Login),
    ("log", Action::Log),
    ("folder", Action::Folder),
    ("move", Action::Move),
    ("quit", Action::Quit),
];

pub struct Tray {
    icon: TrayIcon,
    status: [MenuItem; 4],
    login: CheckMenuItem,
    shown: View,
    timer: usize,
}

impl Tray {
    pub fn new(tx: Sender<Event>, view: &View) -> Result<Self> {
        let item = |id: &str, text: &str| MenuItem::with_id(id, text, true, None);
        let status = std::array::from_fn(|i| MenuItem::new(&view.status[i], false, None));
        let login = CheckMenuItem::with_id("login", "Start with Windows", true, view.login, None);
        let line = PredefinedMenuItem::separator;
        let change = MenuItem::with_id("move", "Use another…", view.movable, None);
        let data = Submenu::with_items("Data folder", true, &[&item("folder", "Open"), &change])?;
        let menu = Menu::with_items(&[
            &item("open", "Open settings"), &line(), &status[0], &status[1], &status[2], &status[3], &line(),
            &login, &data, &item("log", "Show log"), &line(), &item("quit", "Quit"),
        ])?;

        let clicks = tx.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            if let Some((_, a)) = ACTIONS.iter().find(|(id, _)| e.id() == *id) {
                let _ = clicks.send(Event::Click(*a));
            }
        })));
        let last = std::sync::Mutex::new(None::<Instant>);
        TrayIconEvent::set_event_handler(Some(move |e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                // A double-click opens one page, not two.
                let mut last = last.lock().unwrap();
                if last.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
                    *last = Some(Instant::now());
                    let _ = tx.send(Event::Click(Action::Open));
                }
            }
        }));
        let icon = TrayIconBuilder::new().with_menu(Box::new(menu)).with_menu_on_left_click(false).with_icon(Icon::from_resource(1, None)?).build()?;
        // SAFETY: a timer without a window or a function only puts messages in this thread's queue.
        let timer = unsafe { SetTimer(std::ptr::null_mut(), 0, 500, None) };
        let mut tray = Self { icon, status, login, shown: view.clone(), timer };
        tray.write(view);
        Ok(tray)
    }

    pub fn show(&mut self, view: &View) {
        // Windows ticks the box itself on a click, so that one is always written.
        self.login.set_checked(view.login);
        if *view != self.shown {
            self.write(view);
        }
    }

    fn write(&mut self, view: &View) {
        for (item, text) in self.status.iter().zip(&view.status) {
            item.set_text(text);
        }
        let _ = self.icon.set_tooltip(Some(format!("Sonora Server\n{}", view.status[..2].join("\n").trim_end())));
        self.shown = view.clone();
    }

    /// Handles the messages of Windows until there is an event. The timer keeps this from waiting forever.
    pub fn next(&mut self, rx: &Receiver<Event>) -> Event {
        loop {
            if let Ok(e) = rx.try_recv() {
                return e;
            }
            // SAFETY: the message is only used after Windows has filled it in.
            unsafe {
                let mut m: MSG = std::mem::zeroed();
                if GetMessageW(&mut m, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: the timer is this one's own.
        unsafe { KillTimer(std::ptr::null_mut(), self.timer) };
    }
}
