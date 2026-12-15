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
use super::freq::{freq_label, ZhFreqTable};

const MAX_CACHE_ENTRIES: usize = 256;
const MAX_ONLINE_ZH_TO_EN_RESULTS: usize = 12;
pub(crate) const MAX_ONLINE_EN_TO_ZH_RESULTS: usize = 24;
const MAX_GOOGLE_COLLECT_BEFORE_SORT: usize = 128;
const PRIMARY_EN_TO_ZH_MIN_SCORE: u8 = 70;
const VIA_BACK_MIN_ZH_FREQ: u8 = 28;
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const CONNECT_TIMEOUT_MS: i32 = 2000;
const SEND_RECV_TIMEOUT_MS: i32 = 4000;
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
#[allow(dead_code)]
pub fn translate(query: &str) -> Result<Vec<Candidate>, String> {
    translate_with_simp_lookup(query, None, None)
}

/// Translates `query` bidirectionally, optionally using a Traditional-to-Simplified lookup
/// and `ZhFreqTable` sanity gate to align Google `tl=zh-CN` `dt=bd` sense scores onto
/// `tl=zh-TW` Traditional candidates without borrowing high scores onto rare collided words.
pub fn translate_with_simp_lookup(
    query: &str,
    trad_to_simp: Option<&(dyn Fn(&str) -> Option<String> + Sync)>,
    zh_freq: Option<&ZhFreqTable>,
) -> Result<Vec<Candidate>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }

    let direction = detect_direction(q);
    let (sl, tl, cache_key) = match direction {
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
    winhttp_https_get_with_timeout(host, path_and_query, CONNECT_TIMEOUT_MS, SEND_RECV_TIMEOUT_MS)
}

fn winhttp_https_get_with_timeout(
    host: &str,
    path_and_query: &str,
    connect_timeout_ms: i32,
    send_recv_timeout_ms: i32,
) -> Result<String, String> {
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
}
