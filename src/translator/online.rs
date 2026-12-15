use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;
use windows_sys::Win32::Foundation::GetLastError;
use std::time::Instant;

use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

use crate::config::{Config, OnlineProvider};

use super::cedict::{detect_direction, Candidate, TranslationDirection};
use super::freq::{freq_label, ZhFreqTable};

const MAX_CACHE_ENTRIES: usize = 256;
const MAX_ONLINE_ZH_TO_EN_RESULTS: usize = 12;
pub(crate) const MAX_ONLINE_EN_TO_ZH_RESULTS: usize = 24;
const MAX_GOOGLE_COLLECT_BEFORE_SORT: usize = 128;
const PRIMARY_EN_TO_ZH_MIN_SCORE: u8 = 70;
const VIA_BACK_MIN_ZH_FREQ: u8 = 28;
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 4 * 1024;
const CONNECT_TIMEOUT_MS: i32 = 2000;
const SEND_RECV_TIMEOUT_MS: i32 = 4000;
const OPENAI_SEND_RECV_TIMEOUT_MS: i32 = 15000;
const CN_SCORE_TIMEOUT_MS: i32 = 2500;

struct WinHttpHandle(*mut c_void);

impl WinHttpHandle {
    fn from_raw(ptr: *mut c_void) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr))
        }
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

struct OnlineCache {
    map: HashMap<String, Vec<Candidate>>,
    order: VecDeque<String>,
    capacity: usize,
}

impl OnlineCache {
    fn new(capacity: usize) -> Self {
        Self {
            map: HashMap::with_capacity(capacity),
            order: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    fn get(&mut self, key: &str) -> Option<Vec<Candidate>> {
        let value = self.map.get(key)?.clone();
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            if let Some(existing) = self.order.remove(pos) {
                self.order.push_back(existing);
            }
        }
        Some(value)
    }

    fn insert(&mut self, key: String, value: Vec<Candidate>) {
        if self.capacity == 0 {
            return;
        }
        if self.map.contains_key(&key) {
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        } else if self.map.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

static CACHE: OnceLock<Mutex<OnlineCache>> = OnceLock::new();

fn cache() -> &'static Mutex<OnlineCache> {
    CACHE.get_or_init(|| Mutex::new(OnlineCache::new(MAX_CACHE_ENTRIES)))
}

/// Clears all cached online translation responses (for example, when provider settings change).
pub fn clear_cache() {
    if let Ok(mut guard) = cache().lock() {
        guard.clear();
    }
}

/// Runtime settings controlling which online translation provider is queried.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct OnlineConfig {
    pub provider: OnlineProvider,
    pub api_key: String,
    pub base_url: String,
    pub model: String,
}

impl From<&Config> for OnlineConfig {
    fn from(cfg: &Config) -> Self {
        Self {
            provider: cfg.online_provider,
            api_key: cfg.online_api_key.trim().to_string(),
            base_url: cfg.online_api_base_url.trim().to_string(),
            model: cfg.online_api_model.trim().to_string(),
        }
    }
}

/// Result returned by `test_provider_connection`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderTestResult {
    pub provider_label: String,
    pub sample_query: String,
    pub sample_translation: String,
    pub latency_ms: u64,
}

/// Parsed HTTP or HTTPS base URL used by WinHTTP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub is_https: bool,
    pub host: String,
    pub port: u16,
    pub base_path: String,
}

impl ParsedUrl {
    pub fn is_localhost(&self) -> bool {
        let lower = self.host.to_ascii_lowercase();
        matches!(lower.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]")
    }
}

/// Parses an `http://` or `https://` URL (with optional port and base path) into a `ParsedUrl`.
/// Strips any trailing `/` from `base_path` (returning `""` when the path is empty or `/`).
pub fn parse_http_url(raw: &str) -> Result<ParsedUrl, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("API Base URL 不可為空".to_string());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("API Base URL 不可包含空白字元".to_string());
    }

    let (is_https, rest) = if let Some(after) = trimmed.strip_prefix("https://") {
        (true, after)
    } else if let Some(after) = trimmed.strip_prefix("http://") {
        (false, after)
    } else {
        return Err("API Base URL 必須以 https:// 或 http:// 開頭".to_string());
    };

    if rest.is_empty() {
        return Err("API Base URL 缺少主機名稱".to_string());
    }
    if rest.contains('?') || rest.contains('#') {
        return Err("API Base URL 不可包含 ? 或 # 參數".to_string());
    }

    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err("API Base URL 主機格式無效".to_string());
    }

    let default_port = if is_https { 443 } else { 80 };
    let (host, port) = if authority.starts_with('[') {
        let Some(end_bracket) = authority.find(']') else {
            return Err("IPv6 主機格式缺少 ]".to_string());
        };
        let host_part = &authority[1..end_bracket];
        if host_part.is_empty() {
            return Err("IPv6 主機名稱不可為空".to_string());
        }
        let after = &authority[end_bracket + 1..];
        let port = if after.is_empty() {
            default_port
        } else if let Some(port_str) = after.strip_prefix(':') {
            port_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| "API Base URL 連接埠無效".to_string())?
        } else {
            return Err("API Base URL 主機格式無效".to_string());
        };
        (host_part.to_string(), port)
    } else if let Some(colon) = authority.rfind(':') {
        let host_part = &authority[..colon];
        let port_str = &authority[colon + 1..];
        if host_part.is_empty() || host_part.contains(':') {
            return Err("API Base URL 主機格式無效".to_string());
        }
        let port = port_str
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| "API Base URL 連接埠無效".to_string())?;
        (host_part.to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };

    let base_path = raw_path.trim_end_matches('/').to_string();
    Ok(ParsedUrl {
        is_https,
        host,
        port,
        base_path,
    })
}

/// Encodes a UTF-8 string into URL percent-encoded form (RFC 3986 unreserved kept verbatim).
pub fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() * 3);
    for &b in input.as_bytes() {
        let is_unreserved =
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Translates `query` bidirectionally using the bounded cache and default `OnlineConfig`.
/// Never panics on network failures.
#[allow(dead_code)]
pub fn translate(query: &str) -> Result<Vec<Candidate>, String> {
    translate_with_simp_lookup(query, None, None)
}

/// Translates `query` bidirectionally using the default free provider, optionally using a
/// Traditional-to-Simplified lookup and `ZhFreqTable` sanity gate to align sense scores.
#[allow(dead_code)]
pub fn translate_with_simp_lookup(
    query: &str,
    trad_to_simp: Option<&(dyn Fn(&str) -> Option<String> + Sync)>,
    zh_freq: Option<&ZhFreqTable>,
) -> Result<Vec<Candidate>, String> {
    translate_with_config(query, &OnlineConfig::default(), trad_to_simp, zh_freq)
}

/// Translates `query` bidirectionally using the supplied `OnlineConfig` provider and cache.
pub fn translate_with_config(
    query: &str,
    cfg: &OnlineConfig,
    trad_to_simp: Option<&(dyn Fn(&str) -> Option<String> + Sync)>,
    zh_freq: Option<&ZhFreqTable>,
) -> Result<Vec<Candidate>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }

    let direction = detect_direction(q);
    let cache_key = build_cache_key(cfg, direction, q);

    if let Ok(mut guard) = cache().lock() {
        if let Some(cached) = guard.get(&cache_key) {
            return Ok(cached);
        }
    }

    let candidates = translate_uncached(q, direction, cfg, trad_to_simp, zh_freq)?;
    if !candidates.is_empty() {
        store_in_cache(&cache_key, &candidates);
    }
    Ok(candidates)
}

/// Tests live connectivity and response parsing for the supplied `OnlineConfig` by translating
/// `"apple"` directly (bypassing the cache). Never exposes raw API keys in errors.
pub fn test_provider_connection(cfg: &OnlineConfig) -> Result<ProviderTestResult, String> {
    let sample_query = "apple";
    let start = Instant::now();
    let candidates =
        translate_uncached(sample_query, TranslationDirection::EnToZh, cfg, None, None)?;
    let first = candidates
        .first()
        .map(|c| c.text.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "API 回傳成功但未包含有效翻譯文字".to_string())?;
    let elapsed_ms = start.elapsed().as_millis() as u64;

    Ok(ProviderTestResult {
        provider_label: provider_display_name(cfg.provider).to_string(),
        sample_query: sample_query.to_string(),
        sample_translation: first.to_string(),
        latency_ms: elapsed_ms,
    })
}

fn provider_display_name(provider: OnlineProvider) -> &'static str {
    match provider {
        OnlineProvider::BuiltinFree => "免費公共端點（實驗性）",
        OnlineProvider::Mymemory => "MyMemory 公開 API",
        OnlineProvider::Deepl => "DeepL 官方 API",
        OnlineProvider::GoogleCloud => "Google Cloud 官方 API",
        OnlineProvider::Gemini => "Google Gemini 官方 API",
        OnlineProvider::OpenaiCompat => "OpenAI 相容 / 自訂 API",
    }
}

fn build_cache_key(cfg: &OnlineConfig, direction: TranslationDirection, q: &str) -> String {
    let prefix = provider_cache_prefix(cfg);
    match direction {
        TranslationDirection::ZhToEn => format!("{prefix}:zh2en:{q}"),
        TranslationDirection::EnToZh => format!("{prefix}:en2zh:{}", q.to_ascii_lowercase()),
    }
}

fn provider_cache_prefix(cfg: &OnlineConfig) -> String {
    let tag = match cfg.provider {
        OnlineProvider::BuiltinFree => "builtin",
        OnlineProvider::Mymemory => "mymemory",
        OnlineProvider::Deepl => "deepl",
        OnlineProvider::GoogleCloud => "google_cloud",
        OnlineProvider::Gemini => "gemini",
        OnlineProvider::OpenaiCompat => "openai_compat",
    };
    let has_key = u8::from(!cfg.api_key.trim().is_empty());
    let base = cfg.base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    let model = cfg.model.trim().to_ascii_lowercase();
    format!("{tag}:{has_key}:{base}:{model}")
}

