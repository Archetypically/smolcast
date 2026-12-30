//! As-you-type snippet expansion matching, app policy, and loop/undo guard
//! (plan §10.6, decision 048).
//!
//! Windows-free and host-testable. The Windows UI Automation watcher in
//! `win::snippet_expand` feeds text-before-caret snapshots here and performs
//! the replacement only when this module returns a match.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::core::config::{MAX_SNIPPET_KEYWORD_CHARS, SnippetConfig, matches_ignored_app};
use crate::core::snippet;

/// Minimum keyword length eligible for as-you-type expansion (ASCII bytes).
pub const MIN_EXPANDABLE_KEYWORD_LEN: usize = 2;
/// Maximum keyword length eligible for as-you-type expansion (ASCII bytes).
pub const MAX_EXPANDABLE_KEYWORD_LEN: usize = MAX_SNIPPET_KEYWORD_CHARS;
/// Upper bound on how many characters before the caret we ever ask UIA for.
pub const MAX_CONTEXT_CHARS: usize = 64;
/// Maximum newly-added characters in a single coalesced UIA text-change event
/// that still counts as typing rather than a paste.
const MAX_COALESCED_TYPING_CHARS: usize = 3;
/// Maximum UTF-16 code units typed via `SendInput` (`KEYEVENTF_UNICODE`).
/// Longer single-line snippets use `PasteClipboard` to stay well under Windows'
/// per-thread input queue limit and `EXPANSION_COOLDOWN`.
pub const MAX_TYPED_UTF16_UNITS: usize = 128;
/// Cooldown after an expansion while the target control settles our injected
/// input so an expansion never triggers another one.
pub const EXPANSION_COOLDOWN: Duration = Duration::from_millis(400);

/// Built-in allowlist of applications known to expose editable text through
/// UI Automation without triggering excessive accessibility tree overhead
/// (`(exe_name, display_name)`). Terminals and password managers are excluded.
pub const SUPPORTED_APPS: &[(&str, &str)] = &[
    ("notepad.exe", "Notepad"),
    ("notepad++.exe", "Notepad++"),
    ("wordpad.exe", "WordPad"),
    ("winword.exe", "Microsoft Word"),
    ("sublime_text.exe", "Sublime Text"),
    ("code.exe", "Visual Studio Code"),
    ("code - insiders.exe", "Visual Studio Code Insiders"),
    ("cursor.exe", "Cursor"),
    ("windsurf.exe", "Windsurf"),
    ("obsidian.exe", "Obsidian"),
    ("notion.exe", "Notion"),
    ("onenote.exe", "OneNote"),
    ("outlook.exe", "Outlook"),
    ("olk.exe", "Outlook (new)"),
    ("thunderbird.exe", "Thunderbird"),
    ("ms-teams.exe", "Microsoft Teams"),
    ("teams.exe", "Microsoft Teams (classic)"),
    ("slack.exe", "Slack"),
    ("discord.exe", "Discord"),
    ("discordptb.exe", "Discord PTB"),
    ("discordcanary.exe", "Discord Canary"),
    ("telegram.exe", "Telegram"),
    ("whatsapp.exe", "WhatsApp"),
    ("signal.exe", "Signal"),
    ("chrome.exe", "Google Chrome"),
    ("msedge.exe", "Microsoft Edge"),
    ("firefox.exe", "Mozilla Firefox"),
    ("brave.exe", "Brave"),
    ("vivaldi.exe", "Vivaldi"),
    ("opera.exe", "Opera"),
    ("arc.exe", "Arc"),
    ("zen.exe", "Zen Browser"),
    ("waterfox.exe", "Waterfox"),
    ("librewolf.exe", "LibreWolf"),
];

/// Password managers that are unconditionally excluded even if configured.
const PASSWORD_MANAGERS: &[&str] = &[
    "1password.exe",
    "bitwarden.exe",
    "keepass.exe",
    "keepassxc.exe",
    "dashlane.exe",
    "lastpass.exe",
    "enpass.exe",
    "roboform.exe",
    "nordpass.exe",
    "protonpass.exe",
    "keeper.exe",
];

