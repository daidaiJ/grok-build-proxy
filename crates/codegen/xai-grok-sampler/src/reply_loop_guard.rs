//! Client-side in-stream reply loop guard.
//!
//! Ported from MiniMax Code's `packages/agent-core/src/pi-turn-runner/llm-reply-loop-guard.ts`
//! (https://github.com/MiniMax-AI/minimax-code, commit 83d6ef82, MIT License,
//! Copyright (c) 2026 MiniMax Code; see `THIRD-PARTY-NOTICES`).
//!
//! A model can fall into a loop it never leaves: its reasoning goes on as
//! "Now." "Writing." "Go." "Let me write." "OK." … with a word or two changing
//! between rounds, until the reply's token limit. The guard reads the reply's
//! reasoning and text as they stream and reports when either has become such a
//! loop, so a later revision can end the stream with an error instead of
//! running on.
//!
//! The reply is cut into units, its lines and sentences. A loop is a long run
//! of units that are nearly all the same few: of the last [`LOOP_WINDOW`]
//! units of a channel, no more than [`LOOP_DISTINCT`] different ones. Code, a
//! table, a list or a log differ line to line in their names, numbers and
//! cells, and a unit with no word and no emoji in it (a brace, a rule, a row of
//! hex or numbers) is not counted at all. An emoji counts as a word: a reply
//! stuck emitting the same emoji is a loop like any other. A loop with no
//! break in it ("mcp mcp mcp …", "🤯🤯🤯…") is read on its own once a unit
//! grows to [`UNIT_MOST`] characters. Such a run may also be marks alone, with
//! no letter, digit or emoji; those are read as a loop only when one short piece
//! repeats exactly, since a long line of a few marks can be a real answer
//! (Morse code, a Brainfuck program).

use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};

/// Units of a channel looked at.
pub const LOOP_WINDOW: usize = 256;
/// Most different units the window may hold and still be a loop; kept low so
/// ordinary repetitive output is further from the line.
pub const LOOP_DISTINCT: usize = 16;
/// How long a unit grows without a break before it is taken whole.
const UNIT_MOST: usize = 4096;
/// How much of a unit tells it apart.
const UNIT_KEPT: usize = 256;
/// Units cut at [`UNIT_MOST`] in a row, each the same few words, that are a loop.
const RUN_ON_UNITS: usize = 3;
/// Most different words a run-on loop has.
const RUN_ON_DISTINCT: usize = 8;

/// Which stream channel produced a reply loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyLoopChannel {
    Text,
    Reasoning,
}

impl ReplyLoopChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Reasoning => "reasoning",
        }
    }
}

/// One loop-guard crossing. Never carries more than a few short quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyLoopTrip {
    pub channel: ReplyLoopChannel,
    /// The different units, most frequent first (at most 40 characters each).
    pub units: Vec<String>,
    /// Loop window in units, or in characters for a run-on loop.
    pub window: usize,
    /// The loop had no break: `units` are its words and `window` its length in characters.
    pub run_on: bool,
}

impl ReplyLoopTrip {
    /// Readable message for the user, quoting at most six short units.
    pub fn message(&self) -> String {
        let what = self.channel.as_str();
        let mut quoted: Vec<String> = self
            .units
            .iter()
            .take(6)
            .map(|unit| format!("{unit:?}"))
            .collect();
        if self.units.len() > 6 {
            quoted.push("…".to_string());
        }
        let quoted = quoted.join(" ");
        if self.run_on {
            format!(
                "The reply was stopped: the model's {what} was stuck in a loop, its last {} characters the same few words over and over without a break ({quoted}), and would have run on to its output limit. Ask again.",
                self.window
            )
        } else {
            format!(
                "The reply was stopped: the model's {what} was stuck in a loop, its last {} lines and sentences all among the same {} ({quoted}), and would have run on to its output limit. Ask again.",
                self.window,
                self.units.len()
            )
        }
    }
}

