//! What a window gets from Windows and its toolkit does not understand.
use std::cell::Cell;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::WM_CHAR;

thread_local! {
    /// The first half of a character that came as two keys.
    static HALF: Cell<u16> = const { Cell::new(0) };
}

/// What this half makes of the one before it. `None`: it is no half.
fn whole(before: u16, unit: u16) -> Option<Option<char>> {
    match unit {
        0xd800..=0xdbff => Some(None),
        0xdc00..=0xdfff if before < 0xd800 => Some(None),
        0xdc00..=0xdfff => Some(char::decode_utf16([before, unit]).next()?.ok()),
        _ => None,
    }
}

unsafe extern "system" fn hear(
    window: HWND,
    message: u32,
    first: WPARAM,
    second: LPARAM,
    _: usize,
    typed: usize,
) -> LRESULT {
    if message == WM_CHAR {
        let unit = first as u16;
        if let Some(character) = whole(HALF.replace(unit), unit) {
            if let Some(character) = character {
                // SAFETY: `on_wide_characters` put a function of this type there.
                let typed = unsafe { std::mem::transmute::<usize, fn(char)>(typed) };
                typed(character);
            }
            return 0;
        }
    }
    // SAFETY: the values of this call, passed on.
    unsafe { DefSubclassProc(window, message, first, second) }
}

/// Programs that type for a person send an emoji as two keys with half a character each, and winit
/// drops both. `typed` gets the whole one instead. Call it on the thread of the window.
pub fn on_wide_characters(window: isize, typed: fn(char)) -> bool {
    // SAFETY: Windows checks the handle, and `hear` lives as long as the program.
    unsafe { SetWindowSubclass(window as HWND, Some(hear), 1, typed as usize) != 0 }
}

#[test]
fn two_halves_make_one_character() {
    let mut units = [0; 2];
    '\u{1f9a6}'.encode_utf16(&mut units);
    assert_eq!(whole(0, units[0]), Some(None));
    assert_eq!(whole(units[0], units[1]), Some(Some('\u{1f9a6}')));
    // A second half alone is nothing, and other keys are not touched.
    assert_eq!(whole(b'a' as u16, units[1]), Some(None));
    assert_eq!(whole(units[0], b'a' as u16), None);
}