/// Whether `keyword` is eligible to expand as you type: 2 to 32 printable
/// non-whitespace ASCII characters.
pub fn is_expandable_keyword(keyword: &str) -> bool {
    (MIN_EXPANDABLE_KEYWORD_LEN..=MAX_EXPANDABLE_KEYWORD_LEN).contains(&keyword.len())
        && keyword.bytes().all(|b| b.is_ascii_graphic())
}

/// Why a nonempty keyword in the snippet editor will only work in Search
/// Snippets and will not auto-expand as you type. Returns `None` for an empty
/// keyword or an eligible one.
pub fn keyword_ineligible_reason(keyword: &str) -> Option<&'static str> {
    let keyword = keyword.trim();
    if keyword.is_empty()
        || is_expandable_keyword(keyword)
        || keyword.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    if !keyword.is_ascii() {
        Some("non-ASCII keywords search in the palette only")
    } else if keyword.len() < MIN_EXPANDABLE_KEYWORD_LEN {
        Some("needs at least 2 ASCII characters to expand as you type")
    } else {
        Some("needs 2–32 ASCII characters to expand as you type")
    }
}

/// Whether as-you-type expansion is allowed in `process_path`, given the
/// user's `disabled_apps` list.
///
/// Only apps on [`SUPPORTED_APPS`] are allowed; smolcast itself, password
/// managers, and any entry in `disabled_apps` are always rejected.
pub fn is_app_allowed(process_path: &str, disabled_apps: &[String]) -> bool {
    let name = basename(process_path);
    if name.is_empty() || name.eq_ignore_ascii_case("smolcast.exe") {
        return false;
    }
    if PASSWORD_MANAGERS
        .iter()
        .any(|pm| pm.eq_ignore_ascii_case(name))
    {
        return false;
    }
    if matches_ignored_app(process_path, disabled_apps) {
        return false;
    }
    SUPPORTED_APPS
        .iter()
        .any(|(exe, _)| exe.eq_ignore_ascii_case(name))
}

fn basename(path: &str) -> &str {
    path.trim().rsplit(['\\', '/']).next().unwrap_or("").trim()
}

/// How the replacement text should be inserted into the target control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertMode {
    /// Single-line snippet: type directly via `SendInput` (`KEYEVENTF_UNICODE`),
    /// leaving the clipboard untouched.
    TypeUnicode,
    /// Multi-line snippet: write CRLF text via the clipboard worker and inject
    /// Ctrl+V so line breaks cannot submit chat messages.
    PasteClipboard,
}

/// A matched keyword ready to replace in the focused control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpansionMatch {
    /// The snippet's keyword (exact case).
    pub keyword: String,
    /// Exact ASCII suffix expected immediately before the caret (`keyword`, or
    /// `keyword + delimiter` when deferred by a longer prefix).
    pub expected_suffix: String,
    /// Number of characters (and UTF-16 code units, since ASCII) to replace.
    pub replace_chars: usize,
    /// Exact replacement text to insert (already CRLF-normalized for paste,
    /// and including any trailing delimiter that triggered a deferred keyword).
    pub replacement: String,
    pub mode: InsertMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TriggerEntry {
    keyword: String,
    text: String,
    /// True when another expandable keyword strictly begins with `keyword`.
    /// Deferred entries wait for a trailing delimiter so the user can type
    /// the longer keyword.
    has_longer_prefix: bool,
}

/// Compiled table of expandable snippet triggers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TriggerTable {
    entries: Vec<TriggerEntry>,
    max_keyword_len: usize,
}