/// Reads one reply's stream events; one guard per physical attempt.
#[derive(Debug, Default)]
pub struct ReplyLoopGuard {
    think: UnitRun,
    text: UnitRun,
    /// The reply has said something the agent acts on: text or a tool call.
    spoke: bool,
}

impl ReplyLoopGuard {
    pub fn feed_reasoning(&mut self, delta: &str) -> Option<ReplyLoopTrip> {
        self.think
            .add(delta)
            .map(|trip| ReplyLoopTrip::new(ReplyLoopChannel::Reasoning, trip))
    }

    pub fn feed_text(&mut self, delta: &str) -> Option<ReplyLoopTrip> {
        if !delta.trim().is_empty() {
            self.spoke = true;
        }
        self.text
            .add(delta)
            .map(|trip| ReplyLoopTrip::new(ReplyLoopChannel::Text, trip))
    }

    pub fn note_tool_call(&mut self) {
        self.spoke = true;
    }

    /// The reply has produced visible text or a tool call.
    pub fn spoke(&self) -> bool {
        self.spoke
    }
}

impl ReplyLoopTrip {
    fn new(channel: ReplyLoopChannel, trip: UnitTrip) -> Self {
        Self {
            channel,
            units: trip.units,
            window: trip.window,
            run_on: trip.run_on,
        }
    }
}

#[derive(Debug)]
struct UnitTrip {
    units: Vec<String>,
    window: usize,
    run_on: bool,
}

#[derive(Debug)]
struct UnitCount {
    n: usize,
    /// As it was first written, for the error to quote.
    text: String,
    /// When it first came, to quote them in order.
    at: usize,
}

#[derive(Debug, Default)]
struct UnitRun {
    cur: String,
    cur_chars: usize,
    /// `cur` ends in a sentence's stop: a space after it ends the unit.
    stop: bool,
    /// `cur` has a letter, for a stop after it to end a sentence.
    lettered: bool,
    ring: VecDeque<String>,
    counts: HashMap<String, UnitCount>,
    /// The running unit index (`n` in the reference implementation).
    next_at: usize,
    /// Units in a row cut at [`UNIT_MOST`], each the same few words over and over.
    run_on: usize,
    tripped: bool,
}

impl UnitRun {
    fn add(&mut self, s: &str) -> Option<UnitTrip> {
        if self.tripped {
            return None;
        }
        for c in s.chars() {
            if c == '\n' || (self.stop && c.is_whitespace()) {
                if let Some(trip) = self.end() {
                    return Some(trip);
                }
                continue;
            }
            self.cur.push(c);
            self.cur_chars += 1;
            if c == '.' || c == '!' || c == '?' {
                // A sentence's stop, not a list's number (1.) or a decimal.
                self.stop = self.lettered;
            } else if c == '。' || c == '！' || c == '？' {
                if let Some(trip) = self.end() {
                    return Some(trip);
                }
                continue;
            } else {
                self.stop = false;
                self.lettered = self.lettered || is_letter(c);
            }
            if self.cur_chars >= UNIT_MOST {
                if let Some(words) = run_on_words(&self.cur) {
                    self.run_on += 1;
                    if self.run_on >= RUN_ON_UNITS {
                        self.tripped = true;
                        return Some(UnitTrip {
                            units: words,
                            window: self.run_on.saturating_mul(UNIT_MOST),
                            run_on: true,
                        });
                    }
                } else {
                    self.run_on = 0;
                }
                if let Some(trip) = self.end() {
                    return Some(trip);
                }
            }
        }
        None
    }

