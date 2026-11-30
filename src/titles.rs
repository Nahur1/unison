//! Shortening right-to-left titles (see TitleText in app.slint).

use slint::{ComponentHandle};

use crate::{AppWindow, Titles};

pub fn connect(ui: &AppWindow) {
    let t = ui.global::<Titles>();
    t.on_has_rtl(|s| has_rtl(&s));
    t.on_letters(|s| s.chars().count() as i32);
    t.on_cut(|s, n| cut(&s, n.max(0) as usize).into());
}

fn has_rtl(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{fefc}')
    })
}

/// The first `n` characters, without a dangling space, joiner, separator or
/// open bracket, and an ellipsis.
fn cut(s: &str, n: usize) -> String {
    if n >= s.chars().count() {
        return s.to_string();
    }
    let kept: String = s.chars().take(n).collect();
    let kept = kept.trim_end_matches(|c: char| c.is_whitespace() || "\u{200c}\u{200d}|-–—([«،,".contains(c));
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_right_to_left_text_is_treated() {
        assert!(has_rtl("ماه پیشونی"));
        assert!(has_rtl("Shahrokh - دلکم"));
        assert!(!has_rtl("Alizée – La Isla Bonita"));
    }

    #[test]
    fn cut_keeps_the_beginning() {
        assert_eq!(cut("دلکم (اجرای زنده)", 6), "دلکم…");
        assert_eq!(cut("دلکم", 10), "دلکم");
        assert_eq!(cut("دلکم", 0), "…");
    }
}
