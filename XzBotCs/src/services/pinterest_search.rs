use crate::search_types::BingImageResult;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::json;
use std::sync::{Mutex, OnceLock};

const BASE_URL: &str = "https://in.pinterest.com";
const SEARCH_URL: &str = "https://in.pinterest.com/resource/BaseSearchResource/get/";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Пин Pinterest с описанием (description нужен для caption в inline-результате).
pub struct PinterestPin {
    pub item: BingImageResult,
    pub description: String,
}

/// Аналог bot/services/pinterest.py -> PinterestSearch.
/// Минимальный порт: bootstrap csrf-токена и поиск пинов через BaseSearchResource.
pub struct PinterestSearchService {
    client: reqwest::Client,
    csrf_token: Mutex<String>,
}

impl PinterestSearchService {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .cookie_store(true)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        PinterestSearchService {
            client,
            csrf_token: Mutex::new(String::new()),
        }
    }

    /// Единственный экземпляр на процесс (csrf-токен общий для всех запросов).
    pub fn global() -> &'static PinterestSearchService {
        static INSTANCE: OnceLock<PinterestSearchService> = OnceLock::new();
        INSTANCE.get_or_init(PinterestSearchService::new)
    }

    fn base_headers(&self) -> reqwest::header::HeaderMap {
        use reqwest::header::{HeaderMap, HeaderValue};
        let mut h = HeaderMap::new();
        h.insert("User-Agent", HeaderValue::from_static(USER_AGENT));
        h.insert(
            "Accept",
            HeaderValue::from_static("application/json, text/javascript, */*, q=0.01"),
        );
        h.insert(
            "Accept-Language",
            HeaderValue::from_static("en-US,en;q=0.9"),
        );
        h.insert(
            "X-Requested-With",
            HeaderValue::from_static("XMLHttpRequest"),
        );
        h.insert("X-Pinterest-Appstate", HeaderValue::from_static("active"));
        h.insert("X-Pinterest-Source-Url", HeaderValue::from_static("/"));
        h.insert(
            "X-Pinterest-Pws-Handler",
            HeaderValue::from_static("www/search/[scope].js"),
        );
        if let Ok(v) = HeaderValue::from_str(&format!("{}/", BASE_URL)) {
            h.insert("Referer", v);
        }
        h
    }

    fn get_csrf(&self) -> String {
        self.csrf_token.lock().unwrap().clone()
    }

    fn set_csrf(&self, token: &str) {
        *self.csrf_token.lock().unwrap() = token.to_string();
    }

    async fn init_session(&self) -> Result<(), String> {
        let resp = self
            .client
            .get(BASE_URL)
            .headers(self.base_headers())
            .send()
            .await
            .map_err(|e| e.to_string())?;

        // Ищем csrftoken среди Set-Cookie (cookie_store + headers).
        let mut csrf = resp
            .cookies()
            .find(|c| c.name() == "csrftoken")
            .map(|c| c.value().to_string());

        if csrf.as_deref().map(|s| s.is_empty()).unwrap_or(true) {
            csrf = resp
                .headers()
                .get_all(reqwest::header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .find_map(|s| {
                    s.split(';')
                        .next()
                        .and_then(|pair| pair.trim().strip_prefix("csrftoken="))
                        .map(|v| v.to_string())
                });
        }

        match csrf {
            Some(v) if !v.is_empty() => {
                self.set_csrf(&v);
                Ok(())
            }
            _ => Err("csrftoken not set".to_string()),
        }
    }

    /// Поиск пинов. Аналог PinterestSearch.search.
    pub async fn search(&self, query: &str, page_size: usize) -> Vec<PinterestPin> {
        if self.get_csrf().is_empty() {
            let mut ok = false;
            for _ in 0..3 {
                if self.init_session().await.is_ok() {
                    ok = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            if !ok {
                crate::log!("Pinterest: failed to bootstrap csrftoken");
                return Vec::new();
            }
        }

        let page_size = page_size.clamp(1, 250);
        let source_url = format!("/search/pins/?q={}&rs=typed", pct_encode(query));
        let source_url_plus = plus_encode(&source_url);

        let payload = json!({
            "options": {
                "applied_unified_filters": null,
                "appliedProductFilters": "---",
                "article": null,
                "auto_correction_disabled": false,
                "corpus": null,
                "customized_rerank_type": null,
                "domains": null,
                "filters": null,
                "journey_depth": null,
                "page_size": page_size.to_string(),
                "price_max": null,
                "price_min": null,
                "query_pin_sigs": null,
                "query": query,
                "redux_normalize_feed": true,
                "request_params": null,
                "rs": "typed",
                "scope": "pins",
                "selected_one_bar_modules": null,
                "source_id": null,
                "source_module_id": null,
                "seoDrawerEnabled": false,
                "source_url": source_url_plus,
                "top_pin_id": null,
                "top_pin_ids": null
            },
            "context": {}
        });

        // Оригинал: json.dumps(...).replace(" ", "") затем quote_plus, с ручной пост-заменой.
        let compact = payload.to_string().replace(' ', "");
        let mut encoded = plus_encode(&compact);
        encoded = encoded
            .replace("%2520", "%20")
            .replace("%252F", "%2F")
            .replace("%253F", "%3F")
            .replace("%252520", "%2520")
            .replace("%253D", "%3D")
            .replace("%2526", "%26");

        let ts = chrono::Utc::now().timestamp_millis();
        let url = format!(
            "{}?source_url={}&data={}&_={}",
            SEARCH_URL, source_url_plus, encoded, ts
        );

        let mut headers = self.base_headers();
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&self.get_csrf()) {
            headers.insert("X-CSRFToken", v);
        }
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&source_url) {
            headers.insert("X-Pinterest-Source-Url", v);
        }

        let resp = match self.client.get(&url).headers(headers).send().await {
            Ok(r) => r,
            Err(e) => {
                crate::log!("Pinterest search request error: {}", e);
                return Vec::new();
            }
        };

        if !resp.status().is_success() {
            crate::log!("Pinterest search failed: status={}", resp.status().as_u16());
            return Vec::new();
        }

        let text = match resp.text().await {
            Ok(t) => t,
            Err(e) => {
                crate::log!("Pinterest search body read error: {}", e);
                return Vec::new();
            }
        };

        let value: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => {
                crate::log!("Pinterest search returned non-JSON response");
                return Vec::new();
            }
        };

        let resource = value
            .get("resource_response")
            .or_else(|| value.get("resource"))
            .unwrap_or(&value);
        let data_response = resource
            .get("data")
            .or_else(|| value.get("data"))
            .cloned()
            .unwrap_or(serde_json::Value::Null);

        let results = extract_results(&data_response);
        let mut pins: Vec<PinterestPin> = Vec::new();
        for pin in results {
            let image_urls = extract_image_urls(pin.get("images"));
            if image_urls.is_empty() {
                continue;
            }

            let description = extract_description(pin);
            let id = pin
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let pin_url = format!("{}/pin/{}", BASE_URL, id);

            let thumb = image_urls
                .iter()
                .find(|u| u.contains("236x") || u.contains("474x"))
                .cloned()
                .unwrap_or_else(|| image_urls[0].clone());

            let item =
                BingImageResult::new(image_urls[0].clone(), thumb, pin_url.clone(), id, false);
            pins.push(PinterestPin { item, description });
        }

        crate::log!("Pinterest search: query='{}' pins={}", query, pins.len());
        pins
    }
}