fn translate_uncached(
    q: &str,
    direction: TranslationDirection,
    cfg: &OnlineConfig,
    trad_to_simp: Option<&(dyn Fn(&str) -> Option<String> + Sync)>,
    zh_freq: Option<&ZhFreqTable>,
) -> Result<Vec<Candidate>, String> {
    match cfg.provider {
        OnlineProvider::BuiltinFree => {
            translate_builtin_free(q, direction, trad_to_simp, zh_freq)
        }
        OnlineProvider::Mymemory => translate_mymemory_only(q, direction, cfg),
        OnlineProvider::Deepl => translate_deepl(q, direction, cfg),
        OnlineProvider::GoogleCloud => translate_google_cloud(q, direction, cfg),
        OnlineProvider::Gemini => translate_gemini(q, direction, cfg),
        OnlineProvider::OpenaiCompat => translate_openai_compat(q, direction, cfg),
    }
}

fn translate_builtin_free(
    q: &str,
    direction: TranslationDirection,
    trad_to_simp: Option<&(dyn Fn(&str) -> Option<String> + Sync)>,
    zh_freq: Option<&ZhFreqTable>,
) -> Result<Vec<Candidate>, String> {
    let (sl, tl) = match direction {
        TranslationDirection::ZhToEn => ("zh-TW", "en"),
        TranslationDirection::EnToZh => ("en", "zh-TW"),
    };

    let encoded = percent_encode(q);
    let google_path = format!(
        "/translate_a/single?client=gtx&sl={sl}&tl={tl}&dt=t&dt=bd&q={encoded}"
    );

    let fetch_cn_scores = direction == TranslationDirection::EnToZh
        && q.len() <= 64
        && q.split_whitespace().count() <= 3;

    let (tw_res, cn_scores) = if fetch_cn_scores {
        let cn_path = format!(
            "/translate_a/single?client=gtx&sl=en&tl=zh-CN&dt=bd&q={encoded}"
        );
        std::thread::scope(|s| {
            let cn_handle = s.spawn(|| {
                winhttp_https_get_with_timeout(
                    "translate.googleapis.com",
                    &cn_path,
                    CONNECT_TIMEOUT_MS,
                    CN_SCORE_TIMEOUT_MS,
                )
                .ok()
                .map(|body| parse_google_sense_scores(&body))
            });
            let tw = winhttp_https_get("translate.googleapis.com", &google_path);
            let cn = cn_handle.join().ok().flatten();
            (tw, cn)
        })
    } else {
        (winhttp_https_get("translate.googleapis.com", &google_path), None)
    };

    let google_err = match tw_res {
        Ok(body) => match parse_google_response_with_scores(
            &body,
            q,
            cn_scores.as_ref(),
            trad_to_simp,
            zh_freq,
        ) {
            Ok(candidates) if !candidates.is_empty() => return Ok(candidates),
            Ok(_) => "Google Translate returned no candidates".to_string(),
            Err(e) => e,
        },
        Err(e) => e,
    };

    let langpair = percent_encode(&format!("{sl}|{tl}"));
    let mymemory_path = format!("/get?q={encoded}&langpair={langpair}");
    match winhttp_https_get("api.mymemory.translated.net", &mymemory_path) {
        Ok(body) => match parse_mymemory_response(&body, q) {
            Ok(candidates) if !candidates.is_empty() => Ok(candidates),
            Ok(_) => Err(format!(
                "Google error: {google_err}; MyMemory returned no candidates"
            )),
            Err(mm_err) => Err(format!("Google error: {google_err}; MyMemory error: {mm_err}")),
        },
        Err(mm_err) => Err(format!("Google error: {google_err}; MyMemory error: {mm_err}")),
    }
}

fn translate_mymemory_only(
    q: &str,
    direction: TranslationDirection,
    cfg: &OnlineConfig,
) -> Result<Vec<Candidate>, String> {
    let (sl, tl) = match direction {
        TranslationDirection::ZhToEn => ("zh-TW", "en"),
        TranslationDirection::EnToZh => ("en", "zh-TW"),
    };
    let encoded = percent_encode(q);
    let langpair = percent_encode(&format!("{sl}|{tl}"));
    let mut path = format!("/get?q={encoded}&langpair={langpair}");
    let email = cfg.api_key.trim();
    if !email.is_empty() {
        path.push_str("&de=");
        path.push_str(&percent_encode(email));
    }

    let url = if cfg.base_url.trim().is_empty() {
        parse_http_url("https://api.mymemory.translated.net")?
    } else {
        parse_http_url(&cfg.base_url)?
    };
    let full_path = format!("{}{}", url.base_path, path);
    let body = winhttp_request(
        "GET",
        &url,
        &full_path,
        &[],
        None,
        CONNECT_TIMEOUT_MS,
        SEND_RECV_TIMEOUT_MS,
    )?;
    let mut candidates = parse_mymemory_response(&body, q)?;
    for c in &mut candidates {
        c.pos = Some("MyMemory".to_string());
    }
    Ok(candidates)
}

fn deepl_endpoint_url(api_key: &str, base_url: &str) -> Result<ParsedUrl, String> {
    let trimmed_base = base_url.trim();
    if !trimmed_base.is_empty() {
        return parse_http_url(trimmed_base);
    }
    if api_key.trim().ends_with(":fx") {
        parse_http_url("https://api-free.deepl.com")
    } else {
        parse_http_url("https://api.deepl.com")
    }
}

fn translate_deepl(
    q: &str,
    direction: TranslationDirection,
    cfg: &OnlineConfig,
) -> Result<Vec<Candidate>, String> {
    let api_key = cfg.api_key.trim();
    if api_key.is_empty() {
        return Err("請先填入 DeepL API Key".to_string());
    }
    let url = deepl_endpoint_url(api_key, &cfg.base_url)?;
    let (source_lang, target_lang) = match direction {
        TranslationDirection::ZhToEn => ("ZH", "EN-US"),
        TranslationDirection::EnToZh => ("EN", "ZH-HANT"),
    };
    let payload = serde_json::json!({
        "text": [q],
        "source_lang": source_lang,
        "target_lang": target_lang,
    });
    let body_bytes = serde_json::to_vec(&payload)
        .map_err(|e| format!("Failed to serialize DeepL request: {e}"))?;
    let auth_header = format!("DeepL-Auth-Key {api_key}");
    let full_path = format!("{}/v2/translate", url.base_path);
    let headers = [
        ("Authorization", auth_header.as_str()),
        ("Content-Type", "application/json"),
    ];
    let resp = winhttp_request(
        "POST",
        &url,
        &full_path,
        &headers,
        Some(&body_bytes),
        CONNECT_TIMEOUT_MS,
        SEND_RECV_TIMEOUT_MS,
    )?;
    parse_deepl_response(&resp, q)
}

/// Parses DeepL `/v2/translate` JSON response.
pub fn parse_deepl_response(json_str: &str, query: &str) -> Result<Vec<Candidate>, String> {
    let root: Value =
        serde_json::from_str(json_str).map_err(|e| format!("Invalid DeepL JSON: {e}"))?;
    let Some(translations) = root.get("translations").and_then(Value::as_array) else {
        return Err("DeepL response missing translations array".to_string());
    };
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for item in translations {
        let Some(text) = item.get("text").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if text.is_empty() || !seen.insert(text.to_lowercase()) {
            continue;
        }
        results.push(Candidate {
            text: text.to_string(),
            source_text: query.to_string(),
            pos: Some("DeepL".to_string()),
            source: "online",
            note: Some("DeepL API".to_string()),
            freq_score: None,
            freq_label: None,
            freq_kind: None,
            match_tier: 0,
        });
    }
    if results.is_empty() {
        return Err("DeepL returned no usable translations".to_string());
    }
    Ok(results)
}

fn translate_google_cloud(
    q: &str,
    direction: TranslationDirection,
    cfg: &OnlineConfig,
) -> Result<Vec<Candidate>, String> {
    let api_key = cfg.api_key.trim();
    if api_key.is_empty() {
        return Err("請先填入 Google Cloud API Key".to_string());
    }
    let url = if cfg.base_url.trim().is_empty() {
        parse_http_url("https://translation.googleapis.com")?
    } else {
        parse_http_url(&cfg.base_url)?
    };
    let (source, target) = match direction {
        TranslationDirection::ZhToEn => ("zh-TW", "en"),
        TranslationDirection::EnToZh => ("en", "zh-TW"),
    };
    let payload = serde_json::json!({
        "q": q,
        "source": source,
        "target": target,
        "format": "text",
    });
    let body_bytes = serde_json::to_vec(&payload)
        .map_err(|e| format!("Failed to serialize Google Cloud request: {e}"))?;
    let full_path = format!("{}/language/translate/v2?key={}", url.base_path, percent_encode(api_key));
    let headers = [("Content-Type", "application/json")];
    let resp = winhttp_request(
        "POST",
        &url,
        &full_path,
        &headers,
        Some(&body_bytes),
        CONNECT_TIMEOUT_MS,
        SEND_RECV_TIMEOUT_MS,
    )?;
    parse_google_cloud_response(&resp, q)
}

/// Parses Google Cloud Translation v2 JSON response.
pub fn parse_google_cloud_response(json_str: &str, query: &str) -> Result<Vec<Candidate>, String> {
    let root: Value =
        serde_json::from_str(json_str).map_err(|e| format!("Invalid Google Cloud JSON: {e}"))?;
    let Some(translations) = root
        .get("data")
        .and_then(|d| d.get("translations"))
        .and_then(Value::as_array)
    else {
        return Err("Google Cloud response missing data.translations".to_string());
    };
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for item in translations {
        let Some(text) = item
            .get("translatedText")
            .and_then(Value::as_str)
            .map(str::trim)
        else {
            continue;
        };
        if text.is_empty() || !seen.insert(text.to_lowercase()) {
            continue;
        }
        results.push(Candidate {
            text: text.to_string(),
            source_text: query.to_string(),
            pos: Some("Google API".to_string()),
            source: "online",
            note: Some("Google Cloud v2".to_string()),
            freq_score: None,
            freq_label: None,
            freq_kind: None,
            match_tier: 0,
        });
    }
    if results.is_empty() {
        return Err("Google Cloud returned no usable translations".to_string());
    }
    Ok(results)
}

