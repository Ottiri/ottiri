//! Desktop notifications of Windows.
use super::{Clicked, Subject, Text};
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::mpsc::{Sender, channel},
    thread,
};
use uuid::Uuid;
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
    Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW},
    core::{HSTRING, IInspectable, Result},
};

/// Windows shows notifications only of programs that it knows by such a name.
const PROGRAM: &str = "com.ottiri.desktop";
const GROUP: &str = "sessions";
const ICON: &[u8] = include_bytes!("../../windows/ottiri.ico");

enum Notice {
    Show(Subject, Text),
    Close(Uuid),
}

/// Desktop notifications, on their own thread: the system may answer late.
pub struct Notices(Sender<Notice>);

impl Notices {
    /// `clicked` runs on another thread.
    pub fn new(clicked: Clicked) -> Self {
        let (sender, notices) = channel();
        thread::spawn(move || {
            let mut known = false;
            // A click reaches this program only while it keeps the notification.
            let mut shown = HashMap::new();
            for notice in notices {
                let done = match notice {
                    Notice::Show(key, text) => {
                        known = known || introduce().map_err(report).is_ok();
                        let id = tag(&key);
                        show(key, &text, &clicked).map(|toast| {
                            shown.insert(id, toast);
                        })
                    }
                    Notice::Close(id) => shown.remove(&id).map_or(Ok(()), |_| close(id)),
                };
                let _ = done.map_err(report);
            }
        });
        Self(sender)
    }

    pub fn show(&self, key: Subject, text: Text) {
        let _ = self.0.send(Notice::Show(key, text));
    }

    pub fn close(&self, key: Subject) {
        let _ = self.0.send(Notice::Close(tag(&key)));
    }
}

/// The notification of a notice, or of a session.
fn tag(((_, session), notice): &Subject) -> Uuid {
    notice.unwrap_or(*session)
}

fn report(error: windows::core::Error) {
    eprintln!("Desktop notification not shown: {error}");
}

/// Tell Windows the name and the icon that stand above the notifications.
fn introduce() -> Result<()> {
    remember("DisplayName", "Ottiri")?;
    // Without the icon it shows one of its own.
    if let Some(folder) = std::env::var_os("LOCALAPPDATA") {
        let folder = PathBuf::from(folder).join("Ottiri");
        let icon = folder.join("notification.ico");
        if fs::create_dir_all(&folder)
            .and_then(|()| fs::write(&icon, ICON))
            .is_ok()
        {
            remember("IconUri", &icon.to_string_lossy())?;
        }
    }
    Ok(())
}

fn remember(field: &str, text: &str) -> Result<()> {
    let place = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{PROGRAM}"));
    let (field, text) = (HSTRING::from(field), HSTRING::from(text));
    // With the NUL at its end.
    let size = (text.len() as u32 + 1) * 2;
    let start = Some(text.as_ptr().cast());
    // SAFETY: the text is as long as `size` says and lives during the call.
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &place, &field, REG_SZ.0, start, size) }.ok()
}

fn show(key: Subject, text: &Text, clicked: &Clicked) -> Result<ToastNotification> {
    let page = XmlDocument::new()?;
    let silent = !text.sounds;
    page.LoadXml(&HSTRING::from(format!(
        r#"<toast><visual><binding template="ToastGeneric"><text/><text/></binding></visual><audio silent="{silent}"/></toast>"#,
    )))?;
    let texts = page.GetElementsByTagName(&HSTRING::from("text"))?;
    for (at, text) in [&text.title, &text.body].into_iter().enumerate() {
        texts.Item(at as u32)?.SetInnerText(&HSTRING::from(text))?;
    }
    let toast = ToastNotification::CreateToastNotification(&page)?;
    // A later one about the same replaces it.
    toast.SetTag(&HSTRING::from(tag(&key).simple().to_string()))?;
    toast.SetGroup(&HSTRING::from(GROUP))?;
    let clicked = clicked.clone();
    toast.Activated(&TypedEventHandler::<_, IInspectable>::new(move |_, _| {
        clicked(key.clone());
        Ok(())
    }))?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(PROGRAM))?.Show(&toast)?;
    Ok(toast)
}

fn close(id: Uuid) -> Result<()> {
    ToastNotificationManager::History()?.RemoveGroupedTagWithId(
        &HSTRING::from(id.simple().to_string()),
        &HSTRING::from(GROUP),
        &HSTRING::from(PROGRAM),
    )
}
