//! Global hotkey binding descriptor. Platform implementation lives in `win::hotkeys`.

pub use crate::platform::hotkeys::GlobalHotkeys;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub id: &'static str,
    pub text: String,
}
