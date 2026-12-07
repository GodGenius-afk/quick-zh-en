use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts, INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

use super::cedict::{detect_direction, Candidate, TranslationDirection};

const MAX_CACHE_ENTRIES: usize = 256;
const MAX_ONLINE_RESULTS: usize = 12;
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const CONNECT_TIMEOUT_MS: i32 = 2000;
const SEND_RECV_TIMEOUT_MS: i32 = 4000;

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
}

static CACHE: OnceLock<Mutex<OnlineCache>> = OnceLock::new();

fn cache() -> &'static Mutex<OnlineCache> {
    CACHE.get_or_init(|| Mutex::new(OnlineCache::new(MAX_CACHE_ENTRIES)))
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

/// Translates `query` bidirectionally using the bounded cache, Google Translate primary endpoint,
/// and MyMemory fallback endpoint. Never panics on network failures.
pub fn translate(query: &str) -> Result<Vec<Candidate>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }

    let (sl, tl, cache_key) = match detect_direction(q) {
        TranslationDirection::ZhToEn => ("zh-TW", "en", format!("zh2en:{q}")),
        TranslationDirection::EnToZh => {
            ("en", "zh-TW", format!("en2zh:{}", q.to_ascii_lowercase()))
        }
    };

    if let Ok(mut guard) = cache().lock() {
        if let Some(cached) = guard.get(&cache_key) {
            return Ok(cached);
        }
    }

    let encoded = percent_encode(q);
    let google_path = format!(
        "/translate_a/single?client=gtx&sl={sl}&tl={tl}&dt=t&dt=bd&q={encoded}"
    );

    let google_err = match winhttp_https_get("translate.googleapis.com", &google_path) {
        Ok(body) => match parse_google_response(&body, q) {
            Ok(candidates) if !candidates.is_empty() => {
                store_in_cache(&cache_key, &candidates);
                return Ok(candidates);
            }
            Ok(_) => "Google Translate returned no candidates".to_string(),
            Err(e) => e,
        },
        Err(e) => e,
    };

    let langpair = percent_encode(&format!("{sl}|{tl}"));
    let mymemory_path = format!("/get?q={encoded}&langpair={langpair}");
    match winhttp_https_get("api.mymemory.translated.net", &mymemory_path) {
        Ok(body) => match parse_mymemory_response(&body, q) {
            Ok(candidates) if !candidates.is_empty() => {
                store_in_cache(&cache_key, &candidates);
                Ok(candidates)
            }
            Ok(_) => Err(format!(
                "Google error: {google_err}; MyMemory returned no candidates"
            )),
            Err(mm_err) => Err(format!("Google error: {google_err}; MyMemory error: {mm_err}")),
        },
        Err(mm_err) => Err(format!("Google error: {google_err}; MyMemory error: {mm_err}")),
    }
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
    let agent = to_wide_null("QuickZhEn/0.1");
    let host_w = to_wide_null(host);
    let verb_w = to_wide_null("GET");
    let path_w = to_wide_null(path_and_query);

    let session = WinHttpHandle::from_raw(unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    })
    .ok_or_else(|| last_win_err("WinHttpOpen failed"))?;

    let timeouts_ok = unsafe {
        WinHttpSetTimeouts(
            session.as_ptr(),
            CONNECT_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            SEND_RECV_TIMEOUT_MS,
            SEND_RECV_TIMEOUT_MS,
        )
    };
    if timeouts_ok == 0 {
        return Err(last_win_err("WinHttpSetTimeouts failed"));
    }

    let connect = WinHttpHandle::from_raw(unsafe {
        WinHttpConnect(
            session.as_ptr(),
            host_w.as_ptr(),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        )
    })
    .ok_or_else(|| last_win_err("WinHttpConnect failed"))?;

    let request = WinHttpHandle::from_raw(unsafe {
        WinHttpOpenRequest(
            connect.as_ptr(),
            verb_w.as_ptr(),
            path_w.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        )
    })
    .ok_or_else(|| last_win_err("WinHttpOpenRequest failed"))?;

    let sent = unsafe { WinHttpSendRequest(request.as_ptr(), null(), 0, null(), 0, 0, 0) };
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
        return Err(format!("HTTP status {status_code} from {host}"));
    }

    let mut body = Vec::with_capacity(4096);
    loop {
        let mut available: u32 = 0;
        let avail_ok = unsafe { WinHttpQueryDataAvailable(request.as_ptr(), &mut available) };
        if avail_ok == 0 {
            return Err(last_win_err("WinHttpQueryDataAvailable failed"));
        }
        if available == 0 {
            break;
        }
        if body.len().saturating_add(available as usize) > MAX_RESPONSE_BYTES {
            return Err(format!("Response from {host} exceeded {MAX_RESPONSE_BYTES} bytes"));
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

    String::from_utf8(body).map_err(|e| format!("Invalid UTF-8 from {host}: {e}"))
}

/// Parses Google Translate `translate_a/single` (`dt=t&dt=bd`) JSON response.
pub fn parse_google_response(json_str: &str, query: &str) -> Result<Vec<Candidate>, String> {
    let root: Value =
        serde_json::from_str(json_str).map_err(|e| format!("Invalid Google JSON: {e}"))?;
    let arr = root
        .as_array()
        .ok_or_else(|| "Google JSON root is not an array".to_string())?;

    let mut results = Vec::new();
    let mut seen_text = HashSet::new();

    // json[0]: primary translation segments (dt=t)
    if let Some(segments) = arr.first().and_then(Value::as_array) {
        let mut joined = String::new();
        for seg in segments {
            if let Some(text) = seg.as_array().and_then(|s| s.first()).and_then(Value::as_str) {
                joined.push_str(text);
            }
        }
        let primary = joined.trim();
        if !primary.is_empty() && seen_text.insert(primary.to_lowercase()) {
            results.push(Candidate {
                text: primary.to_string(),
                source_text: query.to_string(),
                pos: Some("線上翻譯".to_string()),
                source: "online",
                note: None,
                freq_score: None,
                freq_label: None,
                match_tier: 0,
            });
        }
    }

    // json[1]: dictionary POS synonym groups (dt=bd)
    if let Some(groups) = arr.get(1).and_then(Value::as_array) {
        for group in groups {
            if results.len() >= MAX_ONLINE_RESULTS {
                break;
            }
            let Some(group_arr) = group.as_array() else {
                continue;
            };
            let pos_raw = group_arr.first().and_then(Value::as_str).unwrap_or("");
            let pos_label = localize_pos(pos_raw);

            let back_trans_map = extract_back_translations(group_arr.get(2));

            let Some(words) = group_arr.get(1).and_then(Value::as_array) else {
                continue;
            };
            for word_val in words {
                if results.len() >= MAX_ONLINE_RESULTS {
                    break;
                }
                let Some(word) = word_val.as_str().map(str::trim) else {
                    continue;
                };
                if word.is_empty() {
                    continue;
                }
                let key = word.to_lowercase();
                if !seen_text.insert(key) {
                    continue;
                }
                let note = back_trans_map.get(word).cloned();
                results.push(Candidate {
                    text: word.to_string(),
                    source_text: query.to_string(),
                    pos: Some(pos_label.clone()),
                    source: "online",
                    note,
                    freq_score: None,
                    freq_label: None,
                    match_tier: 0,
                });
            }
        }
    }

    Ok(results)
}

fn extract_back_translations(detailed: Option<&Value>) -> HashMap<String, String> {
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
        let Some(back_arr) = parts.get(1).and_then(Value::as_array) else {
            continue;
        };
        let syns: Vec<&str> = back_arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .take(3)
            .collect();
        if !syns.is_empty() {
            map.insert(word.to_string(), syns.join("、"));
        }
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
        assert_eq!(res[1].text, "計算機");
        assert_eq!(res[1].pos.as_deref(), Some("名詞"));
        assert_eq!(res[1].note.as_deref(), Some("calculator、computer"));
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
}
