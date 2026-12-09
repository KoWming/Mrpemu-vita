/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Built-in smart T9 9-key Mandarin Pinyin engine shared by both in-game
//! `EditBox` and the PocketJS MopO login virtual keyboard.
//!
//! Features:
//! - Full 402-syllable standard Mandarin Pinyin table ordered by frequency
//! - Continuous multi-syllable Pinyin (连拼) up to 18 digits with DP segmentation,
//!   phrase-guided sentence composition, and partial-commit remainder tracking
//! - Built-in high-frequency daily + online RPG phrase dictionary (~900 phrases)
//! - Initials shorthand (声母简拼, e.g. `76` -> `什么`, `59` -> `可以`, `2497` -> `不好意思`)
//! - Contextual next-word / next-char association (联想输入)

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

pub const MAX_T9_DIGITS: usize = 18;

#[derive(Clone, Copy, Debug)]
pub struct PinyinEntry {
    pub pinyin: &'static str,
    pub chars: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct T9Candidate {
    /// Committed Chinese text (1 character or multi-character phrase).
    pub text: String,
    /// Number of leading digits consumed from the active T9 digit buffer.
    pub consumed_digits: usize,
    /// Display Pinyin annotation (e.g. `"ni'hao"` or `"ni"`).
    pub pinyin: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct T9QueryResult {
    /// Selectable syllable / segmentation options for the top bar.
    pub syllables: Vec<String>,
    /// Ranked candidates (phrases, composed words, initials, single Hanzi).
    pub candidates: Vec<T9Candidate>,
    /// Whether the digit sequence has any valid match/continuation.
    pub valid: bool,
}

/// Convert a single ASCII lowercase Pinyin letter (`a`–`z`) to its T9 keypad digit (`b'2'`–`b'9'`).
#[inline]
pub const fn letter_to_t9_digit(b: u8) -> u8 {
    match b {
        b'a' | b'b' | b'c' => b'2',
        b'd' | b'e' | b'f' => b'3',
        b'g' | b'h' | b'i' => b'4',
        b'j' | b'k' | b'l' => b'5',
        b'm' | b'n' | b'o' => b'6',
        b'p' | b'q' | b'r' | b's' => b'7',
        b't' | b'u' | b'v' => b'8',
        b'w' | b'x' | b'y' | b'z' => b'9',
        _ => 0,
    }
}

fn str_to_t9_digits(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let d = letter_to_t9_digit(b);
        if d != 0 {
            out.push(d as char);
        }
    }
    out
}

struct IndexedPhrase {
    word: &'static str,
    pinyin_display: String,
    first_syllable: String,
    full_digits: String,
}

struct T9Index {
    syllable_digits: Vec<String>,
    exact_syllables: HashMap<String, Vec<usize>>,
    by_pinyin: HashMap<&'static str, usize>,
    prefix_valid: HashSet<String>,
    phrases: Vec<IndexedPhrase>,
    phrases_by_full_digits: HashMap<String, Vec<usize>>,
    phrases_by_initials: HashMap<String, Vec<usize>>,
    phrases_by_pinyin_joined: HashMap<String, &'static str>,
    assoc_by_prefix: HashMap<String, Vec<&'static str>>,
}

static T9_INDEX: OnceLock<T9Index> = OnceLock::new();

fn index() -> &'static T9Index {
    T9_INDEX.get_or_init(build_index)
}

fn build_index() -> T9Index {
    let mut syllable_digits = Vec::with_capacity(PINYIN_TABLE.len());
    let mut exact_syllables: HashMap<String, Vec<usize>> = HashMap::new();
    let mut by_pinyin: HashMap<&'static str, usize> = HashMap::with_capacity(PINYIN_TABLE.len());
    let mut prefix_valid: HashSet<String> = HashSet::with_capacity(1536);

    for (idx, entry) in PINYIN_TABLE.iter().enumerate() {
        let digits = str_to_t9_digits(entry.pinyin);
        for len in 1..=digits.len() {
            prefix_valid.insert(digits[..len].to_owned());
        }
        exact_syllables.entry(digits.clone()).or_default().push(idx);
        by_pinyin.insert(entry.pinyin, idx);
        syllable_digits.push(digits);
    }

    let mut phrases = Vec::with_capacity(PHRASE_TABLE.len());
    let mut phrases_by_full_digits: HashMap<String, Vec<usize>> = HashMap::new();
    let mut phrases_by_initials: HashMap<String, Vec<usize>> = HashMap::new();
    let mut phrases_by_pinyin_joined: HashMap<String, &'static str> = HashMap::new();
    let mut assoc_by_prefix: HashMap<String, Vec<&'static str>> = HashMap::new();

    for &(py, word) in PHRASE_TABLE {
        let syls: Vec<&'static str> = py.split_ascii_whitespace().collect();
        if syls.is_empty() || word.is_empty() {
            continue;
        }
        let full_digits = str_to_t9_digits(py);
        let mut initials_digits = String::with_capacity(syls.len());
        for s in &syls {
            if let Some(&b) = s.as_bytes().first() {
                let d = letter_to_t9_digit(b);
                if d != 0 {
                    initials_digits.push(d as char);
                }
            }
        }
        let pinyin_display = syls.join("'");
        let first_syllable = syls[0].to_owned();
        let pidx = phrases.len();
        phrases_by_full_digits
            .entry(full_digits.clone())
            .or_default()
            .push(pidx);
        if initials_digits.len() >= 2 {
            phrases_by_initials
                .entry(initials_digits.clone())
                .or_default()
                .push(pidx);
        }
        phrases_by_pinyin_joined
            .entry(pinyin_display.clone())
            .or_insert(word);

        // Index 1-char and 2-char prefixes for contextual next-word association.
        let mut char_indices = word.char_indices();
        if let Some((_, first_ch)) = char_indices.next() {
            let tail1 = &word[first_ch.len_utf8()..];
            if !tail1.is_empty() {
                let k1 = first_ch.to_string();
                let list = assoc_by_prefix.entry(k1).or_default();
                if !list.contains(&tail1) {
                    list.push(tail1);
                }
            }
            if let Some((idx2, ch2)) = char_indices.next() {
                let end2 = idx2 + ch2.len_utf8();
                let tail2 = &word[end2..];
                if !tail2.is_empty() {
                    let k2 = word[..end2].to_owned();
                    let list = assoc_by_prefix.entry(k2).or_default();
                    if !list.contains(&tail2) {
                        list.push(tail2);
                    }
                }
            }
        }

        phrases.push(IndexedPhrase {
            word,
            pinyin_display,
            first_syllable,
            full_digits,
        });
    }

    T9Index {
        syllable_digits,
        exact_syllables,
        by_pinyin,
        prefix_valid,
        phrases,
        phrases_by_full_digits,
        phrases_by_initials,
        phrases_by_pinyin_joined,
        assoc_by_prefix,
    }
}

/// Check whether `digits` can be segmented into 1+ valid Pinyin syllables
/// (where the final syllable may be an incomplete prefix) or matches a phrase / initials entry.
pub fn has_t9_continuation(digits: &str) -> bool {
    let n = digits.len();
    if n == 0 || n > MAX_T9_DIGITS || !digits.bytes().all(|b| (b'2'..=b'9').contains(&b)) {
        return false;
    }
    let idx = index();
    if idx.prefix_valid.contains(digits) {
        return true;
    }
    if n >= 2 && idx.phrases_by_initials.contains_key(digits) {
        return true;
    }
    if idx.phrases_by_full_digits.contains_key(digits) {
        return true;
    }
    // Dynamic programming: dp[i] = true iff digits[0..i] decomposes into exact syllables.
    let mut dp = [false; MAX_T9_DIGITS + 1];
    dp[0] = true;
    for i in 0..n {
        if !dp[i] {
            continue;
        }
        let max_len = (n - i).min(6);
        // Trailing prefix check: if digits[i..n] is a valid syllable prefix, whole string is valid!
        if n - i <= 6 && idx.prefix_valid.contains(&digits[i..n]) {
            return true;
        }
        for len in 1..=max_len {
            if idx.exact_syllables.contains_key(&digits[i..i + len]) {
                dp[i + len] = true;
            }
        }
    }
    dp[n]
}

/// Backwards-compatible alias kept for unit tests.
pub(crate) fn has_t9_match(digits: &str) -> bool {
    has_t9_continuation(digits)
}

/// Find best syllable segmentations for `digits` (each segment is a Pinyin syllable index,
/// with optional trailing prefix syllable when the user is mid-syllable).
fn best_segmentations(idx: &T9Index, digits: &str) -> Vec<(Vec<usize>, usize)> {
    let n = digits.len();
    if n == 0 {
        return Vec::new();
    }
    // dp[pos] stores up to 3 best (score, syllable_indices) paths covering digits[0..pos].
    // Lower score is better: strongly prefer fewer syllables, then higher-frequency syllables.
    let mut dp: Vec<Vec<(u32, Vec<usize>)>> = vec![Vec::new(); n + 1];
    dp[0].push((0, Vec::new()));

    for i in 0..n {
        if dp[i].is_empty() {
            continue;
        }
        let max_len = (n - i).min(6);
        let current = dp[i].clone();
        for len in 1..=max_len {
            let chunk = &digits[i..i + len];
            if let Some(syl_list) = idx.exact_syllables.get(chunk) {
                for &syl_idx in syl_list.iter().take(3) {
                    // Single-letter syllables ('a','e','o') incur slight penalty vs multi-letter
                    // so `426` prefers `hao` over `ga'o` or `ha'o`.
                    let seg_cost = 1000u32 + (syl_idx as u32) + if len == 1 { 400 } else { 0 };
                    for (prev_score, prev_path) in &current {
                        let new_score = prev_score.saturating_add(seg_cost);
                        let mut path = prev_path.clone();
                        path.push(syl_idx);
                        let slot = &mut dp[i + len];
                        slot.push((new_score, path));
                        slot.sort_by_key(|(sc, _)| *sc);
                        slot.truncate(4);
                    }
                }
            }
        }
    }

    if !dp[n].is_empty() {
        let best_score = dp[n][0].0;
        return dp[n]
            .iter()
            .filter(|(sc, _)| *sc <= best_score.saturating_add(650))
            .map(|(_, p)| (p.clone(), n))
            .collect();
    }

    // No exact full segmentation yet: user is mid-syllable at the tail.
    // Find the rightmost exact prefix `k < n` whose remainder `digits[k..n]` is a valid syllable prefix.
    for k in (0..n).rev() {
        if dp[k].is_empty() || n - k > 6 {
            continue;
        }
        let tail = &digits[k..n];
        if !idx.prefix_valid.contains(tail) {
            continue;
        }
        let mut results = Vec::new();
        // Find top syllable matching tail prefix
        if let Some((tail_syl_idx, _)) = idx
            .syllable_digits
            .iter()
            .enumerate()
            .find(|(_, d)| d.starts_with(tail))
        {
            for (_, path) in dp[k].iter().take(2) {
                let mut full = path.clone();
                full.push(tail_syl_idx);
                results.push((full, n));
            }
            if !results.is_empty() {
                return results;
            }
        }
    }

    // Fallback: return longest exact prefix segmentation.
    for k in (1..n).rev() {
        if !dp[k].is_empty() {
            return dp[k].iter().map(|(_, p)| (p.clone(), k)).collect();
        }
    }
    Vec::new()
}

