//! Keyboard intelligence and Linux hardware features:
//! - Non-blocking haptic pulse via Linux vibrator sysfs (`/sys/class/leds/vibrator/*`).
//! - Wayland clipboard history buffer (`wl-paste`).
//! - Offline word prediction & swipe-path recognition for the suggestion strip.

use std::collections::VecDeque;
use std::process::Command;

/// Triggers a crisp 10ms haptic pulse on supported Linux mobile vibrator sysfs nodes.
pub fn trigger_haptic_pulse() {
    std::thread::spawn(|| {
        for base in [
            "/sys/class/leds/vibrator",
            "/sys/class/timed_output/vibrator",
        ] {
            let dur = format!("{base}/duration");
            let act = format!("{base}/activate");
            if std::path::Path::new(&dur).exists() && std::path::Path::new(&act).exists() {
                let _ = std::fs::write(&dur, "10");
                let _ = std::fs::write(&act, "1");
                return;
            }
            let enable = format!("{base}/enable");
            if std::path::Path::new(&enable).exists() {
                let _ = std::fs::write(&dur, "10");
                let _ = std::fs::write(&enable, "1");
                return;
            }
        }
    });
}

/// Maintains a deduplicated ring buffer of recent Wayland clipboard text entries.
pub struct ClipboardHistory {
    items: VecDeque<String>,
    max_items: usize,
    last_seen: String,
}

impl ClipboardHistory {
    pub fn new(max_items: usize) -> Self {
        Self {
            items: VecDeque::with_capacity(max_items),
            max_items,
            last_seen: String::new(),
        }
    }

    /// Polls `wl-paste -n` and records new text entries if changed.
    pub fn poll(&mut self) -> bool {
        let Ok(out) = Command::new("wl-paste").arg("-n").output() else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed == self.last_seen || trimmed.len() > 2000 {
            return false;
        }
        self.last_seen = trimmed.to_string();
        self.items.retain(|x| x != trimmed);
        self.items.push_front(trimmed.to_string());
        while self.items.len() > self.max_items {
            self.items.pop_back();
        }
        true
    }

    pub fn items(&self) -> Vec<String> {
        self.items.iter().cloned().collect()
    }
}

/// Lightweight offline word-prediction, typo-autocorrect, and swipe-gesture matcher
/// backed by AOSP LatinIME frequency-ranked wordlists.
pub struct WordEngine {
    dicts: [(&'static str, Vec<&'static str>); 8],
}

impl WordEngine {
    pub fn new() -> Self {
        let parse = |raw: &'static str| -> Vec<&'static str> {
            raw.lines().map(str::trim).filter(|l| !l.is_empty()).collect()
        };
        Self {
            dicts: [
                ("en", parse(include_str!("../data/dict_en.txt"))),
                ("ar", parse(include_str!("../data/dict_ar.txt"))),
                ("ro", parse(include_str!("../data/dict_ro.txt"))),
                ("de", parse(include_str!("../data/dict_de.txt"))),
                ("fr", parse(include_str!("../data/dict_fr.txt"))),
                ("es", parse(include_str!("../data/dict_es.txt"))),
                ("it", parse(include_str!("../data/dict_it.txt"))),
                ("ru", parse(include_str!("../data/dict_ru.txt"))),
            ],
        }
    }

    fn words_for(&self, lang: &str) -> &[&'static str] {
        self.dicts
            .iter()
            .find(|(code, _)| *code == lang)
            .map(|(_, list)| list.as_slice())
            .unwrap_or_else(|| self.dicts[0].1.as_slice())
    }

