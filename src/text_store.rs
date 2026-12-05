//! Where the view keeps its small saved texts when it has no files: the browser's `localStorage`.
//!
//! The saved filters and the excluded offers are JSON texts. Natively they are files in the config
//! directory; in the browser they are values under a key. [`TextStore`] is the part of
//! `localStorage` they need, so reading and writing them is written once over it and tested here
//! against [`MemoryTextStore`], without a browser.

use std::cell::RefCell;
use std::collections::HashMap;

/// A place that keeps a text under a key. Errors are the reason, in words for a log line.
pub trait TextStore {
    /// The text under `key`, or `None` when nothing has been stored there.
    fn get(&self, key: &str) -> Result<Option<String>, String>;

    /// Replaces the text under `key`.
    fn set(&self, key: &str, text: &str) -> Result<(), String>;
}

/// A [`TextStore`] in memory. It stands in for `localStorage` in tests, and keeps the texts for
/// the visit when the browser's storage cannot be used.
#[derive(Debug, Default)]
pub struct MemoryTextStore {
    texts: RefCell<HashMap<String, String>>,
}

impl TextStore for MemoryTextStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.texts.borrow().get(key).cloned())
    }

    fn set(&self, key: &str, text: &str) -> Result<(), String> {
        self.texts
            .borrow_mut()
            .insert(key.to_string(), text.to_string());
        Ok(())
    }
}
