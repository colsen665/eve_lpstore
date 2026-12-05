//! The response store of the browser build: the Cache API, which the page can reach without a
//! service worker and which holds far more than `localStorage`'s few megabytes. A cold run keeps
//! about 16 MB of responses.
//!
//! The Cache API keeps request and response pairs, so each entry is a response holding the text,
//! filed under a request whose URL names the entry ([`entry_url`]). The URLs are never fetched.

#[cfg(target_arch = "wasm32")]
pub use store::CacheApiStore;

/// What every entry URL starts with. An absolute URL rather than a path under the page, so the
/// entries do not depend on where the page is served from. The `.invalid` domain is reserved
/// (RFC 2606) and never resolves, which says the URL names an entry and is not a place to fetch.
/// The Cache API takes any `http` or `https` URL as a key, whatever its origin.
const ENTRY_PREFIX: &str = "https://cache.invalid/eve_lpstore/esi";

/// The URL an entry is filed under. The key and the expiry go in the query, form-encoded, rather
/// than in the path, because a path segment such as `..` would be resolved away when the browser
/// parses the URL, and the query is kept as written.
fn entry_url(key: &str, expiry: u64) -> String {
    url::Url::parse_with_params(
        ENTRY_PREFIX,
        &[("key", key), ("expiry", expiry.to_string().as_str())],
    )
    .expect("the prefix is a valid URL")
    .into()
}

/// The entry a URL names, or `None` for a URL [`entry_url`] did not write, so a cache shared with
/// something else is listed without its other contents.
fn parse_entry_url(text: &str) -> Option<(String, u64)> {
    let url = url::Url::parse(text).ok()?;
    if &url[..url::Position::AfterPath] != ENTRY_PREFIX {
        return None;
    }
    let mut key = None;
    let mut expiry = None;
    for (name, value) in url.query_pairs() {
        match name.as_ref() {
            "key" if key.is_none() => key = Some(value.into_owned()),
            "expiry" if expiry.is_none() => expiry = Some(value.parse().ok()?),
            _ => return None,
        }
    }
    Some((key?, expiry?))
}