/// Compose a Chinese string from a sequence of Pinyin syllables using greedy longest-phrase
/// matching from `PHRASE_TABLE` and highest-frequency single-char fallback.
fn compose_syllables(idx: &T9Index, syl_indices: &[usize]) -> (String, String) {
    let mut out = String::new();
    let mut py_parts = Vec::with_capacity(syl_indices.len());
    for &si in syl_indices {
        py_parts.push(PINYIN_TABLE[si].pinyin);
    }
    let mut i = 0usize;
    while i < py_parts.len() {
        let mut matched = false;
        let max_span = (py_parts.len() - i).min(4);
        for span in (2..=max_span).rev() {
            let key = py_parts[i..i + span].join("'");
            if let Some(&word) = idx.phrases_by_pinyin_joined.get(&key) {
                out.push_str(word);
                i += span;
                matched = true;
                break;
            }
        }
        if !matched {
            if let Some(first_ch) = PINYIN_TABLE[syl_indices[i]].chars.chars().next() {
                out.push(first_ch);
            }
            i += 1;
        }
    }
    (out, py_parts.join("'"))
}

fn push_unique_syllable(syllables: &mut Vec<String>, s: String) {
    if !syllables.iter().any(|x| x == &s) && syllables.len() < 10 {
        syllables.push(s);
    }
}

fn push_unique_candidate(
    candidates: &mut Vec<T9Candidate>,
    seen_text: &mut HashSet<String>,
    max_digits: usize,
    text: String,
    consumed_digits: usize,
    pinyin: String,
) {
    if !text.is_empty() && seen_text.insert(text.clone()) {
        candidates.push(T9Candidate {
            text,
            consumed_digits: consumed_digits.min(max_digits),
            pinyin,
        });
    }
}

/// Query the smart T9 Pinyin engine for `digits` (all `'2'..='9'`).
///
/// - When `selected_syllable` is `None` (default), returns the full ranked list
///   of exact phrases, composed multi-syllable words, initials shorthand, and
///   single-syllable Hanzi.
/// - When `selected_syllable` is `Some(syl)` (user picked a specific syllable
///   pill like `"mi"` or `"ni'hao"`), prioritizes candidates matching that syllable.
pub fn query_t9(digits: &str, selected_syllable: Option<&str>) -> T9QueryResult {
    if digits.is_empty() || !digits.bytes().all(|b| (b'2'..=b'9').contains(&b)) {
        return T9QueryResult::default();
    }
    let idx = index();
    let segs = best_segmentations(idx, digits);

    // 1. Collect selectable syllable options for the top syllable bar.
    let mut syllables: Vec<String> = Vec::new();

    // Exact single-syllable matches first when digits can be a single syllable.
    if let Some(single_list) = idx.exact_syllables.get(digits) {
        for &si in single_list {
            push_unique_syllable(&mut syllables, PINYIN_TABLE[si].pinyin.to_owned());
        }
    }
    // Multi-syllable segmentations (e.g. `ni'hao`, `mi'hao`).
    for (path, _) in &segs {
        let joined: String = path
            .iter()
            .map(|&si| PINYIN_TABLE[si].pinyin)
            .collect::<Vec<_>>()
            .join("'");
        push_unique_syllable(&mut syllables, joined);
        if let Some(&first_si) = path.first() {
            push_unique_syllable(&mut syllables, PINYIN_TABLE[first_si].pinyin.to_owned());
        }
    }
    // Single-syllable prefix matches when short (<= 5 digits) and few options.
    if digits.len() <= 5 && syllables.len() < 6 {
        for (si, d) in idx.syllable_digits.iter().enumerate() {
            if d.len() > digits.len() && d.starts_with(digits) {
                push_unique_syllable(&mut syllables, PINYIN_TABLE[si].pinyin.to_owned());
                if syllables.len() >= 8 {
                    break;
                }
            }
        }
    }
    // If initials shorthand matched (e.g. `76` -> `sm` for `什么`), show leading phrase pinyin too.
    if let Some(init_list) = idx.phrases_by_initials.get(digits) {
        if syllables.is_empty() {
            for &pidx in init_list.iter().take(4) {
                push_unique_syllable(&mut syllables, idx.phrases[pidx].pinyin_display.clone());
            }
        }
    }

    let filter = selected_syllable.filter(|s| !s.is_empty());
    let filter_is_single = filter.is_some_and(|s| !s.contains('\''));
    let filter_matches_phrase = |p: &IndexedPhrase| -> bool {
        match filter {
            None => true,
            Some(f) if f.contains('\'') => p.pinyin_display == f || p.pinyin_display.starts_with(f),
            Some(f) => p.first_syllable == f,
        }
    };

    let mut candidates: Vec<T9Candidate> = Vec::with_capacity(32);
    let mut seen_text: HashSet<String> = HashSet::with_capacity(32);

    // 2. Exact full-Pinyin phrase matches (e.g. `64426` -> `你好`).
    if let Some(plist) = idx.phrases_by_full_digits.get(digits) {
        for &pidx in plist {
            let p = &idx.phrases[pidx];
            if filter_matches_phrase(p) {
                push_unique_candidate(
                    &mut candidates,
                    &mut seen_text,
                    digits.len(),
                    p.word.to_owned(),
                    digits.len(),
                    p.pinyin_display.clone(),
                );
            }
        }
    }

    // 3. Multi-syllable composed candidates (e.g. `64786254` -> `你去哪里`, `6442662` -> `你好吗`).
    // Only promote dynamic multi-syllable compositions when the best segmentation itself
    // has >= 2 syllables, so exact single syllables like `426` (`hao` -> `好`) are never
    // shadowed by artificial splits like `ha'o` (`哈哦`).
    let single_exact_hit = idx.exact_syllables.contains_key(digits);
    if !single_exact_hit {
        for (path, consumed) in &segs {
            if path.len() >= 2 {
                let (composed, py) = compose_syllables(idx, path);
                let ok = match filter {
                    None => true,
                    Some(f) if f.contains('\'') => py == f || py.starts_with(f),
                    Some(f) => PINYIN_TABLE[path[0]].pinyin == f,
                };
                if ok {
                    push_unique_candidate(
                        &mut candidates,
                        &mut seen_text,
                        digits.len(),
                        composed,
                        *consumed,
                        py,
                    );
                }
            }
        }
    }

    // 4. Leading exact-phrase partial matches for long continuous input (e.g. `6442622` -> `你好` consuming 5).
    if !single_exact_hit && digits.len() >= 4 {
        for cut in (3..digits.len()).rev() {
            if let Some(plist) = idx.phrases_by_full_digits.get(&digits[..cut]) {
                for &pidx in plist.iter().take(4) {
                    let p = &idx.phrases[pidx];
                    if filter_matches_phrase(p) {
                        push_unique_candidate(
                            &mut candidates,
                            &mut seen_text,
                            digits.len(),
                            p.word.to_owned(),
                            cut,
                            p.pinyin_display.clone(),
                        );
                    }
                }
            }
        }
    }

    // 5. Single-syllable exact Hanzi FIRST when `digits` matches a single syllable (e.g. `426` -> `好`, `64` -> `你`)
    // so single-character typing is never shadowed by longer prefix phrases or initials.
    if single_exact_hit {
        let chosen_syl_indices: Vec<usize> = if let Some(f) = filter {
            if let Some(&si) = idx.by_pinyin.get(f) {
                vec![si]
            } else {
                Vec::new()
            }
        } else {
            idx.exact_syllables
                .get(digits)
                .map(|v| v.iter().copied().take(1).collect())
                .unwrap_or_default()
        };
        for &si in &chosen_syl_indices {
            let entry = &PINYIN_TABLE[si];
            for ch in entry.chars.chars().take(2) {
                push_unique_candidate(
                    &mut candidates,
                    &mut seen_text,
                    digits.len(),
                    ch.to_string(),
                    digits.len(),
                    entry.pinyin.to_owned(),
                );
            }
        }
    }

    // 6. Prefix phrase prediction for >= 3 digits (e.g. `6442` predicts `你好`, `426` offers `好的` right after `好`).
    if digits.len() >= 3 && candidates.len() < 8 {
        let mut added_prefix = 0usize;
        let max_prefix = if single_exact_hit { 3 } else { 6 };
        for p in &idx.phrases {
            if p.full_digits.len() > digits.len()
                && p.full_digits.starts_with(digits)
                && filter_matches_phrase(p)
            {
                push_unique_candidate(
                    &mut candidates,
                    &mut seen_text,
                    digits.len(),
                    p.word.to_owned(),
                    digits.len(),
                    p.pinyin_display.clone(),
                );
                added_prefix += 1;
                if added_prefix >= max_prefix || candidates.len() >= 10 {
                    break;
                }
            }
        }
    }

    // 7. Initials shorthand (声母简拼): e.g. `76` -> `什么`, `59` -> `可以`, `69` -> `没有`, `2497` -> `不好意思`!
    if digits.len() >= 2 {
        if let Some(init_list) = idx.phrases_by_initials.get(digits) {
            for &pidx in init_list.iter().take(if single_exact_hit { 4 } else { 12 }) {
                let p = &idx.phrases[pidx];
                if filter.is_none() || filter_matches_phrase(p) {
                    push_unique_candidate(
                        &mut candidates,
                        &mut seen_text,
                        digits.len(),
                        p.word.to_owned(),
                        digits.len(),
                        p.pinyin_display.clone(),
                    );
                }
            }
        }
    }

    // 8. Remaining single-syllable Hanzi (either exact `digits` or leading syllable of multi-syllable input
    //    with partial `consumed_digits` so users can commit char-by-char and keep trailing digits!).
    let mut single_sources: Vec<(usize, usize)> = Vec::new(); // (pinyin_table_idx, consumed_digits)
    if let Some(f) = filter {
        let first_py = f.split('\'').next().unwrap_or(f);
        if let Some(&si) = idx.by_pinyin.get(first_py) {
            let dlen = idx.syllable_digits[si].len().min(digits.len());
            single_sources.push((si, dlen));
        }
    } else if let Some(exact_list) = idx.exact_syllables.get(digits) {
        if let Some(&si) = exact_list.first() {
            single_sources.push((si, digits.len()));
        }
    } else if let Some((first_path, _)) = segs.first() {
        if let Some(&si) = first_path.first() {
            let dlen = idx.syllable_digits[si].len().min(digits.len());
            single_sources.push((si, dlen));
        }
    }
    if single_sources.is_empty() && !filter_is_single {
        for (si, d) in idx.syllable_digits.iter().enumerate() {
            if d.starts_with(digits) {
                single_sources.push((si, digits.len()));
                break;
            }
        }
    }
    for (si, consumed) in single_sources {
        let entry = &PINYIN_TABLE[si];
        for ch in entry.chars.chars() {
            push_unique_candidate(
                &mut candidates,
                &mut seen_text,
                digits.len(),
                ch.to_string(),
                consumed,
                entry.pinyin.to_owned(),
            );
        }
    }

    let valid = !candidates.is_empty() || !syllables.is_empty();
    T9QueryResult {
        syllables,
        candidates,
        valid,
    }
}

