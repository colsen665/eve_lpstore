//! The response cache: which entry a URL is kept under, when an entry stops being usable, and the
//! index of what the store holds. Where the entries are kept is a [`ResponseStore`], a directory
//! of files natively ([`FileStore`]) and whatever the page sets in the browser, which has no file
//! system.

use super::EsiClient;
use super::error::EsiError;
use crate::rt::clock::{SystemTime, UNIX_EPOCH};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

/// What a [`ResponseStore`] operation returns. `Send` natively, where the client's lookups run on
/// tokio's worker threads; not in the browser, whose storage futures are not `Send`.
#[cfg(not(target_arch = "wasm32"))]
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a [`ResponseStore`] operation returns. `Send` natively, where the client's lookups run on
/// tokio's worker threads; not in the browser, whose storage futures are not `Send`.
#[cfg(target_arch = "wasm32")]
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// A store as the client holds it. Natively the client is shared between tokio's threads, so its
/// store is too; the browser has one thread, and its storage handles are neither `Send` nor `Sync`.
#[cfg(not(target_arch = "wasm32"))]
pub type SharedStore = Arc<dyn ResponseStore + Send + Sync>;

/// A store as the client holds it. Natively the client is shared between tokio's threads, so its
/// store is too; the browser has one thread, and its storage handles are neither `Send` nor `Sync`.
#[cfg(target_arch = "wasm32")]
pub type SharedStore = Arc<dyn ResponseStore>;

/// Where the client keeps ESI responses. The store only keeps text: the client decides which
/// entry a URL is kept under, when an entry stops being usable, and what the text holds.
///
/// An entry is named by its `key`, which the client derives from the URL, such as
/// `markets_10000002_orders_datasource_tranquility_language_en`, and its `expiry`, the Unix time
/// ESI's `Expires` header gave. A key can have several expiries at once; the client reads the
/// newest usable one and removes the expired ones.
///
/// The operations return boxed futures rather than being `async fn`, so the client can hold any
/// store as a trait object.
pub trait ResponseStore: fmt::Debug {
    /// Every entry the store holds. An error means the store could not be listed at all, such as
    /// a directory no write has created yet, and the client counts the lookup as a miss.
    fn list(&self) -> StoreFuture<'_, io::Result<Vec<(String, u64)>>>;

    /// The text written for an entry. An entry that is not there fails with
    /// [`io::ErrorKind::NotFound`], which the client takes as removed by something else and drops
    /// from its index; any other error counts as an entry that cannot be read.
    fn read<'a>(&'a self, key: &'a str, expiry: u64) -> StoreFuture<'a, io::Result<String>>;

    /// Keeps `content` as the entry, replacing what it held. A read sees the whole text or none of
    /// it, never a part, since another lookup can read the entry while it is written.
    fn write<'a>(
        &'a self,
        key: &'a str,
        expiry: u64,
        content: String,
    ) -> StoreFuture<'a, io::Result<()>>;

    /// Deletes an entry. The client ignores the result: an entry that stays is expired, and is
    /// passed over and removed again on a later lookup.
    fn remove<'a>(&'a self, key: &'a str, expiry: u64) -> StoreFuture<'a, io::Result<()>>;
}

/// Entries as files in one directory, named `{key}_{expiry}.json`. The directory is created by the
/// first write, and can be shared with other processes, which is why the client lists it again
/// on a miss.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
pub struct FileStore {
    dir: std::path::PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
impl FileStore {
    /// A path rather than a string, because the platform locations carry spaces and backslashes
    /// on Windows.
    pub fn new(dir: impl Into<std::path::PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn path(&self, key: &str, expiry: u64) -> std::path::PathBuf {
        self.dir.join(cache_file_name(key, expiry))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ResponseStore for FileStore {
    fn list(&self) -> StoreFuture<'_, io::Result<Vec<(String, u64)>>> {
        Box::pin(async move {
            let mut entries = tokio::fs::read_dir(&self.dir).await?;
            let mut found = Vec::new();
            while let Ok(Some(entry)) = entries.next_entry().await {
                let name = entry.file_name();
                if let Some((key, expiry)) = name.to_str().and_then(parse_cache_file_name) {
                    found.push((key.to_string(), expiry));
                }
            }
            Ok(found)
        })
    }

    fn read<'a>(&'a self, key: &'a str, expiry: u64) -> StoreFuture<'a, io::Result<String>> {
        Box::pin(tokio::fs::read_to_string(self.path(key, expiry)))
    }

    fn write<'a>(
        &'a self,
        key: &'a str,
        expiry: u64,
        content: String,
    ) -> StoreFuture<'a, io::Result<()>> {
        Box::pin(async move {
            tokio::fs::create_dir_all(&self.dir).await?;
            // Written to a temporary file, then renamed into place, so readers never see a partial
            // file. The temporary name does not parse as an entry, so a listing passes over it.
            let name = cache_file_name(key, expiry);
            let temp = self
                .dir
                .join(format!(".{}.{}.tmp", name, std::process::id()));
            tokio::fs::write(&temp, content).await?;
            tokio::fs::rename(&temp, self.dir.join(&name)).await
        })
    }