    /// Takes the unit written so far; says whether the window has become a loop with it.
    fn end(&mut self) -> Option<UnitTrip> {
        let raw = std::mem::take(&mut self.cur);
        let raw_chars = self.cur_chars;
        self.cur_chars = 0;
        self.stop = false;
        self.lettered = false;
        if raw_chars < UNIT_MOST
            && (raw_chars < UNIT_MOST / 8 || run_on_words(&raw).is_none())
        {
            // A break; a long unit before it that still runs on keeps the count.
            self.run_on = 0;
        }
        let key = unit_key(&raw)?;
        if self.ring.len() >= LOOP_WINDOW
            && let Some(old) = self.ring.pop_front()
        {
            let mut remove_old = false;
            if let Some(count) = self.counts.get_mut(&old) {
                count.n = count.n.saturating_sub(1);
                remove_old = count.n == 0;
            }
            if remove_old {
                self.counts.remove(&old);
            }
        }
        self.ring.push_back(key.clone());
        if !self.counts.contains_key(&key) {
            let trimmed = raw.trim();
            let chars: Vec<char> = trimmed.chars().collect();
            let text = if chars.len() > 40 {
                let mut head: String = chars.iter().take(40).copied().collect();
                head.push('…');
                head
            } else {
                trimmed.to_string()
            };
            self.counts.insert(
                key.clone(),
                UnitCount {
                    n: 0,
                    text,
                    at: self.next_at,
                },
            );
        }
        if let Some(count) = self.counts.get_mut(&key) {
            count.n += 1;
        }
        self.next_at += 1;
        if self.next_at < LOOP_WINDOW || self.counts.len() > LOOP_DISTINCT {
            return None;
        }
        let mut all: Vec<&UnitCount> = self.counts.values().collect();
        all.sort_by(|a, b| b.n.cmp(&a.n).then_with(|| a.at.cmp(&b.at)));
        self.tripped = true;
        Some(UnitTrip {
            units: all.into_iter().map(|entry| entry.text.clone()).collect(),
            window: LOOP_WINDOW,
            run_on: false,
        })
    }
}

/// Whether `s`, written with no break, is the same few words, emoji or marks
/// over and over, and which. A long line of prose, code, JSON, base64 or a table
/// row has many different words (its names, numbers and cells) or none; marks
/// alone count only as one short piece repeated exactly.
fn run_on_words(s: &str) -> Option<Vec<String>> {
    let worded = has_word_or_emoji(s);
    // Otherwise marks alone (`>>>`, `⇒ ⇒`, `✗ ✗`): no letter or digit, and not blank.
    if !worded
        && (s
            .chars()
            .any(|c| is_letter(c) || is_decimal_digit(c))
            || !s.chars().any(|c| !c.is_whitespace()))
    {
        return None;
    }
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len();
    // One piece repeated: a word or a few with no space between.
    let mut p = 1usize;
    while p <= 64 && p.saturating_mul(4) <= len {
        let mut i = p;
        while i < len && chars.get(i) == chars.get(i - p) {
            i += 1;
        }
        if i == len {
            let take = p.saturating_mul(3).min(len);
            let piece: String = chars.iter().take(take).copied().collect();
            return Some(vec![piece.trim().to_string()]);
        }
        p += 1;
    }
    if !worded {
        return None;
    }
    let lower = s.to_lowercase();
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut words = 0usize;
    let mut current = String::new();
    for c in lower.chars().chain(std::iter::once(' ')) {
        if is_word_char(c) {
            current.push(c);
            continue;
        }
        if !current.is_empty() {
            let word = std::mem::take(&mut current);
            words += 1;
            if !count_word(&mut counts, word) {
                return None;
            }
        }
        if is_pictographic(c) {
            words += 1;
            if !count_word(&mut counts, c.to_string()) {
                return None;
            }
        }
    }
    // A few long words: not read as a loop.
    if words.saturating_mul(32) < len {
        return None;
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1));
    Some(counts.into_iter().map(|(word, _)| word).collect())
}

fn count_word(counts: &mut Vec<(String, usize)>, word: String) -> bool {
    if let Some(pos) = counts.iter().position(|(w, _)| *w == word) {
        if let Some(entry) = counts.get_mut(pos) {
            entry.1 += 1;
        }
        return true;
    }
    if counts.len() >= RUN_ON_DISTINCT {
        return false;
    }
    counts.push((word, 1));
    true
}