/// Contextual next-word / next-character association (联想输入) based on the committed text
/// immediately preceding the cursor.
pub fn associate_t9(prev_text: &str) -> Vec<String> {
    let trimmed = prev_text.trim_end_matches(|c: char| c.is_ascii_whitespace());
    if trimmed.is_empty() {
        return Vec::new();
    }
    let idx = index();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out: Vec<String> = Vec::with_capacity(20);
    let mut seen: HashSet<String> = HashSet::with_capacity(24);
    let mut push_assoc = |s: &str| {
        if !s.is_empty() && out.len() < 24 && seen.insert(s.to_owned()) {
            out.push(s.to_owned());
        }
    };

    // 1. 2-char suffix phrase continuation (e.g. `不好` -> `意思`, `仙剑` -> `问情`, `天龙` -> `八部`).
    if chars.len() >= 2 {
        let key2: String = chars[chars.len() - 2..].iter().collect();
        if let Some(tails) = idx.assoc_by_prefix.get(&key2) {
            for &t in tails {
                push_assoc(t);
            }
        }
    }

    // 2. 1-char suffix phrase continuation from PHRASE_TABLE (e.g. `你` -> `好`/`们`, `组` -> `队`, `情` -> `伤`).
    if let Some(&last_ch) = chars.last() {
        let key1 = last_ch.to_string();
        if let Some(tails) = idx.assoc_by_prefix.get(&key1) {
            for &t in tails {
                push_assoc(t);
            }
        }
        // 3. Curated conversational single-char follow-ups.
        for &(lead, follows) in SINGLE_ASSOC_TABLE {
            if lead == key1 {
                for ch in follows.chars() {
                    let mut buf = [0u8; 4];
                    push_assoc(ch.encode_utf8(&mut buf));
                }
                break;
            }
        }
    }

    out
}

/// Legacy helper kept for compatibility with earlier tests.
#[cfg(test)]
pub(crate) fn lookup_t9_pinyin(digits: &str) -> Vec<&'static PinyinEntry> {
    let dbytes = digits.as_bytes();
    if dbytes.is_empty() {
        return Vec::new();
    }
    let mut exact = Vec::new();
    let mut prefix = Vec::new();
    for entry in PINYIN_TABLE {
        let bytes = entry.pinyin.as_bytes();
        if bytes.len() == dbytes.len()
            && bytes
                .iter()
                .zip(dbytes.iter())
                .all(|(&ch, &d)| letter_to_t9_digit(ch) == d)
        {
            exact.push(entry);
        } else if prefix.len() < 12
            && bytes.len() > dbytes.len()
            && bytes
                .iter()
                .zip(dbytes.iter())
                .all(|(&ch, &d)| letter_to_t9_digit(ch) == d)
        {
            prefix.push(entry);
        }
    }
    exact.extend(prefix);
    exact
}

