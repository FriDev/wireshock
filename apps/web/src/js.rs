//! wasm-bindgen bridges to the small JS modules in `apps/web/js`.
#![allow(dead_code)]
use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/js/snooze.js")]
extern "C" {
    #[wasm_bindgen(js_name = parseSnoozeTime)]
    pub fn parse_snooze_time(value: &str, now: f64) -> f64;
}

#[wasm_bindgen(module = "/js/net.js")]
extern "C" {
    #[wasm_bindgen(js_name = setAccountOwner)]
    pub fn set_account_owner(owner: Option<String>);
    #[wasm_bindgen(js_name = cachedAccountOwner)]
    pub fn cached_account_owner() -> Option<String>;
    #[wasm_bindgen(js_name = isDemo)]
    pub fn is_demo() -> bool;
    #[wasm_bindgen(js_name = setDemo)]
    pub fn set_demo(on: bool);
    #[wasm_bindgen(js_name = demoRequested)]
    pub fn demo_requested() -> bool;
    #[wasm_bindgen(js_name = isLocalHost)]
    pub fn is_local_host() -> bool;
    #[wasm_bindgen(catch, js_name = api)]
    pub async fn api_raw(method: &str, path: &str, body: Option<String>) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = apiKeepalive)]
    pub fn api_keepalive(method: &str, path: &str, body: Option<String>);
    #[wasm_bindgen(catch, js_name = streamSearch)]
    pub async fn stream_search(
        path: &str,
        controller: &web_sys::AbortController,
        on_update: &Closure<dyn FnMut(String)>,
    ) -> Result<(), JsValue>;
    #[wasm_bindgen(catch, js_name = downloadAttachment)]
    pub async fn download_attachment(message_id: f64, part_id: &str, filename: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = saveText)]
    pub fn save_text(filename: &str, text: &str, mime: &str);
    #[wasm_bindgen(js_name = eventsConnect)]
    pub fn events_connect(on_msg: &Closure<dyn FnMut(String)>, on_state: &Closure<dyn FnMut(String)>);
    #[wasm_bindgen(js_name = eventsSend)]
    pub fn events_send(json: &str);
}

#[wasm_bindgen(module = "/js/idb.js")]
extern "C" {
    #[wasm_bindgen(js_name = idbUse)]
    pub fn idb_use(name: &str);
    #[wasm_bindgen(catch, js_name = idbGetAll)]
    pub async fn idb_get_all(store: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = idbGet)]
    pub async fn idb_get(store: &str, key_json: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = idbPutMany)]
    pub async fn idb_put_many(store: &str, arr_json: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = idbDeleteMany)]
    pub async fn idb_delete_many(store: &str, keys_json: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = idbClear)]
    pub async fn idb_clear(stores_json: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = idbMetaGet)]
    pub async fn idb_meta_get(key: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = idbMetaSet)]
    pub async fn idb_meta_set(key: &str, json: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = idbBodyGet)]
    pub async fn idb_body_get(id: f64) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = idbBodyPut)]
    pub async fn idb_body_put(id: f64, detail_json: &str, max_entries: u32) -> Result<JsValue, JsValue>;
}

