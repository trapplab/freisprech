//! Revising our own typed text (`docs/BACKEND_PLAN.md`, B13). [`Ledger`] knows what was
//! typed in the current dictation and turns new text into Backspace + typing, touching
//! only the phrase in progress. [`Stabilizer`] picks the words of a re-decoded phrase that
//! are safe to type early.

/// Most characters one revision may delete. A larger change leaves the phrase as typed
/// and only appends its new words.
pub const MAX_DELETE: usize = 80;
/// The limit where nothing tells us that the focus moved or the user typed (Wayland).
#[cfg(target_os = "linux")]
pub const MAX_DELETE_UNOBSERVED: usize = 30;

/// What to send to the target window: `delete` Backspaces, then `insert`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Edit {
    pub delete: usize,
    pub insert: String,
}

/// The text typed in one dictation, and the text that should be there.
pub struct Ledger {
    /// Everything typed so far.
    screen: String,
    /// `screen[..base]` is never changed again: finished phrases and streamed pieces.
    base: usize,
    /// Finished text after `base` that is not on screen in this form yet.
    done: String,
    /// The phrase in progress, words separated by single spaces.
    current: String,
    /// `Some(n)`: the phrase in progress is append-only, its first `n` words are on screen.
    skip: Option<usize>,
    /// Whether text may still be deleted in this dictation.
    revise: bool,
    /// Most characters one revision may delete.
    max_delete: usize,
}

impl Ledger {
    /// `revise = false`: every phrase is typed once, when it is finished. `max_delete`:
    /// see [`MAX_DELETE`].
    pub fn new(revise: bool, max_delete: usize) -> Self {
        Self {
            screen: String::new(),
            base: 0,
            done: String::new(),
            current: String::new(),
            skip: (!revise).then_some(0),
            revise,
            max_delete,
        }
    }

    /// The screen may not match what we think we typed (a character was skipped): never
    /// delete again in this dictation, only append.
    pub fn freeze(&mut self) {
        if self.revise {
            tracing::info!("Typed text differs from the ledger; no more revisions in this dictation");
        }
        self.revise = false;
        if self.skip.is_none() {
            self.skip = Some(words(&self.screen[self.base..]).count());
        }
        self.base = self.screen.len();
    }

    /// Text that is final as it comes, from streaming engines; it starts with a space
    /// where one belongs.
    pub fn append(&mut self, piece: &str) {
        // Don't put a space at the start of the field.
        if self.base == 0 && self.done.is_empty() {
            self.done.push_str(piece.trim_start());
        } else {
            self.done.push_str(piece);
        }
    }

    /// The phrase in progress as far as it is known; replaces the previous version.
    pub fn set_phrase(&mut self, text: &str) {
        self.current = words(text).collect::<Vec<_>>().join(" ");
    }

    /// The phrase in progress is finished: it won't be revised once it is on screen.
    pub fn end_phrase(&mut self) {
        let text = match self.skip {
            None => std::mem::take(&mut self.current),
            Some(n) => words(&self.current).skip(n).collect::<Vec<_>>().join(" "),
        };
        let sep = self.separator(&text);
        self.done.push_str(sep);
        self.done.push_str(&text);
        self.current.clear();
        self.skip = (!self.revise).then_some(0);
    }

    /// The keystrokes that bring the screen to the wanted text, or `None` if it is
    /// there already. `may_delete` is asked before any Backspace; `false` makes the
    /// rest of the dictation append-only.
    pub fn edit(&mut self, may_delete: impl FnOnce() -> bool) -> Option<Edit> {
        if let Some(n) = self.skip {
            let all: Vec<String> = words(&self.current).map(str::to_owned).collect();
            let new = all[n.min(all.len())..].join(" ");
            self.skip = Some(n.max(all.len()));
            let mut insert = std::mem::take(&mut self.done);
            let last = insert.chars().last().or_else(|| self.screen.chars().last());
            insert.push_str(sep_after(last, &new));
            insert.push_str(&new);
            return self.append_to_screen(insert);
        }

        let desired = self.desired();
        let shown = &self.screen[self.base..];
        let prefix = common_prefix(shown, &desired);
        let delete = shown[prefix..].chars().count();
        if delete == 0 || (delete <= self.max_delete && may_delete()) {
            let insert = desired[prefix..].to_owned();
            self.screen.truncate(self.base + prefix);
            self.screen.push_str(&insert);
            self.base += self.done.len();
            self.done.clear();
            return (delete > 0 || !insert.is_empty()).then_some(Edit { delete, insert });
        }
        if delete <= self.max_delete {
            tracing::info!("Typed text may have been changed; no more revisions in this dictation");
            self.revise = false;
        } else {
            tracing::debug!(delete, "Revision too large, appending instead");
        }

        // Keep what is shown; type only the words beyond it.
        let shown_words = words(shown).count();
        let done_words = words(&self.done).count();
        let all: Vec<&str> = words(&self.done).chain(words(&self.current)).collect();
        let new = all[shown_words.min(all.len())..].join(" ");
        let insert = format!("{}{new}", sep_after(self.screen.chars().last(), &new));
        // `skip` counts words of the phrase in progress; a finished phrase leaves none,
        // so the next phrase starts fresh.
        self.skip = if self.current.is_empty() {
            (!self.revise).then_some(0)
        } else {
            Some(shown_words.max(all.len()).saturating_sub(done_words))
        };
        self.done.clear();
        self.append_to_screen(insert)
    }