#[cfg(target_arch = "wasm32")]
mod store {
    use super::{entry_url, parse_entry_url};
    use crate::esi::cache::{ResponseStore, StoreFuture};
    use std::io;
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Cache, CacheStorage, Request, Response};

    /// Entries in one named cache of the Cache API, kept between visits until the browser evicts
    /// them or the page deletes the cache. Every operation goes through a promise, and a rejected
    /// one is returned as an [`io::ErrorKind::Other`] error carrying the browser's message, so a
    /// store that stops working costs fetches rather than the run.
    #[derive(Debug, Clone)]
    pub struct CacheApiStore {
        name: String,
        cache: Cache,
    }

    impl CacheApiStore {
        /// Opens the cache `name`, creating it when there is none.
        ///
        /// Fails with [`io::ErrorKind::Unsupported`] where the page has no Cache API, which is a
        /// page served over plain HTTP from anywhere but `localhost`, and with
        /// [`io::ErrorKind::Other`] where the browser refuses to open it, as some do in private
        /// windows. Either way the page can fall back to a
        /// [`MemoryStore`](crate::esi::MemoryStore), which keeps the responses for the visit only.
        pub async fn open(name: &str) -> io::Result<Self> {
            let caches = cache_storage()?;
            let cache = settle(caches.open(name), "open the response cache").await?;
            let cache = cache
                .dyn_into::<Cache>()
                .map_err(|value| js_error("open the response cache", &value))?;
            Ok(Self {
                name: name.to_string(),
                cache,
            })
        }

        /// Deletes the cache `name` and every entry in it, which is what `--clear-cache` does to
        /// the native cache directory. `false` when there was no such cache.
        pub async fn delete(name: &str) -> io::Result<bool> {
            let caches = cache_storage()?;
            let deleted = settle(caches.delete(name), "delete the response cache").await?;
            Ok(deleted.as_bool().unwrap_or(false))
        }

        /// The name the cache was opened with.
        pub fn name(&self) -> &str {
            &self.name
        }
    }

    impl ResponseStore for CacheApiStore {
        fn list(&self) -> StoreFuture<'_, io::Result<Vec<(String, u64)>>> {
            Box::pin(async move {
                let requests = settle(self.cache.keys(), "list the response cache").await?;
                let requests = requests
                    .dyn_into::<js_sys::Array>()
                    .map_err(|value| js_error("list the response cache", &value))?;
                Ok(requests
                    .iter()
                    .filter_map(|request| {
                        let request = request.dyn_ref::<Request>()?;
                        parse_entry_url(&request.url())
                    })
                    .collect())
            })
        }

        fn read<'a>(&'a self, key: &'a str, expiry: u64) -> StoreFuture<'a, io::Result<String>> {
            Box::pin(async move {
                let url = entry_url(key, expiry);
                let found =
                    settle(self.cache.match_with_str(&url), "read a cached response").await?;
                // `match` resolves to `undefined` when the cache holds no such request.
                if found.is_undefined() {
                    return Err(io::Error::new(io::ErrorKind::NotFound, "no such entry"));
                }
                let response = found
                    .dyn_into::<Response>()
                    .map_err(|value| js_error("read a cached response", &value))?;
                let text = response
                    .text()
                    .map_err(|value| js_error("read a cached response", &value))?;
                settle(text, "read a cached response")
                    .await?
                    .as_string()
                    .ok_or_else(|| io::Error::other("a cached response did not read as text"))
            })
        }

        fn write<'a>(
            &'a self,
            key: &'a str,
            expiry: u64,
            content: String,
        ) -> StoreFuture<'a, io::Result<()>> {
            Box::pin(async move {
                let url = entry_url(key, expiry);
                let response = Response::new_with_opt_str(Some(&content))
                    .map_err(|value| js_error("write a cached response", &value))?;
                // `put` adds the entry once the whole body has been read, so a `match` running
                // meanwhile finds the previous entry or none, never a part of this one.
                settle(
                    self.cache.put_with_str(&url, &response),
                    "write a cached response",
                )
                .await
                .map(drop)
            })
        }

        fn remove<'a>(&'a self, key: &'a str, expiry: u64) -> StoreFuture<'a, io::Result<()>> {
            Box::pin(async move {
                let url = entry_url(key, expiry);
                let deleted =
                    settle(self.cache.delete_with_str(&url), "remove a cached response").await?;
                if deleted.as_bool() == Some(true) {
                    Ok(())
                } else {
                    Err(io::Error::new(io::ErrorKind::NotFound, "no such entry"))
                }
            })
        }
    }

    /// The page's (or worker's) `caches`. Read from the global object rather than through
    /// `Window`, so it serves a worker too, and checked for `undefined`, which is what an insecure
    /// context gives: the property is only defined where the Cache API is.
    fn cache_storage() -> io::Result<CacheStorage> {
        let caches = js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("caches"))
            .map_err(|value| js_error("reach the Cache API", &value))?;
        if caches.is_undefined() || caches.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the Cache API is not available: it needs a page served over HTTPS or from \
                 localhost",
            ));
        }
        caches
            .dyn_into::<CacheStorage>()
            .map_err(|value| js_error("reach the Cache API", &value))
    }

    /// Waits for `promise`, with a rejection turned into an error that says what was being done.
    async fn settle(promise: js_sys::Promise, doing: &str) -> io::Result<JsValue> {
        JsFuture::from(promise)
            .await
            .map_err(|value| js_error(doing, &value))
    }

    fn js_error(doing: &str, value: &JsValue) -> io::Error {
        io::Error::other(format!("could not {doing}: {}", js_message(value)))
    }

    /// A readable message for a thrown value. Browsers reject with a `DOMException`, such as a
    /// `QuotaExceededError` when the origin's storage is full, which has a name and a message but
    /// is not a JavaScript `Error` in every browser, so both are read as plain properties.
    fn js_message(value: &JsValue) -> String {
        if let Some(text) = value.as_string() {
            return text;
        }
        let property = |name: &str| {
            js_sys::Reflect::get(value, &JsValue::from_str(name))
                .ok()
                .and_then(|property| property.as_string())
                .filter(|text| !text.is_empty())
        };
        match (property("name"), property("message")) {
            (Some(name), Some(message)) => format!("{name}: {message}"),
            (Some(text), None) | (None, Some(text)) => text,
            (None, None) => format!("{value:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_url_names_its_key_and_expiry() {
        assert_eq!(
            entry_url("markets_10000002_orders_type_id_34", 1700000000),
            "https://cache.invalid/eve_lpstore/esi?key=markets_10000002_orders_type_id_34&expiry=1700000000"
        );
    }

    #[test]
    fn every_key_reads_back_from_its_url() {
        // The key comes from the request's path and its decoded query, so it can hold anything a
        // query value can.
        for key in [
            "markets_10000002_orders_datasource_tranquility_language_en",
            "..",
            ".",
            "a&expiry=1",
            "a=b c+d%20e/f?g#h",
            "Amarr Navy_ö_日本",
            "",
        ] {
            let url = entry_url(key, 1700000000);
            assert_eq!(
                parse_entry_url(&url),
                Some((key.to_string(), 1700000000)),
                "{url}"
            );
            // What the browser gives back from `keys()` is the URL as its parser serializes it,
            // which follows the same standard as the `url` crate.
            let reparsed = url::Url::parse(&url).unwrap().to_string();
            assert_eq!(reparsed, url, "{key}");
        }
    }

    #[test]
    fn a_url_this_store_did_not_write_names_no_entry() {
        for url in [
            "https://cache.invalid/eve_lpstore/esi/other?key=a&expiry=1",
            "https://example.com/eve_lpstore/esi?key=a&expiry=1",
            "https://cache.invalid/eve_lpstore/esi?key=a",
            "https://cache.invalid/eve_lpstore/esi?expiry=1",
            "https://cache.invalid/eve_lpstore/esi?key=a&expiry=soon",
            "https://cache.invalid/eve_lpstore/esi?key=a&expiry=1&extra=2",
            "https://cache.invalid/eve_lpstore/esi?key=a&key=b&expiry=1",
            "not a url",
        ] {
            assert_eq!(parse_entry_url(url), None, "{url}");
        }
    }
}
