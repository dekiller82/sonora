//! The icon on Linux desktops, over D-Bus. KDE, Xfce, Cinnamon and Ubuntu show it; plain GNOME needs an extension.

use crate::desktop::{Action, Event, View};
use anyhow::Result;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, StandardItem, Submenu};
use ksni::{MenuItem, ToolTip};
use std::sync::mpsc::{Receiver, Sender};

struct Icon {
    tx: Sender<Event>,
    view: View,
    pixels: ksni::Icon,
}

impl Icon {
    fn item(&self, label: &str, icon: &str, action: Action) -> MenuItem<Self> {
        StandardItem { label: label.into(), icon_name: icon.into(), activate: click(action), ..Default::default() }.into()
    }
}

type Clicked = Box<dyn Fn(&mut Icon, Option<String>) + Send>;

fn click(action: Action) -> Clicked {
    Box::new(move |t, _| drop(t.tx.send(Event::Click(action))))
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        "sonora-server".into()
    }
    fn title(&self) -> String {
        "Sonora Server".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![self.pixels.clone()]
    }
    fn tool_tip(&self) -> ToolTip {
        ToolTip { title: "Sonora Server".into(), description: self.view.status[..2].join("\n"), ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32, _token: Option<String>) {
        let _ = self.tx.send(Event::Click(Action::Open));
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut m = vec![self.item("Open settings", "preferences-system", Action::Open), MenuItem::Separator];
        // An & in a label would mark a key, and an underscore too. The status has neither.
        m.extend(self.view.status.iter().filter(|s| !s.is_empty()).map(|s| StandardItem { label: s.clone(), enabled: false, ..Default::default() }.into()));
        m.push(MenuItem::Separator);
        m.push(CheckmarkItem { label: "Start at login".into(), checked: self.view.login, activate: click(Action::Login), ..Default::default() }.into());
        let mut change: StandardItem<Self> = StandardItem { label: "Use another…".into(), activate: click(Action::Move), ..Default::default() };
        change.enabled = self.view.movable;
        m.push(Submenu { label: "Data folder".into(), submenu: vec![self.item("Open", "folder-open", Action::Folder), change.into()], ..Default::default() }.into());
        m.push(self.item("Show log", "text-x-generic", Action::Log));
        m.push(MenuItem::Separator);
        m.push(self.item("Quit", "application-exit", Action::Quit));
        m
    }
    fn tray_unavailable(&self, _: ksni::Error) -> bool {
        tracing::warn!("this desktop shows no icons of programs, so Sonora runs without one");
        true
    }
}

pub struct Tray(Option<Handle<Icon>>);

impl Tray {
    pub fn new(tx: Sender<Event>, view: &View) -> Result<Self> {
        let mut image = image::load_from_memory(include_bytes!("../../client/linux/icon.png"))?.thumbnail(64, 64).into_rgba8();
        image.pixels_mut().for_each(|p| p.0.rotate_right(1)); // D-Bus wants the alpha first
        let pixels = ksni::Icon { width: image.width() as i32, height: image.height() as i32, data: image.into_raw() };
        // The icon appears later when the desktop is not ready yet, as right after signing in.
        let handle = Icon { tx, view: view.clone(), pixels }.assume_sni_available(true).spawn();
        if let Err(e) = &handle {
            tracing::warn!("there is no icon, but the server works: {e}");
        }
        Ok(Self(handle.ok()))
    }

    pub fn show(&mut self, view: &View) {
        if let Some(h) = &self.0 {
            h.update(|t| t.view = view.clone());
        }
    }

    pub fn next(&mut self, rx: &Receiver<Event>) -> Event {
        rx.recv().expect("the server tells when it ends")
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            h.shutdown().wait();
        }
    }
}