fn extract_results(data: &serde_json::Value) -> Vec<&serde_json::Value> {
    if let Some(arr) = data.as_array() {
        return arr.iter().collect();
    }
    if let Some(obj) = data.as_object() {
        for key in ["results", "items", "pins"] {
            if let Some(arr) = obj.get(key).and_then(|v| v.as_array()) {
                return arr.iter().collect();
            }
        }
        if let Some(arr) = obj.get("data").and_then(|v| v.as_array()) {
            return arr.iter().collect();
        }
    }
    Vec::new()
}

fn extract_image_urls(images: Option<&serde_json::Value>) -> Vec<String> {
    let images = match images.and_then(|v| v.as_object()) {
        Some(m) => m,
        None => return Vec::new(),
    };

    let mut urls: Vec<String> = Vec::new();
    for key in [
        "orig", "736x", "564x", "474x", "236x", "170x", "136x", "600x", "400x", "300x", "237x",
    ] {
        if let Some(u) = images
            .get(key)
            .and_then(|v| v.get("url"))
            .and_then(|v| v.as_str())
        {
            urls.push(u.to_string());
        }
    }
    for (_k, v) in images.iter() {
        if let Some(u) = v.get("url").and_then(|u| u.as_str()) {
            urls.push(u.to_string());
        }
    }

    let mut deduped = Vec::new();
    for u in urls {
        if !deduped.contains(&u) {
            deduped.push(u);
        }
    }
    deduped
}

fn extract_description(pin: &serde_json::Value) -> String {
    for key in ["description", "grid_title", "title", "seo_alt_text"] {
        if let Some(s) = pin.get(key).and_then(|v| v.as_str()) {
            if !s.is_empty() {
                return s.chars().take(200).collect();
            }
        }
    }
    // story_pin_data -> pages -> blocks -> text/title
    if let Some(pages) = pin
        .get("story_pin_data")
        .and_then(|v| v.get("pages"))
        .and_then(|v| v.as_array())
    {
        for page in pages {
            if let Some(blocks) = page.get("blocks").and_then(|v| v.as_array()) {
                for block in blocks {
                    for key in ["text", "title"] {
                        if let Some(s) = block.get(key).and_then(|v| v.as_str()) {
                            if !s.is_empty() {
                                return s.chars().take(200).collect();
                            }
                        }
                    }
                }
            }
        }
    }
    String::new()
}

/// Процентное кодирование как в Python quote() (пробелы -> %20).
fn pct_encode(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

/// Кодирование как Python quote_plus() (пробелы -> +).
fn plus_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}
