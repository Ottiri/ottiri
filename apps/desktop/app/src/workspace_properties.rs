//! Properties of the list of sessions that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use serde_json::json;
use slint::{FilterModel, ModelRc};
use std::rc::Rc;

proptest! {
    /// Bug: any news from a Host made every row again, and a click on a row was lost when that
    /// happened between press and release. Only a row that shows something else may change.
    #[test]
    fn a_row_that_stays_the_same_is_left_alone(lists in prop::collection::vec(prop::collection::vec(0u8..4, 0..6), 1..6)) {
        let model = Rc::new(VecModel::<(usize, u8)>::default());
        let touched = Rc::new(RefCell::new(Vec::new()));
        let log = touched.clone();
        // It looks at each row that is announced as new or changed.
        let watch = FilterModel::new(ModelRc::from(model.clone()), move |row| {
            log.borrow_mut().push(*row);
            true
        });
        for list in lists {
            let before: Vec<_> = model.iter().collect();
            touched.borrow_mut().clear();
            let next: Vec<_> = list.into_iter().enumerate().collect();
            sync(&model, next.clone());
            prop_assert_eq!(watch.iter().collect::<Vec<_>>(), next.clone());
            let news: Vec<_> = next.into_iter().filter(|row| !before.contains(row)).collect();
            prop_assert_eq!(&*touched.borrow(), &news);
        }
    }

    /// Bug: a session without a prompt was called "Session 6f04fd70", also over a real title.
    #[test]
    fn a_session_is_never_called_by_its_id(
        id in "[0-9a-f]{8}(-[0-9a-f]{4}){0,2}",
        kinds in [0usize..4, 0usize..4],
        custom in prop::option::of("[a-z]{1,5}"),
    ) {
        let bare = format!("Session {}", &id[..8]);
        let real = [None, None, Some("Fix the ferry"), Some("Session plan")];
        let given = |kind: usize| if kind == 1 { Some(bare.as_str()) } else { real[kind] };
        let [known, told] = kinds;
        let mut info: TerminalInfo = serde_json::from_value(json!({
            "terminal": Uuid::from_u128(1), "createdAtMs": 1, "meta": {},
            "spec": {"agent": "claude", "sessionId": id, "cwd": "/home/me/river"},
        }))
        .unwrap();
        info.meta.extend(given(told).map(|title| ("title".into(), title.into())));
        info.meta.extend(custom.clone().map(|title| ("customTitle".into(), title.into())));
        let key = session_key("local", &info).unwrap();
        let known_titles = HashMap::from_iter(given(known).map(|title| (key, title.to_owned())));
        let wanted = custom.unwrap_or(real[known].or(real[told]).unwrap_or("New chat").to_owned());
        prop_assert_eq!(title("local", &info, &known_titles), wanted);
    }
}