/// High-frequency conversational, MopO community, and Chinese MMORPG phrase dictionary.
/// Ordered by priority so the most common chat phrases rank first.
static PHRASE_TABLE: &[(&str, &str)] = &[
    // --- Core daily conversation & pronouns ---
    ("ni hao", "你好"),
    ("ni men", "你们"),
    ("wo men", "我们"),
    ("ta men", "他们"),
    ("shen me", "什么"),
    ("zen me", "怎么"),
    ("zen me yang", "怎么样"),
    ("zen me ban", "怎么办"),
    ("wei shen me", "为什么"),
    ("na li", "哪里"),
    ("na ge", "哪个"),
    ("zhe li", "这里"),
    ("zhe ge", "这个"),
    ("na ge", "那个"),
    ("zhe xie", "这些"),
    ("na xie", "那些"),
    ("zhe yang", "这样"),
    ("na yang", "那样"),
    ("mei you", "没有"),
    ("bu shi", "不是"),
    ("ke yi", "可以"),
    ("bu neng", "不能"),
    ("bu yao", "不要"),
    ("bu yong", "不用"),
    ("bu hui", "不会"),
    ("bu zhi dao", "不知道"),
    ("zhi dao", "知道"),
    ("xu yao", "需要"),
    ("jue de", "觉得"),
    ("ying gai", "应该"),
    ("yi jing", "已经"),
    ("hai shi", "还是"),
    ("huo zhe", "或者"),
    ("dan shi", "但是"),
    ("yin wei", "因为"),
    ("suo yi", "所以"),
    ("ru guo", "如果"),
    ("sui ran", "虽然"),
    ("er qie", "而且"),
    ("ran hou", "然后"),
    ("yi xia", "一下"),
    ("yi qi", "一起"),
    ("yi zhi", "一直"),
    ("yi dian", "一点"),
    ("yi ding", "一定"),
    ("yi ban", "一般"),
    ("yi yang", "一样"),
    ("yi gong", "一共"),
    ("yi hui", "一会"),
    ("quan bu", "全部"),
    ("da jia", "大家"),
    ("zi ji", "自己"),
    ("bie ren", "别人"),
    ("peng you", "朋友"),
    ("xiong di", "兄弟"),
    ("da ge", "大哥"),
    ("da jie", "大姐"),
    ("xiao di", "小弟"),
    ("xiao mei", "小妹"),
    ("shi fu", "师傅"),
    ("tu di", "徒弟"),
    ("lao gong", "老公"),
    ("lao po", "老婆"),
    ("lao ban", "老板"),
    ("da shen", "大神"),
    ("da lao", "大佬"),
    ("xin shou", "新手"),
    ("xie xie", "谢谢"),
    ("gan xie", "感谢"),
    ("bu hao yi si", "不好意思"),
    ("dui bu qi", "对不起"),
    ("mei guan xi", "没关系"),
    ("mei shi", "没事"),
    ("hao de", "好的"),
    ("ke yi de", "可以的"),
    ("mei wen ti", "没问题"),
    ("shao deng", "稍等"),
    ("deng yi xia", "等一下"),
    ("deng wo", "等我"),
    ("deng deng", "等等"),
    ("lai le", "来了"),
    ("qu le", "去了"),
    ("zou le", "走了"),
    ("hui lai", "回来"),
    ("hui jia", "回家"),
    ("chi fan", "吃饭"),
    ("shui jiao", "睡觉"),
    ("shang ban", "上班"),
    ("xia ban", "下班"),
    ("shang xue", "上学"),
    ("fang jia", "放假"),
    ("ha ha", "哈哈"),
    ("ha ha ha", "哈哈哈"),
    ("he he", "呵呵"),
    ("hei hei", "嘿嘿"),
    ("li hai", "厉害"),
    ("niu bi", "牛逼"),
    ("tai hao le", "太好了"),
    ("jia you", "加油"),
    ("gong xi", "恭喜"),
    ("huan ying", "欢迎"),
    ("zai jian", "再见"),
    ("bai bai", "拜拜"),
    ("wan an", "晚安"),
    ("zao an", "早安"),
    ("kai xin", "开心"),
    ("gao xing", "高兴"),
    ("kuai le", "快乐"),
    ("xi huan", "喜欢"),
    ("ai ni", "爱你"),
    ("wo ai ni", "我爱你"),
    ("xiang ni", "想你"),
    ("si nian", "思念"),
    ("ji mo", "寂寞"),
    ("gu du", "孤独"),
    ("qing shang", "情伤"),
    ("ai tong", "爱痛"),
    ("qing gan", "情感"),
    ("qing yuan", "情缘"),
    ("ai qing", "爱情"),
    ("zhen de", "真的"),
    ("jia de", "假的"),
    ("que shi", "确实"),
    ("ken ding", "肯定"),
    ("ke neng", "可能"),
    ("bi xu", "必须"),
    ("gan jin", "赶紧"),
    ("kuai dian", "快点"),
    ("man dian", "慢点"),
    ("xiao xin", "小心"),
    ("zhu yi", "注意"),
    ("ma shang", "马上"),
    ("li ke", "立刻"),
    ("gang cai", "刚才"),
    ("xian zai", "现在"),
    ("jin tian", "今天"),
    ("ming tian", "明天"),
    ("zuo tian", "昨天"),
    ("wan shang", "晚上"),
    ("zao shang", "早上"),
    ("zhong wu", "中午"),
    ("xia wu", "下午"),
    ("shi hou", "时候"),
    ("shi jian", "时间"),
    ("yi hou", "以后"),
    ("yi qian", "以前"),
    ("jing chang", "经常"),
    ("zong shi", "总是"),
    ("cong lai", "从来"),
    ("gen ben", "根本"),
    ("wan quan", "完全"),
    ("fei chang", "非常"),
    ("te bie", "特别"),
    ("bi jiao", "比较"),
    ("you dian", "有点"),
    ("hen duo", "很多"),
    ("hen hao", "很好"),
    ("ting hao", "挺好"),
    ("bu cuo", "不错"),
    ("hao wan", "好玩"),
    ("wu liao", "无聊"),
    ("qi guai", "奇怪"),
    ("ma fan", "麻烦"),
    ("jian dan", "简单"),
    ("rong yi", "容易"),
    ("kun nan", "困难"),
    ("pian yi", "便宜"),
    ("tai gui", "太贵"),
    ("mian fei", "免费"),
    ("duo shao", "多少"),
    ("duo shao qian", "多少钱"),
    ("zen me mai", "怎么卖"),
    ("zai ma", "在吗"),
    ("zai bu zai", "在不在"),
    ("you ren ma", "有人吗"),
    ("gan ma", "干嘛"),
    ("gan shen me", "干什么"),
    ("zuo shen me", "做什么"),
    ("ni hao ma", "你好吗"),
    ("ni zai na", "你在哪"),
    ("ni qu na", "你去哪"),
    ("ni ji ji", "你几级"),
    ("wo zai", "我在"),
    ("wo qu", "我去"),
    ("wo lai", "我来"),
    ("wo xiang", "我想"),
    ("wo yao", "我要"),
    ("wo kan", "我看"),
    ("wo shuo", "我说"),
    ("wo gei", "我给"),
    ("wo de", "我的"),
    ("ni de", "你的"),
    ("ta de", "他的"),
    ("bu yao pa", "不要怕"),
    ("mei ban fa", "没办法"),
    ("zen me hui", "怎么会"),
    ("shen me shi", "什么事"),
    ("shen me yi si", "什么意思"),
    ("yi si", "意思"),
    ("wen ti", "问题"),
    ("ban fa", "办法"),
    ("jie jue", "解决"),
    ("cheng gong", "成功"),
    ("shi bai", "失败"),
    ("wan cheng", "完成"),
    ("kai shi", "开始"),
    ("jie shu", "结束"),
    ("ji xu", "继续"),
    ("zan ting", "暂停"),
    ("qu xiao", "取消"),
    ("que ding", "确定"),
    ("que ren", "确认"),
    ("xuan ze", "选择"),
    ("xiu gai", "修改"),
    ("shan chu", "删除"),
    ("tian jia", "添加"),
    ("cha kan", "查看"),
    ("fa song", "发送"),
    ("xiao xi", "消息"),
    ("liao tian", "聊天"),
    ("si liao", "私聊"),
    ("shi jie", "世界"),
    ("pin dao", "频道"),
    ("gong gao", "公告"),
    ("huo dong", "活动"),
    ("xi tong", "系统"),
    ("shou ji", "手机"),
    ("dian nao", "电脑"),
    ("wang luo", "网络"),
    ("lian xi", "联系"),
    ("fang shi", "方式"),
    // --- MopO Community & Account / Login ---
    ("mao pao", "冒泡"),
    ("she qu", "社区"),
    ("mao pao she qu", "冒泡社区"),
    ("mao pao wang you", "冒泡网游"),
    ("wang you", "网游"),
    ("you xi", "游戏"),
    ("zhang hao", "账号"),
    ("mi ma", "密码"),
    ("deng lu", "登录"),
    ("zhu ce", "注册"),
    ("tui chu", "退出"),
    ("fu wu qi", "服务器"),
    ("xian lu", "线路"),
    ("ka dun", "卡顿"),
    ("diao xian", "掉线"),
    ("chong lian", "重连"),
    ("geng xin", "更新"),
    ("xia zai", "下载"),
    ("an zhuang", "安装"),
    ("she zhi", "设置"),
    ("jiao se", "角色"),
    ("ni cheng", "昵称"),
    ("ming zi", "名字"),
    // --- Online MMORPG core chat vocabulary ---
    ("zu dui", "组队"),
    ("jin zu", "进组"),
    ("la wo", "拉我"),
    ("dai wo", "带我"),
    ("dai ni", "带你"),
    ("qiu dai", "求带"),
    ("bang mang", "帮忙"),
    ("bang wo", "帮我"),
    ("bang pai", "帮派"),
    ("gong hui", "公会"),
    ("jia zu", "家族"),
    ("men pai", "门派"),
    ("guo jia", "国家"),
    ("zhen ying", "阵营"),
    ("lian meng", "联盟"),
    ("hao you", "好友"),
    ("jia hao you", "加好友"),
    ("shua guai", "刷怪"),
    ("da guai", "打怪"),
    ("lian ji", "练级"),
    ("sheng ji", "升级"),
    ("man ji", "满级"),
    ("jing yan", "经验"),
    ("ren wu", "任务"),
    ("zhu xian", "主线"),
    ("zhi xian", "支线"),
    ("ri chang", "日常"),
    ("fu ben", "副本"),
    ("shua fu ben", "刷副本"),
    ("da fu ben", "打副本"),
    ("lai ren", "来人"),
    ("que ren", "缺人"),
    ("cha yi ge", "差一个"),
    ("man ren", "满人"),
    ("kai da", "开打"),
    ("ji he", "集合"),
    ("che tui", "撤退"),
    ("pao lu", "跑路"),
    ("jiu ming", "救命"),
    ("jiu wo", "救我"),
    ("si le", "死了"),
    ("gua le", "挂了"),
    ("ying le", "赢了"),
    ("shu le", "输了"),
    ("tai qiang le", "太强了"),
    ("da bu guo", "打不过"),
    ("hao nan", "好难"),
    ("jiao yi", "交易"),
    ("bai tan", "摆摊"),
    ("pai mai", "拍卖"),
    ("shou gou", "收购"),
    ("chu shou", "出售"),
    ("huan gou", "换购"),
    ("chong zhi", "充值"),
    ("yuan bao", "元宝"),
    ("jin bi", "金币"),
    ("yin liang", "银两"),
    ("tong bi", "铜币"),
    ("zhuang bei", "装备"),
    ("wu qi", "武器"),
    ("fang ju", "防具"),
    ("shi pin", "饰品"),
    ("yi fu", "衣服"),
    ("tou kui", "头盔"),
    ("xie zi", "鞋子"),
    ("jie zhi", "戒指"),
    ("xiang lian", "项链"),
    ("bao shi", "宝石"),
    ("qiang hua", "强化"),
    ("jing lian", "精炼"),
    ("he cheng", "合成"),
    ("da zao", "打造"),
    ("fen jie", "分解"),
    ("jian ding", "鉴定"),
    ("ji pin", "极品"),
    ("shen qi", "神器"),
    ("tao zhuang", "套装"),
    ("shu xing", "属性"),
    ("gong ji", "攻击"),
    ("fang yu", "防御"),
    ("xue liang", "血量"),
    ("lan liang", "蓝量"),
    ("bao ji", "暴击"),
    ("shan bi", "闪避"),
    ("ming zhong", "命中"),
    ("su du", "速度"),
    ("ji neng", "技能"),
    ("xin fa", "心法"),
    ("zhao shi", "招式"),
    ("da zhao", "大招"),
    ("jia xue", "加血"),
    ("hui xue", "回血"),
    ("fu huo", "复活"),
    ("yao pin", "药品"),
    ("hong yao", "红药"),
    ("lan yao", "蓝药"),
    ("chong wu", "宠物"),
    ("bao bao", "宝宝"),
    ("zuo qi", "坐骑"),
    ("chi bang", "翅膀"),
    ("shi zhuang", "时装"),
    ("cheng hao", "称号"),
    ("bei bao", "背包"),
    ("cang ku", "仓库"),
    ("shang dian", "商店"),
    ("shang cheng", "商城"),
    ("di tu", "地图"),
    ("chuan song", "传送"),
    ("hui cheng", "回城"),
    ("zuo biao", "坐标"),
    ("an quan qu", "安全区"),
    ("ye wai", "野外"),
    ("cheng men", "城门"),
    ("zhu cheng", "主城"),
    ("zhan chang", "战场"),
    ("jing ji chang", "竞技场"),
    ("qie cuo", "切磋"),
    ("dan tiao", "单挑"),
    ("qun ou", "群殴"),
    ("qiang guai", "抢怪"),
    ("gua ji", "挂机"),
    ("zi dong", "自动"),
    ("shou dong", "手动"),
    ("jing ying", "精英"),
    ("xiao guai", "小怪"),
    ("diao luo", "掉落"),
    ("bao le", "爆了"),
    ("chu huo", "出货"),
    ("yun qi", "运气"),
    ("jie hun", "结婚"),
    ("fu qi", "夫妻"),
    ("shi tu", "师徒"),
    ("jie bai", "结拜"),
    ("pai hang", "排行"),
    ("bang dan", "榜单"),
    ("di yi", "第一"),
    ("di er", "第二"),
    ("di san", "第三"),
    ("jia qun", "加群"),
    // --- MopO Official Games & Wuxia / Xianxia terms ---
    ("xian jian", "仙剑"),
    ("xian jian wen qing", "仙剑问情"),
    ("wen qing", "问情"),
    ("tian long", "天龙"),
    ("tian long ba bu", "天龙八部"),
    ("zhu jian", "诛剑"),
    ("zhu jian qi xia zhuan", "诛剑奇侠传"),
    ("cang shen jie", "苍神劫"),
    ("huan xiang san guo", "幻想三国"),
    ("san guo", "三国"),
    ("zhan chang nv shen", "战场女神"),
    ("nv shen", "女神"),
    ("ao jian xian zun", "傲剑仙尊"),
    ("zhu gong kuai pao", "主公快跑"),
    ("jiang hu", "江湖"),
    ("wu lin", "武林"),
    ("xian xia", "仙侠"),
    ("xia ke", "侠客"),
    ("ying xiong", "英雄"),
    ("zhan shen", "战神"),
    ("wang zhe", "王者"),
    ("tian xia", "天下"),
    ("wu shuang", "无双"),
    ("feng yun", "风云"),
    ("chuan shuo", "传说"),
    ("shen hua", "神话"),
    ("xing chen", "星辰"),
    ("meng huan", "梦幻"),
    ("cang qiong", "苍穹"),
    ("jiu zhou", "九州"),
    ("jian ke", "剑客"),
    ("fa shi", "法师"),
    ("dao shi", "道士"),
    ("zhan shi", "战士"),
    ("ci ke", "刺客"),
    ("gong shou", "弓手"),
    ("yi sheng", "医生"),
    ("nai ma", "奶妈"),
    ("shu chu", "输出"),
    ("tan ke", "坦克"),
    ("rou dun", "肉盾"),
    ("kong zhi", "控制"),
    ("fu zhu", "辅助"),
    // --- Extra high-frequency 2-char everyday words ---
    ("zhong guo", "中国"),
    ("bei jing", "北京"),
    ("shang hai", "上海"),
    ("guang zhou", "广州"),
    ("shen zhen", "深圳"),
    ("hang zhou", "杭州"),
    ("cheng du", "成都"),
    ("nan jing", "南京"),
    ("wu han", "武汉"),
    ("zhong qing", "重庆"),
    ("gong zuo", "工作"),
    ("sheng huo", "生活"),
    ("xue xi", "学习"),
    ("yi yuan", "医院"),
    ("xue xiao", "学校"),
    ("gong si", "公司"),
    ("lao shi", "老师"),
    ("tong xue", "同学"),
    ("tong shi", "同事"),
    ("jia ren", "家人"),
    ("ba ba", "爸爸"),
    ("ma ma", "妈妈"),
    ("ge ge", "哥哥"),
    ("jie jie", "姐姐"),
    ("di di", "弟弟"),
    ("mei mei", "妹妹"),
    ("hai zi", "孩子"),
    ("nan ren", "男人"),
    ("nv ren", "女人"),
    ("shuai ge", "帅哥"),
    ("mei nv", "美女"),
    ("tian qi", "天气"),
    ("xia yu", "下雨"),
    ("tai yang", "太阳"),
    ("yue liang", "月亮"),
    ("xing xing", "星星"),
    ("dong xi", "东西"),
    ("di fang", "地方"),
    ("shi qing", "事情"),
    ("qing kuang", "情况"),
    ("yuan yin", "原因"),
    ("jie guo", "结果"),
    ("fang fa", "方法"),
    ("ji hui", "机会"),
    ("tiao jian", "条件"),
    ("biao zhun", "标准"),
    ("yao qiu", "要求"),
    ("ji hua", "计划"),
    ("mu biao", "目标"),
    ("cheng ji", "成绩"),
    ("shui ping", "水平"),
    ("neng li", "能力"),
    ("tai du", "态度"),
    ("xi wang", "希望"),
    ("xiang xin", "相信"),
    ("dan xin", "担心"),
    ("fang xin", "放心"),
    ("guan xin", "关心"),
    ("kai wan xiao", "开玩笑"),
    ("wan xiao", "玩笑"),
    ("sheng qi", "生气"),
    ("nan guo", "难过"),
    ("shang xin", "伤心"),
    ("hai pa", "害怕"),
    ("jin zhang", "紧张"),
    ("fang song", "放松"),
    ("ji dong", "激动"),
    ("gan dong", "感动"),
    ("man yi", "满意"),
    ("shi wang", "失望"),
    ("hou hui", "后悔"),
    ("bao qian", "抱歉"),
    ("yuan liang", "原谅"),
    ("li jie", "理解"),
    ("ming bai", "明白"),
    ("qing chu", "清楚"),
    ("ji de", "记得"),
    ("wang ji", "忘记"),
    ("wang le", "忘了"),
    ("fa xian", "发现"),
    ("zhao dao", "找到"),
    ("kan dao", "看到"),
    ("ting dao", "听到"),
    ("xiang dao", "想到"),
    ("zuo dao", "做到"),
    ("de dao", "得到"),
    ("na dao", "拿到"),
    ("mai dao", "买到"),
    ("shou dao", "收到"),
    ("chu lai", "出来"),
    ("jin lai", "进来"),
    ("guo lai", "过来"),
    ("shang lai", "上来"),
    ("xia lai", "下来"),
    ("qi lai", "起来"),
    ("chu qu", "出去"),
    ("jin qu", "进去"),
    ("guo qu", "过去"),
    ("shang qu", "上去"),
    ("xia qu", "下去"),
    ("hui qu", "回去"),
    ("kai men", "开门"),
    ("guan men", "关门"),
    ("shang xian", "上线"),
    ("xia xian", "下线"),
    ("zai xian", "在线"),
    ("li xian", "离线"),
    ("si xin", "私信"),
    ("hui fu", "回复"),
    ("ping lun", "评论"),
    ("dian zan", "点赞"),
    ("fen xiang", "分享"),
    ("shou cang", "收藏"),
    ("guan zhu", "关注"),
    ("qu guan", "取关"),
    ("la hei", "拉黑"),
    ("ju bao", "举报"),
    ("ke fu", "客服"),
    ("guan fang", "官方"),
    ("ban ben", "版本"),
    ("gong neng", "功能"),
    ("ti yan", "体验"),
    ("liu chang", "流畅"),
    ("wen ding", "稳定"),
    ("an quan", "安全"),
    ("kuai su", "快速"),
    ("fang bian", "方便"),
    ("shi yong", "实用"),
    ("wan mei", "完美"),
    ("jing cai", "精彩"),
    ("jing dian", "经典"),
    ("hui yi", "回忆"),
    ("qing chun", "青春"),
    ("tong nian", "童年"),
];