impl TriggerTable {
    /// Build a trigger table from the configured snippets. Snippets without a
    /// keyword or with an ineligible keyword (1 char or non-ASCII) are skipped.
    pub fn from_config(snippets: &BTreeMap<String, SnippetConfig>) -> Self {
        let mut raw: Vec<(String, String)> = snippets
            .values()
            .filter_map(|s| {
                let kw = s.keyword.as_deref()?;
                is_expandable_keyword(kw).then(|| (kw.to_owned(), s.text.clone()))
            })
            .collect();
        // Longest keywords first, then lexicographical for determinism.
        raw.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));

        let max_keyword_len = raw.first().map_or(0, |(kw, _)| kw.len());
        let entries = raw
            .iter()
            .map(|(kw, text)| {
                let has_longer_prefix = raw
                    .iter()
                    .any(|(other, _)| other.len() > kw.len() && other.starts_with(kw.as_str()));
                TriggerEntry {
                    keyword: kw.clone(),
                    text: text.clone(),
                    has_longer_prefix,
                }
            })
            .collect();

        Self {
            entries,
            max_keyword_len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// How many characters before the caret to read: enough for the longest
    /// keyword plus a preceding boundary character and an optional trailing
    /// delimiter.
    pub fn context_chars(&self) -> usize {
        if self.is_empty() {
            0
        } else {
            (self.max_keyword_len + 2).min(MAX_CONTEXT_CHARS)
        }
    }

    /// Check whether `before_caret` ends with a triggerable keyword.
    ///
    /// Rules:
    /// - Case-sensitive exact match.
    /// - If the keyword starts with an alphanumeric character, the character
    ///   immediately before it (if any) must not be alphanumeric.
    /// - Keywords that are not a strict prefix of any other keyword expand
    ///   immediately.
    /// - Keywords that are a strict prefix of a longer keyword wait for a
    ///   trailing space, tab, or ASCII punctuation character (that does not
    ///   continue a longer keyword), keeping the delimiter after the expansion.
    pub fn match_before_caret(&self, before_caret: &str) -> Option<ExpansionMatch> {
        if self.entries.is_empty() || before_caret.is_empty() {
            return None;
        }

        // 1. Immediate match: entries with no longer prefix.
        for entry in &self.entries {
            if entry.has_longer_prefix {
                continue;
            }
            if let Some(prefix) = before_caret.strip_suffix(entry.keyword.as_str())
                && boundary_ok(prefix, &entry.keyword)
            {
                return Some(build_match(entry, None));
            }
        }

        // 2. Deferred match: entries that wait for a delimiter.
        let last = before_caret.chars().next_back()?;
        if !is_delimiter(last) {
            return None;
        }
        let without_delim = &before_caret[..before_caret.len() - last.len_utf8()];
        for entry in &self.entries {
            if !entry.has_longer_prefix {
                continue;
            }
            if let Some(prefix) = without_delim.strip_suffix(entry.keyword.as_str())
                && boundary_ok(prefix, &entry.keyword)
                && !self.is_prefix_extended_by(&entry.keyword, last)
            {
                return Some(build_match(entry, Some(last)));
            }
        }

        None
    }

    /// True if any longer keyword starts with `keyword` followed by `next`.
    fn is_prefix_extended_by(&self, keyword: &str, next: char) -> bool {
        if !next.is_ascii() {
            return false;
        }
        let next_byte = next as u8;
        self.entries.iter().any(|other| {
            other.keyword.len() > keyword.len()
                && other.keyword.starts_with(keyword)
                && other.keyword.as_bytes()[keyword.len()] == next_byte
        })
    }
}

fn is_delimiter(c: char) -> bool {
    c == ' ' || c == '\t' || c.is_ascii_punctuation()
}

fn boundary_ok(before_keyword: &str, keyword: &str) -> bool {
    let starts_alnum = keyword
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphanumeric());
    if !starts_alnum {
        return true;
    }
    before_keyword
        .chars()
        .next_back()
        .is_none_or(|prev| !prev.is_alphanumeric())
}

