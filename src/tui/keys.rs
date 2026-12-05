//! The key types the view's state machine takes. Natively they are crossterm's, so the terminal
//! loop passes its events through unchanged. crossterm does not build for `wasm32`, so the
//! browser build will define same-named types here instead; the modules that handle keys import
//! them from this module and never from `crossterm`.

pub use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
