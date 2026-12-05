//! Starting the view in the page: the screen (Ratzilla's WebGL2 backend), the keyboard, and the
//! static data fetch the view calls on.

use eve_lpstore::StaticData;
use eve_lpstore::esi::{CacheApiStore, SharedStore};
use eve_lpstore::tui::web::{LoadStaticData, View};
use ratzilla::ratatui::Terminal;
use ratzilla::{WebGl2Backend, WebRenderer};
use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use url::Url;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::KeyboardEvent;

/// The static data files, in the order `StaticData::from_texts` takes their texts. The example
/// `extract_static_data` writes them under these names.
const STATIC_DATA_FILES: [&str; 4] = [
    "regions.json",
    "corporations.json",
    "types.json",
    "corporation_agent_stations.json",
];

/// The name of the Cache API cache that keeps ESI responses between visits.
const STORE_NAME: &str = "eve_lpstore";

/// Opens the response store, then starts the view with it, or, when the page cannot hold the view,
/// says why in the page and the console. The store is opened first so the view's first run already
/// has it; when it cannot be opened the view says why and keeps responses for the visit only.
pub fn main() {
    console_error_panic_hook::set_once();
    wasm_bindgen_futures::spawn_local(async {
        let store = CacheApiStore::open(STORE_NAME)
            .await
            .map(|store| Arc::new(store) as SharedStore);
        if let Err(reason) = start(store) {
            let message = format!("eve_lpstore could not start: {reason}");
            web_sys::console::error_1(&message.as_str().into());
            if let Some(body) = web_sys::window()
                .and_then(|window| window.document())
                .and_then(|document| document.body())
            {
                body.set_text_content(Some(&message));
            }
        }
    });
}

fn start(store: io::Result<SharedStore>) -> Result<(), String> {
    let window = web_sys::window().ok_or("there is no window")?;
    let page = window
        .location()
        .href()
        .map_err(|error| format!("the page has no address: {error:?}"))?;
    let data = Url::parse(&page)
        .and_then(|page| page.join("data/"))
        .map_err(|error| format!("the page's address {page} does not parse: {error}"))?;
    let load_from = data.clone();
    let load: LoadStaticData = Box::new(move || {
        let data = load_from.clone();
        Box::pin(async move { fetch_static_data(&data).await })
    });
    let view = Rc::new(RefCell::new(View::new(load, data.as_str(), store)));

    // Keys are taken on the window rather than through the backend's callback, which listens on
    // the canvas only once it has the focus, and cannot stop the browser's own action for a key:
    // Tab would move the focus off the canvas, and `/` would open Firefox's quick find.
    let keys = Closure::<dyn FnMut(KeyboardEvent)>::new({
        let view = view.clone();
        move |event: KeyboardEvent| {
            if event.is_composing() {
                return;
            }
            let taken = view.borrow_mut().on_key(
                &event.key(),
                event.ctrl_key(),
                event.alt_key(),
                event.shift_key(),
                event.meta_key(),
            );
            if taken {
                event.prevent_default();
            }
        }
    });
    window
        .add_event_listener_with_callback("keydown", keys.as_ref().unchecked_ref())
        .map_err(|error| format!("could not listen for keys: {error:?}"))?;
    // The listener lives as long as the page.
    keys.forget();

    let backend = WebGl2Backend::new().map_err(|error| format!("no WebGL2 screen: {error}"))?;
    let terminal = Terminal::new(backend).map_err(|error| format!("no screen: {error}"))?;
    terminal.draw_web(move |frame| view.borrow_mut().draw(frame));
    Ok(())
}

/// Fetches the four static data files from `data` and reads them, or says which one failed and
/// why, for the view's static data dialog.
async fn fetch_static_data(data: &Url) -> Result<StaticData, String> {
    let mut texts = Vec::with_capacity(STATIC_DATA_FILES.len());
    for name in STATIC_DATA_FILES {
        let url = data
            .join(name)
            .map_err(|error| format!("{name}: {error}"))?;
        let text = fetch_text(url)
            .await
            .map_err(|error| format!("could not fetch {name}: {error}"))?;
        texts.push(text);
    }
    StaticData::from_texts(&texts[0], &texts[1], &texts[2], &texts[3])
        .map_err(|error| error.to_string())
}

/// The body of a successful response from `url`. A status outside 2xx, such as the 404 a page
/// built without the data gives, is an error.
async fn fetch_text(url: Url) -> Result<String, reqwest::Error> {
    reqwest::get(url).await?.error_for_status()?.text().await
}