    fn remove<'a>(&'a self, key: &'a str, expiry: u64) -> StoreFuture<'a, io::Result<()>> {
        Box::pin(tokio::fs::remove_file(self.path(key, expiry)))
    }
}

/// Entries in memory, gone when the store is dropped. It builds for every target, so it serves the
/// tests that run the same lookups against each store, and a page that has no lasting storage can
/// still share responses between the runs of one visit.
#[derive(Debug, Default)]
pub struct MemoryStore {
    entries: Mutex<BTreeMap<(String, u64), String>>,
}

impl MemoryStore {
    fn not_found() -> io::Error {
        io::Error::new(io::ErrorKind::NotFound, "no such entry")
    }
}

impl ResponseStore for MemoryStore {
    fn list(&self) -> StoreFuture<'_, io::Result<Vec<(String, u64)>>> {
        let entries = self.entries.lock().unwrap().keys().cloned().collect();
        Box::pin(std::future::ready(Ok(entries)))
    }

    fn read<'a>(&'a self, key: &'a str, expiry: u64) -> StoreFuture<'a, io::Result<String>> {
        let content = self
            .entries
            .lock()
            .unwrap()
            .get(&(key.to_string(), expiry))
            .cloned()
            .ok_or_else(Self::not_found);
        Box::pin(std::future::ready(content))
    }

    fn write<'a>(
        &'a self,
        key: &'a str,
        expiry: u64,
        content: String,
    ) -> StoreFuture<'a, io::Result<()>> {
        self.entries
            .lock()
            .unwrap()
            .insert((key.to_string(), expiry), content);
        Box::pin(std::future::ready(Ok(())))
    }

    fn remove<'a>(&'a self, key: &'a str, expiry: u64) -> StoreFuture<'a, io::Result<()>> {
        let removed = self
            .entries
            .lock()
            .unwrap()
            .remove(&(key.to_string(), expiry))
            .map(drop)
            .ok_or_else(Self::not_found);
        Box::pin(std::future::ready(removed))
    }
}

impl EsiClient {
    /// The entry a URL is kept under: its path's segments and its query's pairs, joined by `_`.
    pub(super) fn cache_key(&self, url: &url::Url) -> Option<String> {
        let path = url.path();
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return None;
        }
        let entry_type = segments[0].to_string();
        let mut entry_id = segments[1..].join("_");

        // Append query parameters to entry ID
        if url.query().is_some_and(|query| !query.is_empty()) {
            let params: Vec<String> = url
                .query_pairs()
                .map(|(k, v)| format!("{}_{}", k, v))
                .collect();
            entry_id.push('_');
            entry_id.push_str(&params.join("_"));
        }