    fn append_to_screen(&mut self, insert: String) -> Option<Edit> {
        self.screen.push_str(&insert);
        self.base = self.screen.len();
        (!insert.is_empty()).then_some(Edit { delete: 0, insert })
    }

    /// What should follow `base`.
    fn desired(&self) -> String {
        let sep = self.separator(&self.current);
        format!("{}{sep}{}", self.done, self.current)
    }

    /// A space between the text before and `text`, unless either is empty or there is one.
    fn separator(&self, text: &str) -> &'static str {
        let last = self
            .done
            .chars()
            .last()
            .or_else(|| self.screen[..self.base].chars().last());
        sep_after(last, text)
    }
}

fn sep_after(last: Option<char>, text: &str) -> &'static str {
    match last {
        Some(c) if !c.is_whitespace() && !text.is_empty() => " ",
        _ => "",
    }
}

fn words(text: &str) -> std::str::SplitWhitespace<'_> {
    text.split_whitespace()
}

/// Length in bytes of the longest common prefix, on a character boundary.
fn common_prefix(a: &str, b: &str) -> usize {
    a.char_indices()
        .zip(b.chars())
        .find(|((_, x), y)| x != y)
        .map_or(a.len().min(b.len()), |((i, _), _)| i)
}

/// LocalAgreement-2: a word of a re-decoded phrase is stable once two decodes in a row
/// agree on it (ignoring case and punctuation). Stable words are never taken back; the
/// last word of a decode is never stable, its audio is usually cut mid-word.
#[derive(Default)]
pub struct Stabilizer {
    stable: Vec<String>,
    last: Vec<String>,
}

impl Stabilizer {
    /// Takes the next decode of the phrase in progress and returns its stable words.
    pub fn update(&mut self, partial: &str) -> String {
        let words: Vec<String> = partial.split_whitespace().map(str::to_owned).collect();
        if let (Some(new), Some(old)) = (align(&self.stable, &words), align(&self.stable, &self.last)) {
            let candidates = &words[new..];
            let agree = candidates
                .iter()
                .zip(&self.last[old..])
                .take_while(|(a, b)| normalize(a) == normalize(b))
                .count();
            let take = agree.min(candidates.len().saturating_sub(1));
            self.stable.extend_from_slice(&candidates[..take]);
        }
        self.last = words;
        self.stable.join(" ")
    }

    /// Starts the next phrase.
    pub fn reset(&mut self) {
        self.stable.clear();
        self.last.clear();
    }
}

/// Where in `words` the stable words end: the position after their last one or two
/// words, searched close to where they should be. `None` if they aren't found.
fn align(stable: &[String], words: &[String]) -> Option<usize> {
    if stable.is_empty() {
        return Some(0);
    }
    let m = stable.len().min(2);
    let tail: Vec<String> = stable[stable.len() - m..].iter().map(|w| normalize(w)).collect();
    let n = stable.len() as isize;
    [0, -1, 1, -2, 2]
        .into_iter()
        .map(|d| n + d)
        .filter(|&k| k >= m as isize && k as usize <= words.len())
        .map(|k| k as usize)
        .find(|&k| {
            words[k - m..k]
                .iter()
                .map(|w| normalize(w))
                .eq(tail.iter().cloned())
        })
}