fn translation_system_prompt(direction: TranslationDirection) -> &'static str {
    match direction {
        TranslationDirection::EnToZh => {
            "You are a precise English-to-Traditional-Chinese (Taiwan usage) translator. \
             Output ONLY a JSON array of 1 to 4 concise translations (most common meaning first). \
             No explanations, no markdown, no extra text."
        }
        TranslationDirection::ZhToEn => {
            "You are a precise Traditional-Chinese-to-English translator. \
             Output ONLY a JSON array of 1 to 4 natural English translations (most idiomatic first). \
             No explanations, no markdown, no extra text."
        }
    }
}

fn translate_gemini(
    q: &str,
    direction: TranslationDirection,
    cfg: &OnlineConfig,
) -> Result<Vec<Candidate>, String> {
    let api_key = cfg.api_key.trim();
    if api_key.is_empty() {
        return Err("請先填入 Gemini API Key".to_string());
    }
    let raw_base = if cfg.base_url.trim().is_empty() {
        "https://generativelanguage.googleapis.com/v1beta".to_string()
    } else {
        let trimmed = cfg.base_url.trim().trim_end_matches('/');
        trimmed.strip_suffix("/openai").unwrap_or(trimmed).to_string()
    };
    let url = parse_http_url(&raw_base)?;
    let model = if cfg.model.trim().is_empty() {
        "gemini-3.8-flash"
    } else {
        cfg.model.trim()
    };

    let mut generation_config = serde_json::json!({
        "temperature": 0.2,
        "maxOutputTokens": 2048,
        "responseMimeType": "application/json"
    });
    if model == "gemini-3.8-flash"
        || model.starts_with("gemini-3.8-")
        || model.starts_with("gemini-4-")
    {
        if let Some(obj) = generation_config.as_object_mut() {
            obj.insert(
                "thinkingConfig".to_string(),
                serde_json::json!({ "thinkingLevel": "LOW" }),
            );
        }
    }

    let payload = serde_json::json!({
        "system_instruction": {
            "parts": [{ "text": translation_system_prompt(direction) }]
        },
        "contents": [
            { "role": "user", "parts": [{ "text": q }] }
        ],
        "generationConfig": generation_config
    });
    let body_bytes = serde_json::to_vec(&payload)
        .map_err(|e| format!("Failed to serialize Gemini request: {e}"))?;

    let full_path = format!(
        "{}/models/{}:generateContent",
        url.base_path,
        percent_encode(model)
    );
    let headers = [
        ("Content-Type", "application/json"),
        ("x-goog-api-key", api_key),
    ];
    let resp = winhttp_request(
        "POST",
        &url,
        &full_path,
        &headers,
        Some(&body_bytes),
        CONNECT_TIMEOUT_MS,
        OPENAI_SEND_RECV_TIMEOUT_MS,
    )?;
    parse_gemini_response(&resp, q, model)
}

fn translate_openai_compat(
    q: &str,
    direction: TranslationDirection,
    cfg: &OnlineConfig,
) -> Result<Vec<Candidate>, String> {
    let base_raw = if cfg.base_url.trim().is_empty() {
        "https://api.openai.com/v1"
    } else {
        cfg.base_url.trim()
    };
    let url = parse_http_url(base_raw)?;
    let api_key = cfg.api_key.trim();
    if api_key.is_empty() && !url.is_localhost() {
        return Err("請先填入 API Key（本機 Ollama 可留空）".to_string());
    }

    let model = if cfg.model.trim().is_empty() {
        "gpt-4o-mini"
    } else {
        cfg.model.trim()
    };

    let system_prompt = translation_system_prompt(direction);

    let payload = serde_json::json!({
        "model": model,
        "temperature": 0.2,
        "max_tokens": 1024,
        "messages": [
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": q }
        ]
    });
    let body_bytes = serde_json::to_vec(&payload)
        .map_err(|e| format!("Failed to serialize OpenAI request: {e}"))?;

    let full_path = format!("{}/chat/completions", url.base_path);
    let auth_header = if api_key.is_empty() {
        None
    } else {
        Some(format!("Bearer {api_key}"))
    };
    let mut header_vec: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
    if let Some(ref auth) = auth_header {
        header_vec.push(("Authorization", auth.as_str()));
    }

    let resp = winhttp_request(
        "POST",
        &url,
        &full_path,
        &header_vec,
        Some(&body_bytes),
        CONNECT_TIMEOUT_MS,
        OPENAI_SEND_RECV_TIMEOUT_MS,
    )?;
    parse_openai_compat_response(&resp, q, model)
}

fn strip_markdown_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(after_open) = trimmed.strip_prefix("```") {
        let content = match after_open.find('\n') {
            Some(idx) => &after_open[idx + 1..],
            None => after_open,
        };
        return content.trim().strip_suffix("```").unwrap_or(content).trim();
    }
    trimmed
}

fn strip_list_prefix(line: &str) -> &str {
    let s = line.trim();
    if let Some(rest) = s
        .strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("• "))
    {
        return rest.trim();
    }
    let digit_end = s
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(0);
    if digit_end > 0 {
        let after_digits = &s[digit_end..];
        if let Some(rest) = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))
            .or_else(|| after_digits.strip_prefix("、"))
        {
            return rest.trim();
        }
    }
    s
}

fn parse_llm_translation_content(
    content: &str,
    query: &str,
    pos_label: &'static str,
    note_label: String,
) -> Result<Vec<Candidate>, String> {
    let cleaned = strip_markdown_fences(content);
    let mut raw_items: Vec<String> = Vec::new();

    if let Ok(arr) = serde_json::from_str::<Vec<String>>(cleaned) {
        raw_items = arr;
    } else if let Ok(val) = serde_json::from_str::<Value>(cleaned) {
        if let Some(arr) = val
            .get("translations")
            .and_then(Value::as_array)
            .or_else(|| val.as_array())
        {
            for item in arr {
                if let Some(s) = item.as_str() {
                    raw_items.push(s.to_string());
                }
            }
        }
    }

    if raw_items.is_empty() {
        for line in cleaned.lines() {
            let item = strip_list_prefix(line)
                .trim_matches(|c| c == '"' || c == '\'')
                .trim();
            if !item.is_empty() {
                raw_items.push(item.to_string());
            }
        }
    }

    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for item in raw_items {
        let text = item.trim();
        if text.is_empty() || !seen.insert(text.to_lowercase()) {
            continue;
        }
        results.push(Candidate {
            text: text.to_string(),
            source_text: query.to_string(),
            pos: Some(pos_label.to_string()),
            source: "online",
            note: Some(note_label.clone()),
            freq_score: None,
            freq_label: None,
            freq_kind: None,
            match_tier: 0,
        });
        if results.len() >= 6 {
            break;
        }
    }

    if results.is_empty() {
        return Err(format!("{pos_label} 未回傳可用結果"));
    }
    Ok(results)
}

/// Parses an official Google Gemini `:generateContent` JSON response, skipping `thought: true` parts.
pub fn parse_gemini_response(
    json_str: &str,
    query: &str,
    model_note: &str,
) -> Result<Vec<Candidate>, String> {
    let root: Value =
        serde_json::from_str(json_str).map_err(|e| format!("Invalid Gemini JSON: {e}"))?;
    let parts = root
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
        .ok_or_else(|| "Gemini response missing candidates[0].content.parts".to_string())?;

    let mut combined = String::new();
    for part in parts {
        if part.get("thought").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(t) = part.get("text").and_then(Value::as_str) {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(t);
        }
    }
    if combined.trim().is_empty() {
        return Err("Gemini 回傳內容為空".to_string());
    }

    let note_label = if model_note.trim().is_empty() {
        "Gemini".to_string()
    } else {
        model_note.trim().to_string()
    };
    parse_llm_translation_content(&combined, query, "Gemini", note_label)
}

/// Parses an OpenAI-compatible `/chat/completions` JSON response into `Candidate` items.
pub fn parse_openai_compat_response(
    json_str: &str,
    query: &str,
    model_note: &str,
) -> Result<Vec<Candidate>, String> {
    let root: Value =
        serde_json::from_str(json_str).map_err(|e| format!("Invalid OpenAI JSON: {e}"))?;
    let content = root
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "OpenAI response missing choices[0].message.content".to_string())?;

    let note_label = if model_note.trim().is_empty() {
        "OpenAI 相容 API".to_string()
    } else {
        model_note.trim().to_string()
    };
    parse_llm_translation_content(content, query, "AI 翻譯", note_label)
}

