//! Properties of several views of one Terminal that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use std::sync::atomic::AtomicBool;

#[derive(Debug, Clone, PartialEq)]
enum Heard {
    Data(Vec<u8>),
    Size(u16, u16),
    Exit(i32, u64),
    Reset,
}

#[derive(Default)]
struct View {
    heard: Mutex<Vec<Heard>>,
    proven: Arc<AtomicBool>,
}
impl TermSink for View {
    fn data(&self, bytes: &[u8]) -> bool {
        if !bytes.is_empty() {
            self.heard.lock().unwrap().push(Heard::Data(bytes.to_vec()));
        }
        true
    }
    fn exit(&self, code: i32, bytes: u64) {
        self.heard.lock().unwrap().push(Heard::Exit(code, bytes));
    }
    fn size(&self, cols: u16, rows: u16) {
        self.heard.lock().unwrap().push(Heard::Size(cols, rows));
    }
    fn generation_reset(&self) {
        self.heard.lock().unwrap().push(Heard::Reset);
    }
}

#[derive(Debug, Clone)]
enum Step {
    /// A view of this computer itself, or of another one that shares its connection.
    Join {
        direct: bool,
    },
    Output(Vec<u8>),
    Size(u16, u16),
    Exit(i32),
    /// A new connection.
    Reset,
    /// The computer behind one view is no longer proven to be the same.
    Doubt(usize),
}

proptest! {
    /// Bug: a second view of a Terminal drew what came before it at the wrong size, or at the
    /// size of an earlier connection. A view that joins hears the size first, then everything
    /// so far; a view whose computer is in doubt hears nothing. A new connection starts every
    /// view anew.
    #[test]
    fn a_view_that_joins_hears_the_size_then_everything_so_far(
        steps in prop::collection::vec(prop_oneof![
            3 => any::<bool>().prop_map(|direct| Step::Join { direct }),
            4 => prop::collection::vec(any::<u8>(), 1..6).prop_map(Step::Output),
            3 => (1u16..300, 1u16..99).prop_map(|(c, r)| Step::Size(c, r)),
            1 => any::<i32>().prop_map(Step::Exit),
            1 => Just(Step::Reset),
            1 => (1usize..6).prop_map(Step::Doubt),
        ], 1..30)
    ) {
        let hub = Hub::new(ReplayBudget::default());
        let mut views: Vec<Arc<View>> = Vec::new();
        let join = |views: &mut Vec<Arc<View>>, direct| {
            let view = Arc::new(View::default());
            view.proven.store(true, Ordering::SeqCst);
            let proven = view.proven.clone();
            let access = ViewerAccess {
                fence: Box::new(move || proven.load(Ordering::SeqCst)),
                config: 1,
                resize: Box::new(|_, _| Ok(())),
                direct,
            };
            hub.register(Uuid::new_v4(), view.clone(), access, false).unwrap();
            views.push(view);
        };
        join(&mut views, true);
        // A replay starts with a reset of the view.
        let nothing = b"\x1bc".to_vec();
        let (mut so_far, mut size, mut ended) = (nothing.clone(), None, None);
        let mut generation = 1;
        for step in steps {
            let before: Vec<usize> = views.iter().map(|v| v.heard.lock().unwrap().len()).collect();
            let expected = match step {
                Step::Join { direct } => {
                    join(&mut views, direct);
                    let mut all: Vec<Heard> = size.map(|(c, r)| Heard::Size(c, r)).into_iter().collect();
                    all.push(Heard::Data(so_far.clone()));
                    all.extend(ended.map(|code| Heard::Exit(code, so_far.len() as u64)));
                    prop_assert_eq!(&*views.last().unwrap().heard.lock().unwrap(), &all);
                    None
                }
                Step::Output(bytes) => {
                    hub.data(&bytes);
                    so_far.extend(&bytes);
                    Some(Heard::Data(bytes))
                }
                Step::Size(c, r) => {
                    hub.size(c, r);
                    size = Some((c, r));
                    Some(Heard::Size(c, r))
                }
                Step::Exit(code) => {
                    hub.exit(code, 0);
                    ended = Some(code);
                    None
                }
                Step::Reset => {
                    generation += 1;
                    hub.reset_for_generation(generation);
                    so_far = nothing.clone();
                    (size, ended) = (None, None);
                    for (v, n) in views.iter().zip(&before) {
                        prop_assert_eq!(&v.heard.lock().unwrap()[*n..], [Heard::Reset]);
                    }
                    None
                }
                Step::Doubt(i) => {
                    if let Some(v) = views.get(i) {
                        v.proven.store(false, Ordering::SeqCst);
                    }
                    None
                }
            };
            if let Some(event) = expected {
                for (v, n) in views.iter().zip(before) {
                    let heard = v.heard.lock().unwrap()[n..].to_vec();
                    let proven = v.proven.load(Ordering::SeqCst);
                    prop_assert_eq!(heard, if proven { vec![event.clone()] } else { vec![] });
                }
            }
        }
    }
}
