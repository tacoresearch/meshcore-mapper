//! Browser helpers: fetch, timers, media queries, dates formatted by the browser's locale.

use std::cell::Cell;

use js_sys::{Array, Object, Promise, Reflect};
use leptos::prelude::{document, window};
use serde::de::DeserializeOwned;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

pub fn now_s() -> f64 {
    js_sys::Date::now() / 1000.0
}

pub fn now_ms() -> f64 {
    js_sys::Date::now()
}

pub fn media(q: &str) -> bool {
    window().match_media(q).ok().flatten().is_some_and(|m| m.matches())
}

/// Phones: the layout switches at 800 px (as in app.css).
pub fn is_phone() -> bool {
    media("(max-width: 800px)")
}

pub fn dark() -> bool {
    media("(prefers-color-scheme: dark)")
}

pub fn hash() -> String {
    window().location().hash().unwrap_or_default()
}

pub fn set_hash(h: &str) {
    let _ = window().location().set_hash(h);
}

pub fn replace_hash(h: &str) {
    if let Ok(hist) = window().history() {
        let _ = hist.replace_state_with_url(&JsValue::NULL, "", Some(h));
    }
}

pub fn by_id<T: JsCast>(id: &str) -> Option<T> {
    document().get_element_by_id(id).and_then(|e| e.dyn_into::<T>().ok())
}

pub fn css_var(name: &str) -> String {
    window()
        .get_computed_style(&document().document_element().unwrap())
        .ok()
        .flatten()
        .and_then(|s| s.get_property_value(name).ok())
        .unwrap_or_default()
        .trim()
        .to_string()
}

pub fn js_err(e: JsValue) -> String {
    Reflect::get(&e, &"message".into()).ok().and_then(|m| m.as_string()).or_else(|| e.as_string()).unwrap_or_else(|| "error".into())
}

// ------------------------------------------------------------------ timers

/// Resolves after `ms` milliseconds (setTimeout).
pub async fn sleep(ms: i32) {
    let p = Promise::new(&mut |res, _| {
        let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(&res, ms);
    });
    let _ = JsFuture::from(p).await;
}

/// Wait until the view has re-rendered (rendering runs in microtasks; a timeout runs after them).
pub async fn tick() {
    sleep(0).await
}

/// One pending setTimeout that can be replaced or cancelled (JS: clearTimeout(t); t = setTimeout()).
pub struct Timer(Cell<Option<i32>>);

impl Timer {
    pub const fn new() -> Self {
        Timer(Cell::new(None))
    }
    pub fn clear(&self) {
        if let Some(id) = self.0.take() {
            window().clear_timeout_with_handle(id);
        }
    }
    pub fn set(&self, ms: i32, f: impl FnOnce() + 'static) {
        self.clear();
        let cb = Closure::once_into_js(f);
        if let Ok(id) = window().set_timeout_with_callback_and_timeout_and_arguments_0(cb.unchecked_ref(), ms) {
            self.0.set(Some(id));
        }
    }
}

// ------------------------------------------------------------------ fetch

pub struct HttpError {
    pub status: Option<u16>,
    pub message: String,
}

async fn fetch_raw(url: &str, init: Option<&web_sys::RequestInit>) -> Result<web_sys::Response, String> {
    let p = match init {
        Some(i) => window().fetch_with_str_and_init(url, i),
        None => window().fetch_with_str(url),
    };
    let r = JsFuture::from(p).await.map_err(js_err)?;
    Ok(r.unchecked_into())
}

async fn body_text(r: &web_sys::Response) -> Result<String, String> {
    let p = r.text().map_err(js_err)?;
    Ok(JsFuture::from(p).await.map_err(js_err)?.as_string().unwrap_or_default())
}

/// GET; returns the HTTP status and the parsed body when the status is 2xx.
pub async fn get<T: DeserializeOwned>(url: &str) -> Result<(u16, Option<T>), String> {
    let r = fetch_raw(url, None).await?;
    let status = r.status();
    if !r.ok() {
        return Ok((status, None));
    }
    let text = body_text(&r).await?;
    let v = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    Ok((status, Some(v)))
}

