//! Windows shows no desktop notifications of this window yet.
use super::Clicked;
use uuid::Uuid;

pub struct Notices;

impl Notices {
    pub fn new(_: Clicked) -> Self {
        Self
    }

    pub fn show(&self, _: (String, Uuid), _: String, _: &str) {}

    pub fn close(&self, _: (String, Uuid)) {}
}
