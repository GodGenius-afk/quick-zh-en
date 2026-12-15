use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};

use flate2::read::GzDecoder;

use super::freq::{freq_label, EnFreqTable, ZhFreqTable};

const CEDICT_GZ: &[u8] = include_bytes!("../../assets/cedict_compact.tsv.gz");
const MAX_OFFLINE_RESULTS: usize = 12;
const MAX_OFFLINE_EN_TO_ZH_RESULTS: usize = 24;

const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranslationDirection {
    ZhToEn,
    EnToZh,
}

#[inline]
fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3100..=0x312F
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
    )
}

/// Automatically detects query translation direction:
/// CJK/Bopomofo characters trigger `ZhToEn`; otherwise ASCII letters trigger `EnToZh`.
pub fn detect_direction(query: &str) -> TranslationDirection {
    let mut has_ascii_alpha = false;
    for ch in query.chars() {
        if is_cjk(ch) {
            return TranslationDirection::ZhToEn;
        }
        if ch.is_ascii_alphabetic() {
            has_ascii_alpha = true;
        }
    }
    if has_ascii_alpha {
        TranslationDirection::EnToZh
    } else {
        TranslationDirection::ZhToEn
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Candidate {
    pub text: String,
    pub source_text: String,
    pub pos: Option<String>,
    pub source: &'static str, // "offline" | "online"
    pub note: Option<String>,
    pub freq_score: Option<u8>, // 0..=80 (Zipf * 10 or mapped Google sense score)
    pub freq_label: Option<&'static str>, // "極常用" | "常用" | "一般" | "罕見"
    pub freq_kind: Option<&'static str>, // "en_zipf" | "zh_zipf" | "zh_sense" | "zh_dict"
    pub match_tier: u8, // 0 = exact offline / online primary or dict; 1 = prefix offline; 2 = substring offline
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    trad_off: u32,
    trad_len: u16,
    simp_off: u32,
    simp_len: u16,
    defs_off: u32,
    defs_len: u16,
    char_len: u8,
}

/// Flat-arena memory-optimized offline CC-CEDICT dictionary supporting bidirectional lookup.
pub struct CedictDict {
    arena: String,
    entries: Vec<Entry>,
    exact_index: HashMap<u64, Vec<u32>>,
}

#[inline]
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

impl CedictDict {
    /// Decompresses and indexes the embedded CC-CEDICT compact TSV archive.
    pub fn load() -> Result<Self, String> {
        let decoder = GzDecoder::new(CEDICT_GZ);
        let reader = BufReader::with_capacity(64 * 1024, decoder);
        Self::from_tsv_reader(reader)
    }

    /// Parses a `trad\tsimp\tgloss1|gloss2|...` UTF-8 TSV stream into a flat-arena dictionary.
    pub fn from_tsv_reader<R: BufRead>(mut reader: R) -> Result<Self, String> {
        let mut arena = String::with_capacity(4 * 1024 * 1024);
        let mut entries = Vec::with_capacity(115_000);
        let mut exact_index: HashMap<u64, Vec<u32>> = HashMap::with_capacity(140_000);

        let mut line = String::with_capacity(256);
        loop {
            line.clear();
            let bytes_read = reader
                .read_line(&mut line)
                .map_err(|e| format!("Failed to read CC-CEDICT stream: {e}"))?;
            if bytes_read == 0 {
                break;
            }

            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            if trimmed.is_empty() {
                continue;
            }

            let mut cols = trimmed.splitn(3, '\t');
            let (Some(trad), Some(simp), Some(defs)) = (cols.next(), cols.next(), cols.next()) else {
                continue;
            };
            if trad.is_empty() || simp.is_empty() || defs.is_empty() {
                continue;
            }
            if trad.len() > u16::MAX as usize
                || simp.len() > u16::MAX as usize
                || defs.len() > u16::MAX as usize
            {
                continue;
            }

            let extra_bytes = if trad == simp {
                trad.len() + defs.len()
            } else {
                trad.len() + simp.len() + defs.len()
            };
            if arena.len().saturating_add(extra_bytes) > u32::MAX as usize {
                return Err("CC-CEDICT arena exceeded 4 GiB limit".to_string());
            }
            if entries.len() >= u32::MAX as usize {
                return Err("CC-CEDICT entry count exceeded u32 limit".to_string());
            }

            let trad_off = arena.len() as u32;
            let trad_len = trad.len() as u16;
            arena.push_str(trad);

            let (simp_off, simp_len) = if trad == simp {
                (trad_off, trad_len)
            } else {
                let off = arena.len() as u32;
                let len = simp.len() as u16;
                arena.push_str(simp);
                (off, len)
            };

            let defs_off = arena.len() as u32;
            let defs_len = defs.len() as u16;
            arena.push_str(defs);

            let char_len = trad.chars().count().min(u8::MAX as usize) as u8;
            let idx = entries.len() as u32;
            entries.push(Entry {
                trad_off,
                trad_len,
                simp_off,
                simp_len,
                defs_off,
                defs_len,
                char_len,
            });

            let trad_hash = fnv1a64(trad.as_bytes());
            insert_index(&mut exact_index, trad_hash, idx);

            if simp != trad {
                let simp_hash = fnv1a64(simp.as_bytes());
                if simp_hash != trad_hash {
                    insert_index(&mut exact_index, simp_hash, idx);
                }
            }
        }

        arena.shrink_to_fit();
        entries.shrink_to_fit();
        exact_index.shrink_to_fit();

        Ok(Self {
            arena,
            entries,
            exact_index,
        })
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    fn slice(&self, off: u32, len: u16) -> &str {
        let start = off as usize;
        let end = start + len as usize;
        &self.arena[start..end]
    }

    #[inline]
    fn entry_trad(&self, e: &Entry) -> &str {
        self.slice(e.trad_off, e.trad_len)
    }

    #[inline]
    fn entry_simp(&self, e: &Entry) -> &str {
        self.slice(e.simp_off, e.simp_len)
    }

    #[inline]
    fn entry_defs(&self, e: &Entry) -> &str {
        self.slice(e.defs_off, e.defs_len)
    }

    /// Looks up the Simplified Chinese form for an exact Traditional Chinese entry in O(1).
    pub fn lookup_simp(&self, trad: &str) -> Option<&str> {
        let q = trad.trim();
        if q.is_empty() {
            return None;
        }
        let bucket = self.exact_index.get(&fnv1a64(q.as_bytes()))?;
        for &idx in bucket {
            let entry = &self.entries[idx as usize];
            if self.entry_trad(entry) == q {
                return Some(self.entry_simp(entry));
            }
        }
        None
    }

    /// Converts a Traditional Chinese term to Simplified Chinese using exact lookup first,
    /// then falling back to character-by-character `lookup_simp` composition (e.g. `軟體 -> 软体`,
    /// `彈簧 -> 弹簧`) so online `zh-TW` candidates match `zh-CN` entries directly.
    pub fn to_simplified_fallback(&self, trad: &str) -> Option<String> {
        let q = trad.trim();
        if q.is_empty() {
            return None;
        }
        if let Some(simp) = self.lookup_simp(q) {
            return Some(simp.to_string());
        }

        let mut out = String::with_capacity(q.len());
        let mut char_buf = [0u8; 4];
        let mut any_changed = false;
        for ch in q.chars() {
            let s = ch.encode_utf8(&mut char_buf);
            if let Some(simp_ch) = self.lookup_simp(s) {
                if simp_ch != s {
                    any_changed = true;
                }
                out.push_str(simp_ch);
            } else {
                out.push(ch);
            }
        }

        if any_changed {
            Some(out)
        } else {
            None
        }
    }

    /// Searches CC-CEDICT automatically choosing Zh->En or En->Zh based on query text.
    #[allow(dead_code)]
    pub fn search(&self, query: &str) -> Vec<Candidate> {
        self.search_with_freq(query, None, None, false)
    }

    /// Searches CC-CEDICT with optional English & Traditional Chinese corpus frequency annotation and ranking.
    pub fn search_with_freq(
        &self,
        query: &str,
        en_freq: Option<&EnFreqTable>,
        zh_freq: Option<&ZhFreqTable>,
        sort_by_freq: bool,
    ) -> Vec<Candidate> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }

        match detect_direction(q) {
            TranslationDirection::ZhToEn => self.search_zh_to_en(q, en_freq, sort_by_freq),
            TranslationDirection::EnToZh => self.search_en_to_zh(q, zh_freq, sort_by_freq),
        }
    }

    fn search_zh_to_en(
        &self,
        q: &str,
        freq: Option<&EnFreqTable>,
        sort_by_freq: bool,
    ) -> Vec<Candidate> {
        let mut results = Vec::with_capacity(MAX_OFFLINE_RESULTS);
        let mut seen_english = HashSet::with_capacity(64);
        let mut exact_matched = Vec::new();
        let mut exact_group = Vec::new();
        let rank_by_freq = sort_by_freq && freq.is_some();

        // 1) Exact match via O(1) FNV-1a lookup
        let q_hash = fnv1a64(q.as_bytes());
        if let Some(bucket) = self.exact_index.get(&q_hash) {
            for &idx in bucket {
                let entry = &self.entries[idx as usize];
                let trad = self.entry_trad(entry);
                let simp = self.entry_simp(entry);
                if trad == q || simp == q {
                    exact_matched.push(idx);
                    self.collect_entry_candidates(
                        entry,
                        0,
                        freq,
                        &mut seen_english,
                        &mut exact_group,
                    );
                    if !rank_by_freq && exact_group.len() >= MAX_OFFLINE_RESULTS {
                        break;
                    }
                }
            }
        }

        flush_sorted_group(&mut exact_group, &mut results, rank_by_freq);
        if results.len() >= MAX_OFFLINE_RESULTS {
            return results;
        }

        // 2) & 3) Single linear scan for prefix and substring matches
        let mut prefix_matches: Vec<(u8, u32)> = Vec::new();
        let mut sub_matches: Vec<(u8, u32)> = Vec::new();

        for (i, entry) in self.entries.iter().enumerate() {
            let idx = i as u32;
            if exact_matched.contains(&idx) {
                continue;
            }
            let trad = self.entry_trad(entry);
            let simp = self.entry_simp(entry);

            if trad.starts_with(q) || simp.starts_with(q) {
                prefix_matches.push((entry.char_len, idx));
            } else if trad.contains(q) || simp.contains(q) {
                sub_matches.push((entry.char_len, idx));
            }
        }

        self.append_tier_matches(
            &mut prefix_matches,
            1,
            freq,
            rank_by_freq,
            &mut seen_english,
            &mut results,
        );
        self.append_tier_matches(
            &mut sub_matches,
            2,
            freq,
            rank_by_freq,
            &mut seen_english,
            &mut results,
        );

        results
    }

    fn append_tier_matches(
        &self,
        matches: &mut [(u8, u32)],
        match_tier: u8,
        freq: Option<&EnFreqTable>,
        rank_by_freq: bool,
        seen_english: &mut HashSet<String>,
        results: &mut Vec<Candidate>,
    ) {
        if matches.is_empty() || results.len() >= MAX_OFFLINE_RESULTS {
            return;
        }
        matches.sort_unstable_by_key(|&(char_len, idx)| (char_len, idx));

        let mut group = Vec::new();
        let mut current_len = matches[0].0;
        for &(char_len, idx) in matches.iter() {
            if char_len != current_len {
                flush_sorted_group(&mut group, results, rank_by_freq);
                if results.len() >= MAX_OFFLINE_RESULTS {
                    return;
                }
                current_len = char_len;
            }
            self.collect_entry_candidates(
                &self.entries[idx as usize],
                match_tier,
                freq,
                seen_english,
                &mut group,
            );
            if !rank_by_freq && results.len() + group.len() >= MAX_OFFLINE_RESULTS {
                break;
            }
        }
        flush_sorted_group(&mut group, results, rank_by_freq);
    }

    fn search_en_to_zh(
        &self,
        q: &str,
        zh_freq: Option<&ZhFreqTable>,
        sort_by_freq: bool,
    ) -> Vec<Candidate> {
        let q_lower = q.to_ascii_lowercase();
        let q_len = q_lower.len();
        // (tier, char_len, gloss_len, gloss_idx, total_glosses, entry_idx, matched_gloss)
        let mut matches: Vec<(u8, u8, u16, u16, u16, u32, &str)> = Vec::new();
        let mut g_lower = String::with_capacity(64);

        for (i, entry) in self.entries.iter().enumerate() {
            let defs = self.entry_defs(entry);
            let mut best: Option<(u8, u16, u16, &str)> = None;
            let mut total_glosses: u16 = 0;

            for raw_gloss in defs.split('|') {
                let gloss = raw_gloss.trim();
                if gloss.is_empty() {
                    continue;
                }
                let gloss_idx = total_glosses;
                total_glosses = total_glosses.saturating_add(1);

                g_lower.clear();
                g_lower.push_str(gloss);
                g_lower.make_ascii_lowercase();

                let g_no_to = g_lower.strip_prefix("to ");
                let tier = if g_lower == q_lower || g_no_to == Some(q_lower.as_str()) {
                    0u8
                } else if q_len > 1
                    && (starts_with_word(&g_lower, &q_lower)
                        || g_no_to.is_some_and(|s| starts_with_word(s, &q_lower)))
                {
                    1u8
                } else if q_len > 1 && contains_whole_word(&g_lower, &q_lower) {
                    2u8
                } else if q_len >= 3
                    && (g_lower.starts_with(&q_lower)
                        || g_no_to.is_some_and(|s| s.starts_with(&q_lower)))
                {
                    3u8
                } else {
                    continue;
                };

                let gloss_len = gloss.len().min(u16::MAX as usize) as u16;
                match best {
                    Some((best_tier, best_idx, best_len, _))
                        if (tier, gloss_idx, gloss_len) >= (best_tier, best_idx, best_len) => {}
                    _ => {
                        best = Some((tier, gloss_idx, gloss_len, gloss));
                    }
                }
            }

            if let Some((tier, gloss_idx, gloss_len, matched_gloss)) = best {
                matches.push((
                    tier,
                    entry.char_len,
                    gloss_len,
                    gloss_idx,
                    total_glosses.max(1),
                    i as u32,
                    matched_gloss,
                ));
            }
        }

        let mut results = Vec::with_capacity(MAX_OFFLINE_EN_TO_ZH_RESULTS);
        let mut seen_chinese = HashSet::with_capacity(MAX_OFFLINE_EN_TO_ZH_RESULTS * 2);

        if sort_by_freq {
            if let Some(zf) = zh_freq {
                let mut scored: Vec<(u8, i32, u8, u16, u8, u16, u32, &str)> = matches
                    .into_iter()
                    .map(
                        |(tier, char_len, gloss_len, gloss_idx, total_glosses, idx, gloss)| {
                            let trad = self.entry_trad(&self.entries[idx as usize]);
                            let zh_score = zf.phrase_zipf_x10(trad);
                            let rank_score = en_to_zh_rank_score(
                                zh_score,
                                gloss_idx,
                                total_glosses,
                                char_len,
                            );
                            (
                                tier, rank_score, zh_score, gloss_idx, char_len, gloss_len, idx,
                                gloss,
                            )
                        },
                    )
                    .collect();

                scored.sort_unstable_by(|a, b| {
                    a.0.cmp(&b.0)
                        .then_with(|| b.1.cmp(&a.1))
                        .then_with(|| b.2.cmp(&a.2))
                        .then_with(|| a.3.cmp(&b.3))
                        .then_with(|| a.4.cmp(&b.4))
                        .then_with(|| a.5.cmp(&b.5))
                        .then_with(|| a.6.cmp(&b.6))
                });

                for (tier, _, zh_score, _, _, _, idx, matched_gloss) in scored {
                    let entry = &self.entries[idx as usize];
                    let trad = self.entry_trad(entry);
                    if !seen_chinese.insert(trad) {
                        continue;
                    }
                    let match_tier = match tier {
                        0 => 0,
                        1 | 2 => 1,
                        _ => 2,
                    };
                    results.push(Candidate {
                        text: trad.to_string(),
                        source_text: matched_gloss.to_string(),
                        pos: Some("詞典".to_string()),
                        source: "offline",
                        note: None,
                        freq_score: Some(zh_score),
                        freq_label: freq_label(zh_score),
                        freq_kind: Some("zh_zipf"),
                        match_tier,
                    });
                    if results.len() >= MAX_OFFLINE_EN_TO_ZH_RESULTS {
                        break;
                    }
                }
                return results;
            }
        }

        matches.sort_unstable_by_key(|&(tier, char_len, gloss_len, _, _, idx, _)| {
            (tier, char_len, gloss_len, idx)
        });

        for (tier, _, _, _, _, idx, matched_gloss) in matches {
            let entry = &self.entries[idx as usize];
            let trad = self.entry_trad(entry);
            if !seen_chinese.insert(trad) {
                continue;
            }
            let match_tier = match tier {
                0 => 0,
                1 | 2 => 1,
                _ => 2,
            };
            let (freq_score, freq_label_val, freq_kind) = match zh_freq {
                Some(zf) => {
                    let score = zf.phrase_zipf_x10(trad);
                    (Some(score), freq_label(score), Some("zh_zipf"))
                }
                None => (None, None, None),
            };
            results.push(Candidate {
                text: trad.to_string(),
                source_text: matched_gloss.to_string(),
                pos: Some("詞典".to_string()),
                source: "offline",
                note: None,
                freq_score,
                freq_label: freq_label_val,
                freq_kind,
                match_tier,
            });
            if results.len() >= MAX_OFFLINE_EN_TO_ZH_RESULTS {
                break;
            }
        }

        results
    }

    fn collect_entry_candidates(
        &self,
        entry: &Entry,
        match_tier: u8,
        freq: Option<&EnFreqTable>,
        seen_english: &mut HashSet<String>,
        out: &mut Vec<Candidate>,
    ) {
        let chinese = self.entry_trad(entry);
        let defs = self.entry_defs(entry);

        for raw_gloss in defs.split('|') {
            let english = raw_gloss.trim();
            if english.is_empty() {
                continue;
            }
            let key = english.to_ascii_lowercase();
            if !seen_english.insert(key) {
                continue;
            }
            let (freq_score, freq_label, freq_kind) = match freq {
                Some(table) => {
                    let score = table.phrase_zipf_x10(english);
                    (Some(score), freq_label(score), Some("en_zipf"))
                }
                None => (None, None, None),
            };
            out.push(Candidate {
                text: english.to_string(),
                source_text: chinese.to_string(),
                pos: Some("詞典".to_string()),
                source: "offline",
                note: None,
                freq_score,
                freq_label,
                freq_kind,
                match_tier,
            });
        }
    }
}

/// Combines Traditional Chinese corpus frequency with CC-CEDICT sense specificity so that
/// dedicated common translations (e.g. `銀行`, `跑步`, `電腦`) outrank rare single characters
/// and polysemous single characters with minor secondary glosses (e.g. `辦`, `持`, `儀`).
fn en_to_zh_rank_score(zh_score: u8, gloss_idx: u16, total_glosses: u16, char_len: u8) -> i32 {
    if zh_score == 0 {
        return -(gloss_idx.min(10) as i32) - (total_glosses.min(10) as i32);
    }
    let specificity_bonus: i32 = match total_glosses {
        1 => 4,
        2 => 2,
        3 => 0,
        n => -((n - 3).min(4) as i32),
    };
    let pos_penalty: i32 = match gloss_idx {
        0 => 0,
        1 => -1,
        2 => -2,
        n => -(n.min(6) as i32),
    };
    let polysemous_single_char_penalty: i32 = if char_len == 1 && total_glosses >= 3 {
        -4
    } else {
        0
    };
    zh_score as i32 + specificity_bonus + pos_penalty + polysemous_single_char_penalty
}

fn flush_sorted_group(group: &mut Vec<Candidate>, results: &mut Vec<Candidate>, rank_by_freq: bool) {
    if group.is_empty() {
        return;
    }
    if rank_by_freq {
        group.sort_by(|a, b| b.freq_score.unwrap_or(0).cmp(&a.freq_score.unwrap_or(0)));
    }
    let remaining = MAX_OFFLINE_RESULTS.saturating_sub(results.len());
    results.extend(group.drain(..).take(remaining));
}

#[inline]
fn starts_with_word(haystack_lower: &str, needle_lower: &str) -> bool {
    if !haystack_lower.starts_with(needle_lower) {
        return false;
    }
    match haystack_lower.as_bytes().get(needle_lower.len()) {
        None => true,
        Some(&b) => !b.is_ascii_alphanumeric(),
    }
}

fn contains_whole_word(haystack_lower: &str, needle_lower: &str) -> bool {
    let hb = haystack_lower.as_bytes();
    let nlen = needle_lower.len();
    if nlen == 0 || hb.len() < nlen {
        return false;
    }

    let mut offset = 0;
    while let Some(pos) = haystack_lower[offset..].find(needle_lower) {
        let start = offset + pos;
        let end = start + nlen;
        let left_ok = start == 0 || !hb[start - 1].is_ascii_alphanumeric();
        let right_ok = end == hb.len() || !hb[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
        while offset < hb.len() && !haystack_lower.is_char_boundary(offset) {
            offset += 1;
        }
    }
    false
}

#[inline]
fn insert_index(map: &mut HashMap<u64, Vec<u32>>, hash: u64, idx: u32) {
    match map.get_mut(&hash) {
        Some(vec) => vec.push(idx),
        None => {
            let mut vec = Vec::with_capacity(1);
            vec.push(idx);
            map.insert(hash, vec);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn detects_bidirectional_query_directions() {
        assert_eq!(detect_direction("電腦"), TranslationDirection::ZhToEn);
        assert_eq!(detect_direction("AI 模型"), TranslationDirection::ZhToEn);
        assert_eq!(detect_direction("computer"), TranslationDirection::EnToZh);
        assert_eq!(
            detect_direction("take it for granted"),
            TranslationDirection::EnToZh
        );
        assert_eq!(detect_direction("123"), TranslationDirection::ZhToEn);
    }

    #[test]
    fn loads_embedded_dictionary_and_finds_core_traditional_words() {
        let dict = CedictDict::load().expect("embedded cedict_compact.tsv.gz should load");
        assert!(dict.len() > 100_000, "expected >100k entries, got {}", dict.len());

        for (query, expected_sub) in [
            ("電腦", "computer"),
            ("軟體", "software"),
            ("忘記", "forget"),
            ("效率", "efficiency"),
            ("蘋果", "apple"),
        ] {
            let results = dict.search(query);
            assert!(
                !results.is_empty(),
                "expected results for query {query}"
            );
            assert_eq!(results[0].source, "offline");
            assert_eq!(results[0].pos.as_deref(), Some("詞典"));
            assert!(
                results
                    .iter()
                    .any(|c| c.text.to_ascii_lowercase().contains(expected_sub)),
                "expected '{expected_sub}' in results for {query}: {results:?}"
            );
        }
    }

    #[test]
    fn loads_embedded_dictionary_and_finds_reverse_english_to_chinese() {
        let dict = CedictDict::load().expect("embedded cedict_compact.tsv.gz should load");

        for (query, expected_candidates) in [
            ("computer", &["電腦", "計算機"][..]),
            ("forget", &["忘記", "忘"][..]),
            ("apple", &["蘋果"][..]),
            ("efficiency", &["效率"][..]),
            ("software", &["軟體", "軟件"][..]),
        ] {
            let results = dict.search(query);
            assert!(
                !results.is_empty(),
                "expected reverse results for English query {query}"
            );
            assert_eq!(results[0].source, "offline");
            assert!(
                results
                    .iter()
                    .any(|c| expected_candidates.contains(&c.text.as_str())),
                "expected one of {expected_candidates:?} in reverse results for {query}: {results:?}"
            );
        }
    }

    #[test]
    fn handles_empty_and_whitespace_queries() {
        let tsv = "電腦\t电脑\tcomputer\n";
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();
        assert!(dict.search("").is_empty());
        assert!(dict.search("   \t\n ").is_empty());
    }

    #[test]
    fn ranks_exact_then_shortest_prefix_then_shortest_substring() {
        let tsv = "\
個人電腦\t个人电脑\tpersonal computer
電腦遊戲\t电脑游戏\tcomputer game
筆記型電腦\t笔记本电脑\tlaptop
電腦\t电脑\tcomputer
電腦桌\t电脑桌\tcomputer desk
";
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();
        let results = dict.search("電腦");

        let chinese_order: Vec<&str> = results.iter().map(|c| c.source_text.as_str()).collect();
        assert_eq!(
            chinese_order,
            vec!["電腦", "電腦桌", "電腦遊戲", "個人電腦", "筆記型電腦"]
        );
    }

    #[test]
    fn ranks_english_to_chinese_by_tier_and_dedups_traditional_chinese() {
        let tsv = "\
個人電腦\t个人电脑\tpersonal computer
電腦\t电脑\tcomputer|electronic brain
電腦\t电脑\tcomputer
電腦化\t电脑化\tcomputerize
電腦桌\t电脑桌\tcomputer desk
";
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();
        let results = dict.search("computer");

        let zh_order: Vec<&str> = results.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(
            zh_order,
            vec!["電腦", "電腦桌", "個人電腦", "電腦化"]
        );
        assert_eq!(results[0].source_text, "computer");
    }

    #[test]
    fn handles_to_verb_prefix_in_english_to_chinese() {
        let tsv = "\
忘記\t忘记\tto forget
遺忘\t遗忘\tto forget (completely)
";
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();
        let results = dict.search("forget");

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].text, "忘記");
        assert_eq!(results[0].source_text, "to forget");
        assert_eq!(results[1].text, "遺忘");
    }

    #[test]
    fn deduplicates_case_insensitively_and_caps_at_twelve() {
        let tsv = "\
蘋果\t苹果\tapple|Apple|APPLE|fruit|orb|pome|malus|red fruit|tree fruit|orchard fruit|cider fruit|sweet fruit|crisp fruit|snack|pie filling
";
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();
        let results = dict.search("蘋果");

        assert_eq!(results.len(), 12);
        assert_eq!(results[0].text, "apple");
        assert_eq!(results[1].text, "fruit");
    }

    #[test]
    fn supports_simplified_exact_and_prefix_queries() {
        let tsv = "電腦\t电脑\tcomputer\n軟體\t软体\tsoftware\n";
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();

        let exact = dict.search("电脑");
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].source_text, "電腦");
        assert_eq!(exact[0].text, "computer");

        let prefix = dict.search("软");
        assert_eq!(prefix.len(), 1);
        assert_eq!(prefix[0].source_text, "軟體");
        assert_eq!(prefix[0].text, "software");
    }

    #[test]
    fn sorts_exact_matches_before_capping_at_twelve_when_sort_by_freq_enabled() {
        let tsv = "\
測試\t测试\tglossone|glosstwo|glossthree|glossfour|glossfive|glosssix|glossseven|glosseight|glossnine|glossten|glosseleven|glosstwelve|glossthirteen|computer
";
        let freq_tsv = "computer\t56\nglossone\t20\n";
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();
        let freq = EnFreqTable::from_tsv_reader(Cursor::new(freq_tsv)).unwrap();

        let sorted = dict.search_with_freq("測試", Some(&freq), None, true);
        assert_eq!(sorted.len(), 12);
        assert_eq!(sorted[0].text, "computer");
        assert_eq!(sorted[0].freq_score, Some(56));
        assert_eq!(sorted[0].freq_label, Some("極常用"));
        assert_eq!(sorted[0].freq_kind, Some("en_zipf"));
        assert_eq!(sorted[0].match_tier, 0);
        assert_eq!(sorted[1].text, "glossone");
        assert_eq!(sorted[1].freq_score, Some(20));
        assert_eq!(sorted[1].freq_label, Some("罕見"));
        assert_eq!(sorted[1].freq_kind, Some("en_zipf"));

        let unsorted = dict.search_with_freq("測試", Some(&freq), None, false);
        assert_eq!(unsorted.len(), 12);
        assert_eq!(unsorted[0].text, "glossone");
        assert_eq!(unsorted[0].freq_score, Some(20));
        assert!(unsorted.iter().all(|c| c.text != "computer"));
    }

    #[test]
    fn en_to_zh_sets_match_tier_and_clears_freq_fields_when_no_zh_freq() {
        let tsv = "\
電腦\t电脑\tcomputer
電腦桌\t电脑桌\tcomputer desk
電腦化\t电脑化\tcomputerize
";
        let freq = EnFreqTable::from_tsv_reader(Cursor::new("computer\t56\n")).unwrap();
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();

        let results = dict.search_with_freq("computer", Some(&freq), None, true);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].text, "電腦");
        assert_eq!(results[0].match_tier, 0);
        assert_eq!(results[0].freq_score, None);
        assert_eq!(results[0].freq_label, None);
        assert_eq!(results[0].freq_kind, None);

        assert_eq!(results[1].text, "電腦桌");
        assert_eq!(results[1].match_tier, 1);
        assert_eq!(results[1].freq_score, None);

        assert_eq!(results[2].text, "電腦化");
        assert_eq!(results[2].match_tier, 2);
        assert_eq!(results[2].freq_score, None);
    }

    #[test]
    fn en_to_zh_ranks_by_zh_freq_and_sense_specificity_and_respects_sort_toggle() {
        let tsv = "\
渚\t渚\tbank|islet
堤岸\t堤岸\tbank|levee|embankment
岸\t岸\tbank|coast|beach
銀行\t银行\tbank
辦\t办\tto run|office|to manage
持\t持\tto run|to hold|to grasp
奔跑\t奔跑\tto run
跑步\t跑步\tto jog|to run
執行\t执行\tto run|to execute
蹽\t蹽\tto run|to stride
";
        let zh_freq_tsv = "\
銀行\t53
岸\t40
堤岸\t28
辦\t53
持\t45
執行\t53
跑步\t49
奔跑\t48
";
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();
        let zh_freq = ZhFreqTable::from_tsv_reader(Cursor::new(zh_freq_tsv)).unwrap();

        // bank: 銀行 must outrank 岸, 堤岸, 渚
        let bank_sorted = dict.search_with_freq("bank", None, Some(&zh_freq), true);
        assert_eq!(bank_sorted[0].text, "銀行");
        assert_eq!(bank_sorted[0].freq_score, Some(53));
        assert_eq!(bank_sorted[0].freq_label, Some("極常用"));
        assert_eq!(bank_sorted[0].freq_kind, Some("zh_zipf"));
        assert_eq!(bank_sorted.last().unwrap().text, "渚");
        assert_eq!(bank_sorted.last().unwrap().freq_score, Some(0));

        // run: 執行 / 奔跑 / 跑步 should outrank polysemous single chars 辦 / 持 and rare 蹽
        let run_sorted = dict.search_with_freq("run", None, Some(&zh_freq), true);
        let run_order: Vec<&str> = run_sorted.iter().map(|c| c.text.as_str()).collect();
        let pos_of = |w: &str| run_order.iter().position(|&x| x == w).unwrap();
        assert!(pos_of("執行") < pos_of("辦"), "expected 執行 before 辦: {run_order:?}");
        assert!(pos_of("奔跑") < pos_of("辦"), "expected 奔跑 before 辦: {run_order:?}");
        assert!(pos_of("跑步") < pos_of("持"), "expected 跑步 before 持: {run_order:?}");
        assert_eq!(run_sorted.last().unwrap().text, "蹽");

        // sort_by_freq = false preserves original (tier, char_len, gloss_len, idx) order while keeping badges
        let bank_unsorted = dict.search_with_freq("bank", None, Some(&zh_freq), false);
        assert_eq!(bank_unsorted[0].text, "渚");
        assert_eq!(bank_unsorted[0].freq_kind, Some("zh_zipf"));
        assert_eq!(bank_unsorted[0].freq_score, Some(0));
        assert!(bank_unsorted
            .iter()
            .any(|c| c.text == "銀行" && c.freq_score == Some(53)));
    }

    #[test]
    fn en_to_zh_allows_up_to_twenty_four_results() {
        let mut tsv = String::new();
        for i in 0..30u32 {
            // Distinct 2-char CJK words all matching "sample"
            let c1 = char::from_u32(0x4E00 + i).unwrap();
            let c2 = char::from_u32(0x4E50 + i).unwrap();
            tsv.push_str(&format!("{c1}{c2}\t{c1}{c2}\tsample\n"));
        }
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();
        let results = dict.search("sample");
        assert_eq!(results.len(), 24);
    }

    #[test]
    fn embedded_cedict_and_freq_table_rank_common_words_first() {
        let dict = CedictDict::load().expect("embedded cedict_compact.tsv.gz should load");
        let freq = EnFreqTable::load().expect("embedded en_freq_top60k.tsv.gz should load");

        for (query, expected_common) in [
            ("電腦", "computer"),
            ("重要", "important"),
            ("忘記", "forget"),
            ("效率", "efficiency"),
            ("開始", "start"),
        ] {
            let sorted = dict.search_with_freq(query, Some(&freq), None, true);
            assert!(!sorted.is_empty(), "expected sorted results for {query}");
            assert!(
                sorted
                    .iter()
                    .all(|c| c.freq_score.is_some() && c.freq_kind == Some("en_zipf")),
                "expected freq_score and en_zipf populated for all Zh->En results of {query}"
            );

            // Verify monotonic non-increasing freq_score within each (match_tier, source char_len) group
            for win in sorted.windows(2) {
                let a = &win[0];
                let b = &win[1];
                let a_len = a.source_text.chars().count();
                let b_len = b.source_text.chars().count();
                if a.match_tier == b.match_tier && (a.match_tier == 0 || a_len == b_len) {
                    assert!(
                        a.freq_score.unwrap_or(0) >= b.freq_score.unwrap_or(0),
                        "expected descending freq_score in same group for {query}: {a:?} vs {b:?}"
                    );
                }
            }

            let top_texts: Vec<String> = sorted
                .iter()
                .take(3)
                .map(|c| c.text.to_ascii_lowercase())
                .collect();
            assert!(
                top_texts.iter().any(|t| t.contains(expected_common)),
                "expected '{expected_common}' in top 3 for {query}, got {top_texts:?}"
            );

            // sort_by_freq = false must preserve original dictionary order while still attaching scores
            let unsorted = dict.search_with_freq(query, Some(&freq), None, false);
            let baseline = dict.search(query);
            assert_eq!(
                unsorted.iter().map(|c| &c.text).collect::<Vec<_>>(),
                baseline.iter().map(|c| &c.text).collect::<Vec<_>>()
            );
            assert!(unsorted.iter().all(|c| c.freq_score.is_some()));
        }
    }

    #[test]
    fn embedded_cedict_and_zh_freq_rank_common_en_to_zh_translations_first() {
        let dict = CedictDict::load().expect("embedded cedict_compact.tsv.gz should load");
        let zh_freq = ZhFreqTable::load().expect("embedded zh_freq_top60k.tsv.gz should load");

        let bank = dict.search_with_freq("bank", None, Some(&zh_freq), true);
        assert_eq!(bank[0].text, "銀行", "expected 銀行 first for bank: {:?}", &bank[..bank.len().min(6)]);
        assert_eq!(bank[0].freq_kind, Some("zh_zipf"));

        let computer = dict.search_with_freq("computer", None, Some(&zh_freq), true);
        assert_eq!(computer[0].text, "電腦", "expected 電腦 first for computer: {:?}", &computer[..computer.len().min(6)]);

        let run = dict.search_with_freq("run", None, Some(&zh_freq), true);
        let run_top5: Vec<&str> = run.iter().take(5).map(|c| c.text.as_str()).collect();
        assert!(
            run_top5.contains(&"執行")
                && run_top5.contains(&"經營")
                && run_top5.contains(&"運行")
                && (run_top5.contains(&"奔跑") || run_top5.contains(&"跑步")),
            "expected core run senses in top 5, got {run_top5:?}"
        );

        let light = dict.search_with_freq("light", None, Some(&zh_freq), true);
        let light_top8: Vec<&str> = light.iter().take(8).map(|c| c.text.as_str()).collect();
        assert!(
            light_top8.contains(&"光明") || light_top8.contains(&"光線") || light_top8.contains(&"光"),
            "expected core light senses in top 8, got {light_top8:?}"
        );
        assert!(
            !light_top8.contains(&"佡") && !light_top8.contains(&"僄") && !light_top8.contains(&"烺"),
            "rare characters must not appear in top 8 for light: {light_top8:?}"
        );

        let present = dict.search_with_freq("present", None, Some(&zh_freq), true);
        let present_top5: Vec<&str> = present.iter().take(5).map(|c| c.text.as_str()).collect();
        assert!(
            present_top5.contains(&"介紹")
                && present_top5.contains(&"出席")
                && present_top5.contains(&"禮物"),
            "expected core present senses in top 5, got {present_top5:?}"
        );

        // Verify sort_by_freq = false preserves raw dictionary order while still attaching zh_zipf scores
        let bank_unsorted = dict.search_with_freq("bank", None, Some(&zh_freq), false);
        let bank_raw = dict.search("bank");
        assert_eq!(
            bank_unsorted.iter().map(|c| &c.text).collect::<Vec<_>>(),
            bank_raw.iter().map(|c| &c.text).collect::<Vec<_>>()
        );
        assert!(bank_unsorted
            .iter()
            .all(|c| c.freq_score.is_some() && c.freq_kind == Some("zh_zipf")));
    }

    #[test]
    fn to_simplified_fallback_uses_whole_word_and_char_by_char_composition() {
        let tsv = "\
銀行\t银行\tbank
軟\t软\tsoft
體\t体\tbody
彈\t弹\tspring
簧\t簧\treed
";
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();

        // Direct whole-word hit
        assert_eq!(dict.to_simplified_fallback("銀行").as_deref(), Some("银行"));
        // Char-by-char composition when compound is absent
        assert_eq!(dict.to_simplified_fallback("軟體").as_deref(), Some("软体"));
        assert_eq!(dict.to_simplified_fallback("彈簧").as_deref(), Some("弹簧"));
        // Unchanged / ASCII returns None on fallback
        assert_eq!(dict.to_simplified_fallback("abc"), None);
        assert_eq!(dict.to_simplified_fallback("  "), None);
    }
}