fn normalize(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Applies edits to a string like the target window would.
    fn apply(window: &mut String, edit: Option<Edit>) {
        if let Some(edit) = edit {
            for _ in 0..edit.delete {
                window.pop();
            }
            window.push_str(&edit.insert);
        }
    }

    #[test]
    fn streamed_pieces_are_only_appended() {
        let mut ledger = Ledger::new(true, MAX_DELETE);
        let mut window = String::new();
        for piece in [" And", " so", " my", "."] {
            ledger.append(piece);
            let edit = ledger.edit(|| panic!("no deletion expected"));
            apply(&mut window, edit);
        }
        assert_eq!(window, "And so my.");
    }

    #[test]
    fn final_replaces_the_partial() {
        let mut ledger = Ledger::new(true, MAX_DELETE);
        let mut window = String::new();
        ledger.set_phrase("And so my fellow");
        apply(&mut window, ledger.edit(|| true));
        assert_eq!(window, "And so my fellow");

        ledger.set_phrase("And so, my fellow Americans.");
        ledger.end_phrase();
        let edit = ledger.edit(|| true).unwrap();
        assert_eq!(edit.delete, " my fellow".len());
        apply(&mut window, Some(edit));
        assert_eq!(window, "And so, my fellow Americans.");

        ledger.set_phrase("Ask not");
        apply(&mut window, ledger.edit(|| panic!("no deletion expected")));
        assert_eq!(window, "And so, my fellow Americans. Ask not");
        assert_eq!(ledger.edit(|| true), None);
    }

    #[test]
    fn finished_phrases_are_never_deleted() {
        let mut ledger = Ledger::new(true, MAX_DELETE);
        let mut window = String::new();
        ledger.set_phrase("one two");
        ledger.end_phrase();
        apply(&mut window, ledger.edit(|| true));
        ledger.set_phrase("three");
        apply(&mut window, ledger.edit(|| true));
        ledger.set_phrase("tree");
        apply(&mut window, ledger.edit(|| true));
        assert_eq!(window, "one two tree");
        // Even an empty phrase leaves the finished one alone.
        ledger.set_phrase("");
        apply(&mut window, ledger.edit(|| true));
        assert_eq!(window, "one two");
    }

    #[test]
    fn held_back_phrases_are_typed_together() {
        let mut ledger = Ledger::new(true, MAX_DELETE);
        let mut window = String::new();
        ledger.set_phrase("first");
        ledger.end_phrase();
        ledger.set_phrase("second part");
        ledger.end_phrase();
        ledger.set_phrase("third");
        apply(&mut window, ledger.edit(|| true));
        assert_eq!(window, "first second part third");
    }

    #[test]
    fn refused_deletion_makes_the_rest_append_only() {
        let mut ledger = Ledger::new(true, MAX_DELETE);
        let mut window = String::new();
        ledger.set_phrase("hello word");
        apply(&mut window, ledger.edit(|| true));
        ledger.set_phrase("hello world again");
        apply(&mut window, ledger.edit(|| false));
        assert_eq!(window, "hello word again");
        ledger.set_phrase("hello world again and more");
        ledger.end_phrase();
        apply(&mut window, ledger.edit(|| panic!("append-only")));
        ledger.set_phrase("next");
        ledger.end_phrase();
        apply(&mut window, ledger.edit(|| panic!("append-only")));
        assert_eq!(window, "hello word again and more next");
    }

    #[test]
    fn too_large_a_change_appends_but_later_phrases_revise_again() {
        let mut ledger = Ledger::new(true, MAX_DELETE);
        let mut window = String::new();
        let long = "a long phrase with many words that goes on and on for quite a while now and then some";
        assert!(long.len() > MAX_DELETE);
        ledger.set_phrase(long);
        apply(&mut window, ledger.edit(|| true));
        ledger.set_phrase(&format!("A {} done.", &long[2..]).replace("long", "lung"));
        apply(&mut window, ledger.edit(|| true));
        assert_eq!(window, format!("{long} done."));
        ledger.end_phrase();
        ledger.set_phrase("next one");
        apply(&mut window, ledger.edit(|| true));
        ledger.set_phrase("next two");
        apply(&mut window, ledger.edit(|| true));
        assert_eq!(window, format!("{long} done. next two"));
    }

    #[test]
    fn too_large_a_final_leaves_the_next_phrase_intact() {
        let mut ledger = Ledger::new(true, MAX_DELETE);
        let mut window = String::new();
        let partial = "a b c d e f g h i j k l m n o p q r s t u v w x y z aa bb cc dd ee ff gg hh ii jj kk ll";
        ledger.set_phrase(partial);
        apply(&mut window, ledger.edit(|| true));
        // In the controller's order: the Final ends the phrase before the edit.
        ledger.set_phrase("x y");
        ledger.end_phrase();
        apply(&mut window, ledger.edit(|| true));
        assert_eq!(window, partial);
        ledger.set_phrase("next words");
        apply(&mut window, ledger.edit(|| true));
        ledger.set_phrase("next word");
        apply(&mut window, ledger.edit(|| true));
        assert_eq!(window, format!("{partial} next word"));
    }

    #[test]
    fn refused_final_leaves_the_next_phrase_intact() {
        let mut ledger = Ledger::new(true, MAX_DELETE);
        let mut window = String::new();
        ledger.set_phrase("one two three four");
        apply(&mut window, ledger.edit(|| true));
        ledger.set_phrase("one");
        ledger.end_phrase();
        apply(&mut window, ledger.edit(|| false));
        ledger.set_phrase("five six");
        ledger.end_phrase();
        apply(&mut window, ledger.edit(|| panic!("append-only")));
        assert_eq!(window, "one two three four five six");
    }

    #[test]
    fn frozen_ledger_only_appends() {
        let mut ledger = Ledger::new(true, MAX_DELETE);
        let mut window = String::new();
        ledger.set_phrase("hello wörld");
        apply(&mut window, ledger.edit(|| true));
        ledger.freeze();
        ledger.set_phrase("hello world again");
        apply(&mut window, ledger.edit(|| panic!("append-only")));
        ledger.end_phrase();
        ledger.set_phrase("more");
        ledger.end_phrase();
        apply(&mut window, ledger.edit(|| panic!("append-only")));
        assert_eq!(window, "hello wörld again more");
    }

    #[test]
    fn empty_final_removes_the_unconfirmed_words() {
        let mut ledger = Ledger::new(true, MAX_DELETE);
        let mut window = String::from("before");
        ledger.append(" x");
        apply(&mut window, ledger.edit(|| true));
        ledger.set_phrase("noise");
        apply(&mut window, ledger.edit(|| true));
        ledger.set_phrase("");
        ledger.end_phrase();
        apply(&mut window, ledger.edit(|| true));
        assert_eq!(window, "beforex");
    }

    #[test]
    fn smaller_limit_is_respected() {
        let mut ledger = Ledger::new(true, 5);
        let mut window = String::new();
        ledger.set_phrase("abcdefgh ij");
        apply(&mut window, ledger.edit(|| true));
        ledger.set_phrase("xbcdefgh ij kl");
        apply(&mut window, ledger.edit(|| true));
        assert_eq!(window, "abcdefgh ij kl");
    }

    #[test]
    fn without_revision_phrases_are_typed_when_finished() {
        let mut ledger = Ledger::new(false, MAX_DELETE);
        let mut window = String::new();
        ledger.set_phrase("And so, my fellow Americans.");
        ledger.end_phrase();
        apply(&mut window, ledger.edit(|| panic!("no deletion")));
        ledger.set_phrase("Ask not");
        ledger.end_phrase();
        apply(&mut window, ledger.edit(|| panic!("no deletion")));
        assert_eq!(window, "And so, my fellow Americans. Ask not");
    }

    #[test]
    fn multibyte_characters_count_as_one_backspace() {
        let mut ledger = Ledger::new(true, MAX_DELETE);
        let mut window = String::new();
        ledger.set_phrase("Grüße aus Köln");
        apply(&mut window, ledger.edit(|| true));
        ledger.set_phrase("Grüße aus Bonn");
        let edit = ledger.edit(|| true).unwrap();
        assert_eq!(edit.delete, 4);
        apply(&mut window, Some(edit));
        assert_eq!(window, "Grüße aus Bonn");
    }

    #[test]
    fn stable_words_need_two_agreeing_decodes() {
        let mut s = Stabilizer::default();
        assert_eq!(s.update("and so"), "");
        assert_eq!(s.update("and so my fel"), "and so");
        assert_eq!(s.update("and so my fellow amer"), "and so my");
        // Punctuation and case don't break the agreement, the stable words stay.
        assert_eq!(s.update("And so, my fellow Americans"), "and so my fellow");
        s.reset();
        assert_eq!(s.update("ask"), "");
    }

    #[test]
    fn stable_words_are_never_taken_back() {
        let mut s = Stabilizer::default();
        s.update("what your country");
        assert_eq!(s.update("what your country can"), "what your country");
        // One word more in front: aligned by the last stable words.
        assert_eq!(s.update("so what your country can do"), "what your country can");
        assert_eq!(s.update("so what your country can do for"), "what your country can do");
        // Disagreement stops growth, but nothing is removed.
        assert_eq!(s.update("completely different"), "what your country can do");
    }
}
