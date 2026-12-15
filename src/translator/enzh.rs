use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};

use flate2::read::GzDecoder;

use super::cedict::Candidate;
use super::freq::freq_label;

const ENZH_GZ: &[u8] = include_bytes!("../../assets/enzh_compact.tsv.gz");
const MAX_ENZH_RESULTS: usize = 24;
const MAX_PREFIX_RESULTS: usize = 12;
const MAX_SENSES_PER_PREFIX_ENTRY: usize = 3;

const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;

const LEMMA_FLAG: u32 = 1 << 31;
const COLLISION_SENTINEL: u32 = u32::MAX;
const MAX_INDEXABLE_LEN: usize = (1 << 31) - 2;

#[derive(Clone, Copy, Debug)]
struct EnEntry {
    word_off: u32,
    senses_off: u32,
    word_len: u16,
    senses_len: u16,
}

#[derive(Clone, Copy, Debug)]
struct Inflection {
    form_off: u32,
    lemma_idx: u32,
    form_len: u16,
}

/// Flat-arena memory-optimized offline En->Zh multi-source dictionary with O(1) exact and
/// lemmatization lookup, designed for Strategy A lazy loading and idle unloading.
pub struct EnZhDict {
    arena: String,
    entries: Vec<EnEntry>,
    inflections: Vec<Inflection>,
    index: HashMap<u64, u32>,
    collisions: HashMap<u64, Vec<u32>>,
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

#[inline]
fn map_pos_code(code: &str) -> &'static str {
    match code {
        "n" => "名詞",
        "v" => "動詞",
        "a" => "形容詞",
        "r" => "副詞",
        "p" => "介詞",
        "c" => "連接詞",
        "d" => "代名詞",
        "i" => "感嘆詞",
        "u" => "數詞",
        "x" => "詞典",
        _ => "詞典",
    }
}

#[inline]
fn is_specific_pos(pos: Option<&str>) -> bool {
    matches!(pos, Some(p) if !p.is_empty() && p != "詞典" && p != "線上翻譯")
}

fn insert_tag(
    index: &mut HashMap<u64, u32>,
    collisions: &mut HashMap<u64, Vec<u32>>,
    hash: u64,
    tag: u32,
) {
    match index.get_mut(&hash) {
        None => {
            index.insert(hash, tag);
        }
        Some(slot) => {
            if *slot == COLLISION_SENTINEL {
                let bucket = collisions.entry(hash).or_default();
                if !bucket.contains(&tag) {
                    bucket.push(tag);
                }
            } else if *slot != tag {
                let prev = *slot;
                *slot = COLLISION_SENTINEL;
                collisions.insert(hash, vec![prev, tag]);
            }
        }
    }
}

fn to_ascii_lower_cow<'a>(s: &'a str, scratch: &'a mut String) -> &'a str {
    if !s.bytes().any(|b| b.is_ascii_uppercase()) {
        return s;
    }
    scratch.clear();
    scratch.push_str(s);
    scratch.make_ascii_lowercase();
    scratch.as_str()
}

fn push_inflection(
    arena: &mut String,
    inflections: &mut Vec<Inflection>,
    index: &mut HashMap<u64, u32>,
    collisions: &mut HashMap<u64, Vec<u32>>,
    infl_lower: &str,
    lemma_idx: u32,
) -> Result<(), String> {
    if arena.len().saturating_add(infl_lower.len()) > u32::MAX as usize {
        return Err("EnZhDict arena exceeded 4 GiB limit".to_string());
    }
    if inflections.len() >= MAX_INDEXABLE_LEN {
        return Err("EnZhDict inflection count exceeded u31 limit".to_string());
    }

    let form_off = arena.len() as u32;
    let form_len = infl_lower.len() as u16;
    arena.push_str(infl_lower);

    let infl_idx = inflections.len() as u32;
    inflections.push(Inflection {
        form_off,
        lemma_idx,
        form_len,
    });

    let hash = fnv1a64(infl_lower.as_bytes());
    insert_tag(index, collisions, hash, infl_idx | LEMMA_FLAG);
    Ok(())
}

impl EnZhDict {
    /// Decompresses and indexes the embedded `assets/enzh_compact.tsv.gz` archive.
    pub fn load() -> Result<Self, String> {
        let decoder = GzDecoder::new(ENZH_GZ);
        let reader = BufReader::with_capacity(64 * 1024, decoder);
        Self::from_tsv_reader(reader)
    }