        Some(format!("{}_{}", entry_type, entry_id))
    }

    /// Check if a valid cache entry exists for the given URL, and return its body and page count.
    pub(super) async fn check_cache(
        &self,
        url: &url::Url,
    ) -> Option<(serde_json::Value, Option<u32>)> {
        let store = match &self.cache {
            Some(store) => store,
            None => {
                if self.config.verbose {
                    self.verbose_log(format!("[CACHE MISS] {} (caching disabled)", url.path()));
                }
                return None;
            }
        };
        if self.config.expire {
            if self.config.verbose {
                self.verbose_log(format!("[CACHE MISS] {} (--expire forced)", url.path()));
            }
            return None;
        }

        let key = match self.cache_key(url) {
            Some(key) => key,
            None => {
                if self.config.verbose {
                    self.verbose_log(format!("[CACHE MISS] {} (no entry info)", url.path()));
                }
                return None;
            }
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        let mut seen = MissReasons::default();

        // The index answers a hit without listing the store. Only a miss lists it again, which is
        // how an entry another process wrote since the last listing is found.
        let mut found = self.read_indexed(store, &key, now, &mut seen).await;
        let mut listed = true;
        if found.is_none() {
            listed = self.list_cache(store).await;
            found = self.read_indexed(store, &key, now, &mut seen).await;
        }

        if let Some((value, effective_expiry)) = found {
            if self.config.verbose {
                let remaining = effective_expiry - now;
                let expiry_dt = chrono::DateTime::from_timestamp(effective_expiry as i64, 0)
                    .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                    .unwrap_or_else(|| effective_expiry.to_string());
                self.verbose_log(format!(
                    "[CACHE HIT] {} → expires {} (in {}s)",
                    url.path(),
                    expiry_dt,
                    remaining
                ));
            }
            return Some(value);
        }

        if self.config.verbose {
            if !listed {
                self.verbose_log(format!("[CACHE MISS] {} (cache dir not found)", url.path()));
                return None;
            }
            let reason = if seen.expired {
                "entry expired"
            } else if seen.corrupt {
                "entry corrupt"
            } else {
                "no matching entry"
            };
            let expected_file = format!("{}_<expiry_timestamp>.json", key);
            self.verbose_log(format!(
                "[CACHE MISS] {} ({}) — expected file: {}",
                url.path(),
                reason,
                expected_file
            ));
        }
        None
    }

    /// Reads the newest usable entry the index holds for `key`, with the time it stops being
    /// usable. Every expired entry for the key is deleted on the way, one that has gone from the
    /// store is dropped from the index, and one that does not read or parse is passed over.
    async fn read_indexed(
        &self,
        store: &SharedStore,
        key: &str,
        now: u64,
        seen: &mut MissReasons,
    ) -> Option<((serde_json::Value, Option<u32>), u64)> {
        let expiries = self.cache_index.lock().unwrap().expiries(key);
        let offset = self.config.cache_expiry_offset.as_secs();
        let (usable, expired): (Vec<u64>, Vec<u64>) = expiries
            .into_iter()
            .partition(|expiry| now < expiry + offset);
        for expiry in expired {
            seen.expired = true;
            let _ = store.remove(key, expiry).await;
            self.cache_index.lock().unwrap().remove(key, expiry);
        }
        for expiry in usable {
            match store.read(key, expiry).await {
                Ok(content) => match serde_json::from_str(&content) {
                    Ok(value) => return Some((unwrap_cached(value), expiry + offset)),
                    Err(_) => seen.corrupt = true,
                },
                // Removed by something else since the index saw it, such as --clear-cache.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    self.cache_index.lock().unwrap().remove(key, expiry);
                }
                Err(_) => seen.corrupt = true,
            }
        }
        None
    }

    /// Lists the store into the index, keeping what the index already holds, so an entry this
    /// client wrote while the listing ran is not dropped. `false` when the store cannot be listed,
    /// which for the file store is the state before the first write creates its directory.
    async fn list_cache(&self, store: &SharedStore) -> bool {
        let Ok(found) = store.list().await else {
            return false;
        };
        let mut index = self.cache_index.lock().unwrap();
        index.listings += 1;
        for (key, expiry) in found {
            index.insert(key, expiry);
        }
        true
    }

    /// Caches a response that has already arrived. A write that fails is logged rather than
    /// returned: the body is in hand, so a cache that cannot take it costs the next run a fetch
    /// instead of costing this one the result.
    pub(super) async fn store(
        &self,
        url: &url::Url,
        body: &serde_json::Value,
        pages: Option<u32>,
        expires_header: Option<&str>,
    ) {
        if let Err(error) = self.write_cache(url, body, pages, expires_header).await {
            self.verbose_log(format!("[CACHE WRITE FAILED] {}: {}", url.path(), error));
        }
    }

    /// Write a successful response to the cache, with the page count it arrived with.
    pub(super) async fn write_cache(
        &self,
        url: &url::Url,
        body: &serde_json::Value,
        pages: Option<u32>,
        expires_header: Option<&str>,
    ) -> Result<(), EsiError> {
        let store = match &self.cache {
            Some(store) => store,
            None => return Ok(()),
        };

        let key = match self.cache_key(url) {
            Some(key) => key,
            None => return Ok(()),
        };

        // Parse Expires header to get unix timestamp
        let expiry = match expires_header {
            Some(header) => {
                // Parse HTTP date format (RFC 1123 / RFC 2822)
                let dt = chrono::DateTime::parse_from_rfc2822(header).map_err(io::Error::other)?;
                dt.timestamp() as u64
            }
            None => {
                // Default: cache for 1 hour if no Expires header
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(io::Error::other)?
                    .as_secs()
                    + 3600
            }
        };

        let content = serde_json::to_string(&CachedPageRef { pages, body })?;
        store
            .write(&key, expiry, content)
            .await
            .map_err(EsiError::Io)?;
        self.stats.lock().unwrap().cache_writes += 1;
        let filename = cache_file_name(&key, expiry);
        self.cache_index.lock().unwrap().insert(key, expiry);

        if self.config.verbose {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let remaining = expiry.saturating_sub(now);
            let expiry_dt = chrono::DateTime::from_timestamp(expiry as i64, 0)
                .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                .unwrap_or_else(|| expiry.to_string());
            self.verbose_log(format!(
                "[CACHE WRITE] {} → {} → expires {} (in {}s)",
                url.path(),
                filename,
                expiry_dt,
                remaining
            ));
        }

        Ok(())
    }
}

