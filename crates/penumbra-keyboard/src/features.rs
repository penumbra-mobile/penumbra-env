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

/// Lightweight offline word-prediction and swipe-gesture matcher.
pub struct WordEngine {
    words: Vec<&'static str>,
}

impl WordEngine {
    pub fn new() -> Self {
        Self {
            words: COMMON_WORDS.to_vec(),
        }
    }

    /// Returns up to 3 prefix-matched suggestions for the current word.
    pub fn suggest_prefix(&self, prefix: &str) -> Vec<String> {
        let p = prefix.trim().to_lowercase();
        if p.is_empty() {
            return vec![];
        }
        let mut out = Vec::with_capacity(3);
        for &w in &self.words {
            if w.starts_with(&p) && w != p {
                out.push(w.to_string());
                if out.len() >= 3 {
                    break;
                }
            }
        }
        out
    }

    /// Matches a swipe-gesture key sequence (e.g. "qwerttyu" -> "query" / "quiet")
    /// by matching first/last character and ordered subsequence coverage.
    pub fn match_swipe(&self, trace: &str) -> Vec<String> {
        let chars: Vec<char> = trace.to_lowercase().chars().collect();
        if chars.len() < 2 {
            return vec![];
        }
        let first = chars[0];
        let last = *chars.last().unwrap_or(&first);

        let mut scored: Vec<(i32, &'static str)> = Vec::new();
        for &w in &self.words {
            let w_chars: Vec<char> = w.chars().collect();
            if w_chars.len() < 2 {
                continue;
            }
            if w_chars[0] != first || *w_chars.last().unwrap() != last {
                continue;
            }
            // Check if w_chars is a subsequence of trace chars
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
                let len_diff = (chars.len() as i32 - w_chars.len() as i32).abs();
                let score = 100 - len_diff * 2 + (w_chars.len() as i32 * 3);
                scored.push((score, w));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0));
        scored.into_iter().take(3).map(|(_, w)| w.to_string()).collect()
    }
}

const COMMON_WORDS: &[&str] = &[
    "the", "and", "that", "have", "for", "not", "with", "you", "this", "but", "his", "from",
    "they", "say", "her", "she", "will", "one", "all", "would", "there", "their", "what", "out",
    "about", "who", "get", "which", "when", "make", "can", "like", "time", "just", "him", "know",
    "take", "people", "into", "year", "your", "good", "some", "could", "them", "see", "other",
    "than", "then", "now", "look", "only", "come", "its", "over", "think", "also", "back", "after",
    "use", "two", "how", "our", "work", "first", "well", "way", "even", "new", "want", "because",
    "any", "these", "give", "day", "most", "hello", "thanks", "please", "sorry", "great", "okay",
    "yes", "sure", "morning", "night", "today", "tomorrow", "where", "here", "why", "need", "help",
    "open", "close", "save", "send", "call", "message", "settings", "wifi", "bluetooth", "battery",
    "screen", "keyboard", "penumbra", "linux", "wayland", "terminal", "sudo", "cargo", "git",
    "status", "commit", "push", "pull", "build", "deploy", "systemctl", "restart", "phone",
    "email", "password", "search", "update", "install", "check", "test", "world", "home",
    // Multilingual high-frequency words (Arabic, Romanian, German, French, Spanish)
    "السلام", "مرحبا", "شكرا", "نعم", "لا", "كيف", "اليوم", "غدا", "إعدادات", "رسالة",
    "salut", "bine", "mulțumesc", "pentru", "este", "sunt", "acum", "acolo", "unde",
    "hallo", "danke", "bitte", "nicht", "ich", "und", "das", "ist", "heute",
    "bonjour", "merci", "oui", "non", "avec", "pour", "dans", "tout", "bien",
    "hola", "gracias", "bueno", "como", "para", "todo", "bien", "hoy",
];
