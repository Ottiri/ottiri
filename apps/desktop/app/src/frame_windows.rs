//! What Windows leaves to a program: that its first window fits on the screen, and its icon.
use crate::workspace::Workspace;
use slint::{
    ComponentHandle, LogicalPosition, LogicalSize,
    winit_030::{
        WinitWindowAccessor,
        winit::{
            dpi::PhysicalSize,
            platform::windows::{IconExtWindows, WindowExtWindows},
            raw_window_handle::{HasWindowHandle, RawWindowHandle},
            window::Icon,
        },
    },
};

/// The borders and the title around the window.
const FRAME: (f32, f32) = (16.0, 39.0);

/// The size that fits into `room` with its frame, and where it stands in the middle of it.
fn fitted(size: (f32, f32), room: [f32; 4]) -> ((f32, f32), (f32, f32)) {
    let [left, top, width, height] = room;
    let size = (
        size.0.min(width - FRAME.0).max(1.0),
        size.1.min(height - FRAME.1).max(1.0),
    );
    let place = (
        left + (width - size.0 - FRAME.0) / 2.0,
        top + (height - size.1 - FRAME.1) / 2.0,
    );
    (size, place)
}

/// Give the window its size before it is shown.
pub fn place(ui: &Workspace, size: (f32, f32)) {
    let window = ui.window();
    let Some(room) = ottiri_platform::process::room_for_windows() else {
        return window.set_size(LogicalSize::new(size.0, size.1));
    };
    let ((width, height), (left, top)) = fitted(size, room);
    window.set_size(LogicalSize::new(width, height));
    window.set_position(LogicalPosition::new(left, top));
}

/// The icon of the program is no icon of its window: the taskbar asks the window.
pub fn icon(window: &slint::Window) {
    window.with_winit_window(|window| {
        let size = |points: f64| {
            let pixels = (points * window.scale_factor()).round() as u32;
            Icon::from_resource(1, Some(PhysicalSize::new(pixels, pixels))).ok()
        };
        window.set_window_icon(size(16.0));
        window.set_taskbar_icon(size(32.0));
    });
}

/// Emoji that another program types, such as dictation. `typed` gets each of them.
pub fn hear_emoji(window: &slint::Window, typed: fn(char)) {
    window.with_winit_window(|window| {
        if let Ok(RawWindowHandle::Win32(handle)) = window.window_handle().map(|it| it.as_raw()) {
            ottiri_platform::window::on_wide_characters(handle.hwnd.get(), typed);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_that_is_too_large_becomes_smaller() {
        let small = [0.0, 0.0, 1280.0, 752.0];
        let (size, place) = fitted((1280.0, 800.0), small);
        assert_eq!((size, place), ((1264.0, 713.0), (0.0, 0.0)));
        let large = [100.0, 0.0, 1920.0, 1040.0];
        let (size, place) = fitted((1280.0, 800.0), large);
        assert_eq!((size, place), ((1280.0, 800.0), (412.0, 100.5)));
    }
}