/// Curated conversational next-char associations supplementing PHRASE_TABLE prefix mining.
static SINGLE_ASSOC_TABLE: &[(&str, &str)] = &[
    ("我", "们的是在也要去想爱给看说来会能"),
    ("你", "好们在是要去的吗呢看说来去会能"),
    ("他", "们的是在也去来说会能"),
    ("她", "们的是在也去来说会能"),
    ("不", "是会要能用好错知行对懂怕行"),
    ("没", "有事关系问题法钱人空"),
    ("好", "的啊吗呀吧玩看不久多"),
    ("在", "吗哪这里家线干做看等"),
    ("去", "哪吧了做打刷看买找玩"),
    ("来", "了人吧看这帮带找玩"),
    ("是", "的吗不哪谁啥啊呢吧"),
    ("有", "人吗钱没空点啥些"),
    ("要", "不要去买吗钱打刷看"),
    ("想", "你去要买玩打问看"),
    ("可", "以能惜爱怕不"),
    ("会", "不会的吗去来玩打"),
    ("能", "不能去来打刷带帮"),
    ("给", "我你他她点个钱吧"),
    ("看", "看下不见着到吧了"),
    ("说", "话的了啥嘛吧呢"),
    ("做", "什么任务完好了吗"),
    ("打", "怪副本架不过输赢开"),
    ("刷", "怪副本经验图级钱"),
    ("组", "队吗人我一起"),
    ("加", "油好友帮入血群我"),
    ("帮", "忙我派你一下"),
    ("带", "我你一下刷练过"),
    ("等", "一下我会儿着待级"),
    ("快", "点来去跑走乐速"),
    ("慢", "点走来慢"),
    ("大", "家哥姐佬神小好门"),
    ("小", "心姐妹弟怪号时"),
    ("太", "好了贵强难多卡慢棒"),
    ("真", "的好假棒强牛厉害"),
    ("很", "好多个快强难大"),
    ("这", "个里样些边儿次"),
    ("那", "个里样些边儿次"),
    ("哪", "里个边儿去服区"),
    ("什", "么事区服"),
    ("怎", "么样办卖去走打"),
    ("为", "什么了啥"),
    ("谢", "谢你了大佬哥姐"),
    ("对", "不起的呀吧了"),
    ("请", "问进帮加带"),
    ("再", "见来次去等"),
    ("一", "下起直点定个般样共会"),
    ("两", "个次天人"),
    ("三", "个国次天人"),
    ("几", "级个点次人"),
    ("多", "少钱久大好"),
    ("情", "伤感义缘况侣"),
    ("爱", "痛情你护好"),
    ("仙", "剑侠女界尊魔"),
    ("天", "龙下空生气冷热"),
    ("剑", "客侠问情尊"),
    ("战", "场神士斗力"),
    ("副", "本门口"),
    ("任", "务何"),
    ("装", "备甲"),
    ("武", "器林功侠"),
    ("宠", "物爱"),
    ("经", "验常"),
    ("升", "级阶"),
    ("挂", "机了掉"),
    ("掉", "线落了"),
    ("充", "值电"),
    ("元", "宝气"),
    ("金", "币子"),
    ("交", "易友换"),
    ("世", "界纪"),
    ("好", "友的吗吧玩看"),
];