fn build_match(entry: &TriggerEntry, trailing: Option<char>) -> ExpansionMatch {
    let multiline = entry.text.contains(['\r', '\n']);
    let utf16_len = entry.text.encode_utf16().count() + usize::from(trailing.is_some());
    let mode = if multiline || utf16_len > MAX_TYPED_UTF16_UNITS {
        InsertMode::PasteClipboard
    } else {
        InsertMode::TypeUnicode
    };
    let mut replacement = if multiline {
        snippet::paste_text(&entry.text)
    } else {
        entry.text.clone()
    };
    let mut expected_suffix = entry.keyword.clone();
    if let Some(d) = trailing {
        expected_suffix.push(d);
        replacement.push(d);
    }
    let replace_chars = expected_suffix.len();
    ExpansionMatch {
        keyword: entry.keyword.clone(),
        expected_suffix,
        replace_chars,
        replacement,
        mode,
    }
}

/// Stateful guard that distinguishes incremental typing from pastes, undo
/// (Ctrl+Z), backspace, caret jumps, and our own expansion output.
#[derive(Debug)]
pub struct ExpansionGuard {
    window_chars: usize,
    control_id: Option<u64>,
    last_seen: Option<String>,
    cooldown_until: Option<Instant>,
    suppressed_undo_keyword: Option<String>,
}

impl ExpansionGuard {
    pub fn new(window_chars: usize) -> Self {
        Self {
            window_chars: window_chars.max(1),
            control_id: None,
            last_seen: None,
            cooldown_until: None,
            suppressed_undo_keyword: None,
        }
    }

    /// Clear all state (for example when focus leaves an allowed app or the
    /// trigger table changes).
    pub fn reset(&mut self, window_chars: usize) {
        self.window_chars = window_chars.max(1);
        self.control_id = None;
        self.last_seen = None;
        self.cooldown_until = None;
        self.suppressed_undo_keyword = None;
    }

    /// Seed the guard when focus enters a control. Never triggers an expansion.
    pub fn on_focus(&mut self, control_id: u64, before_caret: &str) {
        if self.control_id != Some(control_id) {
            self.control_id = Some(control_id);
            self.cooldown_until = None;
            self.suppressed_undo_keyword = None;
        }
        self.last_seen = Some(tail_chars(before_caret, self.window_chars));
    }

    /// Update the guard on a UIA selection/caret move.
    ///
    /// Because UIA delivers `TextSelectionChanged` and `TextChanged`
    /// concurrently on an MTA pool, a `SelectionChanged` caused by typing a
    /// character can arrive before `TextChanged`. Ignore 1..=3 char forward
    /// appends here so a racing `SelectionChanged` cannot clobber `last_seen`
    /// ahead of `TextChanged`.
    pub fn on_selection_changed(&mut self, control_id: u64, before_caret: &str) {
        let current = tail_chars(before_caret, self.window_chars);
        if self.control_id == Some(control_id)
            && self
                .last_seen
                .as_deref()
                .and_then(|prev| forward_append_len(prev, &current, self.window_chars))
                .is_some_and(|k| (1..=MAX_COALESCED_TYPING_CHARS).contains(&k))
        {
            return;
        }
        self.on_focus(control_id, before_caret);
    }

    /// Process a UIA text-changed snapshot for `control_id`.
    ///
    /// Returns `Some(ExpansionMatch)` only when the text grew incrementally
    /// from the previously observed snapshot in the same control, outside the
    /// post-expansion cooldown, and without re-triggering an undone expansion.
    pub fn on_text_changed(
        &mut self,
        control_id: u64,
        before_caret: &str,
        table: &TriggerTable,
        now: Instant,
    ) -> Option<ExpansionMatch> {
        let current = tail_chars(before_caret, self.window_chars);

        // First observation in a new control seeds the snapshot without
        // expanding whatever text was already there.
        if self.control_id != Some(control_id) {
            self.control_id = Some(control_id);
            self.last_seen = Some(current);
            self.cooldown_until = None;
            self.suppressed_undo_keyword = None;
            return None;
        }

        // Ignore our own injected text while it settles.
        if self.cooldown_until.is_some_and(|until| now < until) {
            self.last_seen = Some(current);
            return None;
        }

        let added = self
            .last_seen
            .as_deref()
            .and_then(|prev| forward_append_len(prev, &current, self.window_chars));
        self.last_seen = Some(current);

        let matched = table.match_before_caret(before_caret);
        let Some(matched) = matched else {
            // Normal forward typing that moved past the undone keyword clears
            // undo suppression so the user can intentionally type it again later.
            if added.is_some() {
                self.suppressed_undo_keyword = None;
            }
            return None;
        };

        // Must be incremental forward typing, strictly shorter than the
        // replaced suffix so pasting a full keyword never expands.
        let added = added?;
        if added == 0 || added > MAX_COALESCED_TYPING_CHARS || added >= matched.replace_chars {
            return None;
        }

        if self.suppressed_undo_keyword.as_deref() == Some(matched.keyword.as_str()) {
            return None;
        }

        Some(matched)
    }