/// What tells a unit apart, and whether it counts: its words, without case or
/// its closing stop. A unit with no word and no emoji in it is no sentence and
/// is left out.
fn unit_key(raw: &str) -> Option<String> {
    let s = raw.trim();
    let s = s.trim_end_matches(|c: char| is_unit_tail(c) || c.is_whitespace());
    if !has_word_or_emoji(s) {
        return None;
    }
    let lower = s.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    if chars.len() > UNIT_KEPT {
        Some(chars.iter().take(UNIT_KEPT).copied().collect())
    } else {
        Some(lower)
    }
}

fn is_unit_tail(c: char) -> bool {
    matches!(
        c,
        '.' | '!' | '?' | '。' | '！' | '？' | ',' | '，' | ';' | '；' | ':' | '：' | '…'
    )
}

fn has_word_or_emoji(s: &str) -> bool {
    has_word(s) || s.chars().any(is_pictographic)
}

/// A run of letters with no digit in it (Now, Writing, 好), not 0x00, v2 or a hash.
fn has_word(s: &str) -> bool {
    let mut letters = false;
    let mut digits = false;
    for c in s.chars().chain(std::iter::once(' ')) {
        if is_word_char(c) {
            letters = letters || is_letter(c);
            digits = digits || is_decimal_digit(c);
            continue;
        }
        if letters && !digits {
            return true;
        }
        letters = false;
        digits = false;
    }
    false
}

fn is_word_char(c: char) -> bool {
    is_letter(c) || is_decimal_digit(c) || c == '_'
}

fn is_letter(c: char) -> bool {
    c.is_alphabetic()
}

fn is_decimal_digit(c: char) -> bool {
    c.is_numeric()
}