/// The store's entries by key, each mapped to the expiries the store holds for it. A lookup reads
/// from here, so a hit costs no listing. It is filled by listing the store on a miss and by the
/// client's own writes.
#[derive(Debug, Default)]
pub(super) struct CacheIndex {
    entries: HashMap<String, BTreeSet<u64>>,
    /// How many times the store has been listed, which is what the tests count.
    pub(super) listings: u64,
}

impl CacheIndex {
    fn insert(&mut self, key: String, expiry: u64) {
        self.entries.entry(key).or_default().insert(expiry);
    }

    fn remove(&mut self, key: &str, expiry: u64) {
        if let Some(expiries) = self.entries.get_mut(key) {
            expiries.remove(&expiry);
            if expiries.is_empty() {
                self.entries.remove(key);
            }
        }
    }

    /// The expiries the store holds for `key`, latest first, so the newest response is read first.
    pub(super) fn expiries(&self, key: &str) -> Vec<u64> {
        self.entries
            .get(key)
            .map(|expiries| expiries.iter().rev().copied().collect())
            .unwrap_or_default()
    }
}

/// Why a lookup found nothing usable, for the verbose miss line.
#[derive(Debug, Default)]
struct MissReasons {
    expired: bool,
    corrupt: bool,
}

/// The name a cached response is written under, which the verbose write line also shows.
fn cache_file_name(key: &str, expiry: u64) -> String {
    format!("{}_{}.json", key, expiry)
}

/// Splits a cache file name into its entry and its expiry, or `None` for a file that is not a
/// cached response, such as the temporary file of a write in progress. A sibling such as page 2
/// keeps its own entry, `..._page_2`, so it never answers for page 1.
#[cfg(not(target_arch = "wasm32"))]
fn parse_cache_file_name(name: &str) -> Option<(&str, u64)> {
    let (key, expiry) = name.strip_suffix(".json")?.rsplit_once('_')?;
    Some((key, expiry.parse().ok()?))
}

/// A cache entry as it is written: the body, and the `X-Pages` count the response carried.
#[derive(Serialize)]
struct CachedPageRef<'a> {
    pages: Option<u32>,
    body: &'a serde_json::Value,
}

/// Splits a cache entry into its body and page count. A file written before the count was stored
/// holds the bare body, and reads as one page, which is how every cached page used to read.
fn unwrap_cached(value: serde_json::Value) -> (serde_json::Value, Option<u32>) {
    match value {
        serde_json::Value::Object(mut file)
            if file.len() == 2 && file.contains_key("pages") && file.contains_key("body") =>
        {
            let pages = file
                .get("pages")
                .and_then(serde_json::Value::as_u64)
                .and_then(|pages| u32::try_from(pages).ok());
            let body = file.remove("body").unwrap_or_default();
            (body, pages)
        }
        legacy => (legacy, Some(1)),
    }
}

/// Runs each of the store-agnostic tests in [`expiry_tests`] as a test of its own, marked with the
/// target's test attribute, with a store the async `$make` returns for the test's name, and what
/// has to live as long as the test. Expanded two modules below this one.
#[cfg(test)]
macro_rules! run_expiry_tests {
    ($test:meta, $make:path: $($name:ident),* $(,)?) => {
        $(
            #[$test]
            async fn $name() {
                let (store, _keep) = $make(stringify!($name)).await;
                super::super::expiry_tests::$name(store).await;
            }
        )*
    };
}

/// The shared tests, by name, for each store's list.
#[cfg(test)]
macro_rules! every_expiry_test {
    ($test:meta, $make:path) => {
        run_expiry_tests!(
            $test, $make:
            an_entry_answers_until_its_expiry,
            an_expired_entry_is_a_miss_and_is_removed,
            the_newest_entry_answers_and_expired_ones_are_removed,
            the_expiry_offset_keeps_an_entry_past_its_expiry,
            an_entry_is_used_until_its_expires_header_then_refetched,
            the_clients_own_write_is_found_without_a_listing,
            an_entry_another_writer_adds_is_found_on_the_next_miss,
            an_entry_removed_by_another_writer_is_a_miss,
            a_corrupt_entry_is_passed_over_for_an_older_one,
        );
    };
}