    /// Record that `matched` was just expanded over `before_caret` inside
    /// `control_id`. Arms the recursion cooldown and Ctrl+Z undo suppression,
    /// and preserves the pre-keyword prefix in `last_seen`.
    pub fn record_expansion(
        &mut self,
        control_id: u64,
        before_caret: &str,
        matched: &ExpansionMatch,
        now: Instant,
    ) {
        self.control_id = Some(control_id);
        self.cooldown_until = Some(now + EXPANSION_COOLDOWN);
        self.suppressed_undo_keyword = Some(matched.keyword.clone());
        let prefix = before_caret
            .strip_suffix(matched.expected_suffix.as_str())
            .unwrap_or("");
        let mut after = String::with_capacity(prefix.len() + matched.replacement.len());
        after.push_str(prefix);
        after.push_str(&matched.replacement);
        self.last_seen = Some(tail_chars(&after, self.window_chars));
    }
}

/// If `next` is `prev` with `k` characters appended at the end (accounting for
/// a rolling window of `window_chars`), return `Some(k)`. Returns `None` on
/// deletions (Backspace), replacements, pastes larger than the window, undo,
/// or unrelated text.
fn forward_append_len(prev: &str, next: &str, window_chars: usize) -> Option<usize> {
    if prev == next {
        return None;
    }
    let prev_chars: Vec<char> = prev.chars().collect();
    let next_chars: Vec<char> = next.chars().collect();

    if next_chars.len() > prev_chars.len() && next_chars.starts_with(&prev_chars) {
        return Some(next_chars.len() - prev_chars.len());
    }

    // Both snapshots hit the rolling window cap: `prev` shifted left by `k`
    // characters and gained `k` characters on the right.
    if prev_chars.len() == window_chars && next_chars.len() == window_chars {
        for k in 1..=MAX_COALESCED_TYPING_CHARS.min(window_chars) {
            if prev_chars[k..] == next_chars[..window_chars - k] {
                return Some(k);
            }
        }
    }

    None
}