fn store_in_cache(cache_key: &str, candidates: &[Candidate]) {
    if let Ok(mut guard) = cache().lock() {
        guard.insert(cache_key.to_string(), candidates.to_vec());
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_win_err(context: &str) -> String {
    let code = unsafe { GetLastError() };
    format!("{context} (Win32 error {code})")
}

fn winhttp_https_get(host: &str, path_and_query: &str) -> Result<String, String> {
    winhttp_https_get_with_timeout(host, path_and_query, CONNECT_TIMEOUT_MS, SEND_RECV_TIMEOUT_MS)
}

fn winhttp_https_get_with_timeout(
    host: &str,
    path_and_query: &str,
    connect_timeout_ms: i32,
    send_recv_timeout_ms: i32,
) -> Result<String, String> {
    let url = ParsedUrl {
        is_https: true,
        host: host.to_string(),
        port: 443,
        base_path: String::new(),
    };
    winhttp_request(
        "GET",
        &url,
        path_and_query,
        &[],
        None,
        connect_timeout_ms,
        send_recv_timeout_ms,
    )
}

fn read_response_body(
    request: &WinHttpHandle,
    host: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::with_capacity(4096.min(max_bytes));
    loop {
        let mut available: u32 = 0;
        let avail_ok = unsafe { WinHttpQueryDataAvailable(request.as_ptr(), &mut available) };
        if avail_ok == 0 {
            return Err(last_win_err("WinHttpQueryDataAvailable failed"));
        }
        if available == 0 {
            break;
        }
        if body.len().saturating_add(available as usize) > max_bytes {
            return Err(format!("Response from {host} exceeded {max_bytes} bytes"));
        }

        let mut remaining = available;
        while remaining > 0 {
            let chunk_len = remaining.min(16 * 1024);
            let old_len = body.len();
            body.resize(old_len + chunk_len as usize, 0);

            let mut read: u32 = 0;
            let read_ok = unsafe {
                WinHttpReadData(
                    request.as_ptr(),
                    body[old_len..].as_mut_ptr().cast::<c_void>(),
                    chunk_len,
                    &mut read,
                )
            };
            if read_ok == 0 {
                return Err(last_win_err("WinHttpReadData failed"));
            }
            body.truncate(old_len + read as usize);
            if read == 0 {
                break;
            }
            remaining = remaining.saturating_sub(read);
        }
    }
    Ok(body)
}

fn format_http_error(host: &str, status_code: u32, raw_body: &[u8]) -> String {
    if !raw_body.is_empty() {
        if let Ok(val) = serde_json::from_slice::<Value>(raw_body) {
            let msg = val
                .get("error")
                .and_then(|e| e.get("message").or(Some(e)))
                .and_then(Value::as_str)
                .or_else(|| val.get("message").and_then(Value::as_str))
                .or_else(|| val.get("error_description").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(m) = msg {
                let snippet: String = m.chars().take(160).collect();
                return format!("HTTP status {status_code} from {host}: {snippet}");
            }
        }
    }
    format!("HTTP status {status_code} from {host}")
}

fn winhttp_request(
    method: &str,
    url: &ParsedUrl,
    path_and_query: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    connect_timeout_ms: i32,
    send_recv_timeout_ms: i32,
) -> Result<String, String> {
    let agent = to_wide_null("QuickZhEn/0.1");
    let host_w = to_wide_null(&url.host);
    let verb_w = to_wide_null(method);
    let path_str = if path_and_query.is_empty() {
        "/"
    } else {
        path_and_query
    };
    let path_w = to_wide_null(path_str);

    let access_type = if url.is_localhost() {
        WINHTTP_ACCESS_TYPE_NO_PROXY
    } else {
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
    };

    let session = WinHttpHandle::from_raw(unsafe {
        WinHttpOpen(agent.as_ptr(), access_type, null(), null(), 0)
    })
    .ok_or_else(|| last_win_err("WinHttpOpen failed"))?;

    let timeouts_ok = unsafe {
        WinHttpSetTimeouts(
            session.as_ptr(),
            connect_timeout_ms,
            connect_timeout_ms,
            send_recv_timeout_ms,
            send_recv_timeout_ms,
        )
    };
    if timeouts_ok == 0 {
        return Err(last_win_err("WinHttpSetTimeouts failed"));
    }

    let connect = WinHttpHandle::from_raw(unsafe {
        WinHttpConnect(session.as_ptr(), host_w.as_ptr(), url.port, 0)
    })
    .ok_or_else(|| last_win_err("WinHttpConnect failed"))?;

    let flags = if url.is_https { WINHTTP_FLAG_SECURE } else { 0 };
    let request = WinHttpHandle::from_raw(unsafe {
        WinHttpOpenRequest(
            connect.as_ptr(),
            verb_w.as_ptr(),
            path_w.as_ptr(),
            null(),
            null(),
            null(),
            flags,
        )
    })
    .ok_or_else(|| last_win_err("WinHttpOpenRequest failed"))?;

    let (headers_w, headers_len) = if headers.is_empty() {
        (Vec::new(), 0u32)
    } else {
        let mut joined = String::new();
        for (i, (k, v)) in headers.iter().enumerate() {
            if i > 0 {
                joined.push_str("\r\n");
            }
            joined.push_str(k);
            joined.push_str(": ");
            joined.push_str(v);
        }
        let w = to_wide_null(&joined);
        let len = w.len().saturating_sub(1) as u32;
        (w, len)
    };
    let headers_ptr = if headers_len == 0 {
        null()
    } else {
        headers_w.as_ptr()
    };

    let (body_ptr, body_len) = match body {
        Some(bytes) if !bytes.is_empty() => (bytes.as_ptr().cast::<c_void>(), bytes.len() as u32),
        _ => (null(), 0u32),
    };

    let sent = unsafe {
        WinHttpSendRequest(
            request.as_ptr(),
            headers_ptr,
            headers_len,
            body_ptr,
            body_len,
            body_len,
            0,
        )
    };
    if sent == 0 {
        return Err(last_win_err("WinHttpSendRequest failed"));
    }

    let received = unsafe { WinHttpReceiveResponse(request.as_ptr(), null_mut()) };
    if received == 0 {
        return Err(last_win_err("WinHttpReceiveResponse failed"));
    }

    let mut status_code: u32 = 0;
    let mut status_size: u32 = std::mem::size_of::<u32>() as u32;
    let header_ok = unsafe {
        WinHttpQueryHeaders(
            request.as_ptr(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status_code as *mut u32).cast::<c_void>(),
            &mut status_size,
            null_mut(),
        )
    };
    if header_ok == 0 {
        return Err(last_win_err("WinHttpQueryHeaders failed"));
    }
    if status_code != 200 {
        let err_body = read_response_body(&request, &url.host, MAX_ERROR_BODY_BYTES)
            .unwrap_or_default();
        return Err(format_http_error(&url.host, status_code, &err_body));
    }

    let resp_bytes = read_response_body(&request, &url.host, MAX_RESPONSE_BYTES)?;
    String::from_utf8(resp_bytes)
        .map_err(|e| format!("Invalid UTF-8 from {}: {e}", url.host))
}

/// Maps Google Translate `dt=bd` sense weight (`parts[3]`, typically `1e-7..=1.0`)
/// onto the `1..=80` scale aligned with `freq_label`:
/// - `>= 0.0316` -> `50..=80` ("極常用")
/// - `0.00316..0.0316` -> `40..=49` ("常用")
/// - `0.000316..0.00316` -> `30..=39` ("一般")
/// - `< 0.000316` -> `1..=29` ("罕見")
pub fn map_google_sense_score(raw: f64) -> Option<u8> {
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let mapped = (65.0 + 10.0 * raw.log10()).round().clamp(1.0, 80.0);
    Some(mapped as u8)
}

#[derive(Clone, Debug)]
enum BackMatch {
    Unique(String, Option<f64>),
    Ambiguous,
}

/// Result of looking up a Google `zh-CN` sense weight for a `zh-TW` candidate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SenseMatch {
    pub score: f64,
    pub via_back: bool,
}

/// Lookup table built from Google `tl=zh-CN` `dt=bd` `parts[3]` scores so `tl=zh-TW`
/// Traditional Chinese entries (which omit `parts[3]`) can inherit accurate sense weights
/// while preventing reverse-translation key collisions from leaking high scores to rare words.
#[derive(Default, Debug)]
pub struct SenseScoreLookup {
    by_pos_word: HashMap<(String, String), f64>,
    by_pos_back_len: HashMap<(String, String, usize), BackMatch>,
    by_pos_back: HashMap<(String, String), BackMatch>,
    by_back: HashMap<String, BackMatch>,
}

impl SenseScoreLookup {
    fn insert_max<K: Eq + std::hash::Hash>(map: &mut HashMap<K, f64>, key: K, score: f64) {
        map.entry(key)
            .and_modify(|existing| {
                if score > *existing {
                    *existing = score;
                }
            })
            .or_insert(score);
    }

    fn insert_back<K: Eq + std::hash::Hash>(
        map: &mut HashMap<K, BackMatch>,
        key: K,
        word: &str,
        score: Option<f64>,
    ) {
        match map.get_mut(&key) {
            None => {
                map.insert(key, BackMatch::Unique(word.to_string(), score));
            }
            Some(BackMatch::Unique(existing_word, existing_score)) => {
                if existing_word == word {
                    if let Some(s) = score {
                        if existing_score.is_none_or(|prev| s > prev) {
                            *existing_score = Some(s);
                        }
                    }
                } else {
                    *map.get_mut(&key).unwrap() = BackMatch::Ambiguous;
                }
            }
            Some(BackMatch::Ambiguous) => {}
        }
    }

    pub fn find(
        &self,
        pos_key: &str,
        trad_word: &str,
        simp_word: Option<&str>,
        back_key: Option<&str>,
    ) -> Option<SenseMatch> {
        if let Some(&score) = self
            .by_pos_word
            .get(&(pos_key.to_string(), trad_word.to_string()))
        {
            return Some(SenseMatch {
                score,
                via_back: false,
            });
        }
        if let Some(simp) = simp_word.filter(|&s| s != trad_word) {
            if let Some(&score) = self
                .by_pos_word
                .get(&(pos_key.to_string(), simp.to_string()))
            {
                return Some(SenseMatch {
                    score,
                    via_back: false,
                });
            }
        }
        if let Some(bk) = back_key.filter(|k| !k.is_empty()) {
            let char_len = trad_word.chars().count();
            if let Some(m) =
                self.by_pos_back_len
                    .get(&(pos_key.to_string(), bk.to_string(), char_len))
            {
                return match m {
                    BackMatch::Unique(_, Some(score)) => Some(SenseMatch {
                        score: *score,
                        via_back: true,
                    }),
                    _ => None,
                };
            }
            if let Some(m) = self.by_pos_back.get(&(pos_key.to_string(), bk.to_string())) {
                return match m {
                    BackMatch::Unique(_, Some(score)) => Some(SenseMatch {
                        score: *score,
                        via_back: true,
                    }),
                    _ => None,
                };
            }
            if let Some(m) = self.by_back.get(bk) {
                return match m {
                    BackMatch::Unique(_, Some(score)) => Some(SenseMatch {
                        score: *score,
                        via_back: true,
                    }),
                    _ => None,
                };
            }
        }
        None
    }
}

/// Extracts `parts[3]` sense scores from a Google `translate_a/single` (`tl=zh-CN&dt=bd`) JSON response.
pub fn parse_google_sense_scores(json_str: &str) -> SenseScoreLookup {
    let mut lookup = SenseScoreLookup::default();
    let Ok(root) = serde_json::from_str::<Value>(json_str) else {
        return lookup;
    };
    let Some(groups) = root
        .as_array()
        .and_then(|arr| arr.get(1))
        .and_then(Value::as_array)
    else {
        return lookup;
    };

    for group in groups {
        let Some(group_arr) = group.as_array() else {
            continue;
        };
        let pos_key = group_arr
            .first()
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let Some(entries) = group_arr.get(2).and_then(Value::as_array) else {
            continue;
        };
        for entry in entries {
            let Some(parts) = entry.as_array() else {
                continue;
            };
            let Some(word) = parts.first().and_then(Value::as_str).map(str::trim) else {
                continue;
            };
            if word.is_empty() {
                continue;
            }
            let score = parts
                .get(3)
                .and_then(Value::as_f64)
                .filter(|s| s.is_finite() && *s > 0.0);

            if let Some(s) = score {
                SenseScoreLookup::insert_max(
                    &mut lookup.by_pos_word,
                    (pos_key.clone(), word.to_string()),
                    s,
                );
            }
            if let Some(bk) = normalized_back_key(parts.get(1)) {
                let char_len = word.chars().count();
                SenseScoreLookup::insert_back(
                    &mut lookup.by_pos_back_len,
                    (pos_key.clone(), bk.clone(), char_len),
                    word,
                    score,
                );
                SenseScoreLookup::insert_back(
                    &mut lookup.by_pos_back,
                    (pos_key.clone(), bk.clone()),
                    word,
                    score,
                );
                SenseScoreLookup::insert_back(&mut lookup.by_back, bk, word, score);
            }
        }
    }

    lookup
}

/// Parses Google Translate `translate_a/single` (`dt=t&dt=bd`) JSON response.
#[allow(dead_code)]
pub fn parse_google_response(json_str: &str, query: &str) -> Result<Vec<Candidate>, String> {
    parse_google_response_with_scores(json_str, query, None, None, None)
}

/// Parses Google Translate `translate_a/single` (`dt=t&dt=bd`) JSON response, merging `dt=t`
/// primary translation with `dt=bd` metadata/scores and optionally backfilling `parts[3]`
/// sense scores from a companion `tl=zh-CN` response.
pub fn parse_google_response_with_scores(
    json_str: &str,
    query: &str,
    cn_scores: Option<&SenseScoreLookup>,
    trad_to_simp: Option<&(dyn Fn(&str) -> Option<String> + Sync)>,
    zh_freq: Option<&ZhFreqTable>,
) -> Result<Vec<Candidate>, String> {
    let root: Value =
        serde_json::from_str(json_str).map_err(|e| format!("Invalid Google JSON: {e}"))?;
    let arr = root
        .as_array()
        .ok_or_else(|| "Google JSON root is not an array".to_string())?;

    let direction = detect_direction(query);
    let collect_limit = match direction {
        TranslationDirection::ZhToEn => MAX_ONLINE_ZH_TO_EN_RESULTS,
        TranslationDirection::EnToZh => MAX_GOOGLE_COLLECT_BEFORE_SORT,
    };

    let mut results = Vec::new();
    let mut seen_index: HashMap<String, usize> = HashMap::new();
    let mut has_primary = false;

    // json[0]: primary translation segments (dt=t)
    if let Some(segments) = arr.first().and_then(Value::as_array) {
        let mut joined = String::new();
        for seg in segments {
            if let Some(text) = seg.as_array().and_then(|s| s.first()).and_then(Value::as_str) {
                joined.push_str(text);
            }
        }
        let primary = joined.trim();
        if !primary.is_empty() {
            let key = primary.to_lowercase();
            seen_index.insert(key, results.len());
            results.push(Candidate {
                text: primary.to_string(),
                source_text: query.to_string(),
                pos: Some("線上翻譯".to_string()),
                source: "online",
                note: None,
                freq_score: None,
                freq_label: None,
                freq_kind: None,
                match_tier: 0,
            });
            has_primary = true;
        }
    }

    // json[1]: dictionary POS synonym groups (dt=bd)
    if let Some(groups) = arr.get(1).and_then(Value::as_array) {
        for group in groups {
            let Some(group_arr) = group.as_array() else {
                continue;
            };
            let pos_raw = group_arr.first().and_then(Value::as_str).unwrap_or("");
            let pos_key = pos_raw.trim().to_ascii_lowercase();
            let pos_label = localize_pos(pos_raw);

            let detail_map = extract_bd_details(group_arr.get(2));

            let word_list: Vec<&str> = if let Some(words) = group_arr.get(1).and_then(Value::as_array) {
                words
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect()
            } else if let Some(entries) = group_arr.get(2).and_then(Value::as_array) {
                entries
                    .iter()
                    .filter_map(|e| e.as_array().and_then(|p| p.first()).and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect()
            } else {
                continue;
            };

            for word in word_list {
                let detail = detail_map.get(word);
                let note = detail.and_then(|d| d.note.clone());
                let mapped_score = if direction == TranslationDirection::EnToZh {
                    let raw = detail.and_then(|d| d.sense_score).or_else(|| {
                        let lookup = cn_scores?;
                        let simp = trad_to_simp.and_then(|f| f(word));
                        let hit = lookup.find(
                            &pos_key,
                            word,
                            simp.as_deref(),
                            detail.and_then(|d| d.back_key.as_deref()),
                        )?;
                        if hit.via_back {
                            if let Some(zf) = zh_freq {
                                if zf.phrase_zipf_x10(word) < VIA_BACK_MIN_ZH_FREQ {
                                    return None;
                                }
                            }
                        }
                        Some(hit.score)
                    });
                    raw.and_then(map_google_sense_score)
                } else {
                    None
                };

                let key = word.to_lowercase();
                if let Some(&existing_idx) = seen_index.get(&key) {
                    // Merge metadata/scores into the existing entry (e.g. dt=t primary or earlier POS).
                    let existing = &mut results[existing_idx];
                    let score_improved = mapped_score
                        .is_some_and(|s| s > existing.freq_score.unwrap_or(0));
                    if (existing.note.is_none() || score_improved) && note.is_some() {
                        existing.note = note;
                    }
                    if let Some(score) = mapped_score {
                        if score > existing.freq_score.unwrap_or(0) {
                            existing.freq_score = Some(score);
                            existing.freq_label = freq_label(score);
                            existing.freq_kind = Some("zh_sense");
                            if existing.pos.as_deref() != Some("線上翻譯") {
                                existing.pos = Some(pos_label.clone());
                            }
                        }
                    }
                    continue;
                }

                if results.len() >= collect_limit {
                    continue;
                }

                seen_index.insert(key, results.len());
                results.push(Candidate {
                    text: word.to_string(),
                    source_text: query.to_string(),
                    pos: Some(pos_label.clone()),
                    source: "online",
                    note,
                    freq_score: mapped_score,
                    freq_label: mapped_score.and_then(freq_label),
                    freq_kind: mapped_score.map(|_| "zh_sense"),
                    match_tier: 0,
                });
            }
        }
    }

    // Guarantee Taiwan-preferred dt=t primary translation stays prominent for En->Zh short queries
    // (e.g. `computer -> 電腦` vs CN-biased `計算機`, or `present -> 展示` omitted from `dt=bd`).
    if direction == TranslationDirection::EnToZh && has_primary {
        let is_short_primary =
            query.split_whitespace().count() < 3 && results[0].text.chars().count() < 6;
        if is_short_primary || results[0].freq_score.is_some() {
            let boosted = results[0]
                .freq_score
                .unwrap_or(0)
                .max(PRIMARY_EN_TO_ZH_MIN_SCORE);
            results[0].freq_score = Some(boosted);
            results[0].freq_label = freq_label(boosted);
            results[0].freq_kind = Some("zh_sense");
        }
    }

    Ok(results)
}

struct BdDetail {
    note: Option<String>,
    back_key: Option<String>,
    sense_score: Option<f64>,
}

fn normalized_back_key(back_val: Option<&Value>) -> Option<String> {
    let back_arr = back_val.and_then(Value::as_array)?;
    let mut terms: Vec<String> = back_arr
        .iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if terms.is_empty() {
        return None;
    }
    terms.sort();
    terms.dedup();
    Some(terms.join("\x1f"))
}

fn extract_bd_details(detailed: Option<&Value>) -> HashMap<String, BdDetail> {
    let mut map = HashMap::new();
    let Some(entries) = detailed.and_then(Value::as_array) else {
        return map;
    };
    for entry in entries {
        let Some(parts) = entry.as_array() else {
            continue;
        };
        let Some(word) = parts.first().and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if word.is_empty() {
            continue;
        }
        let note = parts.get(1).and_then(Value::as_array).and_then(|back_arr| {
            let syns: Vec<&str> = back_arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(3)
                .collect();
            if syns.is_empty() {
                None
            } else {
                Some(syns.join("、"))
            }
        });
        let back_key = normalized_back_key(parts.get(1));
        let sense_score = parts
            .get(3)
            .and_then(Value::as_f64)
            .filter(|s| s.is_finite() && *s > 0.0);

        map.entry(word.to_string())
            .and_modify(|existing: &mut BdDetail| {
                let better = sense_score.is_some_and(|s| s > existing.sense_score.unwrap_or(0.0));
                if better {
                    existing.sense_score = sense_score;
                    if note.is_some() {
                        existing.note = note.clone();
                    }
                    if back_key.is_some() {
                        existing.back_key = back_key.clone();
                    }
                } else {
                    if existing.note.is_none() && note.is_some() {
                        existing.note = note.clone();
                    }
                    if existing.back_key.is_none() && back_key.is_some() {
                        existing.back_key = back_key.clone();
                    }
                }
            })
            .or_insert(BdDetail {
                note,
                back_key,
                sense_score,
            });
    }
    map
}

fn localize_pos(pos: &str) -> String {
    match pos.trim().to_ascii_lowercase().as_str() {
        "noun" => "名詞".to_string(),
        "verb" => "動詞".to_string(),
        "adjective" => "形容詞".to_string(),
        "adverb" => "副詞".to_string(),
        "pronoun" => "代名詞".to_string(),
        "preposition" => "介詞".to_string(),
        "conjunction" => "連接詞".to_string(),
        "interjection" => "感嘆詞".to_string(),
        "auxiliary verb" => "助動詞".to_string(),
        "abbreviation" => "縮寫".to_string(),
        "article" => "冠詞".to_string(),
        "numeral" => "數詞".to_string(),
        "particle" => "助詞".to_string(),
        "phrase" => "片語".to_string(),
        "" => "線上翻譯".to_string(),
        other => other.to_string(),
    }
}

/// Parses MyMemory `/get` JSON response.
pub fn parse_mymemory_response(json_str: &str, query: &str) -> Result<Vec<Candidate>, String> {
    let root: Value =
        serde_json::from_str(json_str).map_err(|e| format!("Invalid MyMemory JSON: {e}"))?;

    if let Some(status) = root.get("responseStatus").and_then(Value::as_u64) {
        if status != 200 {
            let details = root
                .get("responseDetails")
                .and_then(Value::as_str)
                .unwrap_or("non-200 responseStatus");
            return Err(format!("MyMemory status {status}: {details}"));
        }
    }

    let mut results = Vec::new();
    let mut seen_text = HashSet::new();

    if let Some(primary) = root
        .get("responseData")
        .and_then(|d| d.get("translatedText"))
        .and_then(Value::as_str)
        .map(str::trim)
    {
        if !primary.is_empty()
            && !primary.starts_with("MYMEMORY WARNING")
            && seen_text.insert(primary.to_lowercase())
        {
            results.push(Candidate {
                text: primary.to_string(),
                source_text: query.to_string(),
                pos: Some("線上翻譯".to_string()),
                source: "online",
                note: Some("MyMemory".to_string()),
                freq_score: None,
                freq_label: None,
                freq_kind: None,
                match_tier: 0,
            });
        }
    }

    if let Some(matches) = root.get("matches").and_then(Value::as_array) {
        for m in matches {
            if results.len() >= 8 {
                break;
            }
            let Some(trans) = m.get("translation").and_then(Value::as_str).map(str::trim) else {
                continue;
            };
            if trans.is_empty() || trans.starts_with("MYMEMORY WARNING") {
                continue;
            }
            if !seen_text.insert(trans.to_lowercase()) {
                continue;
            }
            results.push(Candidate {
                text: trans.to_string(),
                source_text: query.to_string(),
                pos: Some("線上翻譯".to_string()),
                source: "online",
                note: Some("MyMemory".to_string()),
                freq_score: None,
                freq_label: None,
                freq_kind: None,
                match_tier: 0,
            });
        }
    }

    if results.is_empty() {
        return Err("MyMemory returned no usable translations".to_string());
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_encodes_utf8_and_reserved_characters() {
        assert_eq!(percent_encode("abc-123_~."), "abc-123_~.");
        assert_eq!(percent_encode("hello world"), "hello%20world");
        assert_eq!(percent_encode("電腦"), "%E9%9B%BB%E8%85%A6");
        assert_eq!(percent_encode("zh-TW|en"), "zh-TW%7Cen");
    }

    #[test]
    fn parses_google_dt_t_and_dt_bd_with_dedup_and_localized_pos() {
        let json = r#"[
            [
                ["computer ", "電腦", null, null, 10],
                ["science", "科學", null, null, 10]
            ],
            [
                [
                    "noun",
                    ["computer", "PC", "electronic brain"],
                    [
                        ["computer", ["電腦", "計算機"], null, 0.9],
                        ["PC", ["個人電腦"], null, 0.2]
                    ],
                    "電腦",
                    1
                ],
                [
                    "verb",
                    ["compute", "PC"],
                    null,
                    "計算",
                    2
                ]
            ],
            "zh-TW"
        ]"#;

        let res = parse_google_response(json, "電腦科學").unwrap();
        assert_eq!(res[0].text, "computer science");
        assert_eq!(res[0].source_text, "電腦科學");
        assert_eq!(res[0].pos.as_deref(), Some("線上翻譯"));
        assert_eq!(res[0].source, "online");

        assert_eq!(res[1].text, "computer");
        assert_eq!(res[1].pos.as_deref(), Some("名詞"));
        assert_eq!(res[1].note.as_deref(), Some("電腦、計算機"));

        assert_eq!(res[2].text, "PC");
        assert_eq!(res[2].pos.as_deref(), Some("名詞"));
        assert_eq!(res[2].note.as_deref(), Some("個人電腦"));

        assert_eq!(res[3].text, "electronic brain");
        assert_eq!(res[3].pos.as_deref(), Some("名詞"));
        assert_eq!(res[3].note, None);

        // "PC" from verb group is deduplicated case-insensitively
        assert_eq!(res[4].text, "compute");
        assert_eq!(res[4].pos.as_deref(), Some("動詞"));
        assert_eq!(res.len(), 5);
    }

    #[test]
    fn parses_google_single_segment_and_dedups_primary_against_bd() {
        let json = r#"[
            [["forget", "忘記", null, null, 10]],
            [
                ["verb", ["Forget", "neglect", "overlook"]]
            ]
        ]"#;

        let res = parse_google_response(json, "忘記").unwrap();
        assert_eq!(res.len(), 3);
        assert_eq!(res[0].text, "forget");
        assert_eq!(res[0].pos.as_deref(), Some("線上翻譯"));
        assert_eq!(res[1].text, "neglect");
        assert_eq!(res[1].pos.as_deref(), Some("動詞"));
        assert_eq!(res[2].text, "overlook");
    }

    #[test]
    fn parses_google_en_to_zh_response() {
        let json = r#"[
            [["電腦", "computer", null, null, 10]],
            [
                [
                    "noun",
                    ["電腦", "計算機"],
                    [
                        ["電腦", ["computer", "PC"], null, 0.9],
                        ["計算機", ["calculator", "computer"], null, 0.3]
                    ],
                    "computer",
                    1
                ]
            ],
            "en"
        ]"#;

        let res = parse_google_response(json, "computer").unwrap();
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].text, "電腦");
        assert_eq!(res[0].source_text, "computer");
        assert_eq!(res[0].pos.as_deref(), Some("線上翻譯"));
        assert_eq!(res[0].note.as_deref(), Some("computer、PC"));
        assert_eq!(res[0].freq_score, Some(70));
        assert_eq!(res[0].freq_label, Some("極常用"));
        assert_eq!(res[0].freq_kind, Some("zh_sense"));
        assert_eq!(res[1].text, "計算機");
        assert_eq!(res[1].pos.as_deref(), Some("名詞"));
        assert_eq!(res[1].note.as_deref(), Some("calculator、computer"));
        assert_eq!(res[1].freq_score, Some(60));
        assert_eq!(res[1].freq_label, Some("極常用"));
        assert_eq!(res[1].freq_kind, Some("zh_sense"));
    }

    #[test]
    fn maps_google_sense_scores_across_orders_of_magnitude() {
        assert_eq!(map_google_sense_score(0.0), None);
        assert_eq!(map_google_sense_score(-0.5), None);
        assert_eq!(map_google_sense_score(f64::NAN), None);

        assert_eq!(map_google_sense_score(0.7091), Some(64)); // 極常用
        assert_eq!(map_google_sense_score(0.032), Some(50)); // 極常用 threshold
        assert_eq!(map_google_sense_score(0.012), Some(46)); // 常用
        assert_eq!(map_google_sense_score(0.0028), Some(39)); // 一般
        assert_eq!(map_google_sense_score(0.00026), Some(29)); // 罕見
        assert_eq!(map_google_sense_score(1.3e-7), Some(1)); // clamped at 1
    }

    #[test]
    fn merges_zh_cn_sense_scores_into_zh_tw_entries_without_parts3() {
        // Real Google tl=zh-TW response omits parts[3] and sorts alphabetically by pinyin
        let tw_json = r#"[
            [["銀行", "bank", null, null, 10]],
            [
                [
                    "noun",
                    ["岸", "濱", "銀行", "渚"],
                    [
                        ["岸", ["bank", "shore", "coast"]],
                        ["濱", ["bank", "shore"]],
                        ["銀行", ["bank"]],
                        ["渚", ["islet", "bank"]]
                    ]
                ],
                [
                    "verb",
                    ["存錢"],
                    [
                        ["存錢", ["deposit", "bank"]]
                    ]
                ]
            ],
            "en"
        ]"#;

        // Companion tl=zh-CN response provides parts[3] sense weights
        let cn_json = r#"[
            null,
            [
                [
                    "noun",
                    ["银行", "岸", "滨", "渚"],
                    [
                        ["银行", ["bank"], null, 0.588],
                        ["岸", ["shore", "bank", "coast"], null, 0.0028],
                        ["滨", ["bank", "shore"], null, 0.00026],
                        ["渚", ["bank", "islet"], null, 0.00014]
                    ]
                ],
                [
                    "verb",
                    ["存钱"],
                    [
                        ["存钱", ["bank", "deposit"], null, 0.015]
                    ]
                ]
            ],
            "en"
        ]"#;

        let cn_scores = parse_google_sense_scores(cn_json);
        let trad_to_simp = |t: &str| -> Option<String> {
            match t {
                "銀行" => Some("银行".to_string()),
                "濱" => Some("滨".to_string()),
                "存錢" => Some("存钱".to_string()),
                _ => None,
            }
        };

        let res = parse_google_response_with_scores(
            tw_json,
            "bank",
            Some(&cn_scores),
            Some(&trad_to_simp),
            None,
        )
        .unwrap();

        assert_eq!(res.len(), 5);
        // Primary dt=t merged with dt=bd note & floored to 70
        assert_eq!(res[0].text, "銀行");
        assert_eq!(res[0].note.as_deref(), Some("bank"));
        assert_eq!(res[0].freq_score, Some(70));
        assert_eq!(res[0].freq_kind, Some("zh_sense"));

        let by_text = |w: &str| res.iter().find(|c| c.text == w).unwrap();
        assert_eq!(by_text("岸").freq_score, Some(39));
        assert_eq!(by_text("岸").freq_label, Some("一般"));
        assert_eq!(by_text("濱").freq_score, Some(29));
        assert_eq!(by_text("濱").freq_label, Some("罕見"));
        assert_eq!(by_text("渚").freq_score, Some(26));
        assert_eq!(by_text("存錢").freq_score, Some(47));
        assert_eq!(by_text("存錢").freq_label, Some("常用"));
    }

    #[test]
    fn prevents_back_key_collision_and_gates_rare_words_for_apple_screen_spring() {
        let zh_freq = ZhFreqTable::from_tsv_reader(
            "蘋果\t54\n螢幕\t51\n彈簧\t44\n記憶\t52\n蘋\t18\n".as_bytes(),
        )
        .unwrap();

        // 1) apple: `蘋` must NEVER borrow `蘋果`'s score (0.7091 -> 64)
        let apple_tw = r#"[
            [["蘋果", "apple", null, null, 10]],
            [
                [
                    "noun",
                    ["蘋果", "蘋"],
                    [
                        ["蘋果", ["apple"]],
                        ["蘋", ["apple"]]
                    ]
                ]
            ],
            "en"
        ]"#;
        let apple_cn = r#"[
            null,
            [
                [
                    "noun",
                    ["苹果"],
                    [
                        ["苹果", ["apple"], null, 0.7091]
                    ]
                ]
            ],
            "en"
        ]"#;
        let apple_scores = parse_google_sense_scores(apple_cn);
        let simp_apple = |t: &str| match t {
            "蘋果" => Some("苹果".to_string()),
            "蘋" => Some("苹".to_string()),
            _ => None,
        };
        let apple_res = parse_google_response_with_scores(
            apple_tw,
            "apple",
            Some(&apple_scores),
            Some(&simp_apple),
            Some(&zh_freq),
        )
        .unwrap();
        let apple_main = apple_res.iter().find(|c| c.text == "蘋果").unwrap();
        let apple_rare = apple_res.iter().find(|c| c.text == "蘋").unwrap();
        assert_eq!(apple_main.freq_kind, Some("zh_sense"));
        assert!(apple_main.freq_score.unwrap() >= 64);
        assert_eq!(
            apple_rare.freq_score, None,
            "rare `蘋` must not borrow `蘋果`'s zh_sense score"
        );
        assert_eq!(apple_rare.freq_kind, None);

        // 2) screen: `幔賬` must NEVER borrow `屏幕`'s score (even if `屏幕` is unique or collided)
        let screen_tw = r#"[
            [["螢幕", "screen", null, null, 10]],
            [
                [
                    "noun",
                    ["螢幕", "幔賬"],
                    [
                        ["螢幕", ["screen"]],
                        ["幔賬", ["screen"]]
                    ]
                ]
            ],
            "en"
        ]"#;
        // 2a) Unique in zh-CN: `螢幕` passes ZhFreqTable gate (>= 28), `幔賬` (< 28) is revoked!
        let screen_cn_unique = r#"[
            null,
            [
                [
                    "noun",
                    ["屏幕"],
                    [
                        ["屏幕", ["screen"], null, 0.9]
                    ]
                ]
            ],
            "en"
        ]"#;
        let screen_scores_unique = parse_google_sense_scores(screen_cn_unique);
        let screen_res_unique = parse_google_response_with_scores(
            screen_tw,
            "screen",
            Some(&screen_scores_unique),
            None,
            Some(&zh_freq),
        )
        .unwrap();
        assert_eq!(
            screen_res_unique.iter().find(|c| c.text == "幔賬").unwrap().freq_score,
            None,
            "rare `幔賬` must be blocked by ZhFreqTable gate on via_back match"
        );
        assert!(
            screen_res_unique.iter().find(|c| c.text == "螢幕").unwrap().freq_score.unwrap() >= 65
        );

        // 2b) Multiple CN words share back_key `screen`: Ambiguous blocks `幔賬` even without ZhFreqTable!
        let screen_cn_ambig = r#"[
            null,
            [
                [
                    "noun",
                    ["屏幕", "银幕"],
                    [
                        ["屏幕", ["screen"], null, 0.9],
                        ["银幕", ["screen"], null, 0.05]
                    ]
                ]
            ],
            "en"
        ]"#;
        let screen_scores_ambig = parse_google_sense_scores(screen_cn_ambig);
        assert_eq!(
            screen_scores_ambig.find("noun", "幔賬", None, Some("screen")),
            None,
            "collided back_key must be marked Ambiguous and return None"
        );

        // 3) spring: `彈黃` must NEVER borrow `彈簧`'s score while `彈簧` matches directly via trad->simp
        let spring_tw = r#"[
            [["春天", "spring", null, null, 10]],
            [
                [
                    "noun",
                    ["彈簧", "彈黃"],
                    [
                        ["彈簧", ["spring"]],
                        ["彈黃", ["spring"]]
                    ]
                ]
            ],
            "en"
        ]"#;
        let spring_cn = r#"[
            null,
            [
                [
                    "noun",
                    ["弹簧"],
                    [
                        ["弹簧", ["spring"], null, 0.4]
                    ]
                ]
            ],
            "en"
        ]"#;
        let spring_scores = parse_google_sense_scores(spring_cn);
        let simp_spring = |t: &str| match t {
            "彈簧" => Some("弹簧".to_string()),
            "彈黃" => Some("弹黄".to_string()),
            _ => None,
        };
        let spring_res = parse_google_response_with_scores(
            spring_tw,
            "spring",
            Some(&spring_scores),
            Some(&simp_spring),
            Some(&zh_freq),
        )
        .unwrap();
        let spring_good = spring_res.iter().find(|c| c.text == "彈簧").unwrap();
        let spring_typo = spring_res.iter().find(|c| c.text == "彈黃").unwrap();
        assert_eq!(spring_good.freq_score, Some(61));
        assert_eq!(spring_good.freq_kind, Some("zh_sense"));
        assert_eq!(
            spring_typo.freq_score, None,
            "typo `彈黃` must not borrow `彈簧`'s score"
        );
    }

    #[test]
    fn parses_mymemory_response_and_handles_errors() {
        let json = r#"{
            "responseData": { "translatedText": "software", "match": 1 },
            "responseStatus": 200,
            "matches": [
                { "translation": "Software" },
                { "translation": "computer software" },
                { "translation": "software package" }
            ]
        }"#;

        let res = parse_mymemory_response(json, "軟體").unwrap();
        assert_eq!(res.len(), 3);
        assert_eq!(res[0].text, "software");
        assert_eq!(res[1].text, "computer software");
        assert_eq!(res[2].text, "software package");
        assert!(res.iter().all(|c| c.source == "online"));

        let en2zh_json = r#"{
            "responseData": { "translatedText": "效率", "match": 1 },
            "responseStatus": 200,
            "matches": [
                { "translation": "效率" },
                { "translation": "效能" }
            ]
        }"#;
        let en2zh = parse_mymemory_response(en2zh_json, "efficiency").unwrap();
        assert_eq!(en2zh.len(), 2);
        assert_eq!(en2zh[0].text, "效率");
        assert_eq!(en2zh[0].source_text, "efficiency");
        assert_eq!(en2zh[1].text, "效能");

        let err_json = r#"{
            "responseData": { "translatedText": "" },
            "responseStatus": 429,
            "responseDetails": "Too many requests"
        }"#;
        assert!(parse_mymemory_response(err_json, "軟體").is_err());
    }

    #[test]
    fn bounded_cache_evicts_lru_at_capacity() {
        let mut c = OnlineCache::new(3);
        let mk = |s: &str| {
            vec![Candidate {
                text: s.to_string(),
                source_text: "測試".to_string(),
                pos: None,
                source: "online",
                note: None,
                freq_score: None,
                freq_label: None,
                freq_kind: None,
                match_tier: 0,
            }]
        };
        c.insert("a".into(), mk("A"));
        c.insert("b".into(), mk("B"));
        c.insert("c".into(), mk("C"));

        // Touch "a" so "b" becomes LRU
        assert!(c.get("a").is_some());
        c.insert("d".into(), mk("D"));

        assert!(c.get("b").is_none());
        assert!(c.get("a").is_some());
        assert!(c.get("c").is_some());
        assert!(c.get("d").is_some());
    }

    #[test]
    fn parse_http_url_handles_https_http_ports_and_rejects_invalid() {
        let u1 = parse_http_url("https://api.openai.com/v1/").unwrap();
        assert!(u1.is_https);
        assert_eq!(u1.host, "api.openai.com");
        assert_eq!(u1.port, 443);
        assert_eq!(u1.base_path, "/v1");

        let u2 = parse_http_url("http://127.0.0.1:11434/v1").unwrap();
        assert!(!u2.is_https);
        assert!(u2.is_localhost());
        assert_eq!(u2.host, "127.0.0.1");
        assert_eq!(u2.port, 11434);
        assert_eq!(u2.base_path, "/v1");

        let u3 = parse_http_url("https://generativelanguage.googleapis.com/v1beta/openai/").unwrap();
        assert!(u3.is_https);
        assert!(!u3.is_localhost());
        assert_eq!(u3.port, 443);
        assert_eq!(u3.base_path, "/v1beta/openai");

        assert!(parse_http_url("").is_err());
        assert!(parse_http_url("ftp://example.com").is_err());
        assert!(parse_http_url("https://example.com/v1?x=1").is_err());
        assert!(parse_http_url("http://").is_err());
    }

    #[test]
    fn deepl_endpoint_and_response_parsing() {
        let free_url = deepl_endpoint_url("abc-123:fx", "").unwrap();
        assert_eq!(free_url.host, "api-free.deepl.com");
        assert!(free_url.is_https);

        let pro_url = deepl_endpoint_url("abc-123-pro", "").unwrap();
        assert_eq!(pro_url.host, "api.deepl.com");

        let custom_url = deepl_endpoint_url("abc:fx", "http://127.0.0.1:9000/custom/").unwrap();
        assert_eq!(custom_url.host, "127.0.0.1");
        assert_eq!(custom_url.port, 9000);
        assert_eq!(custom_url.base_path, "/custom");

        let json = r#"{"translations":[{"detected_source_language":"EN","text":"蘋果"}]}"#;
        let res = parse_deepl_response(json, "apple").unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].text, "蘋果");
        assert_eq!(res[0].pos.as_deref(), Some("DeepL"));
        assert_eq!(res[0].source, "online");

        let missing_key_cfg = OnlineConfig {
            provider: OnlineProvider::Deepl,
            ..Default::default()
        };
        let err = translate_with_config("apple", &missing_key_cfg, None, None).unwrap_err();
        assert!(err.contains("DeepL API Key"));
    }

    #[test]
    fn google_cloud_response_and_missing_key() {
        let json = r#"{"data":{"translations":[{"translatedText":"蘋果"}]}}"#;
        let res = parse_google_cloud_response(json, "apple").unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].text, "蘋果");
        assert_eq!(res[0].pos.as_deref(), Some("Google API"));

        let missing_key_cfg = OnlineConfig {
            provider: OnlineProvider::GoogleCloud,
            ..Default::default()
        };
        let err = translate_with_config("apple", &missing_key_cfg, None, None).unwrap_err();
        assert!(err.contains("Google Cloud API Key"));
    }

    #[test]
    fn openai_compat_parses_json_fenced_and_numbered_outputs() {
        let json_arr = r#"{"choices":[{"message":{"content":"[\"蘋果\",\"蘋果樹\",\"蘋果公司\"]"}}]}"#;
        let r1 = parse_openai_compat_response(json_arr, "apple", "gpt-4o-mini").unwrap();
        assert_eq!(r1.len(), 3);
        assert_eq!(r1[0].text, "蘋果");
        assert_eq!(r1[1].text, "蘋果樹");
        assert_eq!(r1[0].pos.as_deref(), Some("AI 翻譯"));
        assert_eq!(r1[0].note.as_deref(), Some("gpt-4o-mini"));

        let fenced = r#"{"choices":[{"message":{"content":"```json\n[\"效能\", \"效率\"]\n```"}}]}"#;
        let r2 = parse_openai_compat_response(fenced, "efficiency", "gemini-2.5-flash").unwrap();
        assert_eq!(r2.len(), 2);
        assert_eq!(r2[0].text, "效能");
        assert_eq!(r2[1].text, "效率");

        let numbered = r#"{"choices":[{"message":{"content":"1. 執行\n2. 奔跑\n- 運作\n* 執行"}}]}"#;
        let r3 = parse_openai_compat_response(numbered, "run", "").unwrap();
        assert_eq!(r3.len(), 3);
        assert_eq!(r3[0].text, "執行");
        assert_eq!(r3[1].text, "奔跑");
        assert_eq!(r3[2].text, "運作");

        let remote_no_key = OnlineConfig {
            provider: OnlineProvider::OpenaiCompat,
            base_url: "https://api.openai.com/v1".to_string(),
            ..Default::default()
        };
        assert!(translate_with_config("apple", &remote_no_key, None, None).is_err());
    }

    fn spawn_single_http_mock(
        status_line: &str,
        resp_body: &str,
    ) -> (
        u16,
        std::thread::JoinHandle<(String, String)>,
    ) {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status_owned = status_line.to_string();
        let body_owned = resp_body.to_string();

        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;

            loop {
                let n = match stream.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let end = pos + 4;
                        header_end = Some(end);
                        let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse::<usize>().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if buf.len() >= end + content_len {
                        break;
                    }
                }
            }

            let (req_headers, req_body) = match header_end {
                Some(end) => (
                    String::from_utf8_lossy(&buf[..end]).to_string(),
                    String::from_utf8_lossy(&buf[end..buf.len().min(end + content_len)]).to_string(),
                ),
                None => (String::from_utf8_lossy(&buf).to_string(), String::new()),
            };

            let http_resp = format!(
                "{status_owned}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_owned}",
                body_owned.len()
            );
            let _ = stream.write_all(http_resp.as_bytes());
            let _ = stream.flush();
            (req_headers, req_body)
        });

        (port, handle)
    }

    #[test]
    fn winhttp_end_to_end_localhost_mock_for_openai_deepl_google_and_error_sanitization() {
        // 1) OpenAI-compat localhost without API key (Ollama-style)
        let (port_ai, h_ai) = spawn_single_http_mock(
            "HTTP/1.1 200 OK",
            r#"{"choices":[{"message":{"content":"[\"蘋果\",\"蘋果公司\"]"}}]}"#,
        );
        let cfg_ai = OnlineConfig {
            provider: OnlineProvider::OpenaiCompat,
            api_key: String::new(),
            base_url: format!("http://127.0.0.1:{port_ai}/v1"),
            model: "qwen2.5:7b".to_string(),
        };
        let test_res = test_provider_connection(&cfg_ai).unwrap();
        assert_eq!(test_res.sample_query, "apple");
        assert_eq!(test_res.sample_translation, "蘋果");
        let (hdr_ai, body_ai) = h_ai.join().unwrap();
        assert!(hdr_ai.starts_with("POST /v1/chat/completions HTTP/1."));
        assert!(body_ai.contains("qwen2.5:7b"));

        // 2) DeepL POST with custom Authorization header
        let (port_dl, h_dl) = spawn_single_http_mock(
            "HTTP/1.1 200 OK",
            r#"{"translations":[{"text":"電腦"}]}"#,
        );
        let cfg_dl = OnlineConfig {
            provider: OnlineProvider::Deepl,
            api_key: "secret-dl-key:fx".to_string(),
            base_url: format!("http://127.0.0.1:{port_dl}"),
            model: String::new(),
        };
        clear_cache();
        let res_dl = translate_with_config("computer", &cfg_dl, None, None).unwrap();
        assert_eq!(res_dl[0].text, "電腦");
        assert_eq!(res_dl[0].pos.as_deref(), Some("DeepL"));
        let (hdr_dl, body_dl) = h_dl.join().unwrap();
        assert!(hdr_dl.starts_with("POST /v2/translate HTTP/1."));
        assert!(hdr_dl.contains("DeepL-Auth-Key secret-dl-key:fx"));
        assert!(body_dl.contains("\"ZH-HANT\""));

        // 3) Google Cloud v2 HTTP 401 error never leaks the secret API key
        let (port_gc, h_gc) = spawn_single_http_mock(
            "HTTP/1.1 401 Unauthorized",
            r#"{"error":{"message":"API key not valid. Please pass a valid API key."}}"#,
        );
        let secret_gc = "AIzaSySecretKeyNeverLeak12345";
        let cfg_gc = OnlineConfig {
            provider: OnlineProvider::GoogleCloud,
            api_key: secret_gc.to_string(),
            base_url: format!("http://127.0.0.1:{port_gc}"),
            model: String::new(),
        };
        let err_gc = test_provider_connection(&cfg_gc).unwrap_err();
        let (hdr_gc, _) = h_gc.join().unwrap();
        assert!(hdr_gc.starts_with("POST /language/translate/v2?key=AIzaSySecretKeyNeverLeak12345"));
        assert!(err_gc.contains("HTTP status 401"));
        assert!(err_gc.contains("API key not valid"));
        assert!(
            !err_gc.contains(secret_gc),
            "error message must never contain raw API key: {err_gc}"
        );
    }

    #[test]
    fn gemini_native_response_skips_thoughts_and_rejects_missing_key() {
        let missing_key_cfg = OnlineConfig {
            provider: OnlineProvider::Gemini,
            model: "gemini-3.8-flash".to_string(),
            ..Default::default()
        };
        let err = translate_with_config("apple", &missing_key_cfg, None, None).unwrap_err();
        assert!(err.contains("Gemini API Key"));

        let json = r#"{
            "candidates": [{
                "content": {
                    "parts": [
                        { "thought": true, "text": "Internal reasoning should be skipped" },
                        { "text": "[\"蘋果\", \"蘋果公司\"]" }
                    ]
                }
            }]
        }"#;
        let res = parse_gemini_response(json, "apple", "gemini-3.8-flash").unwrap();
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].text, "蘋果");
        assert_eq!(res[1].text, "蘋果公司");
        assert_eq!(res[0].pos.as_deref(), Some("Gemini"));
        assert_eq!(res[0].note.as_deref(), Some("gemini-3.8-flash"));
    }

    #[test]
    fn winhttp_end_to_end_localhost_mock_for_gemini_native_and_error_sanitization() {
        // 1) Native Gemini 3.8 Flash POST generateContent with x-goog-api-key + thinkingLevel LOW
        let (port_gem, h_gem) = spawn_single_http_mock(
            "HTTP/1.1 200 OK",
            r#"{"candidates":[{"content":{"parts":[{"thought":true,"text":"thinking"},{"text":"[\"蘋果\",\"蘋果樹\"]"}]}}]}"#,
        );
        let secret_gem = "AIzaGeminiTestKey98765";
        let cfg_gem = OnlineConfig {
            provider: OnlineProvider::Gemini,
            api_key: secret_gem.to_string(),
            base_url: format!("http://127.0.0.1:{port_gem}/v1beta"),
            model: "gemini-3.8-flash".to_string(),
        };
        clear_cache();
        let test_res = test_provider_connection(&cfg_gem).unwrap();
        assert_eq!(test_res.sample_query, "apple");
        assert_eq!(test_res.sample_translation, "蘋果");
        let (hdr_gem, body_gem) = h_gem.join().unwrap();
        assert!(
            hdr_gem.starts_with("POST /v1beta/models/gemini-3.8-flash:generateContent HTTP/1.")
        );
        assert!(hdr_gem.contains("x-goog-api-key: AIzaGeminiTestKey98765"));
        assert!(body_gem.contains("\"system_instruction\""));
        assert!(body_gem.contains("\"responseMimeType\":\"application/json\""));
        assert!(body_gem.contains("\"thinkingLevel\":\"LOW\""));

        // 2) HTTP 403 error on gemini-4-hydrogen never leaks the Gemini API key
        let (port_err, h_err) = spawn_single_http_mock(
            "HTTP/1.1 403 Forbidden",
            r#"{"error":{"message":"Permission denied for Gemini model."}}"#,
        );
        let cfg_err = OnlineConfig {
            provider: OnlineProvider::Gemini,
            api_key: secret_gem.to_string(),
            base_url: format!("http://127.0.0.1:{port_err}/v1beta"),
            model: "gemini-4-hydrogen".to_string(),
        };
        let err = test_provider_connection(&cfg_err).unwrap_err();
        let _ = h_err.join().unwrap();
        assert!(err.contains("HTTP status 403"));
        assert!(err.contains("Permission denied for Gemini model"));
        assert!(!err.contains(secret_gem));
    }
}