/// Unicode `Extended_Pictographic`, from emoji-data.txt (Unicode 17.0).
fn is_pictographic(c: char) -> bool {
    let cp = c as u32;
    PICTOGRAPHIC_RANGES
        .binary_search_by(|&(lo, hi)| {
            if cp < lo {
                Ordering::Greater
            } else if cp > hi {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

const PICTOGRAPHIC_RANGES: &[(u32, u32)] = &[
    (0x00A9, 0x00A9),
    (0x00AE, 0x00AE),
    (0x203C, 0x203C),
    (0x2049, 0x2049),
    (0x2122, 0x2122),
    (0x2139, 0x2139),
    (0x2194, 0x2199),
    (0x21A9, 0x21AA),
    (0x231A, 0x231B),
    (0x2328, 0x2328),
    (0x23CF, 0x23CF),
    (0x23E9, 0x23F3),
    (0x23F8, 0x23FA),
    (0x24C2, 0x24C2),
    (0x25AA, 0x25AB),
    (0x25B6, 0x25B6),
    (0x25C0, 0x25C0),
    (0x25FB, 0x25FE),
    (0x2600, 0x2604),
    (0x260E, 0x260E),
    (0x2611, 0x2611),
    (0x2614, 0x2615),
    (0x2618, 0x2618),
    (0x261D, 0x261D),
    (0x2620, 0x2620),
    (0x2622, 0x2623),
    (0x2626, 0x2626),
    (0x262A, 0x262A),
    (0x262E, 0x262F),
    (0x2638, 0x263A),
    (0x2640, 0x2640),
    (0x2642, 0x2642),
    (0x2648, 0x2653),
    (0x265F, 0x2660),
    (0x2663, 0x2663),
    (0x2665, 0x2666),
    (0x2668, 0x2668),
    (0x267B, 0x267B),
    (0x267E, 0x267F),
    (0x2692, 0x2697),
    (0x2699, 0x2699),
    (0x269B, 0x269C),
    (0x26A0, 0x26A1),
    (0x26A7, 0x26A7),
    (0x26AA, 0x26AB),
    (0x26B0, 0x26B1),
    (0x26BD, 0x26BE),
    (0x26C4, 0x26C5),
    (0x26C8, 0x26C8),
    (0x26CE, 0x26CF),
    (0x26D1, 0x26D1),
    (0x26D3, 0x26D4),
    (0x26E9, 0x26EA),
    (0x26F0, 0x26F5),
    (0x26F7, 0x26FA),
    (0x26FD, 0x26FD),
    (0x2702, 0x2702),
    (0x2705, 0x2705),
    (0x2708, 0x270D),
    (0x270F, 0x270F),
    (0x2712, 0x2712),
    (0x2714, 0x2714),
    (0x2716, 0x2716),
    (0x271D, 0x271D),
    (0x2721, 0x2721),
    (0x2728, 0x2728),
    (0x2733, 0x2734),
    (0x2744, 0x2744),
    (0x2747, 0x2747),
    (0x274C, 0x274C),
    (0x274E, 0x274E),
    (0x2753, 0x2755),
    (0x2757, 0x2757),
    (0x2763, 0x2764),
    (0x2795, 0x2797),
    (0x27A1, 0x27A1),
    (0x27B0, 0x27B0),
    (0x27BF, 0x27BF),
    (0x2934, 0x2935),
    (0x2B05, 0x2B07),
    (0x2B1B, 0x2B1C),
    (0x2B50, 0x2B50),
    (0x2B55, 0x2B55),
    (0x3030, 0x3030),
    (0x303D, 0x303D),
    (0x3297, 0x3297),
    (0x3299, 0x3299),
    (0x1F004, 0x1F004),
    (0x1F02C, 0x1F02F),
    (0x1F094, 0x1F09F),
    (0x1F0AF, 0x1F0B0),
    (0x1F0C0, 0x1F0C0),
    (0x1F0CF, 0x1F0D0),
    (0x1F0F6, 0x1F0FF),
    (0x1F170, 0x1F171),
    (0x1F17E, 0x1F17F),
    (0x1F18E, 0x1F18E),
    (0x1F191, 0x1F19A),
    (0x1F1AF, 0x1F1E5),
    (0x1F201, 0x1F20F),
    (0x1F21A, 0x1F21A),
    (0x1F22F, 0x1F22F),
    (0x1F232, 0x1F23A),
    (0x1F23C, 0x1F23F),
    (0x1F249, 0x1F25F),
    (0x1F266, 0x1F321),
    (0x1F324, 0x1F393),
    (0x1F396, 0x1F397),
    (0x1F399, 0x1F39B),
    (0x1F39E, 0x1F3F0),
    (0x1F3F3, 0x1F3F5),
    (0x1F3F7, 0x1F3FA),
    (0x1F400, 0x1F4FD),
    (0x1F4FF, 0x1F53D),
    (0x1F549, 0x1F54E),
    (0x1F550, 0x1F567),
    (0x1F56F, 0x1F570),
    (0x1F573, 0x1F57A),
    (0x1F587, 0x1F587),
    (0x1F58A, 0x1F58D),
    (0x1F590, 0x1F590),
    (0x1F595, 0x1F596),
    (0x1F5A4, 0x1F5A5),
    (0x1F5A8, 0x1F5A8),
    (0x1F5B1, 0x1F5B2),
    (0x1F5BC, 0x1F5BC),
    (0x1F5C2, 0x1F5C4),
    (0x1F5D1, 0x1F5D3),
    (0x1F5DC, 0x1F5DE),
    (0x1F5E1, 0x1F5E1),
    (0x1F5E3, 0x1F5E3),
    (0x1F5E8, 0x1F5E8),
    (0x1F5EF, 0x1F5EF),
    (0x1F5F3, 0x1F5F3),
    (0x1F5FA, 0x1F64F),
    (0x1F680, 0x1F6C5),
    (0x1F6CB, 0x1F6D2),
    (0x1F6D5, 0x1F6E5),
    (0x1F6E9, 0x1F6E9),
    (0x1F6EB, 0x1F6F0),
    (0x1F6F3, 0x1F6FF),
    (0x1F7DC, 0x1F7F0),
    (0x1F80C, 0x1F80F),
    (0x1F848, 0x1F84F),
    (0x1F85A, 0x1F85F),
    (0x1F888, 0x1F88F),
    (0x1F8AE, 0x1F8AF),
    (0x1F8BC, 0x1F8BF),
    (0x1F8C2, 0x1F8CF),
    (0x1F8D9, 0x1F8FF),
    (0x1F90C, 0x1F93A),
    (0x1F93C, 0x1F945),
    (0x1F947, 0x1F9FF),
    (0x1FA58, 0x1FA5F),
    (0x1FA6E, 0x1FAFF),
    (0x1FC00, 0x1FFFD),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn letter_word(mut i: usize) -> String {
        let mut out = String::new();
        loop {
            out.push((b'a' + (i % 26) as u8) as char);
            i /= 26;
            if i == 0 {
                break;
            }
        }
        out
    }

    fn feed_repeated(guard: &mut ReplyLoopGuard, unit: &str, count: usize) -> Option<ReplyLoopTrip> {
        for _ in 0..count {
            if let Some(trip) = guard.feed_text(unit) {
                return Some(trip);
            }
        }
        None
    }

    #[test]
    fn repeated_short_sentences_trip_once_at_the_window() {
        let mut guard = ReplyLoopGuard::default();
        assert!(feed_repeated(&mut guard, "Now. Writing. Go. ", 85).is_none());

        let trip = guard
            .feed_text("Now. ")
            .expect("256th unit trips the window");
        assert_eq!(trip.channel, ReplyLoopChannel::Text);
        assert_eq!(trip.window, LOOP_WINDOW);
        assert!(!trip.run_on);
        assert_eq!(
            trip.units.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["Now.", "Writing.", "Go."]
        );
        assert!(trip.message().contains("stuck in a loop"));
        assert!(trip.message().contains("\"Now.\""));
        assert!(trip.message().contains("text"));
        assert!(guard.spoke());
        assert!(guard.feed_text("Now. Writing. Go. ").is_none());
    }

    #[test]
    fn reasoning_and_text_run_independently() {
        let mut reasoning = ReplyLoopGuard::default();
        let mut trip = None;
        for _ in 0..300 {
            trip = reasoning.feed_reasoning("Let me think. ");
            if trip.is_some() {
                break;
            }
        }
        let trip = trip.expect("reasoning loop");
        assert_eq!(trip.channel, ReplyLoopChannel::Reasoning);
        assert!(trip.message().contains("reasoning"));
        assert!(!reasoning.spoke());
        assert!(reasoning.feed_text("Answer: 42").is_none());
        assert!(reasoning.spoke());
    }

    #[test]
    fn cjk_sentence_loop_is_detected() {
        let mut guard = ReplyLoopGuard::default();
        let trip = feed_repeated(&mut guard, "好。写。走。", 300).expect("CJK sentence loop");
        assert_eq!(
            trip.units.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["好。", "写。", "走。"]
        );
    }

    #[test]
    fn run_on_words_trip_at_three_cut_units() {
        let mut guard = ReplyLoopGuard::default();
        let chunk = "mcp ".repeat(UNIT_MOST / 4);
        assert!(guard.feed_text(&chunk).is_none());
        assert!(guard.feed_text(&chunk).is_none());
        let trip = guard
            .feed_text(&chunk)
            .expect("third run-on unit trips");
        assert!(trip.run_on);
        assert_eq!(trip.window, RUN_ON_UNITS * UNIT_MOST);
        assert_eq!(
            trip.units.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["mcp mcp mcp"]
        );
        assert!(trip.message().contains("without a break"));
    }

    #[test]
    fn repeated_emoji_is_counted_as_a_word() {
        let mut guard = ReplyLoopGuard::default();
        let trip = feed_repeated(&mut guard, "🤯\n", 300).expect("emoji units trip the window");
        assert_eq!(
            trip.units.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["🤯"]
        );
    }

    #[test]
    fn run_on_emoji_is_a_loop() {
        let mut guard = ReplyLoopGuard::default();
        let chunk = "🤯".repeat(UNIT_MOST);
        assert!(guard.feed_text(&chunk).is_none());
        assert!(guard.feed_text(&chunk).is_none());
        let trip = guard.feed_text(&chunk).expect("emoji run trips");
        assert!(trip.run_on);
        assert_eq!(
            trip.units.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["🤯🤯🤯"]
        );
    }

    #[test]
    fn normal_code_table_and_logs_do_not_trip() {
        let mut guard = ReplyLoopGuard::default();
        for i in 0..400 {
            let word = letter_word(i);
            let code = format!("let value_{word} = compute(value_{word});\n");
            let table = format!("| {word} | name_{word} | {word} |\n");
            let log = format!("2026-12-25 INFO request_{word} completed status=ok\n");
            assert!(guard.feed_text(&code).is_none(), "code line {i}");
            assert!(guard.feed_text(&table).is_none(), "table row {i}");
            assert!(guard.feed_text(&log).is_none(), "log line {i}");
        }
    }

    #[test]
    fn units_without_words_or_emoji_are_ignored() {
        let mut guard = ReplyLoopGuard::default();
        let block = "{{\n}}\n---\n0x00\nv2\n123\n\n";
        assert!(feed_repeated(&mut guard, block, 500).is_none());
        assert!(guard.feed_text(&"v2 ".repeat(2000)).is_none());
    }

    #[test]
    fn repeated_mark_runs_need_one_short_exact_piece() {
        let mut guard = ReplyLoopGuard::default();
        // A 400-character block whose first run boundary is beyond the exact-piece window.
        let mut marks = String::new();
        marks.push_str(&">".repeat(100));
        marks.push_str(&"+".repeat(100));
        marks.push_str(&"-".repeat(100));
        marks.push_str(&"<".repeat(100));
        assert!(guard.feed_text(&marks.repeat(12)).is_none());
    }

    #[test]
    fn repeated_single_mark_is_a_loop_only_after_three_units() {
        let mut guard = ReplyLoopGuard::default();
        let chunk = ">".repeat(UNIT_MOST);
        assert!(guard.feed_text(&chunk).is_none());
        assert!(guard.feed_text(&chunk).is_none());
        let trip = guard.feed_text(&chunk).expect("mark run trips");
        assert!(trip.run_on);
        assert_eq!(
            trip.units.iter().map(String::as_str).collect::<Vec<_>>(),
            vec![">>>"]
        );
    }

    #[test]
    fn repeated_long_prose_words_do_not_trip() {
        let mut guard = ReplyLoopGuard::default();
        let mut prose = String::new();
        for i in 0..600 {
            prose.push_str(&letter_word(i));
            prose.push(' ');
        }
        assert!(guard.feed_text(&prose.repeat(4)).is_none());
    }

    #[test]
    fn message_quotes_at_most_six_units() {
        let trip = ReplyLoopTrip {
            channel: ReplyLoopChannel::Text,
            units: (0..10).map(|i| format!("unit{i}")).collect(),
            window: LOOP_WINDOW,
            run_on: false,
        };
        let message = trip.message();
        assert!(message.contains("\"unit5\""));
        assert!(!message.contains("\"unit6\""));
        assert!(message.contains('…'));
    }

    #[test]
    fn tool_calls_mark_the_reply_as_spoken() {
        let mut guard = ReplyLoopGuard::default();
        assert!(!guard.spoke());
        guard.note_tool_call();
        assert!(guard.spoke());
    }

    #[test]
    fn pictographic_table_covers_common_emoji_and_spares_plain_marks() {
        for c in ['©', '✅', '⚡', '🤯', '🦀'] {
            assert!(is_pictographic(c), "{c:?} should count as emoji");
        }
        for c in ['✓', '✗', '⇒', '.', '>'] {
            assert!(!is_pictographic(c), "{c:?} should not count as emoji");
        }
    }
}