    /// Returns up to 3 suggestions for `prefix` in `lang`:
    /// exact match (if in dictionary), top frequency-ranked prefix completions,
    /// and edit-distance-1 typo autocorrect candidates.
    pub fn suggest(&self, lang: &str, prefix: &str) -> Vec<String> {
        let p = prefix.trim().to_lowercase();
        if p.is_empty() {
            return vec![];
        }
        let words = self.words_for(lang);
        let mut out: Vec<String> = Vec::with_capacity(3);

        // 1. Exact match first if present
        for &w in words {
            if w.eq_ignore_ascii_case(&p) || w.to_lowercase() == p {
                out.push(w.to_string());
                break;
            }
        }

        // 2. Frequency-ranked prefix completions
        for &w in words {
            if out.len() >= 3 {
                break;
            }
            let wl = w.to_lowercase();
            if wl.starts_with(&p) && wl != p && !out.iter().any(|x| x.eq_ignore_ascii_case(w)) {
                out.push(w.to_string());
            }
        }

        // 3. Edit-distance-1 typo autocorrect (for >= 2 chars) if we still need candidates
        if out.len() < 3 && p.chars().count() >= 2 {
            let p_chars: Vec<char> = p.chars().collect();
            for &w in words.iter().take(1500) {
                if out.len() >= 3 {
                    break;
                }
                let wl = w.to_lowercase();
                if wl == p || out.iter().any(|x| x.eq_ignore_ascii_case(w)) {
                    continue;
                }
                let w_chars: Vec<char> = wl.chars().collect();
                if (w_chars.len() as isize - p_chars.len() as isize).abs() <= 1
                    && edit_distance_le1(&p_chars, &w_chars)
                {
                    out.push(w.to_string());
                }
            }
        }

        out
    }

    /// Matches a swipe-gesture key sequence in `lang`.
    pub fn match_swipe(&self, lang: &str, trace: &str) -> Vec<String> {
        let chars: Vec<char> = trace.to_lowercase().chars().collect();
        if chars.len() < 2 {
            return vec![];
        }
        let first = chars[0];
        let last = *chars.last().unwrap_or(&first);
        let words = self.words_for(lang);

        let mut scored: Vec<(i32, &'static str)> = Vec::new();
        for (rank, &w) in words.iter().enumerate() {
            let w_chars: Vec<char> = w.to_lowercase().chars().collect();
            if w_chars.len() < 2 {
                continue;
            }
            if w_chars[0] != first || *w_chars.last().unwrap() != last {
                continue;
            }
            let mut ti = 0usize;
            let mut matched = 0usize;
            for &wc in &w_chars {
                while ti < chars.len() && chars[ti] != wc {
                    ti += 1;
                }
                if ti < chars.len() {
                    matched += 1;
                    ti += 1;
                } else {
                    break;
                }
            }
            if matched == w_chars.len() {
                let freq_bonus = (4000 - rank.min(4000) as i32) / 100;
                let len_diff = (chars.len() as i32 - w_chars.len() as i32).abs();
                let score = 100 + freq_bonus - len_diff * 2 + (w_chars.len() as i32 * 3);
                scored.push((score, w));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0));
        scored.into_iter().take(3).map(|(_, w)| w.to_string()).collect()
    }
}

fn edit_distance_le1(a: &[char], b: &[char]) -> bool {
    let (la, lb) = (a.len(), b.len());
    if la == lb {
        let mut diffs = 0;
        for i in 0..la {
            if a[i] != b[i] {
                diffs += 1;
                if diffs > 1 {
                    // Check adjacent transposition (e.g. "teh" -> "the")
                    if i + 1 < la && a[i] == b[i + 1] && a[i + 1] == b[i] && a[i + 2..] == b[i + 2..] {
                        return true;
                    }
                    return false;
                }
            }
        }
        return diffs == 1;
    }
    let (shorter, longer) = if la < lb { (a, b) } else { (b, a) };
    if longer.len() - shorter.len() != 1 {
        return false;
    }
    let (mut i, mut j) = (0, 0);
    let mut skipped = false;
    while i < shorter.len() && j < longer.len() {
        if shorter[i] != longer[j] {
            if skipped {
                return false;
            }
            skipped = true;
            j += 1;
        } else {
            i += 1;
            j += 1;
        }
    }
    true
}
