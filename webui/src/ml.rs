//! Bindings to the vendored JavaScript map libraries.
//!
//! MapLibre GL JS v6 is an ES module with named exports only: it is imported straight from
//! vendor/maplibre-gl.mjs (`raw_module`, relative to the generated glue in the dist root), so no
//! JS shim is needed. pmtiles.js and basemaps.js are classic scripts that define the globals
//! `pmtiles` and `basemaps`; index.html loads them before the app.

use wasm_bindgen::prelude::*;

#[wasm_bindgen(raw_module = "./vendor/maplibre-gl.mjs")]
extern "C" {
    #[wasm_bindgen(js_name = setWorkerUrl)]
    pub fn set_worker_url(url: &str);

    #[wasm_bindgen(js_name = addProtocol)]
    pub fn add_protocol(name: &str, f: &JsValue);

    #[wasm_bindgen(js_name = Map)]
    pub type MlMap;
    #[wasm_bindgen(catch, constructor, js_class = "Map")]
    pub fn new(opts: &JsValue) -> Result<MlMap, JsValue>;
    #[wasm_bindgen(method, js_name = addControl)]
    pub fn add_control(this: &MlMap, control: &JsValue, position: &str);
    #[wasm_bindgen(method)]
    pub fn on(this: &MlMap, event: &str, f: &js_sys::Function);
    #[wasm_bindgen(method, js_name = on)]
    pub fn on_layer(this: &MlMap, event: &str, layer: &str, f: &js_sys::Function);
    #[wasm_bindgen(method, js_name = addImage)]
    pub fn add_image(this: &MlMap, id: &str, image: &JsValue, opts: &JsValue);
    #[wasm_bindgen(method, js_name = addSource)]
    pub fn add_source(this: &MlMap, id: &str, source: &JsValue);
    #[wasm_bindgen(method, js_name = addLayer)]
    pub fn add_layer(this: &MlMap, layer: &JsValue);
    #[wasm_bindgen(method, js_name = getSource)]
    pub fn get_source(this: &MlMap, id: &str) -> Option<GeoJsonSource>;
    #[wasm_bindgen(method, js_name = getCanvas)]
    pub fn get_canvas(this: &MlMap) -> web_sys::HtmlElement;
    #[wasm_bindgen(method)]
    pub fn resize(this: &MlMap);
    #[wasm_bindgen(method, js_name = getZoom)]
    pub fn get_zoom(this: &MlMap) -> f64;
    #[wasm_bindgen(method, js_name = flyTo)]
    pub fn fly_to(this: &MlMap, opts: &JsValue);
    #[wasm_bindgen(method, js_name = jumpTo)]
    pub fn jump_to(this: &MlMap, opts: &JsValue);
    #[wasm_bindgen(method, js_name = fitBounds)]
    pub fn fit_bounds(this: &MlMap, bounds: &JsValue, opts: &JsValue);

    pub type GeoJsonSource;
    #[wasm_bindgen(method, js_name = setData)]
    pub fn set_data(this: &GeoJsonSource, data: &JsValue);

    #[wasm_bindgen(js_name = NavigationControl)]
    pub type NavigationControl;
    #[wasm_bindgen(constructor, js_class = "NavigationControl")]
    pub fn new(opts: &JsValue) -> NavigationControl;

    #[wasm_bindgen(js_name = ScaleControl)]
    pub type ScaleControl;
    #[wasm_bindgen(constructor, js_class = "ScaleControl")]
    pub fn new(opts: &JsValue) -> ScaleControl;

    #[wasm_bindgen(js_name = Popup)]
    pub type Popup;
    #[wasm_bindgen(constructor, js_class = "Popup")]
    pub fn new(opts: &JsValue) -> Popup;
    #[wasm_bindgen(method, js_name = setLngLat)]
    pub fn set_lng_lat(this: &Popup, ll: &JsValue) -> Popup;
    #[wasm_bindgen(method, js_name = setHTML)]
    pub fn set_html(this: &Popup, html: &str) -> Popup;
    #[wasm_bindgen(method, js_name = addTo)]
    pub fn add_to(this: &Popup, map: &MlMap) -> Popup;
    #[wasm_bindgen(method)]
    pub fn remove(this: &Popup) -> Popup;
}

// Globals from vendor/pmtiles.js and vendor/basemaps.js.
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = pmtiles, js_name = Protocol)]
    pub type PmProtocol;
    #[wasm_bindgen(constructor, js_namespace = pmtiles, js_class = "Protocol")]
    pub fn new() -> PmProtocol;

    #[wasm_bindgen(js_namespace = basemaps, js_name = namedFlavor)]
    pub fn named_flavor(name: &str) -> JsValue;
    #[wasm_bindgen(js_namespace = basemaps, js_name = layers)]
    pub fn basemap_layers(source: &str, flavor: &JsValue, opts: &JsValue) -> JsValue;
}