fn tail_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    s.chars().skip(count - max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snippets(items: &[(&str, &str, &str)]) -> BTreeMap<String, SnippetConfig> {
        items
            .iter()
            .map(|(id, kw, text)| {
                (
                    (*id).to_owned(),
                    SnippetConfig {
                        name: (*id).to_owned(),
                        keyword: Some((*kw).to_owned()),
                        text: (*text).to_owned(),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn keyword_eligibility_requires_2_to_32_ascii_graphic_chars() {
        assert!(is_expandable_keyword(";s"));
        assert!(is_expandable_keyword(";sig"));
        assert!(is_expandable_keyword(&"a".repeat(32)));

        assert!(!is_expandable_keyword(""));
        assert!(!is_expandable_keyword("a"));
        assert!(!is_expandable_keyword(&"a".repeat(33)));
        assert!(!is_expandable_keyword(";é"));
        assert!(!is_expandable_keyword(";s g"));

        assert_eq!(keyword_ineligible_reason(""), None);
        assert_eq!(keyword_ineligible_reason(";sig"), None);
        assert!(keyword_ineligible_reason("x").is_some());
        assert!(keyword_ineligible_reason("éé").is_some());
    }

    #[test]
    fn app_policy_allows_supported_and_blocks_terminals_password_managers_and_disabled() {
        let none: Vec<String> = Vec::new();
        assert!(is_app_allowed(r"C:\Windows\System32\notepad.exe", &none));
        assert!(is_app_allowed(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            &none
        ));
        assert!(is_app_allowed("Slack.exe", &none));

        // Terminals, smolcast itself, and password managers are blocked.
        assert!(!is_app_allowed(r"C:\Windows\System32\cmd.exe", &none));
        assert!(!is_app_allowed("WindowsTerminal.exe", &none));
        assert!(!is_app_allowed("smolcast.exe", &none));
        assert!(!is_app_allowed("1Password.exe", &none));
        assert!(!is_app_allowed("Bitwarden.exe", &none));
        assert!(!is_app_allowed("KeePassXC.exe", &none));

        // Disabled apps override the built-in allowlist.
        let disabled = vec!["notepad.exe".to_owned()];
        assert!(!is_app_allowed(
            r"C:\Windows\System32\notepad.exe",
            &disabled
        ));
        assert!(is_app_allowed("chrome.exe", &disabled));
    }

    #[test]
    fn immediate_match_case_sensitivity_and_word_boundaries() {
        let table = TriggerTable::from_config(&snippets(&[
            ("sig", ";sig", "Best regards"),
            ("word", "sig", "Signature"),
            ("multi", ";addr", "Line 1\nLine 2"),
        ]));

        // Non-alphanumeric prefix expands even right after a word.
        let m = table.match_before_caret("hello;sig").unwrap();
        assert_eq!(m.keyword, ";sig");
        assert_eq!(m.expected_suffix, ";sig");
        assert_eq!(m.replace_chars, 4);
        assert_eq!(m.replacement, "Best regards");
        assert_eq!(m.mode, InsertMode::TypeUnicode);

        // Case matters.
        assert_eq!(table.match_before_caret("hello;SIG"), None);

        // Alphanumeric keyword does not expand inside a word.
        assert_eq!(table.match_before_caret("design"), None);
        assert_eq!(table.match_before_caret("desig"), None);
        assert_eq!(table.match_before_caret("ésig"), None);
        // Alphanumeric keyword expands at start of text or after punctuation/space.
        assert_eq!(table.match_before_caret("sig").unwrap().keyword, "sig");
        assert_eq!(table.match_before_caret("my sig").unwrap().keyword, "sig");
        assert_eq!(table.match_before_caret("(sig").unwrap().keyword, "sig");

        // Multi-line snippets use PasteClipboard with CRLF normalization.
        let m = table.match_before_caret(";addr").unwrap();
        assert_eq!(m.mode, InsertMode::PasteClipboard);
        assert_eq!(m.replacement, "Line 1\r\nLine 2");
    }

    #[test]
    fn prefix_overlap_defers_shorter_keyword_until_delimiter() {
        let table = TriggerTable::from_config(&snippets(&[
            ("short", ";s", "Short"),
            ("long", ";sig", "Signature"),
            ("dash", ";s-long", "Dashed"),
        ]));

        // Typing `;s` waits because `;sig` and `;s-long` extend it.
        assert_eq!(table.match_before_caret(";s"), None);
        // Typing `-` after `;s` still waits because `;s-long` starts with `;s-`.
        assert_eq!(table.match_before_caret(";s-"), None);
        // Typing `;sig` expands immediately.
        let m = table.match_before_caret(";sig").unwrap();
        assert_eq!(m.keyword, ";sig");
        assert_eq!(m.expected_suffix, ";sig");
        assert_eq!(m.replacement, "Signature");

        // Typing `;s ` or `;s.` expands `;s` and keeps the delimiter.
        let m = table.match_before_caret("hi ;s ").unwrap();
        assert_eq!(m.keyword, ";s");
        assert_eq!(m.expected_suffix, ";s ");
        assert_eq!(m.replace_chars, 3);
        assert_eq!(m.replacement, "Short ");

        let m = table.match_before_caret(";s.").unwrap();
        assert_eq!(m.expected_suffix, ";s.");
        assert_eq!(m.replacement, "Short.");
    }

    #[test]
    fn guard_allows_typing_and_blocks_paste_backspace_undo_and_recursion() {
        let table = TriggerTable::from_config(&snippets(&[
            ("sig", ";sig", "Best, ;sig"),
            ("two", ";s", "Short"),
        ]));
        let mut guard = ExpansionGuard::new(table.context_chars());
        let t0 = Instant::now();

        // Focus seeds the control with existing text.
        guard.on_focus(1, "hello ");

        // Pasting the entire keyword at once is rejected.
        assert_eq!(guard.on_text_changed(1, "hello ;sig", &table, t0), None);

        // Backspace onto a keyword is rejected.
        guard.on_focus(1, "hello ;sigx");
        assert_eq!(guard.on_text_changed(1, "hello ;sig", &table, t0), None);

        // Incremental typing expands on the last character, even if a racing
        // SelectionChanged arrives immediately before TextChanged.
        guard.on_focus(1, "hello ");
        assert_eq!(guard.on_text_changed(1, "hello ;", &table, t0), None);
        assert_eq!(guard.on_text_changed(1, "hello ;s", &table, t0), None);
        assert_eq!(guard.on_text_changed(1, "hello ;si", &table, t0), None);
        guard.on_selection_changed(1, "hello ;sig");
        let m = guard.on_text_changed(1, "hello ;sig", &table, t0).unwrap();
        assert_eq!(m.keyword, ";sig");

        // Record expansion: cooldown prevents recursion even though the
        // replacement itself ends with `;sig`.
        guard.record_expansion(1, "hello ;sig", &m, t0);
        assert_eq!(
            guard.on_text_changed(
                1,
                "hello Best, ;sig",
                &table,
                t0 + Duration::from_millis(50)
            ),
            None
        );

        // Ctrl+Z after cooldown restores `;sig` — rejected because it is not
        // incremental typing AND undo suppression holds `;sig`.
        let after = t0 + Duration::from_secs(1);
        assert_eq!(guard.on_text_changed(1, "hello ;sig", &table, after), None);

        // Typing other text clears undo suppression; typing `;sig` again works.
        assert_eq!(guard.on_text_changed(1, "hello ;sig ", &table, after), None);
        assert_eq!(
            guard.on_text_changed(1, "hello ;sig ;", &table, after),
            None
        );
        assert_eq!(
            guard.on_text_changed(1, "hello ;sig ;s", &table, after),
            None
        );
        assert_eq!(
            guard.on_text_changed(1, "hello ;sig ;si", &table, after),
            None
        );
        assert!(
            guard
                .on_text_changed(1, "hello ;sig ;sig", &table, after)
                .is_some()
        );
    }

    #[test]
    fn long_single_line_snippets_use_clipboard_paste() {
        let long_text = "x".repeat(MAX_TYPED_UTF16_UNITS + 1);
        let table = TriggerTable::from_config(&snippets(&[("long", ";long", &long_text)]));
        let m = table.match_before_caret(";long").unwrap();
        assert_eq!(m.mode, InsertMode::PasteClipboard);
    }

    #[test]
    fn guard_handles_rolling_window_in_long_document() {
        let table = TriggerTable::from_config(&snippets(&[("sig", ";sig", "Expanded")]));
        let w = table.context_chars();
        let mut guard = ExpansionGuard::new(w);
        let t0 = Instant::now();

        let prefix = "a".repeat(w + 10);
        guard.on_focus(7, &prefix);
        assert_eq!(
            guard.on_text_changed(7, &format!("{prefix};"), &table, t0),
            None
        );
        assert_eq!(
            guard.on_text_changed(7, &format!("{prefix};s"), &table, t0),
            None
        );
        assert_eq!(
            guard.on_text_changed(7, &format!("{prefix};si"), &table, t0),
            None
        );
        let m = guard
            .on_text_changed(7, &format!("{prefix};sig"), &table, t0)
            .unwrap();
        assert_eq!(m.keyword, ";sig");
    }
}
