//! Browser trading screen for the intraday robot, compiled to WebAssembly.
//!
//! The whole simulation (scenario, exchange, market agents, robot) runs inside
//! the browser; the GUI advances it minute by minute and lets the operator
//! intervene live (kill switch, fat finger, disconnect).

mod app;
mod history;

pub use app::TradingApp;

#[cfg(target_arch = "wasm32")]
mod web {
    use wasm_bindgen::prelude::*;

    /// Handle kept by the JavaScript side.
    #[wasm_bindgen]
    pub struct WebHandle {
        runner: eframe::WebRunner,
    }

    #[wasm_bindgen]
    impl WebHandle {
        #[wasm_bindgen(constructor)]
        #[allow(clippy::new_without_default)]
        pub fn new() -> Self {
            Self { runner: eframe::WebRunner::new() }
        }

        /// Start the app on the given canvas. `params` is the page's query string.
        #[wasm_bindgen]
        pub async fn start(&self, canvas: web_sys::HtmlCanvasElement, params: String) -> Result<(), JsValue> {
            self.runner
                .start(
                    canvas,
                    eframe::WebOptions::default(),
                    Box::new(move |cc| Ok(Box::new(crate::TradingApp::new(cc, &params)))),
                )
                .await
        }
    }
}
