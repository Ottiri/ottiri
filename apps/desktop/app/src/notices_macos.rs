//! Desktop notifications of macOS. The system has them only for an app with a bundle: without
//! one, as in a build that was not packed, none are shown.
use super::{Clicked, Subject, Text};
use block2::{DynBlock, RcBlock};
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_foundation::{NSArray, NSBundle, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
    UNNotificationDefaultActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNNotificationSound, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};

define_class!(
    // SAFETY: NSObject asks nothing of a class below it, and this one has no Drop.
    #[unsafe(super = NSObject)]
    #[ivars = Clicked]
    struct Listener;

    unsafe impl NSObjectProtocol for Listener {}

    unsafe impl UNUserNotificationCenterDelegate for Listener {
        /// Also while Ottiri is in front: nobody looks at the session that it is about.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn present(
            &self,
            _: &UNUserNotificationCenter,
            _: &UNNotification,
            done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            use UNNotificationPresentationOptions as Show;
            done.call((Show::Banner | Show::List | Show::Sound,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn answered(
            &self,
            _: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &DynBlock<dyn Fn()>,
        ) {
            // SAFETY: a constant of the framework.
            let click = unsafe { UNNotificationDefaultActionIdentifier };
            let name = response.notification().request().identifier();
            if response.actionIdentifier().isEqualToString(click)
                && let Some(key) = key(&name.to_string())
            {
                self.ivars()(key);
            }
            done.call(());
        }
    }
);

/// The name of the notification about a session or a notice of it. A later one with the same name
/// replaces it.
fn name(((host, id), notice): &Subject) -> String {
    match notice {
        Some(notice) => format!("{id} {notice} {host}"),
        None => format!("{id} {host}"),
    }
}

fn key(name: &str) -> Option<Subject> {
    let (id, rest) = name.split_once(' ')?;
    let notice = rest
        .split_once(' ')
        .and_then(|(notice, host)| Some((notice.parse().ok()?, host)));
    let (notice, host) = match notice {
        Some((notice, host)) => (Some(notice), host),
        None => (None, rest),
    };
    Some(((host.to_owned(), id.parse().ok()?), notice))
}

pub struct Notices(Option<(Retained<UNUserNotificationCenter>, Retained<Listener>)>);

impl Notices {
    /// `clicked` may run on another thread. Call this before the event loop runs: a click can
    /// be what started Ottiri.
    pub fn new(clicked: Clicked) -> Self {
        // Without a bundle the call for the center ends the program.
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return Self(None);
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let listener = Listener::alloc().set_ivars(clicked);
        // SAFETY: the initializer of NSObject.
        let listener: Retained<Listener> = unsafe { msg_send![super(listener), init] };
        // The center does not keep it alive.
        center.setDelegate(Some(ProtocolObject::from_ref(&*listener)));
        Self(Some((center, listener)))
    }

    /// The first one makes the system ask the person whether Ottiri may do this.
    pub fn show(&self, key: Subject, text: Text) {
        let Some((center, _)) = &self.0 else { return };
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&text.title));
        content.setBody(&NSString::from_str(&text.body));
        if text.sounds {
            content.setSound(Some(&UNNotificationSound::defaultSound()));
        }
        let name = NSString::from_str(&name(&key));
        let request =
            UNNotificationRequest::requestWithIdentifier_content_trigger(&name, &content, None);
        let to = center.clone();
        let allowed = RcBlock::new(move |yes: Bool, _: *mut NSError| {
            if yes.as_bool() {
                let shown = RcBlock::new(|error: *mut NSError| {
                    // SAFETY: null or an error that lives during this call.
                    if let Some(error) = unsafe { error.as_ref() } {
                        eprintln!("Desktop notification not shown: {error}");
                    }
                });
                to.addNotificationRequest_withCompletionHandler(&request, Some(&shown));
            }
        });
        let wanted = UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound;
        center.requestAuthorizationWithOptions_completionHandler(wanted, &allowed);
    }

    pub fn close(&self, key: Subject) {
        let Some((center, _)) = &self.0 else { return };
        let names = NSArray::from_retained_slice(&[NSString::from_str(&name(&key))]);
        center.removeDeliveredNotificationsWithIdentifiers(&names);
    }
}

#[test]
fn a_click_leads_to_the_session_of_the_notification() {
    use uuid::Uuid;
    let session = ("a host".to_owned(), Uuid::from_u128(7));
    for notice in [None, Some(Uuid::from_u128(8))] {
        let subject = (session.clone(), notice);
        assert_eq!(key(&name(&subject)), Some(subject));
    }
    assert_eq!(key("something else"), None);
}