    /// Parses an En->Zh TSV stream (`word\tpos:zh:score|...` and `@inflected\tlemma`) into
    /// a flat-arena dictionary.
    pub fn from_tsv_reader<R: BufRead>(mut reader: R) -> Result<Self, String> {
        let mut arena = String::with_capacity(6 * 1024 * 1024);
        let mut entries = Vec::with_capacity(70_000);
        let mut inflections = Vec::with_capacity(50_000);
        let mut index: HashMap<u64, u32> = HashMap::with_capacity(120_000);
        let mut collisions: HashMap<u64, Vec<u32>> = HashMap::new();
        let mut pending_lemmas: Vec<(String, String)> = Vec::new();

        let mut line = String::with_capacity(256);
        let mut scratch_a = String::with_capacity(64);
        let mut scratch_b = String::with_capacity(64);

        loop {
            line.clear();
            let bytes_read = reader
                .read_line(&mut line)
                .map_err(|e| format!("Failed to read EnZhDict stream: {e}"))?;
            if bytes_read == 0 {
                break;
            }

            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            if trimmed.is_empty() {
                continue;
            }

            let mut cols = trimmed.splitn(2, '\t');
            let (Some(col1), Some(col2)) = (cols.next(), cols.next()) else {
                continue;
            };
            let col1 = col1.trim();
            let col2 = col2.trim();
            if col1.is_empty() || col2.is_empty() {
                continue;
            }

            if let Some(raw_infl) = col1.strip_prefix('@') {
                let infl_raw = raw_infl.trim();
                if infl_raw.is_empty() || infl_raw.len() > u16::MAX as usize {
                    continue;
                }
                let infl_lower = to_ascii_lower_cow(infl_raw, &mut scratch_a);
                let lemma_lower = to_ascii_lower_cow(col2, &mut scratch_b);
                if infl_lower == lemma_lower {
                    continue;
                }
                if let Some(lemma_idx) =
                    lookup_direct_entry_raw(&arena, &entries, &index, &collisions, lemma_lower)
                {
                    push_inflection(
                        &mut arena,
                        &mut inflections,
                        &mut index,
                        &mut collisions,
                        infl_lower,
                        lemma_idx,
                    )?;
                } else {
                    pending_lemmas.push((infl_lower.to_string(), lemma_lower.to_string()));
                }
                continue;
            }

            let word_lower = to_ascii_lower_cow(col1, &mut scratch_a);
            if word_lower.len() > u16::MAX as usize || col2.len() > u16::MAX as usize {
                continue;
            }
            if arena
                .len()
                .saturating_add(word_lower.len())
                .saturating_add(col2.len())
                > u32::MAX as usize
            {
                return Err("EnZhDict arena exceeded 4 GiB limit".to_string());
            }
            if entries.len() >= MAX_INDEXABLE_LEN {
                return Err("EnZhDict entry count exceeded u31 limit".to_string());
            }

            let word_off = arena.len() as u32;
            let word_len = word_lower.len() as u16;
            arena.push_str(word_lower);

            let senses_off = arena.len() as u32;
            let senses_len = col2.len() as u16;
            arena.push_str(col2);

            let idx = entries.len() as u32;
            entries.push(EnEntry {
                word_off,
                senses_off,
                word_len,
                senses_len,
            });

            let hash = fnv1a64(word_lower.as_bytes());
            insert_tag(&mut index, &mut collisions, hash, idx);
        }

        // Resolve any forward-referenced `@inflected -> lemma` lines that appeared before their headword.
        for (infl_lower, lemma_lower) in pending_lemmas {
            let Some(lemma_idx) =
                lookup_direct_entry_raw(&arena, &entries, &index, &collisions, &lemma_lower)
            else {
                continue;
            };
            push_inflection(
                &mut arena,
                &mut inflections,
                &mut index,
                &mut collisions,
                &infl_lower,
                lemma_idx,
            )?;
        }

        arena.shrink_to_fit();
        entries.shrink_to_fit();
        inflections.shrink_to_fit();
        index.shrink_to_fit();
        collisions.shrink_to_fit();

        Ok(Self {
            arena,
            entries,
            inflections,
            index,
            collisions,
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

    #[allow(dead_code)]
    pub fn inflection_len(&self) -> usize {
        self.inflections.len()
    }

    #[inline]
    fn slice(&self, off: u32, len: u16) -> &str {
        let start = off as usize;
        let end = start + len as usize;
        &self.arena[start..end]
    }

    #[inline]
    fn entry_word(&self, e: &EnEntry) -> &str {
        self.slice(e.word_off, e.word_len)
    }

    #[inline]
    fn entry_senses(&self, e: &EnEntry) -> &str {
        self.slice(e.senses_off, e.senses_len)
    }

    #[inline]
    fn infl_form(&self, infl: &Inflection) -> &str {
        self.slice(infl.form_off, infl.form_len)
    }

    fn lookup_direct_entry(&self, word_lower: &str) -> Option<u32> {
        lookup_direct_entry_raw(
            &self.arena,
            &self.entries,
            &self.index,
            &self.collisions,
            word_lower,
        )
    }

    /// Searches the offline En->Zh dictionary by exact headword, `@inflected` lemmatization,
    /// lightweight ASCII suffix fallback, and finally fast prefix matching (for queries >= 3 chars).
    pub fn search(&self, query: &str, sort_by_freq: bool) -> Vec<Candidate> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let q_lower = q.to_ascii_lowercase();

        // 1) O(1) lookup for exact headword and `@inflected` table
        let mut direct_entries: Vec<u32> = Vec::new();
        let mut lemma_entries: Vec<u32> = Vec::new();

        let hash = fnv1a64(q_lower.as_bytes());
        if let Some(&slot) = self.index.get(&hash) {
            if slot == COLLISION_SENTINEL {
                if let Some(bucket) = self.collisions.get(&hash) {
                    for &tag in bucket {
                        self.classify_tag(tag, &q_lower, &mut direct_entries, &mut lemma_entries);
                    }
                }
            } else {
                self.classify_tag(slot, &q_lower, &mut direct_entries, &mut lemma_entries);
            }
        }

        if !direct_entries.is_empty() || !lemma_entries.is_empty() {
            let mut results: Vec<Candidate> = Vec::with_capacity(MAX_ENZH_RESULTS);
            let mut seen_idx: HashMap<String, usize> = HashMap::with_capacity(MAX_ENZH_RESULTS * 2);

            for idx in direct_entries {
                let entry = &self.entries[idx as usize];
                let source_text = self.entry_word(entry).to_string();
                self.append_entry_senses(entry, &source_text, 0, &mut seen_idx, &mut results);
            }
            for idx in lemma_entries {
                let entry = &self.entries[idx as usize];
                let lemma_word = self.entry_word(entry);
                let source_text = format!("{q_lower} → {lemma_word}");
                self.append_entry_senses(entry, &source_text, 0, &mut seen_idx, &mut results);
            }

            if sort_by_freq && results.len() > 1 {
                results.sort_by(|a, b| b.freq_score.unwrap_or(0).cmp(&a.freq_score.unwrap_or(0)));
            }
            results.truncate(MAX_ENZH_RESULTS);
            return results;
        }

        // 2) Lightweight ASCII suffix lemmatization fallback
        if q_lower.len() >= 4 && q_lower.bytes().all(|b| b.is_ascii_alphabetic()) {
            if let Some(lemma_idx) = self.lookup_suffix_fallback(&q_lower) {
                let entry = &self.entries[lemma_idx as usize];
                let lemma_word = self.entry_word(entry);
                let source_text = format!("{q_lower} → {lemma_word}");
                let mut results = Vec::with_capacity(MAX_ENZH_RESULTS);
                let mut seen_idx = HashMap::with_capacity(MAX_ENZH_RESULTS * 2);
                self.append_entry_senses(entry, &source_text, 0, &mut seen_idx, &mut results);

                if sort_by_freq && results.len() > 1 {
                    results.sort_by(|a, b| b.freq_score.unwrap_or(0).cmp(&a.freq_score.unwrap_or(0)));
                }
                results.truncate(MAX_ENZH_RESULTS);
                return results;
            }
        }

        // 3) Fast prefix fallback for queries with length >= 3
        if q_lower.len() >= 3 {
            return self.search_prefix(&q_lower, sort_by_freq);
        }

        Vec::new()
    }

    fn classify_tag(
        &self,
        tag: u32,
        q_lower: &str,
        direct_entries: &mut Vec<u32>,
        lemma_entries: &mut Vec<u32>,
    ) {
        if (tag & LEMMA_FLAG) == 0 {
            let idx = tag;
            if let Some(entry) = self.entries.get(idx as usize) {
                if self.entry_word(entry) == q_lower && !direct_entries.contains(&idx) {
                    direct_entries.push(idx);
                }
            }
        } else {
            let infl_idx = tag & !LEMMA_FLAG;
            if let Some(infl) = self.inflections.get(infl_idx as usize) {
                if self.infl_form(infl) == q_lower && !lemma_entries.contains(&infl.lemma_idx) {
                    lemma_entries.push(infl.lemma_idx);
                }
            }
        }
    }

    fn lookup_suffix_fallback(&self, w: &str) -> Option<u32> {
        let len = w.len();
        let bytes = w.as_bytes();

        // -ies -> -y (e.g. studies -> study)
        if len >= 5 && w.ends_with("ies") {
            let stem = format!("{}y", &w[..len - 3]);
            if let Some(idx) = self.lookup_direct_entry(&stem) {
                return Some(idx);
            }
        }

        // -s / -es (e.g. makes -> make, books -> book, boxes -> box)
        if len >= 4 && w.ends_with('s') && !w.ends_with("ss") {
            if let Some(idx) = self.lookup_direct_entry(&w[..len - 1]) {
                return Some(idx);
            }
        }
        if len >= 5 && w.ends_with("es") {
            if let Some(idx) = self.lookup_direct_entry(&w[..len - 2]) {
                return Some(idx);
            }
        }

        // -ied -> -y, -ed -> -e / bare / undoubled consonant
        if len >= 5 && w.ends_with("ied") {
            let stem = format!("{}y", &w[..len - 3]);
            if let Some(idx) = self.lookup_direct_entry(&stem) {
                return Some(idx);
            }
        }
        if len >= 4 && w.ends_with("ed") {
            // e.g. charged -> charge
            if let Some(idx) = self.lookup_direct_entry(&w[..len - 1]) {
                return Some(idx);
            }
            if len >= 5 {
                let base = &w[..len - 2];
                if let Some(idx) = self.lookup_direct_entry(base) {
                    return Some(idx);
                }
                // e.g. stopped -> stop
                if base.len() >= 4 && bytes[len - 3] == bytes[len - 4] {
                    if let Some(idx) = self.lookup_direct_entry(&w[..len - 3]) {
                        return Some(idx);
                    }
                }
            }
        }

        // -ing -> bare / +e / undoubled consonant
        if len >= 5 && w.ends_with("ing") {
            let base = &w[..len - 3];
            if base.len() >= 3 {
                if let Some(idx) = self.lookup_direct_entry(base) {
                    return Some(idx);
                }
            }
            if base.len() >= 2 {
                let with_e = format!("{base}e");
                if let Some(idx) = self.lookup_direct_entry(&with_e) {
                    return Some(idx);
                }
            }
            if base.len() >= 4 && bytes[len - 4] == bytes[len - 5] {
                if let Some(idx) = self.lookup_direct_entry(&w[..len - 4]) {
                    return Some(idx);
                }
            }
        }

        // -ier -> -y, -er -> -e / bare / undoubled consonant
        if len >= 5 && w.ends_with("ier") {
            let stem = format!("{}y", &w[..len - 3]);
            if let Some(idx) = self.lookup_direct_entry(&stem) {
                return Some(idx);
            }
        }
        if len >= 4 && w.ends_with("er") {
            if let Some(idx) = self.lookup_direct_entry(&w[..len - 1]) {
                return Some(idx);
            }
            if len >= 5 {
                let base = &w[..len - 2];
                if let Some(idx) = self.lookup_direct_entry(base) {
                    return Some(idx);
                }
                if base.len() >= 4 && bytes[len - 3] == bytes[len - 4] {
                    if let Some(idx) = self.lookup_direct_entry(&w[..len - 3]) {
                        return Some(idx);
                    }
                }
            }
        }

        // -iest -> -y, -est -> -e / bare / undoubled consonant
        if len >= 6 && w.ends_with("iest") {
            let stem = format!("{}y", &w[..len - 4]);
            if let Some(idx) = self.lookup_direct_entry(&stem) {
                return Some(idx);
            }
        }
        if len >= 5 && w.ends_with("est") {
            if let Some(idx) = self.lookup_direct_entry(&w[..len - 2]) {
                return Some(idx);
            }
            if len >= 6 {
                let base = &w[..len - 3];
                if let Some(idx) = self.lookup_direct_entry(base) {
                    return Some(idx);
                }
                if base.len() >= 4 && bytes[len - 4] == bytes[len - 5] {
                    if let Some(idx) = self.lookup_direct_entry(&w[..len - 4]) {
                        return Some(idx);
                    }
                }
            }
        }

        None
    }

    fn append_entry_senses(
        &self,
        entry: &EnEntry,
        source_text: &str,
        match_tier: u8,
        seen_idx: &mut HashMap<String, usize>,
        out: &mut Vec<Candidate>,
    ) {
        let senses = self.entry_senses(entry);
        for raw in senses.split('|') {
            let Some((pos_code, zh_trad, score)) = parse_sense_item(raw) else {
                continue;
            };
            let pos = map_pos_code(pos_code);
            let key = zh_trad.to_lowercase();

            if let Some(&existing_pos) = seen_idx.get(&key) {
                let existing = &mut out[existing_pos];
                if score > existing.freq_score.unwrap_or(0) {
                    existing.freq_score = Some(score);
                    existing.freq_label = freq_label(score);
                    if is_specific_pos(Some(pos)) || !is_specific_pos(existing.pos.as_deref()) {
                        existing.pos = Some(pos.to_string());
                    }
                } else if !is_specific_pos(existing.pos.as_deref()) && is_specific_pos(Some(pos)) {
                    existing.pos = Some(pos.to_string());
                }
                continue;
            }

            seen_idx.insert(key, out.len());
            out.push(Candidate {
                text: zh_trad.to_string(),
                source_text: source_text.to_string(),
                pos: Some(pos.to_string()),
                source: "offline",
                note: None,
                freq_score: Some(score),
                freq_label: freq_label(score),
                freq_kind: Some("zh_dict"),
                match_tier,
            });
        }
    }

    fn search_prefix(&self, q_lower: &str, sort_by_freq: bool) -> Vec<Candidate> {
        // (word_len, top_score, entry_idx)
        let mut matches: Vec<(u16, u8, u32)> = Vec::new();
        for (i, entry) in self.entries.iter().enumerate() {
            let word = self.entry_word(entry);
            if word.starts_with(q_lower) {
                let top_score = first_sense_score(self.entry_senses(entry));
                matches.push((entry.word_len, top_score, i as u32));
            }
        }
        if matches.is_empty() {
            return Vec::new();
        }

        if sort_by_freq {
            matches.sort_unstable_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
        } else {
            matches.sort_unstable_by_key(|&(len, _, idx)| (len, idx));
        }

        let mut results = Vec::with_capacity(MAX_PREFIX_RESULTS);
        let mut seen = HashSet::with_capacity(MAX_PREFIX_RESULTS * 2);

        for (_, _, idx) in matches {
            let entry = &self.entries[idx as usize];
            let word = self.entry_word(entry);
            let mut taken_from_entry = 0usize;

            for raw in self.entry_senses(entry).split('|') {
                let Some((pos_code, zh_trad, score)) = parse_sense_item(raw) else {
                    continue;
                };
                if !seen.insert(zh_trad.to_lowercase()) {
                    continue;
                }
                results.push(Candidate {
                    text: zh_trad.to_string(),
                    source_text: word.to_string(),
                    pos: Some(map_pos_code(pos_code).to_string()),
                    source: "offline",
                    note: None,
                    freq_score: Some(score),
                    freq_label: freq_label(score),
                    freq_kind: Some("zh_dict"),
                    match_tier: 1,
                });
                taken_from_entry += 1;
                if results.len() >= MAX_PREFIX_RESULTS
                    || taken_from_entry >= MAX_SENSES_PER_PREFIX_ENTRY
                {
                    break;
                }
            }

            if results.len() >= MAX_PREFIX_RESULTS {
                break;
            }
        }

        results
    }
}

fn lookup_direct_entry_raw(
    arena: &str,
    entries: &[EnEntry],
    index: &HashMap<u64, u32>,
    collisions: &HashMap<u64, Vec<u32>>,
    word_lower: &str,
) -> Option<u32> {
    let hash = fnv1a64(word_lower.as_bytes());
    let &slot = index.get(&hash)?;
    if slot == COLLISION_SENTINEL {
        let bucket = collisions.get(&hash)?;
        for &tag in bucket {
            if (tag & LEMMA_FLAG) == 0 {
                let e = entries.get(tag as usize)?;
                let start = e.word_off as usize;
                let end = start + e.word_len as usize;
                if &arena[start..end] == word_lower {
                    return Some(tag);
                }
            }
        }
        None
    } else if tag_is_direct(slot) {
        let e = entries.get(slot as usize)?;
        let start = e.word_off as usize;
        let end = start + e.word_len as usize;
        if &arena[start..end] == word_lower {
            Some(slot)
        } else {
            None
        }
    } else {
        None
    }
}

#[inline]
fn tag_is_direct(tag: u32) -> bool {
    (tag & LEMMA_FLAG) == 0
}

fn parse_sense_item(raw: &str) -> Option<(&str, &str, u8)> {
    let item = raw.trim();
    if item.is_empty() {
        return None;
    }
    let (pos_code, rest) = item.split_once(':')?;
    let (zh_trad, score_str) = rest.rsplit_once(':')?;
    let zh_trad = zh_trad.trim();
    if zh_trad.is_empty() {
        return None;
    }
    let score = score_str.trim().parse::<u8>().ok()?;
    if score == 0 {
        return None;
    }
    Some((pos_code.trim(), zh_trad, score.min(80)))
}

fn first_sense_score(senses: &str) -> u8 {
    senses
        .split('|')
        .filter_map(parse_sense_item)
        .map(|(_, _, score)| score)
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample_tsv() -> &'static str {
        "\
bank\tn:銀行:72|n:河岸:52|v:存錢:44
run\tv:跑步:68|v:運行:64|v:經營:58|n:奔跑:48
light\tn:光:66|a:輕的:58|n:燈:56|v:點燃:42
go\tv:去:75|v:走:62
good\ta:好的:74|n:好處:48
study\tv:學習:68|n:研究:60
charge\tv:充電:64|v:收費:60|n:費用:55
stop\tv:停止:65|n:車站:50
make\tv:製作:68|v:使:62
large\ta:大的:64
fast\ta:快的:62|r:快速地:54
happy\ta:快樂的:66
box\tn:盒子:60
computer\tn:電腦:76|n:計算機:54
compute\tv:計算:60
computation\tn:計算過程:42
poscheck\tn:名|v:動|a:形|r:副|p:介|c:連|d:代|i:嘆|u:數|x:典
allpos\tn:名一:50|v:動一:49|a:形一:48|r:副一:47|p:介一:46|c:連一:45|d:代一:44|i:嘆一:43|u:數一:42|x:典一:41
@running\trun
@ran\trun
@went\tgo
@better\tgood
@children\tchild
child\tn:兒童:66|n:孩子:62
"
    }

    #[test]
    fn parses_headwords_maps_all_pos_codes_and_respects_sort_toggle() {
        let dict = EnZhDict::from_tsv_reader(Cursor::new(sample_tsv())).unwrap();
        assert!(dict.len() >= 16);
        assert_eq!(dict.inflection_len(), 5);

        let allpos = dict.search("allpos", true);
        let pos_list: Vec<Option<&str>> = allpos.iter().map(|c| c.pos.as_deref()).collect();
        assert_eq!(
            pos_list,
            vec![
                Some("名詞"),
                Some("動詞"),
                Some("形容詞"),
                Some("副詞"),
                Some("介詞"),
                Some("連接詞"),
                Some("代名詞"),
                Some("感嘆詞"),
                Some("數詞"),
                Some("詞典"),
            ]
        );
        assert!(allpos
            .iter()
            .all(|c| c.source == "offline" && c.freq_kind == Some("zh_dict") && c.match_tier == 0));

        // Unsorted TSV order vs sorted order
        let unordered = "sample\tn:低分義:32|v:高分義:68|a:中分義:45\n";
        let d2 = EnZhDict::from_tsv_reader(Cursor::new(unordered)).unwrap();
        let sorted = d2.search("sample", true);
        assert_eq!(
            sorted.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["高分義", "中分義", "低分義"]
        );
        assert_eq!(sorted[0].freq_score, Some(68));
        assert_eq!(sorted[0].freq_label, Some("極常用"));

        let unsorted = d2.search("sample", false);
        assert_eq!(
            unsorted.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["低分義", "高分義", "中分義"]
        );
        assert_eq!(unsorted[0].freq_score, Some(32));
        assert_eq!(unsorted[0].freq_label, Some("一般"));
    }

    #[test]
    fn resolves_at_inflected_lemmas_including_forward_references() {
        let dict = EnZhDict::from_tsv_reader(Cursor::new(sample_tsv())).unwrap();

        let running = dict.search("Running", true);
        assert!(!running.is_empty());
        assert_eq!(running[0].text, "跑步");
        assert_eq!(running[0].source_text, "running → run");
        assert_eq!(running[0].match_tier, 0);
        assert_eq!(running[0].freq_kind, Some("zh_dict"));

        let went = dict.search("went", true);
        assert_eq!(went[0].text, "去");
        assert_eq!(went[0].source_text, "went → go");

        // Forward reference: `@children\tchild` appeared BEFORE `child` headword in TSV!
        let children = dict.search("children", true);
        assert_eq!(children[0].text, "兒童");
        assert_eq!(children[0].source_text, "children → child");
    }

    #[test]
    fn performs_lightweight_ascii_suffix_fallback_when_not_in_at_table() {
        let dict = EnZhDict::from_tsv_reader(Cursor::new(sample_tsv())).unwrap();

        for (query, expected_source, expected_text) in [
            ("studies", "studies → study", "學習"),
            ("boxes", "boxes → box", "盒子"),
            ("banks", "banks → bank", "銀行"),
            ("charged", "charged → charge", "充電"),
            ("stopped", "stopped → stop", "停止"),
            ("making", "making → make", "製作"),
            ("larger", "larger → large", "大的"),
            ("fastest", "fastest → fast", "快的"),
            ("happier", "happier → happy", "快樂的"),
            ("happiest", "happiest → happy", "快樂的"),
        ] {
            let res = dict.search(query, true);
            assert!(!res.is_empty(), "expected suffix fallback match for {query}");
            assert_eq!(res[0].source_text, expected_source, "wrong source_text for {query}");
            assert_eq!(res[0].text, expected_text, "wrong top translation for {query}");
            assert_eq!(res[0].match_tier, 0);
        }
    }

    #[test]
    fn supports_prefix_fallback_for_queries_at_least_three_chars() {
        let dict = EnZhDict::from_tsv_reader(Cursor::new(sample_tsv())).unwrap();

        // < 3 chars should not trigger prefix scan
        assert!(dict.search("co", true).is_empty());

        // >= 3 chars prioritizes shorter headwords with match_tier = 1
        let res = dict.search("compu", true);
        assert!(!res.is_empty());
        assert!(res.iter().all(|c| c.match_tier == 1 && c.freq_kind == Some("zh_dict")));
        assert_eq!(res[0].source_text, "compute");
        assert_eq!(res[0].text, "計算");
        assert!(res.iter().any(|c| c.source_text == "computer" && c.text == "電腦"));
    }

    #[test]
    fn handles_hash_collision_buckets_safely() {
        let mut index = HashMap::new();
        let mut collisions = HashMap::new();
        insert_tag(&mut index, &mut collisions, 42, 0);
        insert_tag(&mut index, &mut collisions, 42, 1);
        insert_tag(&mut index, &mut collisions, 42, 2 | LEMMA_FLAG);

        assert_eq!(index.get(&42), Some(&COLLISION_SENTINEL));
        assert_eq!(collisions.get(&42).map(Vec::len), Some(3));
    }

    #[test]
    fn embedded_enzh_loads_fast_and_serves_polysemy_taiwan_terms_and_lemmas() {
        let t0 = std::time::Instant::now();
        let dict = EnZhDict::load().expect("embedded enzh_compact.tsv.gz should load");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "[EnZhDict::load] {} headwords, {} inflections, {} collision buckets in {:.2} ms",
            dict.len(),
            dict.inflection_len(),
            dict.collisions.len(),
            elapsed_ms
        );

        assert!(
            dict.len() >= 50_000,
            "expected >= 50,000 headwords, got {}",
            dict.len()
        );
        assert!(
            dict.inflection_len() >= 30_000,
            "expected >= 30,000 inflections, got {}",
            dict.inflection_len()
        );

        // Taiwan terms #1 verification
        for (query, expected_first) in [
            ("computer", "電腦"),
            ("software", "軟體"),
            ("apple", "蘋果"),
            ("network", "網路"),
            ("video", "影片"),
            ("screen", "螢幕"),
            ("database", "資料庫"),
            ("forget", "忘記"),
            ("efficiency", "效率"),
            ("bank", "銀行"),
            ("book", "書"),
        ] {
            let res = dict.search(query, true);
            assert!(!res.is_empty(), "expected results for {query}");
            assert_eq!(
                res[0].text, expected_first,
                "expected '{expected_first}' first for {query}, got {:?}",
                res.iter().take(5).map(|c| (&c.text, &c.pos, c.freq_score)).collect::<Vec<_>>()
            );
            assert_eq!(res[0].freq_kind, Some("zh_dict"));
            assert_eq!(res[0].match_tier, 0);
        }

        // Key polysemy and anti-noise checks
        let run = dict.search("run", true);
        let run_top5: Vec<&str> = run.iter().take(5).map(|c| c.text.as_str()).collect();
        assert!(
            run_top5.iter().any(|w| matches!(*w, "跑" | "跑步" | "奔跑"))
                && !run_top5.contains(&"辦")
                && !run_top5.contains(&"持"),
            "unexpected run top 5: {run_top5:?}"
        );

        let book = dict.search("book", true);
        let book_texts: Vec<&str> = book.iter().map(|c| c.text.as_str()).collect();
        assert!(book_texts.contains(&"預訂"), "book should contain 預訂: {book_texts:?}");
        assert!(!book_texts.contains(&"著"), "book must not contain noise 著: {book_texts:?}");

        let spring = dict.search("spring", true);
        let spring_texts: Vec<&str> = spring.iter().map(|c| c.text.as_str()).collect();
        assert!(
            spring_texts.contains(&"春天") && spring_texts.contains(&"彈簧"),
            "spring should contain 春天 & 彈簧: {spring_texts:?}"
        );
        assert!(
            !spring_texts.contains(&"彈黃") && !spring_texts.contains(&"繃簧"),
            "spring must not contain typos: {spring_texts:?}"
        );

        let present = dict.search("present", true);
        let present_top5: Vec<&str> = present.iter().take(5).map(|c| c.text.as_str()).collect();
        assert!(
            present_top5.contains(&"禮物") && present_top5.contains(&"現在"),
            "present top 5 should include 禮物 & 現在: {present_top5:?}"
        );

        let memory = dict.search("memory", true);
        let memory_top5: Vec<&str> = memory.iter().take(5).map(|c| c.text.as_str()).collect();
        assert!(
            memory_top5.contains(&"記憶") && memory_top5.contains(&"記憶體"),
            "memory top 5 should include 記憶 & 記憶體: {memory_top5:?}"
        );

        // Lemmatization checks
        for (query, expected_source) in [
            ("running", "running → run"),
            ("went", "went → go"),
            ("studies", "studies → study"),
            ("children", "children → child"),
        ] {
            let res = dict.search(query, true);
            assert!(!res.is_empty(), "expected lemma results for {query}");
            assert_eq!(res[0].source_text, expected_source);
            assert_eq!(res[0].match_tier, 0);
        }

        // `better` has both direct entry and `@better -> good` supplemental lemma
        let better = dict.search("better", true);
        assert!(!better.is_empty());
        assert!(
            better.iter().any(|c| c.source_text == "better → good"),
            "expected supplemental lemma 'better → good' in better results"
        );

        // Print 25-word sample summary for inspection when running with --nocapture
        for q in [
            "bank", "run", "light", "present", "charge", "set", "interest", "spring", "match",
            "book", "computer", "software", "apple", "network", "video", "screen", "memory",
            "database", "forget", "efficiency", "running", "went", "better", "studies", "children",
        ] {
            let res = dict.search(q, true);
            let top5: Vec<String> = res
                .iter()
                .take(5)
                .map(|c| {
                    format!(
                        "{}({}:{})[{}]",
                        c.text,
                        c.pos.as_deref().unwrap_or("?"),
                        c.freq_score.unwrap_or(0),
                        c.source_text
                    )
                })
                .collect();
            eprintln!("  {q:10} => {}", top5.join(" | "));
        }
    }
}