#[wasm_bindgen(module = "/js/platform.js")]
extern "C" {
    #[wasm_bindgen(js_name = initSidebarTooltips)]
    pub fn init_sidebar_tooltips();
    #[wasm_bindgen(js_name = initComposeViewport)]
    pub fn init_compose_viewport();
    #[wasm_bindgen(js_name = passkeySupported)]
    pub fn passkey_supported() -> bool;
    #[wasm_bindgen(catch, js_name = passkeyCreate)]
    pub async fn passkey_create(public_key_json: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = passkeyGet)]
    pub async fn passkey_get(public_key_json: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = encryptBackup)]
    pub async fn encrypt_backup(plain: &str, pass: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = decryptBackup)]
    pub async fn decrypt_backup(file_text: &str, pass: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = fileToBase64)]
    pub async fn file_to_base64(file: &web_sys::File) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = fileText)]
    pub async fn file_text(file: &web_sys::File) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = copyText)]
    pub async fn copy_text(s: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = execFormat)]
    pub fn exec_format(cmd: &str, value: Option<String>);
    #[wasm_bindgen(js_name = notifPermission)]
    pub fn notif_permission() -> String;
    #[wasm_bindgen(catch, js_name = notificationActionPair)]
    pub async fn notification_action_pair(owner: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = setNotificationActionPair)]
    pub async fn set_notification_action_pair(owner: &str, value: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = pushSupported)]
    pub fn push_supported() -> bool;
    #[wasm_bindgen(catch, js_name = requestNotifPermission)]
    pub async fn request_notif_permission() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = pushSubscribe)]
    pub async fn push_subscribe(vapid: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = pushUnsubscribe)]
    pub async fn push_unsubscribe() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = pushEndpoint)]
    pub async fn push_endpoint() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = localNotify)]
    pub async fn local_notify(title: &str, body: &str, url: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = setBadge)]
    pub fn set_badge(n: u32);
    #[wasm_bindgen(js_name = openAndroidConnection)]
    pub fn open_android_connection();
    #[wasm_bindgen(js_name = isAndroidWrapper)]
    pub fn is_android_wrapper() -> bool;
    #[wasm_bindgen(js_name = isIos)]
    pub fn is_ios() -> bool;
    #[wasm_bindgen(js_name = isStandalone)]
    pub fn is_standalone() -> bool;
    #[wasm_bindgen(js_name = prefersDark)]
    pub fn prefers_dark() -> bool;
    #[wasm_bindgen(js_name = onColorSchemeChange)]
    pub fn on_color_scheme_change(cb: &Closure<dyn FnMut(bool)>);
    #[wasm_bindgen(js_name = swRegister)]
    pub fn sw_register(on_update: &Closure<dyn FnMut()>, on_message: &Closure<dyn FnMut(String)>);
    #[wasm_bindgen(js_name = swApplyUpdate)]
    pub fn sw_apply_update();
    #[wasm_bindgen(catch, js_name = requestBgSync)]
    pub async fn request_bg_sync() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = sanitizeComposeHtml)]
    pub fn sanitize_compose_html(html: &str, allow_signature_images: bool) -> String;
    #[wasm_bindgen(js_name = bindMessageDetails)]
    pub fn bind_message_details(panel: &web_sys::HtmlElement);
    #[wasm_bindgen(js_name = closeMessageDetails)]
    pub fn close_message_details(restore_focus: bool) -> bool;
    #[wasm_bindgen(js_name = buildSrcdoc)]
    pub fn build_srcdoc(html: &str, allow_remote: bool, message_id: f64, dark: bool, cid_map: &str) -> JsValue;
    #[wasm_bindgen(js_name = autoHeight)]
    pub fn auto_height(iframe: &web_sys::HtmlIFrameElement);
    #[wasm_bindgen(js_name = now)]
    pub fn now() -> f64;
    #[wasm_bindgen(js_name = localParts)]
    pub fn local_parts(ms: f64) -> Vec<i32>;
    #[wasm_bindgen(js_name = fmtShortTime)]
    pub fn fmt_short_time(ms: f64) -> String;
    #[wasm_bindgen(js_name = fmtTime)]
    pub fn fmt_time(ms: f64) -> String;
    #[wasm_bindgen(js_name = fmtDate)]
    pub fn fmt_date(ms: f64, with_year: bool) -> String;
    #[wasm_bindgen(js_name = fmtFull)]
    pub fn fmt_full(ms: f64) -> String;
    #[wasm_bindgen(js_name = localAt)]
    pub fn local_at(days: i32, hour: i32, minute: i32) -> f64;
    #[wasm_bindgen(js_name = parseLocalInput)]
    pub fn parse_local_input(v: &str) -> f64;
    #[wasm_bindgen(js_name = randomId)]
    pub fn random_id() -> String;
    #[wasm_bindgen(js_name = onlineNow)]
    pub fn online_now() -> bool;
    #[wasm_bindgen(js_name = focusEl)]
    pub fn focus_el(sel: &str);
    #[wasm_bindgen(catch, js_name = pickFile)]
    pub async fn pick_file(accept: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = shareParams)]
    pub fn share_params() -> Option<String>;
    #[wasm_bindgen(js_name = vibrate)]
    pub fn vibrate(ms: u32);
}

/// Read a property from a JS object.
pub fn prop(obj: &JsValue, key: &str) -> JsValue {
    js_sys::Reflect::get(obj, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
}

/// Human readable message from a rejected JS promise.
pub fn err_msg(e: &JsValue) -> String {
    if let Some(s) = e.as_string() {
        return s;
    }
    let m = prop(e, "message");
    m.as_string().unwrap_or_else(|| "Something went wrong".into())
}

pub fn err_name(e: &JsValue) -> String {
    prop(e, "name").as_string().unwrap_or_default()
}