/// GET that treats any non-2xx as an error ("api/map returned 500").
pub async fn get_ok<T: DeserializeOwned>(url: &str) -> Result<T, String> {
    match get(url).await? {
        (_, Some(v)) => Ok(v),
        (s, None) => Err(format!("{} returned {s}", url.split('?').next().unwrap_or(url))),
    }
}

/// Every POST carries this header; the server refuses POSTs without it (cross-site protection).
pub async fn post(path: &str, body: serde_json::Value) -> Result<serde_json::Value, HttpError> {
    let init = web_sys::RequestInit::new();
    init.set_method("POST");
    let headers = web_sys::Headers::new().map_err(|e| HttpError { status: None, message: js_err(e) })?;
    let _ = headers.set("Content-Type", "application/json");
    let _ = headers.set("X-Requested-With", "meshcore-mapper");
    init.set_headers(&headers);
    init.set_body(&JsValue::from_str(&body.to_string()));
    init.set_credentials(web_sys::RequestCredentials::SameOrigin);
    let r = fetch_raw(path, Some(&init)).await.map_err(|m| HttpError { status: None, message: m })?;
    let status = r.status();
    let data: serde_json::Value =
        body_text(&r).await.ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(serde_json::json!({}));
    if !r.ok() {
        let msg = data
            .get("error")
            .and_then(|e| e.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("request failed ({status})"));
        return Err(HttpError { status: Some(status), message: msg });
    }
    Ok(data)
}

// ------------------------------------------------------------------ dates in the browser's locale

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = Date)]
    type LocalDate;
    #[wasm_bindgen(constructor, js_class = "Date")]
    fn new(ms: f64) -> LocalDate;
    /// Called with no arguments: the browser's own locale and default format.
    #[wasm_bindgen(method, js_name = toLocaleString)]
    fn to_locale_string_default(this: &LocalDate) -> String;
    #[wasm_bindgen(method, js_name = toLocaleTimeString)]
    fn to_locale_time_string_default(this: &LocalDate) -> String;
}

fn local_date(ts_s: f64) -> LocalDate {
    LocalDate::new(ts_s * 1000.0)
}

fn date(ts_s: f64) -> js_sys::Date {
    js_sys::Date::new(&JsValue::from_f64(ts_s * 1000.0))
}

/// `new Date(ts * 1000).toLocaleString()`
pub fn locale_string(ts_s: f64) -> String {
    local_date(ts_s).to_locale_string_default()
}

/// `new Date(ts * 1000).toLocaleTimeString()`
pub fn locale_time(ts_s: f64) -> String {
    local_date(ts_s).to_locale_time_string_default()
}

/// An `Intl.DateTimeFormat(undefined, options)`.
#[derive(Clone)]
pub struct DateFmt(js_sys::Function);

impl DateFmt {
    pub fn new(opts: &[(&str, &str)]) -> Self {
        let o = Object::new();
        for (k, v) in opts {
            let _ = Reflect::set(&o, &JsValue::from_str(k), &JsValue::from_str(v));
        }
        let f = js_sys::Intl::DateTimeFormat::new(&Array::new(), &o);
        DateFmt(f.format())
    }
    pub fn fmt(&self, ts_s: f64) -> String {
        self.0.call1(&JsValue::NULL, &date(ts_s)).ok().and_then(|v| v.as_string()).unwrap_or_default()
    }
}

/// `String.prototype.localeCompare(b, undefined, { sensitivity: 'base' })`
pub fn locale_compare_base(a: &str, b: &str) -> std::cmp::Ordering {
    let o = Object::new();
    let _ = Reflect::set(&o, &"sensitivity".into(), &"base".into());
    let r = js_sys::JsString::from(a).locale_compare(b, &Array::new(), &o);
    r.cmp(&0)
}

/// JSON (built with serde_json) as a JS object, for MapLibre options and GeoJSON.
pub fn to_js(v: &serde_json::Value) -> JsValue {
    js_sys::JSON::parse(&v.to_string()).unwrap_or(JsValue::NULL)
}