// The file store and tokio's test runtime, which the browser build has neither of.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("eve_lpstore_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn page_one_is_found_past_its_page_siblings() {
        let dir = scratch_dir("page_one");
        let expiry = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let base = "markets_10000002_orders_datasource_tranquility_language_en";
        std::fs::write(dir.join(format!("{}_{}.json", base, expiry)), "[1]").unwrap();
        for page in 2..12 {
            let name = format!("{}_page_{}_{}.json", base, page, expiry);
            std::fs::write(dir.join(name), format!("[{}]", page)).unwrap();
        }

        let client = EsiClient::builder().cache_dir(dir.to_path_buf()).build();
        let url = url::Url::parse(
            "https://esi.evetech.net/markets/10000002/orders/?datasource=tranquility&language=en",
        )
        .unwrap();

        assert_eq!(
            client.check_cache(&url).await,
            Some((serde_json::json!([1]), Some(1)))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn in_an_hour() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600
    }

    /// A client that reads `dir` and has no server to reach, so a test that should be answered
    /// from the cache fails rather than quietly fetching.
    fn offline_client(dir: &std::path::Path) -> EsiClient {
        EsiClient::builder()
            .base_url("http://127.0.0.1:9")
            .cache_dir(dir.to_path_buf())
            .build()
    }

    const ORDERS: &str = "markets_10000002_orders_datasource_tranquility_language_en";

    #[tokio::test]
    async fn a_cached_multi_page_response_returns_every_page() {
        // Page one used to come back from the cache as the only page, so the walk stopped there
        // with pages two onward cached beside it.
        let dir = scratch_dir("every_page");
        let expiry = in_an_hour();
        for (page, name) in [
            (1, format!("{ORDERS}_{expiry}.json")),
            (2, format!("{ORDERS}_page_2_{expiry}.json")),
            (3, format!("{ORDERS}_page_3_{expiry}.json")),
        ] {
            let body = format!(r#"{{"pages":3,"body":[{page}]}}"#);
            std::fs::write(dir.join(name), body).unwrap();
        }

        let orders: Vec<i32> = offline_client(&dir)
            .get("markets/10000002/orders/", &[])
            .await
            .expect("every page is cached");
        assert_eq!(orders, [1, 2, 3]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_cache_file_without_a_page_count_reads_as_one_page() {
        // Files written before the count was stored hold the bare body, so they keep reading the
        // way they always did rather than forcing a refetch.
        let dir = scratch_dir("legacy_page");
        let expiry = in_an_hour();
        std::fs::write(dir.join(format!("{ORDERS}_{expiry}.json")), "[1]").unwrap();
        std::fs::write(dir.join(format!("{ORDERS}_page_2_{expiry}.json")), "[2]").unwrap();

        let orders: Vec<i32> = offline_client(&dir)
            .get("markets/10000002/orders/", &[])
            .await
            .expect("page one is cached");
        assert_eq!(orders, [1]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_written_page_keeps_its_page_count() {
        let dir = scratch_dir("written_count");
        let client = offline_client(&dir);
        let url = client.build_url("markets/10000002/orders/", &[]).unwrap();
        let body = serde_json::json!([{"order_id": 1}]);
        client
            .write_cache(&url, &body, Some(7), None)
            .await
            .unwrap();
        assert_eq!(client.check_cache(&url).await, Some((body, Some(7))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_object_body_is_not_mistaken_for_a_page_count() {
        // A response that is an object, such as a type's details, is cached inside the same
        // wrapper, and only the wrapper's two fields are unwrapped.
        let dir = scratch_dir("object_body");
        let client = offline_client(&dir);
        let url = client.build_url("universe/types/34/", &[]).unwrap();
        let body = serde_json::json!({"pages": 1, "body": "x", "type_id": 34});
        client.write_cache(&url, &body, None, None).await.unwrap();
        assert_eq!(client.check_cache(&url).await, Some((body, None)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn listings(client: &EsiClient) -> u64 {
        client.cache_index.lock().unwrap().listings
    }

    fn orders_url(client: &EsiClient, type_id: i32) -> url::Url {
        client
            .build_url(
                "markets/10000002/orders/",
                &[("type_id", type_id.to_string())],
            )
            .unwrap()
    }

    /// The file name a cached order lookup for `type_id` is written under.
    fn orders_file(type_id: i32, expiry: u64) -> String {
        format!("{ORDERS}_type_id_{type_id}_{expiry}.json")
    }

    #[tokio::test]
    async fn a_hit_after_the_first_lookup_lists_nothing() {
        // The cost this index removes: every lookup used to read the whole directory.
        let dir = scratch_dir("index_hits");
        let expiry = in_an_hour();
        for type_id in [34, 35, 36] {
            std::fs::write(dir.join(orders_file(type_id, expiry)), "[1]").unwrap();
        }
        let client = offline_client(&dir);
        for type_id in [34, 35, 36, 34] {
            let url = orders_url(&client, type_id);
            assert!(client.check_cache(&url).await.is_some(), "{type_id}");
        }
        assert_eq!(
            listings(&client),
            1,
            "only the first lookup listed the directory"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_file_another_process_writes_is_found_on_the_next_miss() {
        let dir = scratch_dir("index_other_process");
        let client = offline_client(&dir);
        let url = orders_url(&client, 34);
        assert_eq!(client.check_cache(&url).await, None);
        // Written behind the client's back, as a second view or a CLI run would.
        std::fs::write(dir.join(orders_file(34, in_an_hour())), "[7]").unwrap();
        assert_eq!(
            client.check_cache(&url).await,
            Some((serde_json::json!([7]), Some(1)))
        );
        assert_eq!(listings(&client), 2, "the miss listed again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_clients_own_write_is_found_without_a_listing() {
        let dir = scratch_dir("index_own_write");
        let client = offline_client(&dir);
        let url = orders_url(&client, 34);
        client
            .write_cache(&url, &serde_json::json!([3]), Some(1), None)
            .await
            .unwrap();
        assert_eq!(
            client.check_cache(&url).await,
            Some((serde_json::json!([3]), Some(1)))
        );
        assert_eq!(listings(&client), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_file_removed_by_something_else_is_a_miss_and_leaves_the_index() {
        let dir = scratch_dir("index_removed");
        let file = dir.join(orders_file(34, in_an_hour()));
        std::fs::write(&file, "[1]").unwrap();
        let client = offline_client(&dir);
        let url = orders_url(&client, 34);
        assert!(client.check_cache(&url).await.is_some());
        std::fs::remove_file(&file).unwrap();
        assert_eq!(client.check_cache(&url).await, None);
        assert!(
            client
                .cache_index
                .lock()
                .unwrap()
                .expiries(&format!("{ORDERS}_type_id_34"))
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_newest_file_answers_and_expired_ones_are_deleted() {
        let dir = scratch_dir("index_newest");
        let now = in_an_hour() - 3600;
        let expired = dir.join(orders_file(34, now - 10));
        let older = dir.join(orders_file(34, now + 600));
        let newer = dir.join(orders_file(34, now + 1200));
        std::fs::write(&expired, "[0]").unwrap();
        std::fs::write(&older, "[1]").unwrap();
        std::fs::write(&newer, "[2]").unwrap();
        let client = offline_client(&dir);
        let url = orders_url(&client, 34);
        assert_eq!(
            client.check_cache(&url).await,
            Some((serde_json::json!([2]), Some(1)))
        );
        assert!(!expired.exists(), "the expired file is deleted");
        assert!(older.exists(), "a usable older file is left alone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_missing_cache_directory_is_a_miss() {
        let dir =
            std::env::temp_dir().join(format!("eve_lpstore_no_cache_dir_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let client = offline_client(&dir);
        assert_eq!(client.check_cache(&orders_url(&client, 34)).await, None);
        assert_eq!(listings(&client), 0, "nothing could be listed");
    }

    #[test]
    fn only_response_files_name_an_entry() {
        assert_eq!(
            parse_cache_file_name("markets_1_orders_datasource_t_1700000000.json"),
            Some(("markets_1_orders_datasource_t", 1700000000))
        );
        assert_eq!(
            parse_cache_file_name("markets_1_orders_page_2_1700000000.json"),
            Some(("markets_1_orders_page_2", 1700000000)),
            "page 2 is its own entry"
        );
        assert_eq!(
            parse_cache_file_name(".markets_1_orders_1700000000.json.4242.tmp"),
            None
        );
        assert_eq!(parse_cache_file_name("notes.txt"), None);
        assert_eq!(parse_cache_file_name("markets_1_orders_soon.json"), None);
    }

    #[tokio::test]
    async fn a_failed_cache_write_is_logged_rather_than_returned() {
        // An Expires header that is not a date fails the write. `store` is what the fetch path
        // calls with a body already in hand, and it has no error to hand back.
        let dir = scratch_dir("write_failure");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = lines.clone();
        let client = EsiClient::builder()
            .base_url("http://127.0.0.1:9")
            .cache_dir(dir.clone())
            .log(move |line| sink.lock().unwrap().push(line))
            .build();
        let url = client.build_url("markets/10000002/orders/", &[]).unwrap();
        client
            .store(&url, &serde_json::json!([1]), Some(1), Some("not a date"))
            .await;
        assert_eq!(client.check_cache(&url).await, None, "nothing was written");
        let lines = lines.lock().unwrap().clone();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with("[CACHE WRITE FAILED] /markets/10000002/orders/:"),
            "{}",
            lines[0]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A directory that is removed when the test ends, whether it passed or not.
    struct RemovedOnDrop(std::path::PathBuf);

    impl Drop for RemovedOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn file_store(name: &str) -> (SharedStore, RemovedOnDrop) {
        let dir = scratch_dir(&format!("store_{name}"));
        (Arc::new(FileStore::new(&dir)), RemovedOnDrop(dir))
    }

    async fn memory_store(_: &str) -> (SharedStore, ()) {
        (Arc::new(MemoryStore::default()), ())
    }

    mod through_the_file_store {
        every_expiry_test!(tokio::test, super::file_store);
    }

    mod through_the_memory_store {
        every_expiry_test!(tokio::test, super::memory_store);
    }

    #[tokio::test]
    async fn the_file_store_keeps_an_entry_as_a_file_of_its_name() {
        // What the existing cache directories hold, so a cache written before the store trait
        // still reads.
        let dir = scratch_dir("store_file_name");
        let store = FileStore::new(&dir);
        store
            .write("a_b", 1700000000, "[1]".to_string())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("a_b_1700000000.json")).unwrap(),
            "[1]"
        );
        assert_eq!(
            store.list().await.unwrap(),
            [("a_b".to_string(), 1700000000)]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The store-agnostic tests in a browser, through the Cache API and the memory store. They need a
/// browser to run in (see the README's "Develop").
#[cfg(all(test, target_arch = "wasm32"))]
mod browser_tests {
    use super::*;
    use crate::esi::CacheApiStore;

    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    /// A cache of its own for each test, emptied first, since the browser keeps it from an earlier
    /// run in the same profile.
    async fn cache_api_store(name: &str) -> (SharedStore, ()) {
        let name = format!("eve_lpstore_test_{name}");
        CacheApiStore::delete(&name).await.unwrap();
        (Arc::new(CacheApiStore::open(&name).await.unwrap()), ())
    }

    async fn memory_store(_: &str) -> (SharedStore, ()) {
        (Arc::new(MemoryStore::default()), ())
    }

    mod through_the_cache_api_store {
        every_expiry_test!(wasm_bindgen_test::wasm_bindgen_test, super::cache_api_store);
    }

    mod through_the_memory_store {
        every_expiry_test!(wasm_bindgen_test::wasm_bindgen_test, super::memory_store);
    }
}

/// Tests of the client's cache that hold for any [`ResponseStore`], written against the trait
/// alone, so a store for another target can run them too. Each takes an empty store.
#[cfg(test)]
pub(crate) mod expiry_tests {
    use super::*;

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    /// A client of `store` with no server to reach, so a lookup the cache should answer fails
    /// rather than quietly fetching.
    fn client(store: &SharedStore, offset: u64) -> EsiClient {
        EsiClient::builder()
            .base_url("http://127.0.0.1:9")
            .store(store.clone())
            .cache_expiry_offset(std::time::Duration::from_secs(offset))
            .build()
    }

    fn orders_url(client: &EsiClient, type_id: i32) -> url::Url {
        client
            .build_url(
                "markets/10000002/orders/",
                &[("type_id", type_id.to_string())],
            )
            .unwrap()
    }

    /// The URL's key, and an entry for it as the client writes one, with `body` as one page.
    fn entry(client: &EsiClient, url: &url::Url, body: i32) -> (String, String) {
        let key = client.cache_key(url).unwrap();
        (key, format!(r#"{{"pages":1,"body":[{body}]}}"#))
    }

    fn answer(body: i32) -> Option<(serde_json::Value, Option<u32>)> {
        Some((serde_json::json!([body]), Some(1)))
    }

    async fn holds(store: &SharedStore, key: &str, expiry: u64) -> bool {
        let entries = store.list().await.unwrap_or_default();
        entries.contains(&(key.to_string(), expiry))
    }

    fn listings(client: &EsiClient) -> u64 {
        client.cache_index.lock().unwrap().listings
    }

    /// An `Expires` header for `at`, as ESI writes one.
    fn expires(at: u64) -> String {
        chrono::DateTime::from_timestamp(at as i64, 0)
            .unwrap()
            .format("%a, %d %b %Y %H:%M:%S GMT")
            .to_string()
    }

    pub(crate) async fn an_entry_answers_until_its_expiry(store: SharedStore) {
        let client = client(&store, 0);
        let url = orders_url(&client, 34);
        let (key, content) = entry(&client, &url, 1);
        store.write(&key, now() + 600, content).await.unwrap();
        assert_eq!(client.check_cache(&url).await, answer(1));
    }

    pub(crate) async fn an_expired_entry_is_a_miss_and_is_removed(store: SharedStore) {
        let client = client(&store, 0);
        let url = orders_url(&client, 34);
        let (key, content) = entry(&client, &url, 1);
        let expiry = now() - 10;
        store.write(&key, expiry, content).await.unwrap();
        assert_eq!(client.check_cache(&url).await, None);
        assert!(
            !holds(&store, &key, expiry).await,
            "the expired entry is removed"
        );
    }

    pub(crate) async fn the_newest_entry_answers_and_expired_ones_are_removed(store: SharedStore) {
        let client = client(&store, 0);
        let url = orders_url(&client, 34);
        let now = now();
        let key = client.cache_key(&url).unwrap();
        for (expiry, body) in [(now - 10, 0), (now + 600, 1), (now + 1200, 2)] {
            let (_, content) = entry(&client, &url, body);
            store.write(&key, expiry, content).await.unwrap();
        }
        assert_eq!(client.check_cache(&url).await, answer(2));
        assert!(
            !holds(&store, &key, now - 10).await,
            "the expired entry is removed"
        );
        assert!(
            holds(&store, &key, now + 600).await,
            "a usable older entry is left alone"
        );
    }

    pub(crate) async fn the_expiry_offset_keeps_an_entry_past_its_expiry(store: SharedStore) {
        let offset_client = client(&store, 60);
        let url = orders_url(&offset_client, 34);
        let (key, content) = entry(&offset_client, &url, 1);
        store.write(&key, now() - 10, content).await.unwrap();
        assert_eq!(
            offset_client.check_cache(&url).await,
            answer(1),
            "ten seconds past its expiry is within a minute's offset"
        );
        assert_eq!(
            client(&store, 0).check_cache(&url).await,
            None,
            "without the offset it has expired"
        );
    }

    pub(crate) async fn an_entry_is_used_until_its_expires_header_then_refetched(
        store: SharedStore,
    ) {
        // The fetch path writes each response with the Expires header it came with. A response
        // that has expired is not answered from the cache, so the next lookup fetches it again,
        // and the fresh response's write is what answers from then on.
        let client = client(&store, 0);
        let url = orders_url(&client, 34);
        let key = client.cache_key(&url).unwrap();
        let stale = now() - 10;
        client
            .store(
                &url,
                &serde_json::json!([1]),
                Some(1),
                Some(&expires(stale)),
            )
            .await;
        assert_eq!(client.check_cache(&url).await, None, "past its Expires");
        let fresh = now() + 600;
        client
            .store(
                &url,
                &serde_json::json!([2]),
                Some(1),
                Some(&expires(fresh)),
            )
            .await;
        assert_eq!(client.check_cache(&url).await, answer(2));
        assert!(
            !holds(&store, &key, stale).await,
            "the stale entry is removed"
        );
        assert!(
            holds(&store, &key, fresh).await,
            "the fresh entry is kept under the expiry its header gave"
        );
    }

    pub(crate) async fn the_clients_own_write_is_found_without_a_listing(store: SharedStore) {
        let client = client(&store, 0);
        let url = orders_url(&client, 34);
        client
            .write_cache(&url, &serde_json::json!([3]), Some(1), None)
            .await
            .unwrap();
        assert_eq!(client.check_cache(&url).await, answer(3));
        assert_eq!(listings(&client), 0);
    }

    pub(crate) async fn an_entry_another_writer_adds_is_found_on_the_next_miss(store: SharedStore) {
        let client = client(&store, 0);
        let url = orders_url(&client, 34);
        assert_eq!(client.check_cache(&url).await, None);
        // Written behind the client's back, as a second view or a CLI run would.
        let (key, content) = entry(&client, &url, 7);
        store.write(&key, now() + 600, content).await.unwrap();
        assert_eq!(client.check_cache(&url).await, answer(7));
        assert_eq!(listings(&client), 2, "the miss listed again");
    }

    pub(crate) async fn an_entry_removed_by_another_writer_is_a_miss(store: SharedStore) {
        let client = client(&store, 0);
        let url = orders_url(&client, 34);
        let (key, content) = entry(&client, &url, 1);
        let expiry = now() + 600;
        store.write(&key, expiry, content).await.unwrap();
        assert_eq!(client.check_cache(&url).await, answer(1));
        store.remove(&key, expiry).await.unwrap();
        assert_eq!(client.check_cache(&url).await, None);
        assert!(
            client.cache_index.lock().unwrap().expiries(&key).is_empty(),
            "the index lets go of it"
        );
    }

    pub(crate) async fn a_corrupt_entry_is_passed_over_for_an_older_one(store: SharedStore) {
        let client = client(&store, 0);
        let url = orders_url(&client, 34);
        let (key, content) = entry(&client, &url, 1);
        let now = now();
        store.write(&key, now + 600, content).await.unwrap();
        store
            .write(&key, now + 1200, "not json".to_string())
            .await
            .unwrap();
        assert_eq!(client.check_cache(&url).await, answer(1));
    }
}