/// Standard Mandarin Pinyin syllables (ordered with highest-frequency syllables first
/// to resolve T9 collisions naturally). All characters are standard GB2312/BMP Hanzi.
static PINYIN_TABLE: &[PinyinEntry] = &[
    // --- Highest-frequency conversational & RPG syllables (collision winners first) ---
    PinyinEntry { pinyin: "de", chars: "的得地德底" },
    PinyinEntry { pinyin: "yi", chars: "一以已意义衣医依移艺易异益亿议译翼遗仪宜疑忆抑椅亦疫" },
    PinyinEntry { pinyin: "shi", chars: "是时事世使十市实师室式试视始示士势适石食史识失释诗施湿狮氏逝饰" },
    PinyinEntry { pinyin: "bu", chars: "不部步布补捕怖簿哺埠堡" },
    PinyinEntry { pinyin: "wo", chars: "我握卧窝沃蜗涡喔" },
    PinyinEntry { pinyin: "ni", chars: "你尼泥拟逆匿腻妮呢霓" },
    PinyinEntry { pinyin: "ta", chars: "他她它塔踏塌拓榻沓" },
    PinyinEntry { pinyin: "le", chars: "了乐勒肋" },
    PinyinEntry { pinyin: "zai", chars: "在再载灾宰栽哉仔" },
    PinyinEntry { pinyin: "you", chars: "有又由友游右优油邮犹幼诱忧悠幽尤佑釉" },
    PinyinEntry { pinyin: "ren", chars: "人认任仁忍刃韧妊纫" },
    PinyinEntry { pinyin: "zhe", chars: "这着者折哲遮浙蔗辙" },
    PinyinEntry { pinyin: "ge", chars: "个哥歌各格割隔革阁葛鸽搁戈胳蛤" },
    PinyinEntry { pinyin: "hao", chars: "好号豪毫浩耗郝皓嚎" },
    PinyinEntry { pinyin: "da", chars: "大打达答搭瘩沓" },
    PinyinEntry { pinyin: "lai", chars: "来赖莱睐" },
    PinyinEntry { pinyin: "qu", chars: "去取区趣曲驱屈趋渠娶躯蛆" },
    PinyinEntry { pinyin: "ma", chars: "吗妈马麻码骂嘛玛抹" },
    PinyinEntry { pinyin: "na", chars: "那拿哪纳呐娜钠" },
    PinyinEntry { pinyin: "ba", chars: "吧把八爸拔霸坝罢巴芭疤靶笆" },
    PinyinEntry { pinyin: "men", chars: "们门闷焖" },
    PinyinEntry { pinyin: "mei", chars: "没美每妹煤眉梅媒枚魅霉玫镁" },
    PinyinEntry { pinyin: "hen", chars: "很恨狠痕" },
    PinyinEntry { pinyin: "dou", chars: "都斗豆逗抖兜陡窦" },
    PinyinEntry { pinyin: "jiu", chars: "就九久旧救酒究纠舅灸疚" },
    PinyinEntry { pinyin: "hui", chars: "会回挥灰辉汇毁惠绘慧悔贿秽徽" },
    PinyinEntry { pinyin: "yao", chars: "要药咬腰摇耀邀遥妖窑尧谣肴" },
    PinyinEntry { pinyin: "shuo", chars: "说硕烁朔" },
    PinyinEntry { pinyin: "kan", chars: "看砍刊勘堪侃坎" },
    PinyinEntry { pinyin: "xiang", chars: "想向像象相乡香箱响享项详降祥巷橡翔" },
    PinyinEntry { pinyin: "xiao", chars: "小笑校效消晓肖销削宵哮萧硝嚣" },
    PinyinEntry { pinyin: "shen", chars: "什神身深甚申伸审慎参渗肾绅呻" },
    PinyinEntry { pinyin: "me", chars: "么" },
    PinyinEntry { pinyin: "ne", chars: "呢呐" },
    PinyinEntry { pinyin: "neng", chars: "能" },
    PinyinEntry { pinyin: "wei", chars: "为位未微围维威违伟危尾委卫味喂慰伪胃唯纬畏" },
    PinyinEntry { pinyin: "shang", chars: "上商伤尚赏晌" },
    PinyinEntry { pinyin: "xia", chars: "下夏吓峡狭瞎霞侠暇辖虾匣" },
    PinyinEntry { pinyin: "zhong", chars: "中重种众终钟忠仲肿衷" },
    PinyinEntry { pinyin: "guo", chars: "国过果锅郭裹" },
    PinyinEntry { pinyin: "dao", chars: "到道刀倒岛导盗稻悼捣祷蹈" },
    PinyinEntry { pinyin: "gei", chars: "给" },
    PinyinEntry { pinyin: "he", chars: "和合河何核喝盒贺荷赫鹤禾褐吓" },
    PinyinEntry { pinyin: "ke", chars: "可科客克课刻颗渴壳咳棵苛坷磕" },
    PinyinEntry { pinyin: "ye", chars: "也夜业爷野叶页液邪耶椰掖" },
    PinyinEntry { pinyin: "hai", chars: "还海害孩亥骇骸" },
    PinyinEntry { pinyin: "dui", chars: "对队堆兑" },
    PinyinEntry { pinyin: "zu", chars: "组足族租阻祖诅卒" },
    PinyinEntry { pinyin: "shua", chars: "刷耍" },
    PinyinEntry { pinyin: "guai", chars: "怪乖拐" },
    PinyinEntry { pinyin: "fu", chars: "副服福付父富复负扶府夫辅符附腐浮妇幅肤佛腹抚覆赴" },
    PinyinEntry { pinyin: "ben", chars: "本奔笨苯" },
    PinyinEntry { pinyin: "bang", chars: "帮绑棒榜邦旁镑膀" },
    PinyinEntry { pinyin: "qian", chars: "钱前千签欠浅迁牵谦潜铅嵌遣歉虔" },
    PinyinEntry { pinyin: "mai", chars: "买卖麦迈埋脉" },
    PinyinEntry { pinyin: "deng", chars: "等灯登邓凳瞪蹬" },
    PinyinEntry { pinyin: "ji", chars: "级几机记技己及给极击集即既急际继纪季激计基绩寄寂挤剂吉籍疾忌肌" },
    PinyinEntry { pinyin: "li", chars: "里力理立利离历丽例礼励李厉粒莉梨璃黎厘俐砾栗" },
    PinyinEntry { pinyin: "qi", chars: "起气期其七齐奇器企弃汽旗妻骑棋启欺漆戚祈岂歧" },
    PinyinEntry { pinyin: "si", chars: "死四思司丝私似寺斯饲撕肆" },
    PinyinEntry { pinyin: "zhi", chars: "知只之直制指至治志质值支职纸止智枝执址植织汁芝脂殖掷" },
    PinyinEntry { pinyin: "zi", chars: "自字子资紫姿仔滋咨姊籽" },
    PinyinEntry { pinyin: "xi", chars: "西喜戏息希系习洗细吸惜稀析席袭夕悉溪膝锡晰熄" },
    PinyinEntry { pinyin: "yu", chars: "与于语遇雨鱼玉育预域余欲宇愈羽狱誉喻娱御愉郁渔愚" },
    PinyinEntry { pinyin: "wu", chars: "无五物务武午舞屋误恶雾污乌吴悟吾伍巫勿侮" },
    PinyinEntry { pinyin: "xu", chars: "需许续须序虚徐叙蓄绪婿旭嘘" },
    PinyinEntry { pinyin: "du", chars: "都度读独毒渡赌堵肚督杜镀" },
    PinyinEntry { pinyin: "hu", chars: "互护呼胡湖户虎忽乎糊狐壶弧" },
    PinyinEntry { pinyin: "gu", chars: "古故固顾股骨鼓谷估孤姑雇菇辜" },
    PinyinEntry { pinyin: "hua", chars: "话花化画华划滑哗猾" },
    PinyinEntry { pinyin: "gua", chars: "挂刮瓜寡褂" },
    PinyinEntry { pinyin: "gui", chars: "鬼贵归规桂柜跪轨闺龟瑰" },
    PinyinEntry { pinyin: "jia", chars: "加家价假架驾甲佳嫁夹嘉稼茄颊" },
    PinyinEntry { pinyin: "jian", chars: "剑见间件建简坚减检渐健尖剪监箭肩兼荐舰鉴碱践贱" },
    PinyinEntry { pinyin: "jiao", chars: "叫教交角脚觉较胶焦郊骄娇浇轿缴嚼" },
    PinyinEntry { pinyin: "jin", chars: "进金今近紧尽禁斤劲锦浸津谨巾筋" },
    PinyinEntry { pinyin: "ju", chars: "局具居举剧聚据句距拒巨俱菊拘锯" },
    PinyinEntry { pinyin: "lu", chars: "路录陆露炉鹿鲁律绿芦卢颅赂" },
    PinyinEntry { pinyin: "ku", chars: "苦酷哭库裤枯窟" },
    PinyinEntry { pinyin: "lv", chars: "绿率旅律虑履屡驴氯" },
    PinyinEntry { pinyin: "mi", chars: "秘米密迷谜蜜觅弥眯靡" },
    PinyinEntry { pinyin: "shu", chars: "数书属术树输熟叔鼠暑舒束疏竖殊蔬" },
    PinyinEntry { pinyin: "qiu", chars: "求球秋丘囚酋" },
    PinyinEntry { pinyin: "shan", chars: "山闪善删衫扇陕擅珊膳" },
    PinyinEntry { pinyin: "qiao", chars: "巧桥敲悄瞧翘乔侨鞘" },
    PinyinEntry { pinyin: "shao", chars: "少烧绍稍哨梢勺芍" },
    PinyinEntry { pinyin: "she", chars: "设社射涉舍蛇摄奢舌" },
    PinyinEntry { pinyin: "re", chars: "热惹" },
    PinyinEntry { pinyin: "gao", chars: "高告搞稿糕膏羔" },
    PinyinEntry { pinyin: "han", chars: "汉喊含汗寒韩旱涵焊罕憾" },
    PinyinEntry { pinyin: "gan", chars: "干感敢赶甘肝杆柑尴" },
    PinyinEntry { pinyin: "gen", chars: "跟根" },
    PinyinEntry { pinyin: "ha", chars: "哈蛤" },
    PinyinEntry { pinyin: "ga", chars: "嘎尬" },
    PinyinEntry { pinyin: "bi", chars: "比必币笔闭避壁臂毕碧鼻蔽彼逼" },
    PinyinEntry { pinyin: "ai", chars: "爱哀矮挨碍埃癌蔼" },
    PinyinEntry { pinyin: "ci", chars: "次此词辞刺慈磁瓷赐雌" },
    PinyinEntry { pinyin: "fa", chars: "发法罚乏伐阀筏" },
    PinyinEntry { pinyin: "di", chars: "的地第底低敌弟递帝滴堤笛蒂" },
    PinyinEntry { pinyin: "kai", chars: "开凯慨楷" },
    PinyinEntry { pinyin: "lao", chars: "老劳牢捞姥涝" },
    PinyinEntry { pinyin: "lan", chars: "蓝兰懒拦栏览烂篮揽缆" },
    PinyinEntry { pinyin: "kao", chars: "靠考烤拷" },
    PinyinEntry { pinyin: "lian", chars: "连练联脸恋链怜廉莲炼" },
    PinyinEntry { pinyin: "liao", chars: "聊了料疗辽廖撩" },
    PinyinEntry { pinyin: "lin", chars: "林临邻淋琳磷凛" },
    PinyinEntry { pinyin: "liu", chars: "六流留刘柳溜硫榴" },
    PinyinEntry { pinyin: "nin", chars: "您" },
    PinyinEntry { pinyin: "min", chars: "民敏闽抿悯皿" },
    PinyinEntry { pinyin: "nai", chars: "奶耐乃奈" },
    PinyinEntry { pinyin: "nei", chars: "内" },
    PinyinEntry { pinyin: "pi", chars: "皮批匹披疲辟脾劈啤屁" },
    PinyinEntry { pinyin: "ri", chars: "日" },
    PinyinEntry { pinyin: "san", chars: "三散伞" },
    PinyinEntry { pinyin: "pan", chars: "盘判盼攀叛畔" },
    PinyinEntry { pinyin: "pao", chars: "跑泡炮抛袍咆" },
    PinyinEntry { pinyin: "ran", chars: "然染燃" },
    PinyinEntry { pinyin: "sao", chars: "扫嫂骚" },
    PinyinEntry { pinyin: "rao", chars: "绕扰饶" },
    PinyinEntry { pinyin: "su", chars: "速素苏诉宿俗肃塑粟" },
    PinyinEntry { pinyin: "ru", chars: "如入乳辱儒茹" },
    PinyinEntry { pinyin: "pu", chars: "普扑铺谱朴葡瀑蒲" },
    PinyinEntry { pinyin: "wai", chars: "外歪" },
    PinyinEntry { pinyin: "yan", chars: "眼言演严研烟验颜沿盐延岩燕艳焰咽掩厌宴" },
    PinyinEntry { pinyin: "wan", chars: "玩完万晚碗弯湾顽丸挽腕" },
    PinyinEntry { pinyin: "zao", chars: "早造遭糟灶枣澡噪燥" },
    PinyinEntry { pinyin: "zan", chars: "赞咱暂攒" },
    PinyinEntry { pinyin: "ya", chars: "呀压牙亚雅押鸭芽崖哑鸦" },
    PinyinEntry { pinyin: "za", chars: "杂砸咱扎" },
    PinyinEntry { pinyin: "xian", chars: "仙先现线险限显鲜县献闲贤弦咸陷掀嫌" },
    PinyinEntry { pinyin: "zhao", chars: "找照招着朝赵召罩兆沼" },
    PinyinEntry { pinyin: "zhan", chars: "战站占展斩粘沾崭盏栈" },
    PinyinEntry { pinyin: "zhang", chars: "张长章掌涨帐账障丈杖彰" },
    PinyinEntry { pinyin: "zhu", chars: "主住助注祝著猪珠逐煮柱筑驻嘱" },
    PinyinEntry { pinyin: "xiu", chars: "修休秀袖绣锈嗅羞" },
    PinyinEntry { pinyin: "zou", chars: "走奏" },
    PinyinEntry { pinyin: "yo", chars: "哟" },
    PinyinEntry { pinyin: "pen", chars: "喷盆" },
    PinyinEntry { pinyin: "sen", chars: "森" },
    PinyinEntry { pinyin: "pa", chars: "怕爬拍帕趴扒" },
    PinyinEntry { pinyin: "sa", chars: "洒撒萨" },
    PinyinEntry { pinyin: "hei", chars: "黑嘿" },
    PinyinEntry { pinyin: "lia", chars: "俩" },
    PinyinEntry { pinyin: "nen", chars: "嫩" },
    // --- Full A–Z Mandarin Pinyin table (remaining syllables) ---
    PinyinEntry { pinyin: "a", chars: "啊阿呵腌" },
    PinyinEntry { pinyin: "an", chars: "安按暗案岸俺胺鞍" },
    PinyinEntry { pinyin: "ang", chars: "昂肮" },
    PinyinEntry { pinyin: "ao", chars: "奥傲熬澳凹袄拗" },
    PinyinEntry { pinyin: "bai", chars: "白百败摆拜柏" },
    PinyinEntry { pinyin: "ban", chars: "办半班版般板伴搬扮颁斑瓣" },
    PinyinEntry { pinyin: "bao", chars: "宝保报包爆抱暴薄饱胞剥雹" },
    PinyinEntry { pinyin: "bei", chars: "被北备背倍杯悲碑辈卑贝" },
    PinyinEntry { pinyin: "beng", chars: "崩蹦泵绷" },
    PinyinEntry { pinyin: "bian", chars: "变边便编遍辩鞭贬扁辨" },
    PinyinEntry { pinyin: "biao", chars: "表标镖彪" },
    PinyinEntry { pinyin: "bie", chars: "别憋瘪" },
    PinyinEntry { pinyin: "bin", chars: "宾滨彬濒鬓" },
    PinyinEntry { pinyin: "bing", chars: "并病兵冰饼柄秉" },
    PinyinEntry { pinyin: "bo", chars: "波博播伯拨薄脖驳泊勃菠" },
    PinyinEntry { pinyin: "ca", chars: "擦" },
    PinyinEntry { pinyin: "cai", chars: "才猜菜财彩采裁材踩" },
    PinyinEntry { pinyin: "can", chars: "参残惨餐灿惭蚕" },
    PinyinEntry { pinyin: "cang", chars: "苍藏仓沧舱" },
    PinyinEntry { pinyin: "cao", chars: "草操槽曹糙" },
    PinyinEntry { pinyin: "ce", chars: "测策侧册厕" },
    PinyinEntry { pinyin: "cen", chars: "参岑" },
    PinyinEntry { pinyin: "ceng", chars: "曾层蹭" },
    PinyinEntry { pinyin: "cha", chars: "差查茶插察叉岔刹茬" },
    PinyinEntry { pinyin: "chai", chars: "拆柴差钗" },
    PinyinEntry { pinyin: "chan", chars: "产缠禅铲蝉颤阐馋掺" },
    PinyinEntry { pinyin: "chang", chars: "长常场唱厂畅肠偿尝倡" },
    PinyinEntry { pinyin: "chao", chars: "超朝吵抄潮炒嘲巢" },
    PinyinEntry { pinyin: "che", chars: "车撤彻扯澈" },
    PinyinEntry { pinyin: "chen", chars: "陈沉称尘晨趁臣衬辰" },
    PinyinEntry { pinyin: "cheng", chars: "成城程称乘承诚撑橙惩呈澄" },
    PinyinEntry { pinyin: "chi", chars: "吃持迟池尺赤翅齿耻驰斥" },
    PinyinEntry { pinyin: "chong", chars: "冲充重虫宠崇涌" },
    PinyinEntry { pinyin: "chou", chars: "抽仇愁丑臭筹酬绸稠" },
    PinyinEntry { pinyin: "chu", chars: "出除处初触楚储厨础畜" },
    PinyinEntry { pinyin: "chuai", chars: "揣踹" },
    PinyinEntry { pinyin: "chuan", chars: "穿传船川串喘" },
    PinyinEntry { pinyin: "chuang", chars: "创窗床闯疮" },
    PinyinEntry { pinyin: "chui", chars: "吹锤垂炊" },
    PinyinEntry { pinyin: "chun", chars: "春纯唇蠢醇椿" },
    PinyinEntry { pinyin: "chuo", chars: "戳绰" },
    PinyinEntry { pinyin: "cong", chars: "从聪丛葱匆" },
    PinyinEntry { pinyin: "cou", chars: "凑" },
    PinyinEntry { pinyin: "cu", chars: "粗促醋簇" },
    PinyinEntry { pinyin: "cuan", chars: "窜篡攒" },
    PinyinEntry { pinyin: "cui", chars: "催脆翠摧粹" },
    PinyinEntry { pinyin: "cun", chars: "存村寸" },
    PinyinEntry { pinyin: "cuo", chars: "错措搓挫" },
    PinyinEntry { pinyin: "dai", chars: "带代待大戴袋呆贷歹逮" },
    PinyinEntry { pinyin: "dan", chars: "但单蛋担淡丹弹胆诞旦氮" },
    PinyinEntry { pinyin: "dang", chars: "当党挡档荡铛" },
    PinyinEntry { pinyin: "dei", chars: "得" },
    PinyinEntry { pinyin: "dian", chars: "点电店典殿垫颠巅惦奠淀" },
    PinyinEntry { pinyin: "diao", chars: "掉调吊雕钓叼" },
    PinyinEntry { pinyin: "die", chars: "跌叠蝶爹碟谍" },
    PinyinEntry { pinyin: "ding", chars: "定顶订丁盯钉鼎" },
    PinyinEntry { pinyin: "diu", chars: "丢" },
    PinyinEntry { pinyin: "dong", chars: "动东懂冬洞冻董" },
    PinyinEntry { pinyin: "duan", chars: "段断短端锻" },
    PinyinEntry { pinyin: "dun", chars: "顿盾蹲炖吨钝" },
    PinyinEntry { pinyin: "duo", chars: "多躲朵夺度堕舵哆" },
    PinyinEntry { pinyin: "e", chars: "额恶饿俄鹅哦扼遏厄" },
    PinyinEntry { pinyin: "ei", chars: "诶" },
    PinyinEntry { pinyin: "en", chars: "嗯恩" },
    PinyinEntry { pinyin: "er", chars: "而二儿耳尔饵" },
    PinyinEntry { pinyin: "fan", chars: "反翻烦饭范犯返凡泛繁番贩帆" },
    PinyinEntry { pinyin: "fang", chars: "放方房防访仿芳纺妨" },
    PinyinEntry { pinyin: "fei", chars: "飞非费废肥肺菲匪沸" },
    PinyinEntry { pinyin: "fen", chars: "分粉份纷奋愤芬氛坟焚" },
    PinyinEntry { pinyin: "feng", chars: "风封丰峰锋凤疯逢缝讽奉蜂" },
    PinyinEntry { pinyin: "fo", chars: "佛" },
    PinyinEntry { pinyin: "fou", chars: "否" },
    PinyinEntry { pinyin: "gai", chars: "该改概盖钙" },
    PinyinEntry { pinyin: "gang", chars: "刚钢港岗纲缸肛" },
    PinyinEntry { pinyin: "geng", chars: "更耕梗耿颈" },
    PinyinEntry { pinyin: "gong", chars: "攻功公工共供宫弓贡恭巩" },
    PinyinEntry { pinyin: "gou", chars: "够狗购构沟勾钩苟" },
    PinyinEntry { pinyin: "guan", chars: "关管官观馆贯惯冠罐" },
    PinyinEntry { pinyin: "guang", chars: "光广逛" },
    PinyinEntry { pinyin: "gun", chars: "滚棍" },
    PinyinEntry { pinyin: "hang", chars: "行航杭巷" },
    PinyinEntry { pinyin: "heng", chars: "横恒衡哼" },
    PinyinEntry { pinyin: "hong", chars: "红轰洪宏鸿虹哄弘" },
    PinyinEntry { pinyin: "hou", chars: "后候猴厚喉吼侯" },
    PinyinEntry { pinyin: "huai", chars: "坏怀淮徊" },
    PinyinEntry { pinyin: "huan", chars: "换还欢环患缓唤幻痪" },
    PinyinEntry { pinyin: "huang", chars: "黄皇慌荒晃谎煌簧" },
    PinyinEntry { pinyin: "hun", chars: "魂混婚昏浑荤" },
    PinyinEntry { pinyin: "huo", chars: "火活或货获伙祸霍豁" },
    PinyinEntry { pinyin: "jiang", chars: "将讲江奖降僵姜疆匠酱" },
    PinyinEntry { pinyin: "jie", chars: "界接解节结借姐街介阶戒杰洁截届劫竭" },
    PinyinEntry { pinyin: "jing", chars: "精经京景静警境镜惊竞净敬晶径劲茎" },
    PinyinEntry { pinyin: "jiong", chars: "窘炯" },
    PinyinEntry { pinyin: "juan", chars: "卷捐倦绢圈" },
    PinyinEntry { pinyin: "jue", chars: "决绝觉掘爵诀倔" },
    PinyinEntry { pinyin: "jun", chars: "军君均俊菌峻骏" },
    PinyinEntry { pinyin: "ka", chars: "卡咖喀" },
    PinyinEntry { pinyin: "kang", chars: "抗康慷扛" },
    PinyinEntry { pinyin: "ken", chars: "肯恳啃垦" },
    PinyinEntry { pinyin: "keng", chars: "坑吭" },
    PinyinEntry { pinyin: "kong", chars: "空控恐孔" },
    PinyinEntry { pinyin: "kou", chars: "口扣抠寇" },
    PinyinEntry { pinyin: "kua", chars: "跨夸垮" },
    PinyinEntry { pinyin: "kuai", chars: "快块会筷" },
    PinyinEntry { pinyin: "kuan", chars: "宽款" },
    PinyinEntry { pinyin: "kuang", chars: "狂矿框况旷筐" },
    PinyinEntry { pinyin: "kui", chars: "亏愧盔馈溃葵" },
    PinyinEntry { pinyin: "kun", chars: "困昆捆" },
    PinyinEntry { pinyin: "kuo", chars: "扩阔括" },
    PinyinEntry { pinyin: "la", chars: "拉啦辣落腊蜡" },
    PinyinEntry { pinyin: "lang", chars: "狼浪郎朗廊" },
    PinyinEntry { pinyin: "lei", chars: "雷累类泪垒勒" },
    PinyinEntry { pinyin: "leng", chars: "冷愣棱" },
    PinyinEntry { pinyin: "liang", chars: "两亮量良凉粮梁辆谅" },
    PinyinEntry { pinyin: "lie", chars: "烈列裂猎劣" },
    PinyinEntry { pinyin: "ling", chars: "灵领零令另铃凌岭龄陵" },
    PinyinEntry { pinyin: "long", chars: "龙隆笼拢聋" },
    PinyinEntry { pinyin: "lou", chars: "楼漏露搂篓" },
    PinyinEntry { pinyin: "luan", chars: "乱卵" },
    PinyinEntry { pinyin: "lve", chars: "略掠" },
    PinyinEntry { pinyin: "lun", chars: "论轮伦沦" },
    PinyinEntry { pinyin: "luo", chars: "落罗络洛逻锣裸螺" },
    PinyinEntry { pinyin: "man", chars: "满慢漫蛮瞒曼" },
    PinyinEntry { pinyin: "mang", chars: "忙盲茫芒莽" },
    PinyinEntry { pinyin: "mao", chars: "冒毛猫帽贸貌矛茅茂" },
    PinyinEntry { pinyin: "meng", chars: "梦猛盟萌蒙孟" },
    PinyinEntry { pinyin: "mian", chars: "面免棉眠绵勉" },
    PinyinEntry { pinyin: "miao", chars: "秒妙庙苗描瞄" },
    PinyinEntry { pinyin: "mie", chars: "灭蔑" },
    PinyinEntry { pinyin: "ming", chars: "名明命鸣铭冥" },
    PinyinEntry { pinyin: "miu", chars: "谬" },
    PinyinEntry { pinyin: "mo", chars: "魔摸模末莫默磨墨膜漠陌" },
    PinyinEntry { pinyin: "mou", chars: "某谋" },
    PinyinEntry { pinyin: "mu", chars: "目木母墓幕慕牧募穆" },
    PinyinEntry { pinyin: "nan", chars: "难男南" },
    PinyinEntry { pinyin: "nang", chars: "囊" },
    PinyinEntry { pinyin: "nao", chars: "脑闹恼挠" },
    PinyinEntry { pinyin: "nian", chars: "年念粘碾" },
    PinyinEntry { pinyin: "niang", chars: "娘酿" },
    PinyinEntry { pinyin: "niao", chars: "鸟尿" },
    PinyinEntry { pinyin: "nie", chars: "捏聂孽" },
    PinyinEntry { pinyin: "ning", chars: "宁凝拧" },
    PinyinEntry { pinyin: "niu", chars: "牛扭纽" },
    PinyinEntry { pinyin: "nong", chars: "弄农浓" },
    PinyinEntry { pinyin: "nou", chars: "耨" },
    PinyinEntry { pinyin: "nu", chars: "怒努奴" },
    PinyinEntry { pinyin: "nv", chars: "女" },
    PinyinEntry { pinyin: "nuan", chars: "暖" },
    PinyinEntry { pinyin: "nve", chars: "虐疟" },
    PinyinEntry { pinyin: "nuo", chars: "诺挪懦" },
    PinyinEntry { pinyin: "o", chars: "哦噢" },
    PinyinEntry { pinyin: "ou", chars: "偶欧区殴呕藕" },
    PinyinEntry { pinyin: "pai", chars: "派排拍牌徘" },
    PinyinEntry { pinyin: "pang", chars: "旁胖庞膀" },
    PinyinEntry { pinyin: "pei", chars: "配陪赔佩培沛" },
    PinyinEntry { pinyin: "peng", chars: "朋碰捧棚膨蓬" },
    PinyinEntry { pinyin: "pian", chars: "片骗偏篇便" },
    PinyinEntry { pinyin: "piao", chars: "票飘漂瓢" },
    PinyinEntry { pinyin: "pie", chars: "撇瞥" },
    PinyinEntry { pinyin: "pin", chars: "品拼贫频聘" },
    PinyinEntry { pinyin: "ping", chars: "平评瓶屏凭苹坪" },
    PinyinEntry { pinyin: "po", chars: "破迫泼坡婆颇魄" },
    PinyinEntry { pinyin: "pou", chars: "剖" },
    PinyinEntry { pinyin: "qia", chars: "卡恰掐" },
    PinyinEntry { pinyin: "qiang", chars: "强枪抢墙腔" },
    PinyinEntry { pinyin: "qie", chars: "切且窃怯" },
    PinyinEntry { pinyin: "qin", chars: "亲琴侵勤禽秦寝" },
    PinyinEntry { pinyin: "qing", chars: "情请青清轻庆晴倾氢" },
    PinyinEntry { pinyin: "qiong", chars: "穷琼" },
    PinyinEntry { pinyin: "quan", chars: "全权劝圈泉拳犬" },
    PinyinEntry { pinyin: "que", chars: "却缺确雀鹊" },
    PinyinEntry { pinyin: "qun", chars: "群裙" },
    PinyinEntry { pinyin: "rang", chars: "让嚷壤" },
    PinyinEntry { pinyin: "reng", chars: "扔仍" },
    PinyinEntry { pinyin: "rong", chars: "容荣融溶绒茸" },
    PinyinEntry { pinyin: "rou", chars: "肉柔揉" },
    PinyinEntry { pinyin: "ruan", chars: "软阮" },
    PinyinEntry { pinyin: "rui", chars: "锐瑞蕊" },
    PinyinEntry { pinyin: "run", chars: "润闰" },
    PinyinEntry { pinyin: "ruo", chars: "若弱" },
    PinyinEntry { pinyin: "sai", chars: "赛塞腮" },
    PinyinEntry { pinyin: "sang", chars: "丧桑嗓" },
    PinyinEntry { pinyin: "se", chars: "色涩瑟" },
    PinyinEntry { pinyin: "seng", chars: "僧" },
    PinyinEntry { pinyin: "sha", chars: "杀沙傻啥纱煞" },
    PinyinEntry { pinyin: "shai", chars: "晒筛" },
    PinyinEntry { pinyin: "shei", chars: "谁" },
    PinyinEntry { pinyin: "sheng", chars: "生声胜省升圣剩盛绳牲" },
    PinyinEntry { pinyin: "shou", chars: "手收守受首兽售瘦寿授" },
    PinyinEntry { pinyin: "shuai", chars: "帅摔甩衰率" },
    PinyinEntry { pinyin: "shuan", chars: "栓拴" },
    PinyinEntry { pinyin: "shuang", chars: "双爽霜" },
    PinyinEntry { pinyin: "shui", chars: "水谁睡税" },
    PinyinEntry { pinyin: "shun", chars: "顺瞬" },
    PinyinEntry { pinyin: "song", chars: "送松宋颂耸" },
    PinyinEntry { pinyin: "sou", chars: "搜艘嗽" },
    PinyinEntry { pinyin: "suan", chars: "算酸蒜" },
    PinyinEntry { pinyin: "sui", chars: "随岁碎虽遂髓" },
    PinyinEntry { pinyin: "sun", chars: "损孙笋" },
    PinyinEntry { pinyin: "suo", chars: "所锁缩索唆" },
    PinyinEntry { pinyin: "tai", chars: "太台态抬泰胎" },
    PinyinEntry { pinyin: "tan", chars: "谈探弹贪叹坦碳炭滩坛" },
    PinyinEntry { pinyin: "tang", chars: "堂唐糖汤躺烫趟" },
    PinyinEntry { pinyin: "tao", chars: "套逃讨桃淘涛陶" },
    PinyinEntry { pinyin: "te", chars: "特" },
    PinyinEntry { pinyin: "teng", chars: "疼腾藤" },
    PinyinEntry { pinyin: "ti", chars: "提体题替梯踢剔涕屉" },
    PinyinEntry { pinyin: "tian", chars: "天田添甜填" },
    PinyinEntry { pinyin: "tiao", chars: "条跳挑调" },
    PinyinEntry { pinyin: "tie", chars: "铁贴帖" },
    PinyinEntry { pinyin: "ting", chars: "听停厅挺庭亭艇" },
    PinyinEntry { pinyin: "tong", chars: "同通痛统铜童桶筒" },
    PinyinEntry { pinyin: "tou", chars: "头偷投透" },
    PinyinEntry { pinyin: "tu", chars: "图突土途徒屠涂吐兔" },
    PinyinEntry { pinyin: "tuan", chars: "团" },
    PinyinEntry { pinyin: "tui", chars: "退推腿" },
    PinyinEntry { pinyin: "tun", chars: "吞屯囤" },
    PinyinEntry { pinyin: "tuo", chars: "拖脱托妥拓驼" },
    PinyinEntry { pinyin: "wa", chars: "哇挖瓦娃袜蛙" },
    PinyinEntry { pinyin: "wang", chars: "王网忘望往亡旺汪妄" },
    PinyinEntry { pinyin: "wen", chars: "问文闻稳温吻蚊纹" },
    PinyinEntry { pinyin: "weng", chars: "翁嗡" },
    PinyinEntry { pinyin: "xie", chars: "谢写些鞋血邪斜协胁携械泄泻歇蝎" },
    PinyinEntry { pinyin: "xin", chars: "心新信辛欣薪芯锌" },
    PinyinEntry { pinyin: "xing", chars: "行性星兴形型醒幸姓刑" },
    PinyinEntry { pinyin: "xiong", chars: "兄雄凶胸熊" },
    PinyinEntry { pinyin: "xuan", chars: "选玄宣旋悬轩" },
    PinyinEntry { pinyin: "xue", chars: "学血雪穴削靴" },
    PinyinEntry { pinyin: "xun", chars: "寻迅训讯巡循勋旬" },
    PinyinEntry { pinyin: "yang", chars: "样阳养扬羊洋央氧仰痒" },
    PinyinEntry { pinyin: "yin", chars: "因引银音印隐饮阴吟姻" },
    PinyinEntry { pinyin: "ying", chars: "应英影赢营迎硬映樱鹰" },
    PinyinEntry { pinyin: "yong", chars: "用永勇拥泳涌庸" },
    PinyinEntry { pinyin: "yuan", chars: "元原员远院愿园源圆援缘怨" },
    PinyinEntry { pinyin: "yue", chars: "月约越乐阅跃岳" },
    PinyinEntry { pinyin: "yun", chars: "云运允晕韵匀孕" },
    PinyinEntry { pinyin: "zang", chars: "脏藏葬赃" },
    PinyinEntry { pinyin: "ze", chars: "则责择泽" },
    PinyinEntry { pinyin: "zei", chars: "贼" },
    PinyinEntry { pinyin: "zen", chars: "怎" },
    PinyinEntry { pinyin: "zeng", chars: "增曾赠" },
    PinyinEntry { pinyin: "zha", chars: "炸扎渣眨闸榨" },
    PinyinEntry { pinyin: "zhai", chars: "摘窄债宅斋" },
    PinyinEntry { pinyin: "zhen", chars: "真阵镇珍针振震诊枕" },
    PinyinEntry { pinyin: "zheng", chars: "正整证政争征挣症蒸" },
    PinyinEntry { pinyin: "zhou", chars: "周州洲舟轴昼咒粥" },
    PinyinEntry { pinyin: "zhua", chars: "抓爪" },
    PinyinEntry { pinyin: "zhuai", chars: "拽" },
    PinyinEntry { pinyin: "zhuan", chars: "转专传赚砖撰" },
    PinyinEntry { pinyin: "zhuang", chars: "装状撞壮庄妆桩" },
    PinyinEntry { pinyin: "zhui", chars: "追坠缀锥" },
    PinyinEntry { pinyin: "zhun", chars: "准" },
    PinyinEntry { pinyin: "zhuo", chars: "捉桌着卓拙琢" },
    PinyinEntry { pinyin: "zong", chars: "总宗踪纵棕" },
    PinyinEntry { pinyin: "zuan", chars: "钻" },
    PinyinEntry { pinyin: "zui", chars: "最嘴罪醉" },
    PinyinEntry { pinyin: "zun", chars: "尊遵" },
    PinyinEntry { pinyin: "zuo", chars: "做作坐左座昨佐" },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_prioritizes_common_chat_syllables_and_hanzi() {
        let ni = lookup_t9_pinyin("64");
        assert!(!ni.is_empty());
        assert_eq!(ni[0].pinyin, "ni");
        assert!(ni[0].chars.starts_with('你'));
        assert!(ni.iter().any(|e| e.pinyin == "mi"));

        let hao = lookup_t9_pinyin("426");
        assert_eq!(hao[0].pinyin, "hao");
        assert!(hao[0].chars.starts_with('好'));

        let wo = lookup_t9_pinyin("96");
        assert_eq!(wo[0].pinyin, "wo");
        assert!(wo[0].chars.starts_with('我'));

        let shi = lookup_t9_pinyin("744");
        assert_eq!(shi[0].pinyin, "shi");
        assert!(shi[0].chars.starts_with('是'));
    }

    #[test]
    fn continuous_multi_syllable_pinyin_and_composition_work() {
        // Single-syllable `-ao` words must never be shadowed by artificial `ha'o` splits
        assert_eq!(query_t9("426", None).candidates[0].text, "好");
        assert_eq!(query_t9("326", None).candidates[0].text, "到");

        // Exact 2-char phrases: "64426" -> 你好, "98384" -> 组队, "74824824" -> 刷怪
        let nh = query_t9("64426", None);
        assert_eq!(nh.candidates[0].text, "你好");
        assert_eq!(nh.candidates[0].consumed_digits, 5);
        // Partial single-char candidate also present consuming first 2 digits (`64`)
        assert!(nh
            .candidates
            .iter()
            .any(|c| c.text == "你" && c.consumed_digits == 2));

        let zd = query_t9("98384", None);
        assert_eq!(zd.candidates[0].text, "组队");
        assert_eq!(zd.candidates[0].consumed_digits, 5);

        let sg = query_t9("74824824", None);
        assert_eq!(sg.candidates[0].text, "刷怪");
        assert_eq!(sg.candidates[0].consumed_digits, 8);

        // Common two-character emotion/social words: 开心 (`524946`), 快乐 (`582453`)
        let kx = query_t9("524946", None);
        assert_eq!(kx.candidates[0].text, "开心");
        let kl = query_t9("582453", None);
        assert_eq!(kl.candidates[0].text, "快乐");

        // Dynamic multi-syllable composition not literally in PHRASE_TABLE:
        // "wo zai zu dui" = "9692498384" -> "我在组队"
        let wzzd = query_t9("9692498384", None);
        assert!(wzzd.valid);
        assert!(
            wzzd.candidates.iter().any(|c| c.text == "我在组队"),
            "expected composed phrase 我在组队, got {:?}",
            wzzd.candidates
        );
    }

    #[test]
    fn initials_shorthand_and_contextual_association_work() {
        // Initials shorthand: `76` (sm) -> `什么`, `59` (ky) -> `可以`, `2497` (bhys) -> `不好意思`
        assert!(query_t9("76", None).candidates.iter().any(|c| c.text == "什么"));
        assert!(query_t9("59", None).candidates.iter().any(|c| c.text == "可以"));
        assert!(query_t9("2497", None)
            .candidates
            .iter()
            .any(|c| c.text == "不好意思"));

        // Contextual next-word association
        let a_ni = associate_t9("你");
        assert!(a_ni.iter().any(|w| w == "好"), "assoc for 你: {a_ni:?}");
        assert!(a_ni.iter().any(|w| w == "们"), "assoc for 你: {a_ni:?}");

        let a_zu = associate_t9("一起组");
        assert!(a_zu.iter().any(|w| w == "队"), "assoc for 一起组: {a_zu:?}");

        let a_bh = associate_t9("不好");
        assert!(a_bh.iter().any(|w| w == "意思"), "assoc for 不好: {a_bh:?}");

        let a_qing = associate_t9("情");
        assert!(a_qing.iter().any(|w| w == "伤"), "assoc for 情: {a_qing:?}");
    }

    #[test]
    fn all_table_entries_are_valid_lowercase_ascii_and_bmp() {
        let mut seen = HashSet::new();
        for entry in PINYIN_TABLE {
            assert!(
                !entry.pinyin.is_empty()
                    && entry.pinyin.bytes().all(|b| b.is_ascii_lowercase()),
                "invalid pinyin {:?}",
                entry.pinyin
            );
            assert!(
                seen.insert(entry.pinyin),
                "duplicate pinyin entry {:?}",
                entry.pinyin
            );
            assert!(!entry.chars.is_empty(), "empty chars for {}", entry.pinyin);
            let mut seen_chars = HashSet::new();
            for ch in entry.chars.chars() {
                assert!((ch as u32) <= u16::MAX as u32, "non-BMP char {ch:?}");
                assert!(
                    seen_chars.insert(ch),
                    "duplicate char {ch:?} in pinyin {}",
                    entry.pinyin
                );
            }
        }
        // Validate all phrase table entries reference valid lowercase pinyin & BMP chars
        for &(py, word) in PHRASE_TABLE {
            assert!(!py.is_empty() && !word.is_empty());
            for syl in py.split_ascii_whitespace() {
                assert!(
                    seen.contains(syl),
                    "phrase {word:?} uses unknown syllable {syl:?}"
                );
            }
            for ch in word.chars() {
                assert!((ch as u32) <= u16::MAX as u32, "non-BMP char {ch:?} in {word:?}");
            }
        }
    }

    #[test]
    fn rejects_impossible_digit_sequences() {
        assert!(has_t9_match("94664")); // zhong
        assert!(has_t9_match("9692498384")); // wo zai zu dui
        assert!(!has_t9_match("7777777"));
    }
}
