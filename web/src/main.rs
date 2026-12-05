//! The eve_lpstore view as a web page. Built for wasm32 with trunk (README.md, "Develop"); the page
//! fetches the static data from `data/` beside it and then runs the same view as `--tui`.

#[cfg(target_arch = "wasm32")]
mod page;

#[cfg(target_arch = "wasm32")]
fn main() {
    page::main();
}

/// A native build has no page to run, so it says how to build one instead.
#[cfg(not(target_arch = "wasm32"))]
fn main() -> std::process::ExitCode {
    eprintln!(
        "eve_lpstore_web is a web page: build it for wasm32 with trunk, as README.md \
         describes under \"Develop\"."
    );
    std::process::ExitCode::FAILURE
}
