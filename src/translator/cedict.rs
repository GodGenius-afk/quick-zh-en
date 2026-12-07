use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};

use flate2::read::GzDecoder;

use super::freq::{freq_label, EnFreqTable};

const CEDICT_GZ: &[u8] = include_bytes!("../../assets/cedict_compact.tsv.gz");
const MAX_OFFLINE_RESULTS: usize = 12;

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
    pub freq_score: Option<u8>, // Zipf * 10 (0..=80) for English outputs; None for En->Zh
    pub freq_label: Option<&'static str>, // "極常用" | "常用" | "一般" | "罕見"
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

    /// Searches CC-CEDICT automatically choosing Zh->En or En->Zh based on query text.
    #[allow(dead_code)]
    pub fn search(&self, query: &str) -> Vec<Candidate> {
        self.search_with_freq(query, None, false)
    }

    /// Searches CC-CEDICT with optional English corpus frequency annotation and ranking.
    pub fn search_with_freq(
        &self,
        query: &str,
        freq: Option<&EnFreqTable>,
        sort_by_freq: bool,
    ) -> Vec<Candidate> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }

        match detect_direction(q) {
            TranslationDirection::ZhToEn => self.search_zh_to_en(q, freq, sort_by_freq),
            TranslationDirection::EnToZh => self.search_en_to_zh(q),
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

    fn search_en_to_zh(&self, q: &str) -> Vec<Candidate> {
        let q_lower = q.to_ascii_lowercase();
        let q_len = q_lower.len();
        let mut matches: Vec<(u8, u8, u16, u32, &str)> = Vec::new();
        let mut g_lower = String::with_capacity(64);

        for (i, entry) in self.entries.iter().enumerate() {
            let defs = self.entry_defs(entry);
            let mut best: Option<(u8, u16, &str)> = None;

            for raw_gloss in defs.split('|') {
                let gloss = raw_gloss.trim();
                if gloss.is_empty() {
                    continue;
                }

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
                    Some((best_tier, best_len, _))
                        if (tier, gloss_len) >= (best_tier, best_len) => {}
                    _ => {
                        best = Some((tier, gloss_len, gloss));
                    }
                }
            }

            if let Some((tier, gloss_len, matched_gloss)) = best {
                matches.push((tier, entry.char_len, gloss_len, i as u32, matched_gloss));
            }
        }

        matches.sort_unstable_by_key(|&(tier, char_len, gloss_len, idx, _)| {
            (tier, char_len, gloss_len, idx)
        });

        let mut results = Vec::with_capacity(MAX_OFFLINE_RESULTS);
        let mut seen_chinese = HashSet::with_capacity(MAX_OFFLINE_RESULTS * 2);

        for (tier, _, _, idx, matched_gloss) in matches {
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
                freq_score: None,
                freq_label: None,
                match_tier,
            });
            if results.len() >= MAX_OFFLINE_RESULTS {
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
            let (freq_score, freq_label) = match freq {
                Some(table) => {
                    let score = table.phrase_zipf_x10(english);
                    (Some(score), freq_label(score))
                }
                None => (None, None),
            };
            out.push(Candidate {
                text: english.to_string(),
                source_text: chinese.to_string(),
                pos: Some("詞典".to_string()),
                source: "offline",
                note: None,
                freq_score,
                freq_label,
                match_tier,
            });
        }
    }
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

        let sorted = dict.search_with_freq("測試", Some(&freq), true);
        assert_eq!(sorted.len(), 12);
        assert_eq!(sorted[0].text, "computer");
        assert_eq!(sorted[0].freq_score, Some(56));
        assert_eq!(sorted[0].freq_label, Some("極常用"));
        assert_eq!(sorted[0].match_tier, 0);
        assert_eq!(sorted[1].text, "glossone");
        assert_eq!(sorted[1].freq_score, Some(20));
        assert_eq!(sorted[1].freq_label, Some("罕見"));

        let unsorted = dict.search_with_freq("測試", Some(&freq), false);
        assert_eq!(unsorted.len(), 12);
        assert_eq!(unsorted[0].text, "glossone");
        assert_eq!(unsorted[0].freq_score, Some(20));
        assert!(unsorted.iter().all(|c| c.text != "computer"));
    }

    #[test]
    fn en_to_zh_sets_match_tier_and_clears_freq_fields() {
        let tsv = "\
電腦\t电脑\tcomputer
電腦桌\t电脑桌\tcomputer desk
電腦化\t电脑化\tcomputerize
";
        let freq = EnFreqTable::from_tsv_reader(Cursor::new("computer\t56\n")).unwrap();
        let dict = CedictDict::from_tsv_reader(Cursor::new(tsv)).unwrap();

        let results = dict.search_with_freq("computer", Some(&freq), true);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].text, "電腦");
        assert_eq!(results[0].match_tier, 0);
        assert_eq!(results[0].freq_score, None);
        assert_eq!(results[0].freq_label, None);

        assert_eq!(results[1].text, "電腦桌");
        assert_eq!(results[1].match_tier, 1);
        assert_eq!(results[1].freq_score, None);

        assert_eq!(results[2].text, "電腦化");
        assert_eq!(results[2].match_tier, 2);
        assert_eq!(results[2].freq_score, None);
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
            let sorted = dict.search_with_freq(query, Some(&freq), true);
            assert!(!sorted.is_empty(), "expected sorted results for {query}");
            assert!(
                sorted.iter().all(|c| c.freq_score.is_some()),
                "expected freq_score populated for all Zh->En results of {query}"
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
            let unsorted = dict.search_with_freq(query, Some(&freq), false);
            let baseline = dict.search(query);
            assert_eq!(
                unsorted.iter().map(|c| &c.text).collect::<Vec<_>>(),
                baseline.iter().map(|c| &c.text).collect::<Vec<_>>()
            );
            assert!(unsorted.iter().all(|c| c.freq_score.is_some()));
        }
    }
}
